//! Ollama's local `/api/chat` as a Fox [`ChatModel`]: tool calls, NDJSON
//! streaming, `gen_ai.*` spans and a health check on `/api/tags`.
//!
//! ```no_run
//! use fox_ollama::{Ollama, OllamaConfig};
//! use fox_framework::models::{ChatModel, ChatRequest, Message};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let llama = Ollama::new(OllamaConfig::new("llama3.2"))?;
//! let reply = llama.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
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
        ModelFuture, Part, Role, StopReason, StreamEvent, ToolCall, Usage, chat_span, record_error,
        record_response, sse::LineDecoder, valid_model,
    },
    resilience::RetryConfig,
};
use serde_json::{Map, Value, json};
use std::fmt;
use tracing::Instrument;

/// `gen_ai.provider.name` of this crate.
pub const PROVIDER: &str = "ollama";

/// Default local endpoint.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";

/// Configuration. `Debug` redacts the optional bearer token.
#[derive(Clone)]
pub struct OllamaConfig {
    /// Model tag, e.g. `llama3.2` or `qwen3:8b`.
    pub model: String,
    /// Base URL. Defaults to loopback HTTP; remote servers need HTTPS.
    pub base_url: String,
    /// Transport policy; [`EndpointPolicy::LoopbackHttp`] by default.
    pub endpoint_policy: EndpointPolicy,
    /// Optional bearer token for an authenticating reverse proxy.
    pub api_key: Option<String>,
    /// `keep_alive` sent with each request, e.g. `5m`.
    pub keep_alive: Option<String>,
    /// Shared limits.
    pub limits: ChatLimits,
    /// Retries of non-streaming calls on transient errors; `None` disables.
    pub retry: Option<RetryConfig>,
}

impl OllamaConfig {
    /// Defaults for a local Ollama.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            base_url: DEFAULT_BASE_URL.into(),
            endpoint_policy: EndpointPolicy::LoopbackHttp,
            api_key: None,
            keep_alive: None,
            limits: ChatLimits::default(),
            retry: Some(RetryConfig::default()),
        }
    }

    /// Check every field without building a client.
    pub fn validate(&self) -> Result<(), ConfigError> {
        Ollama::new(self.clone()).map(|_| ())
    }
}

impl fmt::Debug for OllamaConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaConfig")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("endpoint_policy", &self.endpoint_policy)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("keep_alive", &self.keep_alive)
            .field("limits", &self.limits)
            .field("retry", &self.retry)
            .finish()
    }
}

/// An Ollama chat model.
#[derive(Clone)]
pub struct Ollama {
    transport: Transport,
    chat: Url,
    tags: Url,
    model: String,
    keep_alive: Option<String>,
}

impl fmt::Debug for Ollama {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ollama")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl Ollama {
    /// Validate the configuration and build the client.
    pub fn new(config: OllamaConfig) -> Result<Self, ConfigError> {
        if !valid_model(&config.model) {
            return Err(ConfigError::Model);
        }
        if config.keep_alive.as_deref().is_some_and(|k| {
            k.is_empty()
                || k.len() > 32
                || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return Err(ConfigError::Limits);
        }
        let base = config.base_url.trim_end_matches('/');
        let chat = parse_endpoint(&format!("{base}/api/chat"), config.endpoint_policy)?;
        let tags = parse_endpoint(&format!("{base}/api/tags"), config.endpoint_policy)?;
        let mut headers = Vec::new();
        if let Some(key) = config.api_key {
            headers.push(Header::secret("authorization", format!("Bearer {key}")));
        }
        let transport = Transport::new(TransportConfig {
            provider: PROVIDER,
            limits: config.limits,
            retry: config.retry,
            headers,
        })?;
        Ok(Self {
            transport,
            chat,
            tags,
            model: config.model,
            keep_alive: config.keep_alive,
        })
    }

    /// A readiness check on `GET /api/tags`.
    pub fn health_check(&self) -> ProviderHealth {
        ProviderHealth::new(PROVIDER, self.transport.clone(), self.tags.clone())
    }

    fn body(&self, request: &ChatRequest, model: &str, stream: bool) -> Value {
        let mut body = request_body(request, model, stream);
        if let Some(keep_alive) = &self.keep_alive {
            body["keep_alive"] = keep_alive.clone().into();
        }
        body
    }
}

impl ChatModel for Ollama {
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
                let body = self.body(&request, &model, false);
                let result = async {
                    let bytes = self.transport.post_json(&self.chat, &body).await?;
                    let value: Value =
                        serde_json::from_slice(&bytes).map_err(|_| ModelError::InvalidResponse)?;
                    let mut chunk = Chunk::default();
                    chunk.apply(&value)?;
                    if !chunk.done {
                        return Err(ModelError::InvalidResponse);
                    }
                    Ok(chunk.response(model.clone()))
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
            let body = self.body(&request, &model, true);
            let mut decoder = OllamaStream::new(self.transport.limits().response_bytes, model);
            self.transport
                .post_stream(&self.chat, &body, span, move |chunk| decoder.push(chunk))
                .await
        })
    }
}

// ---------------------------------------------------------------------------
// Wire format

/// Build an `/api/chat` request body. [`fox_framework::models::ToolChoice`]
/// `Required` is treated as `Auto`; `None` omits the tools.
pub fn request_body(request: &ChatRequest, model: &str, stream: bool) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        match message.role {
            Role::User => {
                for part in &message.parts {
                    if let Part::ToolResult(result) = part {
                        messages.push(json!({"role": "tool", "tool_name": result.name, "content": result.content}));
                    }
                }
                let text = message.text();
                if !text.is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let calls: Vec<Value> = message
                    .tool_calls()
                    .map(|call| json!({"function": {"name": call.name, "arguments": call.arguments}}))
                    .collect();
                let mut entry = json!({"role": "assistant", "content": message.text()});
                if !calls.is_empty() {
                    entry["tool_calls"] = calls.into();
                }
                messages.push(entry);
            }
        }
    }
    let mut options = Map::new();
    options.insert("num_predict".into(), request.max_tokens.into());
    if let Some(temperature) = request.temperature {
        options.insert("temperature".into(), temperature.into());
    }
    if !request.stop.is_empty() {
        options.insert("stop".into(), request.stop.clone().into());
    }
    let mut body =
        json!({"model": model, "messages": messages, "stream": stream, "options": options});
    if !request.tools.is_empty() && request.tool_choice != fox_framework::models::ToolChoice::None {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({"type": "function", "function": {
                    "name": tool.name, "description": tool.description, "parameters": tool.input_schema,
                }})
            })
            .collect();
        body["tools"] = tools.into();
    }
    body
}

/// Accumulated state of one response (single object or NDJSON chunks).
#[derive(Default)]
struct Chunk {
    text: String,
    calls: Vec<ToolCall>,
    usage: Usage,
    reason: Option<String>,
    model: Option<String>,
    done: bool,
}

impl Chunk {
    /// Apply one JSON object; returns the new text delta and tool calls.
    fn apply(&mut self, value: &Value) -> Result<(String, Vec<ToolCall>), ModelError> {
        if value.get("error").is_some() {
            return Err(ModelError::Upstream(500));
        }
        if let Some(model) = value.get("model").and_then(Value::as_str) {
            self.model = Some(model.to_owned());
        }
        let mut delta = String::new();
        let mut calls = Vec::new();
        if let Some(message) = value.get("message") {
            if let Some(text) = message.get("content").and_then(Value::as_str) {
                delta.push_str(text);
                self.text.push_str(text);
            }
            for call in message
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if self.calls.len() >= fox_framework::models::MAX_TOOLS {
                    return Err(ModelError::InvalidResponse);
                }
                let function = call.get("function").ok_or(ModelError::InvalidResponse)?;
                let name = function
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or(ModelError::InvalidResponse)?;
                let arguments = match function.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(Value::String(raw)) => {
                        serde_json::from_str(raw).map_err(|_| ModelError::InvalidResponse)?
                    }
                    Some(value) => value.clone(),
                };
                if !arguments.is_object() {
                    return Err(ModelError::InvalidResponse);
                }
                let call = ToolCall {
                    id: format!("call_{}", self.calls.len()),
                    name: name.to_owned(),
                    arguments,
                };
                self.calls.push(call.clone());
                calls.push(call);
            }
        }
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            self.done = true;
            self.reason = value
                .get("done_reason")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let count = |name| value.get(name).and_then(Value::as_u64).unwrap_or(0);
            self.usage = Usage {
                input_tokens: count("prompt_eval_count"),
                output_tokens: count("eval_count"),
            };
        }
        Ok((delta, calls))
    }

    fn stop_reason(&self) -> StopReason {
        // Truncation wins: tool calls cut by the token limit must not run.
        if self.reason.as_deref() == Some("length") {
            return StopReason::MaxTokens;
        }
        if !self.calls.is_empty() {
            return StopReason::ToolUse;
        }
        match self.reason.as_deref() {
            Some("stop") | None => StopReason::EndTurn,
            Some("length") => StopReason::MaxTokens,
            Some(_) => StopReason::Other,
        }
    }

    fn response(self, requested: String) -> ChatResponse {
        let stop_reason = self.stop_reason();
        let mut parts = Vec::new();
        if !self.text.is_empty() {
            parts.push(Part::Text { text: self.text });
        }
        parts.extend(self.calls.into_iter().map(Part::ToolCall));
        ChatResponse {
            message: Message {
                role: Role::Assistant,
                parts,
            },
            stop_reason,
            usage: self.usage,
            model: self.model.unwrap_or(requested),
        }
    }
}

/// Incremental decoder of an `/api/chat` NDJSON stream.
pub struct OllamaStream {
    lines: LineDecoder,
    state: Chunk,
    requested: String,
}

impl OllamaStream {
    /// A decoder; `limit` bounds a single line.
    pub fn new(limit: usize, requested: String) -> Self {
        Self {
            lines: LineDecoder::new(limit),
            state: Chunk::default(),
            requested,
        }
    }

    /// Feed raw bytes (empty at end of body) and return completed events.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<StreamEvent>, ModelError> {
        let mut out = Vec::new();
        if self.state.done {
            return Ok(out);
        }
        let mut lines = self
            .lines
            .push(chunk)
            .map_err(|_| ModelError::ResponseTooLarge)?;
        if chunk.is_empty() {
            lines.extend(
                self.lines
                    .finish()
                    .map_err(|_| ModelError::InvalidResponse)?,
            );
        }
        for line in lines {
            let value: Value =
                serde_json::from_str(&line).map_err(|_| ModelError::InvalidResponse)?;
            let (delta, calls) = self.state.apply(&value)?;
            if !delta.is_empty() {
                out.push(StreamEvent::TextDelta(delta));
            }
            out.extend(calls.into_iter().map(StreamEvent::ToolCall));
            if self.state.done {
                out.push(StreamEvent::Finished {
                    stop_reason: self.state.stop_reason(),
                    usage: self.state.usage,
                    model: self
                        .state
                        .model
                        .clone()
                        .unwrap_or_else(|| self.requested.clone()),
                });
                return Ok(out);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fox_framework::models::{ToolDefinition, ToolResult};

    #[test]
    fn body_maps_tools_results_and_options() {
        let request = ChatRequest::new(vec![
            Message::user("weather?"),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall(ToolCall {
                    id: "call_0".into(),
                    name: "weather".into(),
                    arguments: json!({"city": "Lima"}),
                })],
            },
            Message::tool_results([ToolResult {
                call_id: "call_0".into(),
                name: "weather".into(),
                content: "sunny".into(),
                is_error: false,
            }]),
        ])
        .system("brief")
        .max_tokens(64)
        .tool(ToolDefinition::new(
            "weather",
            "w",
            json!({"type": "object"}),
        ));
        let body = request_body(&request, "llama3.2", false);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"]["city"],
            "Lima"
        );
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_name"], "weather");
        assert_eq!(body["options"]["num_predict"], 64);
        assert_eq!(body["tools"][0]["function"]["name"], "weather");
    }

    #[test]
    fn config_validation_and_redaction() {
        let mut config = OllamaConfig::new("llama3.2");
        config.api_key = Some("tok-secret".into());
        assert!(!format!("{config:?}").contains("tok-secret"));
        assert!(config.validate().is_ok());
        config.base_url = "http://ollama.internal:11434".into();
        assert!(config.validate().is_err());
        config.base_url = DEFAULT_BASE_URL.into();
        config.keep_alive = Some("5 m".into());
        assert!(config.validate().is_err());
    }
}
