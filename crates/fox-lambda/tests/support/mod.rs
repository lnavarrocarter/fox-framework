//! A local stand-in for the Lambda runtime API, shared by the runtime tests.
//! Each test binary that uses it must hold a single test: the runtime client
//! reads process variables.

use serde_json::Value;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};

/// One parsed request: method, path, body.
async fn read_request(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
) -> Option<(String, String, Vec<u8>)> {
    loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while buffer.len() < end + 4 + length {
                let mut chunk = [0; 4096];
                let read = stream.read(&mut chunk).await.ok()?;
                if read == 0 {
                    return None;
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let body = buffer[end + 4..end + 4 + length].to_vec();
            buffer.drain(..end + 4 + length);
            let mut first = head.lines().next()?.split(' ');
            return Some((first.next()?.to_owned(), first.next()?.to_owned(), body));
        }
        let mut chunk = [0; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn reply(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", body.len());
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

/// Bind the stand-in, point the runtime client at it and serve `events` in
/// order; the poll after the last one is held open. Every response or error
/// posted back is sent on the returned channel as `(path, body)`.
pub async fn runtime(
    events: Vec<(&'static str, Value)>,
) -> mpsc::UnboundedReceiver<(String, Vec<u8>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    // SAFETY: set before the runtime starts, and each binary has one test.
    unsafe {
        for (name, value) in [
            ("AWS_LAMBDA_RUNTIME_API", address.as_str()),
            ("AWS_LAMBDA_FUNCTION_NAME", "fox-test"),
            ("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "128"),
            ("AWS_LAMBDA_FUNCTION_VERSION", "$LATEST"),
            ("AWS_LAMBDA_LOG_STREAM_NAME", "stream"),
            ("AWS_LAMBDA_LOG_GROUP_NAME", "group"),
        ] {
            std::env::set_var(name, value);
        }
    }
    let (posted, results) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut queue = events.into_iter();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let posted = posted.clone();
            let mut next = || queue.next();
            // The client keeps one connection alive; serve it until it closes.
            let mut buffer = Vec::new();
            while let Some((method, path, body)) = read_request(&mut stream, &mut buffer).await {
                if method == "GET" && path.ends_with("/invocation/next") {
                    let Some((id, event)) = next() else {
                        // No more events: hold the poll open.
                        std::future::pending::<()>().await;
                        return;
                    };
                    let deadline = (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        + Duration::from_secs(30))
                    .as_millis()
                    .to_string();
                    reply(
                        &mut stream,
                        "200 OK",
                        &[
                            ("content-type", "application/json"),
                            ("lambda-runtime-aws-request-id", id),
                            ("lambda-runtime-deadline-ms", &deadline),
                            (
                                "lambda-runtime-invoked-function-arn",
                                "arn:aws:lambda:us-east-1:123456789012:function:fox-test",
                            ),
                            (
                                "lambda-runtime-trace-id",
                                "Root=1-5e1b4151-5ac6c58f5b5daa6532e4f6f3",
                            ),
                        ],
                        &serde_json::to_vec(&event).unwrap(),
                    )
                    .await;
                } else {
                    posted.send((path, body)).unwrap();
                    reply(&mut stream, "202 Accepted", &[], b"{}").await;
                }
            }
        }
    });
    results
}

/// The HTTP API fixture with `rawPath` replaced.
pub fn http_event(path: &str) -> Value {
    let mut event: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/http_api.json"
        ))
        .unwrap(),
    )
    .unwrap();
    event["rawPath"] = Value::String(path.into());
    event
}
