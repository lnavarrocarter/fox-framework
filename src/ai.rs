//! Opt-in, bounded OpenAI-compatible generation of untrusted typed JSON data,
//! plus the OpenAI-compatible [`ChatClient`] implementing
//! [`crate::models::ChatModel`] and the shared [`transport`] used by provider
//! crates.
//!
//! [`DataClient`] never compiles or renders generated source. It validates
//! the final data with the trusted engine supplied at construction.

pub mod chat;
pub mod transport;

pub use chat::{ChatClient, ChatConfig};

use crate::{StatusCode, template::Engine};
use reqwest::{Client, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fmt, io::Write, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

/// Endpoint transport policy. Production configurations should use HTTPS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EndpointPolicy {
    /// Require HTTPS with normal certificate and hostname verification.
    #[default]
    HttpsOnly,
    /// Also permit plain HTTP to literal loopback IP addresses, never DNS names.
    ///
    /// Credentials and prompts travel in cleartext in this explicit development
    /// mode. `localhost` is not accepted because DNS can change its destination.
    LoopbackHttp,
}

/// Finite per-client work ceilings, validated by [`DataClient::new`].
#[derive(Clone, Debug)]
pub struct Limits {
    /// Maximum UTF-8 bytes in an individual prompt.
    pub prompt_bytes: usize,
    /// Maximum serialized bytes in the engine's exported JSON Schema.
    pub schema_bytes: usize,
    /// Maximum serialized bytes in the complete upstream request body.
    pub request_bytes: usize,
    /// Maximum actual upstream response bytes, including the JSON envelope.
    pub response_bytes: usize,
    /// Total cooperative deadline for one generation, including body reading.
    pub timeout: Duration,
    /// Maximum simultaneous generations shared by all clones; excess fails immediately.
    pub concurrency: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            prompt_bytes: 16 * 1024,
            schema_bytes: 64 * 1024,
            request_bytes: 512 * 1024,
            response_bytes: 1024 * 1024,
            timeout: Duration::from_secs(30),
            concurrency: 4,
        }
    }
}

impl Limits {
    fn valid(&self) -> bool {
        [
            self.prompt_bytes,
            self.schema_bytes,
            self.request_bytes,
            self.response_bytes,
        ]
        .into_iter()
        .all(|limit| (1..=16 * 1024 * 1024).contains(&limit))
            && !self.timeout.is_zero()
            && self.timeout <= Duration::from_secs(300)
            && (1..=1024).contains(&self.concurrency)
    }
}

/// Explicit provider configuration; `Debug` redacts all provider settings.
///
/// The endpoint is the complete chat-completions URL, not a base URL. There is
/// no default endpoint, model, environment credential lookup or fallback.
#[derive(Clone)]
pub struct Config {
    /// Complete HTTPS chat-completions URL without userinfo, query or fragment.
    pub endpoint: String,
    /// Explicit nonempty model identifier (at most 256 bytes).
    pub model: String,
    /// Optional explicit bearer credential; never read from the environment.
    pub api_key: Option<String>,
    /// Transport policy, normally [`EndpointPolicy::HttpsOnly`].
    pub endpoint_policy: EndpointPolicy,
    /// Validated finite ceilings.
    pub limits: Limits,
}

impl Config {
    /// Start with HTTPS-only transport, no credential, and default finite limits.
    ///
    /// Construction is inert; [`DataClient::new`] validates these settings.
    pub fn new(endpoint: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            model: model.into(),
            api_key: None,
            endpoint_policy: EndpointPolicy::HttpsOnly,
            limits: Limits::default(),
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("provider", &"[REDACTED]")
            .field("endpoint_policy", &self.endpoint_policy)
            .field("limits", &self.limits)
            .finish()
    }
}

/// Sanitized construction failure, containing no provider settings or secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// A zero, excessive, or otherwise invalid finite ceiling was supplied.
    Limits,
    /// Endpoint syntax or transport violates the configured policy.
    Endpoint,
    /// Model is empty, too long, or contains control characters.
    Model,
    /// Bearer credential is empty, too long, or contains bytes outside visible ASCII.
    Credential,
    /// The engine's exported schema exceeds the configured byte ceiling.
    SchemaTooLarge,
    /// The HTTP transport could not be initialized.
    Transport,
    /// A configured header name is invalid or reserved by the transport.
    Header,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Limits => "invalid AI limits",
            Self::Endpoint => "invalid AI endpoint",
            Self::Model => "invalid AI model",
            Self::Credential => "invalid AI credential",
            Self::SchemaTooLarge => "AI schema exceeds byte limit",
            Self::Transport => "AI transport initialization failed",
            Self::Header => "invalid or reserved AI header name",
        })
    }
}

impl std::error::Error for ConfigError {}

/// Sanitized generation failure. No variant retains upstream text or errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// All shared generation slots are currently occupied.
    Saturated,
    /// Prompt exceeds its configured UTF-8 byte limit.
    PromptTooLarge,
    /// Complete serialized request exceeds its byte limit.
    RequestTooLarge,
    /// Total operation deadline expired.
    Timeout,
    /// Connection, protocol, TLS, or body transfer failed.
    Transport,
    /// Upstream returned a non-success status; its body is not read.
    Upstream(StatusCode),
    /// Actual response bytes exceed the configured ceiling.
    ResponseTooLarge,
    /// Envelope or final JSON is malformed, ambiguous, refused, or incomplete.
    InvalidResponse,
    /// Parsed JSON does not satisfy the trusted engine's closed data type.
    InvalidData,
}

impl Error {
    /// Suggested handler HTTP status; upstream authorization details stay private.
    pub fn status(self) -> StatusCode {
        match self {
            Self::Saturated => StatusCode::SERVICE_UNAVAILABLE,
            Self::PromptTooLarge | Self::RequestTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Saturated => "AI generation capacity exhausted",
            Self::PromptTooLarge => "AI prompt exceeds byte limit",
            Self::RequestTooLarge => "AI request exceeds byte limit",
            Self::Timeout => "AI generation timed out",
            Self::Transport => "AI upstream transport failed",
            Self::Upstream(_) => "AI upstream rejected request",
            Self::ResponseTooLarge => "AI response exceeds byte limit",
            Self::InvalidResponse => "invalid AI response",
            Self::InvalidData => "AI data failed type validation",
        })
    }
}

impl std::error::Error for Error {}

struct Inner {
    http: Client,
    endpoint: Url,
    model: String,
    credential: Option<header::HeaderValue>,
    engine: Arc<Engine>,
    schema: String,
    limits: Limits,
    slots: Semaphore,
}

/// Immutable, clonable adapter suitable for capture by concurrent Fox handlers.
///
/// Clones share connection pooling, the trusted engine and immediate-saturation
/// capacity. Dropping [`Self::generate`]'s future drops its upstream work and
/// releases its slot; the adapter never spawns detached request tasks.
#[derive(Clone)]
pub struct DataClient(Arc<Inner>);

impl fmt::Debug for DataClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataClient")
            .field("provider", &"[REDACTED]")
            .field("limits", &self.0.limits)
            .finish()
    }
}

impl DataClient {
    /// Validate explicit configuration and snapshot the trusted engine's schema.
    ///
    /// All network I/O occurs later, outside the pure engine. Redirects, retries,
    /// system proxies and ambient credentials are disabled.
    pub fn new(config: Config, engine: Arc<Engine>) -> Result<Self, ConfigError> {
        if !config.limits.valid() {
            return Err(ConfigError::Limits);
        }
        let endpoint = endpoint(&config.endpoint, config.endpoint_policy)?;
        if config.model.trim().is_empty()
            || config.model.len() > 256
            || config.model.chars().any(char::is_control)
        {
            return Err(ConfigError::Model);
        }
        let credential = config
            .api_key
            .map(|key| {
                if key.is_empty()
                    || key.len() > 8192
                    || !key.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err(ConfigError::Credential);
                }
                let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| ConfigError::Credential)?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        let schema = bounded_json(&engine.data_schema(), config.limits.schema_bytes)
            .map_err(|_| ConfigError::SchemaTooLarge)?;
        let schema = String::from_utf8(schema).map_err(|_| ConfigError::SchemaTooLarge)?;
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(config.limits.timeout)
            .build()
            .map_err(|_| ConfigError::Transport)?;
        let slots = Semaphore::new(config.limits.concurrency);
        Ok(Self(Arc::new(Inner {
            http,
            endpoint,
            model: config.model,
            credential,
            engine,
            schema,
            limits: config.limits,
            slots,
        })))
    }

    /// Request exactly one final JSON object and validate it against the engine.
    ///
    /// Uses portable `json_object` mode with the full draft 2020-12 schema in a
    /// system message, not provider-specific strict schema dialects that alter
    /// optional fields. Helpers, templates, tools and scripts are never run.
    /// There is no partial result, retry, repair loop or automatic model choice.
    ///
    /// Deadlines cover cooperative async work. Bounded JSON serialization,
    /// parsing and engine validation are synchronous and not preemptible.
    pub async fn generate(&self, prompt: &str) -> Result<Value, Error> {
        let started = tokio::time::Instant::now();
        let _slot = self.0.slots.try_acquire().map_err(|_| Error::Saturated)?;
        if prompt.len() > self.0.limits.prompt_bytes {
            return Err(Error::PromptTooLarge);
        }
        let result =
            tokio::time::timeout_at(started + self.0.limits.timeout, self.generate_inner(prompt))
                .await
                .map_err(|_| Error::Timeout)?;
        if started.elapsed() >= self.0.limits.timeout {
            return Err(Error::Timeout);
        }
        result
    }

    async fn generate_inner(&self, prompt: &str) -> Result<Value, Error> {
        let body = json!({
            "model": self.0.model,
            "n": 1,
            "stream": false,
            "response_format": { "type": "json_object" },
            "messages": [
                {
                    "role": "system",
                    "content": format!(
                        "Return only one JSON data object matching this JSON Schema. \
                         Do not return code, markdown, tools or explanations. \
                         Optional properties may be omitted. Schema: {}",
                        self.0.schema
                    )
                },
                { "role": "user", "content": prompt }
            ]
        });
        let body =
            bounded_json(&body, self.0.limits.request_bytes).map_err(|_| Error::RequestTooLarge)?;
        let mut request = self
            .0
            .http
            .post(self.0.endpoint.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .body(body);
        if let Some(credential) = &self.0.credential {
            request = request.header(header::AUTHORIZATION, credential.clone());
        }
        let mut response = request.send().await.map_err(transport_error)?;
        if !response.status().is_success() {
            return Err(Error::Upstream(response.status()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > self.0.limits.response_bytes as u64)
        {
            return Err(Error::ResponseTooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > self.0.limits.response_bytes.saturating_sub(bytes.len()) {
                return Err(Error::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let envelope: Completion =
            serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)?;
        let mut choices = envelope.choices.into_iter();
        let choice = choices.next().ok_or(Error::InvalidResponse)?;
        if choices.next().is_some()
            || choice.finish_reason != "stop"
            || choice.message.role != "assistant"
            || present(choice.message.refusal.as_ref())
            || present(choice.message.tool_calls.as_ref())
            || present(choice.message.function_call.as_ref())
        {
            return Err(Error::InvalidResponse);
        }
        let content = choice.message.content.ok_or(Error::InvalidResponse)?;
        let data = serde_json::from_str(&content).map_err(|_| Error::InvalidResponse)?;
        self.0
            .engine
            .validate_data(&data)
            .map_err(|_| Error::InvalidData)?;
        Ok(data)
    }
}

/// OpenAI-compatible servers differ in how they spell "no tool call" or
/// "no refusal": the field may be omitted, `null`, an empty array, an empty
/// object or an empty string. Only a non-empty value counts as present.
fn present(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn endpoint(raw: &str, policy: EndpointPolicy) -> Result<Url, ConfigError> {
    if raw.len() > 8192 || raw.chars().any(char::is_control) || raw.contains('\\') {
        return Err(ConfigError::Endpoint);
    }
    let url = Url::parse(raw).map_err(|_| ConfigError::Endpoint)?;
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""));
    if authority.is_none_or(|value| value.contains('@'))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host().is_none()
    {
        return Err(ConfigError::Endpoint);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http"
            if policy == EndpointPolicy::LoopbackHttp
                && match url.host() {
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    _ => false,
                } =>
        {
            Ok(url)
        }
        _ => Err(ConfigError::Endpoint),
    }
}

fn transport_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Transport
    }
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: String,
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Option<String>,
    refusal: Option<Value>,
    tool_calls: Option<Value>,
    function_call: Option<Value>,
}

struct BoundedBytes {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn bounded_json(value: &Value, limit: usize) -> Result<Vec<u8>, ()> {
    let mut writer = BoundedBytes {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value).map_err(|_| ())?;
    Ok(writer.bytes)
}
