//! The `sql` plugin in a served app, against real databases. Each test does
//! nothing unless its variables are set: `FOX_IT_POSTGRES=1` with
//! `FOX_IT_POSTGRES_URL`, or `FOX_IT_MYSQL=1` with `FOX_IT_MYSQL_URL`. The
//! plugin applies the same migrations as the driver suites (idempotent).

use fox_framework::{
    FoxFactory, HttpError, Method, ServerConfig, health::HealthConfig, plugins::PluginState,
};
use fox_sql::{
    Driver, SqlConfig,
    plugin::{Migrations, SqlPlugin, SqlPluginConfig},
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

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("plugin-{nanos}@example.com")
}

async fn send(address: SocketAddr, method: &str, path: &str) -> String {
    timeout(Duration::from_secs(10), async {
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

/// Bind `app`, check `POST /users` and `/readyz`, then shut down.
async fn serve(app: fox_framework::App, check: &str) {
    let server = app.bind().await.unwrap();
    assert_eq!(server.plugins().plugins[0].state, PluginState::Running);
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));

    let created = send(address, "POST", "/users").await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let ready = send(address, "GET", "/readyz").await;
    assert!(ready.starts_with("HTTP/1.1 200"), "{ready}");
    assert!(ready.contains(&format!("\"{check}\"")), "{ready}");

    stop.send(()).unwrap();
    timeout(Duration::from_secs(15), task)
        .await
        .expect("shutdown deadline exceeded")
        .unwrap()
        .unwrap();
}

fn app<D: Driver>(url: String, migrations: &str) -> fox_framework::App {
    let mut config = SqlPluginConfig::new(SqlConfig::new(url));
    config.migrations = Some(Migrations::Dir(
        format!(
            "{}/tests/migrations/{migrations}",
            env!("CARGO_MANIFEST_DIR")
        )
        .into(),
    ));
    FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_secs(5),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(SqlPlugin::<D>::new(config).unwrap())
    .unwrap()
    .health_endpoints(HealthConfig::default())
    .unwrap()
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_served_app_migrates_queries_and_stops() {
    use fox_framework::{plugins::Started, text};
    use fox_sql::{PgDatabase, sqlx};

    if std::env::var("FOX_IT_POSTGRES").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_POSTGRES=1 and FOX_IT_POSTGRES_URL to run");
        return;
    }
    let url = std::env::var("FOX_IT_POSTGRES_URL").expect("FOX_IT_POSTGRES_URL");
    let app = app::<sqlx::Postgres>(url, "postgres")
        .route(Method::POST, "/users", |request| async move {
            let db = request.service::<Started<PgDatabase>>()?.get()?.clone();
            let email = unique();
            let id: i64 = db
                .run("insert_user", move |pool| {
                    let email = email.clone();
                    async move {
                        sqlx::query_scalar(
                            "INSERT INTO fox_sql_users (email) VALUES ($1) RETURNING id",
                        )
                        .bind(email)
                        .fetch_one(&pool)
                        .await
                    }
                })
                .await
                .map_err(|_| HttpError::internal("database unavailable"))?;
            Ok(text(id.to_string()))
        })
        .unwrap();
    serve(app, "postgresql").await;
}

#[cfg(feature = "mysql")]
#[tokio::test]
async fn mysql_served_app_migrates_queries_and_stops() {
    use fox_framework::{plugins::Started, text};
    use fox_sql::{MySqlDatabase, sqlx};

    if std::env::var("FOX_IT_MYSQL").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_MYSQL=1 and FOX_IT_MYSQL_URL to run");
        return;
    }
    let url = std::env::var("FOX_IT_MYSQL_URL").expect("FOX_IT_MYSQL_URL");
    let app = app::<sqlx::MySql>(url, "mysql")
        .route(Method::POST, "/users", |request| async move {
            let db = request.service::<Started<MySqlDatabase>>()?.get()?.clone();
            let email = unique();
            let id = db
                .run("insert_user", move |pool| {
                    let email = email.clone();
                    async move {
                        sqlx::query("INSERT INTO fox_sql_users (email) VALUES (?)")
                            .bind(email)
                            .execute(&pool)
                            .await
                    }
                })
                .await
                .map_err(|_| HttpError::internal("database unavailable"))?
                .last_insert_id();
            Ok(text(id.to_string()))
        })
        .unwrap();
    serve(app, "mysql").await;
}
