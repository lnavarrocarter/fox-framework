//! The deploy app as `main` builds it: what `fox inspect` sees, and its
//! plugins starting and stopping. Offline: the database is unreachable and
//! the pool is lazy, as in a pod that starts before PostgreSQL.

use fox_deploy_example::{Settings, app};
use fox_framework::{Bytes, ServerConfig, plugins::PluginState};
use std::time::Duration;

const SECRET: &str = "s3cr3t-pass";

fn settings() -> Settings {
    Settings {
        database_url: Some(format!("postgres://fox:{SECRET}@127.0.0.1:1/fox")),
        redis_url: None,
        otel: None,
        shutdown_grace: Duration::ZERO,
    }
}

fn get(path: &str) -> http::Request<Bytes> {
    let mut request = http::Request::new(Bytes::new());
    *request.uri_mut() = path.parse().unwrap();
    request
}

#[test]
fn the_description_lists_every_plugin_without_secrets() {
    let otel = fox_otel::FoxOtel::builder("fox-app")
        .endpoint("http://127.0.0.1:4318")
        .header("authorization", SECRET)
        .timeout(fox_deploy_example::FLUSH_TIMEOUT)
        .build()
        .unwrap();
    let settings = Settings {
        redis_url: Some(format!("redis://:{SECRET}@127.0.0.1:6379")),
        otel: Some(otel),
        ..settings()
    };
    let debug = format!("{settings:?}");
    assert!(!debug.contains(SECRET), "{debug}");
    let app = app(ServerConfig::default(), settings).unwrap();
    let json = fox_framework::inspect::describe_json(&app);
    assert!(!json.contains(SECRET), "{json}");
    let description: serde_json::Value = serde_json::from_str(&json).unwrap();
    let plugins = &description["plugins"];
    assert_eq!(plugins["format_version"], 1);
    let names: Vec<_> = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plugin| plugin["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["otel", "sql", "redis", "events"]);
    // The final flush's own budget, counted in the deploy stop periods.
    assert_eq!(plugins["plugins"][0]["shutdown_floor_ms"], 5000);
    let checks: Vec<_> = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|plugin| plugin["registered"]["health_checks"].as_array().unwrap())
        .map(|check| check.as_str().unwrap())
        .collect();
    assert_eq!(checks, ["postgres", "redis"]);
    assert_eq!(plugins["plugins"][0]["registered"]["telemetry"], true);
}

#[tokio::test]
async fn plugins_start_serve_and_stop_while_the_database_is_down() {
    let dispatcher = app(ServerConfig::default(), settings())
        .unwrap()
        .into_dispatcher();
    dispatcher.start().await.unwrap();
    let states: Vec<_> = dispatcher
        .plugins()
        .plugins
        .iter()
        .map(|plugin| (plugin.name.clone(), plugin.state))
        .collect();
    assert_eq!(
        states,
        [
            ("sql".to_owned(), PluginState::Running),
            ("events".to_owned(), PluginState::Running),
        ]
    );
    let peer = "127.0.0.1:1".parse().unwrap();
    let hello = dispatcher.dispatch(get("/"), peer).await;
    assert_eq!(hello.status(), 200);
    let ready = dispatcher.dispatch(get("/readyz"), peer).await;
    assert_eq!(ready.status(), 503, "unready until PostgreSQL answers");
    dispatcher.shutdown().await.unwrap();
    assert!(
        dispatcher
            .plugins()
            .plugins
            .iter()
            .all(|plugin| plugin.state == PluginState::Stopped)
    );
}

/// The `fox inspect` target, compiled into this test so a change that breaks
/// it (such as a plugin refusing its config) fails here.
#[path = "../examples/fox-describe.rs"]
mod describe;

#[test]
fn the_describe_example_builds_the_app() {
    describe::main().unwrap();
}
