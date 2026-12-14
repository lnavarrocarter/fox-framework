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

fn open_descriptors() -> u64 {
    // The directory handle itself is open while it is listed.
    std::fs::read_dir("/proc/self/fd").unwrap().count() as u64 - 1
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

    // Leave room for exactly one more descriptor: the client socket. The
    // handshake completes in the backlog, and the server's accept hits EMFILE.
    let original = set_soft_limit(open_descriptors() + 1);
    let client = std::net::TcpStream::connect(address);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let alive = !task.is_finished();
    let exhausted = std::fs::File::open("/proc/self/stat")
        .err()
        .and_then(|error| error.raw_os_error())
        == Some(libc::EMFILE);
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
