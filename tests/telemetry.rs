//! The stable request span conventions and W3C trace-context extraction.

use fox_framework::{
    FoxFactory, HttpError, Method, ServerConfig, observe::Observability, telemetry, text,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tracing::{
    Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    Layer, layer::Context, prelude::__tracing_subscriber_SubscriberExt, registry::LookupSpan,
};

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[derive(Clone, Debug, Default)]
struct Captured {
    name: String,
    target: String,
    fields: BTreeMap<String, String>,
    events: Vec<String>,
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<BTreeMap<u64, Captured>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().into(),
            format!("{value:?}").trim_matches('"').into(),
        );
    }
}

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Recorder {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut captured = Captured {
            name: attrs.metadata().name().into(),
            target: attrs.metadata().target().into(),
            ..Captured::default()
        };
        attrs.record(&mut Fields(&mut captured.fields));
        self.0.lock().unwrap().insert(id.into_u64(), captured);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        if let Some(captured) = self.0.lock().unwrap().get_mut(&id.into_u64()) {
            values.record(&mut Fields(&mut captured.fields));
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, context: Context<'_, S>) {
        let Some(span) = context.event_span(event) else {
            return;
        };
        let mut message = Message(String::new());
        event.record(&mut message);
        if let Some(captured) = self.0.lock().unwrap().get_mut(&span.id().into_u64()) {
            captured.events.push(message.0);
        }
    }
}

impl Recorder {
    fn requests(&self) -> Vec<Captured> {
        self.0
            .lock()
            .unwrap()
            .values()
            .filter(|span| span.name == telemetry::REQUEST_SPAN)
            .cloned()
            .collect()
    }
}

async fn send(address: SocketAddr, path: &str, extra: &str) -> String {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{extra}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    })
    .await
    .expect("HTTP test deadline exceeded")
}

async fn serve<T>(app: fox_framework::App, client: impl AsyncFnOnce(SocketAddr) -> T) -> T {
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    let output = client(address).await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    output
}

fn app() -> fox_framework::App {
    FoxFactory::create(ServerConfig {
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        ..ServerConfig::default()
    })
    .unwrap()
    .route(Method::GET, "/users/:id", |request| async move {
        tracing::info!("inside handler");
        let parent = request
            .trace_context()
            .map(|context| context.to_traceparent())
            .unwrap_or_default();
        Ok(text(parent))
    })
    .unwrap()
    .route(Method::GET, "/boom", |_| async {
        Err(HttpError::internal("boom"))
    })
    .unwrap()
    .route(Method::GET, "/slow", |_| async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(text("late"))
    })
    .unwrap()
}

/// Send a request and close the socket before the response arrives.
async fn abandon(address: SocketAddr, path: &str) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(stream);
}

// One test per process: a current-thread runtime keeps every spawned server
// task on this thread, so the thread-local subscriber sees all spans, and no
// concurrent test can cache a "disabled" callsite interest.
#[tokio::test(flavor = "current_thread")]
async fn telemetry_conventions() {
    request_span_follows_the_conventions().await;
    telemetry_hook_sees_every_request_once().await;
}

async fn request_span_follows_the_conventions() {
    let recorder = Recorder::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(recorder.clone()));
    let app = app().observability(Observability::new(0).unwrap());

    let (ok, failed, unmatched) = serve(app, async |address| {
        (
            send(
                address,
                "/users/42",
                &format!("traceparent: {TRACEPARENT}\r\n"),
            )
            .await,
            send(address, "/boom", "").await,
            send(address, "/missing/7", "").await,
        )
    })
    .await;
    assert!(ok.ends_with(TRACEPARENT), "{ok}");
    assert!(failed.starts_with("HTTP/1.1 500"), "{failed}");
    assert!(unmatched.starts_with("HTTP/1.1 404"), "{unmatched}");

    let spans = recorder.requests();
    assert_eq!(spans.len(), 3, "{spans:#?}");
    let by_route = |route: &str| {
        spans
            .iter()
            .find(|span| span.fields.get(telemetry::ROUTE).map(String::as_str) == Some(route))
            .unwrap_or_else(|| panic!("no span for {route}: {spans:#?}"))
    };

    let user = by_route("/users/:id");
    assert_eq!(user.target, telemetry::TARGET);
    assert_eq!(user.fields[telemetry::METHOD], "GET");
    assert_eq!(user.fields[telemetry::STATUS_CODE], "200");
    assert_eq!(user.fields["otel.kind"], "server");
    assert_eq!(user.fields["otel.name"], "GET /users/:id");
    assert!(user.fields[telemetry::REQUEST_ID].starts_with("fox-"));
    assert!(!user.fields.contains_key(telemetry::ERROR_TYPE));
    assert!(
        user.events
            .iter()
            .any(|event| event.contains("inside handler")),
        "handler events belong to the request span: {user:#?}"
    );

    let boom = by_route("/boom");
    assert_eq!(boom.fields[telemetry::STATUS_CODE], "500");
    assert_eq!(boom.fields[telemetry::ERROR_TYPE], "500");
    assert_eq!(boom.fields["otel.status_code"], "ERROR");

    let missing = by_route(telemetry::UNMATCHED_ROUTE);
    assert_eq!(missing.fields[telemetry::STATUS_CODE], "404");

    let all = format!("{spans:?}");
    assert!(
        !all.contains("/users/42") && !all.contains("/missing/7"),
        "raw paths leaked"
    );
}

type Seen = (String, Option<u16>, Option<String>);

#[derive(Clone, Default)]
struct Hook(Arc<Mutex<Vec<Seen>>>);

impl telemetry::Telemetry for Hook {
    fn start(&self, request: &telemetry::RequestStart<'_>) -> tracing::Span {
        telemetry::request_span(request)
    }

    fn finish(&self, _span: &tracing::Span, request: &telemetry::RequestEnd<'_>) {
        self.0.lock().unwrap().push((
            request.start.route_label().into(),
            request.status,
            request
                .start
                .trace_context
                .map(telemetry::TraceContext::to_traceparent),
        ));
    }
}

// Part of the single test below: tracing caches callsite interest per process,
// so a concurrent test without a subscriber could disable the handler event.
async fn telemetry_hook_sees_every_request_once() {
    let hook = Hook::default();
    let app = app().telemetry(hook.clone());
    serve(app, async |address| {
        send(
            address,
            "/users/1",
            &format!("traceparent: {TRACEPARENT}\r\n"),
        )
        .await;
        send(address, "/users/2", "traceparent: not-a-trace\r\n").await;
        send(address, "/boom", "").await;
        abandon(address, "/slow").await;
        // The dropped request is reported as soon as hyper sees the close.
        timeout(Duration::from_secs(5), async {
            while hook.0.lock().unwrap().len() < 4 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a cancelled request never reached Telemetry::finish");
    })
    .await;
    let mut seen = hook.0.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("/boom".into(), Some(500), None),
            ("/slow".into(), None, None),
            ("/users/:id".into(), Some(200), None),
            ("/users/:id".into(), Some(200), Some(TRACEPARENT.into())),
        ]
    );
}
