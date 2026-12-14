//! Shared REST plumbing for the HTTP vector backends (feature `http`).
//!
//! [`HttpBackend`] owns a `reqwest` client over rustls, the core resilience
//! policies, `fox::vectors` spans and response-size limits. Backend crates
//! (`fox-qdrant`, `fox-chroma`, `fox-pinecone`) translate the
//! [`VectorStore`](crate::VectorStore) operations into requests and use it to
//! send them.

use crate::VectorError;
use fox_framework::resilience::{
    Bulkhead, BulkheadConfig, Failure, Resilience, Retry, RetryConfig,
};
/// HTTP method, re-exported so backends need no direct `reqwest` dependency.
pub use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing::{Instrument, Span, field::Empty};

/// Target of every span this crate emits.
pub const TARGET: &str = "fox::vectors";

const MAX_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_RESPONSE_BYTES: usize = 256 * 1024 * 1024;
/// Default response cap: 64 MiB, above the largest valid query response
/// ([`MAX_TOP_K`](crate::MAX_TOP_K) matches of
/// [`MAX_METADATA_BYTES`](crate::MAX_METADATA_BYTES) metadata plus id and
/// score, about 41 MiB).
pub const DEFAULT_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// Transport settings shared by the HTTP backends.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpSettings {
    /// Reject any base URL that is not `https://`.
    pub require_tls: bool,
    /// Deadline to establish a connection; 1 ms – 300 s.
    pub connect_timeout: Duration,
    /// Deadline of each request attempt; 1 ms – 300 s.
    pub request_timeout: Duration,
    /// Largest accepted response body; 1 byte – 256 MiB. Larger responses
    /// fail with [`VectorError::TooLarge`]. Defaults to
    /// [`DEFAULT_RESPONSE_BYTES`].
    pub max_response_bytes: usize,
    /// Retries for idempotent operations (every vector operation is
    /// idempotent: upserts are keyed by id).
    pub retry: RetryConfig,
    /// Bound on requests in flight.
    pub bulkhead: BulkheadConfig,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            require_tls: false,
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            max_response_bytes: DEFAULT_RESPONSE_BYTES,
            retry: RetryConfig {
                max_attempts: 3,
                initial_backoff: Duration::from_millis(100),
                max_backoff: Duration::from_secs(2),
                multiplier: 2.0,
                max_elapsed: Some(Duration::from_secs(60)),
                seed: None,
            },
            bulkhead: BulkheadConfig {
                max_concurrent: 64,
                max_queue: 1024,
                max_wait: Some(Duration::from_secs(5)),
            },
        }
    }
}

impl HttpSettings {
    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), VectorError> {
        for (field, value) in [
            ("connect_timeout", self.connect_timeout),
            ("request_timeout", self.request_timeout),
        ] {
            if value < Duration::from_millis(1) || value > MAX_TIMEOUT {
                return Err(VectorError::invalid(
                    field,
                    "must be between 1 ms and 300 s",
                ));
            }
        }
        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_RESPONSE_BYTES {
            return Err(VectorError::invalid(
                "max_response_bytes",
                "must be between 1 byte and 256 MiB",
            ));
        }
        self.retry
            .validate()
            .map_err(|_| VectorError::invalid("retry", "policy is out of range"))?;
        self.bulkhead
            .validate()
            .map_err(|_| VectorError::invalid("bulkhead", "policy is out of range"))?;
        Ok(())
    }
}

/// Validate a base URL: `http` or `https` (only `https` with `require_tls`),
/// no query or fragment. Returns it parsed.
pub fn parse_base_url(raw: &str, require_tls: bool) -> Result<url::Url, VectorError> {
    let url = url::Url::parse(raw).map_err(|_| VectorError::invalid("url", "not a valid URL"))?;
    match url.scheme() {
        "https" => {}
        "http" if !require_tls => {}
        "http" => {
            return Err(VectorError::invalid(
                "url",
                "require_tls needs an https URL",
            ));
        }
        _ => return Err(VectorError::invalid("url", "scheme must be http or https")),
    }
    if url.host_str().is_none() || url.query().is_some() || url.fragment().is_some() {
        return Err(VectorError::invalid(
            "url",
            "must have a host and no query or fragment",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(VectorError::invalid(
            "url",
            "must not carry credentials; use the api_key field",
        ));
    }
    Ok(url)
}

/// A secret header value (API key, token). `Debug` never shows it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret value.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            f.write_str("\"\"")
        } else {
            f.write_str("\"***\"")
        }
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

struct Inner {
    system: &'static str,
    client: reqwest::Client,
    base: url::Url,
    headers: HeaderMap,
    policy: Resilience,
    max_response_bytes: usize,
    closed: AtomicBool,
}

/// A REST client for one vector backend. Cheap to clone; clones share the
/// connection pool, policies and lifecycle.
#[derive(Clone)]
pub struct HttpBackend(Arc<Inner>);

impl fmt::Debug for HttpBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpBackend")
            .field("system", &self.0.system)
            .field("base", &self.0.base.as_str())
            .field("headers", &self.0.headers.keys().collect::<Vec<_>>())
            .field("closed", &self.0.closed.load(Ordering::Relaxed))
            .finish()
    }
}

/// The body sent with a request.
#[derive(Debug, Clone, Copy)]
pub enum Body<'a> {
    /// No body.
    Empty,
    /// A JSON body.
    Json(&'a Value),
}

impl HttpBackend {
    /// Build a backend for `system` at `base`. `secrets` are sent as
    /// sensitive headers on every request; `settings` must be valid.
    pub fn new(
        system: &'static str,
        base: url::Url,
        secrets: &[(&'static str, &Secret)],
        settings: &HttpSettings,
    ) -> Result<Self, VectorError> {
        settings.validate()?;
        let mut headers = HeaderMap::new();
        for (name, secret) in secrets {
            if secret.is_empty() {
                continue;
            }
            let mut value = HeaderValue::from_str(secret.expose())
                .map_err(|_| VectorError::invalid("api_key", "contains invalid characters"))?;
            value.set_sensitive(true);
            headers.insert(HeaderName::from_static(name), value);
        }
        let client = reqwest::Client::builder()
            .connect_timeout(settings.connect_timeout)
            .https_only(settings.require_tls)
            // The adapter contract forbids implicit environment reads, and
            // reqwest otherwise honours HTTP(S)_PROXY.
            .no_proxy()
            .build()
            .map_err(|error| VectorError::Unavailable {
                reason: "could not build the HTTP client",
                source: Some(Box::new(error)),
            })?;
        let policy = Resilience::new(system)
            .timeout(settings.request_timeout)
            .map_err(|_| VectorError::invalid("request_timeout", "out of range"))?
            .retry(
                Retry::new(settings.retry.clone())
                    .map_err(|_| VectorError::invalid("retry", "policy is out of range"))?,
            )
            .bulkhead(
                Bulkhead::new(system, settings.bulkhead.clone())
                    .map_err(|_| VectorError::invalid("bulkhead", "policy is out of range"))?,
            );
        Ok(Self(Arc::new(Inner {
            system,
            client,
            base,
            headers,
            policy,
            max_response_bytes: settings.max_response_bytes,
            closed: AtomicBool::new(false),
        })))
    }

    /// The backend's `db.system`.
    pub fn system(&self) -> &'static str {
        self.0.system
    }

    /// Stop sending requests; later calls fail with [`VectorError::Closed`].
    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }

    /// Whether [`HttpBackend::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }

    /// Send a request and decode the JSON response. Path `segments` are
    /// appended to the base URL and percent-encoded. Every vector operation
    /// is idempotent, so transient failures (timeouts, connection errors,
    /// 429 and 5xx) are retried under the retry policy unless `idempotent`
    /// is false.
    #[allow(clippy::too_many_arguments)]
    pub async fn send<T: DeserializeOwned>(
        &self,
        operation: &'static str,
        collection: Option<&str>,
        idempotent: bool,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Body<'_>,
    ) -> Result<T, VectorError> {
        let bytes = self
            .send_raw(
                operation, collection, idempotent, method, segments, query, body,
            )
            .await?;
        if bytes.is_empty() {
            return serde_json::from_slice(b"null").map_err(|_| VectorError::Decode);
        }
        serde_json::from_slice(&bytes).map_err(|_| VectorError::Decode)
    }

    /// Like [`HttpBackend::send`], but returns the raw body.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_raw(
        &self,
        operation: &'static str,
        collection: Option<&str>,
        idempotent: bool,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Body<'_>,
    ) -> Result<Vec<u8>, VectorError> {
        if self.is_closed() {
            return Err(VectorError::Closed);
        }
        let mut url = self.0.base.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| VectorError::invalid("url", "cannot be a base"))?;
            path.pop_if_empty();
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let span = self.span(operation, collection);
        let attempt = || {
            let mut request = self
                .0
                .client
                .request(method.clone(), url.clone())
                .headers(self.0.headers.clone());
            if let Body::Json(json) = body {
                request = request.json(json);
            }
            let limit = self.0.max_response_bytes;
            let span = span.clone();
            async move {
                let mut response = request.send().await.map_err(transport)?;
                let status = response.status().as_u16();
                span.record("http.response.status_code", status);
                if !(200..300).contains(&status) {
                    return Err(VectorError::from_status(status));
                }
                if response
                    .content_length()
                    .is_some_and(|length| length > limit as u64)
                {
                    return Err(VectorError::TooLarge);
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(transport)? {
                    if bytes.len() + chunk.len() > limit {
                        return Err(VectorError::TooLarge);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(bytes)
            }
        };
        let outcome = if idempotent {
            self.0
                .policy
                .call_classified(
                    |failure| match failure {
                        Failure::Timeout => true,
                        Failure::Inner(error) => error.is_transient(),
                    },
                    attempt,
                )
                .instrument(span.clone())
                .await
        } else {
            self.0.policy.call(attempt).instrument(span.clone()).await
        };
        let outcome = outcome.map_err(VectorError::from);
        if let Err(error) = &outcome {
            record_error(&span, error);
        }
        outcome
    }

    fn span(&self, operation: &'static str, collection: Option<&str>) -> Span {
        let span = tracing::info_span!(
            target: "fox::vectors",
            "db.vector",
            otel.kind = "client",
            otel.name = operation,
            db.system = self.0.system,
            db.system.name = self.0.system,
            db.operation.name = operation,
            db.collection.name = Empty,
            server.address = self.0.base.host_str().unwrap_or("unknown"),
            server.port = self.0.base.port_or_known_default(),
            http.response.status_code = Empty,
            error.type = Empty,
            otel.status_code = Empty,
        );
        if let Some(collection) = collection {
            span.record("db.collection.name", collection);
        }
        span
    }
}

/// Mark a span as failed with the error's kind.
pub fn record_error(span: &Span, error: &VectorError) {
    span.record("error.type", error.kind());
    span.record("otel.status_code", "ERROR");
}

fn transport(error: reqwest::Error) -> VectorError {
    if error.is_timeout() {
        return VectorError::Timeout;
    }
    VectorError::Unavailable {
        reason: if error.is_connect() {
            "connection failed"
        } else {
            "transport error"
        },
        // reqwest errors may contain the URL; strip it before keeping the
        // source so query parameters or hosts do not reach logs.
        source: Some(Box::new(error.without_url())),
    }
}
