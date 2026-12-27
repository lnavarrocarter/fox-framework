//! The application: configuration in, routes and middleware out. `main`
//! serves it; `examples/fox-describe.rs` describes it for `fox inspect`.

use fox_framework::{App, FoxFactory, Method, ServerConfig, json, middleware};
use serde_json::json;

/// Build the app. Keep it free of side effects (no connections, no
/// environment reads) so `fox inspect` can describe it safely; connect in
/// plugins' `start` or after `bind`.
pub fn app(config: ServerConfig) -> Result<App, Box<dyn std::error::Error>> {
    let app = FoxFactory::create(config)?
        .middleware(middleware::request_logging)
        .middleware(middleware::security_headers)
        .route(Method::GET, "/", |_| async {
            json(&json!({ "message": "Hello Fox!" }))
        })?
        .route(Method::GET, "/health", |_| async {
            json(&json!({ "status": "ok" }))
        })?
        .route(Method::GET, "/hello/:name", |request| async move {
            json(&json!({ "hello": request.param("name") }))
        })?;
    Ok(app)
}
