//! Redis Streams tests against a real Redis. They do nothing unless
//! `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL` overrides `redis://127.0.0.1:6379`.
#![cfg(feature = "redis")]

use fox_events::{
    BusConfig, Envelope, Event, EventBus, MemoryDeadLetters, Publisher,
    redis::{RedisStreamConsumer, RedisStreamPublisher, StreamConsumerConfig},
};
use fox_redis::{Redis, RedisConfig};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
}

impl Event for OrderPlaced {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

async fn redis(test: &str) -> Option<Redis> {
    if std::env::var("FOX_IT_REDIS").as_deref() != Ok("1") {
        return None;
    }
    let url = std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Some(
        Redis::connect(RedisConfig::new(
            url,
            format!("fox-it:events:{test}:{nonce}:"),
        ))
        .await
        .unwrap(),
    )
}

fn bus(seen: Arc<Mutex<Vec<u64>>>) -> EventBus {
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    bus
}

fn settings(consumer: &str) -> StreamConsumerConfig {
    StreamConsumerConfig {
        block: Duration::from_millis(100),
        claim_idle: Duration::from_millis(200),
        ..StreamConsumerConfig::new("events", "billing", consumer)
    }
}

#[tokio::test]
async fn stream_entries_reach_the_bus_and_are_acknowledged() {
    let Some(redis) = redis("deliver").await else {
        return;
    };
    let publisher = RedisStreamPublisher::new(redis.clone(), "events", 1000).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut consumer = RedisStreamConsumer::new(redis.clone(), bus(seen.clone()), settings("a"))
        .await
        .unwrap();
    for id in 1..=3 {
        publisher
            .publish(&Envelope::new(&OrderPlaced { id }).unwrap())
            .await
            .unwrap();
    }
    let mut acked = 0;
    for _ in 0..10 {
        acked += consumer.poll_once().await.unwrap();
        if acked == 3 {
            break;
        }
    }
    assert_eq!(acked, 3);
    assert_eq!(*seen.lock().unwrap(), [1, 2, 3]);
    // Acknowledged entries are not delivered again, even to a restarted
    // consumer with the same name.
    let mut restarted = RedisStreamConsumer::new(redis, bus(seen.clone()), settings("a"))
        .await
        .unwrap();
    assert_eq!(restarted.poll_once().await.unwrap(), 0);
    assert_eq!(restarted.poll_once().await.unwrap(), 0);
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn unacknowledged_entries_are_claimed_by_another_consumer() {
    let Some(redis) = redis("claim").await else {
        return;
    };
    let publisher = RedisStreamPublisher::new(redis.clone(), "events", 1000).unwrap();
    // Consumer `a` reads the entry, but its bus is already shut down, so the
    // delivery is interrupted and nothing is acknowledged.
    let closed = bus(Arc::default());
    closed.shutdown().await.unwrap();
    let mut crashed = RedisStreamConsumer::new(redis.clone(), closed, settings("a"))
        .await
        .unwrap();
    publisher
        .publish(&Envelope::new(&OrderPlaced { id: 9 }).unwrap())
        .await
        .unwrap();
    let mut read = 0;
    for _ in 0..3 {
        read += crashed.poll_once().await.unwrap();
    }
    assert_eq!(read, 0);

    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut healthy = RedisStreamConsumer::new(redis, bus(seen.clone()), settings("b"))
        .await
        .unwrap();
    assert_eq!(healthy.poll_once().await.unwrap(), 1);
    assert_eq!(*seen.lock().unwrap(), [9]);
}

#[tokio::test]
async fn entries_nobody_subscribes_to_stay_pending() {
    let Some(redis) = redis("unrouted").await else {
        return;
    };
    let publisher = RedisStreamPublisher::new(redis.clone(), "events", 1000).unwrap();
    // This instance has no subscriber for the event yet.
    let empty = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let mut early = RedisStreamConsumer::new(redis.clone(), empty, settings("a"))
        .await
        .unwrap();
    publisher
        .publish(&Envelope::new(&OrderPlaced { id: 5 }).unwrap())
        .await
        .unwrap();
    let mut acked = 0;
    for _ in 0..3 {
        acked += early.poll_once().await.unwrap();
    }
    assert_eq!(acked, 0, "an unrouted entry must not be acknowledged");

    // A consumer that handles it claims the pending entry later.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut ready = RedisStreamConsumer::new(redis, bus(seen.clone()), settings("b"))
        .await
        .unwrap();
    assert_eq!(ready.poll_once().await.unwrap(), 1);
    assert_eq!(*seen.lock().unwrap(), [5]);
}
