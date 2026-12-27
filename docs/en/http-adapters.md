# Typed HTTP and rendering adapters

[Guide](index.md) | [Español](../es/http-adapters.md)

Implemented, opt-in server APIs from H3/H4. Existing plain
routes, `Request::json` and default `server` behavior remain compatible.
No model, database, authentication or deployment provider is invoked implicitly.

## Runnable integration

```sh
cargo run --locked --example web_api
```

```sh
curl http://127.0.0.1:3000/
curl -H 'Content-Type: application/json' -d '{"title":"Hello"}' http://127.0.0.1:3000/pages/42
curl http://127.0.0.1:3000/openapi.json
```

The [source](../../examples/web_api.rs) compiles an immutable bundle at startup,
registers typed JSON, explicitly mounts OpenAPI and enables bounded transport
observations. Ctrl-C drains the server. No AI or network data provider is needed.

## Complete HTML without blocking the async executor

`render::HttpRenderer::new(Arc<CompiledBundle>, concurrency)` validates a finite
positive permit count. A host handler resolves its data/bindings, then calls
`renderer.render(data, bindings).await`. Data acquisition, secrets, I/O and model
calls remain outside evaluation.

Rendering uses `spawn_blocking`; saturation returns JSON `render_busy` with 503.
There is no waiting queue. A dropped/deadline-cancelled future cancels the shared
cooperative token, while the actual worker retains its permit until it exits.
Native helpers cannot be forcibly interrupted. This prevents timeout retries
from creating unlimited still-running renders.

Only a complete UTF-8 `text/html` response is returned. Failures are sanitized
500s, never partial HTML or private module/value diagnostics. A failed render
does not poison subsequent requests. Tests deliberately block a native helper
past the HTTP timeout to verify permit retention, async responsiveness and recovery.

## One type system for JSON and schemas

`api::Operation::new(id, method, path, request_engine, response_engine)` describes
one explicit route. Its engines' registered root data types validate input/output
through `Engine::validate_data`; no template is compiled or rendered for validation.
`Engine::data_schema` exports those same definitions.

`JsonApi::route` registers an async handler receiving `(Request, Value)` and
returning `Result<Value, HttpError>`. A missing request engine means no body.
Path parameters remain available through `Request::param`.

| Outcome | HTTP |
| --- | --- |
| Malformed JSON or unexpected body | 400 |
| Unsupported JSON media | 415 |
| Closed-type violation, unknown fields, missing required data | 422 |
| Handler output violates its registered response type | Sanitized 500 |
| Successful validated JSON | Configured 2xx, default 200 |

JSON supports `application/json` and valid `application/*+json` subtypes.
Missing optional fields are not null; values are not coerced.
Errors contain stable codes, not submitted values. Old `Request::json` still
uses 400 for its existing failure modes. Business rules remain host code.
204/205 cannot be selected for these JSON responses; use ordinary routes for
bodyless or non-JSON semantics.

## Explicit OpenAPI 3.1

`JsonApi::document(title, version)` is deterministic and does not publish a URL.
`JsonApi::mount(app)` mounts the registered operations, rejecting route conflicts.
Publish the document with an explicit ordinary route, as the example does, or
with `JsonApi::mount_with_openapi(app, path, title, version)`, which mounts the
operations and serves the document at `GET path`; [`fox inspect`](inspect.md)
then reports that path.
Unregistered routes are not advertised.

Registration rejects duplicate operation IDs, unsupported methods/statuses,
ambiguous routes and inconsistent parameter names across operations.
The document uses `{name}` path parameters, required string parameter schemas,
unique linked component namespaces, registered request/response definitions and
declared transport/control error formats. It does not infer business/security policy.

```sh
curl --fail --silent --show-error https://spec.openapis.org/oas/3.1/schema/2022-10-07 --output target/openapi-3.1-schema.json
cargo run --locked --example web_api -- --check-openapi target/openapi-3.1-schema.json
```

This uses the independent official OpenAPI metadata schema and the existing
`jsonschema` validator; linked request schemas are separately compared with
runtime validation and actual TCP HTTP cases. The official schema does not
itself validate every semantic keyword of embedded application schemas.

## Transport observations and control ordering

`observe::Observability::new(capacity)` retains 0..=4096 recent completions.
Attach with `app.observability(observer.clone())`; read finite aggregate
`snapshot()` counters and drain the bounded ring with `take_events()`.
No exporter or metrics/OpenAPI endpoint is installed automatically.

Each headers-complete request gets a process-local generated `X-Request-ID`,
also available as `Request::request_id`. Incoming IDs are not trusted.
`Request::route_pattern` and completion events use the registered pattern;
unmatched paths share `unmatched`, and unknown methods share `OTHER`.
There are no raw path/query/body/auth/peer labels or dynamically growing counters.

Observations wrap body collection and the handler deadline, covering errors
before middleware, 413, 400, 408, normal responses and dropped request futures.
Parse/header errors before a request exists increment a separate transport-error
counter; connection-ceiling rejections have their own bounded counter.
Completion measures the request future, **not guaranteed delivery to the client**.
Concurrent snapshots are approximate; IDs are correlation, not authentication.
Existing explicit handler/connection error logs are separate from these new events.

Ordering is explicit: transport observation, opted-in peer limiter, CORS,
typed validation, handler. Register limiter middleware before CORS so preflights
and denied/invalid application requests count toward quotas. Transport failures
before middleware remain transport controls, not falsely attributed to quotas.
See [CORS, static manifests and bounded quotas](web-controls.md).

No merge, release, real-mobile acceptance or production-readiness claim follows
from these APIs or passing tests.
