use fox_events::{
    BusConfig, Envelope, Event, EventBus, EventError, HandlerError, MemoryDeadLetters, Publisher,
};
use fox_framework::resilience::RetryConfig;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
}

impl Event for OrderPlaced {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

#[derive(Serialize, Deserialize)]
struct Renamed {
    other: String,
}

impl Event for Renamed {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

fn config(attempts: u32) -> BusConfig {
    BusConfig {
        queue_capacity: 4,
        max_concurrency: 2,
        handler_timeout: Duration::from_millis(200),
        retry: RetryConfig {
            max_attempts: attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(5),
            multiplier: 2.0,
            max_elapsed: None,
            seed: Some(7),
        },
        shutdown_timeout: Duration::from_secs(5),
        drop_unrouted: false,
    }
}

fn bus(attempts: u32) -> (EventBus, Arc<MemoryDeadLetters>) {
    let letters = Arc::new(MemoryDeadLetters::new(16));
    (
        EventBus::new(config(attempts), letters.clone()).unwrap(),
        letters,
    )
}

#[tokio::test]
async fn every_subscriber_receives_typed_events_and_deliver_waits() {
    let (bus, letters) = bus(3);
    let seen = Arc::new(Mutex::new(Vec::new()));
    for name in ["billing", "email"] {
        let seen = seen.clone();
        bus.subscribe(name, move |order: OrderPlaced, envelope: Envelope| {
            let seen = seen.clone();
            async move {
                assert_eq!(envelope.name, "order.placed");
                seen.lock().unwrap().push((name, order.id));
                Ok(())
            }
        })
        .unwrap();
    }
    assert!(matches!(
        bus.subscribe("billing", |_: OrderPlaced, _| async { Ok(()) }),
        Err(EventError::Invalid(_))
    ));
    assert_eq!(
        bus.deliver(Envelope::new(&OrderPlaced { id: 1 }).unwrap())
            .await
            .unwrap(),
        2
    );
    let mut handled = seen.lock().unwrap().clone();
    handled.sort();
    assert_eq!(handled, [("billing", 1), ("email", 1)]);

    // The bus is also a Publisher (for the outbox relay): it hands off.
    let envelope = Envelope::new(&OrderPlaced { id: 2 }).unwrap();
    Publisher::publish(&bus, &envelope).await.unwrap();

    // Nobody subscribes to this event: a plain publish reaches 0
    // subscribers, but durable paths must not treat it as delivered.
    let unheard = Envelope::new(&Unheard).unwrap();
    assert_eq!(bus.publish(&Unheard).await.unwrap(), 0);
    assert!(matches!(
        bus.deliver(unheard.clone()).await,
        Err(EventError::NoSubscribers)
    ));
    assert!(matches!(
        Publisher::publish(&bus, &unheard).await,
        Err(EventError::NoSubscribers)
    ));
    bus.shutdown().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert!(letters.is_empty());

    // Opting out drops unrouted envelopes as handled.
    let dropping = EventBus::new(
        BusConfig {
            drop_unrouted: true,
            ..config(1)
        },
        letters.clone(),
    )
    .unwrap();
    assert_eq!(dropping.deliver(unheard.clone()).await.unwrap(), 0);
    Publisher::publish(&dropping, &unheard).await.unwrap();
}

#[derive(Serialize, Deserialize)]
struct Unheard;

impl Event for Unheard {
    const NAME: &'static str = "nobody.listens";
    const VERSION: u32 = 1;
}

#[tokio::test]
async fn the_bus_as_publisher_does_not_wait_for_handler_retries() {
    // Each attempt times out after 200 ms and three are allowed: waiting for
    // them would take over half a second.
    let (bus, letters) = bus(3);
    bus.subscribe("slow", |_: OrderPlaced, _| async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(())
    })
    .unwrap();
    let envelope = Envelope::new(&OrderPlaced { id: 1 }).unwrap();
    let started = std::time::Instant::now();
    timeout(
        Duration::from_millis(100),
        Publisher::publish(&bus, &envelope),
    )
    .await
    .expect("publishing must not wait for the handler")
    .unwrap();
    assert!(started.elapsed() < Duration::from_millis(100));
    bus.shutdown().await.unwrap();
    assert_eq!(letters.take()[0].reason, "timeout");
}

#[tokio::test]
async fn failures_retry_then_dead_letter_with_attempts_and_reason() {
    let (bus, letters) = bus(3);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    bus.subscribe("flaky", move |order: OrderPlaced, _| {
        let calls = counter.fetch_add(1, Ordering::SeqCst) + 1;
        async move {
            match order.id {
                // Succeeds on the second attempt.
                1 if calls == 1 => Err::<(), HandlerError>("transient".into()),
                1 => Ok(()),
                2 => Err("always fails with secret@example.com".into()),
                3 => panic!("boom"),
                _ => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(())
                }
            }
        }
    })
    .unwrap();
    bus.deliver(Envelope::new(&OrderPlaced { id: 1 }).unwrap())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(letters.is_empty());

    for id in [2, 3, 4] {
        bus.deliver(Envelope::new(&OrderPlaced { id }).unwrap())
            .await
            .unwrap();
    }
    let dead = letters.take();
    assert_eq!(
        dead.iter()
            .map(|letter| (letter.reason, letter.attempts))
            .collect::<Vec<_>>(),
        [("handler_error", 3), ("panic", 3), ("timeout", 3)]
    );
    assert_eq!(dead[0].subscriber, "flaky");
    assert!(dead[0].error.contains("always fails"));
    // Debug output never carries the payload or the handler's message.
    let debug = format!("{:?}", dead[0]);
    assert!(
        !debug.contains("secret@") && !debug.contains("\"id\""),
        "{debug}"
    );

    // A payload that does not decode is dead-lettered without retrying.
    let wrong = Envelope::new(&Renamed { other: "x".into() }).unwrap();
    let before = calls.load(Ordering::SeqCst);
    bus.deliver(wrong).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), before);
    let dead = letters.take();
    assert_eq!((dead[0].reason, dead[0].attempts), ("decode", 1));
    bus.shutdown().await.unwrap();
}

#[tokio::test]
async fn queues_are_bounded_and_concurrency_is_capped() {
    let (bus, _) = bus(1);
    let gate = Arc::new(Notify::new());
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (gate_in, running_in, peak_in) = (gate.clone(), running.clone(), peak.clone());
    bus.subscribe("slow", move |_: OrderPlaced, _| {
        let (gate, running, peak) = (gate_in.clone(), running_in.clone(), peak_in.clone());
        async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            gate.notified().await;
            running.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    })
    .unwrap();
    // Two handlers run, one envelope waits for a permit in the worker, and
    // four fill the queue.
    let mut accepted = 0;
    for id in 0..20 {
        match bus.try_publish(&OrderPlaced { id }) {
            Ok(_) => accepted += 1,
            Err(EventError::Full) => break,
            Err(error) => panic!("{error}"),
        }
        tokio::task::yield_now().await;
    }
    assert!((4..=7).contains(&accepted), "accepted {accepted}");
    assert_eq!(peak.load(Ordering::SeqCst), 2);

    // Shutdown drains everything that was accepted.
    let releaser = tokio::spawn(async move {
        loop {
            gate.notify_waiters();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    timeout(Duration::from_secs(5), bus.shutdown())
        .await
        .unwrap()
        .unwrap();
    releaser.abort();
    assert_eq!(running.load(Ordering::SeqCst), 0);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert!(matches!(
        bus.publish(&OrderPlaced { id: 99 }).await,
        Err(EventError::Closed)
    ));
    // Shutting down twice is fine.
    bus.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_drains_queued_events_and_times_out_when_stuck() {
    let (bus, _) = bus(1);
    let handled = Arc::new(AtomicUsize::new(0));
    let counter = handled.clone();
    bus.subscribe("worker", move |_: OrderPlaced, _| {
        let counter = counter.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    })
    .unwrap();
    for id in 0..6 {
        bus.publish(&OrderPlaced { id }).await.unwrap();
    }
    bus.shutdown().await.unwrap();
    assert_eq!(handled.load(Ordering::SeqCst), 6);

    let letters = Arc::new(MemoryDeadLetters::new(4));
    let stuck = EventBus::new(
        BusConfig {
            handler_timeout: Duration::from_secs(60),
            shutdown_timeout: Duration::from_millis(50),
            ..config(1)
        },
        letters,
    )
    .unwrap();
    stuck
        .subscribe("stuck", |_: OrderPlaced, _| async {
            std::future::pending::<()>().await;
            Ok(())
        })
        .unwrap();
    stuck.publish(&OrderPlaced { id: 1 }).await.unwrap();
    let waiting = tokio::spawn({
        let stuck = stuck.clone();
        async move {
            stuck
                .deliver(Envelope::new(&OrderPlaced { id: 2 }).unwrap())
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(matches!(
        stuck.shutdown().await,
        Err(EventError::ShutdownTimeout)
    ));
    assert!(matches!(
        waiting.await.unwrap(),
        Err(EventError::Interrupted)
    ));
}
