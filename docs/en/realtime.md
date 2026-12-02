# Bounded SSE and WebSockets

[Guide](index.md) | [Español](../es/realtime.md)

The opt-in native `streaming` feature implements
[#84](https://github.com/lnavarrocarter/fox-framework/issues/84).
No endpoint is registered automatically. Core-only WASM and the existing
`Response = http::Response<Full<Bytes>>` API remain unchanged.

```sh
cargo run --locked --features streaming --example realtime
curl -N http://127.0.0.1:3000/events
cargo test --locked --features streaming --test streaming
```

The example binds loopback and allows the exact WebSocket Origin
`http://127.0.0.1:3000`. This is neither authentication nor TLS.
Apply application permissions before creating streams/upgrades, and configure
an explicit browser Origin policy. Missing Origin is denied unless non-browser
clients are explicitly enabled. Forwarding headers do not establish trust.

## Admission and budgets

`Realtime::new(StreamLimits)` validates finite settings. Defaults are 64 active
SSE bodies/upgraded sockets, 16 queued events, 64 KiB per encoded event or
WebSocket frame/message, 8 MiB admitted data, 4096 admitted items, and a
60-second absolute lifetime. Saturation is immediate HTTP 503.

SSE `send` awaits queue capacity; success means admission, not peer delivery.
Budget errors are explicit. Cloned senders share aggregate budgets. Drop every
sender to finish; `closed()` signals body loss. Encoded event fields reject
newline/NUL injection, and data newlines follow event-stream normalization.
JSON data uses the ordinary serializer, not HTML interpolation.

WebSockets use a maintained protocol implementation with frame/message caps.
Receive/send operations count application messages and controls against shared
direction budgets; protocol framing and automatic control replies are not a
wire-byte meter. This is not a hard heap cap or bandwidth guarantee.
Ping/pong and normal close use the protocol implementation; `close()` flushes
the close handshake. Unsupported handshake versions receive HTTP 426/version13.

## Compatibility, middleware, and cancellation

A stream response retains the public buffered Response type. A private,
single-use extension carries its eventual body to the server. Ordinary status,
header, CORS, quota and authorization middleware still apply. The actual stream
is **not** contained in the empty `Full` body: buffering/compression middleware
must be stream-aware, not transform it as if it were the payload.
Use `streaming::is_event_stream(&response)` to detect that transport extension.

HEAD suppresses the event body without inventing Content-Length zero and releases
stream capacity. SSE must retain status200; invalid/consumed body state is an
explicit internal error. The transport removes caller Content-Length and
Transfer-Encoding for dynamic event bodies.

Event responses explicitly use `Connection: close`: no following HTTP request
can bypass their connection deadline. An independent connection timer covers
blocked socket flushes even when Hyper stops polling the body. Capacity is held
through transport completion, not just body production. Ordinary buffered
responses retain their previous keepalive behavior.

Disconnect closes SSE producers. WebSocket IO exposes disconnect/protocol errors;
callbacks are cooperative trusted Rust, not a sandbox. Stream lifetime and server
shutdown cancel callbacks and close transports; shutdown does not promise a final
WebSocket close frame or delivery of queued events. Upgrades join the server's
bounded task/drain lifecycle rather than becoming detached connection tasks.
Native blocking code still cannot be preempted safely.

Transport observations retain their H4 meaning: request-future completion is not
stream completion or successful wire delivery. No new raw URL, token, body or
peer labels are introduced.

Actual TCP regressions cover SSE bytes/Unicode, bounded backpressure, item and
aggregate limits, HEAD, disconnect, lifetime, shutdown, buffered API compatibility,
WebSocket Origin/key/version rejection, saturation, echo/ping/close and limits.
Real Safari/iPhone and Chrome/Android acceptance is a separate
[physical-device gate](mobile-h5-h7.md).
