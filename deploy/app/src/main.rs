//! The service the `deploy/` templates build and run (docs/en/deploy.md).
//!
//! Configuration comes from the environment, so the same binary runs under
//! Docker Compose, Kubernetes, systemd and LXC:
//!
//! | Variable | Default | Meaning |
//! | --- | --- | --- |
//! | `FOX_ADDR` | `127.0.0.1:8080` | Listen address |
//! | `FOX_SERVICE_NAME` | `fox-app` | Service name in telemetry |
//! | `FOX_SHUTDOWN_GRACE_SECONDS` | `5` | Readiness fails this long before the listener closes |
//! | `FOX_SHUTDOWN_TIMEOUT_SECONDS` | `10` | Then connections get this long to finish |
//! | `DATABASE_URL` | unset | PostgreSQL; adds the `postgres` readiness check |
//! | `REDIS_URL` | unset | Redis; adds the `redis` readiness check |
//! | `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | OTLP/HTTP collector base URL, e.g. `http://otel-collector:4318` |
//! | `RUST_LOG` | `info` | Log filter |
//!
//! `fox-app probe <path>` sends `GET <path>` to the local server and exits 0
//! on a 2xx answer, so images without a shell or curl can run health checks.

use fox_framework::{
    FoxFactory, Method, ServerConfig, health::HealthConfig, json, middleware, shutdown_signal,
};
use serde_json::json;
use std::{
    env,
    error::Error,
    io::{IsTerminal, Read, Write},
    net::{SocketAddr, TcpStream},
    process::ExitCode,
    time::Duration,
};
use tracing_subscriber::{EnvFilter, prelude::*};

type BoxError = Box<dyn Error + Send + Sync>;

const DEFAULT_ADDR: &str = "127.0.0.1:8080";

fn var(name: &str) -> Result<Option<String>, BoxError> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(format!("{name}: {error}").into()),
    }
}

fn seconds(name: &str, default: u64, max: u64) -> Result<Duration, BoxError> {
    let value = match var(name)? {
        Some(text) => text
            .parse::<u64>()
            .map_err(|_| format!("{name} must be a whole number of seconds"))?,
        None => default,
    };
    if value > max {
        return Err(format!("{name} must be at most {max}").into());
    }
    Ok(Duration::from_secs(value))
}

fn address() -> Result<SocketAddr, BoxError> {
    let text = var("FOX_ADDR")?.unwrap_or_else(|| DEFAULT_ADDR.into());
    text.parse()
        .map_err(|_| format!("FOX_ADDR {text:?} is not an address such as 0.0.0.0:8080").into())
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let result = match args.next().as_deref() {
        None => serve(),
        Some("probe") => match (args.next(), args.next()) {
            (Some(path), None) => probe(&path),
            _ => Err("usage: fox-app probe <path>".into()),
        },
        Some(other) => {
            Err(format!("unknown command {other:?}; usage: fox-app [probe <path>]").into())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fox-app: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `GET path` against the local server; success on a 2xx status.
fn probe(path: &str) -> Result<(), BoxError> {
    if !path.starts_with('/') || path.contains(char::is_whitespace) {
        return Err("probe path must start with / and contain no spaces".into());
    }
    let mut target = address()?;
    if target.ip().is_unspecified() {
        target.set_ip(if target.is_ipv4() {
            [127, 0, 0, 1].into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&target, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )?;
    let mut head = [0_u8; 12];
    stream.read_exact(&mut head)?;
    let status = std::str::from_utf8(&head[9..12])
        .ok()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("malformed HTTP response")?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("{path} answered {status}").into())
    }
}

fn serve() -> Result<(), BoxError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<(), BoxError> {
    let service = var("FOX_SERVICE_NAME")?.unwrap_or_else(|| "fox-app".into());
    let otel = match var("OTEL_EXPORTER_OTLP_ENDPOINT")? {
        Some(endpoint) => Some(
            fox_otel::FoxOtel::builder(service.clone())
                .endpoint(endpoint)
                .build()?,
        ),
        None => None,
    };
    let filter = EnvFilter::try_new(var("RUST_LOG")?.unwrap_or_else(|| "info".into()))?;
    tracing_subscriber::registry()
        .with(filter)
        // Colours only on a terminal: container and journal logs stay plain.
        .with(tracing_subscriber::fmt::layer().with_ansi(std::io::stdout().is_terminal()))
        .with(otel.as_ref().map(|otel| otel.layer()))
        .init();

    let config = ServerConfig {
        listen_addr: address()?,
        shutdown_timeout: seconds("FOX_SHUTDOWN_TIMEOUT_SECONDS", 10, 3600)?,
        ..ServerConfig::default()
    };
    let mut app = FoxFactory::create(config)?
        .middleware(middleware::request_logging)
        .middleware(middleware::security_headers);
    if let Some(otel) = &otel {
        app = app.telemetry(otel.telemetry());
    }

    let database = match var("DATABASE_URL")? {
        Some(url) => {
            let mut config = fox_sql::SqlConfig::new(url);
            config.health_check_name = Some("postgres".into());
            // Lazy: the app starts and reports unready until PostgreSQL answers.
            let db = fox_sql::Database::<fox_sql::sqlx::Postgres>::connect_lazy(config)?;
            app = app.health_check(db.health_check())?;
            Some(db)
        }
        None => None,
    };
    let redis = match var("REDIS_URL")? {
        Some(url) => {
            let redis = connect_redis(url).await?;
            app = app.health_check(redis.health_check())?;
            Some(redis)
        }
        None => None,
    };

    let app = app
        .health_endpoints(HealthConfig {
            shutdown_grace: seconds("FOX_SHUTDOWN_GRACE_SECONDS", 5, 300)?,
            ..HealthConfig::default()
        })?
        .route(Method::GET, "/", move |_| async move {
            json(&json!({ "service": "fox-app", "message": "Hello Fox!" }))
        })?;

    let server = app.bind().await?;
    tracing::info!(address = %server.local_addr()?, %service, "fox-app is ready");
    server.serve_until(shutdown_signal()).await?;
    tracing::info!("server drained");

    if let Some(db) = database {
        db.close().await;
    }
    if let Some(redis) = redis {
        redis.close();
    }
    if let Some(otel) = otel {
        // The exporter blocks while it flushes; keep it off the runtime threads.
        tokio::task::spawn_blocking(move || otel.shutdown()).await??;
    }
    Ok(())
}

/// Redis connects eagerly; retry for up to 30 s so the app survives starting
/// alongside Redis (Compose, a fresh pod) without a crash loop.
async fn connect_redis(url: String) -> Result<fox_redis::Redis, BoxError> {
    let mut wait = Duration::from_millis(250);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let config = fox_redis::RedisConfig::new(url.clone(), "fox-app:");
        match fox_redis::Redis::connect(config).await {
            Ok(redis) => return Ok(redis),
            Err(error) if tokio::time::Instant::now() + wait < deadline => {
                tracing::warn!(%error, retry_in = ?wait, "redis not reachable yet");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(4));
            }
            Err(error) => return Err(error.into()),
        }
    }
}
