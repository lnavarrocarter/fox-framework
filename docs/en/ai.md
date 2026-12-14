# Typed AI data

[Español](../es/ai.md) | [H5–H7 scope](mobile-h5-h7.md)

The optional native `ai` feature provides `fox_framework::ai::DataClient`.
It enables the HTTP adapter, not AI inside the pure engine or core-only WASM.
This is the reduced #85 adapter, not a port of historical agents, vector
databases, model catalogs or autonomous tool execution.

## Explicit configuration

Construct a trusted `Arc<Engine>` with the closed root record used by your
registered Fox components. Pass it to `DataClient::new` with a `Config`.
`Config::new(endpoint, model)` starts HTTPS-only with no credential and default
finite limits; fields can be configured explicitly as below:

```rust,no_run
# #[cfg(feature = "ai")]
# fn example(engine: std::sync::Arc<fox_framework::template::Engine>)
#     -> Result<(), fox_framework::ai::ConfigError> {
use fox_framework::ai::{Config, DataClient, EndpointPolicy, Limits};

let client = DataClient::new(Config {
    // Application configuration: a complete chat-completions endpoint,
    // not a base URL. This example does not contact a provider.
    endpoint: "https://provider.invalid/custom/chat/completions".into(),
    model: "your-explicit-model".into(),
    api_key: None, // Supply an explicit secret only when your provider requires it.
    endpoint_policy: EndpointPolicy::HttpsOnly,
    limits: Limits::default(),
}, engine)?;
# let _ = client;
# Ok(())
# }
```

Clone the immutable client into handlers; clones share pooling and capacity.
Call `client.generate(prompt).await` to obtain a fully validated
`serde_json::Value`. Render that value separately using only trusted compiled
Fox templates/components. Generated HTML-looking strings remain data and must
receive the renderer's normal context-aware escaping. Neither this adapter nor
JSON type validation establishes factual accuracy, authorization or safe URLs.

There is no default vendor/model, environment credential lookup, model
discovery, credential fallback, retry, repair loop, proxy discovery or redirect
following. HTTPS uses normal certificate verification. Explicit
`EndpointPolicy::LoopbackHttp` additionally permits HTTP to literal loopback
IPv4/IPv6 addresses, never DNS names (including `localhost`) or LAN addresses.
HTTP development traffic, including any supplied credential, is cleartext.
URLs containing userinfo, queries or fragments are rejected. The endpoint is
trusted operator configuration, not an arbitrary user-supplied fetch target;
HTTPS does not by itself prevent server-side access to private networks.

## Wire contract and optional fields

The adapter sends one chat-completions POST: explicit `model`, `n: 1`,
`stream: false`, `response_format: {"type":"json_object"}`, a system message
containing `Engine::data_schema()`, and one user message containing the prompt.
It does **not** request a vendor-specific strict schema dialect: those often
require every field, conflicting with Fox's omittable, non-nullable properties.
The provider must support JSON object mode and the conventional chat-completions
response envelope; unsupported providers fail rather than silently downgrade.

Only one assistant choice ending with `finish_reason: "stop"` and string content
is accepted. Refusals, tool/function calls, truncation, multiple choices,
markdown fences and malformed JSON fail. A `refusal`, `tool_calls` or
`function_call` field that is `null`, empty (`[]`, `{}`) or an empty string
counts as absent, since OpenAI-compatible servers such as vLLM send it that way. The final JSON must pass
`Engine::validate_data`, including closed records and optional/nullable
semantics, before it is returned. The adapter never runs engine helpers,
renders a fake template, compiles generated `.fox`, executes scripts or invokes
tools. There is no partial streamed result.

## Bounds, cancellation and errors

`Limits` defaults: 16 KiB prompt, 64 KiB exported schema, 512 KiB serialized
request, 1 MiB complete upstream response, 30 seconds total cooperative timeout,
and four shared concurrent generations. Each byte limit must be between 1 byte and 16 MiB;
timeout must be positive and at most 300 seconds; concurrency must be 1–1,024.
These are ceilings, not reservations or provider token limits. The provider may
still charge for work completed before cancellation.

Prompts count UTF-8 bytes. Serialized schema/request writes are bounded.
Responses are read incrementally with actual-byte checks even without
`Content-Length` or with chunked transfer encoding. Envelope bytes count too;
the adapter never buffers an unbounded response before checking size. Non-2xx
bodies are not read. No capacity queue is created: excess work immediately
returns `Error::Saturated`. Dropping the generation future drops the upstream
request/body future and releases its permit; there are no detached tasks.
Native synchronous schema export, bounded JSON processing and engine validation
are not preemptible, so this is not a hard real-time CPU deadline or sandbox.

`ConfigError` and `Error` retain no provider text, prompt, credential, transport
error, URL, or validation data. `Config`/`DataClient` debug output redacts provider
configuration; bearer headers are marked sensitive. No logging is performed.
`Error::Upstream` retains only the status; `Error::status()` recommends a local
handler status (503 capacity, 413 request limits, 504 timeout, otherwise 502).
Do not log your own prompts, returned data, raw config fields or secret strings.

## Deterministic validation

`cargo test --locked --features ai --test ai` exercises ephemeral loopback
HTTP mock providers: request shape/schema, optional fields, closed-record/type
rejection, malformed/oversized/chunked responses, timeout, saturation,
cancellation, disconnection/recovery, endpoint policy and redirect refusal.
No real provider, API key, fixed vendor or model is required.
