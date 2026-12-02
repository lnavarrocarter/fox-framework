#![cfg(feature = "server")]

use fox_framework::web::{Cors, CorsConfig, RateLimitConfig, RateLimiter};
use fox_framework::{
    App, FoxFactory, HttpError, Method, ServerConfig, StatusCode,
    api::{JsonApi, Operation},
    json,
    observe::Observability,
    render::HttpRenderer,
    template::{Engine, EngineBuilder, Field, Helper, Record, Type},
    text,
};
use serde_json::{Value, json as value};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

struct Running {
    address: SocketAddr,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}
fn app() -> App {
    FoxFactory::create(ServerConfig {
        listen_addr: ([127, 0, 0, 1], 0).into(),
        request_timeout: Duration::from_secs(1),
        max_body_bytes: 4096,
        ..ServerConfig::default()
    })
    .unwrap()
}
async fn start(app: App) -> Running {
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (shutdown, receiver) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = receiver.await;
    }));
    Running {
        address,
        shutdown,
        task,
    }
}
async fn request(address: SocketAddr, wire: &str) -> String {
    exchange(address, wire, false).await
}
async fn exchange(address: SocketAddr, wire: &str, half_close: bool) -> String {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(wire.as_bytes()).await.unwrap();
        if half_close {
            stream.shutdown().await.unwrap();
        }
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline")
}
async fn get(address: SocketAddr, path: &str) -> String {
    request(
        address,
        &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
    )
    .await
}
async fn post(address: SocketAddr, path: &str, media: &str, body: &str) -> String {
    request(address, &format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())).await
}
async fn stop(server: Running) {
    server.shutdown.send(()).unwrap();
    timeout(Duration::from_secs(5), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
fn engine() -> Arc<Engine> {
    Arc::new(
        EngineBuilder::new("Payload")
            .record(
                "Payload",
                Record::new([
                    ("name", Field::required(Type::String)),
                    ("note", Field::optional(Type::String)),
                    ("tags", Field::required(Type::Array(Box::new(Type::String)))),
                ])
                .unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    )
}
async fn echo(_: fox_framework::Request, data: Value) -> Result<Value, HttpError> {
    Ok(data)
}

#[tokio::test]
async fn explicit_pipeline_counts_preflight_and_invalid_json_before_cors_and_validation() {
    let registry = engine();
    let invoked = Arc::new(AtomicUsize::new(0));
    let calls = invoked.clone();
    let api = JsonApi::new()
        .route(
            Operation::new(
                "save",
                Method::POST,
                "/items/:id",
                Some(registry.clone()),
                registry,
            ),
            move |_, data| {
                calls.fetch_add(1, Ordering::Relaxed);
                async move { Ok(data) }
            },
        )
        .unwrap();
    let limiter = RateLimiter::new(RateLimitConfig {
        capacity: 2,
        refill_per_second: 0.0001,
        max_keys: 4,
    })
    .unwrap();
    let cors = Cors::new(CorsConfig {
        origins: vec!["https://client.example".into()],
        methods: vec![Method::POST],
        headers: vec!["Content-Type".into()],
        credentials: false,
    })
    .unwrap();
    let observer = Observability::new(4).unwrap();
    let server = start(
        api.mount(
            app()
                .observability(observer.clone())
                .middleware(move |request, next| {
                    let limiter = limiter.clone();
                    async move { limiter.run(request, next).await }
                })
                .middleware(move |request, next| {
                    let cors = cors.clone();
                    async move { cors.run(request, next).await }
                }),
        )
        .unwrap(),
    )
    .await;
    let preflight = request(server.address,"OPTIONS /items/1 HTTP/1.1\r\nHost: localhost\r\nOrigin: https://client.example\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: Content-Type\r\nConnection: close\r\n\r\n").await;
    assert!(preflight.starts_with("HTTP/1.1 204"), "{preflight}");
    let malformed = request(server.address,"POST /items/1 HTTP/1.1\r\nHost: localhost\r\nOrigin: https://client.example\r\nContent-Type: application/json\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{").await;
    assert!(malformed.starts_with("HTTP/1.1 400"), "{malformed}");
    assert!(
        malformed
            .to_lowercase()
            .contains("access-control-allow-origin: https://client.example")
    );
    let limited = request(server.address,"POST /items/1 HTTP/1.1\r\nHost: localhost\r\nOrigin: https://denied.example\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    assert!(limited.starts_with("HTTP/1.1 429"), "{limited}");
    assert!(limited.to_lowercase().contains("retry-after:"));
    assert_eq!(invoked.load(Ordering::Relaxed), 0);
    assert_eq!(observer.snapshot().completed, 3);
    stop(server).await;
}

#[tokio::test]
async fn typed_routes_share_validation_and_linked_openapi_without_an_implicit_endpoint() {
    let registry = engine();
    let api = JsonApi::new()
        .route(
            Operation::new(
                "save",
                Method::POST,
                "/items/:id",
                Some(registry.clone()),
                registry.clone(),
            ),
            |request, data| async move {
                if request.param("id") == Some("invalid-output") {
                    Ok(value!({"name":42,"tags":[]}))
                } else {
                    Ok(data)
                }
            },
        )
        .unwrap();
    let document = api.document("Example", "1");
    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(
        document["paths"]["/items/{id}"]["post"]["operationId"],
        "save"
    );
    assert_eq!(
        document["paths"]["/items/{id}"]["post"]["parameters"][0]["required"],
        true
    );
    let schema = value!({
        "$ref":document["paths"]["/items/{id}"]["post"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "components": document["components"]
    });
    let validator = jsonschema::validator_for(&schema).unwrap();
    for data in [
        value!({"name":"A","tags":[]}),
        value!({"name":42,"tags":[]}),
        value!({"name":"A","tags":[],"note":null}),
        value!({"name":"A","tags":[],"unknown":true}),
        value!([]),
    ] {
        assert_eq!(
            validator.is_valid(&data),
            registry.validate_data(&data).is_ok(),
            "{data}"
        );
    }
    let served_document = document.clone();
    let server = start(
        api.mount(app())
            .unwrap()
            .route(Method::GET, "/schema", move |_| {
                let document = served_document.clone();
                async move { json(&document) }
            })
            .unwrap(),
    )
    .await;
    for (media, body, status) in [
        ("application/json", r#"{"name":"A","tags":[]}"#, "200"),
        (
            "application/problem+json",
            r#"{"name":"A","tags":[]}"#,
            "200",
        ),
        ("text/plain", r#"{"name":"A","tags":[]}"#, "415"),
        ("application/+json", r#"{"name":"A","tags":[]}"#, "415"),
        ("application/json", "{", "400"),
        ("application/json", r#"{"name":23,"tags":[]}"#, "422"),
        (
            "application/json",
            r#"{"name":"A","tags":[],"note":null}"#,
            "422",
        ),
        (
            "application/json",
            r#"{"name":"A","tags":[],"secret":"must-not-reflect"}"#,
            "422",
        ),
        ("application/json", "[]", "422"),
    ] {
        let response = post(server.address, "/items/42", media, body).await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
        assert!(!response.contains("must-not-reflect"));
    }
    let invalid = post(
        server.address,
        "/items/invalid-output",
        "application/json",
        r#"{"name":"A","tags":[]}"#,
    )
    .await;
    assert!(invalid.starts_with("HTTP/1.1 500"), "{invalid}");
    let invalid_body: Value =
        serde_json::from_str(invalid.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(invalid_body, value!({"error":"Internal Server Error"}));
    assert!(
        get(server.address, "/openapi.json")
            .await
            .starts_with("HTTP/1.1 404")
    );
    let published = get(server.address, "/schema").await;
    assert_eq!(
        serde_json::from_str::<Value>(published.split_once("\r\n\r\n").unwrap().1).unwrap(),
        document
    );
    stop(server).await;
}

#[test]
fn metadata_rejects_duplicate_ids_ambiguous_routes_and_inconsistent_parameter_names() {
    let registry = engine();
    for (id, method, path) in [
        ("same", Method::GET, "/other"),
        ("new", Method::POST, "/items/:id"),
        ("new", Method::GET, "/items/:different"),
    ] {
        let api = JsonApi::new()
            .route(
                Operation::new(
                    "same",
                    Method::POST,
                    "/items/:id",
                    Some(registry.clone()),
                    registry.clone(),
                ),
                echo,
            )
            .unwrap();
        assert!(
            api.route(
                Operation::new(id, method, path, None, registry.clone()),
                echo
            )
            .is_err()
        );
    }
    let api = JsonApi::new()
        .route(
            Operation::new("a_response_X", Method::GET, "/a", None, registry.clone()),
            echo,
        )
        .unwrap()
        .route(Operation::new("a", Method::GET, "/b", None, registry), echo)
        .unwrap();
    let doc = api.document("API", "1");
    assert_eq!(doc["components"]["schemas"].as_object().unwrap().len(), 3);
}

fn renderer(source: &str) -> HttpRenderer {
    let registry = engine();
    let bundle = registry
        .compile_bundle(
            "page.fox",
            &BTreeMap::from([("page.fox".into(), source.into())]),
        )
        .unwrap();
    HttpRenderer::new(Arc::new(bundle), 8).unwrap()
}

#[tokio::test]
async fn ssr_returns_complete_escaped_html_and_recovers_after_invalid_host_data() {
    let observer = Observability::new(4).unwrap();
    let renderer = renderer(
        "Input::name: string = () => data.name;\n<!DOCTYPE html><html><head><title>$name</title></head><body><p>$name</p></body></html>",
    );
    let server = start(
        app()
            .observability(observer.clone())
            .route(Method::GET, "/page/:name", move |request| {
                let renderer = renderer.clone();
                async move {
                    let data = if request.param("name") == Some("invalid") {
                        value!({"name":42,"tags":[]})
                    } else {
                        value!({"name":request.param("name").unwrap(),"tags":[]})
                    };
                    renderer.render(data, value!({})).await
                }
            })
            .unwrap(),
    )
    .await;
    let initial = get(server.address, "/page/%3Cscript%3E").await;
    assert!(initial.starts_with("HTTP/1.1 200"), "{initial}");
    assert!(
        initial
            .to_lowercase()
            .contains("content-type: text/html; charset=utf-8")
    );
    assert!(initial.contains("&lt;script&gt;"));
    assert_eq!(initial.matches("<html").count(), 1);
    let mut requests = tokio::task::JoinSet::new();
    for index in 0..8 {
        let address = server.address;
        requests.spawn(async move {
            let name = format!("request-{index}-end");
            let response = get(address, &format!("/page/{name}")).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert!(response.contains(&format!("<p>{name}</p>")), "{response}");
            for other in 0..8 {
                if other != index {
                    assert!(!response.contains(&format!("request-{other}-end")));
                }
            }
        });
    }
    while let Some(result) = requests.join_next().await {
        result.unwrap();
    }
    let invalid = get(server.address, "/page/invalid").await;
    assert!(invalid.starts_with("HTTP/1.1 500"));
    assert!(!invalid.contains("page.fox"));
    assert!(
        get(server.address, "/page/recovered")
            .await
            .contains("<p>recovered</p>")
    );
    assert_eq!(observer.snapshot().completed, 11);
    assert_eq!(observer.snapshot().active, 0);
    assert_eq!(observer.take_events().len(), 4);
    stop(server).await;
}

struct Release(Arc<(Mutex<bool>, Condvar)>);
impl Drop for Release {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_cancels_render_but_retains_permit_until_blocking_helper_really_exits() {
    let (entered, receiver) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Release(gate.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = Arc::new(
        EngineBuilder::new("Empty")
            .record(
                "Empty",
                Record::new(std::iter::empty::<(&str, Field)>()).unwrap(),
            )
            .unwrap()
            .helper(Helper::new(
                "test.block",
                "1",
                vec![],
                Type::String,
                move |_, budget| {
                    if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                        entered.send(()).unwrap();
                        let mut released = gate.0.lock().unwrap();
                        while !*released {
                            released = gate.1.wait(released).unwrap();
                        }
                    }
                    budget.checkpoint()?;
                    Ok(value!("done"))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let bundle = registry.compile_bundle("page.fox",&BTreeMap::from([("page.fox".into(),"Input::message: string = () => helpers.test.block();\n<!DOCTYPE html><html><head></head><body><p>$message</p></body></html>".into())])).unwrap();
    let renderer = HttpRenderer::new(Arc::new(bundle), 1).unwrap();
    let server = start(
        app()
            .route(Method::GET, "/render", move |_| {
                let renderer = renderer.clone();
                async move { renderer.render(value!({}), value!({})).await }
            })
            .unwrap()
            .route(Method::GET, "/fast", |_| async { Ok(text("responsive")) })
            .unwrap(),
    )
    .await;
    let address = server.address;
    let first = tokio::spawn(async move { get(address, "/render").await });
    tokio::task::spawn_blocking(move || receiver.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    assert!(get(address, "/fast").await.ends_with("responsive"));
    assert!(first.await.unwrap().starts_with("HTTP/1.1 408"));
    assert!(get(address, "/render").await.starts_with("HTTP/1.1 503"));
    drop(release);
    timeout(Duration::from_secs(5), async {
        loop {
            let response = get(address, "/render").await;
            if response.starts_with("HTTP/1.1 200") {
                assert!(response.contains("<p>done</p>"));
                break;
            }
            assert!(response.starts_with("HTTP/1.1 503"), "{response}");
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    stop(server).await;
}

#[tokio::test]
async fn transport_observations_cover_pre_middleware_errors_and_bound_private_labels() {
    let observer = Observability::new(2).unwrap();
    assert!(Observability::new(4097).is_err());
    let invoked = Arc::new(AtomicUsize::new(0));
    let observed_invocations = invoked.clone();
    let server = start(
        app()
            .observability(observer.clone())
            .middleware(move |request, next| {
                observed_invocations.fetch_add(1, Ordering::Relaxed);
                async move { next.run(request).await }
            })
            .route(Method::GET, "/users/:id", |request| async move {
                assert_eq!(request.route_pattern(), Some("/users/:id"));
                assert_ne!(request.request_id(), Some("attacker-id"));
                Ok(text(request.request_id().unwrap().to_owned()))
            })
            .unwrap()
            .route(Method::GET, "/slow", |_| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(text("late"))
            })
            .unwrap()
            .route(Method::GET, "/nonstandard", |_| async {
                let mut response = text("extension");
                *response.status_mut() = StatusCode::from_u16(999).unwrap();
                Ok(response)
            })
            .unwrap(),
    )
    .await;
    let response = request(server.address,"GET /users/private-value?token=private-query HTTP/1.1\r\nHost: localhost\r\nX-Request-ID: attacker-id\r\nAuthorization: private-auth\r\nConnection: close\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.to_lowercase().contains("x-request-id: fox-"));
    assert_eq!(observer.take_events()[0].route, "/users/:id");
    let body_limit = post(
        server.address,
        "/missing",
        "application/json",
        &"x".repeat(4097),
    )
    .await;
    assert!(body_limit.starts_with("HTTP/1.1 413"), "{body_limit}");
    let truncated = exchange(server.address,"POST /missing HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\nConnection: close\r\n\r\nab", true).await;
    assert!(truncated.starts_with("HTTP/1.1 400"), "{truncated}");
    assert_eq!(invoked.load(Ordering::Relaxed), 1);
    assert!(
        get(server.address, "/slow")
            .await
            .starts_with("HTTP/1.1 408")
    );
    assert!(
        get(server.address, "/nonstandard")
            .await
            .starts_with("HTTP/1.1 999")
    );
    for i in 0..10 {
        assert!(
            get(server.address, &format!("/unknown/{i}?secret=value"))
                .await
                .starts_with("HTTP/1.1 404")
        );
    }
    let events = observer.take_events();
    assert_eq!(events.len(), 2);
    let debug = format!("{events:?}");
    for private in [
        "private-value",
        "private-query",
        "private-auth",
        "attacker-id",
        "secret",
        "unknown/",
    ] {
        assert!(!debug.contains(private), "{debug}");
    }
    assert!(events.iter().all(|event| event.route == "unmatched"));
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.completed, 15);
    assert_eq!(snapshot.active, 0);
    for status in [200, 400, 408, 413, 999] {
        assert_eq!(snapshot.statuses[&status], 1);
    }
    assert_eq!(snapshot.statuses[&404], 10);
    let malformed = request(server.address, "GET / HTTP/1.1\r\nbad header\r\n\r\n").await;
    assert!(malformed.starts_with("HTTP/1.1 400"), "{malformed}");
    timeout(Duration::from_secs(2), async {
        while observer.snapshot().transport_errors == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    stop(server).await;
}
