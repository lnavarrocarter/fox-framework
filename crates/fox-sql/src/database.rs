//! The pooled database handle.

use crate::{ConnectOptions, Driver, SqlConfig, SqlError};
use fox_framework::{
    health::{CheckError, CheckFuture, DEFAULT_CHECK_TIMEOUT, HealthCheck},
    resilience::{Failure, Resilience, ResilienceError, Retry, RetryConfig},
};
use futures_core::future::BoxFuture;
use sqlx::{Pool, Transaction, migrate::Migrator, pool::PoolOptions};
use std::{fmt, future::Future, path::Path, time::Duration};
use tracing::{Instrument, Span, field::Empty};

/// Target of every span and event this crate emits.
pub const TARGET: &str = "fox::db";

/// A pool of connections to one database, with the Fox adapter contract:
/// bounded configuration, resilience policies on every call, `fox::db` spans
/// and a readiness [`HealthCheck`].
///
/// Cheap to clone; clones share the pool and the policies.
pub struct Database<D: Driver> {
    pool: Pool<D>,
    policy: Resilience,
    migration: Migration<D>,
    health_name: String,
}

/// What [`Database::migrate`] needs to open its own connection.
struct Migration<D: Driver> {
    connect: ConnectOptions<D>,
    acquire_timeout: Duration,
    timeout: Option<Duration>,
}

impl<D: Driver> Clone for Migration<D> {
    fn clone(&self) -> Self {
        Self {
            connect: self.connect.clone(),
            acquire_timeout: self.acquire_timeout,
            timeout: self.timeout,
        }
    }
}

impl<D: Driver> Clone for Database<D> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            policy: self.policy.clone(),
            migration: self.migration.clone(),
            health_name: self.health_name.clone(),
        }
    }
}

impl<D: Driver> fmt::Debug for Database<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("system", &D::SYSTEM)
            .field("size", &self.pool.size())
            .field("idle", &self.pool.num_idle())
            .field("closed", &self.pool.is_closed())
            .finish()
    }
}

impl<D: Driver> Database<D> {
    /// Validate `config`, open the pool and check one connection. Fails with
    /// [`SqlError::Unavailable`] or [`SqlError::Timeout`] when the server
    /// cannot be reached within `acquire_timeout`.
    pub async fn connect(config: SqlConfig) -> Result<Self, SqlError> {
        let (options, connect) = D::options(&config)?;
        let pool = options.connect_with(connect).await?;
        Self::with_pool(config, pool)
    }

    /// Validate `config` and build the pool without connecting. Connections
    /// open on first use, so the application can start (and report itself
    /// unready) while the database is down.
    pub fn connect_lazy(config: SqlConfig) -> Result<Self, SqlError> {
        let (options, connect) = D::options(&config)?;
        Self::with_pool(config, options.connect_lazy_with(connect))
    }

    fn with_pool(config: SqlConfig, pool: Pool<D>) -> Result<Self, SqlError> {
        let policy = Resilience::new(D::SYSTEM)
            .timeout(config.query_timeout)
            .and_then(|policy| Ok(policy.retry(Retry::new(RetryConfig::default())?)))
            .map_err(|error| SqlError::invalid(error.field, error.reason))?;
        let migration = Migration {
            connect: D::migration_options(&config)?,
            acquire_timeout: config.acquire_timeout,
            timeout: config.migration_timeout,
        };
        Ok(Self {
            pool,
            policy,
            migration,
            health_name: config
                .health_check_name
                .unwrap_or_else(|| D::SYSTEM.to_owned()),
        })
    }

    /// Replace the default policies: a per-attempt timeout of
    /// `query_timeout` and, for idempotent operations only, three attempts
    /// with jittered exponential backoff. Use this to add a circuit breaker or
    /// a bulkhead.
    ///
    /// Only infrastructure failures ([transient](SqlError::is_transient)
    /// errors and timeouts) count against a circuit breaker; `NotFound`,
    /// `Conflict`, `Invalid` and other errors about the request itself pass
    /// through the policies as completed calls. Migrations do not use these
    /// policies (see [`Database::migrate`]).
    pub fn with_resilience(mut self, policy: Resilience) -> Self {
        self.policy = policy;
        self
    }

    /// The policies applied to every operation.
    pub fn resilience(&self) -> &Resilience {
        &self.policy
    }

    /// The underlying `sqlx` pool, for APIs this crate does not wrap. Calls
    /// made directly on it bypass the policies and spans.
    pub fn pool(&self) -> &Pool<D> {
        &self.pool
    }

    /// Run a non-idempotent operation once (writes, `INSERT … RETURNING`…).
    ///
    /// `operation` is a static, low-cardinality name recorded as
    /// `db.operation.name`; it never contains SQL text or parameters. The
    /// closure receives a pool handle and is called exactly once.
    ///
    /// ```no_run
    /// # #[cfg(feature = "postgres")]
    /// # async fn demo(db: fox_sql::Database<fox_sql::sqlx::Postgres>) -> Result<(), fox_sql::SqlError> {
    /// let id: i64 = db
    ///     .run("insert_user", |pool| async move {
    ///         fox_sql::sqlx::query_scalar("INSERT INTO users (email) VALUES ($1) RETURNING id")
    ///             .bind("ana@example.com")
    ///             .fetch_one(&pool)
    ///             .await
    ///     })
    ///     .await?;
    /// # let _ = id; Ok(()) }
    /// ```
    pub async fn run<T, F, Fut>(&self, operation: &'static str, mut query: F) -> Result<T, SqlError>
    where
        F: FnMut(Pool<D>) -> Fut,
        Fut: Future<Output = Result<T, sqlx::Error>>,
    {
        let span = self.span(operation);
        let result = self
            .policy
            .call(|| {
                let attempt = query(self.pool.clone());
                async move { infrastructure(attempt.await.map_err(SqlError::from)) }
            })
            .instrument(span.clone())
            .await;
        let result = settle(result);
        record(&span, &result);
        result
    }

    /// Run an idempotent operation (reads, upserts keyed by the caller…),
    /// retrying [transient](SqlError::is_transient) failures and timeouts
    /// under the retry policy. The closure may be called more than once.
    ///
    /// ```no_run
    /// # #[cfg(feature = "postgres")]
    /// # async fn demo(db: fox_sql::Database<fox_sql::sqlx::Postgres>) -> Result<(), fox_sql::SqlError> {
    /// #[derive(fox_sql::sqlx::FromRow)]
    /// struct User { id: i64, email: String }
    ///
    /// let user: Option<User> = db
    ///     .run_idempotent("find_user", |pool| async move {
    ///         fox_sql::sqlx::query_as("SELECT id, email FROM users WHERE id = $1")
    ///             .bind(7_i64)
    ///             .fetch_optional(&pool)
    ///             .await
    ///     })
    ///     .await?;
    /// # let _ = user; Ok(()) }
    /// ```
    pub async fn run_idempotent<T, F, Fut>(
        &self,
        operation: &'static str,
        mut query: F,
    ) -> Result<T, SqlError>
    where
        F: FnMut(Pool<D>) -> Fut,
        Fut: Future<Output = Result<T, sqlx::Error>>,
    {
        let span = self.span(operation);
        let result = self
            .policy
            .call_classified(retryable, || {
                let attempt = query(self.pool.clone());
                async move { infrastructure(attempt.await.map_err(SqlError::from)) }
            })
            .instrument(span.clone())
            .await;
        let result = settle(result);
        record(&span, &result);
        result
    }

    /// Run `body` in a transaction: commit when it returns `Ok`, roll back
    /// when it returns `Err` (or when the attempt times out or is dropped).
    ///
    /// The whole transaction runs once, under the per-attempt timeout; it is
    /// never retried automatically. Begin and commit failures are converted
    /// into `E` through `From<SqlError>`. Errors returned by `body` pass
    /// through unchanged and, like non-transient begin or commit errors, do
    /// not count against a circuit breaker.
    ///
    /// ```no_run
    /// # #[cfg(feature = "postgres")]
    /// # async fn demo(db: fox_sql::Database<fox_sql::sqlx::Postgres>) -> Result<(), fox_sql::SqlError> {
    /// db.transaction("transfer", |tx| {
    ///     Box::pin(async move {
    ///         fox_sql::sqlx::query("UPDATE accounts SET balance = balance - 10 WHERE id = 1")
    ///             .execute(&mut **tx)
    ///             .await?;
    ///         fox_sql::sqlx::query("UPDATE accounts SET balance = balance + 10 WHERE id = 2")
    ///             .execute(&mut **tx)
    ///             .await?;
    ///         Ok::<_, fox_sql::SqlError>(())
    ///     })
    /// })
    /// .await?;
    /// # Ok(()) }
    /// ```
    pub async fn transaction<T, E, F>(&self, operation: &'static str, body: F) -> Result<T, E>
    where
        F: for<'t> FnOnce(&'t mut Transaction<'static, D>) -> BoxFuture<'t, Result<T, E>>,
        E: From<SqlError>,
    {
        let span = self.span(operation);
        let mut body = Some(body);
        let outcome = self
            .policy
            .call(|| {
                let pool = self.pool.clone();
                let body = body.take();
                async move {
                    let Some(body) = body else {
                        // `call` never retries, so the body is always present.
                        return Ok(TxOutcome::Failed(SqlError::invalid(
                            "transaction",
                            "body already consumed",
                        )));
                    };
                    let mut transaction = match pool.begin().await {
                        Ok(transaction) => transaction,
                        Err(error) => return failed(error),
                    };
                    match body(&mut transaction).await {
                        Ok(value) => match transaction.commit().await {
                            Ok(()) => Ok(TxOutcome::Committed(value)),
                            Err(error) => failed(error),
                        },
                        Err(error) => {
                            if let Err(rollback) = transaction.rollback().await {
                                let kind = SqlError::from(rollback).kind();
                                tracing::warn!(
                                    target: TARGET,
                                    error_kind = kind,
                                    "rollback failed; the connection discards the transaction"
                                );
                            }
                            Ok(TxOutcome::RolledBack(error))
                        }
                    }
                }
            })
            .instrument(span.clone())
            .await
            .map_err(SqlError::from);
        match outcome {
            Ok(TxOutcome::Committed(value)) => Ok(value),
            Ok(TxOutcome::RolledBack(error)) => {
                span.record("error.type", "rolled_back");
                Err(error)
            }
            Ok(TxOutcome::Failed(error)) | Err(error) => {
                record::<()>(&span, &Err(error.clone_kind()));
                Err(E::from(error))
            }
        }
    }

    /// Apply pending migrations from `migrator` (for example one built with
    /// `sqlx::migrate!` in your crate, or [`Database::migrate_dir`]). Never
    /// runs automatically.
    ///
    /// Migrations run once, outside the resilience policies and the
    /// server-side statement timeout, on a connection of their own that is
    /// closed afterwards, so the migration lock is released even when a
    /// migration fails. The only deadline is
    /// [`SqlConfig::migration_timeout`] (none by default). When it expires
    /// the client drops the connection, but the server may finish the
    /// running statement (keeping the migration lock until then), and on
    /// MySQL and MariaDB the schema may be left half-applied.
    pub async fn migrate(&self, migrator: &Migrator) -> Result<(), SqlError> {
        let span = self.span("migrate");
        let result = self.migrate_once(migrator).instrument(span.clone()).await;
        record(&span, &result);
        result
    }

    async fn migrate_once(&self, migrator: &Migrator) -> Result<(), SqlError> {
        if self.pool.is_closed() {
            return Err(SqlError::unavailable("the pool is closed"));
        }
        // `sqlx` holds a session-level lock (`pg_advisory_lock`, `GET_LOCK`)
        // while migrating and skips the unlock when a migration fails. This
        // one-connection pool is closed below on every path, which ends the
        // session and releases the lock; a pooled connection would keep it.
        let pool = PoolOptions::<D>::new()
            .max_connections(1)
            .acquire_timeout(self.migration.acquire_timeout)
            .connect_lazy_with(self.migration.connect.clone());
        let result = match self.migration.timeout {
            None => D::migrate(&pool, migrator).await.map_err(SqlError::from),
            Some(timeout) => {
                let mut run = Some(D::migrate(&pool, migrator));
                match Resilience::new(D::SYSTEM).timeout(timeout) {
                    Err(error) => Err(SqlError::invalid(error.field, error.reason)),
                    Ok(policy) => policy
                        .call(|| {
                            let run = run.take();
                            async move {
                                match run {
                                    Some(run) => run.await.map_err(SqlError::from),
                                    // `call` never retries, so this is unreachable.
                                    None => Err(SqlError::invalid("migrate", "already run")),
                                }
                            }
                        })
                        .await
                        .map_err(SqlError::from),
                }
            }
        };
        pool.close().await;
        result
    }

    /// Apply pending migrations read at runtime from `directory`
    /// (`<version>_<description>.sql` files, as `sqlx migrate` creates them).
    pub async fn migrate_dir(&self, directory: impl AsRef<Path>) -> Result<(), SqlError> {
        let migrator = Migrator::new(directory.as_ref()).await?;
        self.migrate(&migrator).await
    }

    /// Run `SELECT 1` once, without retries, under the per-attempt timeout.
    pub async fn ping(&self) -> Result<(), SqlError> {
        let span = self.span("ping");
        let result = self
            .policy
            .call(|| async { infrastructure(D::ping(&self.pool).await.map_err(SqlError::from)) })
            .instrument(span.clone())
            .await;
        let result = settle(result);
        record(&span, &result);
        result
    }

    /// A readiness check for this pool, ready for
    /// [`App::health_check`](fox_framework::App::health_check). It is named
    /// after [`SqlConfig::health_check_name`] (default: the driver name) and
    /// runs `SELECT 1` with its own timeout.
    pub fn health_check(&self) -> SqlHealthCheck<D> {
        SqlHealthCheck {
            name: self.health_name.clone(),
            required: true,
            timeout: DEFAULT_CHECK_TIMEOUT,
            pool: self.pool.clone(),
        }
    }

    /// Close every connection and wait for checked-out ones to return. Call it
    /// after the server's graceful shutdown completes. Later operations fail
    /// with [`SqlError::Unavailable`].
    pub async fn close(&self) {
        self.pool.close().await;
    }

    fn span(&self, operation: &'static str) -> Span {
        tracing::info_span!(
            target: TARGET,
            "db.operation",
            otel.name = operation,
            otel.kind = "client",
            db.system = D::SYSTEM,
            db.operation.name = operation,
            error.type = Empty,
            otel.status_code = Empty,
        )
    }
}

/// Split a result for the policies: infrastructure failures stay errors (so
/// they are retried and counted by a circuit breaker); every other outcome,
/// including errors about the request itself, is a completed call.
fn infrastructure<T>(result: Result<T, SqlError>) -> Result<Result<T, SqlError>, SqlError> {
    match result {
        Err(error) if error.is_transient() => Err(error),
        other => Ok(other),
    }
}

/// Undo [`infrastructure`] after the policies ran.
fn settle<T>(
    outcome: Result<Result<T, SqlError>, ResilienceError<SqlError>>,
) -> Result<T, SqlError> {
    outcome.map_err(SqlError::from).and_then(|result| result)
}

/// How a transaction attempt ended, as seen by the policies.
enum TxOutcome<T, E> {
    Committed(T),
    RolledBack(E),
    /// A begin or commit error that says nothing about the database's health.
    Failed(SqlError),
}

fn failed<T, E>(error: sqlx::Error) -> Result<TxOutcome<T, E>, SqlError> {
    let error = SqlError::from(error);
    if error.is_transient() {
        Err(error)
    } else {
        Ok(TxOutcome::Failed(error))
    }
}

fn retryable(failure: Failure<'_, SqlError>) -> bool {
    match failure {
        Failure::Timeout => true,
        Failure::Inner(error) => error.is_transient(),
    }
}

fn record<T>(span: &Span, result: &Result<T, SqlError>) {
    if let Err(error) = result {
        span.record("error.type", error.kind());
        if !matches!(error, SqlError::NotFound) {
            span.record("otel.status_code", "ERROR");
        }
    }
}

impl SqlError {
    /// A source-free copy for span recording.
    fn clone_kind(&self) -> SqlError {
        match self {
            Self::NotFound => Self::NotFound,
            Self::Conflict { constraint } => Self::Conflict {
                constraint: constraint.clone(),
            },
            Self::Timeout => Self::Timeout,
            Self::Contention { code } => Self::Contention { code: code.clone() },
            Self::Unavailable { reason, .. } => Self::unavailable(reason),
            Self::Invalid { field, reason } => Self::invalid(field, reason),
            Self::Migration(_) => Self::Migration("migration failed".into()),
            Self::Other(_) => Self::Other("database error".into()),
        }
    }
}

/// Readiness probe for a [`Database`] pool. See [`Database::health_check`].
pub struct SqlHealthCheck<D: Driver> {
    name: String,
    required: bool,
    timeout: Duration,
    pool: Pool<D>,
}

impl<D: Driver> SqlHealthCheck<D> {
    /// Report failures as `degraded` instead of making the app unready.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Set this check's deadline (default 2 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl<D: Driver> fmt::Debug for SqlHealthCheck<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlHealthCheck")
            .field("name", &self.name)
            .field("required", &self.required)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl<D: Driver> HealthCheck for SqlHealthCheck<D> {
    fn name(&self) -> &str {
        &self.name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            D::ping(&self.pool)
                .await
                .map_err(|error| Box::new(SqlError::from(error)) as CheckError)
        })
    }
}
