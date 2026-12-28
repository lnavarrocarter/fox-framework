//! Compile-time plugins: reusable bundles of routes, middleware, health
//! checks, a telemetry hook and typed services, with an ordered start and
//! shutdown.
//!
//! A plugin is an ordinary Rust value that implements [`Plugin`]. It is
//! trusted exactly like any other dependency: it runs in the same process
//! with the same rights, and nothing restricts what its code may do. There
//! is no runtime loading, manifest, permission list or sandbox.
//!
//! The lifecycle has four steps, each explicit:
//!
//! 1. **Configure:** the plugin's own constructor, with a typed config and a
//!    `validate()`. Fox never passes plugins a config map or the environment.
//! 2. **Register:** [`App::plugin`](crate::App::plugin) checks the plugin's
//!    name, version, start timeout and dependencies, then calls
//!    [`Plugin::register`] at once with a [`PluginRegistrar`]. Dependencies
//!    must already be registered, so registration order is always a valid
//!    dependency order.
//! 3. **Start:** [`App::bind`](crate::App::bind) (after the listener is bound)
//!    or [`Dispatcher::start`](crate::Dispatcher::start) runs
//!    [`Plugin::start`] in registration order, one at a time, each within
//!    [`Plugin::start_timeout`]. If one fails, times out or panics, the
//!    plugins already started are shut down in reverse order and the error is
//!    returned.
//! 4. **Shutdown:** after [`Server::serve_until`](crate::Server::serve_until)
//!    has drained connections, or on
//!    [`Dispatcher::shutdown`](crate::Dispatcher::shutdown),
//!    [`Plugin::shutdown`] runs in reverse order within what is left of
//!    [`ServerConfig::shutdown_timeout`](crate::ServerConfig::shutdown_timeout),
//!    but never with less than the plugin's [`Plugin::shutdown_floor`]. A
//!    shutdown that fails, times out or panics is reported once every
//!    plugin has been called.
//!
//! [`App::plugins`](crate::App::plugins) (also on `Server` and `Dispatcher`)
//! returns a serializable [`PluginSnapshot`] of every plugin, its state and
//! what it registered, without config values.
//!
//! A connection or pool cannot exist during `register`, which does no I/O:
//! provide an empty [`Started<T>`], set it in `start`, and read it in
//! handlers with `request.service::<Started<T>>()?.get()?`.
//!
//! ```
//! use fox_framework::plugins::{Plugin, PluginError, PluginRegistrar};
//! use fox_framework::{FoxFactory, Method, ServerConfig, text};
//! use std::sync::Arc;
//!
//! struct Greeter {
//!     greeting: String,
//! }
//!
//! struct GreeterPlugin {
//!     greeting: String,
//! }
//!
//! impl Plugin for GreeterPlugin {
//!     fn name(&self) -> &'static str {
//!         "greeter"
//!     }
//!
//!     fn version(&self) -> &'static str {
//!         "1.0.0"
//!     }
//!
//!     fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
//!         app.provide(Arc::new(Greeter { greeting: self.greeting.clone() }))?
//!             .route(Method::GET, "/hello", |request| async move {
//!                 let greeter = request.service::<Greeter>()?;
//!                 Ok(text(greeter.greeting.clone()))
//!             })?;
//!         Ok(())
//!     }
//! }
//!
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .plugin(GreeterPlugin { greeting: "hello".into() })?;
//! let snapshot = app.plugins();
//! assert_eq!(snapshot.plugins[0].name, "greeter");
//! assert_eq!(snapshot.plugins[0].registered.routes[0].path, "/hello");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::{App, ConfigError, HttpError, Method, Request, Response, RouteError};
use serde::{Deserialize, Serialize};
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// Boxed future returned by [`Plugin::start`] and [`Plugin::shutdown`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default value of [`Plugin::start_timeout`].
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest [`Plugin::shutdown_floor`] accepted: 60 seconds.
pub const MAX_SHUTDOWN_FLOOR: Duration = Duration::from_secs(60);

/// Maximum length of a plugin name in bytes.
pub const MAX_NAME_BYTES: usize = 48;

/// Maximum length of a plugin version in bytes.
pub const MAX_VERSION_BYTES: usize = 64;

/// A reusable unit of routes, middleware, health checks, telemetry and
/// services, with optional async start and shutdown work.
///
/// Configuration belongs in the plugin's constructor, validated before it is
/// handed to [`App::plugin`](crate::App::plugin). See the
/// [module documentation](self) for the lifecycle.
pub trait Plugin: Send + Sync + 'static {
    /// Unique, stable id: 1 to 48 bytes of lowercase ASCII letters, digits
    /// and `-`.
    fn name(&self) -> &'static str;

    /// The plugin's version, reported in [`PluginInfo::version`]: 1 to 64
    /// printable ASCII characters without spaces. Plugin crates usually
    /// return `env!("CARGO_PKG_VERSION")`, which is read at compile time.
    fn version(&self) -> &'static str;

    /// Plugins that must be registered (and are therefore started) before
    /// this one. Each must already have been passed to
    /// [`App::plugin`](crate::App::plugin).
    fn depends_on(&self) -> &'static [&'static str] {
        &[]
    }

    /// Deadline for [`Plugin::start`]. Must be positive. Defaults to
    /// [`DEFAULT_START_TIMEOUT`] (30 seconds).
    fn start_timeout(&self) -> Duration {
        DEFAULT_START_TIMEOUT
    }

    /// Build time, synchronous: add routes, middleware, health checks, a
    /// telemetry hook and shared services. Do no I/O here.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError>;

    /// After the server is bound (or [`Dispatcher::start`](crate::Dispatcher::start)),
    /// before the first request: connect, warm caches, spawn background
    /// tasks on [`StartContext::runtime`]. Defaults to doing nothing.
    fn start<'a>(&'a self, _ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async { Ok(()) })
    }

    /// The least time [`Plugin::shutdown`] is given, even when the shared
    /// deadline is nearer or has already passed (long in-flight requests can
    /// use it all). For work that must not be skipped, such as a final
    /// telemetry flush. At most [`MAX_SHUTDOWN_FLOOR`]; default zero. The
    /// whole shutdown can then end after its deadline by at most the sum of
    /// the floors.
    fn shutdown_floor(&self) -> Duration {
        Duration::ZERO
    }

    /// During graceful shutdown, in reverse start order, before
    /// [`ShutdownContext::deadline`]. A shutdown still running at the deadline
    /// is cancelled. Only called if [`Plugin::start`] succeeded. An error,
    /// like a timeout or a panic, marks the plugin `Failed` and is reported in
    /// [`PluginErrorKind::ShutdownIncomplete`] after the other plugins have
    /// been shut down. Defaults to doing nothing.
    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async { Ok(()) })
    }
}

/// What a plugin may change while it registers: its own routes, middleware,
/// health checks, telemetry hook and services. It cannot see or change the
/// server config, other plugins' contributions or the template engine.
pub struct PluginRegistrar<'a> {
    app: &'a mut App,
    plugin: &'static str,
    registered: &'a mut Registered,
}

impl PluginRegistrar<'_> {
    /// Name of the plugin being registered.
    pub fn plugin(&self) -> &'static str {
        self.plugin
    }

    /// Add a route, exactly like [`App::route`](crate::App::route). A
    /// conflict with any existing route is a [`PluginErrorKind::Route`] error.
    pub fn route<F, Fut>(
        &mut self,
        method: Method,
        path: &str,
        handler: F,
    ) -> Result<&mut Self, PluginError>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        self.app
            .add_route(method.clone(), path, handler)
            .map_err(|error| PluginError::for_plugin(self.plugin, PluginErrorKind::Route(error)))?;
        if let Some(route) = self.app.routes.last_mut() {
            route.plugin = Some(self.plugin);
        }
        self.registered.routes.push(RouteInfo {
            method: method.as_str().to_owned(),
            path: path.to_owned(),
        });
        Ok(self)
    }

    /// Append a global middleware, exactly like
    /// [`App::middleware`](crate::App::middleware). It runs after every
    /// middleware added before this plugin was registered.
    pub fn middleware<F, Fut>(&mut self, middleware: F) -> &mut Self
    where
        F: Fn(Request, crate::Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        self.app.add_middleware(middleware);
        if let Some(info) = self.app.middleware_info.last_mut() {
            info.plugin = Some(self.plugin.to_owned());
        }
        self.registered.middleware += 1;
        self
    }

    /// Add a readiness check, exactly like
    /// [`App::health_check`](crate::App::health_check). An invalid or
    /// duplicate name is a [`PluginErrorKind::Config`] error.
    #[cfg(feature = "health")]
    pub fn health_check(
        &mut self,
        check: impl crate::health::HealthCheck,
    ) -> Result<&mut Self, PluginError> {
        let name = check.name().to_owned();
        self.app.add_health_check(check).map_err(|error| {
            PluginError::for_plugin(self.plugin, PluginErrorKind::Config(error))
        })?;
        self.registered.health_checks.push(name);
        Ok(self)
    }

    /// Install the request telemetry hook, like
    /// [`App::telemetry`](crate::App::telemetry). Only one plugin may do so;
    /// a second one gets [`PluginErrorKind::TelemetryConflict`].
    ///
    /// The application's own hook always wins, whatever the order: if the
    /// app called `App::telemetry` before this plugin was registered, the
    /// plugin's hook is not installed (and logged); if it calls it later, it
    /// replaces the plugin's. [`Registered::telemetry`] reports whether the
    /// plugin's hook is the installed one.
    pub fn telemetry(
        &mut self,
        telemetry: impl crate::telemetry::Telemetry,
    ) -> Result<&mut Self, PluginError> {
        if let Some(owner) = self.app.plugins.telemetry_owner {
            return Err(PluginError::for_plugin(
                self.plugin,
                PluginErrorKind::TelemetryConflict {
                    owner: owner.to_owned(),
                },
            ));
        }
        self.app.plugins.telemetry_owner = Some(self.plugin);
        if self.app.plugins.app_telemetry {
            tracing::info!(
                plugin = self.plugin,
                "the application installed a telemetry hook; keeping it instead of the plugin's"
            );
        } else {
            self.app.telemetry = Arc::new(telemetry);
            self.app.custom_telemetry = true;
            self.registered.telemetry = true;
        }
        Ok(self)
    }

    /// Share one value of type `T` with handlers ([`Request::service`]) and
    /// with every plugin's start ([`StartContext::service`]). One value per
    /// type: providing a type twice is a
    /// [`PluginErrorKind::DuplicateService`] error.
    pub fn provide<T: Send + Sync + 'static>(
        &mut self,
        service: Arc<T>,
    ) -> Result<&mut Self, PluginError> {
        let type_name = std::any::type_name::<T>();
        let services = Arc::make_mut(&mut self.app.plugins.services);
        if let Some(existing) = services.0.get(&TypeId::of::<T>()) {
            return Err(PluginError::for_plugin(
                self.plugin,
                PluginErrorKind::DuplicateService {
                    type_name,
                    owner: existing.owner.to_owned(),
                },
            ));
        }
        services.0.insert(
            TypeId::of::<T>(),
            ServiceEntry {
                value: service,
                type_name,
                owner: self.plugin,
            },
        );
        self.registered.services.push(type_name.to_owned());
        Ok(self)
    }
}

impl fmt::Debug for PluginRegistrar<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginRegistrar")
            .field("plugin", &self.plugin)
            .field("registered", &self.registered)
            .finish_non_exhaustive()
    }
}

/// What [`Plugin::start`] receives.
pub struct StartContext {
    plugin: &'static str,
    services: Arc<Services>,
    runtime: tokio::runtime::Handle,
    deadline: Instant,
}

impl StartContext {
    /// Name of the plugin being started.
    pub fn plugin(&self) -> &'static str {
        self.plugin
    }

    /// The service of type `T` provided by any plugin, or
    /// [`PluginErrorKind::MissingService`].
    pub fn service<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, PluginError> {
        self.services.get::<T>()
    }

    /// The Tokio runtime the app runs on, for spawning background tasks.
    /// The plugin owns those tasks and should stop them in
    /// [`Plugin::shutdown`].
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// When this plugin's start times out.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

impl fmt::Debug for StartContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartContext")
            .field("plugin", &self.plugin)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

/// What [`Plugin::shutdown`] receives.
#[derive(Debug)]
pub struct ShutdownContext {
    plugin: &'static str,
    deadline: Instant,
}

impl ShutdownContext {
    /// Name of the plugin being shut down.
    pub fn plugin(&self) -> &'static str {
        self.plugin
    }

    /// When every plugin's shutdown must have finished. It is shared: the
    /// server's drain and every plugin before this one used the same deadline.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Time left until [`ShutdownContext::deadline`], zero once it passed.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

/// A plugin configuration, lifecycle or service lookup failure.
///
/// [`PluginError::plugin`] names the plugin involved, when there is one, and
/// [`PluginError::kind`] says what went wrong. Plugins create their own
/// errors with [`PluginError::new`]; Fox fills in the plugin name.
#[derive(Debug)]
pub struct PluginError {
    plugin: Option<String>,
    kind: PluginErrorKind,
    /// For `ShutdownIncomplete`: the first error a plugin's shutdown returned.
    cause: Option<Arc<PluginError>>,
}

/// The cause of a [`PluginError`].
#[derive(Debug)]
#[non_exhaustive]
pub enum PluginErrorKind {
    /// The name is not 1 to 48 bytes of lowercase ASCII letters, digits and `-`.
    InvalidName,
    /// The version is not 1 to 64 printable ASCII characters without spaces.
    InvalidVersion {
        /// The rejected version.
        version: String,
    },
    /// [`Plugin::start_timeout`] is zero or too large for the clock.
    InvalidStartTimeout {
        /// The rejected timeout.
        timeout: Duration,
    },
    /// [`Plugin::shutdown_floor`] is above [`MAX_SHUTDOWN_FLOOR`].
    InvalidShutdownFloor {
        /// The rejected floor.
        floor: Duration,
    },
    /// A plugin with the same name is already registered.
    DuplicatePlugin,
    /// A name in [`Plugin::depends_on`] is not registered yet. Dependencies
    /// must be registered first.
    UnknownDependency {
        /// The missing dependency.
        dependency: String,
    },
    /// The plugin depends on itself.
    DependencyCycle {
        /// The cycle, starting and ending with the same plugin.
        path: Vec<String>,
    },
    /// A route was invalid or conflicted with an existing route.
    Route(RouteError),
    /// A health check was invalid or its name was already taken.
    Config(ConfigError),
    /// Another plugin already installed the telemetry hook.
    TelemetryConflict {
        /// The plugin that installed it.
        owner: String,
    },
    /// A service of this type was already provided.
    DuplicateService {
        /// Rust type name of the service (for diagnostics only).
        type_name: &'static str,
        /// The plugin that provided it first.
        owner: String,
    },
    /// No plugin provided a service of this type.
    MissingService {
        /// Rust type name of the requested service (for diagnostics only).
        type_name: &'static str,
    },
    /// A [`Started`] value was read before its plugin's start set it.
    NotStarted {
        /// Rust type name of the value (for diagnostics only).
        type_name: &'static str,
    },
    /// Plugins were already started, or a start already failed. Start runs
    /// once per app.
    AlreadyStarted,
    /// [`Plugin::start`] did not finish within [`Plugin::start_timeout`].
    StartTimeout {
        /// The plugin's start timeout.
        timeout: Duration,
    },
    /// [`Plugin::start`] panicked, while building its future or polling it.
    StartPanicked,
    /// A shutdown was requested while plugins were starting: the plugin
    /// being started was cancelled and the others were shut down.
    StartCancelled,
    /// Some plugins did not finish [`Plugin::shutdown`] before the deadline,
    /// panicked in it or returned an error. Every other plugin was still shut
    /// down. The first returned error is the [`Error::source`].
    ShutdownIncomplete {
        /// The plugins whose shutdown timed out, panicked or failed, in shutdown order.
        plugins: Vec<String>,
    },
    /// An error reported by the plugin itself.
    Failed(Box<dyn Error + Send + Sync>),
}

impl PluginError {
    /// Wrap an error from the plugin's own code ([`PluginErrorKind::Failed`]).
    /// Fox adds the plugin name when it receives the error.
    pub fn new(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            plugin: None,
            kind: PluginErrorKind::Failed(error.into()),
            cause: None,
        }
    }

    /// The plugin involved, if the error concerns one.
    pub fn plugin(&self) -> Option<&str> {
        self.plugin.as_deref()
    }

    /// What went wrong.
    pub fn kind(&self) -> &PluginErrorKind {
        &self.kind
    }

    pub(crate) fn for_plugin(plugin: &str, kind: PluginErrorKind) -> Self {
        Self {
            plugin: Some(plugin.to_owned()),
            kind,
            cause: None,
        }
    }

    fn without_plugin(kind: PluginErrorKind) -> Self {
        Self {
            plugin: None,
            kind,
            cause: None,
        }
    }

    /// Name the plugin if the error does not name one yet.
    fn attributed(mut self, plugin: &str) -> Self {
        self.plugin.get_or_insert_with(|| plugin.to_owned());
        self
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(plugin) = &self.plugin {
            write!(f, "plugin `{plugin}`: ")?;
        }
        fmt::Display::fmt(&self.kind, f)?;
        if let Some(cause) = &self.cause {
            write!(f, "; first error: {cause}")?;
        }
        Ok(())
    }
}

impl fmt::Display for PluginErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => write!(
                f,
                "invalid name: use 1 to {MAX_NAME_BYTES} bytes of lowercase ASCII letters, digits and '-'"
            ),
            Self::InvalidVersion { version } => write!(
                f,
                "invalid version {version:?}: use 1 to {MAX_VERSION_BYTES} printable ASCII characters without spaces"
            ),
            Self::InvalidStartTimeout { timeout } => write!(
                f,
                "invalid start timeout {timeout:?}: it must be positive and fit the clock range"
            ),
            Self::InvalidShutdownFloor { floor } => write!(
                f,
                "invalid shutdown floor {floor:?}: it must be at most {MAX_SHUTDOWN_FLOOR:?}"
            ),
            Self::DuplicatePlugin => f.write_str("already registered; plugin names must be unique"),
            Self::UnknownDependency { dependency } => write!(
                f,
                "depends on `{dependency}`, which is not registered; register `{dependency}` first with App::plugin"
            ),
            Self::DependencyCycle { path } => {
                write!(f, "dependency cycle: {}", path.join(" -> "))
            }
            Self::Route(error) => write!(f, "route registration failed: {error}"),
            Self::Config(error) => write!(f, "health check registration failed: {error}"),
            Self::TelemetryConflict { owner } => write!(
                f,
                "the telemetry hook was already installed by plugin `{owner}`; only one plugin may install it"
            ),
            Self::DuplicateService { type_name, owner } => write!(
                f,
                "a service of type `{type_name}` was already provided by plugin `{owner}`; one value per type"
            ),
            Self::MissingService { type_name } => write!(
                f,
                "no service of type `{type_name}` was provided; a plugin must call PluginRegistrar::provide"
            ),
            Self::NotStarted { type_name } => write!(
                f,
                "the `{type_name}` value is not set yet: the plugin that provides it sets it in Plugin::start"
            ),
            Self::AlreadyStarted => f.write_str(
                "plugins were already started, or start already failed; start runs once",
            ),
            Self::StartTimeout { timeout } => write!(
                f,
                "start did not finish within {timeout:?}; plugins already started were shut down"
            ),
            Self::StartPanicked => {
                f.write_str("start panicked; plugins already started were shut down")
            }
            Self::StartCancelled => f.write_str(
                "shutdown was requested during start; plugins already started were shut down",
            ),
            Self::ShutdownIncomplete { plugins } => write!(
                f,
                "shutdown timed out, panicked or failed for: {}",
                plugins.join(", ")
            ),
            Self::Failed(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl Error for PluginError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            PluginErrorKind::Route(error) => Some(error),
            PluginErrorKind::Config(error) => Some(error),
            PluginErrorKind::Failed(error) => Some(error.as_ref()),
            PluginErrorKind::ShutdownIncomplete { .. } => {
                self.cause.as_deref().map(|cause| cause as _)
            }
            _ => None,
        }
    }
}

/// A plugin error inside a handler, such as a missing service, is an
/// internal error: logged, answered with a generic `500`.
impl From<PluginError> for HttpError {
    fn from(error: PluginError) -> Self {
        HttpError::internal(error.to_string())
    }
}

/// A value that a plugin opens in [`Plugin::start`], provided as a service
/// at registration.
///
/// `register` does no I/O, so a connection or pool cannot exist yet when the
/// plugin calls [`PluginRegistrar::provide`]. The plugin provides an empty
/// `Started<T>` instead, sets it once in `start`, and handlers read it like
/// any other service:
///
/// ```
/// use fox_framework::plugins::Started;
///
/// let pool: Started<String> = Started::new();
/// assert!(pool.get().is_err()); // before start: `NotStarted`
/// pool.set("connected".to_owned())?;
/// assert_eq!(pool.get()?, "connected");
/// assert!(pool.set("again".to_owned()).is_err()); // set once
/// # Ok::<(), fox_framework::plugins::PluginError>(())
/// ```
///
/// In a handler: `request.service::<Started<T>>()?.get()?`. Requests are
/// only served once every plugin is running, so a handler never sees an
/// unset value. The value stays set after shutdown; a closed client
/// reports its own error. `Debug` prints whether it is set, never the value.
pub struct Started<T> {
    value: OnceLock<T>,
}

impl<T> Started<T> {
    /// An unset value.
    pub const fn new() -> Self {
        Self {
            value: OnceLock::new(),
        }
    }

    /// Set the value, once. A second call fails with
    /// [`PluginErrorKind::AlreadyStarted`] and keeps the first value.
    pub fn set(&self, value: T) -> Result<(), PluginError> {
        self.value
            .set(value)
            .map_err(|_| PluginError::without_plugin(PluginErrorKind::AlreadyStarted))
    }

    /// The value, or [`PluginErrorKind::NotStarted`] before
    /// [`Started::set`].
    pub fn get(&self) -> Result<&T, PluginError> {
        self.value.get().ok_or_else(|| {
            PluginError::without_plugin(PluginErrorKind::NotStarted {
                type_name: std::any::type_name::<T>(),
            })
        })
    }

    /// Whether [`Started::set`] has been called.
    pub fn is_set(&self) -> bool {
        self.value.get().is_some()
    }
}

impl<T> Default for Started<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> fmt::Debug for Started<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Started")
            .field("type", &std::any::type_name::<T>())
            .field("set", &self.is_set())
            .finish()
    }
}

/// Where a plugin is in its lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum PluginState {
    /// Registered; not started yet (or never started because an earlier
    /// plugin failed).
    Registered,
    /// [`Plugin::start`] is running.
    Starting,
    /// Started successfully.
    Running,
    /// [`Plugin::shutdown`] is running.
    Stopping,
    /// Shut down, including after a rollback, or whose start was cancelled
    /// by a shutdown request.
    Stopped,
    /// Start failed, timed out or panicked, or shutdown failed, timed out or panicked.
    Failed,
}

/// Serializable description of every registered plugin, in registration
/// (and start) order. It contains names, versions, states, routes and type
/// names only: never config values or secrets.
///
/// The JSON shape is versioned by [`PluginSnapshot::format_version`] so tools
/// such as `fox inspect --json` can rely on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PluginSnapshot {
    /// Version of this JSON shape: [`PluginSnapshot::FORMAT_VERSION`].
    pub format_version: u32,
    /// Every plugin, in registration order.
    pub plugins: Vec<PluginInfo>,
}

impl PluginSnapshot {
    /// The current `format_version`. It changes only when a field is removed
    /// or changes meaning; new fields may be added within a version.
    pub const FORMAT_VERSION: u32 = 1;
}

/// One plugin in a [`PluginSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PluginInfo {
    /// [`Plugin::name`].
    pub name: String,
    /// [`Plugin::version`].
    pub version: String,
    /// [`Plugin::depends_on`], in declared order.
    pub depends_on: Vec<String>,
    /// Current lifecycle state.
    pub state: PluginState,
    /// [`Plugin::start_timeout`] in milliseconds.
    pub start_timeout_ms: u64,
    /// [`Plugin::shutdown_floor`] in milliseconds; omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shutdown_floor_ms: u64,
    /// What the plugin added while registering.
    pub registered: Registered,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// What a plugin added through its [`PluginRegistrar`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Registered {
    /// Routes, in registration order.
    pub routes: Vec<RouteInfo>,
    /// Number of middleware functions appended.
    pub middleware: usize,
    /// Names of the health checks added.
    pub health_checks: Vec<String>,
    /// Rust type names of the services provided. Diagnostic only: type
    /// names are not guaranteed stable across compiler versions.
    pub services: Vec<String>,
    /// Whether the plugin's telemetry hook is the installed one. It is
    /// `false` when the application installed its own with `App::telemetry`,
    /// before or after the plugin, because the application's hook wins.
    pub telemetry: bool,
}

/// A route added by a plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RouteInfo {
    /// HTTP method, such as `GET`.
    pub method: String,
    /// The registered pattern, such as `/users/:id`.
    pub path: String,
}

struct ServiceEntry {
    value: Arc<dyn Any + Send + Sync>,
    type_name: &'static str,
    owner: &'static str,
}

impl Clone for ServiceEntry {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            type_name: self.type_name,
            owner: self.owner,
        }
    }
}

/// Typed services, one value per type. Frozen once the app is built.
#[derive(Clone, Default)]
pub(crate) struct Services(HashMap<TypeId, ServiceEntry>);

impl Services {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, PluginError> {
        self.0
            .get(&TypeId::of::<T>())
            .and_then(|entry| entry.value.clone().downcast::<T>().ok())
            .ok_or_else(|| {
                PluginError::without_plugin(PluginErrorKind::MissingService {
                    type_name: std::any::type_name::<T>(),
                })
            })
    }
}

/// Request extension giving handlers access to the services.
#[derive(Clone)]
pub(crate) struct ServiceRegistry(pub(crate) Arc<Services>);

struct Entry {
    plugin: Box<dyn Plugin>,
    name: &'static str,
    start_timeout: Duration,
    shutdown_floor: Duration,
    registered: Registered,
    state: Mutex<PluginState>,
}

impl Entry {
    fn state(&self) -> PluginState {
        *self.state.lock().expect("plugin state poisoned")
    }

    fn set_state(&self, state: PluginState) {
        *self.state.lock().expect("plugin state poisoned") = state;
    }
}

// Lifecycle phases of the registry as a whole. Transitions:
//
//   IDLE --start--> STARTING --ok--> RUNNING --shutdown--> STOPPING --> STOPPED
//   IDLE --shutdown--> STOPPED            STARTING --failure/cancel--> STOPPED
//   STARTING or STOPPING --future dropped--> ABORTED --shutdown--> STOPPING
//
// STARTING and STOPPING are held by one future at a time, through a
// `PhaseGuard`; if that future is dropped the phase becomes ABORTED, so a
// later shutdown retries whatever is still running or half-stopped.
const IDLE: u8 = 0;
const STARTING: u8 = 1;
const RUNNING: u8 = 2;
const STOPPING: u8 = 3;
const STOPPED: u8 = 4;
const ABORTED: u8 = 5;

/// Deadlines for a bounded start ([`Dispatcher::start_until`](crate::Dispatcher::start_until)).
#[derive(Clone, Copy)]
pub(crate) struct StartLimits {
    /// Every plugin must have started by then.
    pub(crate) start: Instant,
    /// A rollback after a failed start must have finished by then.
    pub(crate) rollback: Instant,
}

/// The plugins of one app, their services and their lifecycle.
pub(crate) struct Registry {
    entries: Vec<Entry>,
    pub(crate) services: Arc<Services>,
    /// First plugin that called [`PluginRegistrar::telemetry`].
    telemetry_owner: Option<&'static str>,
    /// Whether the application called `App::telemetry`; its hook always wins.
    pub(crate) app_telemetry: bool,
    phase: watch::Sender<u8>,
    /// Earliest deadline any shutdown asked for. A start in progress stops
    /// early, and every plugin shutdown (including a rollback) ends by it.
    shutdown_request: watch::Sender<Option<Instant>>,
    /// Plugins whose shutdown timed out, panicked or failed.
    incomplete: Mutex<Vec<&'static str>>,
    /// The first error a plugin's shutdown returned.
    shutdown_error: Mutex<Option<Arc<PluginError>>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            services: Arc::default(),
            telemetry_owner: None,
            app_telemetry: false,
            phase: watch::channel(IDLE).0,
            shutdown_request: watch::channel(None).0,
            incomplete: Mutex::default(),
            shutdown_error: Mutex::default(),
        }
    }
}

/// Owns a `STARTING` or `STOPPING` phase. Dropped without [`PhaseGuard::finish`]
/// (its future was cancelled), it moves the registry to `ABORTED`: a plugin
/// whose start was interrupted is `Failed`, and plugins left `Stopping` are
/// retried by the next shutdown.
struct PhaseGuard<'a> {
    registry: &'a Registry,
    finished: bool,
}

impl PhaseGuard<'_> {
    fn finish(mut self, phase: u8) {
        self.finished = true;
        self.registry.phase.send_replace(phase);
    }
}

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        for entry in &self.registry.entries {
            if entry.state() == PluginState::Starting {
                entry.set_state(PluginState::Failed);
            }
        }
        self.registry.phase.send_replace(ABORTED);
        tracing::error!(
            "a plugin start or shutdown was cancelled before it finished; requests are refused and the next shutdown stops what still runs"
        );
    }
}

enum StartOutcome {
    Done(Result<Result<Result<(), PluginError>, ()>, tokio::time::error::Elapsed>),
    ShutdownRequested,
}

impl Registry {
    fn check(&self, plugin: &dyn Plugin) -> Result<(), PluginError> {
        let name = plugin.name();
        let error = |kind| Err(PluginError::for_plugin(name, kind));
        if !valid_name(name) {
            return error(PluginErrorKind::InvalidName);
        }
        let version = plugin.version();
        if version.is_empty()
            || version.len() > MAX_VERSION_BYTES
            || !version.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return error(PluginErrorKind::InvalidVersion {
                version: version.to_owned(),
            });
        }
        let timeout = plugin.start_timeout();
        if timeout.is_zero() || Instant::now().checked_add(timeout).is_none() {
            return error(PluginErrorKind::InvalidStartTimeout { timeout });
        }
        let floor = plugin.shutdown_floor();
        if floor > MAX_SHUTDOWN_FLOOR {
            return error(PluginErrorKind::InvalidShutdownFloor { floor });
        }
        if self.entries.iter().any(|entry| entry.name == name) {
            return error(PluginErrorKind::DuplicatePlugin);
        }
        for dependency in plugin.depends_on() {
            if *dependency == name {
                return error(PluginErrorKind::DependencyCycle {
                    path: vec![name.to_owned(), name.to_owned()],
                });
            }
            if !self.entries.iter().any(|entry| entry.name == *dependency) {
                return error(PluginErrorKind::UnknownDependency {
                    dependency: (*dependency).to_owned(),
                });
            }
        }
        Ok(())
    }

    fn phase(&self) -> u8 {
        *self.phase.borrow()
    }

    /// Move from `from` to `to` atomically; false if the phase was not `from`.
    fn transition(&self, from: u8, to: u8) -> bool {
        self.phase.send_if_modified(|phase| {
            if *phase == from {
                *phase = to;
                true
            } else {
                false
            }
        })
    }

    pub(crate) fn has_plugins(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Whether some plugin may still be running or half-stopped.
    pub(crate) fn needs_shutdown(&self) -> bool {
        matches!(self.phase(), STARTING | RUNNING | STOPPING | ABORTED)
    }

    /// Whether requests may be dispatched: no plugins, or all running.
    pub(crate) fn ready(&self) -> bool {
        self.entries.is_empty() || self.phase() == RUNNING
    }

    /// The hook a plugin may install, unless the application installed one.
    pub(crate) fn telemetry_installed_by(&self, plugin: &str) -> bool {
        !self.app_telemetry && self.telemetry_owner == Some(plugin)
    }

    pub(crate) fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot {
            format_version: PluginSnapshot::FORMAT_VERSION,
            plugins: self
                .entries
                .iter()
                .map(|entry| {
                    let mut registered = entry.registered.clone();
                    registered.telemetry = self.telemetry_installed_by(entry.name);
                    PluginInfo {
                        name: entry.name.to_owned(),
                        version: entry.plugin.version().to_owned(),
                        depends_on: entry
                            .plugin
                            .depends_on()
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                        state: entry.state(),
                        start_timeout_ms: u64::try_from(entry.start_timeout.as_millis())
                            .unwrap_or(u64::MAX),
                        shutdown_floor_ms: u64::try_from(entry.shutdown_floor.as_millis())
                            .unwrap_or(u64::MAX),
                        registered,
                    }
                })
                .collect(),
        }
    }

    /// Record a shutdown deadline; the earliest one wins.
    fn request_shutdown(&self, deadline: Instant) {
        self.shutdown_request.send_modify(|requested| {
            *requested = Some(requested.map_or(deadline, |earlier| earlier.min(deadline)));
        });
    }

    /// Start every plugin in order, each before its own start timeout and
    /// before `limits.start`, if given. On failure, shut down those already
    /// started in reverse, before `limits.rollback` (or `rollback_timeout`
    /// from the failure), and return the error. A shutdown requested
    /// meanwhile cancels the plugin being started and rolls back the others.
    pub(crate) async fn start(
        &self,
        rollback_timeout: Duration,
        limits: Option<StartLimits>,
    ) -> Result<(), PluginError> {
        if !self.transition(IDLE, STARTING) {
            return Err(PluginError::without_plugin(PluginErrorKind::AlreadyStarted));
        }
        let guard = PhaseGuard {
            registry: self,
            finished: false,
        };
        let rollback_deadline = || {
            limits.map_or_else(
                || Instant::now() + rollback_timeout,
                |limits| limits.rollback,
            )
        };
        let mut requested = self.shutdown_request.subscribe();
        let runtime = tokio::runtime::Handle::current();
        for (index, entry) in self.entries.iter().enumerate() {
            if requested.borrow().is_some() {
                return self.cancel_start(index, rollback_deadline(), guard).await;
            }
            entry.set_state(PluginState::Starting);
            let begun = Instant::now();
            let mut deadline = begun + entry.start_timeout;
            if let Some(limits) = limits {
                deadline = deadline.min(limits.start);
            }
            let context = StartContext {
                plugin: entry.name,
                services: self.services.clone(),
                runtime: runtime.clone(),
                deadline,
            };
            // The call itself is inside the polled future, so a panic while
            // building the plugin's future is caught too.
            let start = async { entry.plugin.start(&context).await };
            let started = tokio::select! {
                biased;
                _ = requested.wait_for(Option::is_some) => StartOutcome::ShutdownRequested,
                started = tokio::time::timeout_at(
                    tokio::time::Instant::from_std(deadline),
                    crate::server::CatchPanic(Box::pin(start)),
                ) => StartOutcome::Done(started),
            };
            let error = match started {
                StartOutcome::ShutdownRequested => {
                    entry.set_state(PluginState::Stopped);
                    return self.cancel_start(index, rollback_deadline(), guard).await;
                }
                StartOutcome::Done(Ok(Ok(Ok(())))) => {
                    entry.set_state(PluginState::Running);
                    tracing::info!(plugin = entry.name, "plugin started");
                    continue;
                }
                StartOutcome::Done(Ok(Ok(Err(error)))) => error.attributed(entry.name),
                StartOutcome::Done(Ok(Err(()))) => {
                    PluginError::for_plugin(entry.name, PluginErrorKind::StartPanicked)
                }
                StartOutcome::Done(Err(_)) => PluginError::for_plugin(
                    entry.name,
                    PluginErrorKind::StartTimeout {
                        timeout: deadline.saturating_duration_since(begun),
                    },
                ),
            };
            entry.set_state(PluginState::Failed);
            tracing::error!(plugin = entry.name, %error, "plugin start failed; rolling back");
            self.stop(&self.entries[..index], rollback_deadline()).await;
            guard.finish(STOPPED);
            return Err(error);
        }
        guard.finish(RUNNING);
        Ok(())
    }

    async fn cancel_start(
        &self,
        started: usize,
        deadline: Instant,
        guard: PhaseGuard<'_>,
    ) -> Result<(), PluginError> {
        tracing::info!("shutdown requested while plugins were starting; rolling back");
        self.stop(&self.entries[..started], deadline).await;
        guard.finish(STOPPED);
        Err(PluginError::without_plugin(PluginErrorKind::StartCancelled))
    }

    /// Shut down every running plugin in reverse order before `deadline`,
    /// and return by then, plus the shutdown floors of the plugins still to
    /// stop.
    ///
    /// While plugins are starting, the start is asked to stop and roll back,
    /// and this waits for it. Before any start, the registry is closed so a
    /// later start fails. While another shutdown runs, it is asked to finish
    /// by this deadline too. Returns `Ok` only when no plugin is left running
    /// or stopping and every shutdown finished cleanly.
    pub(crate) async fn shutdown(&self, deadline: Instant) -> Result<(), PluginError> {
        self.request_shutdown(deadline);
        let mut phase = self.phase.subscribe();
        loop {
            let current = *phase.borrow_and_update();
            match current {
                IDLE => {
                    if self.transition(IDLE, STOPPED) {
                        return Ok(());
                    }
                }
                RUNNING | ABORTED => {
                    if self.transition(current, STOPPING) {
                        let guard = PhaseGuard {
                            registry: self,
                            finished: false,
                        };
                        self.stop(&self.entries, deadline).await;
                        guard.finish(STOPPED);
                        return self.outcome();
                    }
                }
                STARTING | STOPPING => {
                    // The start or shutdown in progress may run past `deadline`
                    // by the floors of the plugins it has yet to stop.
                    let until = deadline.max(Instant::now()) + self.pending_floors();
                    let changed = tokio::time::timeout_at(
                        tokio::time::Instant::from_std(until),
                        phase.wait_for(|phase| *phase != current),
                    )
                    .await;
                    if changed.is_err() {
                        return self.outcome();
                    }
                }
                _ => return self.outcome(),
            }
        }
    }

    /// The sum of the shutdown floors of the plugins not stopped yet.
    fn pending_floors(&self) -> Duration {
        self.entries
            .iter()
            .filter(|entry| {
                matches!(
                    entry.state(),
                    PluginState::Starting | PluginState::Running | PluginState::Stopping
                )
            })
            .map(|entry| entry.shutdown_floor)
            .sum()
    }

    /// `Ok` if no plugin runs or is between states and every shutdown so far
    /// finished cleanly; otherwise the plugins concerned.
    fn outcome(&self) -> Result<(), PluginError> {
        let mut plugins: Vec<String> = self
            .entries
            .iter()
            .filter(|entry| {
                matches!(
                    entry.state(),
                    PluginState::Starting | PluginState::Running | PluginState::Stopping
                )
            })
            .map(|entry| entry.name.to_owned())
            .collect();
        for name in self
            .incomplete
            .lock()
            .expect("plugin shutdown poisoned")
            .iter()
        {
            if !plugins.iter().any(|plugin| plugin == name) {
                plugins.push((*name).to_owned());
            }
        }
        if plugins.is_empty() {
            Ok(())
        } else {
            let mut error =
                PluginError::without_plugin(PluginErrorKind::ShutdownIncomplete { plugins });
            // Cloned, not taken: every caller (a second or concurrent
            // shutdown, `serve_until`) gets the same cause.
            error.cause = self
                .shutdown_error
                .lock()
                .expect("plugin shutdown poisoned")
                .clone();
            Err(error)
        }
    }

    /// Shut down the given entries in reverse order: those `Running`, and
    /// those left `Stopping` by a cancelled shutdown (retried). Each must end
    /// by the earlier of `deadline` and any requested shutdown deadline,
    /// including one requested while this runs. Every entry is called, even
    /// after the deadline (it is then polled once and cancelled). Plugins
    /// that time out or panic end `Failed` and are recorded as incomplete.
    async fn stop(&self, entries: &[Entry], deadline: Instant) {
        let mut requested = self.shutdown_request.subscribe();
        for entry in entries.iter().rev() {
            if !matches!(entry.state(), PluginState::Running | PluginState::Stopping) {
                continue;
            }
            entry.set_state(PluginState::Stopping);
            // The plugin's floor holds even past the shared deadline.
            let floor = Instant::now() + entry.shutdown_floor;
            let effective = |requested: Option<Instant>| {
                requested
                    .map_or(deadline, |requested| requested.min(deadline))
                    .max(floor)
            };
            let context = ShutdownContext {
                plugin: entry.name,
                deadline: effective(*requested.borrow_and_update()),
            };
            // Called inside the polled future, so a panic while building the
            // plugin's future is caught too.
            let mut shutdown = crate::server::CatchPanic(Box::pin(async {
                entry.plugin.shutdown(&context).await
            }));
            let stopped = loop {
                let until = effective(*requested.borrow_and_update());
                tokio::select! {
                    biased;
                    stopped = &mut shutdown => break Some(stopped),
                    () = tokio::time::sleep_until(tokio::time::Instant::from_std(until)) => break None,
                    _ = requested.changed() => {}
                }
            };
            let failure = match stopped {
                Some(Ok(Ok(()))) => {
                    entry.set_state(PluginState::Stopped);
                    tracing::info!(plugin = entry.name, "plugin stopped");
                    continue;
                }
                Some(Ok(Err(error))) => {
                    let error = error.attributed(entry.name);
                    tracing::warn!(plugin = entry.name, %error, "plugin shutdown failed");
                    self.shutdown_error
                        .lock()
                        .expect("plugin shutdown poisoned")
                        .get_or_insert_with(|| Arc::new(error));
                    None
                }
                Some(Err(())) => Some("plugin shutdown panicked"),
                None => Some("plugin shutdown exceeded the deadline"),
            };
            entry.set_state(PluginState::Failed);
            if let Some(failure) = failure {
                tracing::warn!(plugin = entry.name, failure);
            }
            let mut incomplete = self.incomplete.lock().expect("plugin shutdown poisoned");
            if !incomplete.contains(&entry.name) {
                incomplete.push(entry.name);
            }
        }
    }
}

/// Shuts plugins down if the app is dropped while they may still run: a
/// `Server` dropped before `serve_until` finished, a cancelled `serve_until`,
/// or a cancelled `App::bind` during start. The shutdown is bounded by
/// `shutdown_timeout` and spawned on the current Tokio runtime.
pub(crate) struct ShutdownGuard(pub(crate) Arc<App>);

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        let app = &self.0;
        if !app.plugins.needs_shutdown() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                "server dropped outside a Tokio runtime while plugins run; they were not shut down"
            );
            return;
        };
        tracing::warn!(
            "server dropped before its plugins were shut down; shutting them down in the background"
        );
        let app = app.clone();
        runtime.spawn(async move {
            let deadline = Instant::now() + app.config.shutdown_timeout;
            if let Err(error) = app.plugins.shutdown(deadline).await {
                tracing::warn!(%error, "background plugin shutdown incomplete");
            }
        });
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

impl App {
    /// Register a plugin: check its name, version, start timeout and
    /// dependencies, then call [`Plugin::register`].
    ///
    /// Fails with [`PluginErrorKind::InvalidName`],
    /// [`PluginErrorKind::InvalidVersion`],
    /// [`PluginErrorKind::InvalidStartTimeout`],
    /// [`PluginErrorKind::DuplicatePlugin`],
    /// [`PluginErrorKind::UnknownDependency`] (dependencies must be registered
    /// first), [`PluginErrorKind::DependencyCycle`] or any error returned by
    /// `register`. The plugin is started later, by [`App::bind`] or
    /// [`Dispatcher::start`](crate::Dispatcher::start).
    pub fn plugin(mut self, plugin: impl Plugin) -> Result<Self, PluginError> {
        self.plugins.check(&plugin)?;
        let name = plugin.name();
        let mut registered = Registered::default();
        let mut registrar = PluginRegistrar {
            app: &mut self,
            plugin: name,
            registered: &mut registered,
        };
        plugin
            .register(&mut registrar)
            .map_err(|error| error.attributed(name))?;
        let start_timeout = plugin.start_timeout();
        let shutdown_floor = plugin.shutdown_floor();
        self.plugins.entries.push(Entry {
            plugin: Box::new(plugin),
            name,
            start_timeout,
            shutdown_floor,
            registered,
            state: Mutex::new(PluginState::Registered),
        });
        Ok(self)
    }

    /// Describe every registered plugin. See [`PluginSnapshot`].
    pub fn plugins(&self) -> PluginSnapshot {
        self.plugins.snapshot()
    }
}

impl crate::Server {
    /// Describe every plugin and its current state. See [`PluginSnapshot`].
    pub fn plugins(&self) -> PluginSnapshot {
        self.app.plugins.snapshot()
    }
}

impl crate::Dispatcher {
    /// Start the plugins, like [`App::bind`] does for the server. Required
    /// before [`Dispatcher::dispatch`](crate::Dispatcher::dispatch) when the
    /// app has plugins: until then (and after
    /// [`Dispatcher::shutdown`](crate::Dispatcher::shutdown)) every request is
    /// answered with `503`.
    ///
    /// On failure the plugins already started are shut down in reverse order
    /// within `shutdown_timeout`, and the app stays unavailable. Start runs
    /// once: a second call fails with [`PluginErrorKind::AlreadyStarted`].
    pub async fn start(&self) -> Result<(), PluginError> {
        self.app
            .plugins
            .start(self.app.config.shutdown_timeout, None)
            .await
    }

    /// Like [`Dispatcher::start`](crate::Dispatcher::start), with explicit
    /// deadlines, for transports that bound initialization, such as Lambda's
    /// init phase. Every plugin must have started by `deadline`; a plugin
    /// still starting then fails with [`PluginErrorKind::StartTimeout`]
    /// (reporting the time it was given). After any failure, the rollback of
    /// the plugins already started ends by `rollback_deadline`, so the whole
    /// call returns by the later of the two deadlines.
    pub async fn start_until(
        &self,
        deadline: Instant,
        rollback_deadline: Instant,
    ) -> Result<(), PluginError> {
        let limits = crate::plugins::StartLimits {
            start: deadline,
            rollback: rollback_deadline,
        };
        self.app
            .plugins
            .start(self.app.config.shutdown_timeout, Some(limits))
            .await
    }

    /// Shut the plugins down in reverse order within
    /// [`ServerConfig::shutdown_timeout`](crate::ServerConfig::shutdown_timeout)
    /// from now. Later requests get `503`.
    ///
    /// While [`Dispatcher::start`](crate::Dispatcher::start) is still running, the plugin being started
    /// is cancelled and the others are rolled back before the deadline (that
    /// start then fails with [`PluginErrorKind::StartCancelled`]). Called
    /// before any start, it closes the app: a later start fails with
    /// [`PluginErrorKind::AlreadyStarted`]. Returns `Ok` only when no plugin
    /// is left running. It returns by its deadline (plus the
    /// [`Plugin::shutdown_floor`]s of plugins still to stop): a plugin still
    /// stopping then is reported in [`PluginErrorKind::ShutdownIncomplete`].
    pub async fn shutdown(&self) -> Result<(), PluginError> {
        self.shutdown_until(Instant::now() + self.app.config.shutdown_timeout)
            .await
    }

    /// Like [`Dispatcher::shutdown`](crate::Dispatcher::shutdown), with an
    /// explicit deadline, for transports that allow less time than
    /// `shutdown_timeout` (Lambda gives a few hundred milliseconds after
    /// `SIGTERM`). It returns by `deadline` (plus the floors of plugins
    /// still to stop), also when a start or another shutdown is in progress:
    /// both are asked to finish by then.
    pub async fn shutdown_until(&self, deadline: Instant) -> Result<(), PluginError> {
        self.app.plugins.shutdown(deadline).await
    }

    /// Whether the app has any plugins, so a transport can tell if
    /// [`Dispatcher::start`](crate::Dispatcher::start) has work to do.
    pub fn has_plugins(&self) -> bool {
        self.app.plugins.has_plugins()
    }

    /// Describe every plugin and its current state. See [`PluginSnapshot`].
    pub fn plugins(&self) -> PluginSnapshot {
        self.app.plugins.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn names_are_short_lowercase_ids() {
        assert!(valid_name("redis"));
        assert!(valid_name("fox-otel-2"));
        assert!(valid_name(&"a".repeat(48)));
        for name in ["", "Redis", "my_plugin", "a b", "é", &"a".repeat(49)] {
            assert!(!valid_name(name), "{name:?}");
        }
    }
}
