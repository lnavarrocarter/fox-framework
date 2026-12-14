//! fox-otel with in-memory exporters: no network.

use fox_framework::{FoxFactory, HttpError, Method, ServerConfig, text};
use fox_otel::{ACTIVE_REQUESTS, FoxOtel, REQUEST_DURATION};
use opentelemetry::{
    KeyValue,
    trace::{SpanKind, Status},
};
use opentelemetry_sdk::{
    metrics::{
        InMemoryMetricExporter,
        data::{AggregatedMetrics, MetricData},
    },
    trace::InMemorySpanExporterBuilder,
};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tracing_subscriber::prelude::*;

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT_ID: &str = "00f067aa0ba902b7";

async fn get(address: SocketAddr, path: &str, extra: &str) -> String {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{extra}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline exceeded")
}

fn attribute<'a>(attributes: impl IntoIterator<Item = &'a KeyValue>, key: &str) -> Option<String> {
    attributes
        .into_iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.to_string())
}

// Every test that serves requests runs inside this one: tracing caches callsite
// interest per process, so a concurrent request served without a subscriber
// could disable the request span here. The current-thread runtime keeps every
// server task on this thread, where the scoped subscriber is installed.
#[tokio::test(flavor = "current_thread")]
async fn serving() {
    spans_and_red_metrics_follow_the_conventions().await;
    #[cfg(feature = "prometheus")]
    prometheus_endpoint_serves_route_metrics().await;
}

async fn spans_and_red_metrics_follow_the_conventions() {
    let spans = InMemorySpanExporterBuilder::new().build();
    let metrics = InMemoryMetricExporter::default();
    let otel = FoxOtel::builder("fox-otel-test")
        .span_exporter(spans.clone())
        .metric_exporter(metrics.clone())
        .build()
        .unwrap();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(otel.layer()));

    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .telemetry(otel.telemetry())
    .route(Method::GET, "/users/:id", |_| async { Ok(text("user")) })
    .unwrap()
    .route(Method::GET, "/boom", |_| async {
        Err(HttpError::internal("boom"))
    })
    .unwrap()
    .route(Method::GET, "/slow", |_| async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(text("late"))
    })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    let traceparent = format!("traceparent: 00-{TRACE_ID}-{PARENT_ID}-01\r\n");
    assert!(
        get(address, "/users/42", &traceparent)
            .await
            .ends_with("user")
    );
    assert!(get(address, "/users/7", "").await.ends_with("user"));
    assert!(get(address, "/boom", "").await.starts_with("HTTP/1.1 500"));
    // The client gives up before the slow handler answers: hyper drops the
    // request future, and the request must still be finished exactly once.
    let mut abandoned = TcpStream::connect(address).await.unwrap();
    abandoned
        .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(abandoned);
    timeout(Duration::from_secs(5), async {
        while !spans
            .get_finished_spans()
            .unwrap()
            .iter()
            .any(|span| span.name == "GET /slow")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the abandoned request span never ended");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    otel.force_flush().unwrap();

    let finished = spans.get_finished_spans().unwrap();
    let requests: Vec<_> = finished
        .iter()
        .filter(|span| span.span_kind == SpanKind::Server)
        .collect();
    assert_eq!(requests.len(), 4, "{finished:#?}");
    for span in &requests {
        assert!(
            !format!("{:?}", span.attributes).contains("/users/42"),
            "raw path leaked into {span:#?}"
        );
    }

    let parented = requests
        .iter()
        .find(|span| span.parent_span_is_remote)
        .expect("one request continues the caller's trace");
    assert_eq!(parented.name, "GET /users/:id");
    assert_eq!(parented.span_context.trace_id().to_string(), TRACE_ID);
    assert_eq!(parented.parent_span_id.to_string(), PARENT_ID);
    assert_eq!(
        attribute(&parented.attributes, "http.route").as_deref(),
        Some("/users/:id")
    );
    assert_eq!(
        attribute(&parented.attributes, "http.response.status_code").as_deref(),
        Some("200")
    );

    let fresh = requests
        .iter()
        .find(|span| span.name == "GET /users/:id" && !span.parent_span_is_remote)
        .expect("a request without traceparent starts a new trace");
    assert_ne!(fresh.span_context.trace_id().to_string(), TRACE_ID);

    let boom = requests
        .iter()
        .find(|span| span.name == "GET /boom")
        .unwrap();
    assert!(matches!(boom.status, Status::Error { .. }), "{boom:#?}");
    assert_eq!(
        attribute(&boom.attributes, "error.type").as_deref(),
        Some("500")
    );

    let slow = requests
        .iter()
        .find(|span| span.name == "GET /slow")
        .unwrap();
    assert!(matches!(slow.status, Status::Error { .. }), "{slow:#?}");
    assert_eq!(
        attribute(&slow.attributes, "error.type").as_deref(),
        Some("cancelled")
    );
    assert_eq!(
        attribute(&slow.attributes, "http.response.status_code"),
        None
    );

    let exported = metrics.get_finished_metrics().unwrap();
    let mut durations = Vec::new();
    let mut active = Vec::new();
    for resource in &exported {
        for scope in resource.scope_metrics() {
            for metric in scope.metrics() {
                match (metric.name(), metric.data()) {
                    (REQUEST_DURATION, AggregatedMetrics::F64(MetricData::Histogram(data))) => {
                        assert_eq!(metric.unit(), "s");
                        for point in data.data_points() {
                            durations.push((
                                attribute(point.attributes(), "http.route").unwrap(),
                                attribute(point.attributes(), "http.response.status_code"),
                                attribute(point.attributes(), "error.type"),
                                point.count(),
                            ));
                        }
                    }
                    (ACTIVE_REQUESTS, AggregatedMetrics::I64(MetricData::Sum(data))) => {
                        active.extend(data.data_points().map(|point| point.value()));
                    }
                    _ => {}
                }
            }
        }
    }
    durations.sort();
    assert_eq!(
        durations,
        vec![
            ("/boom".into(), Some("500".into()), Some("500".into()), 1),
            ("/slow".into(), None, Some("cancelled".into()), 1),
            ("/users/:id".into(), Some("200".into()), None, 2),
        ]
    );
    assert_eq!(active, vec![0], "every started request finished");
    otel.shutdown().unwrap();
}

#[test]
fn builder_requires_explicit_destinations() {
    let error = FoxOtel::builder("svc").build().unwrap_err();
    assert!(error.to_string().contains("endpoint"), "{error}");
    let error = FoxOtel::builder("svc")
        .endpoint("collector:4318")
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("http"), "{error}");
    let error = FoxOtel::builder("")
        .endpoint("http://localhost:4318")
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("service name"), "{error}");
}

#[test]
fn otlp_builder_hides_secret_headers_and_builds_offline() {
    let builder = FoxOtel::builder("svc")
        .endpoint("http://127.0.0.1:9/")
        .header("authorization", "Bearer very-secret")
        .timeout(Duration::from_millis(200));
    let debug = format!("{builder:?}");
    assert!(
        debug.contains("authorization") && !debug.contains("very-secret"),
        "{debug}"
    );
    // Building does not connect; nothing listens on port 9.
    let otel = builder.build().unwrap();
    let _ = otel.shutdown();
}

#[cfg(feature = "prometheus")]
async fn prometheus_endpoint_serves_route_metrics() {
    let spans = InMemorySpanExporterBuilder::new().build();
    let otel = FoxOtel::builder("prom-test")
        .span_exporter(spans)
        .prometheus(true)
        .build()
        .unwrap();
    let app = FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .telemetry(otel.telemetry())
    .route(Method::GET, "/items/:id", |_| async { Ok(text("item")) })
    .unwrap();
    let app = otel.mount_prometheus(app, "/metrics").unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    get(address, "/items/1", "").await;
    let body = get(address, "/metrics", "").await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert!(body.contains("http_server_request_duration"), "{body}");
    assert!(body.contains("http_route=\"/items/:id\""), "{body}");
    assert!(!body.contains("/items/1\""), "{body}");
    otel.shutdown().unwrap();
}
