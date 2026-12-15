//! `Dispatcher`: the server's request pipeline without sockets.

use fox_framework::{Bytes, FoxFactory, Method, ServerConfig, observe::Observability, text};
use http_body_util::BodyExt;
use std::net::SocketAddr;

fn request(method: Method, path: &str, body: &'static [u8]) -> http::Request<Bytes> {
    let mut request = http::Request::new(Bytes::from_static(body));
    *request.method_mut() = method;
    *request.uri_mut() = path.parse().unwrap();
    request
}

#[tokio::test]
async fn dispatcher_runs_the_server_pipeline() {
    let peer: SocketAddr = "198.51.100.4:0".parse().unwrap();
    let dispatcher = FoxFactory::create(ServerConfig {
        max_body_bytes: 8,
        ..ServerConfig::default()
    })
    .unwrap()
    .observability(Observability::new(4).unwrap())
    .route(Method::GET, "/peer", |request| async move {
        Ok(text(request.peer_addr().to_string()))
    })
    .unwrap()
    .route(Method::POST, "/echo", |request| async move {
        Ok(text(request.body().clone()))
    })
    .unwrap()
    .middleware(|request, next| async move {
        let mut response = match next.run(request).await {
            Ok(response) => response,
            Err(error) => {
                let mut response = text("handled");
                *response.status_mut() = error.status();
                response
            }
        };
        response
            .headers_mut()
            .insert("x-seen", http::HeaderValue::from_static("1"));
        Ok(response)
    })
    .into_dispatcher();
    assert_eq!(dispatcher.config().max_body_bytes, 8);

    let response = dispatcher
        .dispatch(request(Method::GET, "/peer", b""), peer)
        .await;
    assert_eq!(response.status(), 200);
    assert!(response.headers().contains_key("x-request-id"));
    assert_eq!(response.headers()["x-seen"], "1");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, "198.51.100.4:0");

    // Middleware runs for 404 as well.
    let response = dispatcher
        .dispatch(request(Method::GET, "/missing", b""), peer)
        .await;
    assert_eq!(response.status(), 404);
    assert_eq!(response.headers()["x-seen"], "1");

    let response = dispatcher
        .dispatch(request(Method::POST, "/echo", b"too many bytes"), peer)
        .await;
    assert_eq!(response.status(), 413);
    assert!(!response.headers().contains_key(http::header::CONNECTION));

    let response = dispatcher
        .dispatch(request(Method::HEAD, "/peer", b""), peer)
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[http::header::CONTENT_LENGTH], "14");
    assert!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
}
