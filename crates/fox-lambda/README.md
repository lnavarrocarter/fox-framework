# fox-lambda

Run a Fox app on AWS Lambda behind API Gateway REST APIs, HTTP APIs (payload
1.0 and 2.0) and Lambda Function URLs, without changing its handlers.

```rust,no_run
use fox_framework::{FoxFactory, Method, ServerConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Below the function timeout, so slow handlers get a 408 response.
    let config = ServerConfig {
        request_timeout: Duration::from_secs(25),
        ..ServerConfig::default()
    };
    let app = FoxFactory::create(config)?
        .route(Method::GET, "/hello", |_| async { Ok(text("hello")) })?;
    FoxLambda::new(app, LambdaConfig::default())?.run().await?;
    Ok(())
}
```

- Every event goes through the app's normal pipeline (`fox_framework::Dispatcher`):
  middleware, health endpoints, telemetry, `max_body_bytes`, `request_timeout`.
- Requests also end `deadline_margin` (1 s) before the invocation deadline, so
  a response is always sent before Lambda stops the function.
- Paths: a named HTTP API stage is removed when the path carries it
  (`strip_stage`), and an optional `base_path` is removed before routing.
- Repeated headers, repeated query values and cookies are kept both ways;
  binary bodies travel as base64.
- SSE responses are buffered into one body, returned when the stream ends or
  at the deadline; WebSockets are not available.
- Responses over `max_response_bytes` (Lambda's 6 MiB at most) become 500.
- Plugins start during init within `start_timeout` (8 s); a failed start fails
  init with `Fox.Plugin`. They stop on `SIGTERM` within `shutdown_timeout`
  (300 ms), which Lambda only sends when an extension is registered.

The runtime loop is the official [`lambda_runtime`](https://crates.io/crates/lambda_runtime)
client (plain HTTP to the local runtime API, no TLS). A SAM template and build
script live in [`deploy/lambda`](../../deploy/lambda). Full guide:
[docs/en/lambda.md](../../docs/en/lambda.md) · [docs/es/lambda.md](../../docs/es/lambda.md).
