//! `App::describe` and `describe_json`: golden output, JSON Schema, no
//! secrets or config values, deterministic order and no side effects.

use fox_framework::api::{JsonApi, Operation};
use fox_framework::health::{HealthConfig, from_fn};
use fox_framework::inspect::{AppDescription, describe_json};
use fox_framework::observe::Observability;
use fox_framework::plugins::{BoxFuture, Plugin, PluginError, PluginRegistrar, StartContext};
use fox_framework::template::{EngineBuilder, Field, Record, Type};
use fox_framework::{App, FoxFactory, Method, ServerConfig, middleware, text};
use serde_json::Value;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const GOLDEN: &str = include_str!("inspect/representative.json");
const SCHEMA: &str = include_str!("../docs/contracts/app-description-v1.schema.json");
/// Planted in the plugin's config, a handler and a health check: it must never
/// reach the description.
const SECRET: &str = "fox-test-secret-7f3a9c";

/// A plugin configured with a secret, as an adapter would be.
struct Billing {
    api_key: String,
    calls: Arc<AtomicUsize>,
}

impl Plugin for Billing {
    fn name(&self) -> &'static str {
        "billing"
    }

    fn version(&self) -> &'static str {
        "1.2.3"
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        let key = self.api_key.clone();
        let calls = self.calls.clone();
        app.route(Method::POST, "/billing/charge", move |_| {
            let key = key.clone();
            async move { Ok(text(key)) }
        })?
        .middleware(middleware::security_headers)
        .health_check(from_fn("billing", move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        }))?;
        Ok(())
    }

    fn start<'a>(&'a self, _: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

async fn healthy() -> Result<(), fox_framework::health::CheckError> {
    Ok(())
}

/// Routes, middleware, a plugin, health checks and an OpenAPI document,
/// with unusual config values. `reversed` registers routes and checks in the
/// opposite order.
fn representative_app(calls: &Arc<AtomicUsize>, reversed: bool) -> App {
    let config = ServerConfig {
        listen_addr: SocketAddr::from(([10, 213, 77, 41], 47913)),
        max_body_bytes: 7_340_033,
        request_timeout: Duration::from_millis(4321),
        ..ServerConfig::default()
    };
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([("title", Field::required(Type::String))]).unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    );
    let api = JsonApi::new()
        .route(
            Operation::new(
                "save-page",
                Method::PUT,
                "/pages/:id",
                Some(engine.clone()),
                engine,
            ),
            |_, data| async move { Ok(data) },
        )
        .unwrap();
    let secret = SECRET.to_owned();
    let mut app = FoxFactory::create(config)
        .unwrap()
        .observability(Observability::new(16).unwrap())
        .middleware(middleware::request_logging)
        .middleware(|request, next: fox_framework::Next| async move { next.run(request).await });
    let routes: [(Method, &str); 3] = [
        (Method::GET, "/"),
        (Method::GET, "/hello/:name"),
        (Method::DELETE, "/hello/:name"),
    ];
    let mut ordered: Vec<_> = routes.to_vec();
    if reversed {
        ordered.reverse();
    }
    for (method, path) in ordered {
        let secret = secret.clone();
        app = app
            .route(method, path, move |_| {
                let secret = secret.clone();
                async move { Ok(text(secret)) }
            })
            .unwrap();
    }
    let checks = [
        from_fn("cache", healthy)
            .optional()
            .with_timeout(Duration::from_millis(500)),
        from_fn("database", healthy),
    ];
    let mut checks: Vec<_> = checks.into_iter().collect();
    if reversed {
        checks.reverse();
    }
    for check in checks {
        app = app.health_check(check).unwrap();
    }
    let app = app
        .plugin(Billing {
            api_key: SECRET.into(),
            calls: calls.clone(),
        })
        .unwrap()
        .health_endpoints(HealthConfig::default())
        .unwrap();
    api.mount_with_openapi(app, "/openapi.json", "Example", "1")
        .unwrap()
}

/// The description without the parts that change with the crate version and
/// the features this test binary was built with, which are checked apart.
fn normalized(description: &AppDescription) -> Value {
    let mut value = serde_json::to_value(description).unwrap();
    assert_eq!(value["fox_version"], env!("CARGO_PKG_VERSION"));
    value["fox_version"] = "<version>".into();
    let features = value["features"].as_array().unwrap();
    for required in ["health", "plugins", "server"] {
        assert!(features.iter().any(|feature| feature == required));
    }
    let mut sorted = features.clone();
    sorted.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    assert_eq!(*features, sorted);
    value["features"] = Value::Array(vec!["<features>".into()]);
    value
}

fn validate(value: &Value) {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    jsonschema::meta::validate(&schema).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(value)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn representative_app_matches_the_golden_description_and_schema() {
    let calls = Arc::new(AtomicUsize::new(0));
    let description = representative_app(&calls, false).describe();
    validate(&serde_json::to_value(&description).unwrap());
    let actual = normalized(&description);
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(
        actual,
        golden,
        "the description changed; if intended, update tests/inspect/representative.json \
         to this, with \"<version>\" and [\"<features>\"]:\n{}",
        description.to_json_pretty()
    );
    // The golden file itself, with real values for the normalized fields,
    // is valid against the published schema.
    let mut golden = golden;
    golden["fox_version"] = env!("CARGO_PKG_VERSION").into();
    golden["features"] = serde_json::json!(["health", "plugins", "server"]);
    validate(&golden);
}

#[test]
fn description_holds_no_secrets_or_config_values() {
    let calls = Arc::new(AtomicUsize::new(0));
    let json = representative_app(&calls, false)
        .describe()
        .to_json_pretty();
    for planted in [SECRET, "10.213.77.41", "47913", "7340033", "4321"] {
        assert!(!json.contains(planted), "{planted} leaked into:\n{json}");
    }
    // The config section is Fox's static schema, the same for any app.
    let plain = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .describe();
    let representative = representative_app(&calls, false).describe();
    assert_eq!(plain.config, representative.config);
    assert_eq!(
        serde_json::to_value(&plain.config).unwrap()[0]["fields"][0]["default"],
        "127.0.0.1:3000"
    );
}

#[test]
fn description_is_deterministic_and_independent_of_registration_order() {
    let calls = Arc::new(AtomicUsize::new(0));
    let first = representative_app(&calls, false);
    let reversed = representative_app(&calls, true);
    assert_eq!(first.describe(), reversed.describe());
    assert_eq!(
        first.describe().to_json_pretty(),
        reversed.describe().to_json_pretty()
    );
    assert_eq!(
        first.describe().to_json_pretty(),
        first.describe().to_json_pretty()
    );
    // Middleware keeps execution order.
    let names: Vec<_> = first
        .describe()
        .middleware
        .into_iter()
        .map(|middleware| middleware.name)
        .collect();
    assert_eq!(names[0], "fox_framework::middleware::request_logging");
    assert_eq!(names[2], "fox_framework::middleware::security_headers");
}

#[test]
fn describing_runs_no_checks_and_starts_no_plugins() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = representative_app(&calls, false);
    let description = app.describe();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        serde_json::to_value(&description.plugins).unwrap()["plugins"][0]["state"],
        "registered"
    );
}

#[test]
fn describe_json_is_one_line_of_the_description() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = representative_app(&calls, false);
    let json = describe_json(&app);
    assert_eq!(json.lines().count(), 1);
    let printed: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(printed, serde_json::to_value(app.describe()).unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_second_openapi_document_is_rejected() {
    let app = JsonApi::new()
        .mount_with_openapi(
            FoxFactory::create(ServerConfig::default()).unwrap(),
            "/openapi.json",
            "A",
            "1",
        )
        .unwrap();
    assert!(
        JsonApi::new()
            .mount_with_openapi(app, "/v2/openapi.json", "B", "1")
            .is_err()
    );
}

/// Only operations mounted with the served document are flagged `openapi`:
/// not those of another `JsonApi` mounted with plain `mount`.
#[test]
fn only_operations_in_the_served_document_are_flagged_openapi() {
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([("title", Field::required(Type::String))]).unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    );
    let api = |id: &str, path: &str| {
        JsonApi::new()
            .route(
                Operation::new(id, Method::PUT, path, Some(engine.clone()), engine.clone()),
                |_, data| async move { Ok(data) },
            )
            .unwrap()
    };
    let app = FoxFactory::create(ServerConfig::default()).unwrap();
    let app = api("plain", "/a").mount(app).unwrap();
    let app = api("documented", "/b")
        .mount_with_openapi(app, "/openapi.json", "B", "1")
        .unwrap();
    let description = app.describe();
    let flags: Vec<_> = description
        .routes
        .iter()
        .map(|route| (route.name.as_deref(), route.openapi))
        .collect();
    assert_eq!(
        flags,
        [
            (Some("plain"), false),
            (Some("documented"), true),
            (Some("fox.openapi"), false),
        ]
    );
    assert_eq!(
        description.openapi.map(|openapi| openapi.path),
        Some("/openapi.json".to_owned())
    );
    // Without a served document, no operation is flagged.
    let app = api("plain", "/a")
        .mount(FoxFactory::create(ServerConfig::default()).unwrap())
        .unwrap();
    let description = app.describe();
    assert!(description.routes.iter().all(|route| !route.openapi));
    assert!(description.openapi.is_none());
}
