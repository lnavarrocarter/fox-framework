//! `FoxLambda::run` with a plugin: started before the first event, shut down
//! when Lambda sends `SIGTERM`. One test in its own binary: it sets the
//! runtime variables and signals the whole test process.
#![cfg(unix)]

mod support;

use fox_framework::plugins::{
    BoxFuture, Plugin, PluginError, PluginRegistrar, ShutdownContext, StartContext,
};
use fox_framework::{FoxFactory, Method, ServerConfig, text};
use fox_lambda::{FoxLambda, LambdaConfig};
use serde_json::Value;
use std::{
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Greeting(&'static str);

struct GreetingPlugin {
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl Plugin for GreetingPlugin {
    fn name(&self) -> &'static str {
        "greeting"
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(Arc::new(Greeting("hello from a plugin")))?
            .route(Method::GET, "/hello", |request| async move {
                Ok(text(request.service::<Greeting>()?.0))
            })?;
        Ok(())
    }

    fn start<'a>(&'a self, _ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            self.log.lock().unwrap().push("start");
            Ok(())
        })
    }

    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            assert!(ctx.remaining() <= Duration::from_millis(300));
            self.log.lock().unwrap().push("stop");
            Ok(())
        })
    }
}

#[tokio::test]
async fn run_starts_plugins_and_stops_them_on_sigterm() {
    let mut results = support::runtime(vec![("req-1", support::http_event("/prod/hello"))]).await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let app = FoxFactory::create(ServerConfig::default())
        .unwrap()
        .plugin(GreetingPlugin { log: log.clone() })
        .unwrap();
    let runtime = tokio::spawn(FoxLambda::new(app, LambdaConfig::default()).unwrap().run());

    // Answered with the plugin's service, so the plugin started (not 503).
    let (path, body) = tokio::time::timeout(Duration::from_secs(10), results.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "/2018-06-01/runtime/invocation/req-1/response");
    let response: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(response["statusCode"], 200);
    assert_eq!(response["body"], "hello from a plugin");
    assert_eq!(*log.lock().unwrap(), ["start"]);

    // `run` has been polling the signal future since before the first event,
    // so the handler is installed and SIGTERM does not kill the process.
    let sent = Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(sent);
    tokio::time::timeout(Duration::from_secs(10), runtime)
        .await
        .expect("run returns after SIGTERM")
        .unwrap()
        .unwrap();
    assert_eq!(*log.lock().unwrap(), ["start", "stop"]);
}
