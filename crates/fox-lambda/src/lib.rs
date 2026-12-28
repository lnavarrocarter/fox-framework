//! Run a Fox [`App`] on AWS Lambda without changing its handlers.
//!
//! The function answers HTTP events from API Gateway REST APIs, HTTP APIs
//! (payload 1.0 and 2.0) and Lambda Function URLs. Each event becomes an
//! ordinary Fox request and goes through the same pipeline as on Fox's own
//! server ([`Dispatcher`]): routes, middleware, health endpoints, telemetry,
//! body limit and request deadline. The app is built once per execution
//! environment, so cold starts pay for it once.
//!
//! ```no_run
//! use fox_framework::{FoxFactory, Method, ServerConfig, text};
//! use fox_lambda::{FoxLambda, LambdaConfig};
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     // Below the function timeout, so slow handlers get a 408 response.
//!     let config = ServerConfig {
//!         request_timeout: Duration::from_secs(25),
//!         ..ServerConfig::default()
//!     };
//!     let app = FoxFactory::create(config)?
//!         .route(Method::GET, "/hello", |_| async { Ok(text("hello")) })?;
//!     FoxLambda::new(app, LambdaConfig::default())?.run().await?;
//!     Ok(())
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fox_framework::{App, Bytes, Dispatcher, plugins::PluginError};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Largest response payload Lambda accepts for a synchronous invocation.
pub const LAMBDA_RESPONSE_LIMIT: usize = 6 * 1024 * 1024;

/// Characters escaped in a path that is already percent-encoded.
const PATH: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}')
    .add(b'\\')
    .add(b'^')
    .add(b'[')
    .add(b']');

/// Characters escaped when a decoded path is put back into a URI: `%` too,
/// so a decoded `%41` stays three characters instead of becoming `A`.
const DECODED_PATH: &AsciiSet = &PATH.add(b'%');

/// Characters escaped in a query key or value rebuilt from a REST API event.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Hop-by-hop headers that have no meaning in a Lambda response.
const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// How events are turned into Fox requests and responses into Lambda payloads.
#[derive(Clone, Debug)]
pub struct LambdaConfig {
    /// Remove the API Gateway stage from the path when the event carries it.
    ///
    /// HTTP APIs called on their `execute-api` domain keep a named stage in
    /// the path (`/prod/users`). REST APIs already leave it out, custom domain
    /// mappings never include it, and `$default` stages and Function URLs have
    /// none: those paths are routed as they are. Defaults to `true`, so routes
    /// are written without the stage.
    pub strip_stage: bool,
    /// Prefix removed from every path before routing, such as a custom domain's
    /// base path mapping (`/api`). Must start with `/` and not end with one.
    /// A request outside the prefix is routed unchanged (and usually gets 404).
    pub base_path: Option<String>,
    /// Largest serialized response returned to Lambda, at most
    /// [`LAMBDA_RESPONSE_LIMIT`]. A larger one becomes a 500 response.
    pub max_response_bytes: usize,
    /// Time kept before the invocation deadline to finish and send the
    /// response. The request ends at the deadline minus this margin (or at
    /// `request_timeout`, if sooner): a slower handler gets 408, and a
    /// buffered SSE response returns the events sent so far. Defaults to one
    /// second; at most 60 seconds.
    pub deadline_margin: Duration,
    /// Time [`FoxLambda::run`] gives the app's plugins to start, in total,
    /// during Lambda's init phase (each plugin is also bounded by its own
    /// `Plugin::start_timeout`). If a start fails, rolling back the plugins
    /// already started may take up to [`LambdaConfig::shutdown_timeout`]
    /// more, so init takes at most `start_timeout + shutdown_timeout`.
    /// Defaults to 8 seconds (8.3 s in total with the default shutdown
    /// timeout, under Lambda's 10-second init limit); between 1 ms and
    /// 15 minutes.
    pub start_timeout: Duration,
    /// Time the app's plugins get to shut down after Lambda sends `SIGTERM`.
    /// Lambda allows the whole shutdown phase at most 2 seconds (500 ms when
    /// only internal extensions are registered). Defaults to 300 ms; between
    /// 1 ms and 2 seconds.
    pub shutdown_timeout: Duration,
}

impl Default for LambdaConfig {
    fn default() -> Self {
        Self {
            strip_stage: true,
            base_path: None,
            max_response_bytes: LAMBDA_RESPONSE_LIMIT,
            deadline_margin: Duration::from_secs(1),
            start_timeout: Duration::from_secs(8),
            shutdown_timeout: Duration::from_millis(300),
        }
    }
}

impl LambdaConfig {
    /// Check the settings; [`FoxLambda::new`] calls it.
    pub fn validate(&self) -> Result<(), LambdaError> {
        if self.max_response_bytes == 0 || self.max_response_bytes > LAMBDA_RESPONSE_LIMIT {
            return Err(LambdaError::Config(
                "max_response_bytes must be between 1 and 6 MiB",
            ));
        }
        if self.deadline_margin > Duration::from_secs(60) {
            return Err(LambdaError::Config(
                "deadline_margin must be at most 60 seconds",
            ));
        }
        if self.start_timeout < Duration::from_millis(1)
            || self.start_timeout > Duration::from_secs(15 * 60)
        {
            return Err(LambdaError::Config(
                "start_timeout must be between 1 ms and 15 minutes",
            ));
        }
        if self.shutdown_timeout < Duration::from_millis(1)
            || self.shutdown_timeout > Duration::from_secs(2)
        {
            return Err(LambdaError::Config(
                "shutdown_timeout must be between 1 ms and 2 seconds",
            ));
        }
        if let Some(base) = &self.base_path {
            let valid = base.len() > 1
                && base.len() <= 256
                && base.starts_with('/')
                && !base.ends_with('/')
                && !base.contains("//")
                && base
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'%'));
            if !valid {
                return Err(LambdaError::Config(
                    "base_path must look like /segment[/segment], without ?, # or %",
                ));
            }
        }
        Ok(())
    }
}

/// Errors from building or running the Lambda adapter.
#[derive(Debug)]
#[non_exhaustive]
pub enum LambdaError {
    /// [`LambdaConfig`] is out of range.
    Config(&'static str),
    /// The event is not an API Gateway or Function URL HTTP event (for
    /// example an ALB, SQS or scheduled event). Lambda records it as a
    /// function error.
    UnsupportedEvent,
    /// The Lambda runtime client failed.
    Runtime(String),
    /// A plugin failed to start (or to shut down). [`FoxLambda::run`]
    /// returns it before polling for events, so the init phase fails.
    Plugin(PluginError),
    /// The plugins' [`Plugin::shutdown_floor`](fox_framework::plugins::Plugin::shutdown_floor)s
    /// add up to [`LambdaConfig::shutdown_timeout`] or more, leaving no
    /// shared shutdown time. [`FoxLambda::new`] refuses the app.
    ShutdownFloor {
        /// The plugin whose floor crossed the limit.
        plugin: String,
        /// The sum of the floors up to and including that plugin's.
        floors: Duration,
        /// [`LambdaConfig::shutdown_timeout`].
        shutdown_timeout: Duration,
    },
}

impl fmt::Display for LambdaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "invalid Lambda configuration: {message}"),
            Self::UnsupportedEvent => {
                f.write_str("not an API Gateway (REST or HTTP API) or Function URL event")
            }
            Self::Runtime(message) => write!(f, "Lambda runtime error: {message}"),
            Self::Plugin(error) => write!(f, "plugin lifecycle failed: {error}"),
            Self::ShutdownFloor {
                plugin,
                floors,
                shutdown_timeout,
            } => write!(
                f,
                "plugin `{plugin}` asks for a shutdown floor that brings the floors to {floors:?}, \
                 not under LambdaConfig::shutdown_timeout ({shutdown_timeout:?}); lower its floor \
                 (for OtelPlugin, OtelPluginConfig::flush_timeout, with a shorter export timeout)"
            ),
        }
    }
}

impl std::error::Error for LambdaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plugin(error) => Some(error),
            _ => None,
        }
    }
}

impl From<LambdaError> for lambda_runtime::Diagnostic {
    fn from(error: LambdaError) -> Self {
        let error_type = match error {
            LambdaError::Config(_) | LambdaError::ShutdownFloor { .. } => "Fox.Config",
            LambdaError::UnsupportedEvent => "Fox.UnsupportedEvent",
            LambdaError::Runtime(_) => "Fox.Runtime",
            LambdaError::Plugin(_) => "Fox.Plugin",
        };
        Self {
            error_type: error_type.into(),
            error_message: error.to_string(),
        }
    }
}

/// The kind of HTTP event, as recorded on the `fox.lambda` span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// API Gateway REST API, payload format 1.0.
    RestApi,
    /// API Gateway HTTP API, payload format 2.0.
    HttpApi,
    /// API Gateway HTTP API, payload format 1.0: REST-like fields, but the
    /// path keeps a named stage like payload 2.0.
    HttpApiV1,
    /// Lambda Function URL (payload format 2.0).
    FunctionUrl,
}

impl EventKind {
    /// Short label: `rest_api`, `http_api`, `http_api_v1` or `function_url`.
    pub fn label(self) -> &'static str {
        match self {
            Self::RestApi => "rest_api",
            Self::HttpApi => "http_api",
            Self::HttpApiV1 => "http_api_v1",
            Self::FunctionUrl => "function_url",
        }
    }

    /// Detect the kind of an event, or `None` when it is not an HTTP event
    /// this crate serves.
    pub fn detect(event: &Value) -> Option<Self> {
        let context = event.get("requestContext")?;
        if event.get("version").and_then(Value::as_str) == Some("2.0")
            && context.get("http").is_some()
        {
            let url = context
                .get("domainName")
                .and_then(Value::as_str)
                .is_some_and(|domain| domain.contains(".lambda-url."));
            return Some(if url {
                Self::FunctionUrl
            } else {
                Self::HttpApi
            });
        }
        if event.get("httpMethod").is_some() && context.get("elb").is_none() {
            // HTTP APIs mark payload 1.0 with a version; REST APIs send none.
            let http_api = event.get("version").and_then(Value::as_str) == Some("1.0");
            return Some(if http_api {
                Self::HttpApiV1
            } else {
                Self::RestApi
            });
        }
        None
    }

    fn v2(self) -> bool {
        matches!(self, Self::HttpApi | Self::FunctionUrl)
    }
}

/// A Fox app ready to answer Lambda HTTP events.
#[derive(Clone, Debug)]
pub struct FoxLambda {
    dispatcher: Dispatcher,
    config: LambdaConfig,
    /// The sum of the plugins' shutdown floors, below `shutdown_timeout`.
    floors: Duration,
}

impl FoxLambda {
    /// Validate `config` and build the dispatcher once. Fails with
    /// [`LambdaError::ShutdownFloor`] unless the plugins' shutdown floors add
    /// up to less than [`LambdaConfig::shutdown_timeout`]. Shutdown and the
    /// init rollback then share `shutdown_timeout` minus that sum, so with
    /// the floors they still end within `shutdown_timeout`.
    pub fn new(app: App, config: LambdaConfig) -> Result<Self, LambdaError> {
        config.validate()?;
        let mut floors = Duration::ZERO;
        for plugin in app.plugins().plugins {
            floors += Duration::from_millis(plugin.shutdown_floor_ms);
            if floors >= config.shutdown_timeout {
                return Err(LambdaError::ShutdownFloor {
                    plugin: plugin.name,
                    floors,
                    shutdown_timeout: config.shutdown_timeout,
                });
            }
        }
        Ok(Self {
            dispatcher: app.into_dispatcher(),
            config,
            floors,
        })
    }

    /// Start the app's plugins in order, within
    /// [`LambdaConfig::start_timeout`] (plus up to
    /// [`LambdaConfig::shutdown_timeout`] to roll back after a failure). [`FoxLambda::run`] calls it before
    /// polling for events; call it yourself before [`FoxLambda::handle`] when
    /// you drive events another way. Until plugins have started, an app with
    /// plugins answers every request with 503. Does nothing (and succeeds)
    /// for an app without plugins; fails if called twice on one with plugins.
    pub async fn start(&self) -> Result<(), LambdaError> {
        if !self.dispatcher.has_plugins() {
            return Ok(());
        }
        let deadline = Instant::now() + self.config.start_timeout;
        self.dispatcher
            .start_until(deadline, deadline + self.shared_shutdown_time())
            .await
            .map_err(LambdaError::Plugin)
    }

    /// Shut the app's plugins down in reverse order within
    /// [`LambdaConfig::shutdown_timeout`]. [`FoxLambda::run`] calls it when
    /// Lambda sends `SIGTERM`. Does nothing if they are not running.
    pub async fn shutdown(&self) -> Result<(), LambdaError> {
        let deadline = Instant::now() + self.shared_shutdown_time();
        self.dispatcher
            .shutdown_until(deadline)
            .await
            .map_err(LambdaError::Plugin)
    }

    /// The shared part of a shutdown: plugins may run their floors past it,
    /// so it leaves their sum out and the whole shutdown (or rollback) ends
    /// within [`LambdaConfig::shutdown_timeout`].
    fn shared_shutdown_time(&self) -> Duration {
        self.config.shutdown_timeout - self.floors
    }

    /// Answer one event payload with the matching response payload, with no
    /// invocation deadline (only `request_timeout` applies).
    ///
    /// A malformed HTTP event (bad method, header or base64 body) gets a 400
    /// response; only events of another kind are errors.
    pub async fn handle(&self, event: Value) -> Result<Value, LambdaError> {
        self.handle_inner(event, None).await
    }

    /// Like [`FoxLambda::handle`] for an invocation that Lambda stops at
    /// `deadline`: the request ends [`LambdaConfig::deadline_margin`] before
    /// it, so the response is still sent. [`FoxLambda::run`] passes the
    /// deadline of each invocation.
    pub async fn handle_until(
        &self,
        event: Value,
        deadline: SystemTime,
    ) -> Result<Value, LambdaError> {
        let left = deadline
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO)
            .saturating_sub(self.config.deadline_margin);
        self.handle_inner(event, Instant::now().checked_add(left))
            .await
    }

    async fn handle_inner(
        &self,
        event: Value,
        deadline: Option<Instant>,
    ) -> Result<Value, LambdaError> {
        let kind = EventKind::detect(&event).ok_or(LambdaError::UnsupportedEvent)?;
        let span = tracing::info_span!(
            "fox.lambda",
            "faas.trigger" = "http",
            "fox.lambda.event" = kind.label(),
            "http.response.status_code" = tracing::field::Empty,
        );
        let response = match self.request(kind, &event) {
            Ok((request, peer)) => {
                let dispatch = async {
                    match deadline {
                        Some(deadline) => {
                            self.dispatcher
                                .dispatch_until(request, peer, deadline)
                                .await
                        }
                        None => self.dispatcher.dispatch(request, peer).await,
                    }
                };
                tracing::Instrument::instrument(dispatch, span.clone()).await
            }
            Err(message) => {
                tracing::debug!(parent: &span, reason = message, "malformed HTTP event");
                plain(StatusCode::BAD_REQUEST, message)
            }
        };
        span.record("http.response.status_code", response.status().as_u16());
        let payload = encode(kind, response).await;
        if serde_json::to_vec(&payload).map_or(usize::MAX, |bytes| bytes.len())
            > self.config.max_response_bytes
        {
            tracing::warn!(parent: &span, "response exceeds max_response_bytes");
            return Ok(encode(
                kind,
                plain(StatusCode::INTERNAL_SERVER_ERROR, "response too large"),
            )
            .await);
        }
        Ok(payload)
    }

    /// Start the app's plugins, then poll the Lambda runtime API for events
    /// until the environment stops.
    ///
    /// If a plugin fails to start, the error is logged and returned before
    /// any event is polled, so the init phase fails and Lambda reports it.
    /// With plugins, `run` also listens for `SIGTERM` (and `SIGINT`) with
    /// [`fox_framework::shutdown_signal`]: on the signal it shuts the plugins
    /// down within [`LambdaConfig::shutdown_timeout`] and returns `Ok`. Lambda
    /// only sends `SIGTERM` when at least one extension is registered (for
    /// example a telemetry layer); without one, the environment is frozen and
    /// killed without a signal, and plugin shutdown cannot run. Apps without
    /// plugins install no signal handler.
    ///
    /// The runtime client reads the variables Lambda sets
    /// (`AWS_LAMBDA_RUNTIME_API`, `AWS_LAMBDA_FUNCTION_NAME`, ...) and panics
    /// when they are missing, so call this only inside Lambda or an emulator.
    pub async fn run(self) -> Result<(), LambdaError> {
        if let Err(error) = self.start().await {
            tracing::error!(%error, "plugins failed to start; failing Lambda init");
            return Err(error);
        }
        let plugins = self.dispatcher.has_plugins().then(|| self.clone());
        let handler =
            lambda_runtime::service_fn(move |event: lambda_runtime::LambdaEvent<Value>| {
                let this = self.clone();
                let deadline = UNIX_EPOCH + Duration::from_millis(event.context.deadline);
                async move { this.handle_until(event.payload, deadline).await }
            });
        let events = async {
            lambda_runtime::run(handler)
                .await
                .map_err(|error| LambdaError::Runtime(error.to_string()))
        };
        let Some(this) = plugins else {
            return events.await;
        };
        tokio::select! {
            result = events => {
                // The runtime loop only ends on an error; stop plugins anyway.
                if let Err(error) = this.shutdown().await {
                    tracing::warn!(%error, "plugin shutdown incomplete");
                }
                result
            }
            () = fox_framework::shutdown_signal() => {
                tracing::info!("shutdown signal received; stopping plugins");
                this.shutdown().await
            }
        }
    }

    fn request(
        &self,
        kind: EventKind,
        event: &Value,
    ) -> Result<(http::Request<Bytes>, SocketAddr), &'static str> {
        let context = &event["requestContext"];
        // Payload 1.0 `path` is decoded, so every `%` in it is a literal one.
        // Payload 2.0 `rawPath` keeps the client's escapes; `encoded_path`
        // only escapes what is not valid in a URI.
        let (method, mut path, query, source) = if kind.v2() {
            let http = &context["http"];
            (
                text(http, "method"),
                text(event, "rawPath").unwrap_or("/"),
                text(event, "rawQueryString").unwrap_or("").to_owned(),
                text(http, "sourceIp"),
            )
        } else {
            (
                text(event, "httpMethod"),
                text(event, "path").unwrap_or("/"),
                rest_query(event)?,
                text(&context["identity"], "sourceIp"),
            )
        };
        if self.config.strip_stage
            && kind != EventKind::RestApi
            && let Some(stage) = carried_stage(context)
        {
            path = strip_prefix(path, stage);
        }
        let method = Method::from_bytes(method.ok_or("missing HTTP method")?.as_bytes())
            .map_err(|_| "invalid HTTP method")?;
        if let Some(base) = &self.config.base_path {
            path = strip_prefix(path, base.trim_start_matches('/'));
        }
        let mut uri = if kind.v2() {
            encoded_path(path)
        } else {
            utf8_percent_encode(path, DECODED_PATH).to_string()
        };
        if !uri.starts_with('/') {
            uri.insert(0, '/');
        }
        if !query.is_empty() {
            uri.push('?');
            uri.push_str(&query);
        }
        let mut request = http::Request::new(body(event)?);
        *request.method_mut() = method;
        *request.uri_mut() = uri.parse().map_err(|_| "invalid request path or query")?;
        *request.headers_mut() = headers(kind, event)?;
        let ip = source
            .and_then(|ip| ip.parse::<IpAddr>().ok())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        Ok((request, SocketAddr::new(ip, 0)))
    }
}

/// Build the app once and serve Lambda events with it; see [`FoxLambda::run`].
pub async fn run(app: App, config: LambdaConfig) -> Result<(), LambdaError> {
    FoxLambda::new(app, config)?.run().await
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `/prod/users` without `prod` is `/users`; `/prod` alone is `/`. Paths
/// that do not start with the whole segment are left alone.
fn strip_prefix<'a>(path: &'a str, segment: &str) -> &'a str {
    let Some(rest) = path
        .strip_prefix('/')
        .and_then(|rest| rest.strip_prefix(segment))
    else {
        return path;
    };
    if rest.is_empty() {
        "/"
    } else if rest.starts_with('/') {
        rest
    } else {
        path
    }
}

/// The stage the event's path starts with, if any: only HTTP APIs called on
/// their own `execute-api` domain with a named stage put it in the path.
/// Custom domains map to a stage without showing it, so a path like
/// `/prod/status` there is the app's own.
fn carried_stage(context: &Value) -> Option<&str> {
    let stage = text(context, "stage").filter(|stage| !stage.is_empty() && *stage != "$default")?;
    let domain = text(context, "domainName")?;
    domain.contains(".execute-api.").then_some(stage)
}

/// A payload 2.0 path as a URI path: valid `%XX` escapes are kept as sent,
/// and anything a URI cannot hold (spaces, non-ASCII, a stray `%`) is escaped.
fn encoded_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let escape = b == b'%'
            && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        if escape {
            out.push_str(&path[i..i + 3]);
            i += 3;
        } else if b == b'%' {
            out.push_str("%25");
            i += 1;
        } else {
            // One whole character, escaped by the PATH set if needed.
            let len = path[i..].chars().next().map_or(1, char::len_utf8);
            out.extend(utf8_percent_encode(&path[i..i + len], PATH));
            i += len;
        }
    }
    out
}

/// REST API events carry decoded query parameters; rebuild an encoded query,
/// keeping every value of repeated keys.
fn rest_query(event: &Value) -> Result<String, &'static str> {
    let mut pairs = Vec::new();
    if let Some(multi) = event
        .get("multiValueQueryStringParameters")
        .and_then(Value::as_object)
    {
        for (key, values) in multi {
            for value in values.as_array().ok_or("invalid query parameters")? {
                pairs.push((
                    key.as_str(),
                    value.as_str().ok_or("invalid query parameters")?,
                ));
            }
        }
    } else if let Some(single) = event
        .get("queryStringParameters")
        .and_then(Value::as_object)
    {
        for (key, value) in single {
            pairs.push((
                key.as_str(),
                value.as_str().ok_or("invalid query parameters")?,
            ));
        }
    }
    Ok(pairs
        .into_iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                utf8_percent_encode(key, QUERY),
                utf8_percent_encode(value, QUERY)
            )
        })
        .collect::<Vec<_>>()
        .join("&"))
}

fn headers(kind: EventKind, event: &Value) -> Result<HeaderMap, &'static str> {
    let mut map = HeaderMap::new();
    let mut add = |name: &str, value: &str| -> Result<(), &'static str> {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| "invalid header name")?;
        // Bytes, not `from_str`: like the native server, accept obs-text
        // (non-ASCII) values and reject only control characters.
        let value =
            HeaderValue::from_bytes(value.as_bytes()).map_err(|_| "invalid header value")?;
        map.append(name, value);
        Ok(())
    };
    let multi = (!kind.v2())
        .then(|| event.get("multiValueHeaders").and_then(Value::as_object))
        .flatten();
    if let Some(multi) = multi {
        for (name, values) in multi {
            for value in values.as_array().ok_or("invalid headers")? {
                add(name, value.as_str().ok_or("invalid headers")?)?;
            }
        }
    } else if let Some(single) = event.get("headers").and_then(Value::as_object) {
        for (name, value) in single {
            add(name, value.as_str().ok_or("invalid headers")?)?;
        }
    }
    // Payload 2.0 moves cookies out of the headers into their own list.
    if kind.v2()
        && let Some(cookies) = event.get("cookies").and_then(Value::as_array)
    {
        let cookies = cookies
            .iter()
            .map(|cookie| cookie.as_str().ok_or("invalid cookies"))
            .collect::<Result<Vec<_>, _>>()?;
        if !cookies.is_empty() {
            add("cookie", &cookies.join("; "))?;
        }
    }
    Ok(map)
}

fn body(event: &Value) -> Result<Bytes, &'static str> {
    let Some(body) = text(event, "body") else {
        return Ok(Bytes::new());
    };
    if event.get("isBase64Encoded").and_then(Value::as_bool) == Some(true) {
        STANDARD
            .decode(body)
            .map(Bytes::from)
            .map_err(|_| "invalid base64 body")
    } else {
        Ok(Bytes::copy_from_slice(body.as_bytes()))
    }
}

fn plain(status: StatusCode, message: &'static str) -> fox_framework::Response {
    let mut response = fox_framework::text(message);
    *response.status_mut() = status;
    response
}

/// Whether a body can travel as text: no content coding, a textual media type
/// (or none) and valid UTF-8. Everything else is base64 encoded.
fn textual(headers: &HeaderMap, body: &[u8]) -> bool {
    if headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|coding| !coding.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return false;
    }
    let textual_type = match headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        None => true,
        Some(value) => {
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            essence.starts_with("text/")
                || essence.ends_with("+json")
                || essence.ends_with("+xml")
                || matches!(
                    essence.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/javascript"
                        | "application/x-www-form-urlencoded"
                        | "application/graphql"
                        | "image/svg+xml"
                )
        }
    };
    textual_type && std::str::from_utf8(body).is_ok()
}

async fn encode(kind: EventKind, response: Response<Full<Bytes>>) -> Value {
    let (mut parts, body) = response.into_parts();
    let body = body
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    for name in HOP_BY_HOP {
        parts.headers.remove(name);
    }
    let binary = !textual(&parts.headers, &body);
    let body = if binary {
        STANDARD.encode(&body)
    } else {
        String::from_utf8_lossy(&body).into_owned()
    };
    let mut payload = Map::new();
    payload.insert("statusCode".into(), json!(parts.status.as_u16()));
    if kind.v2() {
        let mut headers = Map::new();
        let mut cookies = Vec::new();
        for name in parts.headers.keys() {
            let values = parts
                .headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
            if name == header::SET_COOKIE {
                cookies.extend(values);
            } else {
                headers.insert(
                    name.as_str().into(),
                    Value::String(values.collect::<Vec<_>>().join(", ")),
                );
            }
        }
        payload.insert("headers".into(), Value::Object(headers));
        payload.insert("cookies".into(), json!(cookies));
    } else {
        let mut headers = Map::new();
        for name in parts.headers.keys() {
            let values: Vec<Value> = parts
                .headers
                .get_all(name)
                .iter()
                .map(|value| Value::String(String::from_utf8_lossy(value.as_bytes()).into_owned()))
                .collect();
            headers.insert(name.as_str().into(), Value::Array(values));
        }
        payload.insert("multiValueHeaders".into(), Value::Object(headers));
    }
    payload.insert("body".into(), Value::String(body));
    payload.insert("isBase64Encoded".into(), Value::Bool(binary));
    Value::Object(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_and_base_path_prefixes_strip_whole_segments() {
        assert_eq!(strip_prefix("/prod/users", "prod"), "/users");
        assert_eq!(strip_prefix("/prod", "prod"), "/");
        assert_eq!(
            strip_prefix("/production/users", "prod"),
            "/production/users"
        );
        assert_eq!(strip_prefix("/users", "prod"), "/users");
        assert_eq!(strip_prefix("/api/v1/x", "api/v1"), "/x");
    }

    #[test]
    fn config_validation() {
        assert!(LambdaConfig::default().validate().is_ok());
        for bad in ["api", "/api/", "/", "/a//b", "/a?b", "/a%20"] {
            let config = LambdaConfig {
                base_path: Some(bad.into()),
                ..LambdaConfig::default()
            };
            assert!(config.validate().is_err(), "{bad}");
        }
        for size in [0, LAMBDA_RESPONSE_LIMIT + 1] {
            let config = LambdaConfig {
                max_response_bytes: size,
                ..LambdaConfig::default()
            };
            assert!(config.validate().is_err());
        }
        let ok = LambdaConfig {
            base_path: Some("/api/v1".into()),
            ..LambdaConfig::default()
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn text_detection() {
        let mut headers = HeaderMap::new();
        assert!(textual(&headers, b"plain"));
        assert!(!textual(&headers, &[0xff, 0xfe]));
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
        assert!(!textual(&headers, b"ascii"));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json; charset=utf-8"),
        );
        assert!(textual(&headers, b"{}"));
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(!textual(&headers, b"{}"));
    }
}
