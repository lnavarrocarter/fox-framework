//! Explicit, bounded configuration. Nothing here reads the environment.

use crate::SqlError;
use std::{fmt, time::Duration};

/// Most pool connections a [`SqlConfig`] accepts.
pub const MAX_CONNECTIONS: u32 = 1_000;
/// Longest connection URL accepted, in bytes.
pub const MAX_URL_BYTES: usize = 4_096;
/// Longest acquire timeout accepted.
pub const MAX_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Longest query, statement, idle or lifetime duration accepted (one day, as
/// for the core resilience policies).
pub const MAX_DURATION: Duration = fox_framework::resilience::MAX_DURATION;

/// Connection and pool settings for a [`Database`](crate::Database).
///
/// The URL usually carries a password, so it is private and never printed:
/// `Debug` shows `<redacted>`. Build one with [`SqlConfig::new`] and adjust the
/// public fields; [`SqlConfig::validate`] (also run on connect) checks every
/// bound.
#[derive(Clone)]
pub struct SqlConfig {
    url: String,
    /// Upper bound of open connections; `1..=MAX_CONNECTIONS`. Default 10.
    pub max_connections: u32,
    /// Connections kept open even when idle; at most `max_connections`.
    /// Default 0.
    pub min_connections: u32,
    /// How long a caller waits for a free connection before
    /// [`SqlError::Timeout`]; greater than zero and at most
    /// [`MAX_ACQUIRE_TIMEOUT`]. Default 5 s.
    pub acquire_timeout: Duration,
    /// Client-side deadline for one attempt of an operation, including the
    /// wait for a connection; greater than zero and at most [`MAX_DURATION`].
    /// Default 30 s.
    pub query_timeout: Duration,
    /// Server-side statement deadline set on every new connection
    /// (`statement_timeout` on PostgreSQL, `max_execution_time` on MySQL,
    /// `max_statement_time` on MariaDB). `None` keeps the server default.
    /// Default `None`.
    pub statement_timeout: Option<Duration>,
    /// Client-side deadline for a whole [`Database::migrate`](crate::Database::migrate)
    /// run; greater than zero and at most [`MAX_DURATION`]. Migrations ignore
    /// `query_timeout` and `statement_timeout`, because cancelling DDL midway
    /// can leave a half-applied schema (MySQL and MariaDB do not roll back
    /// DDL). `None` waits as long as the migrations take. Default `None`.
    pub migration_timeout: Option<Duration>,
    /// Close connections idle for longer than this. Default 10 min.
    pub idle_timeout: Option<Duration>,
    /// Close connections older than this. Default 30 min.
    pub max_lifetime: Option<Duration>,
    /// Name reported by the readiness check. `None` uses the driver name
    /// (`postgresql` or `mysql`). Must follow the core health-check naming
    /// rules: 1 to 64 bytes of lowercase ASCII letters, digits, `-`, `_`, `.`.
    pub health_check_name: Option<String>,
}

impl SqlConfig {
    /// Settings for `url` (for example `postgres://user:pass@db/app` or
    /// `mysql://user:pass@db/app`) with the documented defaults.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            max_connections: 10,
            min_connections: 0,
            acquire_timeout: Duration::from_secs(5),
            query_timeout: Duration::from_secs(30),
            statement_timeout: None,
            migration_timeout: None,
            idle_timeout: Some(Duration::from_secs(10 * 60)),
            max_lifetime: Some(Duration::from_secs(30 * 60)),
            health_check_name: None,
        }
    }

    /// The connection URL. Treat it as a secret.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Check every bound documented on the fields. The URL itself is parsed by
    /// the driver on connect; its contents never appear in errors.
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.url.trim().is_empty() {
            return Err(SqlError::invalid("url", "must not be empty"));
        }
        if self.url.len() > MAX_URL_BYTES {
            return Err(SqlError::invalid("url", "must be at most 4096 bytes"));
        }
        if self.max_connections == 0 || self.max_connections > MAX_CONNECTIONS {
            return Err(SqlError::invalid(
                "max_connections",
                "must be between 1 and 1000",
            ));
        }
        if self.min_connections > self.max_connections {
            return Err(SqlError::invalid(
                "min_connections",
                "must be at most max_connections",
            ));
        }
        if self.acquire_timeout.is_zero() || self.acquire_timeout > MAX_ACQUIRE_TIMEOUT {
            return Err(SqlError::invalid(
                "acquire_timeout",
                "must be greater than zero and at most 5 minutes",
            ));
        }
        duration("query_timeout", Some(self.query_timeout))?;
        duration("statement_timeout", self.statement_timeout)?;
        if self
            .statement_timeout
            .is_some_and(|timeout| timeout < Duration::from_millis(1))
        {
            return Err(SqlError::invalid(
                "statement_timeout",
                "must be at least one millisecond",
            ));
        }
        duration("migration_timeout", self.migration_timeout)?;
        duration("idle_timeout", self.idle_timeout)?;
        duration("max_lifetime", self.max_lifetime)?;
        if let Some(name) = &self.health_check_name
            && !valid_check_name(name)
        {
            return Err(SqlError::invalid(
                "health_check_name",
                "must be 1 to 64 bytes of lowercase ASCII letters, digits, '-', '_' or '.'",
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for SqlConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlConfig")
            .field("url", &"<redacted>")
            .field("max_connections", &self.max_connections)
            .field("min_connections", &self.min_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("query_timeout", &self.query_timeout)
            .field("statement_timeout", &self.statement_timeout)
            .field("migration_timeout", &self.migration_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_lifetime", &self.max_lifetime)
            .field("health_check_name", &self.health_check_name)
            .finish()
    }
}

fn duration(field: &'static str, value: Option<Duration>) -> Result<(), SqlError> {
    match value {
        Some(value) if value.is_zero() || value > MAX_DURATION => Err(SqlError::invalid(
            field,
            "must be greater than zero and at most one day",
        )),
        _ => Ok(()),
    }
}

fn valid_check_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SqlConfig {
        SqlConfig::new("postgres://app:hunter2@db:5432/app")
    }

    #[test]
    fn defaults_are_valid() {
        config().validate().unwrap();
    }

    #[test]
    fn debug_redacts_the_url() {
        let debug = format!("{:?}", config());
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("hunter2"));
        assert!(!debug.contains("db:5432"));
    }

    #[test]
    fn bounds_are_enforced() {
        let field = |change: fn(&mut SqlConfig)| {
            let mut config = config();
            change(&mut config);
            match config.validate() {
                Err(SqlError::Invalid { field, .. }) => field,
                other => panic!("expected an invalid field, got {other:?}"),
            }
        };
        assert_eq!(field(|c| c.url = " ".into()), "url");
        assert_eq!(field(|c| c.url = "x".repeat(MAX_URL_BYTES + 1)), "url");
        assert_eq!(field(|c| c.max_connections = 0), "max_connections");
        assert_eq!(
            field(|c| c.max_connections = MAX_CONNECTIONS + 1),
            "max_connections"
        );
        assert_eq!(
            field(|c| {
                c.max_connections = 2;
                c.min_connections = 3;
            }),
            "min_connections"
        );
        assert_eq!(
            field(|c| c.acquire_timeout = Duration::ZERO),
            "acquire_timeout"
        );
        assert_eq!(
            field(|c| c.acquire_timeout = MAX_ACQUIRE_TIMEOUT + Duration::from_secs(1)),
            "acquire_timeout"
        );
        assert_eq!(field(|c| c.query_timeout = Duration::MAX), "query_timeout");
        assert_eq!(
            field(|c| c.statement_timeout = Some(Duration::from_micros(10))),
            "statement_timeout"
        );
        assert_eq!(
            field(|c| c.migration_timeout = Some(Duration::ZERO)),
            "migration_timeout"
        );
        assert_eq!(
            field(|c| c.idle_timeout = Some(Duration::ZERO)),
            "idle_timeout"
        );
        assert_eq!(
            field(|c| c.max_lifetime = Some(Duration::MAX)),
            "max_lifetime"
        );
        assert_eq!(
            field(|c| c.health_check_name = Some("Primary DB".into())),
            "health_check_name"
        );
    }

    #[test]
    fn validation_errors_never_echo_the_url() {
        let config = SqlConfig::new(format!("postgres://app:hunter2@db/{}", "x".repeat(5000)));
        let error = config.validate().unwrap_err();
        assert!(!error.to_string().contains("hunter2"));
        assert!(!format!("{error:?}").contains("hunter2"));
    }
}
