//! Qdrant for Fox applications, over Qdrant's REST API.
//!
//! [`QdrantStore`] implements [`VectorStore`] with the Fox adapter contract:
//! explicit [`QdrantConfig`] (the API key is redacted from `Debug` and never
//! read from the environment), the core resilience policies, `fox::vectors`
//! spans with `db.system = "qdrant"` and the collection name (never vectors
//! or payloads), and a readiness check on `/readyz`.
//!
//! Qdrant point ids must be integers or UUIDs, so each record id is mapped
//! to a deterministic UUID (SHA-256 based) and the original id is stored in
//! the reserved `_fox_id` payload field. Scores follow the collection metric:
//! cosine similarity, dot product or Euclidean distance.
//!
//! ```no_run
//! use fox_qdrant::{QdrantConfig, QdrantStore};
//! use fox_vectors::{Collection, Metric, Query, Record, VectorStore};
//!
//! # async fn demo() -> Result<(), fox_vectors::VectorError> {
//! let store = QdrantStore::new(QdrantConfig::new("http://127.0.0.1:6333"))?;
//! let docs = Collection::new("docs", 3, Metric::Cosine)?;
//! store.ensure_collection(&docs).await?;
//! store.upsert(&docs, &[Record::new("a", vec![1.0, 0.0, 0.0])]).await?;
//! let found = store.query(&docs, &Query::new(vec![1.0, 0.0, 0.0], 5)).await?;
//! # let _ = found; Ok(()) }
//! ```

use fox_vectors::{
    BoxFuture, Collection, Filter, Match, Metric, Probe, Query, Record, Scalar, StoreHealth,
    VectorError, VectorStore,
    http::{Body, HttpBackend, HttpSettings, Method, Secret, parse_base_url},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fmt;

/// Payload field holding the caller's record id.
pub const ID_FIELD: &str = "_fox_id";
/// Points sent per upsert request.
pub const UPSERT_CHUNK: usize = 256;

/// Explicit client configuration.
#[derive(Clone)]
pub struct QdrantConfig {
    /// REST base URL, e.g. `http://127.0.0.1:6333` or a Qdrant Cloud URL.
    /// Must not carry credentials.
    pub url: String,
    /// Sent as the `api-key` header when not empty. Redacted from `Debug`.
    pub api_key: Secret,
    /// Timeouts, retries, bulkhead and response limit.
    pub http: HttpSettings,
}

impl QdrantConfig {
    /// Defaults for everything but the URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            api_key: Secret::default(),
            http: HttpSettings::default(),
        }
    }

    /// Set the API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = key.into();
        self
    }

    /// Check the URL and transport settings.
    pub fn validate(&self) -> Result<(), VectorError> {
        parse_base_url(&self.url, self.http.require_tls)?;
        self.http.validate()
    }
}

impl fmt::Debug for QdrantConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QdrantConfig")
            .field("url", &self.url)
            .field("api_key", &self.api_key)
            .field("http", &self.http)
            .finish()
    }
}

/// A Qdrant client. Cheap to clone; clones share connections and lifecycle.
#[derive(Clone, Debug)]
pub struct QdrantStore {
    http: HttpBackend,
    timeout: std::time::Duration,
}

impl QdrantStore {
    /// Validate `config` and build the client. No request is sent.
    pub fn new(config: QdrantConfig) -> Result<Self, VectorError> {
        config.validate()?;
        let base = parse_base_url(&config.url, config.http.require_tls)?;
        Ok(Self {
            http: HttpBackend::new(
                "qdrant",
                base,
                &[("api-key", &config.api_key)],
                &config.http,
            )?,
            timeout: config.http.request_timeout,
        })
    }

    /// A readiness check on `GET /readyz`, named `qdrant`.
    pub fn health_check(&self) -> StoreHealth<QdrantStore> {
        StoreHealth::new(self.clone(), "qdrant", self.timeout)
    }

    async fn ensure(&self, collection: &Collection) -> Result<(), VectorError> {
        match self.describe(collection).await {
            Ok(()) => return Ok(()),
            Err(VectorError::NotFound) => {}
            Err(error) => return Err(error),
        }
        let body = json!({
            "vectors": { "size": collection.dimension(), "distance": distance(collection.metric()) }
        });
        let created = self
            .http
            .send::<Value>(
                "create_collection",
                Some(collection.name()),
                true,
                Method::PUT,
                &["collections", collection.name()],
                &[],
                Body::Json(&body),
            )
            .await;
        match created {
            Ok(_) => Ok(()),
            // Another process created it first: verify its parameters.
            Err(VectorError::Rejected) => self.describe(collection).await,
            Err(error) => Err(error),
        }
    }

    async fn describe(&self, collection: &Collection) -> Result<(), VectorError> {
        let info: Value = self
            .http
            .send(
                "get_collection",
                Some(collection.name()),
                true,
                Method::GET,
                &["collections", collection.name()],
                &[],
                Body::Empty,
            )
            .await?;
        let vectors = &info["result"]["config"]["params"]["vectors"];
        if vectors["size"].as_u64() != Some(collection.dimension() as u64) {
            return Err(VectorError::Mismatch { what: "dimension" });
        }
        if vectors["distance"].as_str() != Some(distance(collection.metric())) {
            return Err(VectorError::Mismatch { what: "metric" });
        }
        Ok(())
    }

    async fn put(&self, collection: &Collection, records: &[Record]) -> Result<(), VectorError> {
        collection.check_records(records)?;
        for chunk in records.chunks(UPSERT_CHUNK) {
            let points: Vec<Value> = chunk
                .iter()
                .map(|record| {
                    let mut payload = record.metadata.clone();
                    payload.insert(ID_FIELD.to_owned(), Value::String(record.id.clone()));
                    json!({ "id": point_id(&record.id), "vector": record.vector, "payload": payload })
                })
                .collect();
            self.http
                .send::<Value>(
                    "upsert",
                    Some(collection.name()),
                    true,
                    Method::PUT,
                    &["collections", collection.name(), "points"],
                    &[("wait", "true")],
                    Body::Json(&json!({ "points": points })),
                )
                .await?;
        }
        Ok(())
    }

    async fn remove(&self, collection: &Collection, ids: &[String]) -> Result<(), VectorError> {
        collection.check_ids(ids)?;
        let points: Vec<String> = ids.iter().map(|id| point_id(id)).collect();
        self.http
            .send::<Value>(
                "delete",
                Some(collection.name()),
                true,
                Method::POST,
                &["collections", collection.name(), "points", "delete"],
                &[("wait", "true")],
                Body::Json(&json!({ "points": points })),
            )
            .await
            .map(drop)
    }

    async fn search(
        &self,
        collection: &Collection,
        query: &Query,
    ) -> Result<Vec<Match>, VectorError> {
        collection.check_query(query)?;
        let mut body = json!({
            "vector": query.vector,
            "limit": query.top_k,
            "with_payload": true,
            "with_vector": false,
        });
        if let Some(filter) = &query.filter {
            body["filter"] = translate(filter);
        }
        let response: Value = self
            .http
            .send(
                "query",
                Some(collection.name()),
                true,
                Method::POST,
                &["collections", collection.name(), "points", "search"],
                &[],
                Body::Json(&body),
            )
            .await?;
        let hits = response["result"].as_array().ok_or(VectorError::Decode)?;
        hits.iter().map(decode_hit).collect()
    }

    async fn total(&self, collection: &Collection) -> Result<u64, VectorError> {
        let response: Value = self
            .http
            .send(
                "count",
                Some(collection.name()),
                true,
                Method::POST,
                &["collections", collection.name(), "points", "count"],
                &[],
                Body::Json(&json!({ "exact": true })),
            )
            .await?;
        response["result"]["count"]
            .as_u64()
            .ok_or(VectorError::Decode)
    }
}

fn decode_hit(hit: &Value) -> Result<Match, VectorError> {
    let score = hit["score"].as_f64().ok_or(VectorError::Decode)? as f32;
    let mut metadata: Map<String, Value> = match &hit["payload"] {
        Value::Object(payload) => payload.clone(),
        Value::Null => Map::new(),
        _ => return Err(VectorError::Decode),
    };
    let id = match metadata.remove(ID_FIELD) {
        Some(Value::String(id)) => id,
        _ => match &hit["id"] {
            Value::String(id) => id.clone(),
            Value::Number(id) => id.to_string(),
            _ => return Err(VectorError::Decode),
        },
    };
    Ok(Match {
        id,
        score,
        metadata,
    })
}

/// Qdrant's name for a metric.
pub fn distance(metric: Metric) -> &'static str {
    match metric {
        Metric::Cosine => "Cosine",
        Metric::Dot => "Dot",
        Metric::Euclidean => "Euclid",
    }
}

/// The deterministic UUID used as the Qdrant point id of a record id: the
/// first 16 bytes of its SHA-256, formatted as a version-8 UUID.
pub fn point_id(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Translate a portable filter into a Qdrant filter object.
///
/// `Eq` on strings and booleans uses `match.value`; on numbers it becomes a
/// closed range, so integers and floats compare numerically whichever way
/// the payload stored them. `In` uses `match.any` when every value is a
/// string, and a `should` of equalities otherwise.
pub fn translate(filter: &Filter) -> Value {
    match condition(filter) {
        filter @ Value::Object(_) if is_filter(&filter) => filter,
        condition => json!({ "must": [condition] }),
    }
}

fn is_filter(value: &Value) -> bool {
    value.get("must").is_some() || value.get("should").is_some()
}

fn condition(filter: &Filter) -> Value {
    match filter {
        Filter::Eq(field, value) => equality(field, value),
        Filter::In(field, values) => {
            let strings: Option<Vec<&str>> = values
                .iter()
                .map(|v| match v {
                    Scalar::Str(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            match strings {
                Some(strings) => json!({ "key": field, "match": { "any": strings } }),
                None => json!({
                    "should": values.iter().map(|v| equality(field, v)).collect::<Vec<_>>()
                }),
            }
        }
        Filter::Range(field, bounds) => {
            let range: Map<String, Value> = bounds
                .pairs()
                .into_iter()
                .map(|(op, bound)| (op.to_owned(), json!(bound)))
                .collect();
            json!({ "key": field, "range": range })
        }
        Filter::And(filters) => {
            json!({ "must": filters.iter().map(condition).collect::<Vec<_>>() })
        }
        Filter::Or(filters) => {
            json!({ "should": filters.iter().map(condition).collect::<Vec<_>>() })
        }
    }
}

fn equality(field: &str, value: &Scalar) -> Value {
    match value {
        // Qdrant matches integers exactly only against integer payloads, so
        // a payload stored as 2024.0 would miss `match.value: 2024`. A closed
        // range compares numerically for both kinds.
        Scalar::Int(number) => {
            json!({ "key": field, "range": { "gte": number, "lte": number } })
        }
        Scalar::Float(number) => {
            json!({ "key": field, "range": { "gte": number, "lte": number } })
        }
        other => json!({ "key": field, "match": { "value": other.to_json() } }),
    }
}

impl Probe for QdrantStore {
    fn probe(&self) -> BoxFuture<'_, Result<(), VectorError>> {
        Box::pin(async move {
            self.http
                .send_raw(
                    "readyz",
                    None,
                    false,
                    Method::GET,
                    &["readyz"],
                    &[],
                    Body::Empty,
                )
                .await
                .map(drop)
        })
    }
}

impl VectorStore for QdrantStore {
    fn system(&self) -> &'static str {
        "qdrant"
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
    use fox_vectors::Bounds;

    #[test]
    fn point_ids_are_stable_version_8_uuids() {
        let id = point_id("doc-1");
        assert_eq!(id, point_id("doc-1"));
        assert_ne!(id, point_id("doc-2"));
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "8");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn filters_translate_to_qdrant_conditions() {
        assert_eq!(
            translate(&Filter::eq("lang", "es")),
            json!({ "must": [{ "key": "lang", "match": { "value": "es" } }] })
        );
        assert_eq!(
            translate(&Filter::eq("score", 0.5)),
            json!({ "must": [{ "key": "score", "range": { "gte": 0.5, "lte": 0.5 } }] })
        );
        assert_eq!(
            translate(&Filter::is_in("tag", ["a", "b"])),
            json!({ "must": [{ "key": "tag", "match": { "any": ["a", "b"] } }] })
        );
        assert_eq!(
            translate(&Filter::is_in("n", [1, 2])),
            json!({ "should": [
                { "key": "n", "range": { "gte": 1, "lte": 1 } },
                { "key": "n", "range": { "gte": 2, "lte": 2 } }
            ] })
        );
        assert_eq!(
            translate(&Filter::In(
                "x".into(),
                vec![Scalar::Bool(true), Scalar::Int(1)]
            )),
            json!({ "should": [
                { "key": "x", "match": { "value": true } },
                { "key": "x", "range": { "gte": 1, "lte": 1 } }
            ] })
        );
        assert_eq!(
            translate(&Filter::and([
                Filter::range(
                    "year",
                    Bounds {
                        gte: Some(2020.0),
                        lt: Some(2025.0),
                        ..Bounds::default()
                    }
                ),
                Filter::or([Filter::eq("a", true), Filter::eq("b", 3)]),
            ])),
            json!({ "must": [
                { "key": "year", "range": { "gte": 2020.0, "lt": 2025.0 } },
                { "should": [
                    { "key": "a", "match": { "value": true } },
                    { "key": "b", "range": { "gte": 3, "lte": 3 } }
                ] }
            ] })
        );
    }

    #[test]
    fn hits_restore_the_caller_id_and_strip_it_from_metadata() {
        let hit = json!({ "id": point_id("a"), "score": 0.9, "payload": { "_fox_id": "a", "lang": "es" } });
        let found = decode_hit(&hit).unwrap();
        assert_eq!(found.id, "a");
        assert_eq!(
            found.metadata,
            json!({ "lang": "es" }).as_object().unwrap().clone()
        );
        assert!(decode_hit(&json!({ "id": 1 })).is_err());
    }

    #[test]
    fn config_rejects_credentials_in_the_url_and_redacts_the_key() {
        let config = QdrantConfig::new("https://cloud.example:6333").api_key("s3cret");
        assert!(!format!("{config:?}").contains("s3cret"));
        assert!(config.validate().is_ok());
        assert!(
            QdrantConfig::new("https://user:pw@host")
                .validate()
                .is_err()
        );
        let mut tls = QdrantConfig::new("http://host:6333");
        tls.http.require_tls = true;
        assert!(tls.validate().is_err());
        assert!(QdrantConfig::new("ftp://host").validate().is_err());
    }
}
