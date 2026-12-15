//! `shutdown_signal` drains the server on SIGTERM and SIGINT, the signals
//! Docker, Kubernetes and systemd send. Runs in its own test binary: it sends
//! signals to the whole test process.
#![cfg(all(unix, feature = "health"))]

use fox_framework::{FoxFactory, ServerConfig, health::HealthConfig, shutdown_signal};
use std::{net::SocketAddr, process::Command, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, timeout},
};

/// How long readiness fails before the listener closes. Long enough that a
/// slow runner still sees the draining phase; the whole test takes ~2 × this.
const GRACE: Duration = Duration::from_millis(1500);

/// Status of `GET path`, or `None` when the connection is refused or reset
/// (the listener has closed).
async fn status(address: SocketAddr, path: &str) -> Option<u16> {
    let mut stream = TcpStream::connect(address).await.ok()?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.ok()?;
    String::from_utf8(response).ok()?.get(9..12)?.parse().ok()
}

fn send(signal: &str) {
    let ok = Command::new("kill")
        .args([&format!("-{signal}"), &std::process::id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -{signal} failed");
}

/// Serve with a health grace period, send `signal`, and check that readiness
/// fails while liveness stays up during the grace, then the server stops and
/// the listener refuses connections.
async fn drains_on(name: &str) {
    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .health_endpoints(HealthConfig {
        shutdown_grace: GRACE,
        ..HealthConfig::default()
    })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let task = tokio::spawn(server.serve_until(shutdown_signal()));
    // The server task must have polled `shutdown_signal` (installing its
    // handlers) before the signal is sent; a served request proves it.
    assert_eq!(status(address, "/readyz").await, Some(200));

    let sent = Instant::now();
    send(name);
    loop {
        match status(address, "/readyz").await {
            Some(503) => break,
            Some(200) => {}
            other => panic!(
                "{name}: expected readiness 200 then 503 during the grace, got {other:?} after {:?}",
                sent.elapsed()
            ),
        }
        sleep(Duration::from_millis(20)).await;
    }
    // Liveness must still answer while draining; only check it while the
    // grace clearly has not run out, so a stalled runner cannot misfire.
    let live = status(address, "/healthz").await;
    if sent.elapsed() < GRACE / 2 {
        assert_eq!(live, Some(200), "{name}: liveness while draining");
    }
    timeout(GRACE + Duration::from_secs(10), task)
        .await
        .expect("server did not stop after the grace period")
        .unwrap()
        .unwrap();
    assert!(
        sent.elapsed() >= GRACE,
        "{name}: stopped before the grace ran out"
    );
    assert_eq!(
        status(address, "/healthz").await,
        None,
        "{name}: listener still open"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_and_sigint_drain_the_server() {
    // Keep a listener for each signal for the whole test, so a signal that
    // arrives while no server is waiting never hits the default action.
    let _term = signal(SignalKind::terminate()).unwrap();
    let _int = signal(SignalKind::interrupt()).unwrap();
    drains_on("TERM").await;
    drains_on("INT").await;
}
