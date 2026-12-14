//! The function `deploy/lambda` ships: ordinary Fox routes plus health
//! endpoints, served from Lambda. Build it for Lambda with
//! `deploy/lambda/build.sh`; locally, `cargo lambda watch` can run it too.

use fox_framework::{FoxFactory, Method, ServerConfig, health::HealthConfig, json, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = ServerConfig {
        // Keep the request deadline under the function timeout (30 s in
        // template.yaml), so a slow handler gets a 408 instead of a killed
        // invocation.
        request_timeout: Duration::from_secs(25),
        ..ServerConfig::default()
    };
    let app = FoxFactory::create(config)?
        .route(Method::GET, "/", |_| async {
            Ok(text("Fox on AWS Lambda"))
        })?
        .route(Method::GET, "/hello/:name", |request| async move {
            json(&serde_json::json!({ "hello": request.param("name") }))
        })?
        .health_endpoints(HealthConfig::default())?;
    FoxLambda::new(app, LambdaConfig::default())?.run().await?;
    Ok(())
}
