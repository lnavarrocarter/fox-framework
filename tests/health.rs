#![cfg(feature = "health")]

use fox_framework::{
    App, FoxFactory, Method, ServerConfig,
    health::{self, CheckFuture, HealthCheck, HealthConfig},
    text,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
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

async fn stop(server: Running) {
    server.shutdown.send(()).unwrap();
    timeout(Duration::from_secs(5), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn raw(address: SocketAddr, method: &str, path: &str) -> String {
    timeout(Duration::from_secs(10), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(
                format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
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

/// Status code and parsed JSON body of a GET.
async fn probe(address: SocketAddr, path: &str) -> (u16, Value) {
    let response = raw(address, "GET", path).await;
    let status = response[9..12].parse().unwrap();
    assert!(
        response
            .to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{response}"
    );
    let body = response.split("\r\n\r\n").nth(1).unwrap();
    (status, serde_json::from_str(body).unwrap())
}

fn passing(name: &'static str) -> impl HealthCheck {
    health::from_fn(name, || async { Ok(()) })
}

fn failing(name: &'static str) -> impl HealthCheck {
    health::from_fn(name, || async {
        Err("password=hunter2 at db.internal:5432".into())
    })
}

fn no_cache() -> HealthConfig {
    HealthConfig {
        cache_ttl: Duration::ZERO,
        ..HealthConfig::default()
    }
}

#[tokio::test]
async fn liveness_and_readiness_aggregate_required_and_optional_checks() {
    let server = start(
        app()
            .health_check(passing("db"))
            .unwrap()
            .health_check(health::from_fn("search", || async { Err("down".into()) }).optional())
            .unwrap()
            .health_endpoints(no_cache())
            .unwrap(),
    )
    .await;
    assert_eq!(
        probe(server.address, "/healthz").await,
        (200, json!({"status": "pass"}))
    );
    assert_eq!(
        probe(server.address, "/readyz").await,
        (
            200,
            json!({"status": "degraded", "checks": {"db": "pass", "search": "fail"}})
        )
    );
    let head = raw(server.address, "HEAD", "/readyz").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.ends_with("\r\n\r\n"),
        "HEAD must not carry a body: {head}"
    );
    stop(server).await;

    let server = start(
        app()
            .health_endpoints(no_cache())
            .unwrap()
            // Checks registered after mounting are still evaluated.
            .health_check(passing("db"))
            .unwrap()
            .health_check(failing("queue"))
            .unwrap(),
    )
    .await;
    let response = raw(server.address, "GET", "/readyz").await;
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert!(
        !response.contains("hunter2") && !response.contains("internal"),
        "failure details leaked: {response}"
    );
    assert_eq!(
        probe(server.address, "/readyz").await,
        (
            503,
            json!({"status": "fail", "checks": {"db": "pass", "queue": "fail"}})
        )
    );
    // Liveness never depends on checks.
    assert_eq!(probe(server.address, "/healthz").await.0, 200);
    stop(server).await;
}

#[tokio::test]
async fn slow_and_panicking_checks_fail_within_their_deadlines() {
    struct Panics;
    impl HealthCheck for Panics {
        fn name(&self) -> &str {
            "panics"
        }
        fn check(&self) -> CheckFuture<'_> {
            Box::pin(async { panic!("probe bug") })
        }
    }
    let server = start(
        app()
            .health_check(
                health::from_fn("slow", || async {
                    sleep(Duration::from_secs(30)).await;
                    Ok(())
                })
                .with_timeout(Duration::from_millis(100)),
            )
            .unwrap()
            .health_check(Panics)
            .unwrap()
            .health_check(health::from_fn("stuck", || async {
                sleep(Duration::from_secs(30)).await;
                Ok(())
            }))
            .unwrap()
            .health_endpoints(HealthConfig {
                cache_ttl: Duration::ZERO,
                // Caps the default 2 s per-check deadline of `stuck`.
                total_timeout: Duration::from_millis(300),
                ..HealthConfig::default()
            })
            .unwrap(),
    )
    .await;
    let started = std::time::Instant::now();
    assert_eq!(
        probe(server.address, "/readyz").await,
        (
            503,
            json!({"status": "fail", "checks": {"panics": "fail", "slow": "fail", "stuck": "fail"}})
        )
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    stop(server).await;
}

#[tokio::test]
async fn results_are_cached_and_concurrent_probes_share_one_evaluation() {
    let runs = Arc::new(AtomicUsize::new(0));
    let healthy = Arc::new(AtomicBool::new(true));
    let (counter, flag) = (runs.clone(), healthy.clone());
    let server = start(
        app()
            .health_check(health::from_fn("db", move || {
                let (counter, flag) = (counter.clone(), flag.clone());
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    sleep(Duration::from_millis(50)).await;
                    if flag.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err("down".into())
                    }
                }
            }))
            .unwrap()
            .health_endpoints(HealthConfig {
                cache_ttl: Duration::from_millis(400),
                ..HealthConfig::default()
            })
            .unwrap(),
    )
    .await;
    let probes: Vec<_> = (0..8)
        .map(|_| tokio::spawn(probe(server.address, "/readyz")))
        .collect();
    for probe in probes {
        assert_eq!(probe.await.unwrap().0, 200);
    }
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "probes amplified check load"
    );
    healthy.store(false, Ordering::SeqCst);
    assert_eq!(probe(server.address, "/readyz").await.0, 200, "cached");
    sleep(Duration::from_millis(450)).await;
    assert_eq!(probe(server.address, "/readyz").await.0, 503, "expired");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    stop(server).await;
}

#[tokio::test]
async fn readiness_fails_while_draining_during_the_shutdown_grace() {
    let server = start(
        app()
            .health_check(passing("db"))
            .unwrap()
            .route(Method::GET, "/work", |_| async { Ok(text("served")) })
            .unwrap()
            .health_endpoints(HealthConfig {
                shutdown_grace: Duration::from_millis(600),
                ..HealthConfig::default()
            })
            .unwrap(),
    )
    .await;
    assert_eq!(probe(server.address, "/readyz").await.0, 200);
    server.shutdown.send(()).unwrap();
    sleep(Duration::from_millis(50)).await;
    // New connections are still accepted during the grace period, readiness
    // reports draining (bypassing the cache) and liveness stays healthy.
    assert_eq!(
        probe(server.address, "/readyz").await,
        (503, json!({"status": "fail", "draining": true}))
    );
    assert_eq!(probe(server.address, "/healthz").await.0, 200);
    assert!(
        raw(server.address, "GET", "/work")
            .await
            .ends_with("served")
    );
    assert!(!server.task.is_finished());
    timeout(Duration::from_secs(5), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[test]
fn invalid_health_configuration_is_rejected() {
    assert!(app().health_check(passing("Bad Name")).is_err());
    assert!(app().health_check(passing("")).is_err());
    assert!(
        app()
            .health_check(passing("db"))
            .unwrap()
            .health_check(passing("db"))
            .is_err()
    );
    assert!(
        app()
            .health_check(health::from_fn("db", || async { Ok(()) }).with_timeout(Duration::ZERO))
            .is_err()
    );
    for config in [
        HealthConfig {
            readiness_path: "/healthz".into(),
            ..HealthConfig::default()
        },
        HealthConfig {
            liveness_path: "health".into(),
            ..HealthConfig::default()
        },
        HealthConfig {
            cache_ttl: Duration::from_secs(61),
            ..HealthConfig::default()
        },
        HealthConfig {
            total_timeout: Duration::ZERO,
            ..HealthConfig::default()
        },
        HealthConfig {
            shutdown_grace: Duration::from_secs(301),
            ..HealthConfig::default()
        },
    ] {
        assert!(app().health_endpoints(config).is_err());
    }
    let mounted = app().health_endpoints(HealthConfig::default()).unwrap();
    assert!(mounted.health_endpoints(HealthConfig::default()).is_err());
    let conflicting = app()
        .route(Method::GET, "/readyz", |_| async { Ok(text("mine")) })
        .unwrap();
    assert!(
        conflicting
            .health_endpoints(HealthConfig::default())
            .is_err()
    );
}

#[tokio::test]
async fn concurrent_probes_share_one_evaluation_without_caching() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counter = runs.clone();
    let server = start(
        app()
            .health_check(health::from_fn("slow", move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    sleep(Duration::from_millis(400)).await;
                    Ok(())
                }
            }))
            .unwrap()
            .health_endpoints(no_cache())
            .unwrap(),
    )
    .await;
    let address = server.address;
    let started = std::time::Instant::now();
    let probes: Vec<_> = (0..3)
        .map(|_| {
            tokio::spawn(async move {
                let answer = probe(address, "/readyz").await;
                (answer, started.elapsed())
            })
        })
        .collect();
    for probe in probes {
        let ((status, _), elapsed) = probe.await.unwrap();
        assert_eq!(status, 200);
        // Serial evaluation would answer at ~400/800/1200 ms.
        assert!(elapsed < Duration::from_millis(750), "{elapsed:?}");
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "waiters re-ran the checks");
    // With caching disabled, a later probe evaluates again.
    assert_eq!(probe(address, "/readyz").await.0, 200);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    stop(server).await;
}
