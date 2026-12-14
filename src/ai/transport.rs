//! HTTP building blocks shared by model provider crates (`fox-anthropic`,
//! `fox-ollama`, `fox-github-models`) and the OpenAI-compatible
//! [`ChatClient`](super::ChatClient).
//!
//! A [`Transport`] owns one connection pool and applies the shared policies:
//! a bounded request body, a concurrency limit, a per-attempt timeout, retries
//! of **non-streaming** calls on transient errors only, bounded responses and
//! an idle timeout between stream chunks. Redirects, proxies and ambient
//! credentials are disabled; response bodies of failed calls are never read.

use super::{ConfigError, EndpointPolicy};
use crate::{
    health::{CheckFuture, HealthCheck},
    models::{
        ChatLimits, ChatStream, ModelError, StreamEvent, parse_retry_after, record_error,
        record_response,
    },
    resilience::{Failure, Resilience, Retry, RetryConfig},
};
use reqwest::{Client, header};

pub use reqwest::Url;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Instrument;

/// Validate an endpoint URL: no userinfo, query or fragment; HTTPS, or plain
/// HTTP to a literal loopback IP under [`EndpointPolicy::LoopbackHttp`].
pub fn parse_endpoint(raw: &str, policy: EndpointPolicy) -> Result<Url, ConfigError> {
    super::endpoint(raw, policy)
}

/// A header sent with every request.
#[derive(Clone)]
pub struct Header {
    /// Header name (any case; validated, and reserved framing names are refused).
    pub name: &'static str,
    /// Header value (visible ASCII).
    pub value: String,
    /// Mark the value sensitive (credentials): never logged.
    pub sensitive: bool,
}

impl Header {
    /// A plain header.
    pub fn new(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
            sensitive: false,
        }
    }

    /// A credential header.
    pub fn secret(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
            sensitive: true,
        }
    }
}

impl std::fmt::Debug for Header {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = if self.sensitive {
            "[REDACTED]"
        } else {
            self.value.as_str()
        };
        f.debug_struct("Header")
            .field("name", &self.name)
            .field("value", &value)
            .finish()
    }
}

/// Transport configuration.
#[derive(Clone, Debug)]
pub struct TransportConfig {
    /// Static provider label, used for policy events.
    pub provider: &'static str,
    /// Shared limits.
    pub limits: ChatLimits,
    /// Retries for non-streaming calls on transient errors; `None` disables.
    pub retry: Option<RetryConfig>,
    /// Headers sent with every request (credentials, API versions).
    pub headers: Vec<Header>,
}

struct Inner {
    http: Client,
    headers: header::HeaderMap,
    slots: Arc<Semaphore>,
    policy: Resilience,
    limits: ChatLimits,
}

/// Shared HTTP transport for one provider configuration. Clones share the pool
/// and the concurrency limit.
#[derive(Clone)]
pub struct Transport(Arc<Inner>);

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("limits", &self.0.limits)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Validate the configuration and build the connection pool.
    pub fn new(config: TransportConfig) -> Result<Self, ConfigError> {
        config.limits.validate().map_err(|_| ConfigError::Limits)?;
        let mut headers = header::HeaderMap::new();
        for item in config.headers {
            if item.value.is_empty()
                || item.value.len() > 8192
                || !item
                    .value
                    .bytes()
                    .all(|b| b.is_ascii_graphic() || b == b' ')
            {
                return Err(ConfigError::Credential);
            }
            let name = header_name(item.name)?;
            let mut value =
                header::HeaderValue::from_str(&item.value).map_err(|_| ConfigError::Credential)?;
            value.set_sensitive(item.sensitive);
            headers.insert(name, value);
        }
        let mut policy = Resilience::new(config.provider)
            .timeout(config.limits.timeout)
            .map_err(|_| ConfigError::Limits)?;
        if let Some(retry) = config.retry {
            policy = policy.retry(Retry::new(retry).map_err(|_| ConfigError::Limits)?);
        }
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|_| ConfigError::Transport)?;
        Ok(Self(Arc::new(Inner {
            http,
            headers,
            slots: Arc::new(Semaphore::new(config.limits.concurrency)),
            policy,
            limits: config.limits,
        })))
    }

    /// The validated limits.
    pub fn limits(&self) -> &ChatLimits {
        &self.0.limits
    }

    fn slot(&self) -> Result<OwnedSemaphorePermit, ModelError> {
        self.0
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ModelError::Saturated)
    }

    fn body(&self, body: &Value) -> Result<Vec<u8>, ModelError> {
        let bytes = serde_json::to_vec(body)
            .map_err(|_| ModelError::InvalidRequest("unserializable request"))?;
        if bytes.len() > self.0.limits.request_bytes {
            return Err(ModelError::RequestTooLarge);
        }
        Ok(bytes)
    }

    fn request(&self, url: &Url, body: Vec<u8>, accept: &'static str) -> reqwest::RequestBuilder {
        self.0
            .http
            .post(url.clone())
            .headers(self.0.headers.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, accept)
            .body(body)
    }

    /// POST a JSON body and return the response bytes. Transient failures
    /// (429, 503/529, other 5xx, timeouts, transport errors) are retried with
    /// the configured policy.
    pub async fn post_json(&self, url: &Url, body: &Value) -> Result<Vec<u8>, ModelError> {
        let bytes = self.body(body)?;
        let _slot = self.slot()?;
        let attempt = || {
            let request = self.request(url, bytes.clone(), "application/json");
            async move {
                let response = request.send().await.map_err(transport_error)?;
                let response = check_status(response)?;
                read_bounded(response, self.0.limits.response_bytes).await
            }
        };
        self.0
            .policy
            .call_classified(
                |failure| match failure {
                    Failure::Timeout => true,
                    Failure::Inner(error) => error.is_transient(),
                },
                attempt,
            )
            .await
            .map_err(ModelError::from)
    }

    /// GET `url` and succeed on any 2xx; one attempt under the timeout. Used
    /// by health checks, so it does not take a chat concurrency slot: a busy
    /// provider must not fail readiness.
    pub async fn get(&self, url: &Url) -> Result<(), ModelError> {
        let request = self.0.http.get(url.clone()).headers(self.0.headers.clone());
        let response = tokio::time::timeout(self.0.limits.timeout, request.send())
            .await
            .map_err(|_| ModelError::Timeout)?
            .map_err(transport_error)?;
        check_status(response).map(|_| ())
    }

    /// POST a JSON body and stream the response through `decode`, which turns
    /// raw chunks into events (an empty chunk signals the end of the body).
    /// Streaming calls are never retried. The concurrency slot and `span` are
    /// held until the stream ends or is dropped; the span records the final
    /// usage and finish reason.
    pub async fn post_stream<D>(
        &self,
        url: &Url,
        body: &Value,
        span: tracing::Span,
        mut decode: D,
    ) -> Result<ChatStream, ModelError>
    where
        D: FnMut(&[u8]) -> Result<Vec<StreamEvent>, ModelError> + Send + 'static,
    {
        let bytes = self.body(body)?;
        let slot = self.slot()?;
        let limits = self.0.limits.clone();
        let send = self.request(url, bytes, "text/event-stream").send();
        let response = match tokio::time::timeout(limits.timeout, send).await {
            Err(_) => Err(ModelError::Timeout),
            Ok(result) => result.map_err(transport_error).and_then(check_status),
        };
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                record_error(&span, &error);
                return Err(error);
            }
        };
        let (sender, stream) = ChatStream::channel(limits.stream_buffer);
        let task_span = span.clone();
        let task = tokio::spawn(
            async move {
                let _slot = slot;
                let mut received = 0usize;
                let outcome: Result<(), ModelError> = async {
                    loop {
                        let chunk =
                            tokio::time::timeout(limits.stream_idle_timeout, response.chunk())
                                .await
                                .map_err(|_| ModelError::Timeout)?
                                .map_err(transport_error)?;
                        let chunk = chunk.unwrap_or_default();
                        received = received.saturating_add(chunk.len());
                        if received > limits.response_bytes {
                            return Err(ModelError::ResponseTooLarge);
                        }
                        let end = chunk.is_empty();
                        for event in decode(&chunk)? {
                            let finished = matches!(event, StreamEvent::Finished { .. });
                            if let StreamEvent::Finished {
                                stop_reason,
                                usage,
                                model,
                            } = &event
                            {
                                record_response(&task_span, *stop_reason, *usage, model);
                            }
                            if !sender.send(Ok(event)).await || finished {
                                return Ok(());
                            }
                        }
                        if end {
                            return Err(ModelError::InvalidResponse);
                        }
                    }
                }
                .await;
                if let Err(error) = outcome {
                    record_error(&task_span, &error);
                    let _ = sender.send(Err(error)).await;
                }
            }
            .instrument(span),
        );
        Ok(stream.abort_on_drop(task.abort_handle()))
    }
}

/// Headers the transport sets itself or that would break framing.
const RESERVED_HEADERS: [&str; 7] = [
    "accept",
    "connection",
    "content-length",
    "content-type",
    "host",
    "te",
    "transfer-encoding",
];

/// Validate a configured header name (any case) without panicking.
fn header_name(name: &str) -> Result<header::HeaderName, ConfigError> {
    let lower = name.to_ascii_lowercase();
    if RESERVED_HEADERS.contains(&lower.as_str()) {
        return Err(ConfigError::Header);
    }
    header::HeaderName::from_bytes(lower.as_bytes()).map_err(|_| ConfigError::Header)
}

fn transport_error(error: reqwest::Error) -> ModelError {
    if error.is_timeout() {
        ModelError::Timeout
    } else {
        ModelError::Transport
    }
}

fn check_status(response: reqwest::Response) -> Result<reqwest::Response, ModelError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after);
    Err(ModelError::from_status(status.as_u16(), retry_after))
}

async fn read_bounded(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ModelError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(ModelError::ResponseTooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(ModelError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// A readiness check that GETs a cheap provider endpoint (a model list).
#[derive(Clone, Debug)]
pub struct ProviderHealth {
    name: String,
    transport: Transport,
    url: Url,
    required: bool,
}

impl ProviderHealth {
    /// A required check named `name` that GETs `url` through `transport`.
    pub fn new(name: impl Into<String>, transport: Transport, url: Url) -> Self {
        Self {
            name: name.into(),
            transport,
            url,
            required: true,
        }
    }

    /// Report failures as degraded instead of failing readiness.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

impl HealthCheck for ProviderHealth {
    fn name(&self) -> &str {
        &self.name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.transport.limits().timeout.min(Duration::from_secs(10))
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move { self.transport.get(&self.url).await.map_err(Into::into) })
    }
}
