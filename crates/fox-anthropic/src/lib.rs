//! Anthropic Messages API (Claude) as a Fox [`ChatModel`].
//!
//! Supports system prompts, tool use, SSE streaming, typed errors (including
//! overloaded `529` and rate-limited `429` with their `retry-after` hint),
//! retries of non-streaming calls on transient errors only, `gen_ai.*` spans
//! without prompt or response content, and an optional health check.
//!
//! ```no_run
//! use fox_anthropic::{Anthropic, AnthropicConfig};
//! use fox_framework::models::{ChatModel, ChatRequest, Message};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let key = std::env::var("ANTHROPIC_API_KEY")?;
//! let claude = Anthropic::new(AnthropicConfig::new(key))?;
//! let reply = claude.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
//! println!("{}", reply.text());
//! # Ok(()) }
//! ```

use fox_framework::{
    ai::{
        ConfigError, EndpointPolicy,
        transport::{Header, ProviderHealth, Transport, TransportConfig, Url, parse_endpoint},
    },
    models::{
        ChatLimits, ChatModel, ChatRequest, ChatResponse, ChatStream, Message, ModelError,
        ModelFuture, Part, Role, StopReason, StreamEvent, ToolCall, ToolChoice, Usage, chat_span,
        record_error, record_response, sse::SseDecoder, valid_model,
    },
    resilience::RetryConfig,
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fmt};
use tracing::Instrument;

/// `gen_ai.provider.name` of this crate.
pub const PROVIDER: &str = "anthropic";

/// Default API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// Default model: Claude Opus 5.5.
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// Default `anthropic-version` header.
pub const DEFAULT_API_VERSION: &str = "2026-10-21";

/// Configuration. `Debug` redacts the API key.
#[derive(Clone)]
pub struct AnthropicConfig {
    /// API key, sent as `x-api-key`. Never read from the environment here.
    pub api_key: String,
    /// Model id, e.g. `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`.
    pub model: String,
    /// Base URL (HTTPS; plain HTTP only to loopback with
    /// [`EndpointPolicy::LoopbackHttp`], for tests and local gateways).
    pub base_url: String,
    /// Transport policy.
    pub endpoint_policy: EndpointPolicy,
    /// `anthropic-version` header.
    pub api_version: String,
    /// Optional `anthropic-beta` header value (comma-separated betas).
    pub beta: Option<String>,
    /// Shared limits.
    pub limits: ChatLimits,
    /// Retries of non-streaming calls on 429/529/5xx/timeouts; `None` disables.
    pub retry: Option<RetryConfig>,
}

impl AnthropicConfig {
    /// Defaults with the given API key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: DEFAULT_MODEL.into(),
            base_url: DEFAULT_BASE_URL.into(),
            endpoint_policy: EndpointPolicy::HttpsOnly,
            api_version: DEFAULT_API_VERSION.into(),
            beta: None,
            limits: ChatLimits::default(),
            retry: Some(RetryConfig::default()),
        }
    }

    /// Set the model id.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Check every field without building a client.
    pub fn validate(&self) -> Result<(), ConfigError> {
        Anthropic::new(self.clone()).map(|_| ())
    }
}

impl fmt::Debug for AnthropicConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicConfig")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("endpoint_policy", &self.endpoint_policy)
            .field("api_version", &self.api_version)
            .field("beta", &self.beta)
            .field("limits", &self.limits)
            .field("retry", &self.retry)
            .finish()
    }
}

/// An Anthropic chat model. Clones share the pool and concurrency limit.
#[derive(Clone)]
pub struct Anthropic {
    transport: Transport,
    messages: Url,
    models: Url,
    model: String,
}

impl fmt::Debug for Anthropic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Anthropic")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl Anthropic {
    /// Validate the configuration and build the client.
    pub fn new(config: AnthropicConfig) -> Result<Self, ConfigError> {
        if !valid_model(&config.model) {
            return Err(ConfigError::Model);
        }
        let base = config.base_url.trim_end_matches('/');
        let messages = parse_endpoint(&format!("{base}/v1/messages"), config.endpoint_policy)?;
        let models = parse_endpoint(&format!("{base}/v1/models"), config.endpoint_policy)?;
        let mut headers = vec![
            Header::secret("x-api-key", config.api_key),
            Header::new("anthropic-version", config.api_version),
        ];
        if let Some(beta) = config.beta {
            headers.push(Header::new("anthropic-beta", beta));
        }
        let transport = Transport::new(TransportConfig {
            provider: PROVIDER,
            limits: config.limits,
            retry: config.retry,
            headers,
        })?;
        Ok(Self {
            transport,
            messages,
            models,
            model: config.model,
        })
    }

    /// A readiness check that lists models (`GET /v1/models`).
    pub fn health_check(&self) -> ProviderHealth {
        ProviderHealth::new(PROVIDER, self.transport.clone(), self.models.clone())
    }
}

impl ChatModel for Anthropic {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
        Box::pin(async move {
            request.validate()?;
            let model = request.model.clone().unwrap_or_else(|| self.model.clone());
            let span = chat_span(PROVIDER, &model, request.max_tokens);
            async {
                let body = request_body(&request, &model, false);
                let result = async {
                    let bytes = self.transport.post_json(&self.messages, &body).await?;
                    parse_message(&bytes)
                }
                .await;
                let current = tracing::Span::current();
                match &result {
                    Ok(r) => record_response(&current, r.stop_reason, r.usage, &r.model),
                    Err(error) => record_error(&current, error),
                }
                result
            }
            .instrument(span)
            .await
        })
    }

    fn stream(&self, request: ChatRequest) -> ModelFuture<'_, ChatStream> {
        Box::pin(async move {
            request.validate()?;
            let model = request.model.clone().unwrap_or_else(|| self.model.clone());
            let span = chat_span(PROVIDER, &model, request.max_tokens);
            let body = request_body(&request, &model, true);
            let mut decoder = AnthropicStream::new(self.transport.limits().response_bytes, model);
            self.transport
                .post_stream(&self.messages, &body, span, move |chunk| {
                    decoder.push(chunk)
                })
                .await
        })
    }
}

// ---------------------------------------------------------------------------
// Wire format

/// Build a Messages API request body.
pub fn request_body(request: &ChatRequest, model: &str, stream: bool) -> Value {
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|message| {
            let content: Vec<Value> = message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text { text } => Some(json!({"type": "text", "text": text})),
                    Part::ToolCall(call) => Some(json!({
                        "type": "tool_use", "id": call.id, "name": call.name, "input": call.arguments,
                    })),
                    Part::ToolResult(result) => Some(json!({
                        "type": "tool_result",
                        "tool_use_id": result.call_id,
                        "content": result.content,
                        "is_error": result.is_error,
                    })),
                    Part::Opaque { provider, data } => (provider == PROVIDER).then(|| data.clone()),
                })
                .collect();
            json!({
                "role": match message.role { Role::User => "user", Role::Assistant => "assistant" },
                "content": content,
            })
        })
        .collect();
    let mut body = Map::new();
    body.insert("model".into(), model.into());
    body.insert("max_tokens".into(), request.max_tokens.into());
    body.insert("messages".into(), messages.into());
    if let Some(system) = &request.system {
        body.insert("system".into(), system.clone().into());
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), temperature.into());
    }
    if !request.stop.is_empty() {
        body.insert("stop_sequences".into(), request.stop.clone().into());
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({"name": tool.name, "description": tool.description, "input_schema": tool.input_schema})
            })
            .collect();
        body.insert("tools".into(), tools.into());
        let choice = match request.tool_choice {
            ToolChoice::Auto => "auto",
            ToolChoice::None => "none",
            ToolChoice::Required => "any",
        };
        body.insert("tool_choice".into(), json!({"type": choice}));
    }
    if stream {
        body.insert("stream".into(), true.into());
    }
    body.into()
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "max_tokens" | "model_context_window_exceeded" => StopReason::MaxTokens,
        "tool_use" => StopReason::ToolUse,
        "stop_sequence" => StopReason::StopSequence,
        "refusal" => StopReason::Refusal,
        _ => StopReason::Other,
    }
}

fn usage(value: Option<&Value>) -> Usage {
    let field = |name| {
        value
            .and_then(|u| u.get(name))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    Usage {
        input_tokens: field("input_tokens")
            .saturating_add(field("cache_read_input_tokens"))
            .saturating_add(field("cache_creation_input_tokens")),
        output_tokens: field("output_tokens"),
    }
}

/// Map a content block to a [`Part`]; unknown blocks are kept opaque.
fn block(value: Value) -> Result<Part, ModelError> {
    match value.get("type").and_then(Value::as_str) {
        Some("text") => Ok(Part::Text {
            text: value
                .get("text")
                .and_then(Value::as_str)
                .ok_or(ModelError::InvalidResponse)?
                .to_owned(),
        }),
        Some("tool_use") => {
            let text = |name| value.get(name).and_then(Value::as_str).map(str::to_owned);
            let arguments = value.get("input").cloned().unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return Err(ModelError::InvalidResponse);
            }
            Ok(Part::ToolCall(ToolCall {
                id: text("id").ok_or(ModelError::InvalidResponse)?,
                name: text("name").ok_or(ModelError::InvalidResponse)?,
                arguments,
            }))
        }
        Some(_) => Ok(Part::Opaque {
            provider: PROVIDER.into(),
            data: value,
        }),
        None => Err(ModelError::InvalidResponse),
    }
}

/// Parse a non-streaming Messages API response.
pub fn parse_message(bytes: &[u8]) -> Result<ChatResponse, ModelError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ModelError::InvalidResponse)?;
    if value.get("type").and_then(Value::as_str) != Some("message") {
        return Err(ModelError::InvalidResponse);
    }
    let content = value
        .get("content")
        .and_then(Value::as_array)
        .ok_or(ModelError::InvalidResponse)?;
    let parts = content
        .iter()
        .cloned()
        .map(block)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ChatResponse {
        message: Message {
            role: Role::Assistant,
            parts,
        },
        stop_reason: stop_reason(
            value
                .get("stop_reason")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        usage: usage(value.get("usage")),
        model: value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

enum Partial {
    Text,
    Tool {
        id: String,
        name: String,
        json: String,
    },
    /// Any other block (thinking, redacted thinking…), replayed opaquely.
    Other(Value),
}

/// Incremental decoder of a Messages API SSE stream.
pub struct AnthropicStream {
    sse: SseDecoder,
    blocks: BTreeMap<u64, Partial>,
    usage: Usage,
    stop: Option<StopReason>,
    model: String,
    done: bool,
}

impl AnthropicStream {
    /// A decoder; `limit` bounds a single event.
    pub fn new(limit: usize, model: String) -> Self {
        Self {
            sse: SseDecoder::new(limit),
            blocks: BTreeMap::new(),
            usage: Usage::default(),
            stop: None,
            model,
            done: false,
        }
    }

    /// Feed raw bytes (empty at end of body) and return completed events.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<StreamEvent>, ModelError> {
        let mut out = Vec::new();
        if self.done {
            return Ok(out);
        }
        for event in self
            .sse
            .push(chunk)
            .map_err(|_| ModelError::ResponseTooLarge)?
        {
            let value: Value =
                serde_json::from_str(&event.data).map_err(|_| ModelError::InvalidResponse)?;
            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
            match value.get("type").and_then(Value::as_str).unwrap_or("") {
                "message_start" => {
                    let message = value.get("message");
                    if let Some(model) =
                        message.and_then(|m| m.get("model")).and_then(Value::as_str)
                    {
                        self.model = model.to_owned();
                    }
                    self.usage = usage(message.and_then(|m| m.get("usage")));
                }
                "content_block_start" => {
                    if self.blocks.len() >= 1024 {
                        return Err(ModelError::InvalidResponse);
                    }
                    let block = value
                        .get("content_block")
                        .ok_or(ModelError::InvalidResponse)?;
                    let partial = match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block.get("text").and_then(Value::as_str)
                                && !text.is_empty()
                            {
                                out.push(StreamEvent::TextDelta(text.to_owned()));
                            }
                            Partial::Text
                        }
                        Some("tool_use") => Partial::Tool {
                            id: block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            json: String::new(),
                        },
                        _ => Partial::Other(block.clone()),
                    };
                    self.blocks.insert(index, partial);
                }
                "content_block_delta" => {
                    let delta = value.get("delta").ok_or(ModelError::InvalidResponse)?;
                    match (
                        self.blocks.get_mut(&index),
                        delta.get("type").and_then(Value::as_str),
                    ) {
                        (Some(Partial::Text), Some("text_delta")) => {
                            let text = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !text.is_empty() {
                                out.push(StreamEvent::TextDelta(text.to_owned()));
                            }
                        }
                        (Some(Partial::Tool { json, .. }), Some("input_json_delta")) => {
                            json.push_str(
                                delta
                                    .get("partial_json")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            );
                        }
                        (Some(Partial::Other(block)), Some(kind)) => {
                            // thinking_delta / signature_delta append to the
                            // field of the same name; others are ignored.
                            let field = match kind {
                                "thinking_delta" => "thinking",
                                "signature_delta" => "signature",
                                _ => continue,
                            };
                            let piece =
                                delta.get(field).and_then(Value::as_str).unwrap_or_default();
                            let Some(object) = block.as_object_mut() else {
                                return Err(ModelError::InvalidResponse);
                            };
                            let current = object.entry(field).or_insert_with(|| Value::from(""));
                            let mut text = current.as_str().unwrap_or_default().to_owned();
                            text.push_str(piece);
                            *current = Value::from(text);
                        }
                        (Some(_), _) => {}
                        (None, _) => return Err(ModelError::InvalidResponse),
                    }
                }
                "content_block_stop" => {
                    if let Some(Partial::Other(block)) = self.blocks.get(&index) {
                        out.push(StreamEvent::Opaque {
                            provider: PROVIDER.into(),
                            data: block.clone(),
                        });
                        self.blocks.remove(&index);
                    } else if let Some(Partial::Tool { id, name, json }) =
                        self.blocks.remove(&index)
                    {
                        let arguments = if json.trim().is_empty() {
                            json!({})
                        } else {
                            serde_json::from_str(&json).map_err(|_| ModelError::InvalidResponse)?
                        };
                        if id.is_empty() || name.is_empty() || !arguments.is_object() {
                            return Err(ModelError::InvalidResponse);
                        }
                        out.push(StreamEvent::ToolCall(ToolCall {
                            id,
                            name,
                            arguments,
                        }));
                    }
                }
                "message_delta" => {
                    if let Some(reason) = value
                        .get("delta")
                        .and_then(|d| d.get("stop_reason"))
                        .and_then(Value::as_str)
                    {
                        self.stop = Some(stop_reason(reason));
                    }
                    if let Some(output) = value
                        .get("usage")
                        .and_then(|u| u.get("output_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.usage.output_tokens = output;
                    }
                }
                "message_stop" => {
                    out.push(StreamEvent::Finished {
                        stop_reason: self.stop.ok_or(ModelError::InvalidResponse)?,
                        usage: self.usage,
                        model: std::mem::take(&mut self.model),
                    });
                    self.done = true;
                    return Ok(out);
                }
                "error" => {
                    let kind = value
                        .get("error")
                        .and_then(|e| e.get("type"))
                        .and_then(Value::as_str);
                    return Err(match kind {
                        Some("overloaded_error") => ModelError::Overloaded { retry_after: None },
                        Some("rate_limit_error") => ModelError::RateLimited { retry_after: None },
                        Some("api_error") => ModelError::Upstream(500),
                        _ => ModelError::InvalidResponse,
                    });
                }
                _ => {} // ping and future event types
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_the_key() {
        let config = AnthropicConfig::new("sk-ant-secret");
        assert!(!format!("{config:?}").contains("sk-ant-secret"));
        assert!(config.validate().is_ok());
        assert!(
            AnthropicConfig::new("k")
                .model("bad model")
                .validate()
                .is_err()
        );
        let mut plain = AnthropicConfig::new("k");
        plain.base_url = "http://api.example.com".into();
        assert!(plain.validate().is_err());
    }

    #[test]
    fn opaque_blocks_round_trip_only_to_anthropic() {
        let thinking = json!({"type": "thinking", "thinking": "", "signature": "sig"});
        let response = parse_message(
            json!({"type": "message", "model": "m", "stop_reason": "end_turn",
                   "content": [thinking.clone(), {"type": "text", "text": "hi"}],
                   "usage": {"input_tokens": 1, "output_tokens": 2}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let request = ChatRequest::new(vec![
            Message::user("q"),
            response.message,
            Message::user("more"),
        ]);
        let body = request_body(&request, "m", false);
        assert_eq!(body["messages"][1]["content"][0], thinking);
        let openai = fox_framework::ai::chat::openai_body(&request, "m", false);
        assert_eq!(openai["messages"][1]["content"], "hi");
    }
}
