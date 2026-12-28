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

#[cfg(feature = "prometheus")]
use crate::invalid;
use crate::{Error, FoxOtel};
use fox_framework::plugins::{BoxFuture, Plugin, PluginError, PluginRegistrar, ShutdownContext};
use std::{fmt, sync::Arc, time::Duration};

/// The plugin's name, unique among an app's plugins.
pub const NAME: &str = "otel";

/// What the plugin adds besides the request hook. Nothing here reads the
/// environment.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct OtelPluginConfig {
    /// Serve Prometheus text metrics at this path, such as `/metrics`
    /// (feature `prometheus`; the builder must have
    /// [`Builder::prometheus`](crate::Builder::prometheus) on). Default none.
    #[cfg(feature = "prometheus")]
    pub prometheus_path: Option<String>,
}

impl OtelPluginConfig {
    /// Check the documented bounds against `otel`.
    fn validate(&self, _otel: &FoxOtel) -> Result<(), Error> {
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
/// example), and runs [`FoxOtel::shutdown`] off the runtime threads within
/// the shutdown deadline.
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
    /// so this runs on Tokio's blocking pool; past the deadline the plugin
    /// stops waiting (the export itself is bounded by the builder's
    /// `timeout`).
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let otel = self.otel.clone();
            let stopped = tokio::task::spawn_blocking(move || otel.shutdown());
            match tokio::time::timeout(ctx.remaining(), stopped).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => {
                    tracing::warn!(%error, "OpenTelemetry exporters did not shut down cleanly");
                }
                Ok(Err(_)) => tracing::warn!("OpenTelemetry shutdown panicked"),
                Err(_) => {
                    tracing::warn!("OpenTelemetry shutdown did not finish before the deadline");
                }
            }
        })
    }
}
