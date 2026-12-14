//! OpenAI-compatible chat completions as a [`ChatModel`].

use super::{
    ConfigError, EndpointPolicy,
    transport::{Header, ProviderHealth, Transport, TransportConfig, parse_endpoint},
};
use crate::{
    models::{
        ChatLimits, ChatModel, ChatRequest, ChatResponse, ChatStream, Message, ModelError,
        ModelFuture, Part, Role, StopReason, StreamEvent, ToolCall, ToolChoice, Usage, chat_span,
        record_error, record_response, sse::SseDecoder, valid_model,
    },
    resilience::RetryConfig,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fmt};
use tracing::Instrument;

/// Configuration of an OpenAI-compatible [`ChatClient`]. `Debug` redacts the
/// endpoint and credential.
#[derive(Clone)]
pub struct ChatConfig {
    /// Complete chat-completions URL (HTTPS, no userinfo, query or fragment).
    pub endpoint: String,
    /// Default model; [`ChatRequest::model`] overrides it per call.
    pub model: String,
    /// Optional bearer credential; never read from the environment.
    pub api_key: Option<String>,
    /// Transport policy, normally [`EndpointPolicy::HttpsOnly`].
    pub endpoint_policy: EndpointPolicy,
    /// Shared limits.
    pub limits: ChatLimits,
    /// Retries of non-streaming calls on transient errors; `None` disables.
    pub retry: Option<RetryConfig>,
    /// `gen_ai.provider.name`, e.g. `openai`, `github`, `vllm`.
    pub provider: &'static str,
    /// Extra headers (for example API versions).
    pub headers: Vec<Header>,
    /// Optional URL for [`ChatClient::health_check`] (a cheap GET, such as a
    /// model list). Same transport rules as the endpoint, but a query is allowed.
    pub health_url: Option<String>,
}

impl ChatConfig {
    /// Defaults for everything except the endpoint and model.
    pub fn new(endpoint: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            model: model.into(),
            api_key: None,
            endpoint_policy: EndpointPolicy::HttpsOnly,
            limits: ChatLimits::default(),
            retry: Some(RetryConfig::default()),
            provider: "openai",
            headers: Vec::new(),
            health_url: None,
        }
    }
}

impl fmt::Debug for ChatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatConfig")
            .field("endpoint", &"[REDACTED]")
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("endpoint_policy", &self.endpoint_policy)
            .field("limits", &self.limits)
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

/// An OpenAI-compatible chat model (OpenAI, Azure-style gateways, vLLM,
/// LiteLLM, GitHub Models…). Supports tools and SSE streaming.
#[derive(Clone)]
pub struct ChatClient {
    transport: Transport,
    endpoint: Url,
    model: String,
    provider: &'static str,
    health_url: Option<Url>,
}

impl fmt::Debug for ChatClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatClient")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl ChatClient {
    /// Validate the configuration.
    pub fn new(config: ChatConfig) -> Result<Self, ConfigError> {
        let endpoint = parse_endpoint(&config.endpoint, config.endpoint_policy)?;
        if !valid_model(&config.model) {
            return Err(ConfigError::Model);
        }
        let health_url = config
            .health_url
            .as_deref()
            .map(|raw| {
                let (base, query) = raw.split_once('?').unwrap_or((raw, ""));
                let mut url = parse_endpoint(base, config.endpoint_policy)?;
                if !query.is_empty() {
                    url.set_query(Some(query));
                }
                Ok(url)
            })
            .transpose()?;
        let mut headers = config.headers;
        if let Some(key) = config.api_key {
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(ConfigError::Credential);
            }
            headers.push(Header::secret("authorization", format!("Bearer {key}")));
        }
        let transport = Transport::new(TransportConfig {
            provider: config.provider,
            limits: config.limits,
            retry: config.retry,
            headers,
        })?;
        Ok(Self {
            transport,
            endpoint,
            model: config.model,
            provider: config.provider,
            health_url,
        })
    }

    /// A readiness check against [`ChatConfig::health_url`], if configured.
    pub fn health_check(&self, name: impl Into<String>) -> Option<ProviderHealth> {
        self.health_url
            .clone()
            .map(|url| ProviderHealth::new(name, self.transport.clone(), url))
    }

    fn body(&self, request: &ChatRequest, model: &str, stream: bool) -> Value {
        openai_body(request, model, stream)
    }
}

impl ChatModel for ChatClient {
    fn provider(&self) -> &'static str {
        self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
        Box::pin(async move {
            request.validate()?;
            let model = request.model.clone().unwrap_or_else(|| self.model.clone());
            let span = chat_span(self.provider, &model, request.max_tokens);
            async {
                let body = self.body(&request, &model, false);
                let result = async {
                    let bytes = self.transport.post_json(&self.endpoint, &body).await?;
                    parse_completion(&bytes)
                }
                .await;
                match &result {
                    Ok(response) => record_response(
                        &tracing::Span::current(),
                        response.stop_reason,
                        response.usage,
                        &response.model,
                    ),
                    Err(error) => record_error(&tracing::Span::current(), error),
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
            let span = chat_span(self.provider, &model, request.max_tokens);
            let body = self.body(&request, &model, true);
            let mut decoder = OpenAiStream::new(self.transport.limits().response_bytes, model);
            self.transport
                .post_stream(&self.endpoint, &body, span, move |chunk| {
                    decoder.push(chunk)
                })
                .await
        })
    }
}

// ---------------------------------------------------------------------------
// Wire format

/// Build an OpenAI chat-completions request body.
pub fn openai_body(request: &ChatRequest, model: &str, stream: bool) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        match message.role {
            Role::User => {
                let text = message.text();
                for part in &message.parts {
                    if let Part::ToolResult(result) = part {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": result.call_id,
                            "content": result.content,
                        }));
                    }
                }
                if !text.is_empty() || message.parts.is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let text = message.text();
                let calls: Vec<Value> = message
                    .tool_calls()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {"name": call.name, "arguments": call.arguments.to_string()},
                        })
                    })
                    .collect();
                let mut entry = Map::new();
                entry.insert("role".into(), "assistant".into());
                entry.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        text.into()
                    },
                );
                if !calls.is_empty() {
                    entry.insert("tool_calls".into(), calls.into());
                }
                messages.push(entry.into());
            }
        }
    }
    let mut body = Map::new();
    body.insert("model".into(), model.into());
    body.insert("messages".into(), messages.into());
    body.insert("max_tokens".into(), request.max_tokens.into());
    body.insert("n".into(), 1.into());
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), temperature.into());
    }
    if !request.stop.is_empty() {
        body.insert("stop".into(), request.stop.clone().into());
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), tools.into());
        body.insert(
            "tool_choice".into(),
            match request.tool_choice {
                ToolChoice::Auto => "auto",
                ToolChoice::None => "none",
                ToolChoice::Required => "required",
            }
            .into(),
        );
    }
    body.insert("stream".into(), stream.into());
    if stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    body.into()
}

fn finish_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "length" => StopReason::MaxTokens,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Refusal,
        _ => StopReason::Other,
    }
}

fn arguments(raw: &str) -> Result<Value, ModelError> {
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let value: Value = serde_json::from_str(raw).map_err(|_| ModelError::InvalidResponse)?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(ModelError::InvalidResponse)
    }
}

#[derive(Deserialize)]
struct Completion {
    #[serde(default)]
    model: String,
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: Option<String>,
    message: WireMessage,
}

#[derive(Deserialize)]
struct WireMessage {
    content: Option<String>,
    #[serde(default)]
    refusal: Option<Value>,
    #[serde(default)]
    tool_calls: Option<Vec<WireCall>>,
}

#[derive(Deserialize)]
struct WireCall {
    id: String,
    function: WireFunction,
}

#[derive(Deserialize)]
struct WireFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

impl From<WireUsage> for Usage {
    fn from(usage: WireUsage) -> Self {
        Self {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
        }
    }
}

/// Parse a non-streaming chat-completions response.
pub fn parse_completion(bytes: &[u8]) -> Result<ChatResponse, ModelError> {
    let completion: Completion =
        serde_json::from_slice(bytes).map_err(|_| ModelError::InvalidResponse)?;
    let mut choices = completion.choices.into_iter();
    let choice = choices.next().ok_or(ModelError::InvalidResponse)?;
    if choices.next().is_some() {
        return Err(ModelError::InvalidResponse);
    }
    let mut parts = Vec::new();
    if let Some(text) = choice.message.content.filter(|text| !text.is_empty()) {
        parts.push(Part::Text { text });
    }
    for call in choice.message.tool_calls.unwrap_or_default() {
        parts.push(Part::ToolCall(ToolCall {
            id: call.id,
            name: call.function.name,
            arguments: arguments(&call.function.arguments)?,
        }));
    }
    let refused = super::present(choice.message.refusal.as_ref());
    let mut stop_reason = finish_reason(choice.finish_reason.as_deref().unwrap_or(""));
    if refused {
        stop_reason = StopReason::Refusal;
    }
    Ok(ChatResponse {
        message: Message {
            role: Role::Assistant,
            parts,
        },
        stop_reason,
        usage: completion.usage.unwrap_or_default().into(),
        model: completion.model,
    })
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Incremental decoder of an OpenAI-compatible SSE stream.
pub struct OpenAiStream {
    sse: SseDecoder,
    calls: BTreeMap<u64, PartialCall>,
    finish: Option<StopReason>,
    refused: bool,
    last_index: Option<u64>,
    usage: Usage,
    model: String,
    done: bool,
}

impl OpenAiStream {
    /// A decoder; `limit` bounds a single event, `model` is the requested model
    /// (replaced by the model the server reports).
    pub fn new(limit: usize, model: String) -> Self {
        Self {
            sse: SseDecoder::new(limit),
            calls: BTreeMap::new(),
            finish: None,
            refused: false,
            last_index: None,
            usage: Usage::default(),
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
            if event.data == "[DONE]" {
                let mut stop_reason = self.finish.ok_or(ModelError::InvalidResponse)?;
                // A refusal wins over the final finish_reason, as in parse_completion.
                if self.refused {
                    stop_reason = StopReason::Refusal;
                }
                for (_, call) in std::mem::take(&mut self.calls) {
                    if call.id.is_empty() || call.name.is_empty() {
                        return Err(ModelError::InvalidResponse);
                    }
                    out.push(StreamEvent::ToolCall(ToolCall {
                        id: call.id,
                        name: call.name,
                        arguments: arguments(&call.arguments)?,
                    }));
                }
                out.push(StreamEvent::Finished {
                    stop_reason,
                    usage: self.usage,
                    model: std::mem::take(&mut self.model),
                });
                self.done = true;
                return Ok(out);
            }
            let value: Value =
                serde_json::from_str(&event.data).map_err(|_| ModelError::InvalidResponse)?;
            if let Some(model) = value.get("model").and_then(Value::as_str)
                && !model.is_empty()
            {
                self.model = model.to_owned();
            }
            if let Some(usage) = value.get("usage").filter(|u| !u.is_null()) {
                let usage: WireUsage = serde_json::from_value(usage.clone())
                    .map_err(|_| ModelError::InvalidResponse)?;
                self.usage = usage.into();
            }
            let Some(choice) = value
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
            else {
                continue;
            };
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish = Some(finish_reason(reason));
            }
            let Some(delta) = choice.get("delta") else {
                continue;
            };
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(StreamEvent::TextDelta(text.to_owned()));
            }
            if super::present(delta.get("refusal")) {
                self.refused = true;
            }
            for call in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let index = match call.get("index").and_then(Value::as_u64) {
                    Some(index) => index,
                    // No index: a delta with a new id starts a new call; one
                    // without an id continues the current call.
                    None => {
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty());
                        let next = self.calls.keys().next_back().map_or(0, |last| last + 1);
                        match (self.last_index, id) {
                            (Some(last), None) => last,
                            (Some(last), Some(id))
                                if self
                                    .calls
                                    .get(&last)
                                    .is_some_and(|c| c.id.is_empty() || c.id == id) =>
                            {
                                last
                            }
                            _ => next,
                        }
                    }
                };
                self.last_index = Some(index);
                if self.calls.len() >= crate::models::MAX_TOOLS && !self.calls.contains_key(&index)
                {
                    return Err(ModelError::InvalidResponse);
                }
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    entry.id = id.to_owned();
                }
                if let Some(function) = call.get("function") {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        entry.name.push_str(name);
                    }
                    if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(arguments);
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ToolDefinition, ToolResult};

    #[test]
    fn body_maps_tools_and_results() {
        let request = ChatRequest::new(vec![
            Message::user("hi"),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall(ToolCall {
                    id: "c1".into(),
                    name: "t".into(),
                    arguments: json!({"a": 1}),
                })],
            },
            Message::tool_results([ToolResult {
                call_id: "c1".into(),
                name: "t".into(),
                content: "ok".into(),
                is_error: false,
            }]),
        ])
        .system("sys")
        .tool(ToolDefinition::new("t", "d", json!({"type": "object"})));
        let body = openai_body(&request, "m", false);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["arguments"],
            "{\"a\":1}"
        );
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "c1");
        assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
        assert_eq!(body["tool_choice"], "auto");
    }

    fn decode(chunks: &[&str]) -> Vec<StreamEvent> {
        let mut stream = OpenAiStream::new(1 << 16, "m".into());
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(
                stream
                    .push(format!("data: {chunk}\n\n").as_bytes())
                    .unwrap(),
            );
        }
        events
    }

    #[test]
    fn streamed_refusal_survives_the_final_finish_reason() {
        let events = decode(&[
            r#"{"choices":[{"delta":{"refusal":"I can't help with that."}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "[DONE]",
        ]);
        let Some(StreamEvent::Finished { stop_reason, .. }) = events.last() else {
            panic!("finish expected");
        };
        assert_eq!(*stop_reason, StopReason::Refusal);
    }

    #[test]
    fn tool_deltas_without_index_are_split_by_id() {
        let events = decode(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"a","function":{"name":"t","arguments":"{\"x\""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"function":{"arguments":":1}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"b","function":{"name":"u","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "[DONE]",
        ]);
        let calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(call) => {
                    Some((call.id.as_str(), call.name.as_str(), call.arguments.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(calls, [("a", "t", json!({"x": 1})), ("b", "u", json!({}))]);
    }

    #[test]
    fn stream_assembles_tool_calls() {
        let mut stream = OpenAiStream::new(1 << 16, "m".into());
        let chunks = [
            r#"data: {"model":"m-1","choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"t","arguments":"{\"x\""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":1}"}}]},"finish_reason":"tool_calls"}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":7}}"#,
            "data: [DONE]",
        ];
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(stream.push(format!("{chunk}\n\n").as_bytes()).unwrap());
        }
        assert_eq!(events[0], StreamEvent::TextDelta("Hi".into()));
        assert_eq!(
            events[1],
            StreamEvent::ToolCall(ToolCall {
                id: "c".into(),
                name: "t".into(),
                arguments: json!({"x": 1})
            })
        );
        assert_eq!(
            events[2],
            StreamEvent::Finished {
                stop_reason: StopReason::ToolUse,
                usage: Usage {
                    input_tokens: 5,
                    output_tokens: 7
                },
                model: "m-1".into()
            }
        );
    }
}
