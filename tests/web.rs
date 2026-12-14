#![cfg(feature = "server")]

use fox_framework::{
    App, FoxFactory, HttpError, Method, ServerConfig, middleware, text,
    web::{
        Cors, CorsConfig, QuotaDecision, QuotaFuture, QuotaStore, RateLimitConfig, RateLimiter,
        StaticAsset, StaticAssets,
    },
};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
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
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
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

async fn exchange(mut stream: TcpStream, method: &str, path: &str, headers: &str) -> String {
    timeout(Duration::from_secs(5), async {
        stream
            .write_all(
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline exceeded")
}

async fn request(server: &Running, method: &str, path: &str, headers: &str) -> String {
    let stream = TcpStream::connect(server.address).await.unwrap();
    exchange(stream, method, path, headers).await
}

async fn stop(server: Running) {
    server.shutdown.send(()).unwrap();
    timeout(Duration::from_secs(5), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn cors() -> Cors {
    Cors::new(CorsConfig {
        origins: vec!["https://client.example".into()],
        methods: vec![Method::GET],
        headers: vec!["X-Token".into()],
        credentials: true,
    })
    .unwrap()
}

#[tokio::test]
async fn cors_actual_requests_merge_vary_and_preserve_permitted_errors() {
    let cors = cors();
    let calls = Arc::new(AtomicUsize::new(0));
    let route_calls = calls.clone();
    let server = start(
        app()
            .middleware(middleware::security_headers)
            .middleware(move |request, next| {
                let cors = cors.clone();
                async move { cors.run(request, next).await }
            })
            .route(Method::GET, "/", move |_| {
                route_calls.fetch_add(1, Ordering::SeqCst);
                async {
                    let mut response = text("public");
                    response
                        .headers_mut()
                        .append("vary", "Accept-Encoding".parse().unwrap());
                    response
                        .headers_mut()
                        .append("vary", "Accept".parse().unwrap());
                    response
                        .headers_mut()
                        .insert("x-handler", "preserved".parse().unwrap());
                    Ok(response)
                }
            })
            .unwrap()
            .route(Method::GET, "/error", |_| async {
                Err(HttpError::internal("private handler diagnostic"))
            })
            .unwrap(),
    )
    .await;
    let allowed = request(&server, "GET", "/", "Origin: https://client.example\r\n")
        .await
        .to_lowercase();
    assert!(allowed.starts_with("http/1.1 200"));
    for header in [
        "access-control-allow-origin: https://client.example\r\n",
        "access-control-allow-credentials: true\r\n",
        "vary: accept-encoding\r\n",
        "vary: accept\r\n",
        "vary: origin\r\n",
        "x-handler: preserved\r\n",
    ] {
        assert!(allowed.contains(header), "{header}: {allowed}");
    }
    for headers in [
        "Origin: https://other.example\r\n",
        "Origin: null\r\n",
        "Origin: https://client.example\r\nOrigin: https://client.example\r\n",
    ] {
        let denied = request(&server, "GET", "/", headers).await;
        assert!(denied.starts_with("HTTP/1.1 403"));
        assert!(denied.contains("content-type: application/json\r\n"));
        assert!(denied.ends_with(r#"{"error":"CORS request denied"}"#));
        assert!(!denied.contains("access-control-allow-origin:"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let error = request(
        &server,
        "GET",
        "/error",
        "Origin: https://client.example\r\n",
    )
    .await;
    assert!(error.starts_with("HTTP/1.1 500"));
    assert!(error.contains("access-control-allow-origin: https://client.example\r\n"));
    assert!(error.contains("x-content-type-options: nosniff\r\n"));
    assert!(!error.contains("private handler diagnostic"));
    let plain = request(&server, "GET", "/", "").await;
    assert!(plain.ends_with("public"));
    assert!(!plain.contains("access-control-allow-"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    stop(server).await;
}

#[tokio::test]
async fn cors_preflights_validate_exact_policy_without_invoking_handler() {
    let cors = cors();
    let server = start(
        app()
            .middleware(move |request, next| {
                let cors = cors.clone();
                async move { cors.run(request, next).await }
            })
            .route(Method::GET, "/", |_| async {
                panic!("preflights must not call the route")
            })
            .unwrap(),
    )
    .await;
    let allowed = request(
        &server,
        "OPTIONS",
        "/",
        "Origin: https://client.example\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Headers: x-tOkEn\r\n",
    )
    .await
    .to_lowercase();
    assert!(allowed.starts_with("http/1.1 204"));
    for header in [
        "access-control-allow-origin: https://client.example\r\n",
        "access-control-allow-methods: get\r\n",
        "access-control-allow-headers: x-token\r\n",
        "vary: origin\r\n",
        "vary: access-control-request-method\r\n",
        "vary: access-control-request-headers\r\n",
    ] {
        assert!(allowed.contains(header), "{header}: {allowed}");
    }
    for headers in [
        "Origin: https://client.example\r\nAccess-Control-Request-Method: POST\r\n",
        "Origin: https://client.example\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Headers: x-other\r\n",
        "Origin: https://other.example\r\nAccess-Control-Request-Method: GET\r\n",
        "Origin: https://client.example\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Method: POST\r\n",
    ] {
        assert!(
            request(&server, "OPTIONS", "/", headers)
                .await
                .starts_with("HTTP/1.1 403")
        );
    }
    assert!(
        request(
            &server,
            "POST",
            "/",
            "Origin: https://client.example\r\nContent-Length: 0\r\n"
        )
        .await
        .starts_with("HTTP/1.1 403")
    );
    stop(server).await;
}

#[tokio::test]
async fn limiter_counts_peer_ip_not_port_or_forwarded_headers_and_fails_closed() {
    let limiter = RateLimiter::new(RateLimitConfig {
        capacity: 1,
        refill_per_second: 0.001,
        max_keys: 1,
    })
    .unwrap();
    let cors = cors();
    let server = start(
        app()
            .middleware(move |request, next| {
                let limiter = limiter.clone();
                async move { limiter.run(request, next).await }
            })
            .middleware(move |request, next| {
                let cors = cors.clone();
                async move { cors.run(request, next).await }
            })
            .route(Method::GET, "/", |_| async {
                Err(HttpError::bad_request("counted failure"))
            })
            .unwrap(),
    )
    .await;
    let first = request(&server, "GET", "/", "X-Forwarded-For: 192.0.2.1\r\n").await;
    assert!(first.starts_with("HTTP/1.1 400"));
    let exhausted = request(
        &server,
        "OPTIONS",
        "/",
        "X-Forwarded-For: 192.0.2.2\r\nOrigin: https://client.example\r\nAccess-Control-Request-Method: GET\r\n",
    )
    .await;
    assert!(exhausted.starts_with("HTTP/1.1 429"));
    assert!(exhausted.contains("content-type: text/plain; charset=utf-8\r\n"));
    assert!(exhausted.ends_with("Too Many Requests"));
    let retry = exhausted
        .lines()
        .find_map(|line| line.strip_prefix("retry-after: "))
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(retry > 0 && retry <= 1000);
    assert!(!exhausted.contains("access-control-allow-origin:"));

    let socket = TcpSocket::new_v4().unwrap();
    socket.bind(SocketAddr::from(([127, 0, 0, 2], 0))).unwrap();
    let other_peer = socket.connect(server.address).await.unwrap();
    let full = exchange(other_peer, "GET", "/", "X-Forwarded-For: 127.0.0.1\r\n").await;
    assert!(full.starts_with("HTTP/1.1 503"));
    assert!(
        request(&server, "GET", "/", "")
            .await
            .starts_with("HTTP/1.1 429")
    );
    stop(server).await;
}

/// A scripted shared store: answers in order, then errors.
struct ScriptedStore {
    answers: std::sync::Mutex<Vec<QuotaDecision>>,
    calls: Arc<AtomicUsize>,
}

impl QuotaStore for ScriptedStore {
    fn admit<'a>(&'a self, peer: IpAddr, config: &'a RateLimitConfig) -> QuotaFuture<'a> {
        assert_eq!(peer, IpAddr::from([127, 0, 0, 1]));
        assert_eq!(config.capacity, 3);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self.answers.lock().unwrap().pop();
        Box::pin(async move { next.ok_or_else(|| "store offline".into()) })
    }
}

#[tokio::test]
async fn shared_store_decides_admission_and_store_errors_fail_closed() {
    let calls = Arc::new(AtomicUsize::new(0));
    let store = ScriptedStore {
        // Popped from the back: allowed, limited (0 is raised to 1), then error.
        answers: std::sync::Mutex::new(vec![
            QuotaDecision::Limited {
                retry_after_seconds: 0,
            },
            QuotaDecision::Allowed,
        ]),
        calls: calls.clone(),
    };
    let limiter = RateLimiter::with_store(
        RateLimitConfig {
            capacity: 3,
            ..RateLimitConfig::default()
        },
        store,
    )
    .unwrap();
    assert!(format!("{limiter:?}").contains("shared_store: true"));
    let handled = Arc::new(AtomicUsize::new(0));
    let seen = handled.clone();
    let server = start(
        app()
            .middleware(move |request, next| {
                let limiter = limiter.clone();
                async move { limiter.run(request, next).await }
            })
            .route(Method::GET, "/", move |_| {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Ok(text("ok"))
                }
            })
            .unwrap(),
    )
    .await;
    assert!(
        request(&server, "GET", "/", "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    let limited = request(&server, "GET", "/", "").await;
    assert!(limited.starts_with("HTTP/1.1 429"));
    assert!(limited.contains("retry-after: 1\r\n"));
    let failed = request(&server, "GET", "/", "").await;
    assert!(failed.starts_with("HTTP/1.1 503"));
    assert!(!failed.contains("store offline"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(handled.load(Ordering::SeqCst), 1);
    stop(server).await;
}

#[tokio::test]
async fn static_snapshot_get_head_not_found_and_method_handling_are_exact() {
    let assets = StaticAssets::new([StaticAsset::new(
        "/assets/app.css",
        "body{}",
        "text/css; charset=utf-8",
    )])
    .unwrap();
    assert!(
        assets
            .mount(
                app()
                    .route(Method::GET, "/assets/app.css", |_| async { Ok(text("")) })
                    .unwrap()
            )
            .is_err()
    );
    let server = start(assets.mount(app()).unwrap()).await;
    let get = request(
        &server,
        "GET",
        "/assets/app.css",
        "Origin: https://unconfigured.example\r\n",
    )
    .await;
    assert!(get.starts_with("HTTP/1.1 200"));
    assert!(get.contains("content-type: text/css; charset=utf-8\r\n"));
    assert!(get.ends_with("body{}"));
    assert!(!get.contains("access-control-"));
    assert!(!get.contains("vary:"));
    let head = request(&server, "HEAD", "/assets/app.css", "").await;
    assert!(head.starts_with("HTTP/1.1 200"));
    assert!(head.contains("content-type: text/css; charset=utf-8\r\n"));
    assert!(head.contains("content-length: 6\r\n"));
    assert!(head.ends_with("\r\n\r\n"));
    for path in [
        "/",
        "/assets",
        "/assets/",
        "/assets/APP.css",
        "/assets/app%2ecss",
        "/assets/../.env",
        "/.env",
        "/src/main.rs",
    ] {
        assert!(
            request(&server, "GET", path, "")
                .await
                .starts_with("HTTP/1.1 404"),
            "{path}"
        );
    }
    let post = request(&server, "POST", "/assets/app.css", "Content-Length: 0\r\n").await;
    assert!(post.starts_with("HTTP/1.1 405"));
    assert!(post.contains("allow: GET, HEAD\r\n"));
    stop(server).await;
}

#[tokio::test]
async fn static_root_is_an_explicit_snapshot_route_with_get_and_head() {
    let body = "<!doctype html><h1>Home</h1>";
    let assets = StaticAssets::new([
        StaticAsset::new("/", body, "text/html; charset=utf-8"),
        StaticAsset::new("/index.html", body, "text/html; charset=utf-8"),
    ])
    .unwrap();
    let server = start(assets.mount(app()).unwrap()).await;
    for path in ["/", "/index.html"] {
        let get = request(&server, "GET", path, "").await;
        assert!(get.starts_with("HTTP/1.1 200"));
        assert!(get.contains("content-type: text/html; charset=utf-8\r\n"));
        assert!(get.ends_with(body));
        let head = request(&server, "HEAD", path, "").await;
        assert!(head.starts_with("HTTP/1.1 200"));
        assert!(head.contains("content-type: text/html; charset=utf-8\r\n"));
        assert!(head.contains(&format!("content-length: {}\r\n", body.len())));
        assert!(head.ends_with("\r\n\r\n"));
    }
    for path in ["//", "/.", "/%2f", "/missing", "/index.html/"] {
        assert!(
            request(&server, "GET", path, "")
                .await
                .starts_with("HTTP/1.1 404"),
            "{path}"
        );
    }
    stop(server).await;
}

#[tokio::test]
async fn static_trailing_slash_is_an_exact_snapshot_not_a_directory_lookup() {
    let body = "<!doctype html><h1>English</h1>";
    let assets =
        StaticAssets::new([StaticAsset::new("/en/", body, "text/html; charset=utf-8")]).unwrap();
    let server = start(assets.mount(app()).unwrap()).await;
    let get = request(&server, "GET", "/en/", "").await;
    assert!(get.starts_with("HTTP/1.1 200"));
    assert!(get.contains("content-type: text/html; charset=utf-8\r\n"));
    assert!(get.ends_with(body));
    let head = request(&server, "HEAD", "/en/", "").await;
    assert!(head.starts_with("HTTP/1.1 200"));
    assert!(head.contains("content-type: text/html; charset=utf-8\r\n"));
    assert!(head.contains(&format!("content-length: {}\r\n", body.len())));
    assert!(head.ends_with("\r\n\r\n"));
    for path in [
        "/en",
        "/en//",
        "/en/./",
        "/en/%2e/",
        "/en/missing",
        "/en/index.html",
        "//en/",
    ] {
        assert!(
            request(&server, "GET", path, "")
                .await
                .starts_with("HTTP/1.1 404"),
            "{path}"
        );
    }
    let post = request(&server, "POST", "/en/", "Content-Length: 0\r\n").await;
    assert!(post.starts_with("HTTP/1.1 405"));
    assert!(post.contains("allow: GET, HEAD\r\n"));
    stop(server).await;
}
