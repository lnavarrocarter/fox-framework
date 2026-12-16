//! A side-effect-free description of a built [`App`]: what `fox inspect`
//! prints.
//!
//! [`App::describe`] returns an [`AppDescription`]: routes, middleware,
//! plugins, health checks, the OpenAPI document's path, the telemetry setup,
//! the enabled `fox-framework` features and the *schema* of the server
//! configuration. It never binds, starts plugins, runs health checks,
//! connects anything or reads the environment, and it never contains
//! configuration values: the config section is the same static schema for
//! every app.
//!
//! The JSON shape is versioned by [`AppDescription::format_version`] and
//! published as a JSON Schema in `docs/contracts/app-description-v1.schema.json`.
//! New fields may be added within a version; removing a field or changing
//! its meaning bumps the version.
//!
//! An application opts in to `fox inspect` by calling [`maybe_describe`] in
//! `main` after building the app and before binding it:
//!
//! ```no_run
//! use fox_framework::{FoxFactory, Method, ServerConfig, text};
//!
//! # #[tokio::main] async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let app = FoxFactory::create(ServerConfig::default())?
//!     .route(Method::GET, "/", |_| async { Ok(text("hi")) })?;
//! if fox_framework::inspect::maybe_describe(&app)? {
//!     return Ok(()); // `fox inspect` asked for the description; it was printed.
//! }
//! let server = app.bind().await?;
//! # Ok(()) }
//! ```

use crate::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{ffi::OsStr, io, time::Duration};

/// The only command-line argument that makes [`maybe_describe`] print the
/// description. `fox inspect` passes it to the application binary.
pub const DESCRIBE_FLAG: &str = "--fox-describe";

/// The `fox-framework` cargo features this module knows, in sorted order.
const FEATURES: [(&str, bool); 9] = [
    ("ai", cfg!(feature = "ai")),
    ("auth", cfg!(feature = "auth")),
    ("health", cfg!(feature = "health")),
    ("models", cfg!(feature = "models")),
    ("plugins", cfg!(feature = "plugins")),
    ("resilience", cfg!(feature = "resilience")),
    ("server", cfg!(feature = "server")),
    ("site", cfg!(feature = "site")),
    ("streaming", cfg!(feature = "streaming")),
];

/// The structure of an application, as data. See the [module docs](self).
///
/// Lists are deterministic: routes are sorted by path then method (routing
/// does not depend on registration order), health checks by name, features
/// alphabetically; middleware and plugins keep registration order, which is
/// their execution and start order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AppDescription {
    /// Version of this JSON shape: [`AppDescription::FORMAT_VERSION`].
    pub format_version: u32,
    /// The `fox-framework` version the app was built with.
    pub fox_version: String,
    /// Enabled cargo features of `fox-framework`, sorted.
    pub features: Vec<String>,
    /// Every route, sorted by path, then method.
    pub routes: Vec<RouteDescription>,
    /// Global middleware in execution order.
    pub middleware: Vec<MiddlewareDescription>,
    /// The plugin snapshot of [`App::plugins`], unchanged. Without the
    /// `plugins` feature it is always `{"format_version": 1, "plugins": []}`.
    pub plugins: PluginSnapshot,
    /// Health checks and endpoints.
    pub health: HealthDescription,
    /// Where the OpenAPI document is served, if it was mounted with
    /// [`JsonApi::mount_with_openapi`](crate::api::JsonApi::mount_with_openapi).
    pub openapi: Option<OpenApiDescription>,
    /// Which request telemetry is installed.
    pub telemetry: TelemetryDescription,
    /// Schema of the configuration types: names, types, defaults and limits,
    /// never the values the app was built with.
    pub config: Vec<ConfigSchema>,
}

impl AppDescription {
    /// The current `format_version`.
    pub const FORMAT_VERSION: u32 = 1;

    /// The description as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("an AppDescription always serializes")
    }
}

/// One route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RouteDescription {
    /// HTTP method, such as `GET`.
    pub method: String,
    /// The registered pattern, such as `/hello/:name`.
    pub path: String,
    /// The OpenAPI operation id for `JsonApi` routes, or a `fox.` name for
    /// routes Fox mounts itself (`fox.health.liveness`,
    /// `fox.health.readiness`, `fox.openapi`). `null` for other routes.
    pub name: Option<String>,
    /// Whether the route is an operation of a mounted
    /// [`JsonApi`](crate::api::JsonApi), and so described by its OpenAPI
    /// document.
    pub openapi: bool,
    /// The plugin that registered the route, or `null`.
    pub plugin: Option<String>,
}

/// One global middleware.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MiddlewareDescription {
    /// The Rust type name of the middleware function, such as
    /// `fox_framework::middleware::security_headers`; closures read like
    /// `my_app::main::{{closure}}`. Type names are diagnostic: they are
    /// stable for a given compiler, not across compiler versions.
    pub name: String,
    /// The plugin that added the middleware, or `null`.
    pub plugin: Option<String>,
}

/// Registered health checks and mounted endpoints.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HealthDescription {
    /// Paths of the liveness and readiness endpoints, if mounted.
    pub endpoints: Option<HealthEndpoints>,
    /// Every readiness check, sorted by name. Checks are never run.
    pub checks: Vec<HealthCheckDescription>,
}

/// Paths mounted by [`App::health_endpoints`](crate::App::health_endpoints).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HealthEndpoints {
    /// Liveness path, such as `/healthz`.
    pub liveness_path: String,
    /// Readiness path, such as `/readyz`.
    pub readiness_path: String,
}

/// One readiness check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HealthCheckDescription {
    /// The check's name.
    pub name: String,
    /// Whether a failure makes the app unready.
    pub required: bool,
    /// The check's own deadline, in milliseconds.
    pub timeout_ms: u64,
    /// The plugin that added the check, or `null`.
    pub plugin: Option<String>,
}

/// The served OpenAPI document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpenApiDescription {
    /// The `GET` path that serves the OpenAPI 3.1 document.
    pub path: String,
}

/// The installed request telemetry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TelemetryDescription {
    /// Whether `App::telemetry` or a plugin replaced the default
    /// conventions hook.
    pub custom_hook: bool,
    /// Whether transport observability (`App::observability`) is enabled.
    pub observability: bool,
}

/// The schema of one configuration type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfigSchema {
    /// The Rust type, such as `ServerConfig`.
    pub name: String,
    /// Its fields, in declaration order.
    pub fields: Vec<ConfigField>,
}

/// One configuration field: never its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfigField {
    /// Field name.
    pub name: String,
    /// `socket_address`, `integer`, `duration` or `path`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Unit of `default`, `min` and `max`: `bytes` or `ms`, or `null`.
    pub unit: Option<String>,
    /// Fox's default (from `Default`), not the app's value.
    pub default: Value,
    /// Inclusive minimum, when it is a fixed number.
    pub min: Option<u64>,
    /// Inclusive maximum, when it is a fixed, platform-independent number.
    pub max: Option<u64>,
    /// The validation rule in words, including limits `min`/`max` cannot
    /// express.
    pub rule: String,
}

/// The plugin snapshot. With the `plugins` feature this is
/// [`plugins::PluginSnapshot`](crate::plugins::PluginSnapshot).
#[cfg(feature = "plugins")]
pub use crate::plugins::PluginSnapshot;

/// Stand-in for `plugins::PluginSnapshot` when the `plugins` feature is off,
/// with the same JSON shape: always `format_version` 1 and no plugins.
#[cfg(not(feature = "plugins"))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PluginSnapshot {
    /// Always 1.
    pub format_version: u32,
    /// Always empty.
    pub plugins: Vec<Value>,
}

impl App {
    /// Describe this app's structure. Pure: it does not bind, start plugins,
    /// run health checks, call handlers, connect anything or read the
    /// environment, and the result contains no configuration values. See
    /// [`crate::inspect`].
    ///
    /// ```
    /// use fox_framework::{FoxFactory, Method, ServerConfig, text};
    ///
    /// let app = FoxFactory::create(ServerConfig::default())?
    ///     .route(Method::GET, "/hello/:name", |_| async { Ok(text("hi")) })?;
    /// let description = app.describe();
    /// assert_eq!(description.format_version, 1);
    /// assert_eq!(description.routes[0].path, "/hello/:name");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn describe(&self) -> AppDescription {
        #[cfg(feature = "plugins")]
        let plugins = self.plugins();
        #[cfg(not(feature = "plugins"))]
        let plugins = PluginSnapshot {
            format_version: 1,
            plugins: Vec::new(),
        };
        let mut routes: Vec<_> = self
            .routes
            .iter()
            .map(|route| RouteDescription {
                method: route.method().as_str().to_owned(),
                path: route.path().to_owned(),
                name: route.name.clone(),
                openapi: route.openapi,
                plugin: route.plugin.map(str::to_owned),
            })
            .collect();
        routes.sort_by(|left, right| (&left.path, &left.method).cmp(&(&right.path, &right.method)));
        AppDescription {
            format_version: AppDescription::FORMAT_VERSION,
            fox_version: env!("CARGO_PKG_VERSION").to_owned(),
            features: FEATURES
                .iter()
                .filter(|(_, enabled)| *enabled)
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            routes,
            middleware: self.middleware_info.clone(),
            health: self.describe_health(&plugins),
            plugins,
            openapi: self
                .openapi_path
                .clone()
                .map(|path| OpenApiDescription { path }),
            telemetry: TelemetryDescription {
                custom_hook: self.custom_telemetry,
                observability: self.observability.is_some(),
            },
            config: config_schema(),
        }
    }

    #[cfg(feature = "health")]
    fn describe_health(&self, plugins: &PluginSnapshot) -> HealthDescription {
        let Some(state) = &self.health else {
            return HealthDescription::default();
        };
        let (checks, endpoints) = state.describe();
        #[cfg(feature = "plugins")]
        let owner = |name: &str| {
            plugins
                .plugins
                .iter()
                .find(|plugin| plugin.registered.health_checks.iter().any(|n| n == name))
                .map(|plugin| plugin.name.clone())
        };
        #[cfg(not(feature = "plugins"))]
        let owner = |_: &str| {
            let _ = plugins;
            None
        };
        let mut checks: Vec<_> = checks
            .into_iter()
            .map(|(name, required, timeout)| HealthCheckDescription {
                plugin: owner(&name),
                name,
                required,
                timeout_ms: millis(timeout),
            })
            .collect();
        checks.sort_by(|left, right| left.name.cmp(&right.name));
        HealthDescription {
            endpoints: endpoints.map(|(liveness_path, readiness_path)| HealthEndpoints {
                liveness_path,
                readiness_path,
            }),
            checks,
        }
    }

    #[cfg(not(feature = "health"))]
    fn describe_health(&self, _: &PluginSnapshot) -> HealthDescription {
        HealthDescription::default()
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn field(
    name: &str,
    kind: &str,
    unit: Option<&str>,
    default: Value,
    (min, max): (Option<u64>, Option<u64>),
    rule: &str,
) -> ConfigField {
    ConfigField {
        name: name.to_owned(),
        kind: kind.to_owned(),
        unit: unit.map(str::to_owned),
        default,
        min,
        max,
        rule: rule.to_owned(),
    }
}

/// The schema of Fox's configuration types available in this build:
/// `ServerConfig`, and `HealthConfig` with the `health` feature. Static: the
/// same for every app, so it can never carry an app's values.
pub fn config_schema() -> Vec<ConfigSchema> {
    let server = crate::ServerConfig::default();
    let duration = |value: Duration| Value::from(millis(value));
    let timeout_rule = "positive, and within the clock's range";
    #[allow(unused_mut)]
    let mut schemas = vec![ConfigSchema {
        name: "ServerConfig".into(),
        fields: vec![
            field(
                "listen_addr",
                "socket_address",
                None,
                Value::from(server.listen_addr.to_string()),
                (None, None),
                "an IP address and port; port 0 asks the OS for a free port",
            ),
            field(
                "max_body_bytes",
                "integer",
                Some("bytes"),
                Value::from(server.max_body_bytes),
                (Some(1), None),
                "between 1 and isize::MAX",
            ),
            field(
                "request_timeout",
                "duration",
                Some("ms"),
                duration(server.request_timeout),
                (None, None),
                timeout_rule,
            ),
            field(
                "write_timeout",
                "duration",
                Some("ms"),
                duration(server.write_timeout),
                (None, None),
                timeout_rule,
            ),
            field(
                "shutdown_timeout",
                "duration",
                Some("ms"),
                duration(server.shutdown_timeout),
                (None, None),
                timeout_rule,
            ),
            field(
                "max_connections",
                "integer",
                None,
                Value::from(server.max_connections),
                (Some(1), None),
                "between 1 and tokio's Semaphore::MAX_PERMITS",
            ),
        ],
    }];
    #[cfg(feature = "health")]
    {
        use crate::health::{HealthConfig, MAX_CACHE_TTL, MAX_SHUTDOWN_GRACE, MAX_TOTAL_TIMEOUT};
        let health = HealthConfig::default();
        schemas.push(ConfigSchema {
            name: "HealthConfig".into(),
            fields: vec![
                field(
                    "liveness_path",
                    "path",
                    None,
                    Value::from(health.liveness_path),
                    (None, None),
                    "a valid route that differs from readiness_path and conflicts with no other route",
                ),
                field(
                    "readiness_path",
                    "path",
                    None,
                    Value::from(health.readiness_path),
                    (None, None),
                    "a valid route that differs from liveness_path and conflicts with no other route",
                ),
                field(
                    "cache_ttl",
                    "duration",
                    Some("ms"),
                    duration(health.cache_ttl),
                    (Some(0), Some(millis(MAX_CACHE_TTL))),
                    "at most 60 s; 0 disables caching",
                ),
                field(
                    "total_timeout",
                    "duration",
                    Some("ms"),
                    duration(health.total_timeout),
                    (None, Some(millis(MAX_TOTAL_TIMEOUT))),
                    "positive and at most 60 s",
                ),
                field(
                    "shutdown_grace",
                    "duration",
                    Some("ms"),
                    duration(health.shutdown_grace),
                    (Some(0), Some(millis(MAX_SHUTDOWN_GRACE))),
                    "at most 300 s",
                ),
            ],
        });
    }
    schemas
}

/// If the process was started with [`DESCRIBE_FLAG`] as its only argument,
/// print `app.describe()` as one line of JSON to stdout and return
/// `Ok(true)`: `main` should then return without binding. Otherwise return
/// `Ok(false)` and print nothing.
///
/// It reads the process arguments, never environment variables. The flag
/// with other arguments is an `InvalidInput` error rather than a silent
/// server start. See [`maybe_describe_with`] to pass the arguments yourself.
pub fn maybe_describe(app: &App) -> io::Result<bool> {
    maybe_describe_with(std::env::args_os().skip(1), app, &mut io::stdout().lock())
}

/// [`maybe_describe`] with explicit arguments (without the program name)
/// and output.
pub fn maybe_describe_with<I, S>(args: I, app: &App, out: &mut impl io::Write) -> io::Result<bool>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<S> = args.into_iter().collect();
    let flagged = args
        .iter()
        .any(|arg| arg.as_ref() == OsStr::new(DESCRIBE_FLAG));
    if !flagged {
        return Ok(false);
    }
    if args.len() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{DESCRIBE_FLAG} must be the only argument"),
        ));
    }
    let json = serde_json::to_string(&app.describe()).map_err(io::Error::other)?;
    writeln!(out, "{json}")?;
    out.flush()?;
    Ok(true)
}
