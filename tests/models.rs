#![cfg(feature = "ai")]
//! The OpenAI-compatible `ChatClient` against a scripted local server.

#[path = "support/mock_http.rs"]
mod mock_http;

use fox_framework::{
    ai::{ChatClient, ChatConfig, ConfigError, EndpointPolicy, transport::Header},
    health::HealthCheck,
    models::{
        ChatLimits, ChatModel, ChatRequest, Message, ModelError, StopReason, StreamEvent,
        ToolDefinition, generate_data,
    },
    resilience::RetryConfig,
    template::{EngineBuilder, Field, Record, Type},
};
use mock_http::{Mock, Reply};
use serde_json::json;
use std::time::Duration;

fn config(mock: &Mock) -> ChatConfig {
    let mut config = ChatConfig::new(format!("{}/v1/chat/completions", mock.base), "gpt-test");
    config.endpoint_policy = EndpointPolicy::LoopbackHttp;
    config.api_key = Some("sk-secret".into());
    config.retry = Some(RetryConfig {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(2),
        multiplier: 2.0,
        max_elapsed: None,
        seed: Some(1),
    });
    config.health_url = Some(format!("{}/v1/models?limit=1", mock.base));
    config
}

fn completion(content: serde_json::Value, finish: &str) -> serde_json::Value {
    json!({
        "model": "gpt-test-2026",
        "choices": [{"finish_reason": finish, "message": content}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 4}
    })
}

#[tokio::test]
async fn chat_maps_text_tools_and_usage() {
    let mock = Mock::start(vec![Reply::json(
        200,
        completion(
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "weather", "arguments": "{\"city\":\"Lima\"}"}}
            ]}),
            "tool_calls",
        ),
    )])
    .await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let request = ChatRequest::new(vec![Message::user("weather?")])
        .system("be brief")
        .tool(ToolDefinition::new(
            "weather",
            "w",
            json!({"type": "object"}),
        ));
    let response = client.chat(request).await.unwrap();
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.usage.total(), 15);
    assert_eq!(response.model, "gpt-test-2026");
    let call = response.tool_calls().next().unwrap();
    assert_eq!(call.arguments, json!({"city": "Lima"}));

    let sent = &mock.requests()[0];
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_eq!(sent.header("authorization"), Some("Bearer sk-secret"));
    assert_eq!(sent.body["model"], "gpt-test");
    assert_eq!(sent.body["stream"], false);
    assert_eq!(sent.body["messages"][0]["role"], "system");
    assert!(!format!("{:?}", config(&mock)).contains("sk-secret"));
}

#[tokio::test]
async fn transient_errors_retry_and_permanent_errors_do_not() {
    let ok = completion(json!({"role": "assistant", "content": "hi"}), "stop");
    let mock = Mock::start(vec![
        Reply::json(429, json!({})).header("retry-after", "0"),
        Reply::json(503, json!({})),
        Reply::json(200, ok),
    ])
    .await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let response = client
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(response.text(), "hi");
    assert_eq!(mock.requests().len(), 3);

    let mock = Mock::start(vec![Reply::json(401, json!({"error": "secret detail"}))]).await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let error = client
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(error, ModelError::Authentication);
    assert_eq!(mock.requests().len(), 1);

    let mock = Mock::start(vec![
        Reply::json(429, json!({})).header("retry-after", "7");
        3
    ])
    .await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let error = client
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ModelError::RateLimited {
            retry_after: Some(Duration::from_secs(7))
        }
    );
}

#[tokio::test]
async fn streaming_is_assembled_and_never_retried() {
    let events = [
        r#"{"model":"gpt-test-2026","choices":[{"delta":{"role":"assistant","content":"Hel"}}]}"#,
        r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":2,"completion_tokens":3}}"#,
    ];
    let mut chunks: Vec<String> = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    chunks.push("data: [DONE]\n\n".into());
    let mock = Mock::start(vec![Reply::stream("text/event-stream", chunks)]).await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let mut stream = client
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    let mut text = String::new();
    let mut finished = None;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::Finished {
                stop_reason, usage, ..
            } => finished = Some((stop_reason, usage.total())),
            StreamEvent::ToolCall(_) | StreamEvent::Opaque { .. } => panic!("no tools"),
        }
    }
    assert_eq!(text, "Hello");
    assert_eq!(finished, Some((StopReason::EndTurn, 5)));
    assert_eq!(mock.requests()[0].body["stream"], true);

    let mock = Mock::start(vec![Reply::json(503, json!({}))]).await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let error = client
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(error, ModelError::Overloaded { retry_after: None });
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn truncated_streams_and_saturation_fail_cleanly() {
    let chunk = r#"data: {"choices":[{"delta":{"content":"partial"}}]}"#.to_owned() + "\n\n";
    let mock = Mock::start(vec![Reply::stream("text/event-stream", vec![chunk])]).await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let stream = client
        .stream(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(
        stream.collect().await.unwrap_err(),
        ModelError::InvalidResponse
    );

    let mock = Mock::start(vec![
        Reply::json(200, completion(json!({"content": "a"}), "stop"))
            .delayed(Duration::from_millis(200)),
    ])
    .await;
    let mut config = config(&mock);
    config.limits = ChatLimits {
        concurrency: 1,
        ..ChatLimits::default()
    };
    let client = ChatClient::new(config).unwrap();
    let slow = client.chat(ChatRequest::new(vec![Message::user("x")]));
    let second = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        client
            .chat(ChatRequest::new(vec![Message::user("y")]))
            .await
    };
    let (first, second) = tokio::join!(slow, second);
    assert!(first.is_ok());
    assert_eq!(second.unwrap_err(), ModelError::Saturated);
}

#[tokio::test]
async fn health_check_and_typed_data_over_the_trait() {
    let engine = EngineBuilder::new("Page")
        .record(
            "Page",
            Record::new([("title", Field::required(Type::String))]).unwrap(),
        )
        .unwrap()
        .build()
        .unwrap();
    let mock = Mock::start(vec![
        Reply::json(200, json!({"data": []})),
        Reply::json(
            200,
            completion(json!({"content": "{\"title\":\"Fox\"}"}), "stop"),
        ),
        Reply::json(200, completion(json!({"content": "{\"title\":3}"}), "stop")),
    ])
    .await;
    let client = ChatClient::new(config(&mock)).unwrap();
    let health = client.health_check("openai").unwrap();
    assert!(health.check().await.is_ok());
    assert_eq!(mock.requests()[0].path, "/v1/models?limit=1");
    let data = generate_data(&client, &engine, "a page", 256)
        .await
        .unwrap();
    assert_eq!(data, json!({"title": "Fox"}));
    assert!(
        generate_data(&client, &engine, "a page", 256)
            .await
            .is_err()
    );
}

#[test]
fn invalid_configuration_is_rejected() {
    let mut config = ChatConfig::new("http://example.com/v1/chat/completions", "m");
    assert!(ChatClient::new(config.clone()).is_err());
    config.endpoint = "https://example.com/v1/chat/completions".into();
    config.model = "two words".into();
    assert!(ChatClient::new(config.clone()).is_err());
    config.model = "m".into();
    config.limits.concurrency = 0;
    assert!(ChatClient::new(config).is_err());
}

#[tokio::test]
async fn header_names_are_validated_without_panicking() {
    let mock = Mock::start(vec![Reply::json(
        200,
        completion(json!({"content": "ok"}), "stop"),
    )])
    .await;
    let mut good = config(&mock);
    good.headers = vec![Header::new("X-Custom-Tag", "fox")];
    let client = ChatClient::new(good).unwrap();
    client
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap();
    assert_eq!(mock.requests()[0].header("x-custom-tag"), Some("fox"));

    for name in ["bad name", "X-Bad\u{e9}", "", "Content-Type", "Host"] {
        let mut bad = config(&mock);
        bad.headers = vec![Header::new(name, "v")];
        assert_eq!(
            ChatClient::new(bad).unwrap_err(),
            ConfigError::Header,
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn health_check_passes_while_chat_slots_are_busy() {
    let mock = Mock::start(vec![
        Reply::json(200, completion(json!({"content": "slow"}), "stop"))
            .delayed(Duration::from_millis(200)),
        Reply::json(200, json!({"data": []})),
    ])
    .await;
    let mut config = config(&mock);
    config.limits = ChatLimits {
        concurrency: 1,
        ..ChatLimits::default()
    };
    let client = ChatClient::new(config).unwrap();
    let health = client.health_check("openai").unwrap();
    let busy = client.chat(ChatRequest::new(vec![Message::user("x")]));
    let probe = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        health.check().await
    };
    let (chat, probe) = tokio::join!(busy, probe);
    assert!(chat.is_ok());
    assert!(probe.is_ok(), "readiness must not fail on a busy provider");
}
