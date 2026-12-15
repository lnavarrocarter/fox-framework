//! NATS JetStream tests against a real server started with `-js`. They do
//! nothing unless `FOX_IT_NATS=1`; `FOX_IT_NATS_URL` overrides
//! `nats://127.0.0.1:4222`.
#![cfg(feature = "nats")]

use fox_events::{
    BusConfig, Envelope, Event, EventBus, MemoryDeadLetters, Publisher,
    nats::{
        CorePublisher, JetStreamConsumer, JetStreamConsumerConfig, JetStreamPublisher, Nats,
        NatsConfig, Storage, StreamSettings,
    },
};
use fox_framework::health::HealthCheck;
use futures_util::StreamExt;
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

fn url() -> Option<String> {
    if std::env::var("FOX_IT_NATS").as_deref() != Ok("1") {
        return None;
    }
    Some(std::env::var("FOX_IT_NATS_URL").unwrap_or_else(|_| "nats://127.0.0.1:4222".into()))
}

/// A connected client plus a fresh memory stream `T{test}{nonce}` over the
/// subjects `it.{test}{nonce}.>`.
async fn setup(test: &str) -> Option<(Nats, String, String)> {
    let url = url()?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let nats = Nats::connect(NatsConfig::new([url])).await.unwrap();
    let stream = format!("T{test}{nonce}");
    let prefix = format!("it.{test}{nonce}");
    let settings = StreamSettings {
        storage: Storage::Memory,
        ..StreamSettings::new(&stream, &prefix)
    };
    nats.ensure_stream(&settings).await.unwrap();
    Some((nats, stream, prefix))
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

fn fast(stream: &str, durable: &str) -> JetStreamConsumerConfig {
    JetStreamConsumerConfig {
        max_wait: Duration::from_millis(300),
        redeliver_backoff: Duration::ZERO,
        ..JetStreamConsumerConfig::new(stream, durable)
    }
}

/// Poll until `want` envelopes were settled in total, or give up.
async fn settle(consumer: &mut JetStreamConsumer, want: usize) -> usize {
    let mut total = 0;
    for _ in 0..20 {
        total += consumer.poll_once().await.unwrap();
        if total >= want {
            break;
        }
    }
    total
}

#[tokio::test]
async fn published_envelopes_are_deduplicated_handled_and_acknowledged() {
    let Some((nats, stream, prefix)) = setup("flow").await else {
        return;
    };
    let publisher = JetStreamPublisher::new(nats.clone(), &prefix).unwrap();
    let first = Envelope::new(&OrderPlaced { id: 1 })
        .unwrap()
        .with_id("order-1")
        .unwrap();
    publisher.publish(&first).await.unwrap();
    // The same id again (an outbox retry) is absorbed by the duplicate window.
    publisher.publish(&first).await.unwrap();
    publisher
        .publish(&Envelope::new(&OrderPlaced { id: 2 }).unwrap())
        .await
        .unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = bus(seen.clone());
    let mut consumer = JetStreamConsumer::new(
        nats.clone(),
        bus.clone(),
        Arc::new(MemoryDeadLetters::new(8)),
        fast(&stream, "billing"),
    )
    .await
    .unwrap();
    assert_eq!(settle(&mut consumer, 2).await, 2);
    assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    // Acknowledged: nothing comes back.
    assert_eq!(consumer.poll_once().await.unwrap(), 0);

    nats.health_check().check().await.unwrap();
    bus.shutdown().await.unwrap();
    nats.close().await.unwrap();
}

#[tokio::test]
async fn unrouted_envelopes_are_redelivered_then_dead_lettered() {
    let Some((nats, stream, prefix)) = setup("unrouted").await else {
        return;
    };
    JetStreamPublisher::new(nats.clone(), &prefix)
        .unwrap()
        .publish(&Envelope::new(&OrderPlaced { id: 9 }).unwrap())
        .await
        .unwrap();
    // No subscriber: the bus refuses, so the message is not acknowledged.
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let mut consumer = JetStreamConsumer::new(
        nats.clone(),
        bus,
        dead.clone(),
        JetStreamConsumerConfig {
            max_deliver: 2,
            ..fast(&stream, "nobody")
        },
    )
    .await
    .unwrap();
    // The first delivery is refused (negative ack, redelivered at once);
    // the second (= max_deliver) is dead-lettered and terminated.
    assert_eq!(settle(&mut consumer, 1).await, 1);
    let letters = dead.take();
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].reason, "max_deliver");
    assert_eq!(letters[0].attempts, 2);
    assert_eq!(letters[0].subscriber, "nobody");
    assert_eq!(consumer.poll_once().await.unwrap(), 0);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn unreadable_messages_are_terminated() {
    let Some((nats, stream, prefix)) = setup("garbage").await else {
        return;
    };
    let raw = async_nats::connect(url().unwrap()).await.unwrap();
    let jetstream = async_nats::jetstream::new(raw.clone());
    jetstream
        .publish(format!("{prefix}.order.placed"), "not an envelope".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut consumer = JetStreamConsumer::new(
        nats.clone(),
        bus(seen.clone()),
        Arc::new(MemoryDeadLetters::new(8)),
        fast(&stream, "billing"),
    )
    .await
    .unwrap();
    assert_eq!(settle(&mut consumer, 1).await, 1);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(consumer.poll_once().await.unwrap(), 0);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn core_publisher_reaches_live_subscribers() {
    let Some(url) = url() else {
        return;
    };
    let nats = Nats::connect(NatsConfig::new([url.clone()])).await.unwrap();
    let raw = async_nats::connect(url).await.unwrap();
    let mut subscription = raw.subscribe("it.core.>").await.unwrap();
    raw.flush().await.unwrap();
    let envelope = Envelope::new(&OrderPlaced { id: 3 }).unwrap();
    CorePublisher::new(nats.clone(), "it.core")
        .unwrap()
        .publish(&envelope)
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), subscription.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.subject.as_str(), "it.core.order.placed");
    let received: Envelope = serde_json::from_slice(&message.payload).unwrap();
    assert_eq!(received, envelope);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn an_unreachable_server_fails_to_connect() {
    if url().is_none() {
        return;
    }
    let config = NatsConfig {
        connection_timeout: Duration::from_millis(300),
        max_reconnects: Some(1),
        ..NatsConfig::new(["nats://127.0.0.1:1"])
    };
    assert!(Nats::connect(config).await.is_err());
}
