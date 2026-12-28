//! The `events` plugin with the `sql` and `redis` plugins in a served app.
//!
//! The rollback test runs offline. The others need real services and return
//! at once unless their variables are set: `FOX_IT_POSTGRES=1` with
//! `FOX_IT_POSTGRES_URL`, `FOX_IT_MYSQL=1` with `FOX_IT_MYSQL_URL`, or
//! `FOX_IT_REDIS=1` (`FOX_IT_REDIS_URL` overrides `redis://127.0.0.1:6379`).

use fox_events::{
    Event,
    plugin::{EventsPlugin, EventsPluginConfig},
};
use serde::{Deserialize, Serialize};
use std::{
    net::SocketAddr,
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

type Seen = Arc<Mutex<Vec<u64>>>;

#[allow(dead_code)]
fn unique() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    (nanos % 1_000_000_000_000) as u64
}

/// An events plugin whose `billing` subscriber records order ids.
#[allow(dead_code)]
fn events(seen: &Seen) -> EventsPlugin {
    let seen = seen.clone();
    EventsPlugin::new(
        EventsPluginConfig::default(),
        Arc::new(fox_events::MemoryDeadLetters::new(8)),
    )
    .unwrap()
    .subscribe("billing", move |order: OrderPlaced, _| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(order.id);
            Ok(())
        }
    })
    .unwrap()
}

#[allow(dead_code)]
fn server_config() -> fox_framework::ServerConfig {
    fox_framework::ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_secs(5),
        ..fox_framework::ServerConfig::default()
    }
}

/// Serve `app`, `POST /orders`, wait until `id` was handled, shut down.
#[allow(dead_code)]
async fn place_and_wait(app: fox_framework::App, seen: &Seen, id: u64) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            b"POST /orders HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !seen.lock().unwrap().contains(&id) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the event never reached the subscriber");
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .expect("shutdown deadline exceeded")
        .unwrap()
        .unwrap();
}

/// A failed start rolls back the started plugins in reverse order: the
/// probe, which depends on `sql`, stops while the pool is still open, and
/// the pool is closed afterwards.
#[cfg(all(feature = "postgres", feature = "redis"))]
#[tokio::test]
async fn a_failed_start_rolls_back_in_reverse_order() {
    use fox_framework::{
        FoxFactory, ServerConfig,
        plugins::{
            BoxFuture, Plugin, PluginError, PluginRegistrar, PluginState, ShutdownContext,
            StartContext, Started,
        },
    };
    use fox_redis::{
        RedisConfig,
        plugin::{RedisPlugin, RedisPluginConfig},
    };
    use fox_sql::{
        PgDatabase, SqlConfig,
        plugin::{Connect, Readiness, SqlPlugin, SqlPluginConfig},
    };

    #[derive(Default)]
    struct Probe {
        db: Mutex<Option<Arc<Started<PgDatabase>>>>,
        closed_at_shutdown: Mutex<Option<bool>>,
    }

    struct ProbePlugin(Arc<Probe>);

    impl Plugin for ProbePlugin {
        fn name(&self) -> &'static str {
            "probe"
        }
        fn version(&self) -> &'static str {
            "1.0.0"
        }
        fn depends_on(&self) -> &'static [&'static str] {
            &["sql"]
        }
        fn register(&self, _app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
            Ok(())
        }
        fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
            Box::pin(async move {
                *self.0.db.lock().unwrap() = Some(ctx.service::<Started<PgDatabase>>()?);
                Ok(())
            })
        }
        fn shutdown<'a>(
            &'a self,
            _ctx: &'a ShutdownContext,
        ) -> BoxFuture<'a, Result<(), PluginError>> {
            Box::pin(async move {
                let db = self.0.db.lock().unwrap().clone().unwrap();
                *self.0.closed_at_shutdown.lock().unwrap() =
                    Some(db.get().unwrap().pool().is_closed());
                Ok(())
            })
        }
    }

    let probe = Arc::new(Probe::default());
    let sql = SqlPlugin::<fox_sql::sqlx::Postgres>::new(SqlPluginConfig {
        connect: Connect::Lazy,
        readiness: Readiness::Off,
        ..SqlPluginConfig::new(SqlConfig::new("postgres://app:secret@127.0.0.1:1/app"))
    })
    .unwrap();
    let mut redis = RedisPluginConfig::new(RedisConfig::new("redis://127.0.0.1:1", "fox-test:"));
    redis.start_timeout = Duration::from_millis(500);
    redis.redis.connect_timeout = Duration::from_millis(100);
    let seen = Seen::default();
    let dispatcher = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(sql)
        .unwrap()
        .plugin(ProbePlugin(probe.clone()))
        .unwrap()
        .plugin(events(&seen))
        .unwrap()
        .plugin(RedisPlugin::new(redis).unwrap())
        .unwrap()
        .into_dispatcher();
    let error = dispatcher.start().await.unwrap_err();
    assert_eq!(error.plugin(), Some("redis"));
    let states: Vec<_> = dispatcher
        .plugins()
        .plugins
        .iter()
        .map(|plugin| (plugin.name.clone(), plugin.state))
        .collect();
    assert_eq!(
        states,
        [
            ("sql".to_owned(), PluginState::Stopped),
            ("probe".to_owned(), PluginState::Stopped),
            ("events".to_owned(), PluginState::Stopped),
            ("redis".to_owned(), PluginState::Failed),
        ]
    );
    assert_eq!(*probe.closed_at_shutdown.lock().unwrap(), Some(false));
    let db = probe.db.lock().unwrap().clone().unwrap();
    assert!(db.get().unwrap().pool().is_closed());
}

/// The outbox relay of a served app: `POST /orders` enqueues in a
/// transaction, the relay publishes to the bus, the subscriber sees it.
#[cfg(feature = "outbox")]
macro_rules! outbox_suite {
    ($name:ident, $feature:literal, $driver:ty, $database:ty, $enabled:literal, $url:literal) => {
        #[cfg(feature = $feature)]
        #[tokio::test]
        async fn $name() {
            use fox_events::{
                Envelope,
                outbox::{Outbox, OutboxConfig},
                plugin::OutboxTable,
            };
            use fox_framework::{FoxFactory, HttpError, Method, plugins::Started, text};
            use fox_sql::{
                SqlConfig,
                plugin::{SqlPlugin, SqlPluginConfig},
            };

            if std::env::var($enabled).as_deref() != Ok("1") {
                eprintln!(concat!(
                    "skipped: set ",
                    $enabled,
                    "=1 and ",
                    $url,
                    " to run"
                ));
                return;
            }
            let url = std::env::var($url).expect($url);
            let seen = Seen::default();
            let id = unique();
            let outbox = OutboxConfig {
                table: format!("fox_outbox_plugin_{id}"),
                poll_interval: Duration::from_millis(20),
                ..OutboxConfig::default()
            };
            let events = events(&seen)
                .relay_outbox::<$driver>(outbox, OutboxTable::Install)
                .unwrap();
            let app = FoxFactory::create(server_config())
                .unwrap()
                .plugin(
                    SqlPlugin::<$driver>::new(SqlPluginConfig::new(SqlConfig::new(url))).unwrap(),
                )
                .unwrap()
                .plugin(events)
                .unwrap()
                .route(Method::POST, "/orders", move |request| async move {
                    let db = request.service::<Started<$database>>()?.get()?.clone();
                    let outbox = request
                        .service::<Started<Outbox<$driver>>>()?
                        .get()?
                        .clone();
                    let envelope = Envelope::new(&OrderPlaced { id })
                        .map_err(|_| HttpError::internal("envelope"))?;
                    db.transaction("place_order", move |tx| {
                        Box::pin(async move {
                            outbox.enqueue(tx, &envelope).await?;
                            Ok::<_, fox_sql::SqlError>(())
                        })
                    })
                    .await
                    .map_err(|_| HttpError::internal("database unavailable"))?;
                    Ok(text("placed"))
                })
                .unwrap();
            let info = app.plugins();
            assert_eq!(info.plugins[1].depends_on, ["sql"]);
            place_and_wait(app, &seen, id).await;
        }
    };
}

#[cfg(feature = "outbox")]
outbox_suite!(
    outbox_relay_postgres,
    "postgres",
    fox_sql::sqlx::Postgres,
    fox_sql::PgDatabase,
    "FOX_IT_POSTGRES",
    "FOX_IT_POSTGRES_URL"
);

#[cfg(feature = "outbox")]
outbox_suite!(
    outbox_relay_mysql,
    "mysql",
    fox_sql::sqlx::MySql,
    fox_sql::MySqlDatabase,
    "FOX_IT_MYSQL",
    "FOX_IT_MYSQL_URL"
);

/// A Redis Streams consumer of a served app: `POST /orders` appends to the
/// stream, the consumer feeds the bus, the subscriber sees it.
#[cfg(feature = "redis")]
#[tokio::test]
async fn redis_stream_consumer_feeds_the_bus() {
    use fox_events::{
        Envelope, Publisher,
        redis::{RedisStreamPublisher, StreamConsumerConfig},
    };
    use fox_framework::{FoxFactory, HttpError, Method, plugins::Started, text};
    use fox_redis::{
        Redis, RedisConfig,
        plugin::{RedisPlugin, RedisPluginConfig},
    };

    if std::env::var("FOX_IT_REDIS").as_deref() != Ok("1") {
        return;
    }
    let url = std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let id = unique();
    let redis = RedisConfig::new(url, format!("fox-it:events-plugin:{id}:"));
    let seen = Seen::default();
    let events = events(&seen)
        .consume_redis_stream(StreamConsumerConfig {
            block: Duration::from_millis(100),
            ..StreamConsumerConfig::new("orders", "billing", "billing-1")
        })
        .unwrap();
    let app = FoxFactory::create(server_config())
        .unwrap()
        .plugin(RedisPlugin::new(RedisPluginConfig::new(redis)).unwrap())
        .unwrap()
        .plugin(events)
        .unwrap()
        .route(Method::POST, "/orders", move |request| async move {
            let redis = request.service::<Started<Redis>>()?.get()?.clone();
            let publisher = RedisStreamPublisher::new(redis, "orders", 1000)
                .map_err(|_| HttpError::internal("stream"))?;
            let envelope =
                Envelope::new(&OrderPlaced { id }).map_err(|_| HttpError::internal("envelope"))?;
            publisher
                .publish(&envelope)
                .await
                .map_err(|_| HttpError::internal("redis unavailable"))?;
            Ok(text("placed"))
        })
        .unwrap();
    assert_eq!(app.plugins().plugins[1].depends_on, ["redis"]);
    place_and_wait(app, &seen, id).await;
}
