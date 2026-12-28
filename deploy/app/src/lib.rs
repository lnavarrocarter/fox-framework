//! The service the `deploy/` templates build and run (docs/en/deploy.md),
//! and the reference example of an app built from plugins
//! (docs/en/plugin-api.md).
//!
//! [`app`] builds the whole app from explicit [`Settings`]; it reads no
//! environment and opens no connection, so `examples/fox-describe.rs` (and
//! `fox inspect`) describe exactly what `main` serves. `src/main.rs` reads
//! the environment, builds the settings and serves. The plugins, in start
//! order (shutdown runs in reverse):
//!
//! | Plugin | When | What it adds |
//! | --- | --- | --- |
//! | `otel` | [`Settings::otel`] is set | Request spans and RED metrics; flushes the exporters last |
//! | `sql` | [`Settings::database_url`] is set | A lazy PostgreSQL pool and the `postgres` readiness check |
//! | `redis` | [`Settings::redis_url`] is set | A Redis client (start retries for up to 30 s) and the `redis` readiness check |
//! | `events` | always | An in-process event bus; `GET /` publishes `fox-app.greeted` |

use fox_events::{
    Event, EventBus, LogDeadLetters,
    plugin::{EventsPlugin, EventsPluginConfig},
};
use fox_framework::{
    App, FoxFactory, Method, ServerConfig, health::HealthConfig, json, middleware,
};
use fox_otel::{
    FoxOtel,
    plugin::{OtelPlugin, OtelPluginConfig},
};
use fox_redis::{
    RedisConfig,
    plugin::{RedisPlugin, RedisPluginConfig},
};
use fox_sql::{
    SqlConfig,
    plugin::{Connect, SqlPlugin, SqlPluginConfig},
    sqlx::Postgres,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{error::Error, fmt, time::Duration};

/// Errors from building the app: invalid settings or plugin registration.
pub type BoxError = Box<dyn Error + Send + Sync>;

/// Name of the service in responses.
pub const SERVICE: &str = "fox-app";

/// The telemetry plugin's final flush budget, and the exporters' export
/// timeout, which must fit in it.
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Prefix of every Redis key and channel the app uses.
pub const REDIS_PREFIX: &str = "fox-app:";

/// Everything [`app`] needs, read by `main` from the environment. URLs
/// usually carry passwords: `Debug` redacts them.
#[derive(Default)]
pub struct Settings {
    /// PostgreSQL URL (`DATABASE_URL`); adds the `sql` plugin.
    pub database_url: Option<String>,
    /// Redis URL (`REDIS_URL`); adds the `redis` plugin.
    pub redis_url: Option<String>,
    /// Exporters built by `main` after installing their `tracing` layer;
    /// adds the `otel` plugin.
    pub otel: Option<FoxOtel>,
    /// How long `/readyz` fails before the listener closes.
    pub shutdown_grace: Duration,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = |value: &Option<String>| value.as_ref().map(|_| "<redacted>");
        f.debug_struct("Settings")
            .field("database_url", &redacted(&self.database_url))
            .field("redis_url", &redacted(&self.redis_url))
            .field("otel", &self.otel.is_some())
            .field("shutdown_grace", &self.shutdown_grace)
            .finish()
    }
}

/// Published by `GET /` on the in-process bus.
#[derive(Serialize, Deserialize)]
pub struct Greeted;

impl Event for Greeted {
    const NAME: &'static str = "fox-app.greeted";
    const VERSION: u32 = 1;
}

/// Build the app: middleware, plugins, health endpoints and routes. No I/O:
/// plugins connect when the server binds.
pub fn app(config: ServerConfig, settings: Settings) -> Result<App, BoxError> {
    let mut app = FoxFactory::create(config)?
        .middleware(middleware::request_logging)
        .middleware(middleware::security_headers);

    // First, so it stops last and exports what the others log on shutdown.
    // Its final flush gets 5 s of its own after the drain (the deploy
    // templates' stop periods count it); `main` builds the exporters with a
    // 5 s export timeout to fit.
    if let Some(otel) = settings.otel {
        let mut config = OtelPluginConfig::default();
        config.flush_timeout = FLUSH_TIMEOUT;
        app = app.plugin(OtelPlugin::new(otel, config)?)?;
    }
    if let Some(url) = settings.database_url {
        let mut sql = SqlConfig::new(url);
        sql.health_check_name = Some("postgres".into());
        app = app.plugin(SqlPlugin::<Postgres>::new(SqlPluginConfig {
            // The app starts and reports unready until PostgreSQL answers.
            connect: Connect::Lazy,
            ..SqlPluginConfig::new(sql)
        })?)?;
    }
    if let Some(url) = settings.redis_url {
        // Start retries the connection for up to 30 s, so the app survives
        // starting alongside Redis (Compose, a fresh pod) without a crash loop.
        let redis = RedisPluginConfig::new(RedisConfig::new(url, REDIS_PREFIX));
        app = app.plugin(RedisPlugin::new(redis)?)?;
    }
    let events = EventsPlugin::new(
        EventsPluginConfig::default(),
        std::sync::Arc::new(LogDeadLetters),
    )?
    .subscribe("greetings", |_: Greeted, _envelope| async move {
        tracing::debug!("greeted");
        Ok(())
    })?;
    app = app.plugin(events)?;

    let app = app
        .health_endpoints(HealthConfig {
            shutdown_grace: settings.shutdown_grace,
            ..HealthConfig::default()
        })?
        .route(Method::GET, "/", |request| async move {
            // Never waits: a full queue drops the event, not the request.
            if let Err(error) = request.service::<EventBus>()?.try_publish(&Greeted) {
                tracing::debug!(error_type = error.kind(), "greeting not published");
            }
            json(&json!({ "service": SERVICE, "message": "Hello Fox!" }))
        })?;
    Ok(app)
}
