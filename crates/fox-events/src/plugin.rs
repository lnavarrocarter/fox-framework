//! The `events` plugin (feature `plugin`): one [`EventBus`] with its
//! subscriptions, optional outbox relay and Redis Streams consumers, started
//! in `start` and drained in `shutdown`.
//!
//! It follows the plugin ADR (`docs/en/plugins.md`): an explicit
//! [`EventsPluginConfig`] checked in [`EventsPlugin::new`], subscriptions
//! declared on the plugin and checked when declared, no I/O in `register`.
//! The bus exists before `start`, so handlers read it directly as an
//! [`EventBus`] service:
//!
//! ```no_run
//! use fox_events::{Event, EventBus, LogDeadLetters, plugin::{EventsPlugin, EventsPluginConfig}};
//! use fox_framework::{FoxFactory, HttpError, Method, ServerConfig, text};
//! use std::sync::Arc;
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct OrderPlaced { id: u64 }
//! impl Event for OrderPlaced {
//!     const NAME: &'static str = "order.placed";
//!     const VERSION: u32 = 1;
//! }
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let events = EventsPlugin::new(EventsPluginConfig::default(), Arc::new(LogDeadLetters))?
//!     .subscribe("billing", |order: OrderPlaced, _envelope| async move {
//!         println!("bill order {}", order.id);
//!         Ok(())
//!     })?;
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .plugin(events)?
//!     .route(Method::POST, "/orders", |request| async move {
//!         let bus = request.service::<EventBus>()?;
//!         bus.publish(&OrderPlaced { id: 7 })
//!             .await
//!             .map_err(|_| HttpError::internal("event bus unavailable"))?;
//!         Ok(text("placed"))
//!     })?;
//! let server = app.bind().await?; // subscribes
//! server.serve_until(fox_framework::shutdown_signal()).await?; // drains the queues
//! # Ok(()) }
//! ```
//!
//! With the outbox ([`EventsPlugin::relay_outbox`]) the plugin depends on
//! the `sql` plugin of `fox-sql`; with Redis Streams
//! ([`EventsPlugin::consume_redis_stream`]) on the `redis` plugin of
//! `fox-redis`. Register those first.

use crate::{
    BoxFuture, BusConfig, DeadLetterSink, Envelope, Event, EventBus, EventError, HandlerError,
    TARGET, envelope::check_name,
};
use fox_framework::plugins::{Plugin, PluginError, PluginRegistrar, ShutdownContext, StartContext};
use std::{
    collections::HashSet,
    fmt,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle};

#[cfg(feature = "outbox")]
pub use outbox::{OutboxDriver, OutboxTable};

/// The plugin's name, unique among an app's plugins.
pub const NAME: &str = "events";

/// Name of the `fox-sql` plugin, which [`EventsPlugin::relay_outbox`]
/// depends on (`fox_sql::plugin::NAME`).
pub const SQL_PLUGIN: &str = "sql";

/// Name of the `fox-redis` plugin, which
/// [`EventsPlugin::consume_redis_stream`] depends on
/// (`fox_redis::plugin::NAME`).
pub const REDIS_PLUGIN: &str = "redis";

/// The longest [`EventsPluginConfig::start_timeout`] accepted: 10 minutes.
pub const MAX_START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Most subscriptions one plugin declares.
pub const MAX_SUBSCRIPTIONS: usize = 1024;

/// Most Redis Streams consumers one plugin runs.
pub const MAX_CONSUMERS: usize = 64;

/// What the plugin needs, built by the application. Nothing here reads the
/// environment.
#[derive(Clone, Debug)]
pub struct EventsPluginConfig {
    /// The bus limits. Its `shutdown_timeout` bounds the drain, within the
    /// server's shutdown deadline.
    pub bus: BusConfig,
    /// Deadline of `start` (outbox table creation and consumer groups
    /// included); 1 ms to [`MAX_START_TIMEOUT`]; default 30 s.
    pub start_timeout: Duration,
}

impl Default for EventsPluginConfig {
    fn default() -> Self {
        Self {
            bus: BusConfig::default(),
            start_timeout: Duration::from_secs(30),
        }
    }
}

impl EventsPluginConfig {
    /// Check every bound documented on the fields, including the bus's.
    pub fn validate(&self) -> Result<(), EventError> {
        self.bus.validate()?;
        if self.start_timeout < Duration::from_millis(1) || self.start_timeout > MAX_START_TIMEOUT {
            return Err(EventError::Invalid(
                "start_timeout must be between 1 ms and 10 min",
            ));
        }
        Ok(())
    }
}

type Subscribe = Box<dyn Fn(&EventBus) -> Result<(), EventError> + Send + Sync>;

/// Work that runs beside the bus until shutdown: the outbox relay or a
/// Redis Streams consumer.
trait Worker: Send + Sync + 'static {
    /// Provide the worker's services. No I/O.
    fn register(&self, _app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        Ok(())
    }

    /// Prepare the work (tables, consumer groups) and return it, not yet
    /// spawned. It must return once `stop` resolves.
    fn prepare<'a>(
        &'a self,
        ctx: &'a StartContext,
        bus: &'a EventBus,
        stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'a, Result<BoxFuture<'static, ()>, PluginError>>;
}

/// The plugin. It provides the [`EventBus`] as a service, subscribes the
/// declared handlers and starts its relay and consumers in `start`, and in
/// `shutdown` stops them before draining the bus.
pub struct EventsPlugin {
    config: EventsPluginConfig,
    bus: EventBus,
    subscriptions: Vec<Subscribe>,
    declared: HashSet<(String, &'static str)>,
    workers: Vec<Box<dyn Worker>>,
    outbox: bool,
    consumers: usize,
    stop: watch::Sender<bool>,
    /// Each worker's task; `false` when the worker panicked.
    running: Mutex<Vec<JoinHandle<bool>>>,
}

impl fmt::Debug for EventsPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventsPlugin")
            .field("config", &self.config)
            .field("subscriptions", &self.subscriptions.len())
            .field("outbox", &self.outbox)
            .field("consumers", &self.consumers)
            .finish_non_exhaustive()
    }
}

impl EventsPlugin {
    /// Validate `config` and build the plugin and its bus, which sends
    /// envelopes that exhaust their retries to `dead_letters`. Nothing runs
    /// yet.
    pub fn new(
        config: EventsPluginConfig,
        dead_letters: Arc<dyn DeadLetterSink>,
    ) -> Result<Self, EventError> {
        config.validate()?;
        let bus = EventBus::new(config.bus.clone(), dead_letters)?;
        Ok(Self {
            config,
            bus,
            subscriptions: Vec::new(),
            declared: HashSet::new(),
            workers: Vec::new(),
            outbox: false,
            consumers: 0,
            stop: watch::channel(false).0,
            running: Mutex::new(Vec::new()),
        })
    }

    /// Handle events of type `E` as `subscriber`, from `start` on, exactly
    /// like [`EventBus::subscribe`]. The name is checked now: it must be
    /// valid and unique per event.
    pub fn subscribe<E, H, Fut>(mut self, subscriber: &str, handler: H) -> Result<Self, EventError>
    where
        E: Event,
        H: Fn(E, Envelope) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        check_name(subscriber)?;
        if self.subscriptions.len() >= MAX_SUBSCRIPTIONS {
            return Err(EventError::Invalid("at most 1024 subscriptions per plugin"));
        }
        if !self.declared.insert((subscriber.to_owned(), E::NAME)) {
            return Err(EventError::Invalid("a subscriber name is unique per event"));
        }
        let handler = Arc::new(handler);
        let subscriber = subscriber.to_owned();
        self.subscriptions.push(Box::new(move |bus: &EventBus| {
            let handler = handler.clone();
            bus.subscribe(&subscriber, move |event: E, envelope| {
                handler(event, envelope)
            })
        }));
        Ok(self)
    }

    /// The plugin names this one depends on, from what it runs.
    fn dependencies(&self) -> &'static [&'static str] {
        match (self.outbox, self.consumers > 0) {
            (false, false) => &[],
            (true, false) => &[SQL_PLUGIN],
            (false, true) => &[REDIS_PLUGIN],
            (true, true) => &[SQL_PLUGIN, REDIS_PLUGIN],
        }
    }

    /// Signal the workers, wait for them until `deadline`, then drain the
    /// bus within what is left. Every step runs; the first problem is
    /// returned.
    async fn stop(&self, deadline: std::time::Instant) -> Result<(), PluginError> {
        let mut problem = None;
        self.stop.send_replace(true);
        let running: Vec<_> = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect();
        for mut task in running {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match tokio::time::timeout(left, &mut task).await {
                Ok(Ok(true)) => {}
                // Logged when it panicked.
                Ok(Ok(false)) => {
                    problem.get_or_insert("an event worker panicked");
                }
                Ok(Err(_)) => {
                    tracing::error!(target: TARGET, "an event worker task failed");
                    problem.get_or_insert("an event worker task failed");
                }
                Err(_) => {
                    task.abort();
                    tracing::warn!(target: TARGET, "an event worker did not stop before the deadline");
                    problem.get_or_insert("an event worker did not stop before the deadline");
                }
            }
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, self.bus.shutdown()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(target: TARGET, error_type = error.kind(), "event bus did not drain");
                problem.get_or_insert("the event bus did not drain");
            }
            Err(_) => {
                tracing::warn!(target: TARGET, "event bus did not drain before the deadline");
                problem.get_or_insert("the event bus did not drain before the deadline");
            }
        }
        problem.map_or(Ok(()), |problem| Err(PluginError::new(problem)))
    }

    fn stopped(&self) -> BoxFuture<'static, ()> {
        let mut stop = self.stop.subscribe();
        Box::pin(async move {
            let _ = stop.wait_for(|stopped| *stopped).await;
        })
    }
}

/// Run `work`, logging a panic as soon as it happens; `false` if it did.
async fn supervised(work: BoxFuture<'static, ()>) -> bool {
    use futures_util::FutureExt as _;
    match std::panic::AssertUnwindSafe(work).catch_unwind().await {
        Ok(()) => true,
        Err(_) => {
            tracing::error!(
                target: TARGET,
                "an event worker panicked; it stays stopped and shutdown reports it"
            );
            false
        }
    }
}

impl Plugin for EventsPlugin {
    fn name(&self) -> &'static str {
        NAME
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// `sql` with the outbox relay, `redis` with Redis Streams consumers.
    fn depends_on(&self) -> &'static [&'static str] {
        self.dependencies()
    }

    fn start_timeout(&self) -> Duration {
        self.config.start_timeout
    }

    /// Provide the [`EventBus`] (and the outbox, if relayed). No I/O.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(Arc::new(self.bus.clone()))?;
        for worker in &self.workers {
            worker.register(app)?;
        }
        Ok(())
    }

    /// Prepare every worker (fallible I/O first), then subscribe the
    /// handlers and spawn the workers. On failure the bus is shut down
    /// before the error is returned.
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            let prepared = async {
                let mut work = Vec::with_capacity(self.workers.len());
                for worker in &self.workers {
                    work.push(worker.prepare(ctx, &self.bus, self.stopped()).await?);
                }
                for subscribe in &self.subscriptions {
                    subscribe(&self.bus).map_err(PluginError::new)?;
                }
                Ok::<_, PluginError>(work)
            }
            .await;
            match prepared {
                Ok(work) => {
                    let mut running = self
                        .running
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    running.extend(
                        work.into_iter()
                            .map(|work| ctx.runtime().spawn(supervised(work))),
                    );
                    Ok(())
                }
                Err(error) => {
                    // The start error is the one to report.
                    let _ = self.stop(ctx.deadline()).await;
                    Err(error)
                }
            }
        })
    }

    /// Stop the relay and consumers (each finishes its batch), then let the
    /// bus drain, all before the shutdown deadline.
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(self.stop(ctx.deadline()))
    }
}

#[cfg(feature = "outbox")]
mod outbox {
    use super::{EventsPlugin, Worker};
    use crate::{
        BoxFuture, EventBus, EventError, Publisher,
        outbox::{Outbox, OutboxConfig},
    };
    use fox_framework::plugins::{PluginError, PluginRegistrar, StartContext, Started};
    use fox_sql::{Database, Driver, SqlError};
    use std::{marker::PhantomData, sync::Arc};

    mod sealed {
        pub trait Sealed {}
    }

    /// A driver the outbox relay runs on: [`fox_sql::sqlx::Postgres`]
    /// (feature `postgres`) or [`fox_sql::sqlx::MySql`] (feature `mysql`).
    /// Sealed; the hidden methods are an implementation detail.
    pub trait OutboxDriver: Driver + sealed::Sealed {
        #[doc(hidden)]
        fn install(outbox: &Outbox<Self>) -> BoxFuture<'_, Result<(), SqlError>>;

        #[doc(hidden)]
        fn run(
            outbox: Outbox<Self>,
            publisher: Arc<dyn Publisher>,
            stop: BoxFuture<'static, ()>,
        ) -> BoxFuture<'static, ()>;
    }

    macro_rules! driver {
        ($driver:ty) => {
            impl sealed::Sealed for $driver {}

            impl OutboxDriver for $driver {
                fn install(outbox: &Outbox<Self>) -> BoxFuture<'_, Result<(), SqlError>> {
                    Box::pin(outbox.install())
                }

                fn run(
                    outbox: Outbox<Self>,
                    publisher: Arc<dyn Publisher>,
                    stop: BoxFuture<'static, ()>,
                ) -> BoxFuture<'static, ()> {
                    Box::pin(async move { outbox.run(publisher, stop).await })
                }
            }
        };
    }

    #[cfg(feature = "postgres")]
    driver!(fox_sql::sqlx::Postgres);
    #[cfg(feature = "mysql")]
    driver!(fox_sql::sqlx::MySql);

    /// Whether `start` creates the outbox table.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum OutboxTable {
        /// The table already exists (your migrations hold
        /// [`Outbox::schema`]).
        #[default]
        Existing,
        /// `start` runs [`Outbox::install`]. Each statement is atomic and
        /// `IF NOT EXISTS`, so a start dropped by its deadline leaves
        /// nothing half-applied that the next start does not finish. Use
        /// `Existing` and your migrations for anything beyond this table.
        Install,
    }

    struct Relay<D: OutboxDriver> {
        config: OutboxConfig,
        table: OutboxTable,
        outbox: Arc<Started<Outbox<D>>>,
        driver: PhantomData<fn() -> D>,
    }

    impl<D: OutboxDriver> Worker for Relay<D> {
        fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
            app.provide(self.outbox.clone())?;
            Ok(())
        }

        fn prepare<'a>(
            &'a self,
            ctx: &'a StartContext,
            bus: &'a EventBus,
            stop: BoxFuture<'static, ()>,
        ) -> BoxFuture<'a, Result<BoxFuture<'static, ()>, PluginError>> {
            Box::pin(async move {
                let db = ctx.service::<Started<Database<D>>>()?.get()?.clone();
                let outbox = Outbox::new(db, self.config.clone()).map_err(PluginError::new)?;
                if self.table == OutboxTable::Install {
                    D::install(&outbox).await.map_err(PluginError::new)?;
                }
                self.outbox.set(outbox.clone())?;
                let publisher: Arc<dyn Publisher> = Arc::new(bus.clone());
                Ok(D::run(outbox, publisher, stop))
            })
        }
    }

    impl EventsPlugin {
        /// Relay the outbox of the `sql` plugin's database to this bus,
        /// from `start` until shutdown, and provide the `Started<Outbox<D>>`
        /// service handlers enqueue into. Adds a
        /// dependency on the `sql` plugin, which must be registered first
        /// with the same driver. Once per plugin.
        pub fn relay_outbox<D: OutboxDriver>(
            mut self,
            config: OutboxConfig,
            table: OutboxTable,
        ) -> Result<Self, EventError> {
            config.validate()?;
            if self.outbox {
                return Err(EventError::Invalid("one outbox relay per plugin"));
            }
            self.outbox = true;
            self.workers.push(Box::new(Relay::<D> {
                config,
                table,
                outbox: Arc::new(Started::new()),
                driver: PhantomData,
            }));
            Ok(self)
        }
    }
}

#[cfg(feature = "redis")]
mod redis {
    use super::{EventsPlugin, MAX_CONSUMERS, Worker};
    use crate::{
        BoxFuture, EventBus, EventError,
        redis::{RedisStreamConsumer, StreamConsumerConfig},
    };
    use fox_framework::plugins::{PluginError, StartContext, Started};
    use fox_redis::Redis;

    struct Consumer {
        config: StreamConsumerConfig,
    }

    impl Worker for Consumer {
        fn prepare<'a>(
            &'a self,
            ctx: &'a StartContext,
            bus: &'a EventBus,
            stop: BoxFuture<'static, ()>,
        ) -> BoxFuture<'a, Result<BoxFuture<'static, ()>, PluginError>> {
            Box::pin(async move {
                let redis = ctx.service::<Started<Redis>>()?.get()?.clone();
                let consumer = RedisStreamConsumer::new(redis, bus.clone(), self.config.clone())
                    .await
                    .map_err(PluginError::new)?;
                Ok(Box::pin(consumer.run(stop)) as BoxFuture<'static, ()>)
            })
        }
    }

    impl EventsPlugin {
        /// Feed a Redis Streams consumer group of the `redis` plugin's
        /// client into this bus, from `start` until shutdown (the group is
        /// created in `start` if needed). Adds a dependency on the `redis`
        /// plugin, which must be registered first. Up to 64 per plugin.
        pub fn consume_redis_stream(
            mut self,
            config: StreamConsumerConfig,
        ) -> Result<Self, EventError> {
            config.validate()?;
            if self.consumers >= MAX_CONSUMERS {
                return Err(EventError::Invalid(
                    "at most 64 stream consumers per plugin",
                ));
            }
            self.consumers += 1;
            self.workers.push(Box::new(Consumer { config }));
            Ok(self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryDeadLetters;
    use fox_framework::{Bytes, FoxFactory, Method, ServerConfig, plugins::PluginState, text};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Placed {
        id: u64,
    }

    impl Event for Placed {
        const NAME: &'static str = "order.placed";
        const VERSION: u32 = 1;
    }

    fn plugin() -> EventsPlugin {
        EventsPlugin::new(
            EventsPluginConfig::default(),
            Arc::new(MemoryDeadLetters::new(8)),
        )
        .unwrap()
    }

    /// A relay whose work panics once it runs.
    struct Panicking;

    impl Worker for Panicking {
        fn prepare<'a>(
            &'a self,
            _ctx: &'a StartContext,
            _bus: &'a EventBus,
            _stop: BoxFuture<'static, ()>,
        ) -> BoxFuture<'a, Result<BoxFuture<'static, ()>, PluginError>> {
            Box::pin(async {
                let work: BoxFuture<'static, ()> = Box::pin(async {
                    panic!("relay panicked");
                });
                Ok(work)
            })
        }
    }

    #[tokio::test]
    async fn a_panicking_worker_fails_the_shutdown() {
        let mut events = plugin();
        events.workers.push(Box::new(Panicking));
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(events)
            .unwrap()
            .into_dispatcher();
        dispatcher.start().await.unwrap();
        tokio::task::yield_now().await;
        let error = dispatcher.shutdown().await.unwrap_err();
        let source = std::error::Error::source(&error).expect("the worker's error");
        assert!(
            source.to_string().contains("an event worker panicked"),
            "{source}"
        );
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Failed);
    }

    #[test]
    fn config_and_subscriptions_are_checked_up_front() {
        for start_timeout in [Duration::ZERO, MAX_START_TIMEOUT + Duration::from_millis(1)] {
            let config = EventsPluginConfig {
                start_timeout,
                ..EventsPluginConfig::default()
            };
            assert!(EventsPlugin::new(config, Arc::new(MemoryDeadLetters::new(1))).is_err());
        }
        let bus = BusConfig {
            queue_capacity: 0,
            ..BusConfig::default()
        };
        let config = EventsPluginConfig {
            bus,
            ..EventsPluginConfig::default()
        };
        assert!(EventsPlugin::new(config, Arc::new(MemoryDeadLetters::new(1))).is_err());

        let handler = |_: Placed, _| async { Ok(()) };
        assert!(plugin().subscribe("bad name", handler).is_err());
        let twice = plugin().subscribe("billing", handler).unwrap();
        assert!(twice.subscribe("billing", handler).is_err());
    }

    #[test]
    fn without_brokers_it_depends_on_nothing() {
        let app = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin())
            .unwrap();
        let info = &app.plugins().plugins[0];
        assert_eq!(info.name, NAME);
        assert!(info.depends_on.is_empty());
        assert_eq!(
            info.registered.services,
            [std::any::type_name::<EventBus>()]
        );
    }

    #[cfg(feature = "outbox")]
    #[test]
    fn the_outbox_relay_needs_the_sql_plugin_first() {
        #[cfg(feature = "postgres")]
        type D = fox_sql::sqlx::Postgres;
        #[cfg(not(feature = "postgres"))]
        type D = fox_sql::sqlx::MySql;
        let plugin = plugin()
            .relay_outbox::<D>(
                crate::outbox::OutboxConfig::default(),
                OutboxTable::Existing,
            )
            .unwrap();
        assert_eq!(plugin.depends_on(), [SQL_PLUGIN]);
        let error = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin)
            .err()
            .unwrap();
        assert!(matches!(
            error.kind(),
            fox_framework::plugins::PluginErrorKind::UnknownDependency { dependency } if dependency == SQL_PLUGIN
        ));
        let twice = self::plugin()
            .relay_outbox::<D>(
                crate::outbox::OutboxConfig::default(),
                OutboxTable::Existing,
            )
            .unwrap()
            .relay_outbox::<D>(
                crate::outbox::OutboxConfig::default(),
                OutboxTable::Existing,
            );
        assert!(twice.is_err());
    }

    #[cfg(all(feature = "outbox", feature = "redis"))]
    #[test]
    fn dependency_names_match_the_crates() {
        assert_eq!(SQL_PLUGIN, fox_sql::plugin::NAME);
        assert_eq!(REDIS_PLUGIN, fox_redis::plugin::NAME);
    }

    #[tokio::test]
    async fn starts_subscribes_serves_and_drains_on_shutdown() {
        let handled = Arc::new(AtomicU64::new(0));
        let seen = handled.clone();
        let plugin = plugin()
            .subscribe("billing", move |order: Placed, _| {
                let seen = seen.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    seen.fetch_add(order.id, Ordering::SeqCst);
                    Ok(())
                }
            })
            .unwrap();
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin)
            .unwrap()
            .route(Method::POST, "/orders", |request| async move {
                let bus = request.service::<EventBus>()?;
                bus.publish(&Placed { id: 5 })
                    .await
                    .map_err(|_| fox_framework::HttpError::internal("bus"))?;
                Ok(text("placed"))
            })
            .unwrap()
            .into_dispatcher();
        assert_eq!(
            dispatcher.plugins().plugins[0].state,
            PluginState::Registered
        );
        dispatcher.start().await.unwrap();
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Running);
        let mut request = http::Request::new(Bytes::new());
        *request.method_mut() = http::Method::POST;
        *request.uri_mut() = "/orders".parse().unwrap();
        let response = dispatcher
            .dispatch(request, "127.0.0.1:1".parse().unwrap())
            .await;
        assert_eq!(response.status(), 200);
        // Shutdown drains the queue: the slow handler has run when it returns.
        dispatcher.shutdown().await.unwrap();
        assert_eq!(handled.load(Ordering::SeqCst), 5);
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Stopped);
    }
}
