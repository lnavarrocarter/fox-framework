# AWS Lambda: API Gateway and Function URLs

[Guide](index.md) | [Español](../es/lambda.md)

**Status:** available in the `fox-lambda` crate. Tracked in
[#117](https://github.com/lnavarrocarter/fox-framework/issues/117) (H12-C); it
follows the [adapter ADR](adapters.md). Nothing is deployed by the repository:
the template is for your own AWS account.

`fox-lambda` runs an ordinary Fox `App` as a Lambda function. The same routes,
middleware and health endpoints answer HTTP events from:

| Source | Payload | `EventKind` |
| --- | --- | --- |
| API Gateway REST API (Lambda proxy integration) | 1.0 | `RestApi` |
| API Gateway HTTP API | 2.0 | `HttpApi` |
| Lambda Function URL | 2.0 | `FunctionUrl` |

Other events (ALB, SQS, schedules, WebSocket APIs) are function errors
(`LambdaError::UnsupportedEvent`), so they show up in Lambda's error metrics
instead of being answered as HTTP.

```rust,no_run
use fox_framework::{FoxFactory, Method, ServerConfig, health::HealthConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = ServerConfig {
        request_timeout: Duration::from_secs(25),
        ..ServerConfig::default()
    };
    let app = FoxFactory::create(config)?
        .route(Method::GET, "/hello", |_| async { Ok(text("hello")) })?
        .health_endpoints(HealthConfig::default())?;
    FoxLambda::new(app, LambdaConfig::default())?.run().await?;
    Ok(())
}
```

```sh
cargo test --locked -p fox-lambda
```

## How a request is handled

The app is built once per execution environment, before the first event, and
turned into a `fox_framework::Dispatcher`. Every event then goes through the
same pipeline as on Fox's own server:

- the `http.request` span and the installed telemetry hook (for example
  `fox_otel`), plus an inner `fox.lambda` span with only the event kind and
  status code: no path, query, headers, body or IP;
- observability and `x-request-id`, when enabled;
- global middleware, including for 404 and 405;
- `ServerConfig::max_body_bytes` (413) and `request_timeout` (408), and
  panics as 500;
- `HEAD` answered like `GET` with the length but no body.

`ServerConfig::listen_addr`, `write_timeout`, `shutdown_timeout` and
`max_connections` do not apply: Lambda delivers one event at a time per
environment and owns the connections.

## Mapping

**Method and path.** REST APIs give the path without the stage. HTTP APIs keep
a named stage in `rawPath` (`/prod/users`); `strip_stage` (on by default)
removes it so routes never mention the stage. `$default` stages and Function
URLs have none. With a custom domain, set `base_path` to the mapping (`/api`)
and it is removed before routing; only whole segments match, so `/apiusers`
is left alone. Decoded paths are percent-encoded again before routing, and
route parameters come back decoded as usual.

**Query.** HTTP APIs and Function URLs pass `rawQueryString` unchanged. REST
APIs only give decoded values, so the query is rebuilt from
`multiValueQueryStringParameters`: every value of a repeated key is kept,
keys come in sorted order and values are percent-encoded.

**Headers and cookies.** REST APIs use `multiValueHeaders`, so repeated
headers stay separate. Payload 2.0 joins repeated headers with commas, and
moves cookies into `cookies`; they are joined back into one `cookie` header.

**Peer address.** `Request::peer_addr` is the client IP API Gateway or the
Function URL reports (`sourceIp`), with port 0, or `0.0.0.0` when missing.

**Bodies.** Base64 request bodies are decoded. A malformed HTTP event (bad
method, header or base64) gets a 400 response.

**Responses.** The status, headers and body are returned in the event's
format: `multiValueHeaders` for REST APIs; for payload 2.0, headers joined with
`, ` and every `Set-Cookie` in `cookies`. Hop-by-hop headers (`connection`,
`transfer-encoding`, …) are dropped. Bodies are text when there is no
`Content-Encoding`, the media type is textual (`text/*`, JSON, XML, form
data, SVG, or none) and the bytes are UTF-8; everything else is base64.
REST APIs only deliver binary responses when the API lists binary media types
(`*/*`); HTTP APIs and Function URLs need nothing.

## Limits

| Setting | Default | Effect |
| --- | --- | --- |
| `LambdaConfig::strip_stage` | `true` | Remove a named HTTP API stage from the path |
| `LambdaConfig::base_path` | none | Prefix removed before routing |
| `LambdaConfig::max_response_bytes` | 6 MiB | Larger serialized responses become `500 response too large` |
| `ServerConfig::max_body_bytes` | 1 MiB | Larger decoded request bodies get 413 |
| `ServerConfig::request_timeout` | 30 s | Handler deadline (408); keep it below the function timeout |

Lambda's own limits still apply: 6 MB request and response payloads for
synchronous invocations, and the function timeout (API Gateway itself stops
waiting after 29 s on REST APIs by default and 30 s on HTTP APIs).

**Streaming.** API Gateway does not stream Lambda responses, so a
server-sent events response from `fox_framework::streaming` is collected into
one body: until all senders are dropped, the stream lifetime ends or the
request deadline passes. Its byte and event budgets still apply. WebSockets
need a connection and fail with 500; API Gateway WebSocket APIs are a
different event model and are not supported.

## Errors

`LambdaError` is `Config` (invalid `LambdaConfig`), `UnsupportedEvent` and
`Runtime` (the runtime client failed). Function errors are reported to Lambda
with the types `Fox.Config`, `Fox.UnsupportedEvent` and `Fox.Runtime`.
Handler errors are not function errors: they are HTTP responses (`500` with
the usual generic body for `HttpError::internal`).

## Runtime and dependencies

The loop is the official [`lambda_runtime`](https://crates.io/crates/lambda_runtime)
client, without default features: it talks plain HTTP to the runtime API on
the local host, so there is no TLS stack and no OpenSSL. It reads the variables
Lambda sets (`AWS_LAMBDA_RUNTIME_API`, `AWS_LAMBDA_FUNCTION_NAME`, …) and panics
when they are missing, so `run` only works inside Lambda or an emulator such
as `cargo lambda watch`. `FoxLambda::handle` takes an event as JSON and is how
the tests exercise everything without AWS. The crate itself reads no
variables: stage and base path are explicit configuration.

## Deploying with SAM

[`deploy/lambda`](../../deploy/lambda/template.yaml) holds an AWS SAM template:
an `arm64` function on `provided.al2023` behind an HTTP API, an optional
Function URL (`AWS_IAM` by default; `NONE` makes it public) and a log group
with 14 days of retention. The function is the crate's `hello` example.

```sh
rustup target add aarch64-unknown-linux-musl
cargo install cargo-zigbuild
deploy/lambda/build.sh
cd deploy/lambda && sam deploy --guided
```

`build.sh` writes a static `bootstrap` into `deploy/lambda/build/`.
`BUILDER="cargo build"` uses plain Cargo when a musl cross linker is
configured, and `TARGET=x86_64-unknown-linux-musl` builds for x86_64 (change
`Architectures` too). For a REST API instead, use an `Api` event and add
`BinaryMediaTypes: ["*~1*"]` to the API so binary responses are delivered.
