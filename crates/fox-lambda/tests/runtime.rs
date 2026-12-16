//! `FoxLambda::run` against a local stand-in for the Lambda runtime API: it
//! hands out an HTTP event and a non-HTTP event and records what comes back.
//! One test per binary, because the runtime client reads process variables.

mod support;

use fox_framework::{FoxFactory, Method, ServerConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test]
async fn the_runtime_loop_answers_http_events_and_reports_other_events() {
    let mut results = support::runtime(vec![
        ("req-1", support::http_event("/prod/hello")),
        (
            "req-2",
            json!({ "Records": [{ "eventSource": "aws:sqs" }] }),
        ),
    ])
    .await;

    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .route(Method::GET, "/hello", |_| async {
            Ok(text("hello from lambda"))
        })
        .unwrap();
    let runtime = tokio::spawn(FoxLambda::new(app, LambdaConfig::default()).unwrap().run());

    let (path, body) = tokio::time::timeout(Duration::from_secs(10), results.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "/2018-06-01/runtime/invocation/req-1/response");
    let response: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["body"], "hello from lambda");

    let (path, body) = tokio::time::timeout(Duration::from_secs(10), results.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "/2018-06-01/runtime/invocation/req-2/error");
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["errorType"], "Fox.UnsupportedEvent");

    runtime.abort();
}
