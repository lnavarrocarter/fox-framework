# fox-otel

OpenTelemetry for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications: traces, RED metrics per route and (optionally) logs, exported
over OTLP/HTTP (protobuf) with `rustls`.

It builds on the core [telemetry conventions](../../docs/en/telemetry.md): every
request runs in an `http.request` span with the matched route pattern, and the
incoming W3C `traceparent` becomes the span's remote parent.

```rust,no_run
use fox_framework::{FoxFactory, Method, ServerConfig, text};
use fox_otel::FoxOtel;
use tracing_subscriber::prelude::*;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let otel = FoxOtel::builder("checkout")
    .endpoint("http://otel-collector:4318")
    .build()?;
tracing_subscriber::registry().with(otel.layer()).init();

let app = FoxFactory::create(ServerConfig::default())?
    .telemetry(otel.telemetry())
    .route(Method::GET, "/orders/:id", |_| async { Ok(text("ok")) })?;
let server = app.bind().await?;
server.serve_until(async { let _ = tokio::signal::ctrl_c().await; }).await?;
otel.shutdown()?;
# Ok(()) }
```

## What is exported

| Signal | Name | Attributes |
| --- | --- | --- |
| Span | `http.request` (shown as `GET /orders/:id`) | `http.request.method`, `http.route`, `http.response.status_code`, `error.type` (5xx) |
| Histogram (s) | `http.server.request.duration` | method, route, status code, `error.type` (`500`…, or `cancelled` with no status when the client disconnects) |
| Up/down counter | `http.server.active_requests` | method |
| Logs (`logs` feature) | `tracing` events | span correlation |

Routes are always the registered pattern (or `unmatched`), never the raw path,
so metric cardinality is bounded by the number of routes.

## Features

- `logs`: export `tracing` events through [`FoxOtel::logs_layer`].
- `prometheus`: [`FoxOtel::mount_prometheus`] serves the metrics in Prometheus
  text format on a Fox route.
- `plugin`: `plugin::OtelPlugin`, the same wiring as a Fox plugin (request
  hook, optional Prometheus route, exporter shutdown after the drain).

## Configuration and the environment

This crate reads no environment variables: the service name, endpoint, headers,
timeout and metric interval are explicit. The upstream OTLP exporter still
honours `OTEL_EXPORTER_OTLP_*HEADERS` and `*_COMPRESSION` when they are set, and
the batch span processor honours `OTEL_BSP_*`; explicit settings here take
precedence for endpoint, protocol and timeout.
