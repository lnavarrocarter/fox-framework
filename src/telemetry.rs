//! Stable request tracing conventions and W3C trace-context parsing.
//!
//! Every request served by Fox runs inside one `tracing` span named
//! [`REQUEST_SPAN`] with target [`TARGET`]. Its fields follow the OpenTelemetry
//! HTTP semantic conventions; adapters such as `fox-otel` rely on these names.
//! The core never depends on OpenTelemetry: it only parses the incoming
//! `traceparent`/`tracestate` headers and hands them to a [`Telemetry`] hook.

use crate::HeaderMap;
use std::{fmt, time::Duration};

/// `tracing` target of every span and event defined by these conventions.
pub const TARGET: &str = "fox::http";
/// Name of the per-request server span.
pub const REQUEST_SPAN: &str = "http.request";
/// Span field: normalized HTTP method (`GET`…, or `_OTHER`).
pub const METHOD: &str = "http.request.method";
/// Span field: registered route pattern (`/users/:id`), never the raw path.
pub const ROUTE: &str = "http.route";
/// Span field: response status code, recorded when the response is ready.
pub const STATUS_CODE: &str = "http.response.status_code";
/// Span field: low-cardinality error class (`500`…) for 5xx responses.
pub const ERROR_TYPE: &str = "error.type";
/// Span field: generated request identifier when observability is enabled.
pub const REQUEST_ID: &str = "fox.request_id";
/// Route label used when no registered route matches.
pub const UNMATCHED_ROUTE: &str = "unmatched";
/// `error.type` of a request dropped before a response existed (client
/// disconnect, forced shutdown).
pub const CANCELLED: &str = "cancelled";

const MAX_TRACESTATE_BYTES: usize = 512;
const MAX_TRACESTATE_MEMBERS: usize = 32;

/// A validated W3C trace context from the `traceparent`/`tracestate` headers.
#[derive(Clone, PartialEq, Eq)]
pub struct TraceContext {
    trace_id: [u8; 16],
    parent_id: [u8; 8],
    flags: u8,
    tracestate: Option<String>,
}

impl TraceContext {
    /// Parse the incoming headers. Invalid or absent `traceparent` yields `None`;
    /// an oversized or malformed `tracestate` is dropped, as the spec requires.
    pub fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let mut values = headers.get_all("traceparent").iter();
        let traceparent = values.next()?.to_str().ok()?;
        if values.next().is_some() {
            return None;
        }
        let mut context = Self::parse(traceparent)?;
        context.tracestate = tracestate(headers);
        Some(context)
    }

    /// Parse a `traceparent` value (version `00`, or a future version's prefix).
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let bytes = value.as_bytes();
        if bytes.len() < 55 || bytes[2] != b'-' || bytes[35] != b'-' || bytes[52] != b'-' {
            return None;
        }
        let version = hex::<1>(&value[..2])?[0];
        if version == 0xff || (version == 0 && bytes.len() != 55) {
            return None;
        }
        if version != 0 && bytes.len() > 55 && bytes[55] != b'-' {
            return None;
        }
        let trace_id = hex::<16>(&value[3..35])?;
        let parent_id = hex::<8>(&value[36..52])?;
        let flags = hex::<1>(&value[53..55])?[0];
        if trace_id == [0; 16] || parent_id == [0; 8] {
            return None;
        }
        Some(Self {
            trace_id,
            parent_id,
            flags,
            tracestate: None,
        })
    }

    /// The 16-byte trace identifier.
    pub fn trace_id(&self) -> [u8; 16] {
        self.trace_id
    }

    /// The caller's 8-byte span identifier (the parent of the server span).
    pub fn parent_id(&self) -> [u8; 8] {
        self.parent_id
    }

    /// Trace flags; bit 0 is `sampled`.
    pub fn flags(&self) -> u8 {
        self.flags
    }

    /// Whether the caller sampled this trace.
    pub fn sampled(&self) -> bool {
        self.flags & 1 == 1
    }

    /// The validated `tracestate` header, if present and well formed.
    pub fn tracestate(&self) -> Option<&str> {
        self.tracestate.as_deref()
    }

    /// Serialize back to a version-`00` `traceparent` value.
    pub fn to_traceparent(&self) -> String {
        let mut out = String::with_capacity(55);
        out.push_str("00-");
        push_hex(&mut out, &self.trace_id);
        out.push('-');
        push_hex(&mut out, &self.parent_id);
        out.push('-');
        push_hex(&mut out, &[self.flags]);
        out
    }
}

impl fmt::Debug for TraceContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraceContext")
            .field("traceparent", &self.to_traceparent())
            .field("tracestate", &self.tracestate)
            .finish()
    }
}

fn tracestate(headers: &HeaderMap) -> Option<String> {
    let mut combined = String::new();
    for value in headers.get_all("tracestate") {
        let value = value.to_str().ok()?;
        if !combined.is_empty() {
            combined.push(',');
        }
        combined.push_str(value);
        if combined.len() > MAX_TRACESTATE_BYTES {
            return None;
        }
    }
    let members: Vec<_> = combined
        .split(',')
        .map(str::trim)
        .filter(|member| !member.is_empty())
        .collect();
    if members.is_empty() || members.len() > MAX_TRACESTATE_MEMBERS {
        return None;
    }
    for member in &members {
        let (key, value) = member.split_once('=')?;
        let key_ok = !key.is_empty()
            && key.len() <= 256
            && key.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'_' | b'-' | b'*' | b'/' | b'@')
            });
        let value_ok = !value.is_empty()
            && value.len() <= 256
            && value
                .bytes()
                .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b',' && byte != b'=')
            && !value.ends_with(' ');
        if !key_ok || !value_ok {
            return None;
        }
    }
    Some(members.join(","))
}

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0; N];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        out[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(out)
}

fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
}

/// Normalize a method to a fixed label set, as the OTel conventions require.
pub fn method_label(method: &crate::Method) -> &'static str {
    match method.as_str() {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "OPTIONS" => "OPTIONS",
        "TRACE" => "TRACE",
        "CONNECT" => "CONNECT",
        _ => "_OTHER",
    }
}

/// What a [`Telemetry`] hook knows about a request when it starts.
#[derive(Debug)]
pub struct RequestStart<'a> {
    /// Normalized method label (see [`method_label`]).
    pub method: &'static str,
    /// Registered route pattern, or `None` when no route matches.
    pub route: Option<&'a str>,
    /// Validated incoming W3C trace context, if any.
    pub trace_context: Option<&'a TraceContext>,
}

impl RequestStart<'_> {
    /// The route label: the pattern, or [`UNMATCHED_ROUTE`].
    pub fn route_label(&self) -> &str {
        self.route.unwrap_or(UNMATCHED_ROUTE)
    }
}

/// What a [`Telemetry`] hook learns when the response is ready.
#[derive(Debug)]
pub struct RequestEnd<'a> {
    /// The same start information.
    pub start: &'a RequestStart<'a>,
    /// Final status code, including 500 for panics and 408 for deadlines, or
    /// `None` when the request was dropped before a response existed.
    pub status: Option<u16>,
    /// Time from headers received to response ready (excludes body streaming).
    pub elapsed: Duration,
}

/// Hook that observes every request; installed with [`crate::App::telemetry`].
///
/// The default methods implement the stable conventions without any exporter,
/// so implementors typically call [`request_span`] and add their own work.
pub trait Telemetry: Send + Sync + 'static {
    /// Create the request span. The handler runs inside it.
    fn start(&self, request: &RequestStart<'_>) -> tracing::Span {
        request_span(request)
    }

    /// Called exactly once per request, after the status is recorded on the
    /// span; also for requests cancelled before a response, where
    /// `RequestEnd::status` is `None` and `error.type` is [`CANCELLED`].
    fn finish(&self, _span: &tracing::Span, _request: &RequestEnd<'_>) {}
}

/// The conventions with no exporter; used when no hook is installed.
#[derive(Debug, Default)]
pub struct Conventions;

impl Telemetry for Conventions {}

/// Build the conventional `http.request` span for a request.
pub fn request_span(request: &RequestStart<'_>) -> tracing::Span {
    tracing::info_span!(
        target: "fox::http",
        "http.request",
        otel.kind = "server",
        otel.name = %format_args!("{} {}", request.method, request.route_label()),
        http.request.method = request.method,
        http.route = request.route_label(),
        http.response.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
        fox.request_id = tracing::field::Empty,
    )
}

pub(crate) fn record_cancelled(span: &tracing::Span) {
    span.record(ERROR_TYPE, CANCELLED);
    span.record("otel.status_code", "ERROR");
}

pub(crate) fn record_status(span: &tracing::Span, status: u16) {
    span.record(STATUS_CODE, status);
    if status >= 500 {
        span.record(ERROR_TYPE, status);
        span.record("otel.status_code", "ERROR");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn parses_and_round_trips_a_valid_traceparent() {
        let context = TraceContext::parse(VALID).unwrap();
        assert!(context.sampled());
        assert_eq!(context.to_traceparent(), VALID);
        assert_eq!(context.parent_id()[7], 0xb7);
    }

    #[test]
    fn rejects_malformed_traceparents() {
        for value in [
            "",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-1",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        ] {
            assert!(TraceContext::parse(value).is_none(), "{value:?}");
        }
    }

    #[test]
    fn accepts_future_versions_by_prefix() {
        let future = "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-more";
        assert!(TraceContext::parse(future).is_some());
    }

    #[test]
    fn tracestate_is_kept_only_when_well_formed() {
        let mut headers = HeaderMap::new();
        headers.insert("traceparent", VALID.parse().unwrap());
        headers.insert(
            "tracestate",
            "congo=t61rcWkgMzE, rojo=00f067aa0ba902b7".parse().unwrap(),
        );
        let context = TraceContext::from_headers(&headers).unwrap();
        assert_eq!(
            context.tracestate(),
            Some("congo=t61rcWkgMzE,rojo=00f067aa0ba902b7")
        );

        headers.insert("tracestate", "bad key=1".parse().unwrap());
        let context = TraceContext::from_headers(&headers).unwrap();
        assert_eq!(context.tracestate(), None);

        headers.insert("tracestate", "a=".repeat(300).parse().unwrap());
        assert_eq!(
            TraceContext::from_headers(&headers).unwrap().tracestate(),
            None
        );
    }

    #[test]
    fn duplicate_traceparent_headers_are_ignored() {
        let mut headers = HeaderMap::new();
        headers.append("traceparent", VALID.parse().unwrap());
        headers.append("traceparent", VALID.parse().unwrap());
        assert!(TraceContext::from_headers(&headers).is_none());
    }
}
