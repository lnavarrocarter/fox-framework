//! Plugins: registration checks, start order, rollback, shutdown and the
//! inspectable snapshot, through the public API.

use fox_framework::plugins::{
    BoxFuture, Plugin, PluginError, PluginErrorKind, PluginRegistrar, PluginSnapshot, PluginState,
    ShutdownContext, StartContext,
};
use fox_framework::{App, Bytes, FoxFactory, Method, ServerConfig, text};
use http_body_util::BodyExt;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Log = Arc<Mutex<Vec<String>>>;

#[derive(Clone, Copy)]
enum Start {
    Ok,
    Fail,
    Hang,
    Panic,
}

/// A plugin that records its start and shutdown in a shared log.
struct Probe {
    name: &'static str,
    depends_on: &'static [&'static str],
    log: Log,
    start: Start,
    hang_on_shutdown: bool,
}

fn probe(name: &'static str, log: &Log) -> Probe {
    Probe {
        name,
        depends_on: &[],
        log: log.clone(),
        start: Start::Ok,
        hang_on_shutdown: false,
    }
}

impl Probe {
    fn after(mut self, depends_on: &'static [&'static str]) -> Self {
        self.depends_on = depends_on;
        self
    }

    fn start_with(mut self, start: Start) -> Self {
        self.start = start;
        self
    }
}

impl Plugin for Probe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn version(&self) -> &'static str {
        "0.1.0"
    }

    fn depends_on(&self) -> &'static [&'static str] {
        self.depends_on
    }

    fn start_timeout(&self) -> Duration {
        Duration::from_secs(1)
    }

    fn register(&self, _app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        Ok(())
    }

    fn start<'a>(&'a self, _ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("start {}", self.name));
            match self.start {
                Start::Ok => Ok(()),
                Start::Fail => Err(PluginError::new("connection refused")),
                Start::Hang => std::future::pending().await,
                Start::Panic => panic!("start panicked"),
            }
        })
    }

    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("stop {}", self.name));
            if self.hang_on_shutdown {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// A plugin whose registration is a closure.
struct Custom<F> {
    name: &'static str,
    version: &'static str,
    timeout: Duration,
    register: F,
}

fn custom<F>(name: &'static str, register: F) -> Custom<F>
where
    F: Fn(&mut PluginRegistrar<'_>) -> Result<(), PluginError> + Send + Sync + 'static,
{
    Custom {
        name,
        version: "1.2.3",
        timeout: Duration::from_secs(30),
        register,
    }
}

impl<F> Plugin for Custom<F>
where
    F: Fn(&mut PluginRegistrar<'_>) -> Result<(), PluginError> + Send + Sync + 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn version(&self) -> &'static str {
        self.version
    }

    fn start_timeout(&self) -> Duration {
        self.timeout
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        (self.register)(app)
    }
}

fn app() -> App {
    FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_secs(2),
        ..ServerConfig::default()
    })
    .unwrap()
}

fn log() -> Log {
    Arc::new(Mutex::new(Vec::new()))
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn states(snapshot: &PluginSnapshot) -> Vec<(&str, PluginState)> {
    snapshot
        .plugins
        .iter()
        .map(|plugin| (plugin.name.as_str(), plugin.state))
        .collect()
}

fn request(path: &str) -> http::Request<Bytes> {
    let mut request = http::Request::new(Bytes::new());
    *request.uri_mut() = path.parse().unwrap();
    request
}

fn peer() -> SocketAddr {
    "192.0.2.1:0".parse().unwrap()
}

fn registration_error(result: Result<App, PluginError>) -> PluginError {
    match result {
        Ok(_) => panic!("registration should fail"),
        Err(error) => error,
    }
}

// --- Registration errors ---------------------------------------------------

#[test]
fn rejects_invalid_names() {
    for name in ["", "Redis", "my_plugin", "a b"] {
        let error = registration_error(app().plugin(custom(name, |_| Ok(()))));
        assert!(
            matches!(error.kind(), PluginErrorKind::InvalidName),
            "{name:?}"
        );
        assert_eq!(error.plugin(), Some(name));
    }
    let long: &'static str = "a".repeat(49).leak();
    let error = registration_error(app().plugin(custom(long, |_| Ok(()))));
    assert!(matches!(error.kind(), PluginErrorKind::InvalidName));
    assert!(error.to_string().contains("1 to 48 bytes"), "{error}");
}

#[test]
fn rejects_invalid_versions_and_start_timeouts() {
    for version in ["", "1.0 beta"] {
        let mut plugin = custom("cache", |_| Ok(()));
        plugin.version = version;
        let error = registration_error(app().plugin(plugin));
        assert!(
            matches!(error.kind(), PluginErrorKind::InvalidVersion { version: v } if v == version),
            "{error}"
        );
    }
    for timeout in [Duration::ZERO, Duration::MAX] {
        let mut plugin = custom("cache", |_| Ok(()));
        plugin.timeout = timeout;
        let error = registration_error(app().plugin(plugin));
        assert!(
            matches!(error.kind(), PluginErrorKind::InvalidStartTimeout { timeout: t } if *t == timeout),
            "{error}"
        );
    }
}

#[test]
fn rejects_duplicate_names() {
    let log = log();
    let error = registration_error(
        app()
            .plugin(probe("cache", &log))
            .unwrap()
            .plugin(probe("cache", &log)),
    );
    assert!(matches!(error.kind(), PluginErrorKind::DuplicatePlugin));
    assert_eq!(
        error.to_string(),
        "plugin `cache`: already registered; plugin names must be unique"
    );
}

#[test]
fn rejects_dependencies_that_are_not_registered_first() {
    let log = log();
    // Never registered.
    let error = registration_error(app().plugin(probe("events", &log).after(&["redis"])));
    assert!(
        matches!(error.kind(), PluginErrorKind::UnknownDependency { dependency } if dependency == "redis")
    );
    assert_eq!(error.plugin(), Some("events"));
    assert_eq!(
        error.to_string(),
        "plugin `events`: depends on `redis`, which is not registered; register `redis` first with App::plugin"
    );
    // Registered, but after the dependent: also unknown at that point, so a
    // cycle between two plugins can never be built.
    let error = registration_error(
        app()
            .plugin(probe("a", &log).after(&["b"]))
            .and_then(|app| app.plugin(probe("b", &log).after(&["a"]))),
    );
    assert!(
        matches!(error.kind(), PluginErrorKind::UnknownDependency { dependency } if dependency == "b")
    );
}

#[test]
fn rejects_a_plugin_that_depends_on_itself() {
    let error = registration_error(app().plugin(probe("loop", &log()).after(&["loop"])));
    assert!(
        matches!(error.kind(), PluginErrorKind::DependencyCycle { path } if path == &["loop", "loop"])
    );
    assert_eq!(
        error.to_string(),
        "plugin `loop`: dependency cycle: loop -> loop"
    );
}

#[test]
fn route_conflicts_name_the_plugin() {
    let error = registration_error(
        app()
            .route(Method::GET, "/users/:id", |_| async { Ok(text("app")) })
            .unwrap()
            .plugin(custom("users", |app| {
                app.route(Method::GET, "/users/:name", |_| async {
                    Ok(text("plugin"))
                })?;
                Ok(())
            })),
    );
    assert!(matches!(error.kind(), PluginErrorKind::Route(_)));
    assert_eq!(error.plugin(), Some("users"));
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn only_one_plugin_may_install_telemetry() {
    let error = registration_error(
        app()
            .plugin(custom("otel", |app| {
                app.telemetry(fox_framework::telemetry::Conventions)?;
                Ok(())
            }))
            .unwrap()
            .plugin(custom("other-otel", |app| {
                app.telemetry(fox_framework::telemetry::Conventions)?;
                Ok(())
            })),
    );
    assert!(
        matches!(error.kind(), PluginErrorKind::TelemetryConflict { owner } if owner == "otel")
    );
    assert_eq!(error.plugin(), Some("other-otel"));
}

struct Pool;

#[test]
fn a_service_type_is_provided_once() {
    let error = registration_error(
        app()
            .plugin(custom("first", |app| {
                app.provide(Arc::new(Pool))?;
                Ok(())
            }))
            .unwrap()
            .plugin(custom("second", |app| {
                app.provide(Arc::new(Pool))?;
                Ok(())
            })),
    );
    assert!(matches!(
        error.kind(),
        PluginErrorKind::DuplicateService { owner, type_name } if owner == "first" && type_name.ends_with("Pool")
    ));
    assert_eq!(error.plugin(), Some("second"));
}

#[test]
fn errors_from_register_name_the_plugin() {
    let error =
        registration_error(app().plugin(custom("broken", |_| Err(PluginError::new("bad config")))));
    assert!(matches!(error.kind(), PluginErrorKind::Failed(_)));
    assert_eq!(error.to_string(), "plugin `broken`: bad config");
}

// --- Start order, rollback and shutdown --------------------------------------

#[tokio::test]
async fn starts_in_registration_order_and_stops_in_reverse() {
    let log = log();
    let dispatcher = app()
        .plugin(probe("config", &log))
        .unwrap()
        .plugin(probe("db", &log).after(&["config"]))
        .unwrap()
        .plugin(probe("cache", &log).after(&["config"]))
        .unwrap()
        .plugin(probe("events", &log).after(&["db", "cache"]))
        .unwrap()
        .into_dispatcher();
    assert!(
        states(&dispatcher.plugins())
            .iter()
            .all(|(_, state)| *state == PluginState::Registered)
    );

    dispatcher.start().await.unwrap();
    assert!(
        states(&dispatcher.plugins())
            .iter()
            .all(|(_, state)| *state == PluginState::Running)
    );
    let error = dispatcher.start().await.unwrap_err();
    assert!(matches!(error.kind(), PluginErrorKind::AlreadyStarted));

    dispatcher.shutdown().await.unwrap();
    assert_eq!(
        entries(&log),
        [
            "start config",
            "start db",
            "start cache",
            "start events",
            "stop events",
            "stop cache",
            "stop db",
            "stop config",
        ]
    );
    assert!(
        states(&dispatcher.plugins())
            .iter()
            .all(|(_, state)| *state == PluginState::Stopped)
    );
    // A second shutdown does nothing.
    dispatcher.shutdown().await.unwrap();
    assert_eq!(entries(&log).len(), 8);
}

async fn failed_start(failing: Start) -> (PluginError, Vec<String>, PluginSnapshot) {
    let log = log();
    let dispatcher = app()
        .plugin(probe("a", &log))
        .unwrap()
        .plugin(probe("b", &log))
        .unwrap()
        .plugin(probe("c", &log).start_with(failing))
        .unwrap()
        .plugin(probe("d", &log))
        .unwrap()
        .into_dispatcher();
    let error = dispatcher.start().await.unwrap_err();
    // Start runs once, even after a failure.
    let again = dispatcher.start().await.unwrap_err();
    assert!(matches!(again.kind(), PluginErrorKind::AlreadyStarted));
    let response = dispatcher.dispatch(request("/"), peer()).await;
    assert_eq!(response.status(), 503);
    (error, entries(&log), dispatcher.plugins())
}

fn assert_rolled_back(log: &[String], snapshot: &PluginSnapshot) {
    assert_eq!(log, ["start a", "start b", "start c", "stop b", "stop a"]);
    assert_eq!(
        states(snapshot),
        [
            ("a", PluginState::Stopped),
            ("b", PluginState::Stopped),
            ("c", PluginState::Failed),
            ("d", PluginState::Registered),
        ]
    );
}

#[tokio::test]
async fn a_failed_start_rolls_back_in_reverse_order() {
    let (error, log, snapshot) = failed_start(Start::Fail).await;
    assert!(matches!(error.kind(), PluginErrorKind::Failed(_)));
    assert_eq!(error.to_string(), "plugin `c`: connection refused");
    assert_rolled_back(&log, &snapshot);
}

#[tokio::test(start_paused = true)]
async fn a_start_timeout_rolls_back() {
    let (error, log, snapshot) = failed_start(Start::Hang).await;
    assert!(
        matches!(error.kind(), PluginErrorKind::StartTimeout { timeout } if *timeout == Duration::from_secs(1))
    );
    assert_eq!(error.plugin(), Some("c"));
    assert_rolled_back(&log, &snapshot);
}

#[tokio::test]
async fn a_start_panic_rolls_back() {
    let (error, log, snapshot) = failed_start(Start::Panic).await;
    assert!(matches!(error.kind(), PluginErrorKind::StartPanicked));
    assert_eq!(error.plugin(), Some("c"));
    assert_rolled_back(&log, &snapshot);
}

#[tokio::test(start_paused = true)]
async fn a_slow_shutdown_does_not_skip_the_others() {
    let log = log();
    let mut slow = probe("slow", &log);
    slow.hang_on_shutdown = true;
    let dispatcher = app()
        .plugin(probe("first", &log))
        .unwrap()
        .plugin(slow)
        .unwrap()
        .into_dispatcher();
    dispatcher.start().await.unwrap();
    let error = dispatcher.shutdown().await.unwrap_err();
    assert!(
        matches!(error.kind(), PluginErrorKind::ShutdownIncomplete { plugins } if plugins == &["slow"])
    );
    assert_eq!(error.plugin(), None);
    assert_eq!(
        entries(&log),
        ["start first", "start slow", "stop slow", "stop first"]
    );
    assert_eq!(
        states(&dispatcher.plugins()),
        [
            ("first", PluginState::Stopped),
            ("slow", PluginState::Failed)
        ]
    );
}

// --- Services and the request path ------------------------------------------

#[derive(Debug)]
struct Greeting(&'static str);
#[derive(Debug)]
struct Unprovided;

/// Provides a `Greeting`, and checks in `start` that it can read it back.
struct GreetingPlugin {
    log: Log,
}

impl Plugin for GreetingPlugin {
    fn name(&self) -> &'static str {
        "greeting"
    }

    fn version(&self) -> &'static str {
        "2.0.0"
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(Arc::new(Greeting("hello")))?
            .route(Method::GET, "/greet", |request| async move {
                Ok(text(request.service::<Greeting>()?.0))
            })?
            .route(Method::GET, "/missing", |request| async move {
                request.service::<Unprovided>()?;
                Ok(text("unreachable"))
            })?
            .middleware(|request, next| async move {
                let mut response = next.run(request).await?;
                response
                    .headers_mut()
                    .insert("x-greeting", http::HeaderValue::from_static("1"));
                Ok(response)
            });
        Ok(())
    }

    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            let greeting = ctx.service::<Greeting>()?;
            self.log
                .lock()
                .unwrap()
                .push(format!("{} sees {}", ctx.plugin(), greeting.0));
            let missing = ctx.service::<Unprovided>().unwrap_err();
            assert!(
                matches!(missing.kind(), PluginErrorKind::MissingService { type_name } if type_name.ends_with("Unprovided"))
            );
            assert!(ctx.deadline() > std::time::Instant::now());
            Ok(())
        })
    }
}

async fn body(response: fox_framework::Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn dispatcher_serves_only_while_plugins_run() {
    let log = log();
    let dispatcher = app()
        .plugin(GreetingPlugin { log: log.clone() })
        .unwrap()
        .into_dispatcher();

    let response = dispatcher.dispatch(request("/greet"), peer()).await;
    assert_eq!(response.status(), 503, "not started yet");

    dispatcher.start().await.unwrap();
    assert_eq!(entries(&log), ["greeting sees hello"]);
    let response = dispatcher.dispatch(request("/greet"), peer()).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-greeting"], "1");
    assert_eq!(body(response).await, "hello");
    let response = dispatcher.dispatch(request("/missing"), peer()).await;
    assert_eq!(response.status(), 500);

    dispatcher.shutdown().await.unwrap();
    let response = dispatcher.dispatch(request("/greet"), peer()).await;
    assert_eq!(response.status(), 503, "shut down");
}

#[tokio::test]
async fn apps_without_plugins_need_no_start() {
    let dispatcher = app()
        .route(Method::GET, "/", |request| async move {
            let error = request.service::<Greeting>().unwrap_err();
            assert!(matches!(
                error.kind(),
                PluginErrorKind::MissingService { .. }
            ));
            Ok(text("ok"))
        })
        .unwrap()
        .into_dispatcher();
    let response = dispatcher.dispatch(request("/"), peer()).await;
    assert_eq!(response.status(), 200);
    assert!(dispatcher.plugins().plugins.is_empty());
}

async fn get(address: SocketAddr, path: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn server_starts_on_bind_and_stops_after_the_drain() {
    let log = log();
    let server = app()
        .plugin(probe("db", &log))
        .unwrap()
        .plugin(GreetingPlugin { log: log.clone() })
        .unwrap()
        .bind()
        .await
        .unwrap();
    assert_eq!(entries(&log), ["start db", "greeting sees hello"]);
    assert!(
        states(&server.plugins())
            .iter()
            .all(|(_, state)| *state == PluginState::Running)
    );
    let address = server.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve_until(async {
        stopped.await.ok();
    }));
    let response = get(address, "/greet").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("hello"), "{response}");
    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
    assert_eq!(
        entries(&log),
        ["start db", "greeting sees hello", "stop db"]
    );
}

#[tokio::test]
async fn bind_fails_when_a_plugin_fails_to_start() {
    let log = log();
    let error = match app()
        .plugin(probe("db", &log))
        .unwrap()
        .plugin(probe("queue", &log).start_with(Start::Fail))
        .unwrap()
        .bind()
        .await
    {
        Ok(_) => panic!("bind should fail"),
        Err(error) => error,
    };
    let plugin_error = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<PluginError>())
        .expect("the io::Error wraps a PluginError");
    assert_eq!(plugin_error.plugin(), Some("queue"));
    assert_eq!(entries(&log), ["start db", "start queue", "stop db"]);
}

#[tokio::test]
async fn serve_until_reports_a_plugin_shutdown_past_the_deadline() {
    let log = log();
    let mut slow = probe("slow", &log);
    slow.hang_on_shutdown = true;
    let server = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        shutdown_timeout: Duration::from_millis(50),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(probe("first", &log))
    .unwrap()
    .plugin(slow)
    .unwrap()
    .bind()
    .await
    .unwrap();
    let error = server.serve_until(async {}).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    let plugin_error = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<PluginError>())
        .expect("the io::Error wraps a PluginError");
    assert!(matches!(
        plugin_error.kind(),
        PluginErrorKind::ShutdownIncomplete { plugins } if plugins == &["slow"]
    ));
    assert_eq!(
        entries(&log),
        ["start first", "start slow", "stop slow", "stop first"]
    );
}

#[cfg(feature = "health")]
#[test]
fn health_check_errors_name_the_plugin() {
    let error = registration_error(
        app()
            .health_check(fox_framework::health::from_fn("db", || async { Ok(()) }))
            .unwrap()
            .plugin(custom("sql", |app| {
                app.health_check(fox_framework::health::from_fn("db", || async { Ok(()) }))?;
                Ok(())
            })),
    );
    assert!(matches!(error.kind(), PluginErrorKind::Config(_)));
    assert_eq!(
        error.to_string(),
        "plugin `sql`: health check registration failed: health check names must be unique"
    );
}

// --- Inspectable snapshot ----------------------------------------------------

/// A plugin holding a secret in its config, which must never be reported.
struct SecretPlugin {
    api_key: String,
}

impl Plugin for SecretPlugin {
    fn name(&self) -> &'static str {
        "billing"
    }

    fn version(&self) -> &'static str {
        "3.1.0"
    }

    fn depends_on(&self) -> &'static [&'static str] {
        &["greeting"]
    }

    fn start_timeout(&self) -> Duration {
        Duration::from_millis(1500)
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        let key = self.api_key.clone();
        app.route(Method::POST, "/billing/:invoice", move |_| {
            let _key = key.clone();
            async { Ok(text("paid")) }
        })?
        .telemetry(fox_framework::telemetry::Conventions)?;
        #[cfg(feature = "health")]
        app.health_check(fox_framework::health::from_fn("billing-api", || async {
            Ok(())
        }))?;
        Ok(())
    }
}

#[test]
fn snapshot_lists_plugins_and_their_contributions_without_config() {
    let app = app()
        .plugin(GreetingPlugin { log: log() })
        .unwrap()
        .plugin(SecretPlugin {
            api_key: "sk-live-very-secret".into(),
        })
        .unwrap();
    let snapshot = app.plugins();
    assert_eq!(snapshot.format_version, PluginSnapshot::FORMAT_VERSION);
    let json = serde_json::to_value(&snapshot).unwrap();
    let health_checks = if cfg!(feature = "health") {
        serde_json::json!(["billing-api"])
    } else {
        serde_json::json!([])
    };
    assert_eq!(
        json,
        serde_json::json!({
            "format_version": 1,
            "plugins": [
                {
                    "name": "greeting",
                    "version": "2.0.0",
                    "depends_on": [],
                    "state": "registered",
                    "start_timeout_ms": 30000,
                    "registered": {
                        "routes": [
                            {"method": "GET", "path": "/greet"},
                            {"method": "GET", "path": "/missing"}
                        ],
                        "middleware": 1,
                        "health_checks": [],
                        "services": [std::any::type_name::<Greeting>()],
                        "telemetry": false
                    }
                },
                {
                    "name": "billing",
                    "version": "3.1.0",
                    "depends_on": ["greeting"],
                    "state": "registered",
                    "start_timeout_ms": 1500,
                    "registered": {
                        "routes": [{"method": "POST", "path": "/billing/:invoice"}],
                        "middleware": 0,
                        "health_checks": health_checks,
                        "services": [],
                        "telemetry": true
                    }
                }
            ]
        })
    );
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains("sk-live"), "{text}");
    // The JSON reads back into the same snapshot, for tools such as `fox inspect`.
    let parsed: PluginSnapshot = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed, snapshot);
}
