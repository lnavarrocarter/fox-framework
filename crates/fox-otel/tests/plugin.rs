//! The `otel` plugin in a served app, with in-memory exporters: no network.

use fox_framework::{FoxFactory, Method, ServerConfig, plugins::PluginState, text};
use fox_otel::{
    FoxOtel, REQUEST_DURATION,
    plugin::{NAME, OtelPlugin, OtelPluginConfig},
};
use opentelemetry_sdk::{metrics::InMemoryMetricExporter, trace::InMemorySpanExporterBuilder};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tracing_subscriber::prelude::*;

async fn get(address: SocketAddr, path: &str) -> String {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline exceeded")
}

fn config() -> OtelPluginConfig {
    #[allow(unused_mut)]
    let mut config = OtelPluginConfig::default();
    #[cfg(feature = "prometheus")]
    {
        config.prometheus_path = Some("/metrics".into());
    }
    config
}

// One test serves requests, on a current-thread runtime with a scoped
// subscriber, for the reason given in tests/otel.rs.
#[tokio::test(flavor = "current_thread")]
async fn a_served_app_exports_spans_and_flushes_metrics_on_shutdown() {
    let spans = InMemorySpanExporterBuilder::new().build();
    let metrics = InMemoryMetricExporter::default();
    #[allow(unused_mut)]
    let mut builder = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(spans.clone())
        .metric_exporter(metrics.clone())
        // Long enough that only the shutdown flush exports metrics.
        .metric_interval(Duration::from_secs(3600));
    #[cfg(feature = "prometheus")]
    {
        builder = builder.prometheus(true);
    }
    let otel = builder.build().unwrap();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(otel.layer()));

    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(OtelPlugin::new(otel, config()).unwrap())
    .unwrap()
    .route(Method::GET, "/orders/:id", |request| async move {
        // The plugin also shares the pipelines, for an explicit flush.
        request.service::<FoxOtel>()?;
        Ok(text("order"))
    })
    .unwrap();
    let info = &app.plugins().plugins[0];
    assert_eq!(info.name, NAME);
    assert!(info.registered.telemetry);
    assert_eq!(info.registered.services, [std::any::type_name::<FoxOtel>()]);

    let server = app.bind().await.unwrap();
    assert_eq!(server.plugins().plugins[0].state, PluginState::Running);
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    assert!(get(address, "/orders/7").await.ends_with("order"));
    #[cfg(feature = "prometheus")]
    {
        let scrape = get(address, "/metrics").await;
        assert!(scrape.contains("http_server_request_duration"), "{scrape}");
    }
    let finished = spans.get_finished_spans().unwrap();
    assert!(
        finished.iter().any(|span| span.name == "GET /orders/:id"),
        "{finished:?}"
    );
    assert!(metrics.get_finished_metrics().unwrap().is_empty());

    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .expect("shutdown deadline exceeded")
        .unwrap()
        .unwrap();
    assert!(spans.is_shutdown_called());
    let exported = metrics.get_finished_metrics().unwrap();
    assert!(
        exported
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .any(|metric| metric.name() == REQUEST_DURATION),
        "shutdown flushes the request metrics"
    );
}

#[test]
fn the_application_hook_wins_and_the_snapshot_says_so() {
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(InMemorySpanExporterBuilder::new().build())
        .metric_exporter(InMemoryMetricExporter::default())
        .build()
        .unwrap();
    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .telemetry(fox_framework::telemetry::Conventions)
        .plugin(OtelPlugin::new(otel, OtelPluginConfig::default()).unwrap())
        .unwrap();
    assert!(!app.plugins().plugins[0].registered.telemetry);
}

#[test]
fn export_headers_never_reach_debug_or_the_snapshot() {
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .endpoint("http://127.0.0.1:4318")
        .header("authorization", "Bearer s3cr3t-token")
        .build()
        .unwrap();
    let plugin = OtelPlugin::new(otel, OtelPluginConfig::default()).unwrap();
    assert!(!format!("{plugin:?}").contains("s3cr3t"));
    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(plugin)
        .unwrap();
    let snapshot = serde_json::to_string(&app.plugins()).unwrap();
    assert!(!snapshot.contains("s3cr3t"), "{snapshot}");
}

#[cfg(feature = "prometheus")]
#[test]
fn a_prometheus_path_is_checked_up_front() {
    let build = |prometheus: bool| {
        FoxOtel::builder("fox-otel-plugin-test")
            .span_exporter(InMemorySpanExporterBuilder::new().build())
            .metric_exporter(InMemoryMetricExporter::default())
            .prometheus(prometheus)
            .build()
            .unwrap()
    };
    let mut config = OtelPluginConfig::default();
    config.prometheus_path = Some("/metrics".into());
    assert!(OtelPlugin::new(build(false), config.clone()).is_err());
    assert!(OtelPlugin::new(build(true), config).is_ok());
    for path in ["metrics", "/a b", &format!("/{}", "a".repeat(200))] {
        let mut config = OtelPluginConfig::default();
        config.prometheus_path = Some(path.into());
        assert!(OtelPlugin::new(build(true), config).is_err(), "{path}");
    }
}

/// A span exporter whose shutdown fails, as an unreachable collector would.
#[derive(Debug)]
struct Failing;

impl opentelemetry_sdk::trace::SpanExporter for Failing {
    async fn export(
        &self,
        _batch: Vec<opentelemetry_sdk::trace::SpanData>,
    ) -> opentelemetry_sdk::error::OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> opentelemetry_sdk::error::OTelSdkResult {
        Err(opentelemetry_sdk::error::OTelSdkError::InternalFailure(
            "collector unreachable".into(),
        ))
    }
}

#[tokio::test]
async fn a_failed_flush_fails_the_shutdown() {
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(Failing)
        .metric_exporter(InMemoryMetricExporter::default())
        .build()
        .unwrap();
    let server = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .plugin(OtelPlugin::new(otel, OtelPluginConfig::default()).unwrap())
    .unwrap()
    .bind()
    .await
    .unwrap();
    let error = server.serve_until(async {}).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);
    assert!(
        error.to_string().contains("collector unreachable"),
        "{error}"
    );
}

#[test]
fn a_flush_timeout_is_checked_up_front() {
    for flush_timeout in [Duration::from_millis(99), Duration::from_secs(61)] {
        let otel = FoxOtel::builder("fox-otel-plugin-test")
            .span_exporter(InMemorySpanExporterBuilder::new().build())
            .metric_exporter(InMemoryMetricExporter::default())
            .build()
            .unwrap();
        let mut config = OtelPluginConfig::default();
        config.flush_timeout = flush_timeout;
        assert!(OtelPlugin::new(otel, config).is_err(), "{flush_timeout:?}");
    }
}

#[test]
fn an_export_timeout_longer_than_the_flush_is_refused() {
    let otel = |timeout| {
        FoxOtel::builder("fox-otel-plugin-test")
            .endpoint("http://127.0.0.1:4318")
            .timeout(timeout)
            .build()
            .unwrap()
    };
    // The defaults agree: a 10 s export within a 10 s flush.
    assert!(OtelPlugin::new(otel(Duration::from_secs(10)), OtelPluginConfig::default()).is_ok());
    let mut config = OtelPluginConfig::default();
    config.flush_timeout = Duration::from_secs(5);
    let error = OtelPlugin::new(otel(Duration::from_secs(10)), config.clone()).unwrap_err();
    assert!(error.to_string().contains("flush_timeout"), "{error}");
    assert!(OtelPlugin::new(otel(Duration::from_secs(5)), config).is_ok());
}
