//! Outbox tests against real databases. PostgreSQL runs with
//! `FOX_IT_POSTGRES=1` and `FOX_IT_POSTGRES_URL`, MySQL/MariaDB with
//! `FOX_IT_MYSQL=1` and `FOX_IT_MYSQL_URL`; otherwise each test returns
//! immediately. Every test uses its own table.
#![cfg(feature = "outbox")]

use fox_events::{
    BoxFuture, BusConfig, Envelope, Event, EventBus, EventError, MemoryDeadLetters, Publisher,
    outbox::{OutboxConfig, RelayReport},
};
use fox_framework::resilience::RetryConfig;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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

/// Records what it publishes; can be told to fail or to be slow.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<Envelope>>,
    failing: AtomicBool,
    slow: AtomicBool,
}

impl Publisher for Recorder {
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async move {
            if self.slow.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            if self.failing.load(Ordering::SeqCst) {
                return Err(EventError::Backend("broker down".into()));
            }
            self.seen.lock().unwrap().push(envelope.clone());
            Ok(())
        })
    }
}

fn table(test: &str) -> OutboxConfig {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    OutboxConfig {
        table: format!("fox_outbox_{test}_{}", nanos % 1_000_000_000_000),
        batch_size: 10,
        poll_interval: Duration::from_millis(20),
        publish_timeout: Duration::from_secs(2),
        retry: RetryConfig {
            max_attempts: 2,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(1),
            multiplier: 1.0,
            max_elapsed: None,
            seed: Some(1),
        },
    }
}

macro_rules! suite {
    ($module:ident, $feature:literal, $driver:ty, $flag:literal, $url:literal, $insert:literal, $orders:literal) => {
        #[cfg(feature = $feature)]
        mod $module {
            use super::*;
            use fox_events::outbox::Outbox;
            use fox_sql::{Database, SqlConfig, SqlError, sqlx};

            async fn database() -> Option<Database<$driver>> {
                if std::env::var($flag).as_deref() != Ok("1") {
                    eprintln!("skipped: set {} and {}", $flag, $url);
                    return None;
                }
                let url = std::env::var($url).expect($url);
                Some(
                    Database::<$driver>::connect(SqlConfig::new(url))
                        .await
                        .unwrap(),
                )
            }

            async fn place(
                db: &Database<$driver>,
                outbox: &Outbox<$driver>,
                envelope: Envelope,
                commit: bool,
            ) -> Result<bool, SqlError> {
                let writer = outbox.clone();
                let orders = format!("{}_orders", outbox.config().table);
                let outcome = db
                    .transaction("place_order", move |tx| {
                        Box::pin(async move {
                            sqlx::query(sqlx::AssertSqlSafe(format!($insert, orders)))
                                .bind(envelope.decode::<OrderPlaced>().unwrap().id as i64)
                                .execute(&mut **tx)
                                .await?;
                            let inserted = writer.enqueue(tx, &envelope).await?;
                            if commit {
                                Ok(inserted)
                            } else {
                                Err(SqlError::Invalid {
                                    field: "test",
                                    reason: "roll back",
                                })
                            }
                        })
                    })
                    .await;
                outcome
            }

            async fn setup(test: &str) -> Option<(Database<$driver>, Outbox<$driver>)> {
                let db = database().await?;
                let outbox = Outbox::new(db.clone(), table(test)).unwrap();
                outbox.install().await.unwrap();
                // Installing twice is harmless.
                outbox.install().await.unwrap();
                let orders = format!("{}_orders", outbox.config().table);
                db.run("create_orders", |pool| {
                    let sql = format!($orders, orders);
                    async move { sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await }
                })
                .await
                .unwrap();
                Some((db, outbox))
            }

            #[tokio::test]
            async fn committed_envelopes_are_published_once_and_rolled_back_ones_never() {
                let Some((db, outbox)) = setup("commit").await else {
                    return;
                };
                assert!(outbox.schema().contains("CREATE TABLE IF NOT EXISTS"));
                let first = Envelope::new(&OrderPlaced { id: 1 })
                    .unwrap()
                    .with_id("order-1-placed")
                    .unwrap();
                assert!(place(&db, &outbox, first.clone(), true).await.unwrap());
                assert!(
                    place(
                        &db,
                        &outbox,
                        Envelope::new(&OrderPlaced { id: 2 }).unwrap(),
                        false
                    )
                    .await
                    .is_err()
                );
                // Same idempotency key in another committed transaction: ignored.
                let again = Envelope::new(&OrderPlaced { id: 3 })
                    .unwrap()
                    .with_id("order-1-placed")
                    .unwrap();
                assert!(!place(&db, &outbox, again, true).await.unwrap());
                assert_eq!(outbox.pending().await.unwrap(), 1);

                let recorder = Arc::new(Recorder::default());
                let report = outbox.relay_once(recorder.clone()).await.unwrap();
                assert_eq!(
                    report,
                    RelayReport {
                        claimed: 1,
                        published: 1,
                        retried: 0,
                        failed: 0
                    }
                );
                let seen = recorder.seen.lock().unwrap().clone();
                assert_eq!(seen, [first]);
                assert_eq!(
                    outbox.relay_once(recorder.clone()).await.unwrap().claimed,
                    0
                );
                assert_eq!(outbox.pending().await.unwrap(), 0);
                assert_eq!(outbox.purge(Duration::ZERO, 100).await.unwrap(), 1);
            }

            #[tokio::test]
            async fn failed_publishes_back_off_then_fail_permanently() {
                let Some((db, outbox)) = setup("retry").await else {
                    return;
                };
                place(
                    &db,
                    &outbox,
                    Envelope::new(&OrderPlaced { id: 1 }).unwrap(),
                    true,
                )
                .await
                .unwrap();
                let recorder = Arc::new(Recorder::default());
                recorder.failing.store(true, Ordering::SeqCst);
                let report = outbox.relay_once(recorder.clone()).await.unwrap();
                assert_eq!((report.retried, report.failed), (1, 0));
                tokio::time::sleep(Duration::from_millis(20)).await;
                let report = outbox.relay_once(recorder.clone()).await.unwrap();
                assert_eq!((report.retried, report.failed), (0, 1));
                // Failed rows are left for an operator, not retried.
                recorder.failing.store(false, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                assert_eq!(
                    outbox.relay_once(recorder.clone()).await.unwrap().claimed,
                    0
                );
                assert_eq!(outbox.pending().await.unwrap(), 0);
                assert!(recorder.seen.lock().unwrap().is_empty());
            }

            #[tokio::test]
            async fn concurrent_relays_skip_locked_rows() {
                let Some((db, outbox)) = setup("skip").await else {
                    return;
                };
                for id in 0..15 {
                    place(
                        &db,
                        &outbox,
                        Envelope::new(&OrderPlaced { id }).unwrap(),
                        true,
                    )
                    .await
                    .unwrap();
                }
                let recorder = Arc::new(Recorder::default());
                recorder.slow.store(true, Ordering::SeqCst);
                let (a, b) = tokio::join!(
                    outbox.relay_once(recorder.clone()),
                    outbox.relay_once(recorder.clone())
                );
                let (a, b) = (a.unwrap(), b.unwrap());
                // The second relay skipped the first relay's locked batch.
                assert_eq!(a.published + b.published, 15);
                let mut ids: Vec<_> = recorder
                    .seen
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|envelope| envelope.id.clone())
                    .collect();
                ids.sort();
                ids.dedup();
                assert_eq!(ids.len(), 15, "nothing published twice");
            }

            #[tokio::test]
            async fn the_relay_feeds_the_bus_until_shutdown() {
                let Some((db, outbox)) = setup("bus").await else {
                    return;
                };
                let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(8)))
                    .unwrap();
                let handled = Arc::new(AtomicUsize::new(0));
                let counter = handled.clone();
                bus.subscribe("billing", move |_: OrderPlaced, _| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                })
                .unwrap();
                for id in 0..25 {
                    place(
                        &db,
                        &outbox,
                        Envelope::new(&OrderPlaced { id }).unwrap(),
                        true,
                    )
                    .await
                    .unwrap();
                }
                let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
                let relay = tokio::spawn({
                    let outbox = outbox.clone();
                    let bus = bus.clone();
                    async move {
                        outbox
                            .run(Arc::new(bus), async {
                                let _ = stopped.await;
                            })
                            .await
                    }
                });
                for _ in 0..200 {
                    if handled.load(Ordering::SeqCst) == 25 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(handled.load(Ordering::SeqCst), 25);
                stop.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(5), relay)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(outbox.pending().await.unwrap(), 0);
                bus.shutdown().await.unwrap();
            }
        }
    };
}

suite!(
    postgres,
    "postgres",
    fox_sql::sqlx::Postgres,
    "FOX_IT_POSTGRES",
    "FOX_IT_POSTGRES_URL",
    "INSERT INTO {} (id) VALUES ($1)",
    "CREATE TABLE IF NOT EXISTS {} (id BIGINT PRIMARY KEY)"
);

suite!(
    mysql,
    "mysql",
    fox_sql::sqlx::MySql,
    "FOX_IT_MYSQL",
    "FOX_IT_MYSQL_URL",
    "INSERT INTO {} (id) VALUES (?)",
    "CREATE TABLE IF NOT EXISTS {} (id BIGINT PRIMARY KEY)"
);
