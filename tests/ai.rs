#![cfg(feature = "ai")]

use bytes::Bytes;
use fox_framework::{
    StatusCode,
    ai::{Config, ConfigError, DataClient, EndpointPolicy, Error, Limits},
    template::{Engine, EngineBuilder, Field, Record, Type},
};
use http_body_util::BodyExt;
use hyper::{
    Request, Response,
    body::{Body, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::{Sleep, timeout},
};

struct TestBody {
    chunks: VecDeque<Bytes>,
    delay: Option<Pin<Box<Sleep>>>,
    disconnect: bool,
    dropped: Option<oneshot::Sender<()>>,
}

impl TestBody {
    fn text(text: impl Into<Bytes>) -> Self {
        Self {
            chunks: VecDeque::from([text.into()]),
            delay: None,
            disconnect: false,
            dropped: None,
        }
    }

    fn delayed(mut self, dropped: oneshot::Sender<()>) -> Self {
        self.delay = Some(Box::pin(tokio::time::sleep(Duration::from_secs(60))));
        self.dropped = Some(dropped);
        self
    }
}

impl Drop for TestBody {
    fn drop(&mut self) {
        if let Some(sender) = self.dropped.take() {
            let _ = sender.send(());
        }
    }
}

impl Body for TestBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if let Some(delay) = &mut self.delay {
            if delay.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.delay = None;
        }
        if self.disconnect {
            return Poll::Ready(Some(Err(std::io::ErrorKind::ConnectionReset.into())));
        }
        Poll::Ready(self.chunks.pop_front().map(|chunk| Ok(Frame::data(chunk))))
    }
}

struct Recorded {
    path: String,
    method: String,
    authorization: Option<String>,
    body: Value,
}

struct Mock {
    endpoint: String,
    requests: mpsc::Receiver<Recorded>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Mock {
    async fn start(responses: Vec<Response<TestBody>>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
        let (sender, requests) = mpsc::channel(32);
        let (stop, mut shutdown) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut shutdown => break,
                    result = connections.join_next(), if !connections.is_empty() => {
                        result.unwrap().unwrap();
                    }
                    accepted = listener.accept() => {
                        let (socket, _) = accepted.unwrap();
                        let responses = responses.clone();
                        let sender = sender.clone();
                        connections.spawn(async move {
                            let service = service_fn(move |request: Request<Incoming>| {
                                let sender = sender.clone();
                                let responses = responses.clone();
                                async move {
                                    let (parts, body) = request.into_parts();
                                    let bytes = body.collect().await.unwrap().to_bytes();
                                    sender.send(Recorded {
                                        path: parts.uri.path().to_owned(),
                                        method: parts.method.to_string(),
                                        authorization: parts.headers.get("authorization")
                                            .map(|value| value.to_str().unwrap().to_owned()),
                                        body: serde_json::from_slice(&bytes).unwrap(),
                                    }).await.unwrap();
                                    let response = responses.lock().unwrap().pop_front()
                                        .expect("unexpected retry or request");
                                    Ok::<_, Infallible>(response)
                                }
                            });
                            let _ = http1::Builder::new()
                                .serve_connection(TokioIo::new(socket), service).await;
                        });
                    }
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Self {
            endpoint,
            requests,
            stop,
            task,
        }
    }

    async fn received(&mut self) -> Recorded {
        timeout(Duration::from_secs(5), self.requests.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(5), self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

fn engine() -> Arc<Engine> {
    Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([
                    ("title", Field::required(Type::String)),
                    ("subtitle", Field::optional(Type::String)),
                ])
                .unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    )
}

fn config(endpoint: &str) -> Config {
    Config {
        endpoint: endpoint.to_owned(),
        model: "explicit-test-model".to_owned(),
        api_key: None,
        endpoint_policy: EndpointPolicy::LoopbackHttp,
        limits: Limits {
            timeout: Duration::from_secs(5),
            ..Limits::default()
        },
    }
}

fn completion(content: &str) -> Value {
    json!({
        "choices": [{
            "finish_reason": "stop",
            "message": { "role": "assistant", "content": content }
        }]
    })
}

fn reply(value: Value) -> Response<TestBody> {
    Response::new(TestBody::text(value.to_string()))
}

fn valid_reply() -> Response<TestBody> {
    reply(completion(r#"{"title":"Hello <script>"}"#))
}

#[tokio::test]
async fn request_shape_closed_schema_optional_fields_and_no_ambient_credentials() {
    let mut mock = Mock::start(vec![valid_reply(), valid_reply()]).await;
    let client = DataClient::new(config(&mock.endpoint), engine()).unwrap();
    assert_eq!(
        client.generate("Write a title").await.unwrap(),
        json!({"title":"Hello <script>"})
    );
    let request = mock.received().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/chat/completions");
    assert!(request.authorization.is_none());
    assert_eq!(request.body["model"], "explicit-test-model");
    assert_eq!(request.body["n"], 1);
    assert_eq!(request.body["stream"], false);
    assert_eq!(
        request.body["response_format"],
        json!({"type": "json_object"})
    );
    assert!(request.body.get("tools").is_none());
    let messages = request.body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    let system = messages[0]["content"].as_str().unwrap();
    let schema: Value = serde_json::from_str(system.split_once("Schema: ").unwrap().1).unwrap();
    assert_eq!(schema, engine().data_schema());
    assert_eq!(schema["$defs"]["Page"]["additionalProperties"], false);
    assert_eq!(schema["$defs"]["Page"]["required"], json!(["title"]));
    assert_eq!(
        messages[1],
        json!({"role":"user", "content":"Write a title"})
    );

    let mut settings = config(&mock.endpoint);
    settings.api_key = Some("test-credential-not-real".to_owned());
    let authenticated = DataClient::new(settings, engine()).unwrap();
    authenticated.generate("Second request").await.unwrap();
    assert_eq!(
        mock.received().await.authorization.as_deref(),
        Some("Bearer test-credential-not-real")
    );
    mock.stop().await;
}

#[tokio::test]
async fn rejects_type_mismatch_unknown_fields_malformed_or_ambiguous_results_and_recovers() {
    let mut refused = completion(r#"{"title":"valid"}"#);
    refused["choices"][0]["message"]["refusal"] = json!("private refusal");
    let mut tool = completion(r#"{"title":"valid"}"#);
    tool["choices"][0]["message"]["tool_calls"] = json!([{
        "id": "call_1",
        "type": "function",
        "function": { "name": "lookup", "arguments": "{}" }
    }]);
    let mut truncated = completion(r#"{"title":"valid"}"#);
    truncated["choices"][0]["finish_reason"] = json!("length");
    let mut multiple = completion(r#"{"title":"valid"}"#);
    multiple["choices"] = json!([
        multiple["choices"][0].clone(),
        multiple["choices"][0].clone()
    ]);
    let mut mock = Mock::start(vec![
        reply(completion(r#"{"title":17}"#)),
        reply(completion(r#"{"title":"valid","unknown":true}"#)),
        reply(completion(r#"{"title":"valid","subtitle":null}"#)),
        Response::new(TestBody::text("private malformed envelope")),
        reply(completion("```json\n{}\n```")),
        reply(json!({"choices":[]})),
        reply(refused),
        reply(tool),
        reply(truncated),
        reply(multiple),
        valid_reply(),
    ])
    .await;
    let client = DataClient::new(config(&mock.endpoint), engine()).unwrap();
    for expected in [Error::InvalidData; 3]
        .into_iter()
        .chain([Error::InvalidResponse; 7])
    {
        assert_eq!(client.generate("private prompt").await, Err(expected));
        mock.received().await;
    }
    assert!(client.generate("recovery").await.is_ok());
    mock.received().await;
    mock.stop().await;
}

#[tokio::test]
async fn accepts_empty_tool_call_and_refusal_spellings_from_compatible_servers() {
    // vLLM and other OpenAI-compatible servers spell "no tool call" or "no
    // refusal" as null, [] , {} or "" instead of omitting the field.
    let spellings = [
        ("tool_calls", json!([])),
        ("tool_calls", Value::Null),
        ("function_call", json!({})),
        ("function_call", Value::Null),
        ("refusal", Value::Null),
        ("refusal", json!("")),
    ];
    let replies = spellings
        .iter()
        .map(|(field, value)| {
            let mut body = completion(r#"{"title":"valid"}"#);
            body["choices"][0]["message"][*field] = value.clone();
            reply(body)
        })
        .collect();
    let mut mock = Mock::start(replies).await;
    let client = DataClient::new(config(&mock.endpoint), engine()).unwrap();
    for (field, value) in &spellings {
        assert_eq!(
            client.generate("private prompt").await,
            Ok(json!({"title":"valid"})),
            "{field} = {value}"
        );
        mock.received().await;
    }
    mock.stop().await;
}

#[tokio::test]
async fn enforces_prompt_schema_request_and_actual_chunked_response_bytes() {
    let mut mock = Mock::start(vec![
        Response::new(TestBody {
            chunks: VecDeque::from([Bytes::from(vec![b' '; 96]), Bytes::from(vec![b' '; 96])]),
            delay: None,
            disconnect: false,
            dropped: None,
        }),
        valid_reply(),
    ])
    .await;
    let mut settings = config(&mock.endpoint);
    settings.limits.prompt_bytes = 4;
    settings.limits.response_bytes = 128;
    let client = DataClient::new(settings, engine()).unwrap();
    assert_eq!(client.generate("ééé").await, Err(Error::PromptTooLarge));
    assert_eq!(client.generate("okay").await, Err(Error::ResponseTooLarge));
    mock.received().await;
    assert!(client.generate("okay").await.is_ok());
    mock.received().await;

    let mut settings = config(&mock.endpoint);
    settings.limits.request_bytes = 8;
    let small_request = DataClient::new(settings, engine()).unwrap();
    assert_eq!(
        small_request.generate("okay").await,
        Err(Error::RequestTooLarge)
    );
    let mut settings = config(&mock.endpoint);
    settings.limits.schema_bytes = 1;
    assert!(matches!(
        DataClient::new(settings, engine()),
        Err(ConfigError::SchemaTooLarge)
    ));
    assert!(mock.requests.try_recv().is_err());
    mock.stop().await;
}

#[tokio::test]
async fn rejects_oversized_content_length_and_transport_disconnect_then_recovers() {
    let mut oversized = Response::new(TestBody::text(vec![b' '; 512]));
    oversized
        .headers_mut()
        .insert("content-length", "512".parse().unwrap());
    let mut disconnected = valid_reply();
    disconnected.body_mut().disconnect = true;
    let mut mock = Mock::start(vec![oversized, disconnected, valid_reply()]).await;
    let mut settings = config(&mock.endpoint);
    settings.limits.response_bytes = 256;
    let client = DataClient::new(settings, engine()).unwrap();
    assert_eq!(client.generate("test").await, Err(Error::ResponseTooLarge));
    mock.received().await;
    assert_eq!(client.generate("test").await, Err(Error::Transport));
    mock.received().await;
    assert!(client.generate("test").await.is_ok());
    mock.received().await;
    mock.stop().await;
}

#[tokio::test]
async fn total_timeout_releases_capacity_and_drops_upstream_body() {
    let (dropped, drop_received) = oneshot::channel();
    let delayed = Response::new(TestBody::text("unread private body").delayed(dropped));
    let mut mock = Mock::start(vec![delayed, valid_reply()]).await;
    let mut settings = config(&mock.endpoint);
    settings.limits.timeout = Duration::from_millis(150);
    settings.limits.concurrency = 1;
    let client = DataClient::new(settings, engine()).unwrap();
    assert_eq!(client.generate("test").await, Err(Error::Timeout));
    mock.received().await;
    timeout(Duration::from_secs(5), drop_received)
        .await
        .unwrap()
        .unwrap();
    assert!(client.generate("recovery").await.is_ok());
    mock.received().await;
    mock.stop().await;
}

#[tokio::test]
async fn clones_saturate_immediately_and_cancellation_drops_work_and_recovers() {
    let (dropped, drop_received) = oneshot::channel();
    let delayed = Response::new(TestBody::text("unread private body").delayed(dropped));
    let mut mock = Mock::start(vec![delayed, valid_reply()]).await;
    let mut settings = config(&mock.endpoint);
    settings.limits.concurrency = 1;
    let client = DataClient::new(settings, engine()).unwrap();
    let clone = client.clone();
    let task = tokio::spawn(async move { clone.generate("cancel me").await });
    mock.received().await;
    assert_eq!(
        timeout(Duration::from_millis(50), client.generate("saturated"))
            .await
            .unwrap(),
        Err(Error::Saturated)
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(5), drop_received)
        .await
        .unwrap()
        .unwrap();
    assert!(client.generate("recovery").await.is_ok());
    mock.received().await;
    mock.stop().await;
}

#[tokio::test]
async fn redirects_and_http_errors_are_not_followed_retried_or_exposed() {
    let target = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let redirect = Response::builder()
        .status(StatusCode::TEMPORARY_REDIRECT)
        .header(
            "location",
            format!(
                "http://{}/private?secret=query",
                target.local_addr().unwrap()
            ),
        )
        .body(TestBody::text("private redirect response"))
        .unwrap();
    let rejected = Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .body(TestBody::text("private provider error and credential"))
        .unwrap();
    let mut mock = Mock::start(vec![redirect, rejected, valid_reply()]).await;
    let mut settings = config(&mock.endpoint);
    settings.api_key = Some("private-key".to_owned());
    let debug = format!("{settings:?}");
    for secret in ["private-key", "127.0.0.1", "explicit-test-model"] {
        assert!(!debug.contains(secret));
    }
    let client = DataClient::new(settings, engine()).unwrap();
    assert!(!format!("{client:?}").contains("private-key"));
    for status in [StatusCode::TEMPORARY_REDIRECT, StatusCode::UNAUTHORIZED] {
        let error = client.generate("private prompt").await.unwrap_err();
        assert_eq!(error, Error::Upstream(status));
        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
        let text = format!("{error} {error:?}");
        for secret in ["private", "credential", "query", "127.0.0.1"] {
            assert!(!text.contains(secret));
        }
        mock.received().await;
    }
    assert!(
        timeout(Duration::from_millis(50), target.accept())
            .await
            .is_err()
    );
    assert!(client.generate("recovery").await.is_ok());
    mock.received().await;
    assert!(mock.requests.try_recv().is_err());
    mock.stop().await;
}

#[test]
fn endpoint_policy_and_finite_configuration_are_explicit() {
    for endpoint in [
        "http://127.0.0.1/v1/chat/completions",
        "https://user:private@example.invalid/v1/chat/completions",
        "https://@example.invalid/v1/chat/completions",
        "https://example.invalid/v1/chat/completions?secret=value",
        "https://example.invalid/v1/chat/completions#secret",
        "ftp://example.invalid/v1/chat/completions",
        "https://example.invalid\\@127.0.0.1/",
        "not a URL",
    ] {
        let settings = Config::new(endpoint, "explicit-test-model");
        assert!(matches!(
            DataClient::new(settings, engine()),
            Err(ConfigError::Endpoint)
        ));
    }
    for endpoint in [
        "http://localhost/v1/chat/completions",
        "http://192.168.1.1/v1/chat/completions",
        "http://0.0.0.0/v1/chat/completions",
        "http://[::]/v1/chat/completions",
        "http://example.invalid/v1/chat/completions",
        "http://127.0.0.1/?secret=value",
    ] {
        assert!(matches!(
            DataClient::new(config(endpoint), engine()),
            Err(ConfigError::Endpoint)
        ));
    }
    for endpoint in [
        "https://example.invalid/custom/completions",
        "http://127.0.0.1:1234/v1/chat/completions",
        "http://[::1]:1234/v1/chat/completions",
    ] {
        assert!(DataClient::new(config(endpoint), engine()).is_ok());
    }
    for limits in [
        Limits {
            prompt_bytes: 0,
            ..Limits::default()
        },
        Limits {
            schema_bytes: 0,
            ..Limits::default()
        },
        Limits {
            request_bytes: 0,
            ..Limits::default()
        },
        Limits {
            response_bytes: 0,
            ..Limits::default()
        },
        Limits {
            response_bytes: usize::MAX,
            ..Limits::default()
        },
        Limits {
            concurrency: 0,
            ..Limits::default()
        },
        Limits {
            concurrency: 1025,
            ..Limits::default()
        },
        Limits {
            timeout: Duration::ZERO,
            ..Limits::default()
        },
        Limits {
            timeout: Duration::from_secs(301),
            ..Limits::default()
        },
    ] {
        let mut settings = config("https://example.invalid/completions");
        settings.limits = limits;
        assert!(matches!(
            DataClient::new(settings, engine()),
            Err(ConfigError::Limits)
        ));
    }
    for credential in ["", "private\ninjected: header", " ", "two tokens", "á"] {
        let mut settings = config("https://example.invalid/completions");
        settings.api_key = Some(credential.to_owned());
        assert!(matches!(
            DataClient::new(settings, engine()),
            Err(ConfigError::Credential)
        ));
    }
    for model in ["", " ", "model\nheader"] {
        let mut settings = config("https://example.invalid/completions");
        settings.model = model.to_owned();
        assert!(matches!(
            DataClient::new(settings, engine()),
            Err(ConfigError::Model)
        ));
    }
}
