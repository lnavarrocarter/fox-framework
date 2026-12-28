#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use fox_framework::telemetry::{
    self, ERROR_TYPE, METHOD, ROUTE, RequestEnd, RequestStart, STATUS_CODE, Telemetry, TraceContext,
};
use opentelemetry::{
    Context, KeyValue,
    metrics::{Histogram, MeterProvider as _, UpDownCounter},
    trace::{
        SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState, TracerProvider as _,
    },
};
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    metrics::{MeterProviderBuilder, PeriodicReader, SdkMeterProvider},
    trace::{SdkTracer, SdkTracerProvider, TracerProviderBuilder},
};
use std::{collections::HashMap, fmt, str::FromStr, sync::Arc, time::Duration};
use tracing_opentelemetry::{OpenTelemetryLayer, OpenTelemetrySpanExt};
use tracing_subscriber::registry::LookupSpan;

#[cfg(feature = "plugin")]
pub mod plugin;

/// Instrumentation scope name for every span and metric emitted here.
pub const SCOPE: &str = "fox";
/// Histogram of request durations in seconds (OTel HTTP semantic conventions).
pub const REQUEST_DURATION: &str = "http.server.request.duration";
/// Up/down counter of requests currently being handled.
pub const ACTIVE_REQUESTS: &str = "http.server.active_requests";

/// Bucket boundaries recommended by the OTel HTTP conventions, in seconds.
const DURATION_BUCKETS: [f64; 14] = [
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];
const MAX_HEADERS: usize = 32;

type TracesHook = Box<dyn FnOnce(TracerProviderBuilder) -> TracerProviderBuilder>;
type MetricsHook = Box<dyn FnOnce(MeterProviderBuilder, Duration) -> MeterProviderBuilder>;

/// Errors from configuring or shutting down the exporters. Messages never
/// include header values.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn invalid(message: impl Into<String>) -> Error {
    Error(message.into())
}

/// Builder for [`FoxOtel`]. Nothing is read from the environment by this crate;
/// see the crate documentation for the upstream exporter's own variables.
pub struct Builder {
    service_name: String,
    endpoint: Option<String>,
    headers: HashMap<String, String>,
    timeout: Duration,
    metric_interval: Duration,
    attributes: Vec<KeyValue>,
    traces: Option<TracesHook>,
    metrics: Option<MetricsHook>,

    #[cfg(feature = "logs")]
    logs: bool,
    #[cfg(feature = "prometheus")]
    prometheus: bool,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("service_name", &self.service_name)
            .field("endpoint", &self.endpoint)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("timeout", &self.timeout)
            .field("metric_interval", &self.metric_interval)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Send traces and metrics (and logs with the `logs` feature) to this
    /// OTLP/HTTP collector base URL, e.g. `http://otel-collector:4318`.
    /// The `/v1/traces`, `/v1/metrics` and `/v1/logs` paths are appended.
    pub fn endpoint(mut self, base_url: impl Into<String>) -> Self {
        self.endpoint = Some(base_url.into());
        self
    }

    /// Add a header to every export request (for example an API key).
    /// Values are never logged or shown in `Debug`.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Per-export timeout (default 10 s, at most 60 s).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Interval between metric exports (default 60 s, between 1 s and 1 h).
    pub fn metric_interval(mut self, interval: Duration) -> Self {
        self.metric_interval = interval;
        self
    }

    /// Add a resource attribute such as `deployment.environment.name`.
    pub fn resource_attribute(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.attributes.push(KeyValue::new(key, value.into()));
        self
    }

    /// Export spans to `exporter` instead of OTLP (tests, custom backends).
    pub fn span_exporter<E>(mut self, exporter: E) -> Self
    where
        E: opentelemetry_sdk::trace::SpanExporter + 'static,
    {
        self.traces = Some(Box::new(move |builder| {
            builder.with_simple_exporter(exporter)
        }));
        self
    }

    /// Push metrics to `exporter` (every [`Builder::metric_interval`] and on
    /// flush) instead of OTLP: tests and custom backends.
    pub fn metric_exporter<E>(mut self, exporter: E) -> Self
    where
        E: opentelemetry_sdk::metrics::exporter::PushMetricExporter,
    {
        self.metrics = Some(Box::new(move |builder, interval| {
            builder.with_reader(
                PeriodicReader::builder(exporter)
                    .with_interval(interval)
                    .build(),
            )
        }));
        self
    }

    /// Also export `tracing` events as OTLP logs; see [`FoxOtel::logs_layer`].
    #[cfg(feature = "logs")]
    pub fn logs(mut self, enabled: bool) -> Self {
        self.logs = enabled;
        self
    }

    /// Also expose metrics in Prometheus text format; see
    /// [`FoxOtel::mount_prometheus`].
    #[cfg(feature = "prometheus")]
    pub fn prometheus(mut self, enabled: bool) -> Self {
        self.prometheus = enabled;
        self
    }

    fn validate(&self) -> Result<(), Error> {
        if self.service_name.trim().is_empty() || self.service_name.len() > 255 {
            return Err(invalid("service name must be 1..=255 bytes"));
        }
        if let Some(endpoint) = &self.endpoint
            && !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
        {
            return Err(invalid("OTLP endpoint must be an http:// or https:// URL"));
        }
        if self.endpoint.is_none() && (self.traces.is_none() || self.metrics.is_none()) {
            #[cfg(feature = "prometheus")]
            let prometheus_only = self.prometheus && self.traces.is_some();
            #[cfg(not(feature = "prometheus"))]
            let prometheus_only = false;
            if !prometheus_only {
                return Err(invalid(
                    "set an OTLP endpoint, or both a span exporter and a metric exporter",
                ));
            }
        }
        if self.timeout.is_zero() || self.timeout > Duration::from_secs(60) {
            return Err(invalid("export timeout must be within (0, 60s]"));
        }
        if self.metric_interval < Duration::from_secs(1)
            || self.metric_interval > Duration::from_secs(3600)
        {
            return Err(invalid("metric interval must be within [1s, 1h]"));
        }
        if self.headers.len() > MAX_HEADERS {
            return Err(invalid("at most 32 export headers are allowed"));
        }
        Ok(())
    }

    fn signal_url(&self, path: &str) -> Option<String> {
        self.endpoint
            .as_ref()
            .map(|base| format!("{}/{path}", base.trim_end_matches('/')))
    }

    /// Build the providers. Install [`FoxOtel::layer`] in your subscriber and
    /// pass [`FoxOtel::telemetry`] to `App::telemetry`.
    pub fn build(mut self) -> Result<FoxOtel, Error> {
        self.validate()?;
        let resource = Resource::builder_empty()
            .with_service_name(self.service_name.clone())
            .with_attributes(std::mem::take(&mut self.attributes))
            .build();

        // Some when an OTLP exporter (bounded by `timeout`) is built.
        let mut export_timeout = None;
        let mut traces = SdkTracerProvider::builder().with_resource(resource.clone());
        traces = match self.traces.take() {
            Some(hook) => hook(traces),
            None => {
                let exporter = opentelemetry_otlp::SpanExporter::builder()
                    .with_http()
                    .with_protocol(Protocol::HttpBinary)
                    .with_endpoint(self.signal_url("v1/traces").expect("validated"))
                    .with_timeout(self.timeout)
                    .with_headers(self.headers.clone())
                    .build()
                    .map_err(|error| invalid(format!("OTLP span exporter: {error}")))?;
                export_timeout = Some(self.timeout);
                traces.with_batch_exporter(exporter)
            }
        };
        let tracer_provider = traces.build();

        let mut metrics = SdkMeterProvider::builder().with_resource(resource.clone());
        metrics = match self.metrics.take() {
            Some(hook) => hook(metrics, self.metric_interval),
            None => match self.signal_url("v1/metrics") {
                Some(url) => {
                    let exporter = opentelemetry_otlp::MetricExporter::builder()
                        .with_http()
                        .with_protocol(Protocol::HttpBinary)
                        .with_endpoint(url)
                        .with_timeout(self.timeout)
                        .with_headers(self.headers.clone())
                        .build()
                        .map_err(|error| invalid(format!("OTLP metric exporter: {error}")))?;
                    export_timeout = Some(self.timeout);
                    metrics.with_reader(
                        PeriodicReader::builder(exporter)
                            .with_interval(self.metric_interval)
                            .build(),
                    )
                }
                None => metrics,
            },
        };
        #[cfg(feature = "prometheus")]
        let registry = if self.prometheus {
            let registry = prometheus::Registry::new();
            let exporter = opentelemetry_prometheus::exporter()
                .with_registry(registry.clone())
                .build()
                .map_err(|error| invalid(format!("Prometheus exporter: {error}")))?;
            metrics = metrics.with_reader(exporter);
            Some(registry)
        } else {
            None
        };
        let meter_provider = metrics.build();

        #[cfg(feature = "logs")]
        let logger_provider = match (self.logs, self.signal_url("v1/logs")) {
            (false, _) => None,
            (true, None) => return Err(invalid("log export needs an OTLP endpoint")),
            (true, Some(url)) => {
                let exporter = opentelemetry_otlp::LogExporter::builder()
                    .with_http()
                    .with_protocol(Protocol::HttpBinary)
                    .with_endpoint(url)
                    .with_timeout(self.timeout)
                    .with_headers(self.headers.clone())
                    .build()
                    .map_err(|error| invalid(format!("OTLP log exporter: {error}")))?;
                export_timeout = Some(self.timeout);
                Some(
                    opentelemetry_sdk::logs::SdkLoggerProvider::builder()
                        .with_resource(resource)
                        .with_batch_exporter(exporter)
                        .build(),
                )
            }
        };

        let meter = meter_provider.meter(SCOPE);
        let instruments = Arc::new(Instruments {
            duration: meter
                .f64_histogram(REQUEST_DURATION)
                .with_unit("s")
                .with_description("Duration of HTTP server requests.")
                .with_boundaries(DURATION_BUCKETS.to_vec())
                .build(),
            active: meter
                .i64_up_down_counter(ACTIVE_REQUESTS)
                .with_unit("{request}")
                .with_description("Number of active HTTP server requests.")
                .build(),
        });
        Ok(FoxOtel {
            export_timeout,
            tracer: tracer_provider.tracer(SCOPE),
            tracer_provider,
            meter_provider,
            instruments,
            #[cfg(feature = "logs")]
            logger_provider,
            #[cfg(feature = "prometheus")]
            registry,
        })
    }
}

struct Instruments {
    duration: Histogram<f64>,
    active: UpDownCounter<i64>,
}

/// Installed OpenTelemetry pipelines for one Fox application.
pub struct FoxOtel {
    /// The OTLP exporters' per-export timeout, when any is built.
    pub(crate) export_timeout: Option<Duration>,
    tracer: SdkTracer,
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
    instruments: Arc<Instruments>,
    #[cfg(feature = "logs")]
    logger_provider: Option<opentelemetry_sdk::logs::SdkLoggerProvider>,
    #[cfg(feature = "prometheus")]
    registry: Option<prometheus::Registry>,
}

impl fmt::Debug for FoxOtel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FoxOtel").finish_non_exhaustive()
    }
}

impl FoxOtel {
    /// Start configuring exporters for `service_name` (`service.name`).
    pub fn builder(service_name: impl Into<String>) -> Builder {
        Builder {
            service_name: service_name.into(),
            endpoint: None,
            headers: HashMap::new(),
            timeout: Duration::from_secs(10),
            metric_interval: Duration::from_secs(60),
            attributes: Vec::new(),
            traces: None,
            metrics: None,
            #[cfg(feature = "logs")]
            logs: false,
            #[cfg(feature = "prometheus")]
            prometheus: false,
        }
    }

    /// `tracing` layer that turns spans (including Fox's `http.request`) into
    /// OpenTelemetry spans.
    pub fn layer<S>(&self) -> OpenTelemetryLayer<S, SdkTracer>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span>,
    {
        tracing_opentelemetry::layer().with_tracer(self.tracer.clone())
    }

    /// `tracing` layer that exports events as OTLP logs, when enabled.
    #[cfg(feature = "logs")]
    pub fn logs_layer(
        &self,
    ) -> Option<
        opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge<
            opentelemetry_sdk::logs::SdkLoggerProvider,
            opentelemetry_sdk::logs::SdkLogger,
        >,
    > {
        self.logger_provider
            .as_ref()
            .map(opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new)
    }

    /// Request hook for `App::telemetry`: parents the request span on the
    /// incoming `traceparent` and records the RED metrics per route.
    pub fn telemetry(&self) -> OtelTelemetry {
        OtelTelemetry {
            instruments: self.instruments.clone(),
        }
    }

    /// Mount a Prometheus text endpoint at `path` (for example `/metrics`).
    #[cfg(feature = "prometheus")]
    pub fn mount_prometheus(
        &self,
        app: fox_framework::App,
        path: &str,
    ) -> Result<fox_framework::App, Error> {
        let registry = self
            .registry
            .clone()
            .ok_or_else(|| invalid("Prometheus is not enabled on the builder"))?;
        app.route(fox_framework::Method::GET, path, move |_| {
            prometheus_response(registry.clone())
        })
        .map_err(|error| invalid(format!("cannot mount Prometheus route: {error}")))
    }

    /// Export everything buffered so far.
    pub fn force_flush(&self) -> Result<(), Error> {
        self.tracer_provider
            .force_flush()
            .map_err(|error| invalid(format!("trace flush: {error}")))?;
        self.meter_provider
            .force_flush()
            .map_err(|error| invalid(format!("metric flush: {error}")))?;
        #[cfg(feature = "logs")]
        if let Some(logs) = &self.logger_provider {
            logs.force_flush()
                .map_err(|error| invalid(format!("log flush: {error}")))?;
        }
        Ok(())
    }

    /// Like [`FoxOtel::shutdown`], within `timeout` where the SDK allows it:
    /// the signals shut down side by side, the trace and log processors are
    /// given `timeout`, and the OTLP exporters' own [`Builder::timeout`]
    /// bounds each export. A custom exporter that ignores its timeout can
    /// still run longer.
    ///
    /// **Metrics are not bounded by `timeout`.** `opentelemetry_sdk` 0.33
    /// ignores the meter provider's shutdown timeout, and its periodic reader
    /// waits for the final export (and for `force_flush`) up to a fixed 5 s.
    /// So this call can take up to 5 s for metrics, whatever `timeout` is.
    pub fn shutdown_within(&self, timeout: Duration) -> Result<(), Error> {
        std::thread::scope(|scope| {
            let traces = scope.spawn(|| self.tracer_provider.shutdown_with_timeout(timeout));
            let metrics = scope.spawn(|| self.meter_provider.shutdown_with_timeout(timeout));
            #[cfg(feature = "logs")]
            if let Some(logs) = &self.logger_provider {
                logs.shutdown_with_timeout(timeout)
                    .map_err(|error| invalid(format!("log shutdown: {error}")))?;
            }
            let joined = |handle: std::thread::ScopedJoinHandle<'_, _>, signal: &str| {
                handle
                    .join()
                    .map_err(|_| invalid(format!("{signal} shutdown panicked")))
            };
            let traces = joined(traces, "trace")?;
            let metrics = joined(metrics, "metric")?;
            traces.map_err(|error| invalid(format!("trace shutdown: {error}")))?;
            metrics.map_err(|error| invalid(format!("metric shutdown: {error}")))
        })
    }

    /// Flush and stop every exporter. Call it after the server has drained.
    pub fn shutdown(&self) -> Result<(), Error> {
        let traces = self.tracer_provider.shutdown();
        let metrics = self.meter_provider.shutdown();
        #[cfg(feature = "logs")]
        if let Some(logs) = &self.logger_provider {
            logs.shutdown()
                .map_err(|error| invalid(format!("log shutdown: {error}")))?;
        }
        traces.map_err(|error| invalid(format!("trace shutdown: {error}")))?;
        metrics.map_err(|error| invalid(format!("metric shutdown: {error}")))
    }
}

/// The Prometheus text exposition of `registry`, for the `/metrics` route.
#[cfg(feature = "prometheus")]
async fn prometheus_response(
    registry: prometheus::Registry,
) -> Result<fox_framework::Response, fox_framework::HttpError> {
    use prometheus::Encoder as _;
    let mut body = Vec::new();
    prometheus::TextEncoder::new()
        .encode(&registry.gather(), &mut body)
        .map_err(|_| fox_framework::HttpError::internal("metrics encoding failed"))?;
    let mut response = fox_framework::text(
        String::from_utf8(body)
            .map_err(|_| fox_framework::HttpError::internal("metrics encoding failed"))?,
    );
    response.headers_mut().insert(
        "content-type",
        "text/plain; version=0.0.4; charset=utf-8"
            .parse()
            .expect("static header value"),
    );
    Ok(response)
}

/// The [`Telemetry`] hook returned by [`FoxOtel::telemetry`].
#[derive(Clone)]
pub struct OtelTelemetry {
    instruments: Arc<Instruments>,
}

impl fmt::Debug for OtelTelemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtelTelemetry").finish_non_exhaustive()
    }
}

/// Convert a validated W3C context into an OpenTelemetry remote parent.
pub fn remote_context(context: &TraceContext) -> Context {
    let state = context
        .tracestate()
        .and_then(|state| TraceState::from_str(state).ok())
        .unwrap_or_default();
    let span_context = SpanContext::new(
        TraceId::from_bytes(context.trace_id()),
        SpanId::from_bytes(context.parent_id()),
        TraceFlags::new(context.flags()),
        true,
        state,
    );
    Context::new().with_remote_span_context(span_context)
}

impl Telemetry for OtelTelemetry {
    fn start(&self, request: &RequestStart<'_>) -> tracing::Span {
        let span = telemetry::request_span(request);
        if let Some(context) = request.trace_context {
            // Fails only when the span is disabled (no subscriber); nothing to parent.
            let _ = span.set_parent(remote_context(context));
        }
        self.instruments
            .active
            .add(1, &[KeyValue::new(METHOD, request.method)]);
        span
    }

    fn finish(&self, _span: &tracing::Span, request: &RequestEnd<'_>) {
        self.instruments
            .active
            .add(-1, &[KeyValue::new(METHOD, request.start.method)]);
        let mut attributes = vec![
            KeyValue::new(METHOD, request.start.method),
            KeyValue::new(ROUTE, request.start.route_label().to_owned()),
        ];
        match request.status {
            Some(status) => {
                attributes.push(KeyValue::new(STATUS_CODE, i64::from(status)));
                if status >= 500 {
                    attributes.push(KeyValue::new(ERROR_TYPE, status.to_string()));
                }
            }
            None => attributes.push(KeyValue::new(ERROR_TYPE, telemetry::CANCELLED)),
        }
        self.instruments
            .duration
            .record(request.elapsed.as_secs_f64(), &attributes);
    }
}
