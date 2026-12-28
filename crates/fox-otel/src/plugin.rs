//! The `otel` plugin (feature `plugin`): installs the [`FoxOtel`] request
//! hook, optionally serves Prometheus metrics, and flushes and stops the
//! exporters in `shutdown`.
//!
//! The application builds the pipelines and installs [`FoxOtel::layer`] in
//! its `tracing` subscriber first (Fox has no global subscriber of its own),
//! then hands the [`FoxOtel`] to the plugin. Register it before the other
//! plugins: it starts first and stops last, so spans from their shutdown are
//! still exported.
//!
//! ```no_run
//! use fox_framework::{FoxFactory, ServerConfig};
//! use fox_otel::{FoxOtel, plugin::{OtelPlugin, OtelPluginConfig}};
//! use tracing_subscriber::prelude::*;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // The application reads the endpoint (from the environment, a file...).
//! let otel = FoxOtel::builder("orders").endpoint("http://otel-collector:4318").build()?;
//! tracing_subscriber::registry().with(otel.layer()).init();
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .plugin(OtelPlugin::new(otel, OtelPluginConfig::default())?)?;
//! let server = app.bind().await?;
//! server.serve_until(fox_framework::shutdown_signal()).await?; // flushes and stops
//! # Ok(()) }
//! ```

use crate::{Error, FoxOtel, invalid};
use fox_framework::plugins::{
    BoxFuture, MAX_SHUTDOWN_FLOOR, Plugin, PluginError, PluginRegistrar, ShutdownContext,
};
use std::{fmt, sync::Arc, time::Duration};

/// The plugin's name, unique among an app's plugins.
pub const NAME: &str = "otel";

/// Shortest [`OtelPluginConfig::flush_timeout`] accepted: 100 ms.
pub const MIN_FLUSH_TIMEOUT: Duration = Duration::from_millis(100);

/// What the plugin adds besides the request hook. Nothing here reads the
/// environment.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct OtelPluginConfig {
    /// The least time the final flush gets on shutdown, even when the HTTP
    /// drain and the other plugins used up `shutdown_timeout`
    /// ([`Plugin::shutdown_floor`]). Shutdown can then end up to this much
    /// after `shutdown_timeout`. [`MIN_FLUSH_TIMEOUT`] to
    /// [`MAX_SHUTDOWN_FLOOR`]; default 5 s.
    pub flush_timeout: Duration,
    /// Serve Prometheus text metrics at this path, such as `/metrics`
    /// (feature `prometheus`; the builder must have
    /// [`Builder::prometheus`](crate::Builder::prometheus) on). Default none.
    #[cfg(feature = "prometheus")]
    pub prometheus_path: Option<String>,
}

impl Default for OtelPluginConfig {
    fn default() -> Self {
        Self {
            flush_timeout: Duration::from_secs(5),
            #[cfg(feature = "prometheus")]
            prometheus_path: None,
        }
    }
}

impl OtelPluginConfig {
    /// Check the documented bounds against `otel`.
    fn validate(&self, _otel: &FoxOtel) -> Result<(), Error> {
        if self.flush_timeout < MIN_FLUSH_TIMEOUT || self.flush_timeout > MAX_SHUTDOWN_FLOOR {
            return Err(invalid("flush_timeout must be between 100 ms and 60 s"));
        }
        #[cfg(feature = "prometheus")]
        if let Some(path) = &self.prometheus_path {
            if !path.starts_with('/') || path.len() > 200 || path.contains(char::is_whitespace) {
                return Err(invalid(
                    "prometheus_path must start with / and be at most 200 bytes without spaces",
                ));
            }
            if _otel.registry.is_none() {
                return Err(invalid(
                    "prometheus_path needs Builder::prometheus(true) on the FoxOtel builder",
                ));
            }
        }
        Ok(())
    }
}

/// The plugin. It installs [`FoxOtel::telemetry`] as the request hook,
/// provides the [`FoxOtel`] as a service (to [`FoxOtel::force_flush`], for
/// example), and runs [`FoxOtel::shutdown`] off the runtime threads on
/// shutdown, given at least [`OtelPluginConfig::flush_timeout`].
///
/// The application's own `App::telemetry` wins over the plugin's hook, as
/// for any plugin; the snapshot's `telemetry` field says which is installed.
pub struct OtelPlugin {
    otel: Arc<FoxOtel>,
    config: OtelPluginConfig,
}

impl fmt::Debug for OtelPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtelPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OtelPlugin {
    /// Check `config` against `otel` and build the plugin.
    pub fn new(otel: FoxOtel, config: OtelPluginConfig) -> Result<Self, Error> {
        config.validate(&otel)?;
        Ok(Self {
            otel: Arc::new(otel),
            config,
        })
    }
}

impl Plugin for OtelPlugin {
    fn name(&self) -> &'static str {
        NAME
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// Nothing to start: the exporters were built with the [`FoxOtel`].
    fn start_timeout(&self) -> Duration {
        Duration::from_secs(1)
    }

    /// [`OtelPluginConfig::flush_timeout`]: the final flush is not skipped
    /// when the drain used up the shared deadline.
    fn shutdown_floor(&self) -> Duration {
        self.config.flush_timeout
    }

    /// Install the request hook, provide the [`FoxOtel`] and mount the
    /// Prometheus route if configured. No I/O.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.telemetry(self.otel.telemetry())?
            .provide(self.otel.clone())?;
        #[cfg(feature = "prometheus")]
        if let (Some(path), Some(registry)) = (&self.config.prometheus_path, &self.otel.registry) {
            let registry = registry.clone();
            app.route(fox_framework::Method::GET, path, move |_| {
                crate::prometheus_response(registry.clone())
            })?;
        }
        Ok(())
    }

    /// Flush and stop every exporter. The exporters block while they send,
    /// so this runs on Tokio's blocking pool, for what is left of the
    /// deadline, which is at least [`OtelPluginConfig::flush_timeout`]. A
    /// failed or unfinished flush is returned, so `serve_until` fails.
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            let otel = self.otel.clone();
            let stopped = tokio::task::spawn_blocking(move || otel.shutdown());
            match tokio::time::timeout(ctx.remaining(), stopped).await {
                Ok(Ok(Ok(()))) => Ok(()),
                Ok(Ok(Err(error))) => Err(PluginError::new(format!(
                    "OpenTelemetry exporters did not shut down cleanly: {error}"
                ))),
                Ok(Err(_)) => Err(PluginError::new("OpenTelemetry shutdown panicked")),
                Err(_) => Err(PluginError::new(
                    "OpenTelemetry shutdown did not finish before the deadline",
                )),
            }
        })
    }
}
