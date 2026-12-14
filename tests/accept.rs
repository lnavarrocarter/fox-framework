#![cfg(target_os = "linux")]
//! Descriptor exhaustion makes `accept` fail with EMFILE. The server must back
//! off and keep serving instead of returning from `serve_until`.

use fox_framework::{FoxFactory, Method, ServerConfig, text};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
    time::timeout,
};

/// Open `/dev/null` until the process hits EMFILE and keep every handle.
/// Measuring first and then setting the limit races with runtime threads that
/// open or close descriptors; filling up to the real limit does not.
fn exhaust_descriptors() -> Vec<std::fs::File> {
    let mut held = Vec::new();
    loop {
        match std::fs::File::open("/dev/null") {
            Ok(file) => held.push(file),
            Err(error) if error.raw_os_error() == Some(libc::EMFILE) => return held,
            Err(error) => panic!("unexpected open error: {error}"),
        }
    }
}

fn descriptors_exhausted() -> bool {
    std::fs::File::open("/dev/null")
        .err()
        .and_then(|error| error.raw_os_error())
        == Some(libc::EMFILE)
}

fn current_soft_limit() -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid pointer to an rlimit owned by this frame.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    limit.rlim_cur
}

fn set_soft_limit(soft: u64) -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid pointer to an rlimit owned by this frame.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    let previous = limit;
    limit.rlim_cur = soft;
    // SAFETY: lowering the soft limit below the unchanged hard limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    previous
}

#[tokio::test]
async fn descriptor_exhaustion_backs_off_and_recovers() {
    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .route(Method::GET, "/", |_| async { Ok(text("recovered")) })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    tokio::task::yield_now().await;

    // Fill the descriptor table, then free exactly one slot for the client
    // socket. The handshake completes in the backlog, and the server's accept
    // hits EMFILE because no descriptor is left for the accepted socket.
    let original = set_soft_limit(current_soft_limit().min(4096));
    let mut held = exhaust_descriptors();
    let client = loop {
        held.pop();
        match std::net::TcpStream::connect(address) {
            Ok(client) => break Ok(client),
            Err(error) if error.raw_os_error() == Some(libc::EMFILE) => continue,
            Err(error) => break Err(error),
        }
    };
    // Another thread may have released a descriptor meanwhile: refill.
    held.extend(exhaust_descriptors());
    tokio::time::sleep(Duration::from_millis(400)).await;
    let alive = !task.is_finished();
    let exhausted = descriptors_exhausted();
    drop(held);
    // SAFETY: restoring the limit read above.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &original) },
        0
    );
    let client = client.unwrap();
    assert!(exhausted, "the descriptor limit was not reached");
    assert!(alive, "accept failure stopped the server");

    client.set_nonblocking(true).unwrap();
    let mut client = tokio::net::TcpStream::from_std(client).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), client.read_to_string(&mut response))
        .await
        .expect("the pending client was never accepted")
        .unwrap();
    assert!(response.ends_with("recovered"), "{response}");

    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
