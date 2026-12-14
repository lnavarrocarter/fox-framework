//! Pinecone has no local server, so these tests run the client against a
//! scripted HTTP double on 127.0.0.1.

use fox_framework::health::HealthCheck;
use fox_pinecone::{PineconeConfig, PineconeStore};
use fox_vectors::{Collection, Filter, Metric, Query, Record, VectorError, VectorStore};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// Serve the scripted `(status, body)` responses in order (the last one
/// repeats), one per connection, and record every request.
async fn double(script: Vec<(u16, Value)>) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen: Log = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        let mut index = 0;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (status, reply) = script[index.min(script.len() - 1)].clone();
            index += 1;
            let log = log.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                let mut lines = head.split("\r\n");
                let line = lines.next().unwrap().to_owned();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(": "))
                    .map(|(n, v)| (n.to_ascii_lowercase(), v.to_owned()))
                    .collect();
                let length: usize = headers
                    .iter()
                    .find(|(n, _)| n == "content-length")
                    .map(|(_, v)| v.parse().unwrap())
                    .unwrap_or(0);
                while buffer.len() < header_end + length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let body = serde_json::from_slice(&buffer[header_end..header_end + length])
                    .unwrap_or(Value::Null);
                log.lock().unwrap().push(Seen {
                    line,
                    headers,
                    body,
                });
                let payload = serde_json::to_vec(&reply).unwrap();
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    payload.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&payload).await.unwrap();
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{address}"), seen)
}

fn client(url: &str, metric: Metric) -> PineconeStore {
    let mut config = PineconeConfig::new(url, "pc-test-key", metric);
    config.http.require_tls = false;
    config.http.retry.initial_backoff = Duration::from_millis(1);
    config.http.retry.max_backoff = Duration::from_millis(2);
    PineconeStore::new(config).unwrap()
}

fn records(count: usize) -> Vec<Record> {
    (0..count)
        .map(|i| Record::new(format!("r{i}"), vec![1.0, i as f32]).with("n", i as i64))
        .collect()
}

#[tokio::test]
async fn upserts_are_chunked_into_the_namespace_with_auth_headers() {
    let (url, seen) = double(vec![(200, json!({ "upsertedCount": 100 }))]).await;
    let store = client(&url, Metric::Cosine);
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    store.upsert(&docs, &records(250)).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    let sizes: Vec<usize> = seen
        .iter()
        .map(|s| s.body["vectors"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [100, 100, 50]);
    for request in &seen {
        assert_eq!(request.line, "POST /vectors/upsert HTTP/1.1");
        assert_eq!(request.header("api-key"), Some("pc-test-key"));
        assert_eq!(request.header("x-pinecone-api-version"), Some("2025-04"));
        assert_eq!(request.body["namespace"], "docs");
    }
}

#[tokio::test]
async fn queries_send_filters_and_decode_matches() {
    let (url, seen) = double(vec![(
        200,
        json!({ "matches": [
            { "id": "a", "score": 4.0, "metadata": { "lang": "es" } },
            { "id": "b", "score": 9.0 }
        ], "namespace": "docs" }),
    )])
    .await;
    let store = client(&url, Metric::Euclidean);
    let docs = Collection::new("docs", 2, Metric::Euclidean).unwrap();
    let query = Query::new(vec![1.0, 0.0], 2).filter(Filter::is_in("lang", ["es", "en"]));
    let found = store.query(&docs, &query).await.unwrap();
    assert_eq!(found[0].id, "a");
    assert!((found[0].score - 2.0).abs() < 1e-6);
    assert!((found[1].score - 3.0).abs() < 1e-6);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0].line, "POST /query HTTP/1.1");
    assert_eq!(
        seen[0].body["filter"],
        json!({ "lang": { "$in": ["es", "en"] } })
    );
    assert_eq!(seen[0].body["topK"], 2);
    assert_eq!(seen[0].body["includeValues"], false);
}

#[tokio::test]
async fn throttling_is_retried_and_auth_failures_are_not() {
    let (url, seen) = double(vec![
        (429, json!({ "error": "slow down" })),
        (503, json!({})),
        (200, json!({})),
    ])
    .await;
    let store = client(&url, Metric::Cosine);
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    store.delete(&docs, &["a".to_owned()]).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(
        seen.lock().unwrap()[2].body,
        json!({ "ids": ["a"], "namespace": "docs" })
    );

    let (url, seen) = double(vec![(401, json!({ "error": "bad key pc-test-key" }))]).await;
    let store = client(&url, Metric::Cosine);
    let error = store.count(&docs).await.unwrap_err();
    assert!(matches!(error, VectorError::Unauthorized));
    assert!(!error.to_string().contains("pc-test-key"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn collections_are_checked_against_the_index() {
    let stats = json!({ "dimension": 2, "namespaces": { "docs": { "vectorCount": 7 } } });
    let (url, _) = double(vec![(200, stats)]).await;
    let store = client(&url, Metric::Cosine);
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    store.ensure_collection(&docs).await.unwrap();
    assert_eq!(store.count(&docs).await.unwrap(), 7);
    let other = Collection::new("other", 2, Metric::Cosine).unwrap();
    assert_eq!(store.count(&other).await.unwrap(), 0);
    let wide = Collection::new("docs", 3, Metric::Cosine).unwrap();
    assert!(matches!(
        store.ensure_collection(&wide).await,
        Err(VectorError::Mismatch { what: "dimension" })
    ));
    let dot = Collection::new("docs", 2, Metric::Dot).unwrap();
    assert!(matches!(
        store.ensure_collection(&dot).await,
        Err(VectorError::Mismatch { what: "metric" })
    ));
    assert!(store.health_check().check().await.is_ok());
    store.close();
    assert!(matches!(store.count(&docs).await, Err(VectorError::Closed)));
}

#[tokio::test]
async fn invalid_arguments_never_reach_the_network() {
    let (url, seen) = double(vec![(200, json!({}))]).await;
    let store = client(&url, Metric::Cosine);
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    assert!(
        store
            .upsert(&docs, &[Record::new("a", vec![1.0])])
            .await
            .is_err()
    );
    assert!(
        store
            .query(&docs, &Query::new(vec![1.0, 0.0], 0))
            .await
            .is_err()
    );
    assert!(store.delete(&docs, &[]).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
    assert!(!format!("{store:?}").contains("pc-test-key"));
}

#[tokio::test]
async fn upserts_are_split_under_the_request_size_limit() {
    let (url, seen) = double(vec![(200, json!({}))]).await;
    let store = client(&url, Metric::Cosine);
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    let text = "x".repeat(39 * 1024);
    let records: Vec<Record> = (0..60)
        .map(|i| Record::new(format!("r{i}"), vec![1.0, 0.0]).with("text", text.clone()))
        .collect();
    store.upsert(&docs, &records).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(seen.len() >= 2, "60 records of ~39 KiB need two requests");
    let mut total = 0;
    for request in &seen {
        let size = serde_json::to_vec(&request.body).unwrap().len();
        assert!(size < 2_000_000, "request of {size} bytes");
        total += request.body["vectors"].as_array().unwrap().len();
    }
    assert_eq!(total, 60);
}

#[tokio::test]
async fn oversized_responses_fail_with_too_large() {
    let big =
        json!({ "matches": [{ "id": "a", "score": 1.0, "metadata": { "t": "x".repeat(4096) } }] });
    let (url, _) = double(vec![(200, big)]).await;
    let mut config = PineconeConfig::new(url, "pc-test-key", Metric::Cosine);
    config.http.require_tls = false;
    config.http.max_response_bytes = 1024;
    let store = PineconeStore::new(config).unwrap();
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    assert!(matches!(
        store.query(&docs, &Query::new(vec![1.0, 0.0], 1)).await,
        Err(VectorError::TooLarge)
    ));
}
