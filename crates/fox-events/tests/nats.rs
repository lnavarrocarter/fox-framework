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
    // Short enough for tests that use a 1 s ack_wait (it must exceed
    // max_wait + request_timeout).
    let nats = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(600),
        ..NatsConfig::new([url])
    })
    .await
    .unwrap();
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

async fn publish_orders(nats: &Nats, prefix: &str, ids: &[u64]) {
    let publisher = JetStreamPublisher::new(nats.clone(), prefix).unwrap();
    for id in ids {
        publisher
            .publish(&Envelope::new(&OrderPlaced { id: *id }).unwrap())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_closing_bus_dead_letters_envelopes_on_their_last_delivery() {
    let Some((nats, stream, prefix)) = setup("closing").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1, 2]).await;
    let bus = bus(Arc::new(Mutex::new(Vec::new())));
    bus.shutdown().await.unwrap();
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let mut consumer = JetStreamConsumer::new(
        nats.clone(),
        bus,
        dead.clone(),
        JetStreamConsumerConfig {
            max_deliver: 1,
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    // The first is refused by the closed bus, the second is handed back as
    // the rest of the batch; both are on their last delivery.
    assert_eq!(settle(&mut consumer, 2).await, 2);
    let letters = dead.take();
    assert_eq!(letters.len(), 2);
    assert!(letters.iter().all(|letter| letter.reason == "max_deliver"));
    nats.close().await.unwrap();
}

#[tokio::test]
async fn progress_acknowledgements_keep_a_slow_batch_from_redelivery() {
    let Some((nats, stream, prefix)) = setup("slow").await else {
        return;
    };
    let orders: Vec<u64> = (1..=10).collect();
    publish_orders(&nats, &prefix, &orders).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let handled = seen.clone();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        let handled = handled.clone();
        async move {
            // Each envelope is quicker than a progress period (ack_wait / 3),
            // the batch together takes twice the ack wait.
            tokio::time::sleep(Duration::from_millis(200)).await;
            handled.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    let config = JetStreamConsumerConfig {
        ack_wait: Duration::from_secs(1),
        ..fast(&stream, "billing")
    };
    let dead = || Arc::new(MemoryDeadLetters::new(8));
    let mut slow = JetStreamConsumer::new(nats.clone(), bus.clone(), dead(), config.clone())
        .await
        .unwrap();
    // A second instance of the service polls meanwhile: it would get the
    // envelopes still waiting in the slow batch if their ack wait ran out.
    let mut other = JetStreamConsumer::new(nats.clone(), bus, dead(), config)
        .await
        .unwrap();
    let (handled, stolen) = tokio::join!(settle(&mut slow, 10), async {
        let mut stolen = 0;
        let until = tokio::time::Instant::now() + Duration::from_millis(2500);
        while tokio::time::Instant::now() < until {
            stolen += other.poll_once().await.unwrap();
        }
        stolen
    });
    assert_eq!((handled, stolen), (10, 0));
    assert_eq!(*seen.lock().unwrap(), orders);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn an_existing_durable_consumer_keeps_its_limits() {
    let Some((nats, stream, prefix)) = setup("existing").await else {
        return;
    };
    let bus = || EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let first = JetStreamConsumer::new(
        nats.clone(),
        bus(),
        Arc::new(MemoryDeadLetters::new(1)),
        JetStreamConsumerConfig {
            max_deliver: 2,
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    assert_eq!(first.max_deliver(), Some(2));
    // A second instance configured differently follows the server.
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let mut second = JetStreamConsumer::new(
        nats.clone(),
        bus(),
        dead.clone(),
        JetStreamConsumerConfig {
            max_deliver: 5,
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    assert_eq!(second.max_deliver(), Some(2));
    publish_orders(&nats, &prefix, &[4]).await;
    assert_eq!(settle(&mut second, 1).await, 1);
    let letters = dead.take();
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].attempts, 2);

    // A consumer without explicit acknowledgements is refused.
    let raw = async_nats::jetstream::new(async_nats::connect(url().unwrap()).await.unwrap());
    raw.get_stream(&stream)
        .await
        .unwrap()
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            durable_name: Some("fire-and-forget".into()),
            ack_policy: async_nats::jetstream::consumer::AckPolicy::None,
            ..Default::default()
        })
        .await
        .unwrap();
    let refused = JetStreamConsumer::new(
        nats.clone(),
        bus(),
        Arc::new(MemoryDeadLetters::new(1)),
        fast(&stream, "fire-and-forget"),
    )
    .await;
    assert!(matches!(refused, Err(fox_events::EventError::Invalid(_))));
    nats.close().await.unwrap();
}

/// Runs everywhere: a fake server that completes the handshake and then
/// stops reading must not make a core publish hang past `request_timeout`.
#[tokio::test]
async fn core_publish_is_bounded_when_the_server_stalls() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let info = format!(
            "INFO {{\"server_id\":\"stall\",\"server_name\":\"stall\",\"version\":\"2.10.0\",\
             \"go\":\"go1\",\"host\":\"127.0.0.1\",\"port\":{port},\"headers\":true,\
             \"max_payload\":1048576,\"proto\":1}}\r\n"
        );
        socket.write_all(info.as_bytes()).await.unwrap();
        let mut seen = Vec::new();
        let mut buffer = [0; 4096];
        while !String::from_utf8_lossy(&seen).contains("PING") {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0);
            seen.extend_from_slice(&buffer[..read]);
        }
        socket.write_all(b"PONG\r\n").await.unwrap();
        // Stall: keep the socket open, never read or answer again.
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(socket);
    });
    let nats = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(100),
        client_capacity: 4,
        ..NatsConfig::new([format!("nats://127.0.0.1:{port}")])
    })
    .await
    .unwrap();
    let publisher = CorePublisher::new(nats, "it.stall").unwrap();
    // Large envelopes fill the socket buffers, then the client's queue; from
    // then on publishing itself waits, and must still give up in time.
    let envelope = Envelope::new(&Blob {
        blob: "x".repeat(900 * 1024),
    })
    .unwrap();
    let mut failures = 0;
    for _ in 0..64 {
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(Duration::from_secs(5), publisher.publish(&envelope))
            .await
            .expect("a core publish hung past request_timeout");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        failures += usize::from(outcome.is_err());
        // By now the queue of 4 commands is long full.
        if failures == 8 {
            break;
        }
    }
    assert_eq!(failures, 8);
}

#[derive(Serialize, Deserialize)]
struct Blob {
    blob: String,
}

impl Event for Blob {
    const NAME: &'static str = "blob.stored";
    const VERSION: u32 = 1;
}

#[tokio::test]
async fn after_a_failed_acknowledgement_the_rest_is_left_to_the_server() {
    let Some((nats, stream, prefix)) = setup("ackfail").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1, 2, 3]).await;
    // The first consumer gets its own connection, which the first handler
    // closes: its acknowledgement fails.
    let own = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(600),
        ..NatsConfig::new([url().unwrap()])
    })
    .await
    .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let closer = Arc::new(Mutex::new(Some(own.clone())));
    let handled = seen.clone();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        let closer = closer.lock().unwrap().take();
        let handled = handled.clone();
        async move {
            if let Some(closer) = closer {
                closer.close().await.unwrap();
            }
            handled.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    let config = JetStreamConsumerConfig {
        ack_wait: Duration::from_secs(1),
        max_deliver: 2,
        ..fast(&stream, "billing")
    };
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let mut first = JetStreamConsumer::new(own, bus.clone(), dead.clone(), config.clone())
        .await
        .unwrap();
    assert!(first.poll_once().await.is_err());
    // The batch stopped at the first failed acknowledgement (the first or
    // the second, depending on when the drain takes effect): nothing after
    // it was delivered or dead-lettered.
    let first_round = seen.lock().unwrap().len();
    assert!(first_round < 3, "{:?}", seen.lock().unwrap());
    assert!(dead.is_empty());
    // The server redelivers what was not acknowledged after ack_wait.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let mut second = JetStreamConsumer::new(nats.clone(), bus, dead.clone(), config)
        .await
        .unwrap();
    settle(&mut second, 3).await;
    let mut handled = seen.lock().unwrap().clone();
    handled.sort_unstable();
    // Messages handled before the connection went away come back once more
    // (their acknowledgement never reached the server); the rest once.
    assert!(handled.len() <= 3 + first_round, "{handled:?}");
    handled.dedup();
    assert_eq!(handled, vec![1, 2, 3]);
    assert!(dead.is_empty());
    nats.close().await.unwrap();
}

#[tokio::test]
async fn an_existing_consumer_with_another_filter_is_refused() {
    let Some((nats, stream, prefix)) = setup("filter").await else {
        return;
    };
    let bus = || EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let dead = || Arc::new(MemoryDeadLetters::new(1));
    let orders = JetStreamConsumerConfig {
        filter_subject: Some(format!("{prefix}.order.>")),
        ..fast(&stream, "billing")
    };
    JetStreamConsumer::new(nats.clone(), bus(), dead(), orders.clone())
        .await
        .unwrap();
    JetStreamConsumer::new(nats.clone(), bus(), dead(), orders)
        .await
        .unwrap();
    for filter in [None, Some(format!("{prefix}.invoice.>"))] {
        let other = JetStreamConsumerConfig {
            filter_subject: filter,
            ..fast(&stream, "billing")
        };
        let refused = JetStreamConsumer::new(nats.clone(), bus(), dead(), other).await;
        assert!(matches!(refused, Err(fox_events::EventError::Invalid(_))));
    }
    nats.close().await.unwrap();
}

/// A TCP proxy to the NATS server that can stop reading from the client, as
/// a server that hangs would.
async fn stallable_proxy() -> (u16, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let upstream = url().unwrap().trim_start_matches("nats://").to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let stalled = Arc::new(AtomicBool::new(false));
    let flag = stalled.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = tokio::net::TcpStream::connect(&upstream).await.unwrap();
            let (mut client_read, mut client_write) = client.into_split();
            let (mut server_read, mut server_write) = server.into_split();
            let flag = flag.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0; 64 * 1024];
                loop {
                    // While stalled, hold both halves open without reading.
                    while flag.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    match client_read.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => {
                            if server_write.write_all(&buffer[..read]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
            });
        }
    });
    (port, stalled)
}

#[tokio::test]
async fn shutdown_is_not_held_by_a_stalled_server() {
    let Some((nats, stream, prefix)) = setup("stalled").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1, 2, 3]).await;
    let (port, stalled) = stallable_proxy().await;
    let proxied = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(300),
        client_capacity: 4,
        ..NatsConfig::new([format!("nats://127.0.0.1:{port}")])
    })
    .await
    .unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let stop = Arc::new(Mutex::new(Some(stop)));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let filler = CorePublisher::new(proxied.clone(), "it.filler").unwrap();
    bus.subscribe("billing", move |_: OrderPlaced, _| {
        let stalled = stalled.clone();
        let stop = stop.clone();
        let filler = filler.clone();
        async move {
            let first = stop.lock().unwrap().take();
            if let Some(stop) = first {
                // The server hangs while the first envelope is handled, and
                // the client's buffers and queue fill up behind it; then
                // the service is asked to stop.
                stalled.store(true, std::sync::atomic::Ordering::SeqCst);
                let blob = Envelope::new(&Blob {
                    blob: "x".repeat(900 * 1024),
                })
                .unwrap();
                for _ in 0..16 {
                    let filler = filler.clone();
                    let blob = blob.clone();
                    tokio::spawn(async move { filler.publish(&blob).await });
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = stop.send(());
            }
            Ok(())
        }
    })
    .unwrap();
    let consumer = JetStreamConsumer::new(
        proxied,
        bus,
        Arc::new(MemoryDeadLetters::new(8)),
        fast(&stream, "billing"),
    )
    .await
    .unwrap();
    let started = std::time::Instant::now();
    tokio::time::timeout(
        Duration::from_secs(10),
        consumer.run(async {
            let _ = shutdown.await;
        }),
    )
    .await
    .expect("run did not return after shutdown while NATS was stalled");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    nats.close().await.unwrap();
}

#[tokio::test]
async fn an_idle_consumer_waits_instead_of_spinning() {
    let Some((nats, stream, _prefix)) = setup("idle").await else {
        return;
    };
    // Count the pull requests the consumer sends to the server.
    let raw = async_nats::connect(url().unwrap()).await.unwrap();
    let mut pulls = raw
        .subscribe(format!("$JS.API.CONSUMER.MSG.NEXT.{stream}.billing"))
        .await
        .unwrap();
    raw.flush().await.unwrap();
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let consumer = JetStreamConsumer::new(
        nats.clone(),
        bus,
        Arc::new(MemoryDeadLetters::new(1)),
        fast(&stream, "billing"),
    )
    .await
    .unwrap();
    let _ =
        tokio::time::timeout(Duration::from_secs(1), consumer.run(std::future::pending())).await;
    let mut count = 0;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(50), pulls.next()).await {
        count += 1;
    }
    // max_wait is 300 ms: a few long polls, not a busy loop.
    assert!(count <= 8, "{count} pull requests in 1 s");
    nats.close().await.unwrap();
}

#[tokio::test]
async fn a_message_that_arrives_with_shutdown_is_settled() {
    let Some((nats, stream, prefix)) = setup("arrival").await else {
        return;
    };
    // Nobody subscribes and max_deliver is 1: the envelope must end in the
    // dead-letter sink, whether it is handed to the bus or handed back.
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let consumer = JetStreamConsumer::new(
        nats.clone(),
        bus,
        dead.clone(),
        JetStreamConsumerConfig {
            max_deliver: 1,
            max_wait: Duration::from_secs(2),
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let publisher = nats.clone();
    tokio::spawn(async move {
        // While the consumer waits for messages, one arrives and shutdown
        // is asked at the same moment.
        tokio::time::sleep(Duration::from_millis(300)).await;
        publish_orders(&publisher, &prefix, &[7]).await;
        let _ = stop.send(());
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        consumer.run(async {
            let _ = shutdown.await;
        }),
    )
    .await
    .unwrap();
    let letters = dead.take();
    assert_eq!(letters.len(), 1, "the envelope was dropped");
    assert_eq!(letters[0].reason, "max_deliver");
    nats.close().await.unwrap();
}

#[tokio::test]
async fn publishing_and_admin_calls_are_bounded_when_the_server_stalls() {
    let Some((nats, _stream, prefix)) = setup("pubstall").await else {
        return;
    };
    let (port, stalled) = stallable_proxy().await;
    let proxied = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(300),
        client_capacity: 4,
        ..NatsConfig::new([format!("nats://127.0.0.1:{port}")])
    })
    .await
    .unwrap();
    stalled.store(true, std::sync::atomic::Ordering::SeqCst);
    // Fill the socket buffers and the client's queue behind the stall.
    let filler = CorePublisher::new(proxied.clone(), "it.filler").unwrap();
    let blob = Envelope::new(&Blob {
        blob: "x".repeat(900 * 1024),
    })
    .unwrap();
    for _ in 0..16 {
        let filler = filler.clone();
        let blob = blob.clone();
        tokio::spawn(async move { filler.publish(&blob).await });
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let bounded = Duration::from_secs(3);
    let publisher = JetStreamPublisher::new(proxied.clone(), &prefix).unwrap();
    let published = tokio::time::timeout(
        bounded,
        publisher.publish(&Envelope::new(&OrderPlaced { id: 1 }).unwrap()),
    )
    .await
    .expect("a JetStream publish hung while the server stalled");
    assert!(published.is_err());
    let ensured = tokio::time::timeout(
        bounded,
        proxied.ensure_stream(&StreamSettings::new("STALLED", "it.stalled")),
    )
    .await
    .expect("ensure_stream hung while the server stalled");
    assert!(ensured.is_err());
    let started = tokio::time::timeout(
        bounded,
        JetStreamConsumer::new(
            proxied.clone(),
            EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap(),
            Arc::new(MemoryDeadLetters::new(1)),
            JetStreamConsumerConfig::new("STALLED", "billing"),
        ),
    )
    .await
    .expect("JetStreamConsumer::new hung while the server stalled");
    assert!(started.is_err());
    let closed = tokio::time::timeout(bounded, proxied.close())
        .await
        .expect("close hung while the server stalled");
    assert!(closed.is_err());
    nats.close().await.unwrap();
}

#[tokio::test]
async fn a_handled_envelope_is_acknowledged_even_if_progress_fails() {
    let Some((nats, stream, prefix)) = setup("progressfail").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1]).await;
    let (port, stalled) = stallable_proxy().await;
    let proxied = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(200),
        client_capacity: 4,
        ..NatsConfig::new([format!("nats://127.0.0.1:{port}")])
    })
    .await
    .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let handled = seen.clone();
    let filler = CorePublisher::new(proxied.clone(), "it.filler").unwrap();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        let handled = handled.clone();
        let stalled = stalled.clone();
        let filler = filler.clone();
        async move {
            // The connection stalls with a full queue for longer than a
            // progress period plus its timeout, so progress fails; then it
            // recovers before the handler is done.
            stalled.store(true, std::sync::atomic::Ordering::SeqCst);
            let blob = Envelope::new(&Blob {
                blob: "x".repeat(900 * 1024),
            })
            .unwrap();
            for _ in 0..16 {
                let filler = filler.clone();
                let blob = blob.clone();
                tokio::spawn(async move { filler.publish(&blob).await });
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
            stalled.store(false, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(300)).await;
            handled.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    let mut consumer = JetStreamConsumer::new(
        proxied,
        bus,
        Arc::new(MemoryDeadLetters::new(8)),
        JetStreamConsumerConfig {
            ack_wait: Duration::from_secs(1),
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    assert_eq!(consumer.poll_once().await.unwrap(), 1);
    // Acknowledged: it does not come back after ack_wait.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(consumer.poll_once().await.unwrap(), 0);
    assert_eq!(*seen.lock().unwrap(), vec![1]);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn ack_wait_must_cover_a_fetch_and_its_deadline() {
    let Some((nats, stream, _prefix)) = setup("ackwait").await else {
        return;
    };
    // A 1 s ack wait covers a 300 ms fetch plus 600 ms requests (the shared
    // connection), not plus 1 s requests.
    let slow = Nats::connect(NatsConfig {
        request_timeout: Duration::from_secs(1),
        ..NatsConfig::new([url().unwrap()])
    })
    .await
    .unwrap();
    let config = JetStreamConsumerConfig {
        ack_wait: Duration::from_secs(1),
        ..fast(&stream, "billing")
    };
    let bus = || EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(1))).unwrap();
    let dead = || Arc::new(MemoryDeadLetters::new(1));
    let refused = JetStreamConsumer::new(slow.clone(), bus(), dead(), config.clone()).await;
    assert!(matches!(refused, Err(fox_events::EventError::Invalid(_))));
    // Refused before anything was created on the server.
    let raw = async_nats::jetstream::new(async_nats::connect(url().unwrap()).await.unwrap());
    let created = raw
        .get_stream(&stream)
        .await
        .unwrap()
        .get_consumer::<async_nats::jetstream::consumer::pull::Config>("billing")
        .await;
    assert!(created.is_err(), "the bad consumer reached the server");
    JetStreamConsumer::new(nats.clone(), bus(), dead(), config)
        .await
        .unwrap();
    slow.close().await.unwrap();
    nats.close().await.unwrap();
}

#[tokio::test]
async fn a_detached_batch_dead_letters_only_last_deliveries_once() {
    let Some((nats, stream, prefix)) = setup("detached").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1, 2, 3]).await;
    let own = Nats::connect(NatsConfig {
        request_timeout: Duration::from_millis(600),
        ..NatsConfig::new([url().unwrap()])
    })
    .await
    .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let closer = Arc::new(Mutex::new(Some(own.clone())));
    let handled = seen.clone();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        let closer = closer.lock().unwrap().take();
        let handled = handled.clone();
        async move {
            if let Some(closer) = closer {
                closer.close().await.unwrap();
            }
            handled.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    // Every message is on its last delivery: once an acknowledgement
    // fails, the unsettled rest would be lost, so it is dead-lettered.
    let config = JetStreamConsumerConfig {
        ack_wait: Duration::from_secs(1),
        max_deliver: 1,
        ..fast(&stream, "billing")
    };
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let mut first = JetStreamConsumer::new(own, bus.clone(), dead.clone(), config.clone())
        .await
        .unwrap();
    assert!(first.poll_once().await.is_err());
    // After the redelivery time nothing comes back, so nothing is
    // dead-lettered or handled twice.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let mut second = JetStreamConsumer::new(nats.clone(), bus, dead.clone(), config)
        .await
        .unwrap();
    assert_eq!(second.poll_once().await.unwrap(), 0);
    let mut ids: Vec<u64> = seen.lock().unwrap().clone();
    let letters = dead.take();
    assert!(!letters.is_empty());
    assert!(letters.iter().all(|letter| letter.reason == "max_deliver"));
    ids.extend(
        letters
            .iter()
            .map(|letter| letter.envelope.payload["id"].as_u64().unwrap()),
    );
    ids.sort_unstable();
    assert_eq!(ids, vec![1, 2, 3]);
    nats.close().await.unwrap();
}

#[tokio::test]
async fn shutdown_still_delivers_last_deliveries_to_an_open_bus() {
    let Some((nats, stream, prefix)) = setup("drain").await else {
        return;
    };
    publish_orders(&nats, &prefix, &[1, 2]).await;
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let stop = Arc::new(Mutex::new(Some(stop)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8))).unwrap();
    let handled = seen.clone();
    bus.subscribe("billing", move |order: OrderPlaced, _| {
        // Shutdown is asked while the first envelope is handled.
        if let Some(stop) = stop.lock().unwrap().take() {
            let _ = stop.send(());
        }
        let handled = handled.clone();
        async move {
            handled.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap();
    let dead = Arc::new(MemoryDeadLetters::new(8));
    let consumer = JetStreamConsumer::new(
        nats.clone(),
        bus,
        dead.clone(),
        JetStreamConsumerConfig {
            max_deliver: 1,
            ..fast(&stream, "billing")
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        consumer.run(async {
            let _ = shutdown.await;
        }),
    )
    .await
    .unwrap();
    // Both were on their last delivery: the second is still handled rather
    // than dead-lettered.
    assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    assert!(dead.is_empty());
    nats.close().await.unwrap();
}
