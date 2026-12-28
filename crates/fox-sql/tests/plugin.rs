//! The `sql` plugin in a served app, against real databases. Each test does
//! nothing unless its variables are set: `FOX_IT_POSTGRES=1` with
//! `FOX_IT_POSTGRES_URL`, or `FOX_IT_MYSQL=1` with `FOX_IT_MYSQL_URL`. The
//! app migrates first, with `plugin::migrate`, using the same migrations as
//! the driver suites (idempotent); the plugin itself never migrates.

use fox_framework::{
    FoxFactory, HttpError, Method, ServerConfig, health::HealthConfig, plugins::PluginState,
};
use fox_sql::{
    Driver, SqlConfig,
    plugin::{Migrations, SqlPlugin, SqlPluginConfig, migrate},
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

/// Migrate with `plugin::migrate`, as `main` does before `bind`, then build
/// the app with the plugin.
async fn app<D: Driver>(url: String, migrations: &str) -> fox_framework::App {
    let sql = SqlConfig::new(url);
    let dir = format!(
        "{}/tests/migrations/{migrations}",
        env!("CARGO_MANIFEST_DIR")
    );
    migrate::<D>(&sql, &Migrations::Dir(dir.into()), Duration::from_secs(30))
        .await
        .unwrap();
    FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_secs(5),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(SqlPlugin::<D>::new(SqlPluginConfig::new(sql)).unwrap())
    .unwrap()
    .health_endpoints(HealthConfig::default())
    .unwrap()
}

/// A migration that sleeps far longer than the plugin's start deadline runs
/// to completion: `migrate` adds no deadline once connected, and the plugin,
/// with a 300 ms `start_timeout`, then starts without migrating. Tracked in
/// its own table, so the shared `_sqlx_migrations` is untouched. A macro
/// because sqlx queries over a generic driver need unwieldy bounds.
macro_rules! slow_migration_completes {
    ($driver:ty, $url:expr, $sleep:expr) => {{
        use fox_sql::sqlx::{self, AssertSqlSafe};
        let tag = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("fox-sql-plugin-slow-{tag}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("1_slow.sql"),
            format!(
                "CREATE TABLE fox_sql_slow_{tag} (id BIGINT);\n{};\nINSERT INTO fox_sql_slow_{tag} (id) VALUES (1);\n",
                $sleep
            ),
        )
        .unwrap();
        let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
        migrator.dangerous_set_table_name(format!("_fox_sql_slow_migrations_{tag}"));
        let migrator: &'static sqlx::migrate::Migrator = Box::leak(Box::new(migrator));

        let sql = SqlConfig::new($url);
        let plugin = SqlPluginConfig {
            start_timeout: Duration::from_millis(300),
            ..SqlPluginConfig::new(sql.clone())
        };
        let started = std::time::Instant::now();
        migrate::<$driver>(&sql, &Migrations::Embedded(migrator), Duration::from_secs(30))
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert!(started.elapsed() > plugin.start_timeout);

        let db = fox_sql::Database::<$driver>::connect(sql).await.unwrap();
        let rows: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM fox_sql_slow_{tag}"
        )))
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(rows, 1, "the statement after the sleep ran");
        let applied: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM _fox_sql_slow_migrations_{tag} WHERE success"
        )))
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(applied, 1, "the migration is recorded as applied, not dirty");

        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(SqlPlugin::<$driver>::new(plugin).unwrap())
            .unwrap()
            .into_dispatcher();
        dispatcher.start().await.unwrap();
        dispatcher.shutdown().await.unwrap();

        sqlx::query(AssertSqlSafe(format!(
            "DROP TABLE fox_sql_slow_{tag}, _fox_sql_slow_migrations_{tag}"
        )))
        .execute(db.pool())
        .await
        .unwrap();
        db.close().await;
        std::fs::remove_dir_all(&dir).ok();
    }};
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_slow_migration_outlives_a_short_start_timeout() {
    if std::env::var("FOX_IT_POSTGRES").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_POSTGRES=1 and FOX_IT_POSTGRES_URL to run");
        return;
    }
    let url = std::env::var("FOX_IT_POSTGRES_URL").expect("FOX_IT_POSTGRES_URL");
    slow_migration_completes!(fox_sql::sqlx::Postgres, url, "SELECT pg_sleep(2)");
}

#[cfg(feature = "mysql")]
#[tokio::test]
async fn mysql_slow_migration_outlives_a_short_start_timeout() {
    if std::env::var("FOX_IT_MYSQL").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_MYSQL=1 and FOX_IT_MYSQL_URL to run");
        return;
    }
    let url = std::env::var("FOX_IT_MYSQL_URL").expect("FOX_IT_MYSQL_URL");
    slow_migration_completes!(fox_sql::sqlx::MySql, url, "DO SLEEP(2)");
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
        .await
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
        .await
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
