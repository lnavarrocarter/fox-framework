//! Typed errors that never carry connection strings.

use fox_framework::resilience::ResilienceError;
use std::{error::Error as StdError, fmt};

type BoxError = Box<dyn StdError + Send + Sync + 'static>;

/// Why a database operation failed.
///
/// Connection options are never kept: driver configuration errors become
/// [`SqlError::Invalid`] with a fixed message, so logging an `SqlError` cannot
/// leak a password from the URL.
#[derive(Debug)]
#[non_exhaustive]
pub enum SqlError {
    /// A query expected a row and found none.
    NotFound,
    /// A unique or primary-key constraint rejected the write.
    Conflict {
        /// The violated constraint or index, when the driver reports it
        /// (PostgreSQL does; MySQL does not).
        constraint: Option<String>,
    },
    /// No connection became free within `acquire_timeout`, the client-side
    /// `query_timeout` expired, or the server cancelled the statement at its
    /// `statement_timeout`. The operation may still have taken effect.
    Timeout,
    /// The server rejected the work because of concurrent transactions
    /// (serialization failure, deadlock or lock wait timeout). Safe to retry
    /// an idempotent operation or a whole transaction.
    Contention {
        /// SQLSTATE or MySQL error number reported by the server.
        code: String,
    },
    /// The database could not be reached or refused connections: network or
    /// TLS failure, server shutting down, too many connections, closed pool,
    /// open circuit breaker or full bulkhead.
    Unavailable {
        /// Fixed, low-cardinality reason.
        reason: &'static str,
        /// Underlying network or TLS error, when there is one.
        source: Option<BoxError>,
    },
    /// The configuration or an argument is invalid.
    Invalid {
        /// The offending field.
        field: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// Running migrations failed.
    Migration(BoxError),
    /// Any other driver or database error (syntax errors, other constraint
    /// violations, decoding failures…).
    Other(BoxError),
}

impl SqlError {
    pub(crate) fn invalid(field: &'static str, reason: &'static str) -> Self {
        Self::Invalid { field, reason }
    }

    pub(crate) fn unavailable(reason: &'static str) -> Self {
        Self::Unavailable {
            reason,
            source: None,
        }
    }

    /// Whether retrying may succeed: timeouts, contention and unavailability.
    /// Idempotent operations retry exactly these failures.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Contention { .. } | Self::Unavailable { .. }
        )
    }

    /// A stable, low-cardinality name for metrics and the `error.type` span
    /// attribute.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Conflict { .. } => "conflict",
            Self::Timeout => "timeout",
            Self::Contention { .. } => "contention",
            Self::Unavailable { .. } => "unavailable",
            Self::Invalid { .. } => "invalid",
            Self::Migration(_) => "migration",
            Self::Other(_) => "other",
        }
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no matching row"),
            Self::Conflict {
                constraint: Some(constraint),
            } => write!(f, "unique constraint {constraint} violated"),
            Self::Conflict { constraint: None } => f.write_str("unique constraint violated"),
            Self::Timeout => f.write_str("database operation timed out"),
            Self::Contention { code } => write!(f, "transaction contention ({code})"),
            Self::Unavailable { reason, .. } => write!(f, "database unavailable: {reason}"),
            Self::Invalid { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::Migration(error) => write!(f, "migration failed: {error}"),
            Self::Other(error) => write!(f, "database error: {error}"),
        }
    }
}

impl StdError for SqlError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Unavailable {
                source: Some(source),
                ..
            }
            | Self::Migration(source)
            | Self::Other(source) => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// How a database error should be treated, from its SQLSTATE or MySQL number.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Conflict,
    Timeout,
    Contention,
    Unavailable,
    Other,
}

pub(crate) fn classify(error: &sqlx::Error) -> Class {
    match error {
        sqlx::Error::PoolTimedOut => Class::Timeout,
        sqlx::Error::PoolClosed
        | sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::WorkerCrashed => Class::Unavailable,
        sqlx::Error::Database(error) => classify_database(error.as_ref()),
        _ => Class::Other,
    }
}

fn classify_database(error: &dyn sqlx::error::DatabaseError) -> Class {
    if error.is_unique_violation() {
        return Class::Conflict;
    }
    #[cfg(feature = "mysql")]
    if let Some(error) = error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
        return classify_mysql(error.number(), error.code());
    }
    classify_sqlstate(error.code().as_deref())
}

/// PostgreSQL (and standard) SQLSTATE classes.
pub(crate) fn classify_sqlstate(code: Option<&str>) -> Class {
    match code {
        // serialization_failure, deadlock_detected, lock_not_available
        Some("40001" | "40P01" | "55P03") => Class::Contention,
        // query_canceled: statement_timeout fired
        Some("57014") => Class::Timeout,
        // too_many_connections, admin/crash shutdown, cannot_connect_now
        Some("53300" | "57P01" | "57P02" | "57P03") => Class::Unavailable,
        // connection_exception class
        Some(code) if code.starts_with("08") => Class::Unavailable,
        _ => Class::Other,
    }
}

/// MySQL and MariaDB error numbers, then their SQLSTATE.
#[cfg(feature = "mysql")]
pub(crate) fn classify_mysql(number: u16, sqlstate: Option<&str>) -> Class {
    match number {
        // ER_LOCK_DEADLOCK, ER_LOCK_WAIT_TIMEOUT
        1213 | 1205 => Class::Contention,
        // MySQL ER_QUERY_TIMEOUT (max_execution_time), MariaDB ER_STATEMENT_TIMEOUT
        3024 | 1969 => Class::Timeout,
        // ER_CON_COUNT_ERROR, ER_SERVER_SHUTDOWN
        1040 | 1053 => Class::Unavailable,
        _ => match sqlstate {
            Some("40001") => Class::Contention,
            Some(code) if code.starts_with("08") => Class::Unavailable,
            _ => Class::Other,
        },
    }
}

impl From<sqlx::Error> for SqlError {
    fn from(error: sqlx::Error) -> Self {
        let class = classify(&error);
        match error {
            sqlx::Error::RowNotFound => Self::NotFound,
            sqlx::Error::Configuration(_) => {
                Self::invalid("url", "the driver rejected the connection options")
            }
            sqlx::Error::InvalidArgument(_) => {
                Self::invalid("argument", "the driver rejected an argument")
            }
            sqlx::Error::Migrate(error) => Self::from(*error),
            sqlx::Error::PoolTimedOut => Self::Timeout,
            sqlx::Error::PoolClosed => Self::unavailable("pool closed"),
            sqlx::Error::WorkerCrashed => Self::unavailable("connection worker crashed"),
            sqlx::Error::Io(error) => Self::Unavailable {
                reason: "network error",
                source: Some(Box::new(error)),
            },
            sqlx::Error::Tls(error) => Self::Unavailable {
                reason: "tls error",
                source: Some(error),
            },
            sqlx::Error::Database(database) => match class {
                Class::Conflict => Self::Conflict {
                    constraint: database.constraint().map(str::to_owned),
                },
                Class::Timeout => Self::Timeout,
                Class::Contention => Self::Contention {
                    code: database_code(database.as_ref()),
                },
                Class::Unavailable => Self::Unavailable {
                    reason: "server refused the connection",
                    source: Some(database.into_error()),
                },
                Class::Other => Self::Other(database.into_error()),
            },
            other => Self::Other(Box::new(other)),
        }
    }
}

fn database_code(error: &dyn sqlx::error::DatabaseError) -> String {
    #[cfg(feature = "mysql")]
    if let Some(error) = error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
        return error.number().to_string();
    }
    error
        .code()
        .map(|code| code.into_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

impl From<sqlx::migrate::MigrateError> for SqlError {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        match error {
            sqlx::migrate::MigrateError::Execute(error) => match SqlError::from(error) {
                SqlError::Other(error) => SqlError::Migration(error),
                other => other,
            },
            other => SqlError::Migration(Box::new(other)),
        }
    }
}

impl From<ResilienceError<SqlError>> for SqlError {
    fn from(error: ResilienceError<SqlError>) -> Self {
        match error {
            ResilienceError::Timeout => Self::Timeout,
            ResilienceError::CircuitOpen => Self::unavailable("circuit breaker open"),
            ResilienceError::BulkheadFull => Self::unavailable("bulkhead full"),
            ResilienceError::Inner(error) => error,
            ResilienceError::RetriesExhausted { last, .. } => Self::from(*last),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::borrow::Cow;

    /// A server error with a chosen SQLSTATE.
    #[derive(Debug)]
    struct Fake {
        code: &'static str,
        unique: bool,
    }

    impl fmt::Display for Fake {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "fake {}", self.code)
        }
    }

    impl StdError for Fake {}

    impl DatabaseError for Fake {
        fn message(&self) -> &str {
            "fake"
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.code))
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn constraint(&self) -> Option<&str> {
            Some("users_email_key")
        }

        fn kind(&self) -> ErrorKind {
            if self.unique {
                ErrorKind::UniqueViolation
            } else {
                ErrorKind::Other
            }
        }
    }

    fn database(code: &'static str, unique: bool) -> sqlx::Error {
        sqlx::Error::Database(Box::new(Fake { code, unique }))
    }

    #[test]
    fn driver_errors_map_to_typed_kinds() {
        assert!(matches!(
            SqlError::from(sqlx::Error::RowNotFound),
            SqlError::NotFound
        ));
        assert!(matches!(
            SqlError::from(sqlx::Error::PoolTimedOut),
            SqlError::Timeout
        ));
        assert!(matches!(
            SqlError::from(sqlx::Error::PoolClosed),
            SqlError::Unavailable { .. }
        ));
        let io = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert!(matches!(
            SqlError::from(sqlx::Error::Io(io)),
            SqlError::Unavailable {
                reason: "network error",
                source: Some(_)
            }
        ));
        match SqlError::from(database("23505", true)) {
            SqlError::Conflict { constraint } => {
                assert_eq!(constraint.as_deref(), Some("users_email_key"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            SqlError::from(database("40001", false)),
            SqlError::Contention { ref code } if code == "40001"
        ));
        assert!(matches!(
            SqlError::from(database("57014", false)),
            SqlError::Timeout
        ));
        assert!(matches!(
            SqlError::from(database("08006", false)),
            SqlError::Unavailable { .. }
        ));
        assert!(matches!(
            SqlError::from(database("42601", false)),
            SqlError::Other(_)
        ));
    }

    #[test]
    fn configuration_errors_never_keep_the_url() {
        let leaked = "postgres://app:hunter2@db/app";
        let error = SqlError::from(sqlx::Error::Configuration(leaked.into()));
        assert!(matches!(error, SqlError::Invalid { field: "url", .. }));
        assert!(!error.to_string().contains("hunter2"));
        assert!(!format!("{error:?}").contains("hunter2"));
        assert!(error.source().is_none());
    }

    #[test]
    fn transient_errors_are_the_retryable_ones() {
        assert!(SqlError::Timeout.is_transient());
        assert!(SqlError::unavailable("x").is_transient());
        assert!(
            SqlError::Contention {
                code: "40P01".into()
            }
            .is_transient()
        );
        assert!(!SqlError::NotFound.is_transient());
        assert!(!SqlError::Conflict { constraint: None }.is_transient());
        assert!(!SqlError::Other("x".into()).is_transient());
    }

    #[test]
    fn resilience_failures_map_to_sql_errors() {
        assert!(matches!(
            SqlError::from(ResilienceError::<SqlError>::Timeout),
            SqlError::Timeout
        ));
        assert!(matches!(
            SqlError::from(ResilienceError::<SqlError>::CircuitOpen),
            SqlError::Unavailable {
                reason: "circuit breaker open",
                ..
            }
        ));
        assert!(matches!(
            SqlError::from(ResilienceError::RetriesExhausted {
                attempts: 3,
                last: Box::new(ResilienceError::Inner(SqlError::NotFound)),
            }),
            SqlError::NotFound
        ));
    }

    #[test]
    fn sqlstate_classes() {
        assert_eq!(classify_sqlstate(Some("40P01")), Class::Contention);
        assert_eq!(classify_sqlstate(Some("55P03")), Class::Contention);
        assert_eq!(classify_sqlstate(Some("53300")), Class::Unavailable);
        assert_eq!(classify_sqlstate(Some("57P01")), Class::Unavailable);
        assert_eq!(classify_sqlstate(Some("23503")), Class::Other);
        assert_eq!(classify_sqlstate(None), Class::Other);
    }

    #[cfg(feature = "mysql")]
    #[test]
    fn mysql_numbers() {
        assert_eq!(classify_mysql(1213, Some("40001")), Class::Contention);
        assert_eq!(classify_mysql(1205, Some("HY000")), Class::Contention);
        assert_eq!(classify_mysql(3024, Some("HY000")), Class::Timeout);
        assert_eq!(classify_mysql(1969, Some("70100")), Class::Timeout);
        assert_eq!(classify_mysql(1040, Some("08004")), Class::Unavailable);
        assert_eq!(classify_mysql(1064, Some("42000")), Class::Other);
    }
}
