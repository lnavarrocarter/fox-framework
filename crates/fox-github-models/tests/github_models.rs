//! GitHub Models over the shared OpenAI-compatible client, against a local
//! HTTP double replaying recorded responses.

#[path = "support/mock_http.rs"]
mod mock_http;

use fox_framework::{
    ai::EndpointPolicy,
    health::HealthCheck,
    models::{ChatModel, ChatRequest, Message, ModelError, StopReason, StreamEvent},
};
use fox_github_models::{GitHubModels, GitHubModelsConfig};
use mock_http::{Mock, Reply};
use serde_json::json;

fn client(mock: &Mock, organization: Option<&str>) -> GitHubModels {
    let mut config = GitHubModelsConfig::new("ghp_test_token", "openai/gpt-4.1");
    config.base_url = mock.base.clone();
    config.endpoint_policy = EndpointPolicy::LoopbackHttp;
    config.organization = organization.map(str::to_owned);
    config.retry = None;
    GitHubModels::new(config).unwrap()
}

#[tokio::test]
async fn chat_uses_token_and_api_version() {
    let mock = Mock::start(vec![Reply::json(
        200,
        json!({
            "id": "chatcmpl-1", "object": "chat.completion", "model": "gpt-4.1-2025-04-14",
            "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "pong"}}],
            "usage": {"prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10}
        }),
    )])
    .await;
    let model = client(&mock, Some("acme"));
    assert_eq!(model.provider(), "github");
    let response = model
        .chat(ChatRequest::new(vec![Message::user("ping")]))
        .await
        .unwrap();
    assert_eq!(response.text(), "pong");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    let sent = &mock.requests()[0];
    assert_eq!(sent.path, "/orgs/acme/inference/chat/completions");
    assert_eq!(sent.header("authorization"), Some("Bearer ghp_test_token"));
    assert_eq!(sent.header("x-github-api-version"), Some("2022-11-28"));
    assert_eq!(sent.body["model"], "openai/gpt-4.1");
}

#[tokio::test]
async fn streaming_rate_limit_and_health() {
    let chunks = vec![
        format!(
            "data: {}\n\n",
            json!({"model": "gpt-4.1", "choices": [{"index": 0, "delta": {"content": "po"}}]})
        ),
        format!(
            "data: {}\n\n",
            json!({"choices": [{"index": 0, "delta": {"content": "ng"}, "finish_reason": "stop"}]})
        ),
        "data: [DONE]\n\n".to_owned(),
    ];
    let mock = Mock::start(vec![
        Reply::stream("text/event-stream", chunks),
        Reply::json(429, json!({"error": {"code": "RateLimitReached"}}))
            .header("retry-after", "60"),
        Reply::json(200, json!([{"id": "openai/gpt-4.1"}])),
    ])
    .await;
    let model = client(&mock, None);
    let mut stream = model
        .stream(ChatRequest::new(vec![Message::user("ping")]))
        .await
        .unwrap();
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let StreamEvent::TextDelta(delta) = event.unwrap() {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "pong");
    let error = model
        .chat(ChatRequest::new(vec![Message::user("x")]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ModelError::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(60))
        }
    );
    assert!(model.health_check().check().await.is_ok());
    assert_eq!(mock.requests()[2].path, "/catalog/models");
}

/// Live smoke test: runs only with `FOX_LIVE_GITHUB_MODELS=1` and `GITHUB_TOKEN`.
#[tokio::test]
async fn live_github_models() {
    if std::env::var("FOX_LIVE_GITHUB_MODELS").as_deref() != Ok("1") {
        return;
    }
    let token = std::env::var("GITHUB_TOKEN").expect("GITHUB_TOKEN");
    let model = std::env::var("FOX_GITHUB_MODEL").unwrap_or_else(|_| "openai/gpt-4.1-mini".into());
    let client = GitHubModels::new(GitHubModelsConfig::new(token, model)).unwrap();
    let response = client
        .chat(
            ChatRequest::new(vec![Message::user("Reply with the single word: pong")])
                .max_tokens(16),
        )
        .await
        .unwrap();
    assert!(response.text().to_lowercase().contains("pong"));
}
