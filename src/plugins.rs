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
//!    [`ServerConfig::shutdown_timeout`](crate::ServerConfig::shutdown_timeout).
//!
//! [`App::plugins`](crate::App::plugins) (also on `Server` and `Dispatcher`)
//! returns a serializable [`PluginSnapshot`] of every plugin, its state and
//! what it registered, without config values.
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
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

/// Boxed future returned by [`Plugin::start`] and [`Plugin::shutdown`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default value of [`Plugin::start_timeout`].
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(30);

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

    /// During graceful shutdown, in reverse start order, before
    /// [`ShutdownContext::deadline`]. A shutdown still running at the deadline
    /// is cancelled. Only called if [`Plugin::start`] succeeded. Defaults to
    /// doing nothing.
    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, ()> {
        Box::pin(async {})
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
    /// a second one gets [`PluginErrorKind::TelemetryConflict`]. A later
    /// call to `App::telemetry` by the application still replaces it.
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
        self.app.telemetry = Arc::new(telemetry);
        self.app.plugins.telemetry_owner = Some(self.plugin);
        self.registered.telemetry = true;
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
    /// Plugins were already started, or a start already failed. Start runs
    /// once per app.
    AlreadyStarted,
    /// [`Plugin::start`] did not finish within [`Plugin::start_timeout`].
    StartTimeout {
        /// The plugin's start timeout.
        timeout: Duration,
    },
    /// [`Plugin::start`] panicked.
    StartPanicked,
    /// Some plugins did not finish [`Plugin::shutdown`] before the deadline,
    /// or panicked in it. Every other plugin was still shut down.
    ShutdownIncomplete {
        /// The plugins whose shutdown timed out or panicked, in shutdown order.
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
        }
    }

    fn without_plugin(kind: PluginErrorKind) -> Self {
        Self { plugin: None, kind }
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
        fmt::Display::fmt(&self.kind, f)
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
            Self::ShutdownIncomplete { plugins } => write!(
                f,
                "shutdown timed out or panicked for: {}",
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
    /// Shut down, including after a rollback.
    Stopped,
    /// Start failed, timed out or panicked, or shutdown timed out or panicked.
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
    /// What the plugin added while registering.
    pub registered: Registered,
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
    /// Whether the plugin installed the telemetry hook.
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

const IDLE: u8 = 0;
const STARTING: u8 = 1;
const RUNNING: u8 = 2;
const STOPPING: u8 = 3;
const STOPPED: u8 = 4;

/// The plugins of one app, their services and their lifecycle.
#[derive(Default)]
pub(crate) struct Registry {
    entries: Vec<Entry>,
    pub(crate) services: Arc<Services>,
    telemetry_owner: Option<&'static str>,
    phase: AtomicU8,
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

    /// Whether requests may be dispatched: no plugins, or all running.
    pub(crate) fn ready(&self) -> bool {
        self.entries.is_empty() || self.phase.load(Ordering::Acquire) == RUNNING
    }

    pub(crate) fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot {
            format_version: PluginSnapshot::FORMAT_VERSION,
            plugins: self
                .entries
                .iter()
                .map(|entry| PluginInfo {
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
                    registered: entry.registered.clone(),
                })
                .collect(),
        }
    }

    /// Start every plugin in order. On failure, shut down those already
    /// started (in reverse, within `rollback_timeout`) and return the error.
    pub(crate) async fn start(&self, rollback_timeout: Duration) -> Result<(), PluginError> {
        if self
            .phase
            .compare_exchange(IDLE, STARTING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PluginError::without_plugin(PluginErrorKind::AlreadyStarted));
        }
        let runtime = tokio::runtime::Handle::current();
        for (index, entry) in self.entries.iter().enumerate() {
            entry.set_state(PluginState::Starting);
            let deadline = Instant::now() + entry.start_timeout;
            let context = StartContext {
                plugin: entry.name,
                services: self.services.clone(),
                runtime: runtime.clone(),
                deadline,
            };
            let started = tokio::time::timeout(
                entry.start_timeout,
                crate::server::CatchPanic(Box::pin(entry.plugin.start(&context))),
            )
            .await;
            let error = match started {
                Ok(Ok(Ok(()))) => {
                    entry.set_state(PluginState::Running);
                    tracing::info!(plugin = entry.name, "plugin started");
                    continue;
                }
                Ok(Ok(Err(error))) => error.attributed(entry.name),
                Ok(Err(())) => PluginError::for_plugin(entry.name, PluginErrorKind::StartPanicked),
                Err(_) => PluginError::for_plugin(
                    entry.name,
                    PluginErrorKind::StartTimeout {
                        timeout: entry.start_timeout,
                    },
                ),
            };
            entry.set_state(PluginState::Failed);
            tracing::error!(plugin = entry.name, %error, "plugin start failed; rolling back");
            let deadline = Instant::now() + rollback_timeout;
            let incomplete = stop(&self.entries[..index], deadline).await;
            if !incomplete.is_empty() {
                tracing::warn!(plugins = ?incomplete, "rollback shutdown incomplete");
            }
            self.phase.store(STOPPED, Ordering::Release);
            return Err(error);
        }
        self.phase.store(RUNNING, Ordering::Release);
        Ok(())
    }

    /// Shut down running plugins in reverse order before `deadline`. Does
    /// nothing unless the plugins are running.
    pub(crate) async fn shutdown(&self, deadline: Instant) -> Result<(), PluginError> {
        if self
            .phase
            .compare_exchange(RUNNING, STOPPING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let incomplete = stop(&self.entries, deadline).await;
        self.phase.store(STOPPED, Ordering::Release);
        if incomplete.is_empty() {
            Ok(())
        } else {
            Err(PluginError::without_plugin(
                PluginErrorKind::ShutdownIncomplete {
                    plugins: incomplete.into_iter().map(str::to_owned).collect(),
                },
            ))
        }
    }
}

/// Shut down the running entries in reverse order. Every one is called, even
/// after the deadline (it is then polled once and cancelled). Returns the
/// names of those that timed out or panicked.
async fn stop(entries: &[Entry], deadline: Instant) -> Vec<&'static str> {
    let mut incomplete = Vec::new();
    for entry in entries.iter().rev() {
        if entry.state() != PluginState::Running {
            continue;
        }
        entry.set_state(PluginState::Stopping);
        let context = ShutdownContext {
            plugin: entry.name,
            deadline,
        };
        let stopped = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            crate::server::CatchPanic(Box::pin(entry.plugin.shutdown(&context))),
        )
        .await;
        match stopped {
            Ok(Ok(())) => {
                entry.set_state(PluginState::Stopped);
                tracing::info!(plugin = entry.name, "plugin stopped");
            }
            Ok(Err(())) => {
                entry.set_state(PluginState::Failed);
                tracing::error!(plugin = entry.name, "plugin shutdown panicked");
                incomplete.push(entry.name);
            }
            Err(_) => {
                entry.set_state(PluginState::Failed);
                tracing::warn!(plugin = entry.name, "plugin shutdown exceeded the deadline");
                incomplete.push(entry.name);
            }
        }
    }
    incomplete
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
        self.plugins.entries.push(Entry {
            plugin: Box::new(plugin),
            name,
            start_timeout,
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
            .start(self.app.config.shutdown_timeout)
            .await
    }

    /// Shut the plugins down in reverse order within
    /// [`ServerConfig::shutdown_timeout`](crate::ServerConfig::shutdown_timeout)
    /// from now. Does nothing if they are not running. Later requests get `503`.
    pub async fn shutdown(&self) -> Result<(), PluginError> {
        self.app
            .plugins
            .shutdown(Instant::now() + self.app.config.shutdown_timeout)
            .await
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
