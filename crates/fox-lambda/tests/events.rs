//! API Gateway and Function URL events, through a real Fox router.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fox_framework::{
    App, FoxFactory, HttpError, Method, Response, ServerConfig,
    health::HealthConfig,
    json,
    streaming::{Realtime, SseEvent, StreamLimits},
    text,
};
use fox_lambda::{EventKind, FoxLambda, LambdaConfig, LambdaError};
use http_body_util::Full;
use serde_json::{Value, json};
use std::time::Duration;

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn app(config: ServerConfig) -> App {
    let realtime = Realtime::new(StreamLimits::default()).unwrap();
    FoxFactory::create(config)
        .unwrap()
        .route(Method::GET, "/users/:id", |request| async move {
            let tags: Vec<&str> = request
                .headers()
                .get_all("x-tag")
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect();
            json(&json!({
                "id": request.param("id"),
                "query": request.uri().query(),
                "tags": tags,
                "cookie": request.headers().get("cookie").map(|v| v.to_str().unwrap()),
                "peer": request.peer_addr().ip().to_string(),
            }))
        })
        .unwrap()
        .route(Method::GET, "/files/:name", |request| async move {
            Ok(text(request.param("name").unwrap_or_default().to_owned()))
        })
        .unwrap()
        .route(Method::GET, "/prod/status", |_| async {
            Ok(text("app status"))
        })
        .unwrap()
        .route(Method::GET, "/header", |request| async move {
            let value = request.headers().get("x-name").unwrap().as_bytes().to_vec();
            Ok(Response::new(Full::new(value.into())))
        })
        .unwrap()
        .route(Method::POST, "/upload", |request| async move {
            let mut response = Response::new(Full::new(request.body().clone()));
            response.headers_mut().insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/octet-stream"),
            );
            Ok(response)
        })
        .unwrap()
        .route(Method::GET, "/cookies", |_| async {
            let mut response = text("set");
            for cookie in ["a=1; Path=/", "b=2; HttpOnly"] {
                response
                    .headers_mut()
                    .append(http::header::SET_COOKIE, cookie.parse().unwrap());
            }
            response
                .headers_mut()
                .append("x-many", http::HeaderValue::from_static("one"));
            response
                .headers_mut()
                .append("x-many", http::HeaderValue::from_static("two"));
            Ok(response)
        })
        .unwrap()
        .route(Method::GET, "/boom", |_| async {
            Err::<Response, _>(HttpError::internal("database password leaked?"))
        })
        .unwrap()
        .route(Method::GET, "/panic", |_| async {
            if true {
                panic!("handler bug");
            }
            Ok(text(""))
        })
        .unwrap()
        .route(Method::GET, "/slow", |_| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(text("late"))
        })
        .unwrap()
        .route(Method::GET, "/big", |_| async {
            Ok(text("x".repeat(4096)))
        })
        .unwrap()
        .route(Method::GET, "/events", move |_| {
            let realtime = realtime.clone();
            async move {
                let (response, sender) = realtime.sse()?;
                tokio::spawn(async move {
                    sender.send(SseEvent::new("one")).await.unwrap();
                    sender.send(SseEvent::new("two")).await.unwrap();
                });
                Ok(response)
            }
        })
        .unwrap()
        .route(Method::GET, "/forever", {
            let realtime = Realtime::new(StreamLimits::default()).unwrap();
            move |_| {
                let realtime = realtime.clone();
                async move {
                    let (response, sender) = realtime.sse()?;
                    // A heartbeat stream that never ends on its own.
                    tokio::spawn(async move {
                        while sender.send(SseEvent::new("tick")).await.is_ok() {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    });
                    Ok(response)
                }
            }
        })
        .unwrap()
        .health_endpoints(HealthConfig::default())
        .unwrap()
}

fn lambda() -> FoxLambda {
    FoxLambda::new(app(ServerConfig::default()), LambdaConfig::default()).unwrap()
}

/// A payload 2.0 event for `method path` (no stage, no body).
fn v2(method: &str, path: &str) -> Value {
    let mut event = fixture("http_api");
    event["rawPath"] = json!(path);
    event["rawQueryString"] = json!("");
    event["requestContext"]["http"]["method"] = json!(method);
    event["requestContext"]["stage"] = json!("$default");
    event
}

fn body_json(response: &Value) -> Value {
    assert_eq!(response["isBase64Encoded"], json!(false), "{response}");
    serde_json::from_str(response["body"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn rest_api_events_keep_repeated_headers_and_query_values() {
    let event = fixture("rest_api");
    assert_eq!(EventKind::detect(&event), Some(EventKind::RestApi));
    let response = lambda().handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(
        response["multiValueHeaders"]["content-type"],
        json!(["application/json"])
    );
    assert!(response.get("cookies").is_none());
    let body = body_json(&response);
    assert_eq!(body["id"], "42");
    // Keys come back sorted; repeated values keep their order and are encoded.
    assert_eq!(body["query"], "page=2&tag=one&tag=two%20words");
    assert_eq!(body["tags"], json!(["a", "b"]));
    assert_eq!(body["peer"], "203.0.113.7");
}

#[tokio::test]
async fn http_api_events_lose_the_stage_and_pass_cookies() {
    let event = fixture("http_api");
    assert_eq!(EventKind::detect(&event), Some(EventKind::HttpApi));
    let response = lambda().handle(event.clone()).await.unwrap();
    assert_eq!(response["statusCode"], 200, "{response}");
    let body = body_json(&response);
    assert_eq!(body["id"], "42");
    assert_eq!(body["query"], "tag=one&tag=two%20words&page=2");
    assert_eq!(body["cookie"], "session=abc; theme=dark");
    assert_eq!(body["tags"], json!(["a,b"]));
    assert_eq!(body["peer"], "205.255.255.176");

    // With stage stripping off, the stage is part of the path.
    let keep = FoxLambda::new(
        app(ServerConfig::default()),
        LambdaConfig {
            strip_stage: false,
            ..LambdaConfig::default()
        },
    )
    .unwrap();
    let response = keep.handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 404);
}

#[tokio::test]
async fn function_urls_carry_binary_bodies_both_ways() {
    let event = fixture("function_url");
    assert_eq!(EventKind::detect(&event), Some(EventKind::FunctionUrl));
    let response = lambda().handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["isBase64Encoded"], true);
    assert_eq!(
        STANDARD.decode(response["body"].as_str().unwrap()).unwrap(),
        [0x00, 0x01, 0x02, 0xff, 0x80, b'[', b'f', b'o', b'x', b']']
    );
    assert_eq!(
        response["headers"]["content-type"],
        "application/octet-stream"
    );
}

#[tokio::test]
async fn set_cookie_becomes_the_cookies_list_and_repeated_headers_join() {
    let response = lambda().handle(v2("GET", "/cookies")).await.unwrap();
    assert_eq!(response["cookies"], json!(["a=1; Path=/", "b=2; HttpOnly"]));
    assert_eq!(response["headers"]["x-many"], "one, two");
    assert!(response["headers"].get("set-cookie").is_none());

    let mut rest = fixture("rest_api");
    rest["path"] = json!("/cookies");
    let response = lambda().handle(rest).await.unwrap();
    assert_eq!(
        response["multiValueHeaders"]["set-cookie"],
        json!(["a=1; Path=/", "b=2; HttpOnly"])
    );
    assert_eq!(
        response["multiValueHeaders"]["x-many"],
        json!(["one", "two"])
    );
}

#[tokio::test]
async fn base_path_is_removed_before_routing() {
    let lambda = FoxLambda::new(
        app(ServerConfig::default()),
        LambdaConfig {
            base_path: Some("/api".into()),
            ..LambdaConfig::default()
        },
    )
    .unwrap();
    let response = lambda.handle(v2("GET", "/api/users/9")).await.unwrap();
    assert_eq!(body_json(&response)["id"], "9");
    // Only whole segments match.
    let response = lambda.handle(v2("GET", "/apiusers/9")).await.unwrap();
    assert_eq!(response["statusCode"], 404);
}

#[tokio::test]
async fn errors_map_to_http_responses() {
    let lambda = lambda();
    for (method, path, status) in [
        ("GET", "/nope", 404),
        ("DELETE", "/users/1", 405),
        ("GET", "/boom", 500),
        ("GET", "/panic", 500),
    ] {
        let response = lambda.handle(v2(method, path)).await.unwrap();
        assert_eq!(response["statusCode"], status, "{method} {path}");
        assert!(!response["body"].as_str().unwrap().contains("password"));
        assert!(response["headers"].get("connection").is_none());
    }
}

#[tokio::test]
async fn health_endpoints_answer() {
    let lambda = lambda();
    for path in ["/healthz", "/readyz"] {
        let response = lambda.handle(v2("GET", path)).await.unwrap();
        assert_eq!(response["statusCode"], 200, "{path}");
    }
}

#[tokio::test]
async fn head_keeps_the_length_without_a_body() {
    let response = lambda().handle(v2("HEAD", "/big")).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["body"], "");
    assert_eq!(response["headers"]["content-length"], "4096");
}

#[tokio::test]
async fn sse_responses_are_buffered() {
    let response = lambda().handle(v2("GET", "/events")).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["body"], "data: one\n\ndata: two\n\n");
    assert!(
        response["headers"]["content-type"]
            .as_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
}

#[tokio::test]
async fn limits_apply() {
    let config = ServerConfig {
        max_body_bytes: 4,
        request_timeout: Duration::from_millis(200),
        ..ServerConfig::default()
    };
    let lambda = FoxLambda::new(
        app(config),
        LambdaConfig {
            max_response_bytes: 1024,
            ..LambdaConfig::default()
        },
    )
    .unwrap();
    // Body over max_body_bytes.
    let response = lambda.handle(fixture("function_url")).await.unwrap();
    assert_eq!(response["statusCode"], 413);
    // Handler slower than request_timeout.
    let response = lambda.handle(v2("GET", "/slow")).await.unwrap();
    assert_eq!(response["statusCode"], 408);
    // Response payload over max_response_bytes.
    let response = lambda.handle(v2("GET", "/big")).await.unwrap();
    assert_eq!(response["statusCode"], 500);
    assert_eq!(response["body"], "response too large");
}

#[tokio::test]
async fn malformed_http_events_get_400() {
    let lambda = lambda();
    let mut event = fixture("function_url");
    event["body"] = json!("%%% not base64");
    let response = lambda.handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 400);
    assert_eq!(response["body"], "invalid base64 body");

    let mut event = v2("GET", "/healthz");
    event["headers"]["bad header"] = json!("x");
    let response = lambda.handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 400);

    let mut event = v2("GET", "/healthz");
    event["requestContext"]["http"]["method"] = json!("G E T");
    assert_eq!(lambda.handle(event).await.unwrap()["statusCode"], 400);
}

#[tokio::test]
async fn paths_with_spaces_and_unicode_are_encoded_for_routing() {
    let mut event = fixture("rest_api");
    event["path"] = json!("/users/josé maría");
    let response = lambda().handle(event).await.unwrap();
    assert_eq!(body_json(&response)["id"], "josé maría");
}

#[tokio::test]
async fn other_events_are_function_errors() {
    let sqs = json!({ "Records": [{ "eventSource": "aws:sqs", "body": "hi" }] });
    assert!(matches!(
        lambda().handle(sqs).await,
        Err(LambdaError::UnsupportedEvent)
    ));
    let alb = json!({
        "httpMethod": "GET", "path": "/healthz",
        "requestContext": { "elb": { "targetGroupArn": "arn:aws:elasticloadbalancing:..." } }
    });
    assert!(matches!(
        lambda().handle(alb).await,
        Err(LambdaError::UnsupportedEvent)
    ));
}

#[tokio::test]
async fn literal_percent_signs_survive_decoded_and_raw_paths() {
    let lambda = lambda();
    // Payload 1.0 paths are decoded: a `%` is a literal character.
    for (path, name) in [("/files/a%41", "a%41"), ("/files/100%", "100%")] {
        let mut event = fixture("rest_api");
        event["path"] = json!(path);
        let response = lambda.handle(event).await.unwrap();
        assert_eq!(response["body"], name, "{path}");
    }
    // Payload 2.0 raw paths keep their escapes; invalid characters are escaped.
    for (path, name) in [
        ("/files/a%2541", "a%41"),
        ("/files/a%20b", "a b"),
        ("/files/a b", "a b"),
        ("/files/100%", "100%"),
        ("/files/caf%C3%A9", "café"),
    ] {
        let response = lambda.handle(v2("GET", path)).await.unwrap();
        assert_eq!(response["body"], name, "{path}");
    }
}

#[tokio::test]
async fn non_ascii_header_values_are_accepted() {
    let mut event = v2("GET", "/header");
    event["headers"]["x-name"] = json!("josé");
    let response = lambda().handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 200, "{response}");
    assert_eq!(response["body"], "josé");
    // Control characters are still rejected.
    let mut event = v2("GET", "/header");
    event["headers"]["x-name"] = json!("a\nb");
    assert_eq!(lambda().handle(event).await.unwrap()["statusCode"], 400);
}

#[tokio::test]
async fn http_api_payload_1_0_strips_the_stage_and_answers_in_1_0_format() {
    let event = fixture("http_api_v1");
    assert_eq!(EventKind::detect(&event), Some(EventKind::HttpApiV1));
    let response = lambda().handle(event).await.unwrap();
    assert_eq!(response["statusCode"], 200, "{response}");
    assert_eq!(
        response["multiValueHeaders"]["content-type"],
        json!(["application/json"])
    );
    let body = body_json(&response);
    assert_eq!(body["id"], "42");
    assert_eq!(body["query"], "page=2");
    assert_eq!(body["tags"], json!(["a", "b"]));
    assert_eq!(body["peer"], "198.51.100.23");
}

#[tokio::test]
async fn the_stage_is_only_stripped_when_the_path_carries_it() {
    let lambda = lambda();
    // A custom domain maps to the `prod` stage without putting it in the
    // path, so `/prod/status` is the app's own route.
    for name in ["http_api", "http_api_v1"] {
        let mut event = fixture(name);
        event["requestContext"]["domainName"] = json!("api.example.com");
        event["rawPath"] = json!("/prod/status");
        event["path"] = json!("/prod/status");
        let response = lambda.handle(event).await.unwrap();
        assert_eq!(response["body"], "app status", "{name}");
    }
    // REST APIs never put the stage in `path`.
    let mut event = fixture("rest_api");
    event["path"] = json!("/prod/status");
    let response = lambda.handle(event).await.unwrap();
    assert_eq!(response["body"], "app status");
    // On the execute-api domain the stage is stripped.
    let mut event = fixture("http_api");
    event["rawPath"] = json!("/prod/prod/status");
    let response = lambda.handle(event).await.unwrap();
    assert_eq!(response["body"], "app status");
}

#[tokio::test]
async fn endless_sse_returns_what_it_sent_before_the_invocation_deadline() {
    let lambda = FoxLambda::new(
        app(ServerConfig::default()),
        LambdaConfig {
            deadline_margin: Duration::from_millis(300),
            ..LambdaConfig::default()
        },
    )
    .unwrap();
    let started = std::time::Instant::now();
    let deadline = std::time::SystemTime::now() + Duration::from_millis(1000);
    let response = lambda
        .handle_until(v2("GET", "/forever"), deadline)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(600), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(1000), "{elapsed:?}");
    assert_eq!(response["statusCode"], 200);
    let body = response["body"].as_str().unwrap();
    assert!(body.starts_with("data: tick\n\n"), "{body}");
    assert!(body.matches("data: tick").count() >= 5, "{body}");

    // A plain handler slower than the invocation deadline gets 408 in time.
    let started = std::time::Instant::now();
    let deadline = std::time::SystemTime::now() + Duration::from_millis(800);
    let response = lambda
        .handle_until(v2("GET", "/slow"), deadline)
        .await
        .unwrap();
    assert_eq!(response["statusCode"], 408);
    assert!(started.elapsed() < Duration::from_millis(800));
}
