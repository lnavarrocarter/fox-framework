//! Typed errors shared by every vector store.

use fox_framework::resilience::ResilienceError;
use std::{error::Error as StdError, fmt};

/// Boxed source error.
pub type BoxError = Box<dyn StdError + Send + Sync>;

/// Why a vector store operation failed.
///
/// Messages are fixed and low-cardinality: they never contain vectors,
/// metadata, record ids, URLs, API keys or response bodies, so they are safe
/// to log and to return to HTTP clients.
#[derive(Debug)]
#[non_exhaustive]
pub enum VectorError {
    /// The configuration or an argument is out of range.
    Invalid {
        /// The offending field or argument.
        field: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The collection does not exist (call `ensure_collection` first).
    NotFound,
    /// The collection exists with a different dimension or metric.
    Mismatch {
        /// What differs: `"dimension"` or `"metric"`.
        what: &'static str,
    },
    /// The backend rejected the request as malformed (HTTP 400/422 or an SQL
    /// error about the request itself).
    Rejected,
    /// The credentials were refused (HTTP 401/403).
    Unauthorized,
    /// The backend asked the client to slow down (HTTP 429). Retried for
    /// idempotent operations.
    Throttled,
    /// The attempt exceeded its timeout. The operation may still have taken
    /// effect.
    Timeout,
    /// The backend could not be reached or reported a server error, the
    /// circuit breaker is open or the bulkhead is full.
    Unavailable {
        /// Fixed, low-cardinality reason.
        reason: &'static str,
        /// Underlying transport error, when there is one.
        source: Option<BoxError>,
    },
    /// The response could not be decoded.
    Decode,
    /// The response body exceeded the configured `max_response_bytes`.
    TooLarge,
    /// `close()` was called on the store.
    Closed,
}

impl VectorError {
    /// Build an [`VectorError::Invalid`].
    pub const fn invalid(field: &'static str, reason: &'static str) -> Self {
        Self::Invalid { field, reason }
    }

    /// Build an [`VectorError::Unavailable`] without a source.
    pub const fn unavailable(reason: &'static str) -> Self {
        Self::Unavailable {
            reason,
            source: None,
        }
    }

    /// Whether retrying the same idempotent operation may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Throttled | Self::Timeout | Self::Unavailable { .. }
        )
    }

    /// A stable, low-cardinality name for metrics and the `error.type` span
    /// attribute.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Invalid { .. } => "invalid",
            Self::NotFound => "not_found",
            Self::Mismatch { .. } => "mismatch",
            Self::Rejected => "rejected",
            Self::Unauthorized => "unauthorized",
            Self::Throttled => "throttled",
            Self::Timeout => "timeout",
            Self::Unavailable { .. } => "unavailable",
            Self::Decode => "decode",
            Self::TooLarge => "too_large",
            Self::Closed => "closed",
        }
    }

    /// Map an HTTP status code of a failed response.
    pub fn from_status(status: u16) -> Self {
        match status {
            401 | 403 => Self::Unauthorized,
            404 => Self::NotFound,
            408 => Self::Timeout,
            429 => Self::Throttled,
            400..=499 => Self::Rejected,
            _ => Self::unavailable("server error"),
        }
    }
}

impl fmt::Display for VectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::NotFound => f.write_str("vector collection not found"),
            Self::Mismatch { what } => {
                write!(f, "vector collection exists with a different {what}")
            }
            Self::Rejected => f.write_str("vector store rejected the request"),
            Self::Unauthorized => f.write_str("vector store refused the credentials"),
            Self::Throttled => f.write_str("vector store is throttling requests"),
            Self::Timeout => f.write_str("vector store operation timed out"),
            Self::Unavailable { reason, .. } => write!(f, "vector store unavailable: {reason}"),
            Self::Decode => f.write_str("vector store response could not be decoded"),
            Self::TooLarge => f.write_str("vector store response exceeds max_response_bytes"),
            Self::Closed => f.write_str("vector store is closed"),
        }
    }
}

impl StdError for VectorError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Unavailable {
                source: Some(source),
                ..
            } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<ResilienceError<VectorError>> for VectorError {
    fn from(error: ResilienceError<VectorError>) -> Self {
        match error {
            ResilienceError::Timeout => Self::Timeout,
            ResilienceError::CircuitOpen => Self::unavailable("circuit breaker open"),
            ResilienceError::BulkheadFull => Self::unavailable("too many operations in flight"),
            ResilienceError::Inner(error) => error,
            ResilienceError::RetriesExhausted { last, .. } => Self::from(*last),
        }
    }
}
