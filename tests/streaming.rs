#![cfg(feature = "streaming")]

use fox_framework::{
    App, FoxFactory, Method, ServerConfig,
    streaming::{Message, Realtime, SseEvent, StreamError, StreamLimits, WebSocketOrigins},
    text,
};
use futures_util::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn app() -> App {
    FoxFactory::create(ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        shutdown_timeout: Duration::from_secs(2),
        ..ServerConfig::default()
    })
    .unwrap()
}

async fn run(app: App) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    (address, stop, task)
}

async fn finish(stop: oneshot::Sender<()>, task: JoinHandle<io::Result<()>>) {
    stop.send(()).unwrap();
    timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn request(address: SocketAddr, method: &str, path: &str, extra: &str) -> String {
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{extra}\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut bytes = Vec::new();
    timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn sse_real_wire_encodes_multiline_unicode_and_preserves_full_response_api() {
    let realtime = Realtime::new(StreamLimits::default()).unwrap();
    let app = app()
        .route(Method::GET, "/events", move |_| {
            let realtime = realtime.clone();
            async move {
                let (response, sender) = realtime.sse()?;
                sender
                    .send(
                        SseEvent::new("one\r\ntwo\n")
                            .event("update")
                            .unwrap()
                            .id("42")
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                sender
                    .send(SseEvent::json(&serde_json::json!({"text":"móvil <safe>"})).unwrap())
                    .await
                    .unwrap();
                Ok(response)
            }
        })
        .unwrap()
        .route(Method::GET, "/full", |_| async {
            let response: http::Response<http_body_util::Full<fox_framework::Bytes>> =
                text("unchanged");
            Ok(response)
        })
        .unwrap();
    let (address, stop, task) = run(app).await;
    let response = request(address, "GET", "/events", "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.contains("content-type: text/event-stream; charset=utf-8"));
    assert!(response.contains("transfer-encoding: chunked"));
    assert!(!response.contains("content-length:"));
    assert!(response.contains("event: update\nid: 42\ndata: one\ndata: two\ndata: \n\n"));
    assert!(response.contains("data: {\"text\":\"móvil <safe>\"}\n\n"));
    assert!(
        request(address, "GET", "/full", "")
            .await
            .ends_with("unchanged")
    );
    finish(stop, task).await;
}

#[tokio::test]
async fn sse_queue_backpressure_budgets_and_injection_reject_without_hiding_error() {
    let realtime = Realtime::new(StreamLimits {
        queue_capacity: 1,
        max_item_bytes: 32,
        max_total_bytes: 32,
        max_items: 1,
        max_concurrent: 1,
        ..StreamLimits::default()
    })
    .unwrap();
    let (response, sender) = realtime.sse().unwrap();
    assert_eq!(
        realtime.sse().err().unwrap().status(),
        http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        SseEvent::new("x").event("ok\ndata: injected").err(),
        Some(StreamError::InvalidEvent)
    );
    sender.send(SseEvent::new("first")).await.unwrap();
    assert!(
        timeout(
            Duration::from_millis(30),
            sender.send(SseEvent::new("second"))
        )
        .await
        .is_err()
    );
    drop(response);
    timeout(Duration::from_secs(1), sender.closed())
        .await
        .unwrap();
    assert_eq!(
        sender.send(SseEvent::new("second")).await,
        Err(StreamError::Closed)
    );
    let (response, sender) = realtime.sse().unwrap();
    assert_eq!(
        sender.send(SseEvent::new("x".repeat(33))).await,
        Err(StreamError::Limit)
    );
    drop(response);
    let realtime = Realtime::new(StreamLimits {
        queue_capacity: 2,
        max_items: 1,
        ..StreamLimits::default()
    })
    .unwrap();
    let (_response, sender) = realtime.sse().unwrap();
    sender.send(SseEvent::new("one")).await.unwrap();
    assert_eq!(
        sender.send(SseEvent::new("two")).await,
        Err(StreamError::Limit)
    );
}

#[tokio::test]
async fn head_suppresses_stream_without_claiming_zero_length_and_releases_capacity() {
    let realtime = Realtime::new(StreamLimits {
        max_concurrent: 1,
        ..StreamLimits::default()
    })
    .unwrap();
    let other = realtime.clone();
    let app = app()
        .route(Method::GET, "/events", move |_| {
            let realtime = realtime.clone();
            async move {
                let (response, _sender) = realtime.sse()?;
                Ok(response)
            }
        })
        .unwrap();
    let (address, stop, task) = run(app).await;
    let response = request(address, "HEAD", "/events", "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "");
    assert!(!response.contains("content-length: 0"), "{response}");
    let (_response, _sender) = other.sse().unwrap();
    finish(stop, task).await;
}

#[tokio::test]
async fn sse_absolute_deadline_closes_non_reading_transport_under_backpressure() {
    let realtime = Realtime::new(StreamLimits {
        max_concurrent: 1,
        queue_capacity: 1,
        max_total_bytes: 64 * 1024 * 1024,
        lifetime: Duration::from_secs(1),
        ..StreamLimits::default()
    })
    .unwrap();
    let capacity = realtime.clone();
    let progress = Arc::new(AtomicUsize::new(0));
    let count = progress.clone();
    let (sender_tx, sender_rx) = oneshot::channel();
    let sender_tx = Arc::new(std::sync::Mutex::new(Some(sender_tx)));
    let app = app()
        .route(Method::GET, "/events", move |_| {
            let realtime = realtime.clone();
            let sender_tx = sender_tx.clone();
            let count = count.clone();
            async move {
                let (response, sender) = realtime.sse()?;
                let producer = sender.clone();
                let count = count.clone();
                let task = tokio::spawn(async move {
                    loop {
                        if let Err(error) =
                            producer.send(SseEvent::new("x".repeat(60 * 1024))).await
                        {
                            assert_eq!(error, StreamError::Closed);
                            return;
                        }
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                });
                assert!(
                    sender_tx
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send((sender, task))
                        .is_ok()
                );
                Ok(response)
            }
        })
        .unwrap();
    let (address, stop, task) = run(app).await;
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let (producer, producer_task) = sender_rx.await.unwrap();
    timeout(Duration::from_millis(500), async {
        loop {
            let before = progress.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            if before > 8 && progress.load(Ordering::SeqCst) == before {
                break;
            }
        }
    })
    .await
    .expect("non-reading socket must actually exert backpressure");
    assert!(
        timeout(Duration::from_millis(10), producer.closed())
            .await
            .is_err()
    );
    assert_eq!(capacity.sse().err().unwrap().status(), 503);
    timeout(Duration::from_secs(2), producer.closed())
        .await
        .unwrap();
    timeout(Duration::from_secs(1), producer_task)
        .await
        .unwrap()
        .unwrap();
    let (_response, _sender) = capacity.sse().unwrap();
    drop(socket);
    finish(stop, task).await;
}

fn websocket_app(limits: StreamLimits) -> App {
    let realtime = Realtime::new(limits).unwrap();
    let origins = Arc::new(WebSocketOrigins::new(vec!["https://example.test".into()]).unwrap());
    app()
        .route(Method::GET, "/socket", move |request| {
            let realtime = realtime.clone();
            let origins = origins.clone();
            async move {
                realtime.websocket(request, &origins, |mut socket| async move {
                    while let Some(message) = socket.receive().await? {
                        match message {
                            Message::Text(_) | Message::Binary(_) => socket.send(message).await?,
                            Message::Close(_) => {
                                socket.close().await?;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                })
            }
        })
        .unwrap()
}

async fn connect(
    address: SocketAddr,
    origin: Option<&str>,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<TcpStream>,
        http::Response<Option<Vec<u8>>>,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let mut request = format!("ws://{address}/socket")
        .into_client_request()
        .unwrap();
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
    }
    tokio_tungstenite::client_async(request, TcpStream::connect(address).await.unwrap()).await
}

#[tokio::test]
async fn websocket_real_upgrade_origin_echo_ping_and_close() {
    let (address, stop, task) = run(websocket_app(StreamLimits::default())).await;
    for origin in [None, Some("https://evil.test")] {
        let error = connect(address, origin).await.unwrap_err();
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status(), 403)
            }
            error => panic!("unexpected handshake failure: {error}"),
        }
    }
    let (mut socket, response) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    assert_eq!(response.status(), 101);
    socket.send(Message::text("hello")).await.unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text("hello")
    );
    socket
        .send(Message::Ping(vec![1, 2, 3].into()))
        .await
        .unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::Pong(vec![1, 2, 3].into())
    );
    socket.close(None).await.unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
    finish(stop, task).await;
}

#[tokio::test]
async fn websocket_rejects_bad_keys_saturates_and_shutdown_drops_upgraded_socket() {
    let (address, stop, task) = run(websocket_app(StreamLimits {
        max_concurrent: 1,
        ..StreamLimits::default()
    }))
    .await;
    let invalid = request(address, "GET", "/socket",
        "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: invalid\r\nOrigin: https://example.test\r\nConnection: Upgrade\r\n").await;
    assert!(invalid.starts_with("HTTP/1.1 400"));
    let version = request(address, "GET", "/socket",
        "Upgrade: websocket\r\nSec-WebSocket-Version: 12\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: https://example.test\r\nConnection: Upgrade\r\n").await;
    assert!(version.starts_with("HTTP/1.1 426"));
    assert!(version.contains("sec-websocket-version: 13"));
    let (mut socket, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    let error = connect(address, Some("https://example.test"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, tokio_tungstenite::tungstenite::Error::Http(response) if response.status()==503)
    );
    finish(stop, task).await;
    let closed = timeout(Duration::from_secs(1), socket.next())
        .await
        .unwrap();
    assert!(closed.is_none() || matches!(closed, Some(Err(_)) | Some(Ok(Message::Close(_)))));
}

#[tokio::test]
async fn websocket_message_aggregate_and_absolute_lifetime_limits_are_enforced() {
    let (address, stop, task) = run(websocket_app(StreamLimits {
        max_item_bytes: 32,
        max_total_bytes: 64,
        lifetime: Duration::from_millis(150),
        ..StreamLimits::default()
    }))
    .await;
    let (mut socket, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    socket
        .send(Message::text("12345678901234567"))
        .await
        .unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Message::Text(_)))));
    socket
        .send(Message::text("12345678901234567"))
        .await
        .unwrap();
    assert!(!matches!(
        timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    let (mut socket, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    socket.send(Message::text("x".repeat(33))).await.unwrap();
    assert!(!matches!(
        timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    let (mut socket, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    let closed = timeout(Duration::from_secs(1), socket.next())
        .await
        .unwrap();
    assert!(closed.is_none() || matches!(closed, Some(Err(_)) | Some(Ok(Message::Close(_)))));
    finish(stop, task).await;
}

#[tokio::test]
async fn sse_disconnect_and_shutdown_close_producers_and_lifetime_is_finite() {
    let realtime = Realtime::new(StreamLimits {
        lifetime: Duration::from_millis(100),
        ..StreamLimits::default()
    })
    .unwrap();
    let long = Realtime::new(StreamLimits::default()).unwrap();
    let (sender_tx, mut sender_rx) = tokio::sync::mpsc::channel(3);
    let app = app()
        .route(Method::GET, "/events/:mode", move |request| {
            let realtime = if request.param("mode") == Some("deadline") {
                realtime.clone()
            } else {
                long.clone()
            };
            let sender_tx = sender_tx.clone();
            async move {
                let (response, sender) = realtime.sse()?;
                sender.send(SseEvent::new("ready")).await.unwrap();
                sender_tx.send(sender).await.unwrap();
                Ok(response)
            }
        })
        .unwrap();
    let (address, stop, task) = run(app).await;
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket
        .write_all(b"GET /events/disconnect HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let producer = sender_rx.recv().await.unwrap();
    let mut ready = [0; 1024];
    timeout(Duration::from_secs(1), socket.read(&mut ready))
        .await
        .unwrap()
        .unwrap();
    drop(socket);
    timeout(Duration::from_secs(1), producer.closed())
        .await
        .unwrap();
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket
        .write_all(b"GET /events/deadline HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let producer = sender_rx.recv().await.unwrap();
    timeout(Duration::from_secs(1), producer.closed())
        .await
        .unwrap();
    let mut shutdown_socket = TcpStream::connect(address).await.unwrap();
    shutdown_socket
        .write_all(b"GET /events/shutdown HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let producer = sender_rx.recv().await.unwrap();
    finish(stop, task).await;
    timeout(Duration::from_secs(1), producer.closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn panicking_websocket_callback_does_not_stop_the_server() {
    let realtime = Realtime::new(StreamLimits::default()).unwrap();
    let origins = Arc::new(WebSocketOrigins::new(vec!["https://example.test".into()]).unwrap());
    let app = app()
        .route(Method::GET, "/socket", move |request| {
            let realtime = realtime.clone();
            let origins = origins.clone();
            async move {
                realtime.websocket(request, &origins, |mut socket| async move {
                    while let Some(message) = socket.receive().await? {
                        if message == Message::text("boom") {
                            panic!("callback bug");
                        }
                        if let Message::Text(_) = message {
                            socket.send(message).await?;
                        }
                    }
                    Ok(())
                })
            }
        })
        .unwrap();
    let (address, stop, task) = run(app).await;
    let (mut doomed, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    doomed.send(Message::text("boom")).await.unwrap();
    let _ = timeout(Duration::from_secs(3), doomed.next()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!task.is_finished(), "a callback panic stopped the server");
    let (mut socket, _) = connect(address, Some("https://example.test"))
        .await
        .unwrap();
    socket.send(Message::text("alive")).await.unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text("alive")
    );
    drop(socket);
    stop.send(()).unwrap();
    let result = timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.is_err(),
        "the callback panic is reported after shutdown"
    );
}
