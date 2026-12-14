//! A transactional outbox over `fox-sql`: write envelopes in the same
//! transaction as the business change, then let a relay publish them.
//!
//! The relay claims bounded batches with `SELECT … FOR UPDATE SKIP LOCKED`
//! (PostgreSQL, MySQL 8, MariaDB 10.6+), so several relays can run side by
//! side without publishing the same row at once. A row is marked published
//! only after its publisher returned `Ok`; if the relay dies between the two,
//! the row is published again. Delivery is therefore **at least once**:
//! consumers deduplicate by [`Envelope::id`].
//!
//! ```no_run
//! # #[cfg(feature = "postgres")]
//! # async fn demo(db: fox_sql::Database<fox_sql::sqlx::Postgres>, bus: fox_events::EventBus) -> Result<(), Box<dyn std::error::Error>> {
//! use fox_events::{Envelope, Event, outbox::{Outbox, OutboxConfig}};
//! use std::sync::Arc;
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct OrderPlaced { id: i64 }
//! impl Event for OrderPlaced {
//!     const NAME: &'static str = "order.placed";
//!     const VERSION: u32 = 1;
//! }
//!
//! let outbox = Outbox::new(db.clone(), OutboxConfig::default())?;
//! outbox.install().await?; // or put `outbox.schema()` in a migration
//!
//! let envelope = Envelope::new(&OrderPlaced { id: 7 })?;
//! let writer = outbox.clone();
//! db.transaction("place_order", move |tx| {
//!     Box::pin(async move {
//!         fox_sql::sqlx::query("INSERT INTO orders (id) VALUES (7)")
//!             .execute(&mut **tx)
//!             .await?;
//!         writer.enqueue(tx, &envelope).await?;
//!         Ok::<_, fox_sql::SqlError>(())
//!     })
//! })
//! .await?;
//!
//! // Elsewhere, until shutdown:
//! outbox.run(Arc::new(bus), std::future::pending()).await;
//! # Ok(()) }
//! ```

use crate::{Envelope, EventError, Publisher, TARGET, now_ms};
use fox_framework::resilience::{Retry, RetryConfig};
use fox_sql::{Database, Driver, SqlError, sqlx};
use futures_util::FutureExt;
use std::{fmt, future::Future, sync::Arc, time::Duration};
use tracing::Instrument;

/// Most rows one relay batch claims.
pub const MAX_BATCH: usize = 1000;

/// Outbox settings. [`Outbox::new`] validates them.
#[derive(Clone, Debug)]
pub struct OutboxConfig {
    /// Table name: 1–63 bytes of lowercase ASCII letters, digits and `_`,
    /// starting with a letter.
    pub table: String,
    /// Rows claimed per batch, 1 – [`MAX_BATCH`].
    pub batch_size: usize,
    /// Wait between polls when the outbox is empty, 1 ms – 1 h.
    pub poll_interval: Duration,
    /// Deadline of one publish, 1 ms – 1 h. A timeout counts as a failure.
    pub publish_timeout: Duration,
    /// Failed publishes are retried after a delay from this policy;
    /// after `max_attempts` the row is marked failed and left for an
    /// operator (`last_error` holds the error kind).
    pub retry: RetryConfig,
}

impl Default for OutboxConfig {
    fn default() -> Self {
        Self {
            table: "fox_outbox".to_owned(),
            batch_size: 100,
            poll_interval: Duration::from_millis(500),
            publish_timeout: Duration::from_secs(10),
            retry: RetryConfig {
                max_attempts: 10,
                initial_backoff: Duration::from_secs(1),
                max_backoff: Duration::from_secs(300),
                multiplier: 2.0,
                max_elapsed: None,
                seed: None,
            },
        }
    }
}

impl OutboxConfig {
    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        let table = self.table.as_bytes();
        if table.is_empty()
            || table.len() > 63
            || !table[0].is_ascii_lowercase()
            || !table
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
        {
            return Err(EventError::Invalid(
                "outbox table names are 1-63 bytes of a-z, 0-9 and _, starting with a letter",
            ));
        }
        if !(1..=MAX_BATCH).contains(&self.batch_size) {
            return Err(EventError::Invalid("batch_size must be 1-1000"));
        }
        for duration in [self.poll_interval, self.publish_timeout] {
            if duration.is_zero() || duration > Duration::from_secs(3600) {
                return Err(EventError::Invalid("outbox durations must be 1 ms - 1 h"));
            }
        }
        self.retry
            .validate()
            .map_err(|_| EventError::Invalid("invalid outbox retry policy"))
    }
}

/// What one relay batch did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RelayReport {
    /// Rows claimed.
    pub claimed: usize,
    /// Rows published and marked done.
    pub published: usize,
    /// Rows whose publish failed and will be retried later.
    pub retried: usize,
    /// Rows that ran out of attempts (or hold an unreadable payload) and
    /// were marked failed.
    pub failed: usize,
}

/// SQL for one dialect. The only interpolated value is the table name,
/// which [`OutboxConfig::validate`] restricts to `[a-z][a-z0-9_]*`, so the
/// statements are safe to pass to `sqlx::AssertSqlSafe`.
struct Statements {
    schema: Vec<String>,
    insert: String,
    claim: String,
    published: String,
    retry: String,
    purge: String,
    pending: String,
}

impl Statements {
    fn new(system: &str, t: &str) -> Self {
        if system == "mysql" {
            Self {
                schema: vec![format!(
                    "CREATE TABLE IF NOT EXISTS {t} (\n    \
                     seq BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,\n    \
                     id VARCHAR(128) NOT NULL,\n    \
                     name VARCHAR(128) NOT NULL,\n    \
                     version INT NOT NULL,\n    \
                     payload LONGTEXT NOT NULL,\n    \
                     occurred_at_ms BIGINT NOT NULL,\n    \
                     attempts INT NOT NULL DEFAULT 0,\n    \
                     available_at_ms BIGINT NOT NULL DEFAULT 0,\n    \
                     published_at_ms BIGINT NULL,\n    \
                     failed BOOLEAN NOT NULL DEFAULT FALSE,\n    \
                     last_error VARCHAR(32) NULL,\n    \
                     UNIQUE KEY {t}_id_key (id),\n    \
                     KEY {t}_pending_idx (published_at_ms, failed, available_at_ms, seq)\n)"
                )],
                insert: format!(
                    "INSERT IGNORE INTO {t} (id, name, version, payload, occurred_at_ms) \
                     VALUES (?, ?, ?, ?, ?)"
                ),
                claim: format!(
                    "SELECT seq, id, name, version, payload, occurred_at_ms, attempts FROM {t} \
                     WHERE published_at_ms IS NULL AND failed = FALSE AND available_at_ms <= ? \
                     ORDER BY seq LIMIT ? FOR UPDATE SKIP LOCKED"
                ),
                published: format!("UPDATE {t} SET published_at_ms = ? WHERE seq = ?"),
                retry: format!(
                    "UPDATE {t} SET attempts = ?, available_at_ms = ?, failed = ?, last_error = ? \
                     WHERE seq = ?"
                ),
                purge: format!(
                    "DELETE FROM {t} WHERE published_at_ms IS NOT NULL AND published_at_ms < ? \
                     ORDER BY seq LIMIT ?"
                ),
                pending: format!(
                    "SELECT COUNT(*) FROM {t} WHERE published_at_ms IS NULL AND failed = FALSE"
                ),
            }
        } else {
            Self {
                schema: vec![
                    format!(
                        "CREATE TABLE IF NOT EXISTS {t} (\n    \
                         seq BIGSERIAL PRIMARY KEY,\n    \
                         id VARCHAR(128) NOT NULL UNIQUE,\n    \
                         name VARCHAR(128) NOT NULL,\n    \
                         version INTEGER NOT NULL,\n    \
                         payload TEXT NOT NULL,\n    \
                         occurred_at_ms BIGINT NOT NULL,\n    \
                         attempts INTEGER NOT NULL DEFAULT 0,\n    \
                         available_at_ms BIGINT NOT NULL DEFAULT 0,\n    \
                         published_at_ms BIGINT,\n    \
                         failed BOOLEAN NOT NULL DEFAULT FALSE,\n    \
                         last_error VARCHAR(32)\n)"
                    ),
                    format!(
                        "CREATE INDEX IF NOT EXISTS {t}_pending_idx ON {t} (available_at_ms, seq) \
                         WHERE published_at_ms IS NULL AND NOT failed"
                    ),
                ],
                insert: format!(
                    "INSERT INTO {t} (id, name, version, payload, occurred_at_ms) \
                     VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING"
                ),
                claim: format!(
                    "SELECT seq, id, name, version, payload, occurred_at_ms, attempts FROM {t} \
                     WHERE published_at_ms IS NULL AND NOT failed AND available_at_ms <= $1 \
                     ORDER BY seq LIMIT $2 FOR UPDATE SKIP LOCKED"
                ),
                published: format!("UPDATE {t} SET published_at_ms = $1 WHERE seq = $2"),
                retry: format!(
                    "UPDATE {t} SET attempts = $1, available_at_ms = $2, failed = $3, \
                     last_error = $4 WHERE seq = $5"
                ),
                purge: format!(
                    "DELETE FROM {t} WHERE seq IN (SELECT seq FROM {t} \
                     WHERE published_at_ms IS NOT NULL AND published_at_ms < $1 \
                     ORDER BY seq LIMIT $2)"
                ),
                pending: format!(
                    "SELECT COUNT(*) FROM {t} WHERE published_at_ms IS NULL AND NOT failed"
                ),
            }
        }
    }
}

/// The outbox table of one database. Cheap to clone.
pub struct Outbox<D: Driver> {
    db: Database<D>,
    config: Arc<OutboxConfig>,
    sql: Arc<Statements>,
    backoff: Arc<Retry>,
}

impl<D: Driver> Clone for Outbox<D> {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            config: self.config.clone(),
            sql: self.sql.clone(),
            backoff: self.backoff.clone(),
        }
    }
}

impl<D: Driver> fmt::Debug for Outbox<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outbox")
            .field("system", &D::SYSTEM)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<D: Driver> Outbox<D> {
    /// The validated settings.
    pub fn config(&self) -> &OutboxConfig {
        &self.config
    }

    /// Validate `config` for an outbox in `db`.
    pub fn new(db: Database<D>, config: OutboxConfig) -> Result<Self, EventError> {
        config.validate()?;
        let backoff = Retry::new(config.retry.clone())
            .map_err(|_| EventError::Invalid("invalid outbox retry policy"))?;
        Ok(Self {
            sql: Arc::new(Statements::new(D::SYSTEM, &config.table)),
            db,
            config: Arc::new(config),
            backoff: Arc::new(backoff),
        })
    }

    /// The DDL of the outbox table, for your migrations.
    pub fn schema(&self) -> String {
        let mut ddl = self.sql.schema.join(";\n\n");
        ddl.push_str(";\n");
        ddl
    }
}

type Row = (i64, String, String, i32, String, i64, i32);

fn too_long() -> SqlError {
    SqlError::Invalid {
        field: "envelope",
        reason: "invalid envelope name, version or id",
    }
}

fn i64_ms(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

macro_rules! dialect {
    ($driver:ty) => {
        impl Outbox<$driver> {
            /// Create the table and index if they do not exist.
            pub async fn install(&self) -> Result<(), SqlError> {
                for statement in &self.sql.schema {
                    self.db
                        .run_idempotent("outbox_install", |pool| async move {
                            sqlx::query(sqlx::AssertSqlSafe(statement.as_str())).execute(&pool).await
                        })
                        .await?;
                }
                Ok(())
            }

            /// Write `envelope` inside the caller's transaction, so it is
            /// published if and only if the transaction commits. Returns
            /// `false` when an envelope with the same id was already stored
            /// (the id is the idempotency key).
            pub async fn enqueue(
                &self,
                tx: &mut sqlx::Transaction<'static, $driver>,
                envelope: &Envelope,
            ) -> Result<bool, SqlError> {
                envelope.validate().map_err(|_| too_long())?;
                let version = i32::try_from(envelope.version).map_err(|_| too_long())?;
                let payload = serde_json::to_string(&envelope.payload).map_err(|_| too_long())?;
                let inserted = sqlx::query(sqlx::AssertSqlSafe(self.sql.insert.as_str()))
                    .bind(&envelope.id)
                    .bind(&envelope.name)
                    .bind(version)
                    .bind(payload)
                    .bind(i64_ms(envelope.occurred_at_ms))
                    .execute(&mut **tx)
                    .await?;
                Ok(inserted.rows_affected() > 0)
            }

            /// Rows waiting to be published (not failed).
            pub async fn pending(&self) -> Result<i64, SqlError> {
                let sql = &self.sql.pending;
                self.db
                    .run_idempotent("outbox_pending", |pool| async move {
                        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.as_str())).fetch_one(&pool).await
                    })
                    .await
            }

            /// Delete up to `limit` rows published more than `older_than`
            /// ago. Returns how many were deleted.
            pub async fn purge(&self, older_than: Duration, limit: usize) -> Result<u64, SqlError> {
                let cutoff = i64_ms(now_ms().saturating_sub(older_than.as_millis() as u64));
                let limit = i64::try_from(limit.min(100_000)).unwrap_or(100_000);
                let sql = &self.sql.purge;
                self.db
                    .run_idempotent("outbox_purge", |pool| async move {
                        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                            .bind(cutoff)
                            .bind(limit)
                            .execute(&pool)
                            .await
                            .map(|done| done.rows_affected())
                    })
                    .await
            }

            /// Claim one batch, publish it through `publisher` and record
            /// the outcome, in one transaction. Rows locked by another relay
            /// are skipped.
            pub async fn relay_once(
                &self,
                publisher: Arc<dyn Publisher>,
            ) -> Result<RelayReport, SqlError> {
                let span = tracing::info_span!(
                    target: "fox::events",
                    "messaging",
                    otel.kind = "producer",
                    otel.name = "send outbox",
                    messaging.system = "fox",
                    messaging.operation.type = "send",
                    messaging.operation.name = "relay",
                    messaging.destination.name = %self.config.table,
                    messaging.batch.message_count = tracing::field::Empty,
                    error.type = tracing::field::Empty,
                    otel.status_code = tracing::field::Empty,
                );
                let this = self.clone();
                let outcome = self
                    .db
                    .transaction("outbox_relay", move |tx| {
                        Box::pin(async move { this.relay_batch(tx, publisher).await })
                    })
                    .instrument(span.clone())
                    .await;
                match &outcome {
                    Ok(report) => {
                        span.record("messaging.batch.message_count", report.claimed);
                    }
                    Err(error) => {
                        span.record("error.type", error.kind());
                        span.record("otel.status_code", "ERROR");
                    }
                }
                outcome
            }

            async fn relay_batch(
                &self,
                tx: &mut sqlx::Transaction<'static, $driver>,
                publisher: Arc<dyn Publisher>,
            ) -> Result<RelayReport, SqlError> {
                let now = now_ms();
                let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(self.sql.claim.as_str()))
                    .bind(i64_ms(now))
                    .bind(self.config.batch_size as i64)
                    .fetch_all(&mut **tx)
                    .await?;
                let mut report = RelayReport {
                    claimed: rows.len(),
                    ..RelayReport::default()
                };
                let timeout = self.config.publish_timeout;
                let attempts = futures_util::future::join_all(rows.into_iter().map(|row| {
                    let publisher = publisher.clone();
                    async move {
                        let (seq, id, name, version, payload, occurred_at_ms, attempts) = row;
                        let envelope = serde_json::from_str(&payload).ok().map(|payload| Envelope {
                            id,
                            name,
                            version: u32::try_from(version).unwrap_or(0),
                            occurred_at_ms: u64::try_from(occurred_at_ms).unwrap_or(0),
                            payload,
                        });
                        let outcome = match envelope {
                            None => Err("unreadable"),
                            Some(envelope) => {
                                match tokio::time::timeout(timeout, publisher.publish(&envelope))
                                    .await
                                {
                                    Ok(Ok(())) => Ok(()),
                                    Ok(Err(error)) => Err(error.kind()),
                                    Err(_) => Err("timeout"),
                                }
                            }
                        };
                        (seq, attempts, outcome)
                    }
                }))
                .await;
                for (seq, attempts, outcome) in attempts {
                    match outcome {
                        Ok(()) => {
                            sqlx::query(sqlx::AssertSqlSafe(self.sql.published.as_str()))
                                .bind(i64_ms(now_ms()))
                                .bind(seq)
                                .execute(&mut **tx)
                                .await?;
                            report.published += 1;
                        }
                        Err(kind) => {
                            let attempts = attempts.saturating_add(1);
                            let exhausted = kind == "unreadable"
                                || u32::try_from(attempts).unwrap_or(u32::MAX)
                                    >= self.config.retry.max_attempts;
                            let delay = self
                                .backoff
                                .delay(u32::try_from(attempts).unwrap_or(u32::MAX));
                            sqlx::query(sqlx::AssertSqlSafe(self.sql.retry.as_str()))
                                .bind(attempts)
                                .bind(i64_ms(now_ms().saturating_add(delay.as_millis() as u64)))
                                .bind(exhausted)
                                .bind(kind)
                                .bind(seq)
                                .execute(&mut **tx)
                                .await?;
                            if exhausted {
                                tracing::warn!(
                                    target: TARGET,
                                    error_type = kind,
                                    attempts,
                                    "outbox row failed permanently"
                                );
                                report.failed += 1;
                            } else {
                                report.retried += 1;
                            }
                        }
                    }
                }
                Ok(report)
            }

            /// Relay until `shutdown` completes. A full batch is followed
            /// immediately by the next; otherwise the relay sleeps
            /// `poll_interval`. Shutdown is checked between batches, so the
            /// batch in progress always finishes. Database errors are logged
            /// and retried after `poll_interval`.
            pub async fn run(
                &self,
                publisher: Arc<dyn Publisher>,
                shutdown: impl Future<Output = ()>,
            ) {
                tokio::pin!(shutdown);
                loop {
                    let full = match self.relay_once(publisher.clone()).await {
                        Ok(report) => report.claimed == self.config.batch_size,
                        Err(error) => {
                            tracing::warn!(
                                target: TARGET,
                                error_type = error.kind(),
                                "outbox relay batch failed"
                            );
                            false
                        }
                    };
                    if full {
                        if (&mut shutdown).now_or_never().is_some() {
                            return;
                        }
                        continue;
                    }
                    tokio::select! {
                        () = &mut shutdown => return,
                        () = tokio::time::sleep(self.config.poll_interval) => {}
                    }
                }
            }
        }
    };
}

#[cfg(feature = "postgres")]
dialect!(sqlx::Postgres);
#[cfg(feature = "mysql")]
dialect!(sqlx::MySql);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_is_validated() {
        OutboxConfig::default().validate().unwrap();
        for table in ["", "Outbox", "1box", "out-box", &"a".repeat(64)] {
            let config = OutboxConfig {
                table: table.to_owned(),
                ..OutboxConfig::default()
            };
            assert!(config.validate().is_err(), "{table}");
        }
        let config = OutboxConfig {
            batch_size: 0,
            ..OutboxConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn statements_use_each_dialect() {
        let pg = Statements::new("postgresql", "fox_outbox");
        assert!(pg.claim.contains("FOR UPDATE SKIP LOCKED") && pg.claim.contains("$2"));
        assert!(pg.insert.contains("ON CONFLICT (id) DO NOTHING"));
        let my = Statements::new("mysql", "fox_outbox");
        assert!(my.claim.contains("FOR UPDATE SKIP LOCKED") && my.claim.contains('?'));
        assert!(my.insert.starts_with("INSERT IGNORE"));
        assert_eq!(my.schema.len(), 1);
    }
}
