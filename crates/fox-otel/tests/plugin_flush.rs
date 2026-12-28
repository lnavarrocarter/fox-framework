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

/// A span exporter whose shutdown takes `0` and ignores its timeout.
#[derive(Debug)]
struct Slow(Duration);

impl opentelemetry_sdk::trace::SpanExporter for Slow {
    async fn export(
        &self,
        _batch: Vec<opentelemetry_sdk::trace::SpanData>,
    ) -> opentelemetry_sdk::error::OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> opentelemetry_sdk::error::OTelSdkResult {
        std::thread::sleep(self.0);
        Ok(())
    }
}

fn plugin_with(exporter: Slow, flush_timeout: Duration) -> OtelPlugin {
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(exporter)
        .metric_exporter(InMemoryMetricExporter::default())
        .build()
        .unwrap();
    let mut config = OtelPluginConfig::default();
    config.flush_timeout = flush_timeout;
    OtelPlugin::new(otel, config).unwrap()
}

/// An exporter that blocks far past `flush_timeout`: shutdown reports the
/// unfinished flush within the bound, and the process side, which ends its
/// runtime with `Runtime::shutdown_timeout` as `deploy/app` does, does not
/// wait for the stuck thread.
#[test]
fn a_stuck_exporter_cannot_hold_the_process() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let begun = std::time::Instant::now();
    let error = runtime.block_on(async {
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(plugin_with(
                Slow(Duration::from_secs(30)),
                Duration::from_millis(200),
            ))
            .unwrap()
            .into_dispatcher();
        dispatcher.start().await.unwrap();
        dispatcher
            .shutdown_until(std::time::Instant::now())
            .await
            .unwrap_err()
    });
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "{:?}",
        begun.elapsed()
    );
    assert!(error.to_string().contains("did not finish"), "{error}");
    runtime.shutdown_timeout(Duration::from_millis(200));
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
}

/// With an OTLP collector that accepts but never answers, the export's own
/// timeout ends the flush's work within `flush_timeout`: the plugin reports
/// the failed export, not an unfinished flush.
#[test]
fn an_unresponsive_collector_ends_the_flush_within_its_budget() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let begun = std::time::Instant::now();
    let error = runtime.block_on(async {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = silent.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = silent.accept().await {
                held.push(stream);
            }
        });
        let otel = FoxOtel::builder("fox-otel-plugin-test")
            .endpoint(format!("http://{address}"))
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let mut config = OtelPluginConfig::default();
        config.flush_timeout = Duration::from_secs(3);
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .plugin(OtelPlugin::new(otel, config).unwrap())
            .unwrap()
            .route(Method::GET, "/", |_| async { Ok(text("ok")) })
            .unwrap()
            .into_dispatcher();
        dispatcher.start().await.unwrap();
        let request = http::Request::get("/").body(Default::default()).unwrap();
        dispatcher
            .dispatch(request, SocketAddr::from(([127, 0, 0, 1], 1)))
            .await;
        dispatcher.shutdown_until(std::time::Instant::now()).await
    });
    let elapsed = begun.elapsed();
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let error = error.expect_err("the export timed out");
    assert!(!error.to_string().contains("did not finish"), "{error}");
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    // Nothing is left running: the runtime ends at once.
    let ending = std::time::Instant::now();
    runtime.shutdown_timeout(Duration::from_secs(5));
    assert!(
        ending.elapsed() < Duration::from_secs(1),
        "{:?}",
        ending.elapsed()
    );
}

/// A shutdown that finds the flush in progress, with nothing left of its own
/// deadline, waits for it within the flush's floor and reports success.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_shutdown_waits_for_the_flush_in_progress() {
    let dispatcher = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(plugin_with(
            Slow(Duration::from_secs(1)),
            Duration::from_secs(5),
        ))
        .unwrap()
        .into_dispatcher();
    dispatcher.start().await.unwrap();
    let first = tokio::spawn({
        let dispatcher = dispatcher.clone();
        async move { dispatcher.shutdown().await }
    });
    while dispatcher.plugins().plugins[0].state != PluginState::Stopping {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    dispatcher
        .shutdown_until(std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(dispatcher.plugins().plugins[0].state, PluginState::Stopped);
    first.await.unwrap().unwrap();
}

/// A span exporter whose shutdown uses exactly the time it is given.
#[derive(Debug)]
struct Punctual;

impl opentelemetry_sdk::trace::SpanExporter for Punctual {
    async fn export(
        &self,
        _batch: Vec<opentelemetry_sdk::trace::SpanData>,
    ) -> opentelemetry_sdk::error::OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> opentelemetry_sdk::error::OTelSdkResult {
        std::thread::sleep(timeout);
        Ok(())
    }
}

/// A flush that ends exactly when its own budget does is a success: the
/// providers get slightly less than the plugin waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_flush_that_uses_its_whole_budget_succeeds() {
    let otel = FoxOtel::builder("fox-otel-plugin-test")
        .span_exporter(Punctual)
        .metric_exporter(InMemoryMetricExporter::default())
        .build()
        .unwrap();
    let mut config = OtelPluginConfig::default();
    config.flush_timeout = Duration::from_millis(300);
    let dispatcher = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(OtelPlugin::new(otel, config).unwrap())
        .unwrap()
        .into_dispatcher();
    dispatcher.start().await.unwrap();
    let begun = std::time::Instant::now();
    dispatcher.shutdown_until(begun).await.unwrap();
    assert!(
        begun.elapsed() >= Duration::from_millis(250),
        "{:?}",
        begun.elapsed()
    );
}
