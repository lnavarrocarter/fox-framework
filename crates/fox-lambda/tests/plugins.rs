//! Plugins on Lambda: started before serving within `start_timeout`, init
//! failing loudly when one cannot start. None of these tests reaches the
//! runtime client, so they share a binary.

use fox_framework::plugins::{
    BoxFuture, Plugin, PluginError, PluginErrorKind, PluginRegistrar, ShutdownContext, StartContext,
};
use fox_framework::{App, FoxFactory, Method, ServerConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig, LambdaError};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

type Log = Arc<Mutex<Vec<String>>>;

#[derive(Clone, Copy)]
enum Start {
    Ok,
    Fail,
    Hang,
}

struct Probe {
    name: &'static str,
    log: Log,
    start: Start,
}

impl Plugin for Probe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn start_timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        let name = self.name;
        app.route(Method::GET, &format!("/{name}"), move |_| async move {
            Ok(text(name))
        })?;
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
                Start::Fail => Err(PluginError::new("database unreachable")),
                Start::Hang => std::future::pending().await,
            }
        })
    }

    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("stop {}", self.name));
            Ok(())
        })
    }
}

fn app(log: &Log, plugins: &[(&'static str, Start)]) -> App {
    let mut app = FoxFactory::create(ServerConfig::default()).unwrap();
    for (name, start) in plugins {
        app = app
            .plugin(Probe {
                name,
                log: log.clone(),
                start: *start,
            })
            .unwrap();
    }
    app
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn event(path: &str) -> serde_json::Value {
    json!({
        "version": "2.0",
        "rawPath": path,
        "rawQueryString": "",
        "headers": {},
        "requestContext": {
            "http": { "method": "GET", "sourceIp": "192.0.2.1" },
            "stage": "$default"
        },
        "isBase64Encoded": false
    })
}

#[tokio::test]
async fn handle_waits_for_start_and_shutdown_stops_in_reverse() {
    let log = Log::default();
    let lambda = FoxLambda::new(
        app(&log, &[("db", Start::Ok), ("cache", Start::Ok)]),
        LambdaConfig::default(),
    )
    .unwrap();
    let response = lambda.handle(event("/db")).await.unwrap();
    assert_eq!(response["statusCode"], 503, "not started");

    lambda.start().await.unwrap();
    let response = lambda.handle(event("/db")).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["body"], "db");

    lambda.shutdown().await.unwrap();
    assert_eq!(
        entries(&log),
        ["start db", "start cache", "stop cache", "stop db"]
    );
}

#[tokio::test]
async fn run_fails_init_when_a_plugin_fails_to_start() {
    let log = Log::default();
    // `run` returns before reading any runtime variable, so this needs no
    // stand-in for the runtime API.
    let error = FoxLambda::new(
        app(&log, &[("db", Start::Ok), ("queue", Start::Fail)]),
        LambdaConfig::default(),
    )
    .unwrap()
    .run()
    .await
    .unwrap_err();
    let LambdaError::Plugin(plugin_error) = &error else {
        panic!("expected a plugin error, got {error}");
    };
    assert_eq!(plugin_error.plugin(), Some("queue"));
    assert_eq!(
        error.to_string(),
        "plugin lifecycle failed: plugin `queue`: database unreachable"
    );
    assert_eq!(
        lambda_runtime::Diagnostic::from(error).error_type,
        "Fox.Plugin"
    );
    assert_eq!(entries(&log), ["start db", "start queue", "stop db"]);
}

#[tokio::test]
async fn start_is_bounded_by_the_lambda_start_timeout() {
    let log = Log::default();
    let lambda = FoxLambda::new(
        app(&log, &[("db", Start::Ok), ("slow", Start::Hang)]),
        LambdaConfig {
            start_timeout: Duration::from_millis(50),
            ..LambdaConfig::default()
        },
    )
    .unwrap();
    let started = std::time::Instant::now();
    let error = lambda.start().await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    let LambdaError::Plugin(plugin_error) = &error else {
        panic!("expected a plugin error, got {error}");
    };
    assert_eq!(plugin_error.plugin(), Some("slow"));
    assert!(
        matches!(plugin_error.kind(), PluginErrorKind::StartTimeout { timeout } if *timeout <= Duration::from_millis(50)),
        "{plugin_error}"
    );
    assert_eq!(entries(&log), ["start db", "start slow", "stop db"]);
    let response = lambda.handle(event("/db")).await.unwrap();
    assert_eq!(response["statusCode"], 503);
}

#[tokio::test]
async fn apps_without_plugins_start_trivially() {
    let lambda = FoxLambda::new(
        FoxFactory::create(ServerConfig::default())
            .unwrap()
            .route(Method::GET, "/", |_| async { Ok(text("ok")) })
            .unwrap(),
        LambdaConfig::default(),
    )
    .unwrap();
    let response = lambda.handle(event("/")).await.unwrap();
    assert_eq!(response["statusCode"], 200);
    lambda.start().await.unwrap();
    lambda.start().await.unwrap();
}

#[test]
fn lambda_plugin_timeouts_are_validated() {
    for config in [
        LambdaConfig {
            start_timeout: Duration::ZERO,
            ..LambdaConfig::default()
        },
        LambdaConfig {
            start_timeout: Duration::from_secs(16 * 60),
            ..LambdaConfig::default()
        },
        LambdaConfig {
            shutdown_timeout: Duration::ZERO,
            ..LambdaConfig::default()
        },
        LambdaConfig {
            shutdown_timeout: Duration::from_secs(3),
            ..LambdaConfig::default()
        },
    ] {
        assert!(matches!(config.validate(), Err(LambdaError::Config(_))));
    }
}

fn otel_plugin(flush_timeout: Option<Duration>) -> fox_otel::plugin::OtelPlugin {
    use opentelemetry_sdk::{metrics::InMemoryMetricExporter, trace::InMemorySpanExporterBuilder};
    let otel = fox_otel::FoxOtel::builder("fox-lambda-test")
        .span_exporter(InMemorySpanExporterBuilder::new().build())
        .metric_exporter(InMemoryMetricExporter::default())
        .build()
        .unwrap();
    let mut config = fox_otel::plugin::OtelPluginConfig::default();
    if let Some(flush_timeout) = flush_timeout {
        config.flush_timeout = flush_timeout;
    }
    fox_otel::plugin::OtelPlugin::new(otel, config).unwrap()
}

#[test]
fn a_shutdown_floor_beyond_the_lambda_window_is_refused() {
    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(otel_plugin(None))
        .unwrap();
    let Err(error) = FoxLambda::new(app, LambdaConfig::default()) else {
        panic!("the default 10 s flush floor was accepted");
    };
    assert!(
        matches!(&error, LambdaError::ShutdownFloor { plugin, .. } if plugin == "otel"),
        "{error}"
    );
    let message = error.to_string();
    assert!(
        message.contains("`otel`") && message.contains("flush_timeout"),
        "{message}"
    );

    // Within the window, it is accepted.
    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(otel_plugin(Some(Duration::from_millis(200))))
        .unwrap();
    assert!(FoxLambda::new(app, LambdaConfig::default()).is_ok());
}
