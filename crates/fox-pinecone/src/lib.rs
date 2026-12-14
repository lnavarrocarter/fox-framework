//! Pinecone for Fox applications, over Pinecone's REST data plane.
//!
//! [`PineconeStore`] talks to one serverless or pod index through its host
//! URL and implements [`VectorStore`] with the Fox adapter contract:
//! explicit [`PineconeConfig`] (the API key is required, redacted from
//! `Debug` and never read from the environment), the core resilience
//! policies, `fox::vectors` spans with `db.system = "pinecone"` and the
//! collection name (never vectors or metadata), and a readiness check on
//! `describe_index_stats`.
//!
//! A Pinecone index has one dimension and metric, so every [`Collection`] is
//! a **namespace** of that index: [`VectorStore::ensure_collection`] checks
//! the collection against the index (namespaces are created on first
//! upsert). Upserts are sent in requests of at most [`UPSERT_CHUNK`]
//! vectors and [`MAX_REQUEST_BYTES`] of JSON (Pinecone's 2 MB limit).
//! Scores follow the metric: cosine similarity, dot product or Euclidean
//! distance (Pinecone reports the squared distance; it is square-rooted).
//!
//! ```no_run
//! use fox_pinecone::{PineconeConfig, PineconeStore};
//! use fox_vectors::{Collection, Metric, Query, VectorStore};
//!
//! # async fn demo(api_key: String) -> Result<(), fox_vectors::VectorError> {
//! let config = PineconeConfig::new(
//!     "https://docs-abc123.svc.aped-4627-b74a.pinecone.io",
//!     api_key,
//!     Metric::Cosine,
//! );
//! let store = PineconeStore::new(config)?;
//! let docs = Collection::new("docs", 1536, Metric::Cosine)?;
//! store.ensure_collection(&docs).await?;
//! let found = store.query(&docs, &Query::new(vec![0.1; 1536], 5)).await?;
//! # let _ = found; Ok(()) }
//! ```

use fox_vectors::{
    BoxFuture, Collection, Match, Metric, Probe, Query, Record, StoreHealth, VectorError,
    VectorStore,
    http::{Body, HttpBackend, HttpSettings, Method, Secret, parse_base_url},
};
use serde_json::{Map, Value, json};
use std::fmt;

/// Vectors sent per upsert request (Pinecone's recommended batch size).
pub const UPSERT_CHUNK: usize = 100;
/// Largest upsert request body sent, in bytes: under Pinecone's 2 MB
/// request limit with room for the envelope (namespace, brackets).
pub const MAX_REQUEST_BYTES: usize = 2_000_000 - 4_096;
/// The data-plane API version sent in `X-Pinecone-API-Version`.
pub const DEFAULT_API_VERSION: &str = "2025-04";

/// Explicit client configuration.
#[derive(Clone)]
pub struct PineconeConfig {
    /// The index host, e.g. `https://docs-abc123.svc.aped-4627-b74a.pinecone.io`
    /// (from the Pinecone console or `describe_index`).
    pub index_host: String,
    /// Sent as the `Api-Key` header. Required. Redacted from `Debug`.
    pub api_key: Secret,
    /// The metric the index was created with. Pinecone does not report it
    /// on the data plane, so collections are checked against this value.
    pub metric: Metric,
    /// `X-Pinecone-API-Version`, e.g. `2025-04`.
    pub api_version: String,
    /// Timeouts, retries, bulkhead and response limit. `require_tls`
    /// defaults to `true` here.
    pub http: HttpSettings,
}

impl PineconeConfig {
    /// Defaults for everything but the host, key and metric.
    pub fn new(index_host: impl Into<String>, api_key: impl Into<Secret>, metric: Metric) -> Self {
        Self {
            index_host: index_host.into(),
            api_key: api_key.into(),
            metric,
            api_version: DEFAULT_API_VERSION.to_owned(),
            http: HttpSettings {
                require_tls: true,
                ..HttpSettings::default()
            },
        }
    }

    /// Check the host, key, API version and transport settings.
    pub fn validate(&self) -> Result<(), VectorError> {
        parse_base_url(&self.index_host, self.http.require_tls)?;
        if self.api_key.is_empty() {
            return Err(VectorError::invalid("api_key", "is required"));
        }
        let version = self.api_version.as_bytes();
        let valid = (1..=32).contains(&version.len())
            && version
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
        if !valid {
            return Err(VectorError::invalid(
                "api_version",
                "must be 1-32 bytes of letters, digits, '-' or '.'",
            ));
        }
        self.http.validate()
    }
}

impl fmt::Debug for PineconeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PineconeConfig")
            .field("index_host", &self.index_host)
            .field("api_key", &self.api_key)
            .field("metric", &self.metric)
            .field("api_version", &self.api_version)
            .field("http", &self.http)
            .finish()
    }
}

/// A Pinecone index client. Cheap to clone; clones share connections and
/// lifecycle.
#[derive(Clone, Debug)]
pub struct PineconeStore {
    http: HttpBackend,
    metric: Metric,
    timeout: std::time::Duration,
}

impl PineconeStore {
    /// Validate `config` and build the client. No request is sent.
    pub fn new(config: PineconeConfig) -> Result<Self, VectorError> {
        config.validate()?;
        let base = parse_base_url(&config.index_host, config.http.require_tls)?;
        let version = Secret::new(config.api_version.clone());
        Ok(Self {
            http: HttpBackend::new(
                "pinecone",
                base,
                &[
                    ("api-key", &config.api_key),
                    ("x-pinecone-api-version", &version),
                ],
                &config.http,
            )?,
            metric: config.metric,
            timeout: config.http.request_timeout,
        })
    }

    /// A readiness check on `describe_index_stats`, named `pinecone`.
    pub fn health_check(&self) -> StoreHealth<PineconeStore> {
        StoreHealth::new(self.clone(), "pinecone", self.timeout)
    }

    async fn stats(&self, collection: Option<&str>) -> Result<Value, VectorError> {
        self.http
            .send(
                "describe_index_stats",
                collection,
                true,
                Method::POST,
                &["describe_index_stats"],
                &[],
                Body::Json(&json!({})),
            )
            .await
    }

    async fn ensure(&self, collection: &Collection) -> Result<(), VectorError> {
        if collection.metric() != self.metric {
            return Err(VectorError::Mismatch { what: "metric" });
        }
        let stats = self.stats(Some(collection.name())).await?;
        match stats["dimension"].as_u64() {
            Some(dimension) if dimension == collection.dimension() as u64 => Ok(()),
            Some(_) => Err(VectorError::Mismatch { what: "dimension" }),
            None => Err(VectorError::Decode),
        }
    }

    fn check(&self, collection: &Collection) -> Result<(), VectorError> {
        if collection.metric() != self.metric {
            return Err(VectorError::Mismatch { what: "metric" });
        }
        Ok(())
    }

    async fn put(&self, collection: &Collection, records: &[Record]) -> Result<(), VectorError> {
        self.check(collection)?;
        collection.check_records(records)?;
        for chunk in upsert_chunks(records) {
            let body = upsert_body(collection.name(), chunk);
            self.http
                .send::<Value>(
                    "upsert",
                    Some(collection.name()),
                    true,
                    Method::POST,
                    &["vectors", "upsert"],
                    &[],
                    Body::Json(&body),
                )
                .await?;
        }
        Ok(())
    }

    async fn remove(&self, collection: &Collection, ids: &[String]) -> Result<(), VectorError> {
        self.check(collection)?;
        collection.check_ids(ids)?;
        let body = json!({ "ids": ids, "namespace": collection.name() });
        self.http
            .send::<Value>(
                "delete",
                Some(collection.name()),
                true,
                Method::POST,
                &["vectors", "delete"],
                &[],
                Body::Json(&body),
            )
            .await
            .map(drop)
    }

    async fn search(
        &self,
        collection: &Collection,
        query: &Query,
    ) -> Result<Vec<Match>, VectorError> {
        self.check(collection)?;
        collection.check_query(query)?;
        let body = query_body(collection.name(), query);
        let response: Value = self
            .http
            .send(
                "query",
                Some(collection.name()),
                true,
                Method::POST,
                &["query"],
                &[],
                Body::Json(&body),
            )
            .await?;
        decode_query(&response, self.metric)
    }

    async fn total(&self, collection: &Collection) -> Result<u64, VectorError> {
        self.check(collection)?;
        let stats = self.stats(Some(collection.name())).await?;
        if !stats.is_object() {
            return Err(VectorError::Decode);
        }
        Ok(stats["namespaces"][collection.name()]["vectorCount"]
            .as_u64()
            .unwrap_or(0))
    }
}

/// Split records into upsert requests of at most [`UPSERT_CHUNK`] vectors
/// and [`MAX_REQUEST_BYTES`] of serialized vectors. A single valid record
/// (16000 dimensions and 40 KiB of metadata) is far below the byte limit.
pub fn upsert_chunks(records: &[Record]) -> Vec<&[Record]> {
    let mut chunks = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (index, record) in records.iter().enumerate() {
        let size = serde_json::to_vec(&vector_json(record))
            .map(|v| v.len())
            .unwrap_or(0)
            + 1;
        if index > start && (index - start == UPSERT_CHUNK || bytes + size > MAX_REQUEST_BYTES) {
            chunks.push(&records[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += size;
    }
    if start < records.len() {
        chunks.push(&records[start..]);
    }
    chunks
}

fn vector_json(record: &Record) -> Value {
    let mut vector = json!({ "id": record.id, "values": record.vector });
    if !record.metadata.is_empty() {
        vector["metadata"] = Value::Object(record.metadata.clone());
    }
    vector
}

/// The JSON body of an upsert request.
pub fn upsert_body(namespace: &str, records: &[Record]) -> Value {
    let vectors: Vec<Value> = records.iter().map(vector_json).collect();
    json!({ "vectors": vectors, "namespace": namespace })
}

/// The JSON body of a query request.
pub fn query_body(namespace: &str, query: &Query) -> Value {
    let mut body = json!({
        "namespace": namespace,
        "vector": query.vector,
        "topK": query.top_k,
        "includeMetadata": true,
        "includeValues": false,
    });
    if let Some(filter) = &query.filter {
        body["filter"] = filter.to_operator_json();
    }
    body
}

/// Pinecone's name for a metric.
pub fn metric_name(metric: Metric) -> &'static str {
    match metric {
        Metric::Cosine => "cosine",
        Metric::Dot => "dotproduct",
        Metric::Euclidean => "euclidean",
    }
}

fn decode_query(response: &Value, metric: Metric) -> Result<Vec<Match>, VectorError> {
    let matches = response["matches"].as_array().ok_or(VectorError::Decode)?;
    matches
        .iter()
        .map(|found| {
            let id = found["id"].as_str().ok_or(VectorError::Decode)?.to_owned();
            let raw = found["score"].as_f64().ok_or(VectorError::Decode)?;
            let score = match metric {
                Metric::Euclidean => raw.max(0.0).sqrt(),
                Metric::Cosine | Metric::Dot => raw,
            } as f32;
            let metadata = match &found["metadata"] {
                Value::Object(metadata) => metadata.clone(),
                Value::Null => Map::new(),
                _ => return Err(VectorError::Decode),
            };
            Ok(Match {
                id,
                score,
                metadata,
            })
        })
        .collect()
}

impl Probe for PineconeStore {
    fn probe(&self) -> BoxFuture<'_, Result<(), VectorError>> {
        Box::pin(async move {
            self.http
                .send::<Value>(
                    "describe_index_stats",
                    None,
                    false,
                    Method::POST,
                    &["describe_index_stats"],
                    &[],
                    Body::Json(&json!({})),
                )
                .await
                .map(drop)
        })
    }
}

impl VectorStore for PineconeStore {
    fn system(&self) -> &'static str {
        "pinecone"
    }

    fn ensure_collection<'a>(
        &'a self,
        collection: &'a Collection,
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.ensure(collection))
    }

    fn upsert<'a>(
        &'a self,
        collection: &'a Collection,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.put(collection, records))
    }

    fn delete<'a>(
        &'a self,
        collection: &'a Collection,
        ids: &'a [String],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.remove(collection, ids))
    }

    fn query<'a>(
        &'a self,
        collection: &'a Collection,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Vec<Match>, VectorError>> {
        Box::pin(self.search(collection, query))
    }

    fn count<'a>(&'a self, collection: &'a Collection) -> BoxFuture<'a, Result<u64, VectorError>> {
        Box::pin(self.total(collection))
    }

    fn close(&self) {
        self.http.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fox_vectors::Filter;

    #[test]
    fn config_requires_a_key_and_tls_and_redacts_the_key() {
        let config =
            PineconeConfig::new("https://idx.svc.pinecone.io", "pc-s3cret", Metric::Cosine);
        assert!(config.validate().is_ok());
        assert!(!format!("{config:?}").contains("pc-s3cret"));
        assert!(
            PineconeConfig::new("https://idx.svc.pinecone.io", "", Metric::Cosine)
                .validate()
                .is_err()
        );
        assert!(
            PineconeConfig::new("http://idx.svc.pinecone.io", "k", Metric::Cosine)
                .validate()
                .is_err()
        );
        let mut bad = PineconeConfig::new("https://idx", "k", Metric::Cosine);
        bad.api_version = "2025/04".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn bodies_use_the_namespace_and_operator_filters() {
        let query = Query::new(vec![1.0, 0.0], 3).filter(Filter::and([
            Filter::eq("lang", "es"),
            Filter::between("year", Some(2020.0), None),
        ]));
        assert_eq!(
            query_body("docs", &query),
            json!({
                "namespace": "docs", "vector": [1.0, 0.0], "topK": 3,
                "includeMetadata": true, "includeValues": false,
                "filter": { "$and": [{ "lang": { "$eq": "es" } }, { "year": { "$gte": 2020 } }] }
            })
        );
        let records = [
            Record::new("a", vec![1.0]).with("tags", json!(["x"])),
            Record::new("b", vec![2.0]),
        ];
        assert_eq!(
            upsert_body("docs", &records),
            json!({ "namespace": "docs", "vectors": [
                { "id": "a", "values": [1.0], "metadata": { "tags": ["x"] } },
                { "id": "b", "values": [2.0] }
            ] })
        );
    }

    #[test]
    fn euclidean_scores_are_square_rooted() {
        let response = json!({ "matches": [{ "id": "a", "score": 9.0 }] });
        let found = decode_query(&response, Metric::Euclidean).unwrap();
        assert!((found[0].score - 3.0).abs() < 1e-6);
        assert!(found[0].metadata.is_empty());
        assert!(decode_query(&json!({}), Metric::Cosine).is_err());
        assert_eq!(metric_name(Metric::Dot), "dotproduct");
    }
}
