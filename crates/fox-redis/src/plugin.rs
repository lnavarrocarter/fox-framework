//! The `redis` plugin (feature `plugin`): one [`Redis`] client opened in
//! `start`, closed in `shutdown`, with its readiness check.
//!
//! It follows the plugin ADR (`docs/en/plugins.md`): an explicit
//! [`RedisPluginConfig`] checked by [`RedisPluginConfig::validate`] in
//! [`RedisPlugin::new`], no I/O in `register`, the connection in `start`.
//! Handlers read the client as a [`Started<Redis>`] service:
//!
//! ```no_run
//! use fox_framework::{FoxFactory, Method, ServerConfig, plugins::Started, text};
//! use fox_redis::{Redis, RedisConfig, plugin::{RedisPlugin, RedisPluginConfig}};
//! use std::time::Duration;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // The application reads the URL (from the environment, a file...).
//! let redis = RedisConfig::new("redis://127.0.0.1:6379", "app:");
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .plugin(RedisPlugin::new(RedisPluginConfig::new(redis))?)?
//!     .route(Method::POST, "/greeting", |request| async move {
//!         let redis = request.service::<Started<Redis>>()?.get()?.clone();
//!         redis
//!             .set("greeting", &"hello", Duration::from_secs(60))
//!             .await
//!             .map_err(|_| fox_framework::HttpError::internal("cache unavailable"))?;
//!         Ok(text("stored"))
//!     })?;
//! let server = app.bind().await?; // connects to Redis, or fails
//! server.serve_until(fox_framework::shutdown_signal()).await?; // closes it
//! # Ok(()) }
//! ```

use crate::{Redis, RedisConfig, RedisError, TARGET};
use fox_framework::{
    health::{CheckFuture, HealthCheck},
    plugins::{
        BoxFuture, Plugin, PluginError, PluginRegistrar, ShutdownContext, StartContext, Started,
    },
};
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

/// The plugin's name, unique among an app's plugins. Plugins that need the
/// client list it in [`Plugin::depends_on`].
pub const NAME: &str = "redis";

/// Name of the readiness check the plugin adds.
pub const HEALTH_CHECK: &str = "redis";

/// The longest [`RedisPluginConfig::start_timeout`] accepted: 10 minutes.
pub const MAX_START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// First pause between connection attempts in `start`; it doubles up to
/// [`MAX_RETRY_WAIT`].
pub const FIRST_RETRY_WAIT: Duration = Duration::from_millis(250);

/// Longest pause between connection attempts in `start`.
pub const MAX_RETRY_WAIT: Duration = Duration::from_secs(4);

/// Whether the plugin adds the `redis` readiness check, and how it counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Readiness {
    /// The app is unready while Redis does not answer `PING`.
    #[default]
    Required,
    /// A failing `PING` only reports the app as degraded.
    Optional,
    /// No readiness check.
    Off,
}

/// What the plugin needs, built by the application. Nothing here reads the
/// environment.
#[derive(Clone, Debug)]
pub struct RedisPluginConfig {
    /// The client settings; the URL is redacted from `Debug`.
    pub redis: RedisConfig,
    /// How long `start` waits for Redis: it retries the connection with
    /// backoff ([`FIRST_RETRY_WAIT`] doubling to [`MAX_RETRY_WAIT`]) until
    /// the next attempt would end past this deadline. 1 ms to
    /// [`MAX_START_TIMEOUT`]; default 30 s.
    pub start_timeout: Duration,
    /// The readiness check; default [`Readiness::Required`].
    pub readiness: Readiness,
}

impl RedisPluginConfig {
    /// Defaults for everything but the client settings.
    pub fn new(redis: RedisConfig) -> Self {
        Self {
            redis,
            start_timeout: Duration::from_secs(30),
            readiness: Readiness::Required,
        }
    }

    /// Check every bound documented on the fields, including the client's.
    pub fn validate(&self) -> Result<(), RedisError> {
        self.redis.validate()?;
        if self.start_timeout < Duration::from_millis(1) || self.start_timeout > MAX_START_TIMEOUT {
            return Err(RedisError::Config(
                "start_timeout must be between 1 ms and 10 min",
            ));
        }
        Ok(())
    }
}

/// The plugin. It provides a [`Started<Redis>`] service, adds the `redis`
/// readiness check (unless [`Readiness::Off`]), connects in `start` and
/// closes the client in `shutdown`.
pub struct RedisPlugin {
    config: RedisPluginConfig,
    redis: Arc<Started<Redis>>,
}

impl fmt::Debug for RedisPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisPlugin")
            .field("config", &self.config)
            .field("started", &self.redis.is_set())
            .finish()
    }
}

impl RedisPlugin {
    /// Validate `config` and build the plugin. Nothing connects yet.
    pub fn new(config: RedisPluginConfig) -> Result<Self, RedisError> {
        config.validate()?;
        Ok(Self {
            config,
            redis: Arc::new(Started::new()),
        })
    }
}

impl Plugin for RedisPlugin {
    fn name(&self) -> &'static str {
        NAME
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn start_timeout(&self) -> Duration {
        self.config.start_timeout
    }

    /// Provide the empty [`Started<Redis>`] and the readiness check. No I/O.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(self.redis.clone())?;
        if self.config.readiness != Readiness::Off {
            app.health_check(PluginHealth {
                redis: self.redis.clone(),
                required: self.config.readiness == Readiness::Required,
                timeout: self.config.redis.command_timeout,
            })?;
        }
        Ok(())
    }

    /// Connect, retrying with backoff until the start deadline.
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            let redis = connect(&self.config.redis, ctx.deadline())
                .await
                .map_err(PluginError::new)?;
            self.redis.set(redis)
        })
    }

    /// Stop accepting commands and end subscriptions. In-flight commands
    /// finish; the connection closes with the last clone.
    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            if let Ok(redis) = self.redis.get() {
                redis.close();
            }
            Ok(())
        })
    }
}

/// [`Redis::connect`] until it succeeds or the next attempt would pass
/// `deadline`.
async fn connect(config: &RedisConfig, deadline: Instant) -> Result<Redis, RedisError> {
    let mut wait = FIRST_RETRY_WAIT;
    loop {
        match Redis::connect(config.clone()).await {
            Ok(redis) => return Ok(redis),
            Err(error @ RedisError::Config(_)) => return Err(error),
            Err(error) => {
                if Instant::now() + wait + config.connect_timeout >= deadline {
                    return Err(error);
                }
                tracing::warn!(
                    target: TARGET,
                    %error,
                    retry_in_ms = wait.as_millis() as u64,
                    "redis is not reachable yet"
                );
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(MAX_RETRY_WAIT);
            }
        }
    }
}

/// The `redis` readiness check over the client `start` opens.
struct PluginHealth {
    redis: Arc<Started<Redis>>,
    required: bool,
    timeout: Duration,
}

impl HealthCheck for PluginHealth {
    fn name(&self) -> &str {
        HEALTH_CHECK
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            let check = self.redis.get()?.health_check();
            check.check().await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fox_framework::{FoxFactory, ServerConfig, plugins::PluginState};

    const SECRET: &str = "s3cr3t-pass";

    fn config() -> RedisPluginConfig {
        RedisPluginConfig::new(RedisConfig::new(
            format!("redis://:{SECRET}@127.0.0.1:1"),
            "fox-test:",
        ))
    }

    #[test]
    fn config_bounds_are_checked_up_front() {
        config().validate().unwrap();
        for start_timeout in [Duration::ZERO, MAX_START_TIMEOUT + Duration::from_millis(1)] {
            let config = RedisPluginConfig {
                start_timeout,
                ..config()
            };
            assert!(RedisPlugin::new(config).is_err(), "{start_timeout:?}");
        }
        let mut bad = config();
        bad.redis.key_prefix = String::new();
        assert!(matches!(RedisPlugin::new(bad), Err(RedisError::Config(_))));
    }

    #[test]
    fn debug_and_snapshot_never_show_the_password() {
        let plugin = RedisPlugin::new(config()).unwrap();
        let debug = format!("{plugin:?}");
        assert!(!debug.contains(SECRET), "{debug}");
        let app = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin)
            .unwrap();
        let snapshot = serde_json::to_string(&app.plugins()).unwrap();
        assert!(!snapshot.contains(SECRET), "{snapshot}");
        let info = &app.plugins().plugins[0];
        assert_eq!(info.name, NAME);
        assert_eq!(info.state, PluginState::Registered);
        assert_eq!(info.registered.health_checks, [HEALTH_CHECK]);
        assert_eq!(
            info.registered.services,
            [std::any::type_name::<Started<Redis>>()]
        );
    }

    #[test]
    fn readiness_off_adds_no_check() {
        let plugin = RedisPlugin::new(RedisPluginConfig {
            readiness: Readiness::Off,
            ..config()
        })
        .unwrap();
        let app = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin)
            .unwrap();
        assert!(app.plugins().plugins[0].registered.health_checks.is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_server_fails_start_within_the_deadline() {
        let mut config = config();
        config.start_timeout = Duration::from_millis(800);
        config.redis.connect_timeout = Duration::from_millis(100);
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(RedisPlugin::new(config).unwrap())
            .unwrap()
            .into_dispatcher();
        let started = Instant::now();
        let error = dispatcher.start().await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(error.plugin(), Some(NAME));
        assert!(!error.to_string().contains(SECRET), "{error}");
        assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Failed);
    }
}
