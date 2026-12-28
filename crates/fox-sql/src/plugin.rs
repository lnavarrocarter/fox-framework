//! The `sql` plugin (feature `plugin`): one [`Database`] pool opened in
//! `start` and closed in `shutdown`, with its readiness check, and
//! [`migrate`], the step that applies migrations before the app serves.
//!
//! It follows the plugin ADR (`docs/en/plugins.md`): an explicit
//! [`SqlPluginConfig`] checked by [`SqlPluginConfig::validate`] in
//! [`SqlPlugin::new`], no I/O in `register`, the pool in `start`. Handlers
//! read the pool as a [`Started<Database<D>>`] service:
//!
//! ```no_run
//! # #[cfg(feature = "postgres")]
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use fox_framework::{FoxFactory, Method, ServerConfig, plugins::Started, text};
//! use fox_sql::{
//!     PgDatabase, SqlConfig,
//!     plugin::{Migrations, SqlPlugin, SqlPluginConfig, migrate},
//!     sqlx::{self, Postgres},
//! };
//! use std::time::Duration;
//!
//! // The application reads the URL (from the environment, a file...).
//! let sql = SqlConfig::new("postgres://app:secret@db/app");
//! // Before serving and outside every plugin deadline: migrations are never
//! // cancelled by the plugin lifecycle.
//! migrate::<Postgres>(&sql, &Migrations::Dir("migrations".into()), Duration::from_secs(30)).await?;
//! let config = SqlPluginConfig::new(sql);
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .plugin(SqlPlugin::<Postgres>::new(config)?)?
//!     .route(Method::GET, "/users/count", |request| async move {
//!         let db = request.service::<Started<PgDatabase>>()?.get()?.clone();
//!         let count: i64 = db
//!             .run_idempotent("count_users", |pool| async move {
//!                 sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&pool).await
//!             })
//!             .await
//!             .map_err(|_| fox_framework::HttpError::internal("database unavailable"))?;
//!         Ok(text(count.to_string()))
//!     })?;
//! let server = app.bind().await?; // connects, or fails
//! server.serve_until(fox_framework::shutdown_signal()).await?; // closes the pool
//! # Ok(()) }
//! ```
//!
//! **Why migrations are not part of `start`.** Every plugin start has a
//! deadline, and a start that runs past it is dropped. Dropping a migration
//! midway can leave a half-applied schema: MySQL and MariaDB do not roll
//! DDL back. So the plugin never migrates; the application calls
//! [`migrate`] before `bind`, or runs it as a separate one-shot job, and the
//! migration runs to completion (bounded only by
//! [`SqlConfig::migration_timeout`], `None` by default).
//!
//! The plugin is named `sql` whatever the driver, so an app has one SQL
//! plugin; a second database is an ordinary [`Database`] opened by the app.

use crate::{Database, Driver, SqlConfig, SqlError, TARGET};
use fox_framework::{
    health::{CheckFuture, DEFAULT_CHECK_TIMEOUT, HealthCheck},
    plugins::{
        BoxFuture, Plugin, PluginError, PluginRegistrar, ShutdownContext, StartContext, Started,
    },
};
use sqlx::migrate::Migrator;
use std::{
    fmt,
    marker::PhantomData,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// The plugin's name, unique among an app's plugins. Plugins that need the
/// pool list it in [`Plugin::depends_on`].
pub const NAME: &str = "sql";

/// The longest [`SqlPluginConfig::start_timeout`] accepted: 10 minutes.
/// It also bounds the `connect_wait` of [`migrate`].
pub const MAX_START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// First pause between connection attempts in `start`; it doubles up to
/// [`MAX_RETRY_WAIT`].
pub const FIRST_RETRY_WAIT: Duration = Duration::from_millis(250);

/// Longest pause between connection attempts in `start`.
pub const MAX_RETRY_WAIT: Duration = Duration::from_secs(4);

/// When the pool opens its first connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Connect {
    /// `start` waits until one connection opens, retrying transient
    /// failures with backoff ([`FIRST_RETRY_WAIT`] doubling to
    /// [`MAX_RETRY_WAIT`]) until the start deadline. The app does not serve
    /// without its database.
    #[default]
    Eager,
    /// `start` builds the pool without connecting; connections open on
    /// first use. The app serves (and reports itself unready through the
    /// readiness check) while the database is down.
    Lazy,
}

/// The migrations [`migrate`] applies, with [`Database::migrate`]'s
/// guarantees.
#[derive(Clone)]
#[non_exhaustive]
pub enum Migrations {
    /// `<version>_<description>.sql` files read at runtime from this
    /// directory, as [`Database::migrate_dir`] does.
    Dir(PathBuf),
    /// A migrator compiled into the binary (`sqlx::migrate!`).
    Embedded(&'static Migrator),
}

impl fmt::Debug for Migrations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dir(path) => f.debug_tuple("Dir").field(path).finish(),
            Self::Embedded(migrator) => f
                .debug_struct("Embedded")
                .field("migrations", &migrator.iter().count())
                .finish(),
        }
    }
}

/// Whether the plugin adds the database readiness check, and how it counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Readiness {
    /// The app is unready while `SELECT 1` fails.
    #[default]
    Required,
    /// A failing `SELECT 1` only reports the app as degraded.
    Optional,
    /// No readiness check.
    Off,
}

/// What the plugin needs, built by the application. Nothing here reads the
/// environment.
#[derive(Clone, Debug)]
pub struct SqlPluginConfig {
    /// The pool settings; the URL is redacted from `Debug`. The readiness
    /// check is named after [`SqlConfig::health_check_name`] (default: the
    /// driver name).
    pub sql: SqlConfig,
    /// Deadline of `start`, connection retries included; 1 ms to
    /// [`MAX_START_TIMEOUT`]; default 30 s. Migrations are not part of
    /// `start`: see [`migrate`].
    pub start_timeout: Duration,
    /// When to connect; default [`Connect::Eager`].
    pub connect: Connect,
    /// The readiness check; default [`Readiness::Required`].
    pub readiness: Readiness,
}

impl SqlPluginConfig {
    /// Defaults for everything but the pool settings.
    pub fn new(sql: SqlConfig) -> Self {
        Self {
            sql,
            start_timeout: Duration::from_secs(30),
            connect: Connect::Eager,
            readiness: Readiness::Required,
        }
    }

    /// Check every bound documented on the fields, including the pool's.
    pub fn validate(&self) -> Result<(), SqlError> {
        self.sql.validate()?;
        if self.start_timeout < Duration::from_millis(1) || self.start_timeout > MAX_START_TIMEOUT {
            return Err(SqlError::invalid(
                "start_timeout",
                "must be between 1 ms and 10 minutes",
            ));
        }
        Ok(())
    }
}

/// Apply `migrations` to the database of `sql`, then close the connection.
/// Call it in `main` before `bind`, or as a separate one-shot job (a
/// Compose service the app waits for, a Kubernetes Job or Helm hook, a
/// systemd `ExecStartPre=`), never from a plugin's `start`.
///
/// Connecting retries transient failures with backoff ([`FIRST_RETRY_WAIT`]
/// doubling to [`MAX_RETRY_WAIT`]) for at most `connect_wait` (1 ms to
/// [`MAX_START_TIMEOUT`]). That wait is the only deadline this function
/// adds: once connected, the migration runs to completion or failure,
/// bounded only by [`SqlConfig::migration_timeout`] (`None` by default,
/// because cancelling DDL midway can leave a half-applied schema).
pub async fn migrate<D: Driver>(
    sql: &SqlConfig,
    migrations: &Migrations,
    connect_wait: Duration,
) -> Result<(), SqlError> {
    sql.validate()?;
    if connect_wait < Duration::from_millis(1) || connect_wait > MAX_START_TIMEOUT {
        return Err(SqlError::invalid(
            "connect_wait",
            "must be between 1 ms and 10 minutes",
        ));
    }
    if let Migrations::Dir(path) = migrations
        && path.as_os_str().is_empty()
    {
        return Err(SqlError::invalid(
            "migrations",
            "the directory must not be empty",
        ));
    }
    let db = connect::<D>(sql, Instant::now() + connect_wait).await?;
    let result = match migrations {
        Migrations::Dir(path) => db.migrate_dir(path).await,
        Migrations::Embedded(migrator) => db.migrate(migrator).await,
    };
    db.close().await;
    result
}

/// The plugin for driver `D` ([`sqlx::Postgres`] or [`sqlx::MySql`]). It
/// provides a [`Started<Database<D>>`] service, adds the readiness check
/// (unless [`Readiness::Off`]), opens the pool in `start` and
/// closes it in `shutdown`.
pub struct SqlPlugin<D: Driver> {
    config: SqlPluginConfig,
    db: Arc<Started<Database<D>>>,
    driver: PhantomData<fn() -> D>,
}

impl<D: Driver> fmt::Debug for SqlPlugin<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlPlugin")
            .field("system", &D::SYSTEM)
            .field("config", &self.config)
            .field("started", &self.db.is_set())
            .finish()
    }
}

impl<D: Driver> SqlPlugin<D> {
    /// Validate `config` and build the plugin. Nothing connects yet.
    pub fn new(config: SqlPluginConfig) -> Result<Self, SqlError> {
        config.validate()?;
        Ok(Self {
            config,
            db: Arc::new(Started::new()),
            driver: PhantomData,
        })
    }

    async fn open(&self, deadline: Instant) -> Result<Database<D>, SqlError> {
        if self.config.connect == Connect::Lazy {
            return Database::connect_lazy(self.config.sql.clone());
        }
        connect(&self.config.sql, deadline).await
    }
}

impl<D: Driver> Plugin for SqlPlugin<D> {
    fn name(&self) -> &'static str {
        NAME
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn start_timeout(&self) -> Duration {
        self.config.start_timeout
    }

    /// Provide the empty [`Started<Database<D>>`] and the readiness check.
    /// No I/O.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(self.db.clone())?;
        if self.config.readiness != Readiness::Off {
            app.health_check(PluginHealth {
                name: self
                    .config
                    .sql
                    .health_check_name
                    .clone()
                    .unwrap_or_else(|| D::SYSTEM.to_owned()),
                db: self.db.clone(),
                required: self.config.readiness == Readiness::Required,
            })?;
        }
        Ok(())
    }

    /// Open the pool, retrying until the start deadline unless lazy. Never
    /// migrates: see [`migrate`].
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            let db = self.open(ctx.deadline()).await.map_err(PluginError::new)?;
            self.db.set(db)
        })
    }

    /// Close every connection, waiting for checked-out ones until the
    /// shutdown deadline.
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            if let Ok(db) = self.db.get()
                && tokio::time::timeout(ctx.remaining(), db.close())
                    .await
                    .is_err()
            {
                tracing::warn!(
                    target: TARGET,
                    "the pool did not close before the shutdown deadline"
                );
                return Err(PluginError::new(
                    "the pool did not close before the shutdown deadline",
                ));
            }
            Ok(())
        })
    }
}

/// [`Database::connect`] until it succeeds, fails with a non-transient
/// error, or the next attempt would pass `deadline`.
async fn connect<D: Driver>(
    config: &SqlConfig,
    deadline: Instant,
) -> Result<Database<D>, SqlError> {
    let mut wait = FIRST_RETRY_WAIT;
    loop {
        match Database::<D>::connect(config.clone()).await {
            Ok(db) => return Ok(db),
            Err(error) if !error.is_transient() => return Err(error),
            Err(error) => {
                if Instant::now() + wait + config.acquire_timeout >= deadline {
                    return Err(error);
                }
                tracing::warn!(
                    target: TARGET,
                    error_type = error.kind(),
                    retry_in_ms = wait.as_millis() as u64,
                    "the database is not reachable yet"
                );
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(MAX_RETRY_WAIT);
            }
        }
    }
}

/// The readiness check over the pool `start` opens.
struct PluginHealth<D: Driver> {
    name: String,
    db: Arc<Started<Database<D>>>,
    required: bool,
}

impl<D: Driver> HealthCheck for PluginHealth<D> {
    fn name(&self) -> &str {
        &self.name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        DEFAULT_CHECK_TIMEOUT
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            let check = self.db.get()?.health_check();
            check.check().await
        })
    }
}

#[cfg(all(test, feature = "postgres"))]
mod tests {
    use super::*;
    use fox_framework::{FoxFactory, ServerConfig, plugins::PluginState};
    use sqlx::Postgres;

    const SECRET: &str = "s3cr3t-pass";

    fn config() -> SqlPluginConfig {
        SqlPluginConfig::new(SqlConfig::new(format!(
            "postgres://app:{SECRET}@127.0.0.1:1/app"
        )))
    }

    #[test]
    fn config_bounds_are_checked_up_front() {
        config().validate().unwrap();
        for start_timeout in [Duration::ZERO, MAX_START_TIMEOUT + Duration::from_millis(1)] {
            let config = SqlPluginConfig {
                start_timeout,
                ..config()
            };
            assert!(
                SqlPlugin::<Postgres>::new(config).is_err(),
                "{start_timeout:?}"
            );
        }
        let mut bad = config();
        bad.sql.max_connections = 0;
        assert!(SqlPlugin::<Postgres>::new(bad).is_err());
    }

    #[test]
    fn debug_and_snapshot_never_show_the_url() {
        let plugin = SqlPlugin::<Postgres>::new(config()).unwrap();
        let debug = format!("{plugin:?}");
        assert!(!debug.contains(SECRET), "{debug}");
        let app = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin)
            .unwrap();
        let snapshot = serde_json::to_string(&app.plugins()).unwrap();
        assert!(!snapshot.contains(SECRET), "{snapshot}");
        let info = &app.plugins().plugins[0];
        assert_eq!(info.name, NAME);
        assert_eq!(info.registered.health_checks, ["postgresql"]);
        assert_eq!(
            info.registered.services,
            [std::any::type_name::<Started<Database<Postgres>>>()]
        );
    }

    #[tokio::test]
    async fn migrate_checks_its_bounds_and_only_waits_to_connect() {
        let sql = config().sql;
        let dir = Migrations::Dir("migrations".into());
        for wait in [Duration::ZERO, MAX_START_TIMEOUT + Duration::from_millis(1)] {
            assert!(matches!(
                migrate::<Postgres>(&sql, &dir, wait).await,
                Err(SqlError::Invalid {
                    field: "connect_wait",
                    ..
                })
            ));
        }
        assert!(matches!(
            migrate::<Postgres>(&sql, &Migrations::Dir("".into()), Duration::from_secs(1)).await,
            Err(SqlError::Invalid {
                field: "migrations",
                ..
            })
        ));
        let mut sql = sql;
        sql.acquire_timeout = Duration::from_millis(100);
        let started = Instant::now();
        let error = migrate::<Postgres>(&sql, &dir, Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!error.to_string().contains(SECRET), "{error}");
    }

    #[tokio::test]
    async fn a_lazy_pool_starts_and_stops_without_the_database() {
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(
                SqlPlugin::<Postgres>::new(SqlPluginConfig {
                    connect: Connect::Lazy,
                    readiness: Readiness::Off,
                    ..config()
                })
                .unwrap(),
            )
            .unwrap()
            .into_dispatcher();
        assert_eq!(
            dispatcher.plugins().plugins[0].state,
            PluginState::Registered
        );
        dispatcher.start().await.unwrap();
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Running);
        dispatcher.shutdown().await.unwrap();
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Stopped);
    }

    #[tokio::test]
    async fn an_unreachable_database_fails_start_within_the_deadline() {
        let mut config = config();
        config.start_timeout = Duration::from_millis(800);
        config.sql.acquire_timeout = Duration::from_millis(100);
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(SqlPlugin::<Postgres>::new(config).unwrap())
            .unwrap()
            .into_dispatcher();
        let started = Instant::now();
        let error = dispatcher.start().await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(error.plugin(), Some(NAME));
        assert!(!error.to_string().contains(SECRET), "{error}");
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Failed);
    }
}
