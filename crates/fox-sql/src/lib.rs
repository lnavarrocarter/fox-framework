//! PostgreSQL and MySQL/MariaDB for Fox applications.
//!
//! `fox-sql` wraps [`sqlx`] with the Fox [adapter contract]: explicit and
//! bounded [`SqlConfig`] (no environment reading), the core
//! [resilience](fox_framework::resilience) policies on every call, `fox::db`
//! tracing spans with `db.system` and `db.operation.name`, a readiness
//! [`HealthCheck`](fox_framework::health::HealthCheck) and typed
//! [`SqlError`]s that never carry the connection URL.
//!
//! Enable the drivers you need: `postgres`, `mysql` (MySQL and MariaDB), or
//! both. Queries use `sqlx`'s runtime API ([`sqlx::query`],
//! [`sqlx::query_as`] with [`sqlx::FromRow`]); compile-time checked macros
//! and their `DATABASE_URL` are not required.
//!
//! ```no_run
//! # #[cfg(feature = "postgres")]
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use fox_framework::{FoxFactory, Method, ServerConfig, health::HealthConfig, text};
//! use fox_sql::{Database, SqlConfig, sqlx::Postgres};
//!
//! let mut config = SqlConfig::new("postgres://app:secret@db/app");
//! config.max_connections = 20;
//! let db = Database::<Postgres>::connect(config).await?;
//! db.migrate_dir("migrations").await?;
//!
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .health_check(db.health_check())?
//!     .health_endpoints(HealthConfig::default())?
//!     .route(Method::GET, "/", |_| async { Ok(text("ok")) })?;
//! let server = app.bind().await?;
//! server.serve_until(async { let _ = tokio::signal::ctrl_c().await; }).await?;
//! db.close().await;
//! # Ok(()) }
//! ```
//!
//! [adapter contract]: https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/adapters.md

#[cfg(not(any(feature = "postgres", feature = "mysql")))]
compile_error!("fox-sql needs at least one driver feature: `postgres` or `mysql`");

mod config;
mod database;
mod driver;
mod error;
#[cfg(feature = "pgvector")]
pub mod pgvector;
#[cfg(feature = "plugin")]
pub mod plugin;

pub use config::{MAX_ACQUIRE_TIMEOUT, MAX_CONNECTIONS, MAX_DURATION, MAX_URL_BYTES, SqlConfig};
pub use database::{Database, SqlHealthCheck, TARGET};
pub use driver::{ConnectOptions, Driver};
pub use error::SqlError;
/// The `sqlx` version this crate is built on, for queries, `FromRow` and
/// migrators. Use it instead of a separate `sqlx` dependency to avoid version
/// mismatches.
pub use sqlx;

/// A PostgreSQL database.
#[cfg(feature = "postgres")]
pub type PgDatabase = Database<sqlx::Postgres>;

/// A MySQL or MariaDB database.
#[cfg(feature = "mysql")]
pub type MySqlDatabase = Database<sqlx::MySql>;
