//! Recorded Anthropic Messages API responses replayed by a local HTTP double.

#[path = "support/mock_http.rs"]
mod mock_http;

use fox_anthropic::{Anthropic, AnthropicConfig};
use fox_framework::{
    ai::EndpointPolicy,
    health::HealthCheck,
    models::{
        ChatModel, ChatRequest, Message, ModelError, Part, StopReason, StreamEvent, ToolDefinition,
        ToolResult,
    },
    resilience::RetryConfig,
};
use mock_http::{Mock, Reply};
use serde_json::json;
use std::time::Duration;

fn client(mock: &Mock) -> Anthropic {
    let mut config = AnthropicConfig::new("sk-ant-test").model("claude-opus-5-5");
    config.base_url = mock.base.clone();
    config.endpoint_policy = EndpointPolicy::LoopbackHttp;
    config.retry = Some(RetryConfig {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(2),
        multiplier: 2.0,
        max_elapsed: None,
        seed: Some(7),
    });
    Anthropic::new(config).unwrap()
}

fn weather() -> ToolDefinition {
    ToolDefinition::new(
        "get_weather",
        "Current weather",
        json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}),
    )
}

#[tokio::test]
async fn tool_use_round_trip() {
    let mock = Mock::start(vec![
        Reply::json(
            200,
            json!({
                "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
                "content": [
                    {"type": "thinking", "thinking": "", "signature": "EqQB"},
                    {"type": "text", "text": "Checking."},
                    {"type": "tool_use", "id": "toolu_01", "name": "get_weather", "input": {"city": "Lima"}}
                ],
                "stop_reason": "tool_use", "stop_sequence": null,
                "usage": {"input_tokens": 120, "output_tokens": 30, "cache_read_input_tokens": 10}
            }),
        ),
        Reply::json(
            200,
            json!({
                "id": "msg_02", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "Sunny, 24 °C."}],
                "stop_reason": "end_turn", "usage": {"input_tokens": 160, "output_tokens": 8}
            }),
        ),
    ])
    .await;
    let claude = client(&mock);
    let request = ChatRequest::new(vec![Message::user("Weather in Lima?")])
        .system("Be brief.")
        .tool(weather());
    let first = claude.chat(request.clone()).await.unwrap();
    assert_eq!(first.stop_reason, StopReason::ToolUse);
    assert_eq!(first.usage.input_tokens, 130);
    let call = first.tool_calls().next().unwrap().clone();
    assert_eq!(call.arguments, json!({"city": "Lima"}));

    let mut follow_up = request;
    follow_up.messages.push(first.message.clone());
    follow_up.messages.push(Message::tool_results([ToolResult {
        call_id: call.id,
        name: call.name,
        content: "{\"sky\":\"sunny\",\"c\":24}".into(),
        is_error: false,
    }]));
    let second = claude.chat(follow_up).await.unwrap();
    assert_eq!(second.text(), "Sunny, 24 °C.");

    let sent = mock.requests();
    assert_eq!(sent[0].path, "/v1/messages");
    assert_eq!(sent[0].header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(sent[0].header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(sent[0].body["system"], "Be brief.");
    assert_eq!(
        sent[0].body["tools"][0]["input_schema"]["required"][0],
        "city"
    );
    assert_eq!(sent[0].body["tool_choice"]["type"], "auto");
    // The thinking block is replayed unchanged; the tool result follows.
    assert_eq!(
        sent[1].body["messages"][1]["content"][0]["signature"],
        "EqQB"
    );
    assert_eq!(
        sent[1].body["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        sent[1].body["messages"][2]["content"][0]["tool_use_id"],
        "toolu_01"
    );
}

#[tokio::test]
async fn streaming_text_and_tool_calls() {
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_s", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": [], "stop_reason": null, "usage": {"input_tokens": 50, "output_tokens": 1}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        ("ping", json!({"type": "ping"})),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Let me "}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "check."}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_9", "name": "get_weather", "input": {}}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"city\": \"Li"}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "ma\"}"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 1}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 42}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    // Split one event across two chunks to exercise the decoder.
    let mut chunks: Vec<String> = events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect();
    let tail = chunks[3].split_off(10);
    chunks.insert(4, tail);
    let mock = Mock::start(vec![Reply::stream("text/event-stream", chunks)]).await;
    let claude = client(&mock);
    let mut stream = claude
        .stream(ChatRequest::new(vec![Message::user("Weather?")]).tool(weather()))
        .await
        .unwrap();
    let mut seen = Vec::new();
    while let Some(event) = stream.next().await {
        seen.push(event.unwrap());
    }
    assert_eq!(seen[0], StreamEvent::TextDelta("Let me ".into()));
    assert_eq!(seen[1], StreamEvent::TextDelta("check.".into()));
    let StreamEvent::ToolCall(call) = &seen[2] else {
        panic!("tool call expected")
    };
    assert_eq!(call.arguments, json!({"city": "Lima"}));
    let StreamEvent::Finished {
        stop_reason,
        usage,
        model,
    } = &seen[3]
    else {
        panic!("finish expected")
    };
    assert_eq!(
        (*stop_reason, usage.input_tokens, usage.output_tokens),
        (StopReason::ToolUse, 50, 42)
    );
    assert_eq!(model, "claude-opus-5-5");
    assert_eq!(mock.requests()[0].body["stream"], true);
}

#[tokio::test]
async fn streamed_thinking_and_tool_use_turn_replays_unchanged() {
    let events = [
        json!({"type": "message_start", "message": {"model": "claude-opus-5-5", "usage": {"input_tokens": 20}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Need "}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "weather."}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "EqQB"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "redacted_thinking", "data": "opaque"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": {}}}),
        json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"city\":\"Lima\"}"}}),
        json!({"type": "content_block_stop", "index": 2}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 9}}),
        json!({"type": "message_stop"}),
    ];
    let chunks = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    let done = json!({"type": "message", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "Sunny"}],
                      "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}});
    let mock = Mock::start(vec![
        Reply::stream("text/event-stream", chunks),
        Reply::json(200, done),
    ])
    .await;
    let claude = client(&mock);
    let request = ChatRequest::new(vec![Message::user("Weather?")]).tool(weather());
    let turn = claude
        .stream(request.clone())
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(turn.stop_reason, StopReason::ToolUse);
    let mut follow_up = request;
    follow_up.messages.push(turn.message);
    follow_up.messages.push(Message::tool_results([ToolResult {
        call_id: "toolu_1".into(),
        name: "get_weather".into(),
        content: "sunny".into(),
        is_error: false,
    }]));
    claude.chat(follow_up).await.unwrap();
    let replayed = &mock.requests()[1].body["messages"][1]["content"];
    assert_eq!(
        replayed[0],
        json!({"type": "thinking", "thinking": "Need weather.", "signature": "EqQB"})
    );
    assert_eq!(
        replayed[1],
        json!({"type": "redacted_thinking", "data": "opaque"})
    );
    assert_eq!(replayed[2]["type"], "tool_use");
    assert_eq!(replayed[2]["input"], json!({"city": "Lima"}));
}

#[tokio::test]
async fn overloaded_and_rate_limited_errors() {
    // 529 then 429, then success: non-streaming calls retry transient errors.
    let ok = json!({"type": "message", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}});
    let mock = Mock::start(vec![
        Reply::json(529, json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
        Reply::json(429, json!({"type": "error", "error": {"type": "rate_limit_error"}})).header("retry-after", "0"),
        Reply::json(200, ok),
    ])
    .await;
    let response = client(&mock)
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(response.text(), "ok");
    assert_eq!(mock.requests().len(), 3);

    let limited = Reply::json(
        429,
        json!({"type": "error", "error": {"type": "rate_limit_error"}}),
    )
    .header("retry-after", "12");
    let mock = Mock::start(vec![limited.clone(), limited.clone(), limited]).await;
    let error = client(&mock)
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ModelError::RateLimited {
            retry_after: Some(Duration::from_secs(12))
        }
    );
    assert_eq!(mock.requests().len(), 3);

    // Streams are never retried.
    let mock = Mock::start(vec![Reply::json(529, json!({})).header("retry-after", "3")]).await;
    let error = client(&mock)
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ModelError::Overloaded {
            retry_after: Some(Duration::from_secs(3))
        }
    );
    assert_eq!(mock.requests().len(), 1);

    // A mid-stream error event is surfaced as a typed error.
    let chunks = vec![
        format!(
            "event: message_start\ndata: {}\n\n",
            json!({"type": "message_start", "message": {"model": "m", "usage": {"input_tokens": 1}}})
        ),
        format!(
            "event: error\ndata: {}\n\n",
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})
        ),
    ];
    let mock = Mock::start(vec![Reply::stream("text/event-stream", chunks)]).await;
    let stream = client(&mock)
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(
        stream.collect().await.unwrap_err(),
        ModelError::Overloaded { retry_after: None }
    );

    // Authentication errors are permanent and do not leak the body.
    let mock = Mock::start(vec![Reply::json(
        401,
        json!({"error": {"message": "invalid x-api-key"}}),
    )])
    .await;
    let error = client(&mock)
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(error, ModelError::Authentication);
    assert!(!error.to_string().contains("x-api-key"));
}

#[tokio::test]
async fn refusal_and_health() {
    let mock = Mock::start(vec![
        Reply::json(200, json!({"data": [{"id": "claude-opus-5-5"}]})),
        Reply::json(
            200,
            json!({"type": "message", "model": "claude-opus-5-5", "content": [], "stop_reason": "refusal",
                   "stop_details": {"type": "refusal", "category": "cyber"}, "usage": {"input_tokens": 3, "output_tokens": 0}}),
        ),
    ])
    .await;
    let claude = client(&mock);
    assert!(claude.health_check().check().await.is_ok());
    assert_eq!(mock.requests()[0].path, "/v1/models");
    let response = claude
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(response.stop_reason, StopReason::Refusal);
    assert!(
        response
            .message
            .parts
            .iter()
            .all(|p| !matches!(p, Part::Text { .. }))
    );
}

/// Live smoke test: runs only with `FOX_LIVE_ANTHROPIC=1` and `ANTHROPIC_API_KEY`.
#[tokio::test]
async fn live_anthropic() {
    if std::env::var("FOX_LIVE_ANTHROPIC").as_deref() != Ok("1") {
        return;
    }
    let key = std::env::var("ANTHROPIC_API_KEY").expect("ANTHROPIC_API_KEY");
    let model = std::env::var("FOX_ANTHROPIC_MODEL").unwrap_or_else(|_| "claude-haiku-5-5".into());
    let claude = Anthropic::new(AnthropicConfig::new(key).model(model)).unwrap();
    let response = claude
        .chat(
            ChatRequest::new(vec![Message::user("Reply with the single word: pong")])
                .max_tokens(64),
        )
        .await
        .unwrap();
    assert!(response.text().to_lowercase().contains("pong"));
}
