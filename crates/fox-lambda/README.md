# fox-lambda

Run a Fox app on AWS Lambda behind API Gateway REST APIs (payload 1.0), HTTP
APIs (payload 2.0) and Lambda Function URLs, without changing its handlers.

```rust,no_run
use fox_framework::{FoxFactory, Method, ServerConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = FoxFactory::create(ServerConfig::default())?
        .route(Method::GET, "/hello", |_| async { Ok(text("hello")) })?;
    FoxLambda::new(app, LambdaConfig::default())?.run().await?;
    Ok(())
}
```

- Every event goes through the app's normal pipeline (`fox_framework::Dispatcher`):
  middleware, health endpoints, telemetry, `max_body_bytes`, `request_timeout`.
- Paths: the HTTP API stage is removed (`strip_stage`), and an optional
  `base_path` is removed before routing.
- Repeated headers, repeated query values and cookies are kept both ways;
  binary bodies travel as base64.
- SSE responses are buffered into one body; WebSockets are not available.
- Responses over `max_response_bytes` (Lambda's 6 MiB at most) become 500.

The runtime loop is the official [`lambda_runtime`](https://crates.io/crates/lambda_runtime)
client (plain HTTP to the local runtime API, no TLS). A SAM template and build
script live in [`deploy/lambda`](../../deploy/lambda). Full guide:
[docs/en/lambda.md](../../docs/en/lambda.md) · [docs/es/lambda.md](../../docs/es/lambda.md).
