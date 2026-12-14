//! Recorded Ollama `/api/chat` responses replayed by a local HTTP double.
//! No Ollama server is needed (and none runs in CI).

#[path = "support/mock_http.rs"]
mod mock_http;

use fox_framework::{
    health::HealthCheck,
    models::{
        ChatModel, ChatRequest, Message, ModelError, StopReason, StreamEvent, ToolDefinition,
    },
    resilience::RetryConfig,
};
use fox_ollama::{Ollama, OllamaConfig};
use mock_http::{Mock, Reply};
use serde_json::json;
use std::time::Duration;

fn client(mock: &Mock) -> Ollama {
    let mut config = OllamaConfig::new("llama3.2");
    config.base_url = mock.base.clone();
    config.keep_alive = Some("5m".into());
    config.retry = Some(RetryConfig {
        max_attempts: 2,
        initial_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(1),
        multiplier: 1.0,
        max_elapsed: None,
        seed: Some(3),
    });
    Ollama::new(config).unwrap()
}

#[tokio::test]
async fn chat_with_tool_calls() {
    let mock = Mock::start(vec![Reply::json(
        200,
        json!({
            "model": "llama3.2", "created_at": "2026-12-01T10:00:00Z",
            "message": {"role": "assistant", "content": "",
                        "tool_calls": [{"function": {"name": "get_weather", "arguments": {"city": "Lima"}}}]},
            "done": true, "done_reason": "stop", "prompt_eval_count": 40, "eval_count": 12
        }),
    )])
    .await;
    let request =
        ChatRequest::new(vec![Message::user("Weather in Lima?")]).tool(ToolDefinition::new(
            "get_weather",
            "Current weather",
            json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        ));
    let response = client(&mock).chat(request).await.unwrap();
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.usage.total(), 52);
    let call = response.tool_calls().next().unwrap();
    assert_eq!(
        (call.id.as_str(), call.name.as_str()),
        ("call_0", "get_weather")
    );
    let sent = &mock.requests()[0];
    assert_eq!(sent.path, "/api/chat");
    assert_eq!(sent.body["stream"], false);
    assert_eq!(sent.body["keep_alive"], "5m");
    assert_eq!(sent.body["tools"][0]["function"]["name"], "get_weather");
}

#[tokio::test]
async fn ndjson_streaming() {
    let lines = [
        json!({"model": "llama3.2", "message": {"role": "assistant", "content": "Hel"}, "done": false}),
        json!({"model": "llama3.2", "message": {"role": "assistant", "content": "lo"}, "done": false}),
        json!({"model": "llama3.2", "message": {"role": "assistant", "content": ""}, "done": true,
               "done_reason": "length", "prompt_eval_count": 5, "eval_count": 2}),
    ];
    let mut body = lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    // Arbitrary chunk boundaries, including mid-line.
    let rest = body.split_off(30);
    let mock = Mock::start(vec![Reply::stream(
        "application/x-ndjson",
        vec![body, rest],
    )])
    .await;
    let mut stream = client(&mock)
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    let mut text = String::new();
    let mut finish = None;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Finished {
                stop_reason, usage, ..
            } => finish = Some((stop_reason, usage.total())),
            StreamEvent::ToolCall(_) | StreamEvent::Opaque { .. } => panic!("no tools"),
        }
    }
    assert_eq!(text, "Hello");
    assert_eq!(finish, Some((StopReason::MaxTokens, 7)));
    assert_eq!(mock.requests()[0].body["stream"], true);
}

#[tokio::test]
async fn truncated_tool_calls_report_max_tokens() {
    let truncated = json!({
        "model": "llama3.2",
        "message": {"role": "assistant", "content": "",
                    "tool_calls": [{"function": {"name": "get_weather", "arguments": {"city": "Li"}}}]},
        "done": true, "done_reason": "length", "prompt_eval_count": 4, "eval_count": 64
    });
    let mock = Mock::start(vec![
        Reply::json(200, truncated.clone()),
        Reply::stream("application/x-ndjson", vec![format!("{truncated}\n")]),
    ])
    .await;
    let ollama = client(&mock);
    let response = ollama
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(response.stop_reason, StopReason::MaxTokens);
    let streamed = ollama
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(streamed.stop_reason, StopReason::MaxTokens);
}

#[tokio::test]
async fn errors_and_health() {
    let mock = Mock::start(vec![
        Reply::json(404, json!({"error": "model 'nope' not found"})),
        Reply::json(200, json!({"models": []})),
    ])
    .await;
    let ollama = client(&mock);
    let error = ollama
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(error, ModelError::NotFound);
    assert!(ollama.health_check().check().await.is_ok());
    assert_eq!(mock.requests()[1].path, "/api/tags");

    // An error line mid-stream fails the stream.
    let chunks = vec![
        format!("{}\n", json!({"message": {"content": "a"}, "done": false})),
        format!("{}\n", json!({"error": "out of memory"})),
    ];
    let mock = Mock::start(vec![Reply::stream("application/x-ndjson", chunks)]).await;
    let stream = client(&mock)
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(
        stream.collect().await.unwrap_err(),
        ModelError::Upstream(500)
    );

    // A stream that ends without `done` is incomplete.
    let chunks = vec![format!(
        "{}\n",
        json!({"message": {"content": "a"}, "done": false})
    )];
    let mock = Mock::start(vec![Reply::stream("application/x-ndjson", chunks)]).await;
    let stream = client(&mock)
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(
        stream.collect().await.unwrap_err(),
        ModelError::InvalidResponse
    );
}
