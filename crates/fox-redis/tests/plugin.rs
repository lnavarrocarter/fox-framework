//! The `redis` plugin in a served app, against a real Redis. Does nothing
//! unless `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL` overrides
//! `redis://127.0.0.1:6379`.

use fox_framework::{
    FoxFactory, HttpError, Method, ServerConfig,
    health::HealthConfig,
    plugins::{PluginState, Started},
    text,
};
use fox_redis::{
    Redis, RedisConfig,
    plugin::{RedisPlugin, RedisPluginConfig},
};
use std::{
    net::SocketAddr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

fn enabled() -> bool {
    std::env::var("FOX_IT_REDIS").as_deref() == Ok("1")
}

fn config() -> RedisConfig {
    let url = std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RedisConfig::new(url, format!("fox-it:plugin:{nonce}:"))
}

async fn send(address: SocketAddr, method: &str, path: &str) -> String {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline exceeded")
}

#[tokio::test]
async fn a_served_app_uses_the_client_and_stops_cleanly() {
    if !enabled() {
        return;
    }
    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_secs(5),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(RedisPlugin::new(RedisPluginConfig::new(config())).unwrap())
    .unwrap()
    .health_endpoints(HealthConfig::default())
    .unwrap()
    .route(Method::POST, "/visits", |request| async move {
        let redis = request.service::<Started<Redis>>()?.get()?.clone();
        let unavailable = |_| HttpError::internal("redis unavailable");
        let visits: u32 = redis.get("visits").await.map_err(unavailable)?.unwrap_or(0) + 1;
        redis
            .set("visits", &visits, Duration::from_secs(60))
            .await
            .map_err(unavailable)?;
        Ok(text(visits.to_string()))
    })
    .unwrap();

    let server = app.bind().await.unwrap();
    assert_eq!(server.plugins().plugins[0].state, PluginState::Running);
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));

    assert!(send(address, "POST", "/visits").await.ends_with("\r\n1"));
    assert!(send(address, "POST", "/visits").await.ends_with("\r\n2"));
    let ready = send(address, "GET", "/readyz").await;
    assert!(ready.starts_with("HTTP/1.1 200"), "{ready}");
    assert!(ready.contains("\"redis\""), "{ready}");

    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .expect("shutdown deadline exceeded")
        .unwrap()
        .unwrap();
}
