# Telemetry: tracing conventions and OpenTelemetry

[Guide](index.md) | [Español](../es/telemetry.md)

**Status:** available on the `server` feature (conventions) and in the
`fox-otel` crate (exporter). Tracked in [#106](https://github.com/lnavarrocarter/fox-framework/issues/106).

## Request span conventions

Every request runs inside one `tracing` span. These names are a stable
contract: adapters and dashboards rely on them, and they follow the
OpenTelemetry HTTP semantic conventions.

| Item | Value |
| --- | --- |
| Target | `fox::http` (`telemetry::TARGET`) |
| Span name | `http.request` (`telemetry::REQUEST_SPAN`); `otel.name` is `METHOD route`, e.g. `GET /users/:id` |
| `otel.kind` | `server` |
| `http.request.method` | `GET`, `POST`… or `_OTHER` for non-standard methods |
| `http.route` | The registered pattern (`/users/:id`), or `unmatched`; **never** the raw path |
| `http.response.status_code` | Final status, including 500 for a panicking handler and 408 for the request deadline |
| `error.type`, `otel.status_code` | `500`… and `ERROR` for 5xx responses; `cancelled` and `ERROR` when the client disconnects or a forced shutdown drops the request before a response exists (no status code then) |
| `fox.request_id` | The generated `x-request-id`, when [observability](http-adapters.md) is enabled |

Handlers and middleware run inside the span, so their own `tracing` events and
child spans are correlated automatically. The span covers the time until the
response headers are ready; streaming a body (SSE, large downloads) happens
after it closes.

No query string, header, body or peer address is recorded. Routes are patterns,
so labels derived from them have bounded cardinality.

## W3C trace context

`traceparent` and `tracestate` are parsed per the
[W3C Trace Context](https://www.w3.org/TR/trace-context/) rules:

- `traceparent` must be well-formed lowercase hex, with non-zero trace and
  parent ids; version `ff` is rejected and future versions are accepted by
  prefix. Duplicate `traceparent` headers make the context invalid.
- `tracestate` is kept only when it has at most 32 members, at most 512 bytes
  and valid keys and values; otherwise it is dropped and the trace continues.

Handlers read the validated context with `Request::trace_context()`. The core
does not depend on OpenTelemetry; it hands the context to the telemetry hook.

## Telemetry hook

`App::telemetry(hook)` installs a `telemetry::Telemetry` implementation:

- `start(&RequestStart) -> tracing::Span` creates the request span. The default
  is `telemetry::request_span`, which applies the conventions above.
- `finish(&Span, &RequestEnd)` runs exactly once per request with the status and
  elapsed time, after the status is recorded on the span. It also runs when the
  request is dropped before a response exists; `RequestEnd::status` is then
  `None`, so gauges such as active requests never leak.

Without a hook the conventions still apply (`telemetry::Conventions`). Any
`tracing` subscriber, such as `tracing-subscriber`'s formatter, sees the spans.

## OpenTelemetry export with `fox-otel`

```rust,ignore
let otel = fox_otel::FoxOtel::builder("checkout")
    .endpoint("http://otel-collector:4318")
    .build()?;
tracing_subscriber::registry().with(otel.layer()).init();
let app = FoxFactory::create(config)?.telemetry(otel.telemetry());
// … serve, then after the server drains:
otel.shutdown()?;
```

- **Traces:** OTLP/HTTP with protobuf and `rustls`, batched. The request span is
  parented on the incoming `traceparent`, so a trace continues across services.
- **Metrics:** `http.server.request.duration` (histogram, seconds, OTel bucket
  boundaries) by method, route, status and `error.type`; and
  `http.server.active_requests` (up/down counter) by method. Exported every
  60 s by default (`metric_interval`).
- **Logs:** with the `logs` feature, `FoxOtel::logs_layer()` exports `tracing`
  events as OTLP logs correlated to their span.
- **Prometheus:** with the `prometheus` feature, `FoxOtel::mount_prometheus(app,
  "/metrics")` serves the same metrics in Prometheus text format.

Configuration is explicit: `fox-otel` reads no environment variables. The
upstream OTLP exporter still honours `OTEL_EXPORTER_OTLP_*HEADERS` and
`*_COMPRESSION` if they are set, and the batch span processor honours
`OTEL_BSP_*`; the explicit endpoint, protocol and timeout always win. Header
values (API keys) never appear in `Debug` output or errors.

Call `force_flush()` or `shutdown()` after `serve_until` returns so buffered
spans and metrics are exported before the process exits.

## As a plugin

With the `plugin` feature, `fox_otel::plugin::OtelPlugin` (`otel`) does the
wiring above as a [plugin](plugin-api.md#plugins-for-the-integration-crates):

```rust,ignore
use fox_otel::{FoxOtel, plugin::{OtelPlugin, OtelPluginConfig}};

let otel = FoxOtel::builder("checkout")
    .endpoint("http://otel-collector:4318")
    .build()?;
tracing_subscriber::registry().with(otel.layer()).init();
let app = FoxFactory::create(config)?
    .plugin(OtelPlugin::new(otel, OtelPluginConfig::default())?)?;
// serve_until flushes and stops the exporters after the drain.
```

It installs the request hook (the app's own `App::telemetry` still wins),
provides the `FoxOtel` as a service, serves Prometheus text at
`OtelPluginConfig::prometheus_path` (feature `prometheus`; needs the
builder's `prometheus(true)`), and on shutdown runs `FoxOtel::shutdown` on
the blocking pool, with at least `flush_timeout` (5 s) even past
`shutdown_timeout`; a failed flush fails `serve_until`. Install `FoxOtel::layer`
first: Fox has no global subscriber.
