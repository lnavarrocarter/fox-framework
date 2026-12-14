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

async fn status(address: SocketAddr, path: &str) -> u16 {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8(response).unwrap()[9..12].parse().unwrap()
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
/// fails while liveness stays up during the grace, then the server stops.
async fn drains_on(name: &str) {
    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .health_endpoints(HealthConfig {
        shutdown_grace: Duration::from_millis(600),
        ..HealthConfig::default()
    })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let task = tokio::spawn(server.serve_until(shutdown_signal()));
    // The server task must have polled `shutdown_signal` (installing its
    // handlers) before the signal is sent; a served request proves it.
    assert_eq!(status(address, "/readyz").await, 200);

    let sent = Instant::now();
    send(name);
    let deadline = sent + Duration::from_secs(5);
    loop {
        if status(address, "/readyz").await == 503 {
            break;
        }
        assert!(Instant::now() < deadline, "{name}: readiness never failed");
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status(address, "/healthz").await, 200, "{name}: liveness");
    timeout(Duration::from_secs(5), task)
        .await
        .expect("server did not stop after the grace period")
        .unwrap()
        .unwrap();
    assert!(
        sent.elapsed() >= Duration::from_millis(500),
        "{name}: no grace"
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
