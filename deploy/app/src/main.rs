//! The service the `deploy/` templates build and run (docs/en/deploy.md).
//!
//! `main` is the only place that reads the environment: it builds the
//! [`Settings`] and [`ServerConfig`], and `fox_deploy_example::app` builds
//! the app from plugins (see `src/lib.rs`). The same binary runs under
//! Docker Compose, Kubernetes, systemd and LXC:
//!
//! | Variable | Default | Meaning |
//! | --- | --- | --- |
//! | `FOX_ADDR` | `127.0.0.1:8080` | Listen address |
//! | `FOX_SERVICE_NAME` | `fox-app` | Service name in telemetry |
//! | `FOX_SHUTDOWN_GRACE_SECONDS` | `5` | Readiness fails this long before the listener closes |
//! | `FOX_SHUTDOWN_TIMEOUT_SECONDS` | `10` | Then connections get this long to finish |
//! | `DATABASE_URL` | unset | PostgreSQL; adds the `sql` plugin and the `postgres` readiness check |
//! | `REDIS_URL` | unset | Redis; adds the `redis` plugin and the `redis` readiness check |
//! | `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | OTLP/HTTP collector base URL, e.g. `http://otel-collector:4318`; adds the `otel` plugin |
//! | `RUST_LOG` | `info` | Log filter |
//!
//! `fox-app probe <path>` sends `GET <path>` to the local server and exits 0
//! on a 2xx answer, so images without a shell or curl can run health checks.

use fox_deploy_example::{BoxError, Settings, app};
use fox_framework::{ServerConfig, shutdown_signal};
use std::{
    env,
    io::{IsTerminal, Read, Write},
    net::{SocketAddr, TcpStream},
    process::ExitCode,
    time::Duration,
};
use tracing_subscriber::{EnvFilter, prelude::*};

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
    let result = runtime.block_on(run());
    // A blocking task still running (an exporter that ignores its timeout)
    // must not hold the process until SIGKILL.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

/// Read the environment, build the app with its plugins and serve until
/// `SIGTERM` or `SIGINT`. Binding starts the plugins (a failure stops them
/// again and exits); after the drain they stop in reverse order within
/// `FOX_SHUTDOWN_TIMEOUT_SECONDS`.
async fn run() -> Result<(), BoxError> {
    let service = var("FOX_SERVICE_NAME")?.unwrap_or_else(|| "fox-app".into());
    let otel = match var("OTEL_EXPORTER_OTLP_ENDPOINT")? {
        Some(endpoint) => Some(
            fox_otel::FoxOtel::builder(service.clone())
                .endpoint(endpoint)
                .timeout(fox_deploy_example::FLUSH_TIMEOUT)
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
    let settings = Settings {
        database_url: var("DATABASE_URL")?,
        redis_url: var("REDIS_URL")?,
        otel,
        shutdown_grace: seconds("FOX_SHUTDOWN_GRACE_SECONDS", 5, 300)?,
    };
    let server = app(config, settings)?.bind().await?;
    tracing::info!(address = %server.local_addr()?, %service, "fox-app is ready");
    server.serve_until(shutdown_signal()).await?;
    tracing::info!("server drained");
    Ok(())
}
