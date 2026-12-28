//! The describe target of `fox inspect` (docs/en/inspect.md): the app as
//! `main` builds it, with every plugin on, printed as JSON. It never binds,
//! starts plugins or connects; the URLs below are placeholders and do not
//! reach the description.

use fox_deploy_example::{Settings, app};
use std::time::Duration;

pub fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let otel = fox_otel::FoxOtel::builder("fox-app")
        .endpoint("http://127.0.0.1:4318")
        // As `main` does: the plugin refuses an export timeout longer than
        // its flush budget.
        .timeout(fox_deploy_example::FLUSH_TIMEOUT)
        .build()?;
    let settings = Settings {
        database_url: Some("postgres://fox:placeholder@127.0.0.1:5432/fox".into()),
        redis_url: Some("redis://127.0.0.1:6379".into()),
        otel: Some(otel),
        shutdown_grace: Duration::from_secs(5),
    };
    let app = app(fox_framework::ServerConfig::default(), settings)?;
    println!("{}", fox_framework::inspect::describe_json(&app));
    Ok(())
}
