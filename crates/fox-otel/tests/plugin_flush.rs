//! The `otel` plugin's final flush when the shared shutdown deadline has
//! passed. Its own process: it dispatches a request without a `tracing`
//! subscriber, which would hide spans from the served test in
//! tests/plugin.rs (callsite interest is global).

use fox_framework::{FoxFactory, Method, ServerConfig, plugins::PluginState, text};
use fox_otel::{
    FoxOtel, REQUEST_DURATION,
    plugin::{OtelPlugin, OtelPluginConfig},
};
use opentelemetry_sdk::{metrics::InMemoryMetricExporter, trace::InMemorySpanExporterBuilder};
use std::{net::SocketAddr, time::Duration};

fn request_metrics(metrics: &InMemoryMetricExporter) -> bool {
    metrics
        .get_finished_metrics()
        .unwrap()
        .iter()
        .flat_map(|resource| resource.scope_metrics())
        .flat_map(|scope| scope.metrics())
        .any(|metric| metric.name() == REQUEST_DURATION)
}

#[tokio::test]
async fn the_final_flush_runs_when_the_shared_deadline_has_passed() {
    let metrics = InMemoryMetricExporter::default();
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(InMemorySpanExporterBuilder::new().build())
        .metric_exporter(metrics.clone())
        .metric_interval(Duration::from_secs(3600))
        .build()
        .unwrap();
    let dispatcher = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(OtelPlugin::new(otel, OtelPluginConfig::default()).unwrap())
        .unwrap()
        .route(Method::GET, "/", |_| async { Ok(text("ok")) })
        .unwrap()
        .into_dispatcher();
    dispatcher.start().await.unwrap();
    let request = http::Request::get("/").body(Default::default()).unwrap();
    dispatcher
        .dispatch(request, SocketAddr::from(([127, 0, 0, 1], 1)))
        .await;
    assert!(!request_metrics(&metrics));

    // The drain used up the whole budget: nothing of the deadline is left.
    let begun = std::time::Instant::now();
    dispatcher.shutdown_until(begun).await.unwrap();
    assert!(begun.elapsed() < OtelPluginConfig::default().flush_timeout);
    assert!(request_metrics(&metrics), "the flush ran within its floor");
    assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Stopped);
}
