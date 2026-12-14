//! Provider-neutral chat model contract (H10-A, #110).
//!
//! [`ChatModel`] is the trait every model provider implements: the
//! OpenAI-compatible client in [`crate::ai`] and the `fox-anthropic`,
//! `fox-ollama` and `fox-github-models` crates. Requests and responses use the
//! shared types in this module, so agents (`fox-agents`) and handlers can swap
//! providers without code changes.
//!
//! The module has no network code and no new dependencies: it only needs
//! `tokio` (for the bounded [`ChatStream`]) and `tracing` (for the
//! [`gen_ai` span conventions](chat_span)). Prompts and responses are never
//! recorded in spans, errors or `Debug` output of configurations.
//!
//! ```
//! use fox_framework::models::{ChatRequest, Message, ToolDefinition};
//! use serde_json::json;
//!
//! let request = ChatRequest::new(vec![Message::user("What is the weather in Lima?")])
//!     .system("Answer briefly.")
//!     .max_tokens(512)
//!     .tool(ToolDefinition::new(
//!         "weather",
//!         "Current weather for a city",
//!         json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}),
//!     ));
//! assert!(request.validate().is_ok());
//! ```

use crate::template::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{sync::mpsc, task::AbortHandle};

pub mod sse;

/// `tracing` target of every span emitted by model providers.
pub const TARGET: &str = "fox::gen_ai";

/// Largest accepted `max_tokens`.
pub const MAX_OUTPUT_TOKENS: u32 = 1_000_000;

/// Largest number of tools in one request.
pub const MAX_TOOLS: usize = 128;

/// Largest serialized JSON Schema of a single tool, in bytes.
pub const MAX_TOOL_SCHEMA_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Messages

/// Who wrote a [`Message`]. The system prompt is [`ChatRequest::system`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The user, including tool results sent back to the model.
    User,
    /// The model.
    Assistant,
}

/// A tool invocation requested by the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned id; tool results refer to it. Providers without ids
    /// (Ollama) get stable synthetic ids such as `call_0`.
    pub id: String,
    /// Tool name, matching a [`ToolDefinition::name`].
    pub name: String,
    /// Arguments as parsed JSON. They are **untrusted model output**: validate
    /// them before acting (`fox-agents` does so against the tool schema).
    pub arguments: Value,
}

/// The result of a [`ToolCall`], sent back to the model in a user message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    /// The [`ToolCall::id`] this answers.
    pub call_id: String,
    /// The tool name (some providers, such as Ollama, need it).
    pub name: String,
    /// Result text, usually JSON.
    pub content: String,
    /// Whether the tool failed; the model sees the failure and can recover.
    pub is_error: bool,
}

/// One piece of a [`Message`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Part {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// A tool call (assistant messages only).
    ToolCall(ToolCall),
    /// A tool result (user messages only).
    ToolResult(ToolResult),
    /// An opaque provider block (for example Anthropic thinking blocks) that
    /// must be sent back unchanged to the same provider; other providers skip it.
    Opaque {
        /// The provider that produced it ([`ChatModel::provider`]).
        provider: String,
        /// The raw block.
        data: Value,
    },
}

/// A conversation turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Author of the turn.
    pub role: Role,
    /// Ordered content.
    pub parts: Vec<Part>,
}

impl Message {
    /// A user turn with one text part.
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
        }
    }

    /// An assistant turn with one text part.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            parts: vec![Part::Text { text: text.into() }],
        }
    }

    /// A user turn carrying tool results.
    pub fn tool_results(results: impl IntoIterator<Item = ToolResult>) -> Self {
        Self {
            role: Role::User,
            parts: results.into_iter().map(Part::ToolResult).collect(),
        }
    }

    /// All text parts concatenated.
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The tool calls in this message, in order.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.parts.iter().filter_map(|part| match part {
            Part::ToolCall(call) => Some(call),
            _ => None,
        })
    }
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// 1–64 ASCII letters, digits, `_` or `-`; unique within a request.
    pub name: String,
    /// What the tool does, for the model.
    pub description: String,
    /// JSON Schema (an object schema) of the arguments.
    pub input_schema: Value,
}

impl ToolDefinition {
    /// A tool definition.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// Whether and how the model should call tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model decides.
    #[default]
    Auto,
    /// No tool calls; tools are still described.
    None,
    /// At least one tool call. Providers that cannot enforce it (Ollama)
    /// treat it as [`ToolChoice::Auto`].
    Required,
}

/// A chat completion request.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    /// Model override; `None` uses the provider's configured model.
    pub model: Option<String>,
    /// System prompt.
    pub system: Option<String>,
    /// Conversation so far; must not be empty.
    pub messages: Vec<Message>,
    /// Tools the model may call.
    pub tools: Vec<ToolDefinition>,
    /// Tool-calling policy.
    pub tool_choice: ToolChoice,
    /// Output token ceiling (1 – [`MAX_OUTPUT_TOKENS`]).
    pub max_tokens: u32,
    /// Sampling temperature (0.0 – 2.0), or the provider default.
    pub temperature: Option<f32>,
    /// Stop sequences (at most 16).
    pub stop: Vec<String>,
}

impl ChatRequest {
    /// A request with `max_tokens` 1024 and no tools.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            model: None,
            system: None,
            messages,
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            stop: Vec::new(),
        }
    }

    /// Set the system prompt.
    pub fn system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// Set the output token ceiling.
    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// Add a tool.
    pub fn tool(mut self, tool: ToolDefinition) -> Self {
        self.tools.push(tool);
        self
    }

    /// Override the provider's model.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Check the request shape before any network call. Providers call this.
    pub fn validate(&self) -> Result<(), ModelError> {
        let invalid = ModelError::InvalidRequest;
        if self.messages.is_empty() {
            return Err(invalid("messages must not be empty"));
        }
        if self.max_tokens == 0 || self.max_tokens > MAX_OUTPUT_TOKENS {
            return Err(invalid("max_tokens must be 1-1000000"));
        }
        if self
            .temperature
            .is_some_and(|t| !t.is_finite() || !(0.0..=2.0).contains(&t))
        {
            return Err(invalid("temperature must be 0.0-2.0"));
        }
        if self.stop.len() > 16 || self.stop.iter().any(|s| s.is_empty() || s.len() > 256) {
            return Err(invalid("at most 16 stop sequences of 1-256 bytes"));
        }
        if let Some(model) = &self.model
            && !valid_model(model)
        {
            return Err(invalid("invalid model identifier"));
        }
        if self.tools.len() > MAX_TOOLS {
            return Err(invalid("too many tools"));
        }
        let mut names = std::collections::HashSet::new();
        for tool in &self.tools {
            if !valid_tool_name(&tool.name) || !names.insert(tool.name.as_str()) {
                return Err(invalid("tool names must be unique 1-64 [A-Za-z0-9_-]"));
            }
            if tool.description.len() > 4096 {
                return Err(invalid("tool description exceeds 4096 bytes"));
            }
            if !tool.input_schema.is_object()
                || tool.input_schema.get("type").and_then(Value::as_str) != Some("object")
                || serde_json::to_vec(&tool.input_schema)
                    .map_or(true, |bytes| bytes.len() > MAX_TOOL_SCHEMA_BYTES)
            {
                return Err(invalid(
                    "tool input_schema must be an object schema up to 64 KiB",
                ));
            }
        }
        if self.tool_choice == ToolChoice::Required && self.tools.is_empty() {
            return Err(invalid("tool_choice required needs tools"));
        }
        for message in &self.messages {
            for part in &message.parts {
                match (message.role, part) {
                    (Role::User, Part::ToolCall(_)) => {
                        return Err(invalid("tool calls belong to assistant messages"));
                    }
                    (Role::Assistant, Part::ToolResult(_)) => {
                        return Err(invalid("tool results belong to user messages"));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// A model identifier: 1–256 bytes without whitespace or control characters.
pub fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn valid_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Why the model stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its turn.
    EndTurn,
    /// `max_tokens` was reached; the output is truncated.
    MaxTokens,
    /// The model wants tool results before continuing.
    ToolUse,
    /// A stop sequence was produced.
    StopSequence,
    /// The model or a provider filter refused.
    Refusal,
    /// Anything else the provider reported.
    Other,
}

impl StopReason {
    /// Stable lowercase name, used for `gen_ai.response.finish_reasons`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EndTurn => "end_turn",
            Self::MaxTokens => "max_tokens",
            Self::ToolUse => "tool_use",
            Self::StopSequence => "stop_sequence",
            Self::Refusal => "refusal",
            Self::Other => "other",
        }
    }
}

/// Token accounting reported by the provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Generated tokens.
    pub output_tokens: u64,
}

impl Usage {
    /// Input plus output tokens.
    pub fn total(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Accumulate another usage report.
    pub fn add(&mut self, other: Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
    }
}

/// A complete chat response.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatResponse {
    /// The assistant message (text and tool calls).
    pub message: Message,
    /// Why generation stopped.
    pub stop_reason: StopReason,
    /// Token accounting.
    pub usage: Usage,
    /// The model that answered, as reported by the provider.
    pub model: String,
}

impl ChatResponse {
    /// The assistant text.
    pub fn text(&self) -> String {
        self.message.text()
    }

    /// The tool calls requested, in order.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.message.tool_calls()
    }
}

// ---------------------------------------------------------------------------
// Errors

/// Why a model call failed. No variant carries prompt, response or upstream
/// error text, so errors are safe to log and to map to HTTP responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelError {
    /// The request was rejected locally before any network call.
    InvalidRequest(&'static str),
    /// The provider rejected the credential (401/403).
    Authentication,
    /// The model or endpoint does not exist (404).
    NotFound,
    /// The provider rate-limited the call (429).
    RateLimited {
        /// The provider's `retry-after` hint, if any (capped at one hour).
        retry_after: Option<Duration>,
    },
    /// The provider is overloaded (503, Anthropic 529).
    Overloaded {
        /// The provider's `retry-after` hint, if any (capped at one hour).
        retry_after: Option<Duration>,
    },
    /// The request is too large (local limit or 413).
    RequestTooLarge,
    /// Any other 4xx status; the body is not read.
    Rejected(u16),
    /// Any other 5xx status; the body is not read.
    Upstream(u16),
    /// A deadline expired.
    Timeout,
    /// Connection, TLS or body transfer failed.
    Transport,
    /// The response exceeded the configured byte limit.
    ResponseTooLarge,
    /// The response was malformed or incomplete.
    InvalidResponse,
    /// Local concurrency limit reached; the call was not sent.
    Saturated,
    /// A circuit breaker rejected the call; it was not sent.
    Unavailable,
}

impl ModelError {
    /// Whether retrying later may succeed: rate limits, overload, 5xx,
    /// timeouts and transport failures.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. }
                | Self::Overloaded { .. }
                | Self::Upstream(_)
                | Self::Timeout
                | Self::Transport
        )
    }

    /// Low-cardinality name for `error.type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::Authentication => "authentication",
            Self::NotFound => "not_found",
            Self::RateLimited { .. } => "rate_limited",
            Self::Overloaded { .. } => "overloaded",
            Self::RequestTooLarge => "request_too_large",
            Self::Rejected(_) => "rejected",
            Self::Upstream(_) => "upstream",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::ResponseTooLarge => "response_too_large",
            Self::InvalidResponse => "invalid_response",
            Self::Saturated => "saturated",
            Self::Unavailable => "unavailable",
        }
    }

    /// Map an HTTP status (and its `retry-after` hint) to an error.
    pub fn from_status(status: u16, retry_after: Option<Duration>) -> Self {
        match status {
            401 | 403 => Self::Authentication,
            404 => Self::NotFound,
            413 => Self::RequestTooLarge,
            429 => Self::RateLimited { retry_after },
            503 | 529 => Self::Overloaded { retry_after },
            400..=499 => Self::Rejected(status),
            _ => Self::Upstream(status),
        }
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => write!(f, "invalid model request: {reason}"),
            Self::Authentication => f.write_str("model provider rejected the credential"),
            Self::NotFound => f.write_str("model or endpoint not found"),
            Self::RateLimited { .. } => f.write_str("model provider rate limit"),
            Self::Overloaded { .. } => f.write_str("model provider overloaded"),
            Self::RequestTooLarge => f.write_str("model request too large"),
            Self::Rejected(status) => write!(f, "model provider rejected the request ({status})"),
            Self::Upstream(status) => write!(f, "model provider failed ({status})"),
            Self::Timeout => f.write_str("model call timed out"),
            Self::Transport => f.write_str("model transport failed"),
            Self::ResponseTooLarge => f.write_str("model response too large"),
            Self::InvalidResponse => f.write_str("invalid model response"),
            Self::Saturated => f.write_str("model capacity exhausted"),
            Self::Unavailable => f.write_str("model provider unavailable (circuit open)"),
        }
    }
}

impl std::error::Error for ModelError {}

#[cfg(feature = "resilience")]
impl From<crate::resilience::ResilienceError<ModelError>> for ModelError {
    fn from(error: crate::resilience::ResilienceError<ModelError>) -> Self {
        use crate::resilience::ResilienceError as R;
        match error {
            R::Timeout => Self::Timeout,
            R::CircuitOpen => Self::Unavailable,
            R::BulkheadFull => Self::Saturated,
            R::Inner(error) => error,
            R::RetriesExhausted { last, .. } => Self::from(*last),
        }
    }
}

/// Parse a `retry-after` header given in seconds; HTTP dates are ignored.
/// The hint is capped at one hour.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds: f64 = value.trim().parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds.min(3600.0)))
}

// ---------------------------------------------------------------------------
// The trait

/// Boxed future returned by [`ChatModel`] methods.
pub type ModelFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ModelError>> + Send + 'a>>;

/// A chat model provider.
///
/// Implementations validate the request with [`ChatRequest::validate`], apply
/// their timeouts, retries (non-streaming, transient errors only) and
/// concurrency limits, and emit a [`chat_span`].
pub trait ChatModel: Send + Sync + 'static {
    /// Provider name for `gen_ai.provider.name`, e.g. `anthropic`.
    fn provider(&self) -> &'static str;

    /// The configured default model.
    fn model(&self) -> &str;

    /// Run one chat completion.
    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse>;

    /// Stream one chat completion. The default runs [`ChatModel::chat`] and
    /// replays the response as events.
    fn stream(&self, request: ChatRequest) -> ModelFuture<'_, ChatStream> {
        Box::pin(async move { Ok(ChatStream::from_response(self.chat(request).await?)) })
    }
}

impl<M: ChatModel + ?Sized> ChatModel for Arc<M> {
    fn provider(&self) -> &'static str {
        (**self).provider()
    }
    fn model(&self) -> &str {
        (**self).model()
    }
    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
        (**self).chat(request)
    }
    fn stream(&self, request: ChatRequest) -> ModelFuture<'_, ChatStream> {
        (**self).stream(request)
    }
}

// ---------------------------------------------------------------------------
// Streaming

/// One streamed event.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    /// A piece of assistant text.
    TextDelta(String),
    /// A complete tool call (providers assemble partial arguments first).
    ToolCall(ToolCall),
    /// A complete opaque provider block (for example an Anthropic thinking
    /// block with its signature), kept so the turn can be replayed; see
    /// [`Part::Opaque`].
    Opaque {
        /// The provider that produced it.
        provider: String,
        /// The raw block.
        data: Value,
    },
    /// The last event of a successful stream.
    Finished {
        /// Why generation stopped.
        stop_reason: StopReason,
        /// Token accounting.
        usage: Usage,
        /// The model that answered.
        model: String,
    },
}

/// Sending half of a [`ChatStream`], used by providers.
#[derive(Clone, Debug)]
pub struct StreamSender(mpsc::Sender<Result<StreamEvent, ModelError>>);

impl StreamSender {
    /// Send an event; returns `false` once the consumer dropped the stream.
    pub async fn send(&self, event: Result<StreamEvent, ModelError>) -> bool {
        self.0.send(event).await.is_ok()
    }
}

/// A bounded stream of [`StreamEvent`]s. It ends after
/// [`StreamEvent::Finished`] or an error. Dropping it cancels the provider's
/// background work.
#[derive(Debug)]
pub struct ChatStream {
    events: mpsc::Receiver<Result<StreamEvent, ModelError>>,
    task: Option<AbortHandle>,
    done: bool,
}

impl Drop for ChatStream {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl ChatStream {
    /// A bounded channel: providers send events, the consumer reads them.
    /// `capacity` is clamped to 1–1024.
    pub fn channel(capacity: usize) -> (StreamSender, Self) {
        let (sender, events) = mpsc::channel(capacity.clamp(1, 1024));
        (
            StreamSender(sender),
            Self {
                events,
                task: None,
                done: false,
            },
        )
    }

    /// Abort `task` when this stream is dropped.
    pub fn abort_on_drop(mut self, task: AbortHandle) -> Self {
        self.task = Some(task);
        self
    }

    /// Replay a complete response as events.
    pub fn from_response(response: ChatResponse) -> Self {
        let mut events: Vec<Result<StreamEvent, ModelError>> = response
            .message
            .parts
            .into_iter()
            .filter_map(|part| match part {
                Part::Text { text } if text.is_empty() => None,
                Part::Text { text } => Some(Ok(StreamEvent::TextDelta(text))),
                Part::ToolCall(call) => Some(Ok(StreamEvent::ToolCall(call))),
                Part::Opaque { provider, data } => Some(Ok(StreamEvent::Opaque { provider, data })),
                Part::ToolResult(_) => None,
            })
            .collect();
        events.push(Ok(StreamEvent::Finished {
            stop_reason: response.stop_reason,
            usage: response.usage,
            model: response.model,
        }));
        let (sender, events_rx) = mpsc::channel(events.len());
        for event in events {
            let _ = sender.try_send(event);
        }
        Self {
            events: events_rx,
            task: None,
            done: false,
        }
    }

    /// The next event, or `None` after the stream ended.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, ModelError>> {
        if self.done {
            return None;
        }
        let event = self.events.recv().await;
        match &event {
            Some(Ok(StreamEvent::Finished { .. })) | Some(Err(_)) => self.done = true,
            None => {
                // The producer stopped without finishing: report it once.
                self.done = true;
                return Some(Err(ModelError::InvalidResponse));
            }
            _ => {}
        }
        event
    }

    /// Consume the stream and assemble a [`ChatResponse`]. Parts keep the
    /// order in which they were streamed, so opaque blocks can be replayed.
    pub async fn collect(mut self) -> Result<ChatResponse, ModelError> {
        let mut parts: Vec<Part> = Vec::new();
        while let Some(event) = self.next().await {
            match event? {
                StreamEvent::TextDelta(delta) => match parts.last_mut() {
                    Some(Part::Text { text }) => text.push_str(&delta),
                    _ => parts.push(Part::Text { text: delta }),
                },
                StreamEvent::ToolCall(call) => parts.push(Part::ToolCall(call)),
                StreamEvent::Opaque { provider, data } => {
                    parts.push(Part::Opaque { provider, data })
                }
                StreamEvent::Finished {
                    stop_reason,
                    usage,
                    model,
                } => {
                    return Ok(ChatResponse {
                        message: Message {
                            role: Role::Assistant,
                            parts,
                        },
                        stop_reason,
                        usage,
                        model,
                    });
                }
            }
        }
        Err(ModelError::InvalidResponse)
    }
}

// ---------------------------------------------------------------------------
// Telemetry

/// A client span for one chat call, following the OpenTelemetry GenAI
/// semantic conventions. Prompts, responses and tool arguments are never
/// recorded. Record the outcome with [`record_response`] or [`record_error`].
pub fn chat_span(provider: &'static str, request_model: &str, max_tokens: u32) -> tracing::Span {
    tracing::info_span!(
        target: "fox::gen_ai",
        "gen_ai.chat",
        otel.kind = "client",
        otel.name = %format_args!("chat {request_model}"),
        gen_ai.operation.name = "chat",
        gen_ai.provider.name = provider,
        gen_ai.system = provider,
        gen_ai.request.model = %request_model,
        gen_ai.request.max_tokens = max_tokens,
        gen_ai.response.model = tracing::field::Empty,
        gen_ai.response.finish_reasons = tracing::field::Empty,
        gen_ai.usage.input_tokens = tracing::field::Empty,
        gen_ai.usage.output_tokens = tracing::field::Empty,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    )
}

/// Record a successful outcome on a [`chat_span`].
pub fn record_response(span: &tracing::Span, stop_reason: StopReason, usage: Usage, model: &str) {
    span.record("gen_ai.response.model", model);
    span.record("gen_ai.response.finish_reasons", stop_reason.as_str());
    span.record("gen_ai.usage.input_tokens", usage.input_tokens);
    span.record("gen_ai.usage.output_tokens", usage.output_tokens);
}

/// Record a failure on a [`chat_span`].
pub fn record_error(span: &tracing::Span, error: &ModelError) {
    span.record("error.type", error.kind());
    span.record("otel.status_code", "ERROR");
}

// ---------------------------------------------------------------------------
// Limits shared by providers

/// Finite limits shared by HTTP model providers.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatLimits {
    /// Largest serialized request body, in bytes (1 B – 16 MiB).
    pub request_bytes: usize,
    /// Largest response body (or whole stream), in bytes (1 B – 64 MiB).
    pub response_bytes: usize,
    /// Deadline of one non-streaming attempt, and of a stream's connection
    /// and response headers (1 ms – 10 min).
    pub timeout: Duration,
    /// Longest gap between two stream chunks (1 ms – 10 min).
    pub stream_idle_timeout: Duration,
    /// Calls in flight at once, shared by clones; extra calls fail with
    /// [`ModelError::Saturated`] (1 – 1024).
    pub concurrency: usize,
    /// Buffered stream events (1 – 1024).
    pub stream_buffer: usize,
}

impl Default for ChatLimits {
    fn default() -> Self {
        Self {
            request_bytes: 4 * 1024 * 1024,
            response_bytes: 8 * 1024 * 1024,
            timeout: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(60),
            concurrency: 16,
            stream_buffer: 64,
        }
    }
}

impl ChatLimits {
    /// Check every limit is within its documented range.
    pub fn validate(&self) -> Result<(), &'static str> {
        let ten_minutes = Duration::from_secs(600);
        if !(1..=16 * 1024 * 1024).contains(&self.request_bytes) {
            return Err("request_bytes must be 1 B - 16 MiB");
        }
        if !(1..=64 * 1024 * 1024).contains(&self.response_bytes) {
            return Err("response_bytes must be 1 B - 64 MiB");
        }
        if self.timeout.is_zero() || self.timeout > ten_minutes {
            return Err("timeout must be 1 ms - 10 min");
        }
        if self.stream_idle_timeout.is_zero() || self.stream_idle_timeout > ten_minutes {
            return Err("stream_idle_timeout must be 1 ms - 10 min");
        }
        if !(1..=1024).contains(&self.concurrency) {
            return Err("concurrency must be 1-1024");
        }
        if !(1..=1024).contains(&self.stream_buffer) {
            return Err("stream_buffer must be 1-1024");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Typed data generation

/// Why [`generate_data`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataError {
    /// The model call failed.
    Model(ModelError),
    /// The engine's data schema is larger than 64 KiB.
    SchemaTooLarge,
    /// The answer was not exactly one JSON object, or was truncated or refused.
    InvalidResponse,
    /// The JSON does not satisfy the trusted engine's data type.
    InvalidData,
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(error) => error.fmt(f),
            Self::SchemaTooLarge => f.write_str("data schema exceeds 64 KiB"),
            Self::InvalidResponse => f.write_str("model did not return one JSON object"),
            Self::InvalidData => f.write_str("generated data failed type validation"),
        }
    }
}

impl std::error::Error for DataError {}

impl From<ModelError> for DataError {
    fn from(error: ModelError) -> Self {
        Self::Model(error)
    }
}

/// Ask any [`ChatModel`] for one JSON object matching the engine's data type,
/// and validate it with the same trusted engine as [`crate::ai::DataClient`]
/// would. No tools are offered; generated text is never compiled or rendered.
pub async fn generate_data<M: ChatModel + ?Sized>(
    model: &M,
    engine: &Engine,
    prompt: &str,
    max_tokens: u32,
) -> Result<Value, DataError> {
    let schema =
        serde_json::to_string(&engine.data_schema()).map_err(|_| DataError::SchemaTooLarge)?;
    if schema.len() > MAX_TOOL_SCHEMA_BYTES {
        return Err(DataError::SchemaTooLarge);
    }
    let request = ChatRequest::new(vec![Message::user(prompt)])
        .system(data_instruction(&schema))
        .max_tokens(max_tokens);
    let response = model.chat(request).await?;
    if response.stop_reason != StopReason::EndTurn
        && response.stop_reason != StopReason::StopSequence
        || response.tool_calls().next().is_some()
    {
        return Err(DataError::InvalidResponse);
    }
    let data: Value =
        serde_json::from_str(response.text().trim()).map_err(|_| DataError::InvalidResponse)?;
    if !data.is_object() {
        return Err(DataError::InvalidResponse);
    }
    engine
        .validate_data(&data)
        .map_err(|_| DataError::InvalidData)?;
    Ok(data)
}

/// The system instruction used for typed data generation.
pub fn data_instruction(schema: &str) -> String {
    format!(
        "Return only one JSON data object matching this JSON Schema. \
         Do not return code, markdown, tools or explanations. \
         Optional properties may be omitted. Schema: {schema}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validation_rejects_bad_shapes() {
        let ok = ChatRequest::new(vec![Message::user("hi")]);
        assert!(ok.validate().is_ok());
        assert!(ChatRequest::new(vec![]).validate().is_err());
        assert!(ok.clone().max_tokens(0).validate().is_err());
        let tool = ToolDefinition::new("a b", "", json!({"type": "object"}));
        assert!(ok.clone().tool(tool).validate().is_err());
        let tool = ToolDefinition::new("ok", "", json!({"type": "string"}));
        assert!(ok.clone().tool(tool).validate().is_err());
        let twice = ToolDefinition::new("t", "", json!({"type": "object"}));
        assert!(
            ok.clone()
                .tool(twice.clone())
                .tool(twice)
                .validate()
                .is_err()
        );
        let mut required = ok.clone();
        required.tool_choice = ToolChoice::Required;
        assert!(required.validate().is_err());
        let misplaced = ChatRequest::new(vec![Message {
            role: Role::User,
            parts: vec![Part::ToolCall(ToolCall {
                id: "1".into(),
                name: "t".into(),
                arguments: json!({}),
            })],
        }]);
        assert!(misplaced.validate().is_err());
    }

    #[test]
    fn status_mapping_and_transience() {
        let hint = Some(Duration::from_secs(2));
        assert_eq!(
            ModelError::from_status(429, hint),
            ModelError::RateLimited { retry_after: hint }
        );
        assert_eq!(
            ModelError::from_status(529, None),
            ModelError::Overloaded { retry_after: None }
        );
        assert_eq!(
            ModelError::from_status(401, None),
            ModelError::Authentication
        );
        assert_eq!(
            ModelError::from_status(422, None),
            ModelError::Rejected(422)
        );
        assert_eq!(
            ModelError::from_status(502, None),
            ModelError::Upstream(502)
        );
        assert!(ModelError::from_status(429, None).is_transient());
        assert!(!ModelError::Authentication.is_transient());
        assert_eq!(parse_retry_after("3"), Some(Duration::from_secs(3)));
        assert_eq!(parse_retry_after("99999"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    #[tokio::test]
    async fn streams_round_trip_and_report_truncation() {
        let response = ChatResponse {
            message: Message {
                role: Role::Assistant,
                parts: vec![
                    Part::Text { text: "hi".into() },
                    Part::ToolCall(ToolCall {
                        id: "c".into(),
                        name: "t".into(),
                        arguments: json!({"x": 1}),
                    }),
                ],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage {
                input_tokens: 3,
                output_tokens: 4,
            },
            model: "m".into(),
        };
        let collected = ChatStream::from_response(response.clone())
            .collect()
            .await
            .unwrap();
        assert_eq!(collected, response);

        let (sender, stream) = ChatStream::channel(4);
        assert!(sender.send(Ok(StreamEvent::TextDelta("x".into()))).await);
        drop(sender);
        assert_eq!(stream.collect().await, Err(ModelError::InvalidResponse));
    }

    #[test]
    fn limits_validate() {
        assert!(ChatLimits::default().validate().is_ok());
        let limits = ChatLimits {
            concurrency: 0,
            ..ChatLimits::default()
        };
        assert!(limits.validate().is_err());
    }
}
