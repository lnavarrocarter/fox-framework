//! Chroma for Fox applications, over Chroma's v2 REST API (Chroma 1.x).
//!
//! [`ChromaStore`] implements [`VectorStore`] with the Fox adapter contract:
//! explicit [`ChromaConfig`] (the token is redacted from `Debug` and never
//! read from the environment), the core resilience policies, `fox::vectors`
//! spans with `db.system = "chroma"` and the collection name (never vectors
//! or metadata), and a readiness check on `/api/v2/heartbeat`.
//!
//! Chroma stores only scalar metadata (booleans, numbers, strings): arrays
//! are rejected with [`VectorError::Invalid`] before any request. Chroma
//! reports distances; they are converted to the portable
//! [`Match::score`]: cosine similarity, dot product or Euclidean distance.
//!
//! ```no_run
//! use fox_chroma::{ChromaConfig, ChromaStore};
//! use fox_vectors::{Collection, Metric, Query, Record, VectorStore};
//!
//! # async fn demo() -> Result<(), fox_vectors::VectorError> {
//! let store = ChromaStore::new(ChromaConfig::new("http://127.0.0.1:8000"))?;
//! let docs = Collection::new("docs", 3, Metric::Cosine)?;
//! store.ensure_collection(&docs).await?;
//! store.upsert(&docs, &[Record::new("a", vec![1.0, 0.0, 0.0])]).await?;
//! let found = store.query(&docs, &Query::new(vec![1.0, 0.0, 0.0], 5)).await?;
//! # let _ = found; Ok(()) }
//! ```

use fox_vectors::{
    BoxFuture, Collection, Match, Metric, Probe, Query, Record, StoreHealth, VectorError,
    VectorStore,
    http::{Body, HttpBackend, HttpSettings, Method, Secret, parse_base_url},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
};

/// Records sent per upsert request.
pub const UPSERT_CHUNK: usize = 256;

/// Explicit client configuration.
#[derive(Clone)]
pub struct ChromaConfig {
    /// Base URL of the server, e.g. `http://127.0.0.1:8000`. Must not carry
    /// credentials.
    pub url: String,
    /// Tenant, 1–63 bytes of ASCII letters, digits, `_` or `-`.
    pub tenant: String,
    /// Database, 1–63 bytes of ASCII letters, digits, `_` or `-`.
    pub database: String,
    /// Sent as the `x-chroma-token` header when not empty. Redacted from
    /// `Debug`.
    pub token: Secret,
    /// Timeouts, retries, bulkhead and response limit.
    pub http: HttpSettings,
}

impl ChromaConfig {
    /// Defaults (`default_tenant`, `default_database`) for everything but the
    /// URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            tenant: "default_tenant".to_owned(),
            database: "default_database".to_owned(),
            token: Secret::default(),
            http: HttpSettings::default(),
        }
    }

    /// Set the auth token.
    pub fn token(mut self, token: impl Into<Secret>) -> Self {
        self.token = token.into();
        self
    }

    /// Check the URL, tenant, database and transport settings.
    pub fn validate(&self) -> Result<(), VectorError> {
        parse_base_url(&self.url, self.http.require_tls)?;
        for (field, value) in [("tenant", &self.tenant), ("database", &self.database)] {
            let valid = (1..=63).contains(&value.len())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if !valid {
                return Err(VectorError::invalid(
                    field,
                    "must be 1-63 bytes of letters, digits, '_' or '-'",
                ));
            }
        }
        self.http.validate()
    }
}

impl fmt::Debug for ChromaConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChromaConfig")
            .field("url", &self.url)
            .field("tenant", &self.tenant)
            .field("database", &self.database)
            .field("token", &self.token)
            .field("http", &self.http)
            .finish()
    }
}

/// A Chroma client. Cheap to clone; clones share connections, the
/// collection-id cache and lifecycle.
#[derive(Clone)]
pub struct ChromaStore {
    http: HttpBackend,
    tenant: String,
    database: String,
    ids: Arc<Mutex<HashMap<String, String>>>,
    timeout: std::time::Duration,
}

impl fmt::Debug for ChromaStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChromaStore")
            .field("http", &self.http)
            .field("tenant", &self.tenant)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

impl ChromaStore {
    /// Validate `config` and build the client. No request is sent.
    pub fn new(config: ChromaConfig) -> Result<Self, VectorError> {
        config.validate()?;
        let base = parse_base_url(&config.url, config.http.require_tls)?;
        Ok(Self {
            http: HttpBackend::new(
                "chroma",
                base,
                &[("x-chroma-token", &config.token)],
                &config.http,
            )?,
            tenant: config.tenant,
            database: config.database,
            ids: Arc::default(),
            timeout: config.http.request_timeout,
        })
    }

    /// A readiness check on `GET /api/v2/heartbeat`, named `chroma`.
    pub fn health_check(&self) -> StoreHealth<ChromaStore> {
        StoreHealth::new(self.clone(), "chroma", self.timeout)
    }

    fn collections_path<'a>(&'a self, rest: &[&'a str]) -> Vec<&'a str> {
        let mut path = vec![
            "api",
            "v2",
            "tenants",
            self.tenant.as_str(),
            "databases",
            self.database.as_str(),
            "collections",
        ];
        path.extend_from_slice(rest);
        path
    }

    async fn ensure(&self, collection: &Collection) -> Result<(), VectorError> {
        let body = json!({
            "name": collection.name(),
            "configuration": { "hnsw": { "space": space(collection.metric()) } },
            "get_or_create": true,
        });
        let info: Value = self
            .http
            .send(
                "create_collection",
                Some(collection.name()),
                true,
                Method::POST,
                &self.collections_path(&[]),
                &[],
                Body::Json(&body),
            )
            .await?;
        self.remember(collection, &info)
    }

    /// Check a collection description and cache its id.
    fn remember(&self, collection: &Collection, info: &Value) -> Result<(), VectorError> {
        let reported = info["configuration_json"]["hnsw"]["space"]
            .as_str()
            .or_else(|| info["metadata"]["hnsw:space"].as_str())
            .unwrap_or("l2");
        if reported != space(collection.metric()) {
            return Err(VectorError::Mismatch { what: "metric" });
        }
        if let Some(dimension) = info["dimension"].as_u64()
            && dimension != collection.dimension() as u64
        {
            return Err(VectorError::Mismatch { what: "dimension" });
        }
        let id = info["id"].as_str().ok_or(VectorError::Decode)?;
        if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Err(VectorError::Decode);
        }
        self.cache()
            .insert(collection.name().to_owned(), id.to_owned());
        Ok(())
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn collection_id(&self, collection: &Collection) -> Result<String, VectorError> {
        if let Some(id) = self.cache().get(collection.name()) {
            return Ok(id.clone());
        }
        let info: Value = self
            .http
            .send(
                "get_collection",
                Some(collection.name()),
                true,
                Method::GET,
                &self.collections_path(&[collection.name()]),
                &[],
                Body::Empty,
            )
            .await?;
        self.remember(collection, &info)?;
        self.cache()
            .get(collection.name())
            .cloned()
            .ok_or(VectorError::Decode)
    }

    /// Send an operation on a collection by id. When the cached id is stale
    /// (the collection was recreated), look it up again once.
    async fn on_collection(
        &self,
        operation: &'static str,
        collection: &Collection,
        method: Method,
        action: &str,
        body: Body<'_>,
    ) -> Result<Value, VectorError> {
        for attempt in 0..2 {
            let id = self.collection_id(collection).await?;
            let result = self
                .http
                .send::<Value>(
                    operation,
                    Some(collection.name()),
                    true,
                    method.clone(),
                    &self.collections_path(&[id.as_str(), action]),
                    &[],
                    body,
                )
                .await;
            match result {
                Err(VectorError::NotFound) if attempt == 0 => {
                    self.cache().remove(collection.name());
                }
                other => return other,
            }
        }
        Err(VectorError::NotFound)
    }

    async fn put(&self, collection: &Collection, records: &[Record]) -> Result<(), VectorError> {
        collection.check_records(records)?;
        check_scalar_metadata(records)?;
        for chunk in records.chunks(UPSERT_CHUNK) {
            // Chroma merges metadata on upsert; read what is stored so fields
            // the new record no longer has can be removed (set to null).
            let ids: Vec<&str> = chunk.iter().map(|r| r.id.as_str()).collect();
            let stored = self
                .on_collection(
                    "get",
                    collection,
                    Method::POST,
                    "get",
                    Body::Json(&json!({ "ids": ids, "include": ["metadatas"] })),
                )
                .await?;
            let body = upsert_body(chunk, &stored_metadata(&stored)?);
            self.on_collection(
                "upsert",
                collection,
                Method::POST,
                "upsert",
                Body::Json(&body),
            )
            .await?;
        }
        Ok(())
    }

    async fn remove(&self, collection: &Collection, ids: &[String]) -> Result<(), VectorError> {
        collection.check_ids(ids)?;
        let body = json!({ "ids": ids });
        self.on_collection(
            "delete",
            collection,
            Method::POST,
            "delete",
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
        collection.check_query(query)?;
        let mut body = json!({
            "query_embeddings": [query.vector],
            "n_results": query.top_k,
            "include": ["metadatas", "distances"],
        });
        if let Some(filter) = &query.filter {
            body["where"] = filter.to_operator_json();
        }
        let response = self
            .on_collection(
                "query",
                collection,
                Method::POST,
                "query",
                Body::Json(&body),
            )
            .await?;
        decode_query(&response, collection.metric())
    }

    async fn total(&self, collection: &Collection) -> Result<u64, VectorError> {
        let response = self
            .on_collection("count", collection, Method::GET, "count", Body::Empty)
            .await?;
        response.as_u64().ok_or(VectorError::Decode)
    }
}

/// Stored metadata by id, from a `get` response.
fn stored_metadata(response: &Value) -> Result<HashMap<String, Map<String, Value>>, VectorError> {
    let ids = response["ids"].as_array().ok_or(VectorError::Decode)?;
    let metadatas = response["metadatas"].as_array();
    let mut stored = HashMap::new();
    for (index, id) in ids.iter().enumerate() {
        let id = id.as_str().ok_or(VectorError::Decode)?;
        if let Some(Value::Object(metadata)) = metadatas.and_then(|m| m.get(index)) {
            stored.insert(id.to_owned(), metadata.clone());
        }
    }
    Ok(stored)
}

/// The upsert body: each record's metadata, plus `null` for every stored
/// field it no longer has, so the upsert replaces instead of merging.
fn upsert_body(records: &[Record], stored: &HashMap<String, Map<String, Value>>) -> Value {
    let metadatas: Vec<Value> = records
        .iter()
        .map(|record| {
            let mut metadata = record.metadata.clone();
            if let Some(old) = stored.get(&record.id) {
                for field in old.keys() {
                    if !metadata.contains_key(field) {
                        metadata.insert(field.clone(), Value::Null);
                    }
                }
            }
            if metadata.is_empty() {
                Value::Null
            } else {
                Value::Object(metadata)
            }
        })
        .collect();
    json!({
        "ids": records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        "embeddings": records.iter().map(|r| &r.vector).collect::<Vec<_>>(),
        "metadatas": metadatas,
    })
}

fn check_scalar_metadata(records: &[Record]) -> Result<(), VectorError> {
    let scalar = records
        .iter()
        .flat_map(|r| r.metadata.values())
        .all(|v| !v.is_array());
    if scalar {
        Ok(())
    } else {
        Err(VectorError::invalid(
            "metadata",
            "Chroma stores only booleans, numbers and strings, not arrays",
        ))
    }
}

/// Chroma's name for a metric.
pub fn space(metric: Metric) -> &'static str {
    match metric {
        Metric::Cosine => "cosine",
        Metric::Dot => "ip",
        Metric::Euclidean => "l2",
    }
}

/// Convert a Chroma distance into the portable score: cosine distance is
/// `1 - similarity`, `ip` distance is `1 - dot` and `l2` is the squared
/// Euclidean distance.
pub fn score(metric: Metric, distance: f64) -> f32 {
    match metric {
        Metric::Cosine | Metric::Dot => (1.0 - distance) as f32,
        Metric::Euclidean => distance.max(0.0).sqrt() as f32,
    }
}

fn decode_query(response: &Value, metric: Metric) -> Result<Vec<Match>, VectorError> {
    let ids = response["ids"][0].as_array().ok_or(VectorError::Decode)?;
    let distances = response["distances"][0]
        .as_array()
        .ok_or(VectorError::Decode)?;
    let metadatas = response["metadatas"][0].as_array();
    if distances.len() != ids.len() || metadatas.is_some_and(|m| m.len() != ids.len()) {
        return Err(VectorError::Decode);
    }
    ids.iter()
        .enumerate()
        .map(|(index, id)| {
            let id = id.as_str().ok_or(VectorError::Decode)?.to_owned();
            let distance = distances[index].as_f64().ok_or(VectorError::Decode)?;
            let metadata = match metadatas.map(|m| &m[index]) {
                Some(Value::Object(metadata)) => metadata.clone(),
                Some(Value::Null) | None => Map::new(),
                Some(_) => return Err(VectorError::Decode),
            };
            Ok(Match {
                id,
                score: score(metric, distance),
                metadata,
            })
        })
        .collect()
}

impl Probe for ChromaStore {
    fn probe(&self) -> BoxFuture<'_, Result<(), VectorError>> {
        Box::pin(async move {
            self.http
                .send::<Value>(
                    "heartbeat",
                    None,
                    false,
                    Method::GET,
                    &["api", "v2", "heartbeat"],
                    &[],
                    Body::Empty,
                )
                .await
                .map(drop)
        })
    }
}

impl VectorStore for ChromaStore {
    fn system(&self) -> &'static str {
        "chroma"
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
    use fox_vectors::{Bounds, Filter};

    #[test]
    fn filters_translate_to_chroma_where_clauses() {
        assert_eq!(
            Filter::eq("lang", "es").to_operator_json(),
            json!({ "lang": { "$eq": "es" } })
        );
        assert_eq!(
            Filter::and([Filter::eq("a", 1)]).to_operator_json(),
            json!({ "a": { "$eq": 1 } })
        );
        assert_eq!(
            Filter::range(
                "n",
                Bounds {
                    gte: Some(1.0),
                    lt: Some(3.0),
                    ..Bounds::default()
                }
            )
            .to_operator_json(),
            json!({ "$and": [{ "n": { "$gte": 1 } }, { "n": { "$lt": 3 } }] })
        );
        assert_eq!(
            Filter::or([Filter::is_in("t", ["x", "y"]), Filter::eq("b", true)]).to_operator_json(),
            json!({ "$or": [{ "t": { "$in": ["x", "y"] } }, { "b": { "$eq": true } }] })
        );
    }

    #[test]
    fn distances_become_portable_scores() {
        assert!((score(Metric::Cosine, 0.25) - 0.75).abs() < 1e-6);
        assert!((score(Metric::Dot, 0.5) - 0.5).abs() < 1e-6);
        assert!((score(Metric::Euclidean, 4.0) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn query_responses_decode_in_order() {
        let response = json!({
            "ids": [["a", "b"]],
            "distances": [[0.1, 0.4]],
            "metadatas": [[{ "lang": "es" }, null]],
        });
        let found = decode_query(&response, Metric::Cosine).unwrap();
        assert_eq!(found[0].id, "a");
        assert!((found[0].score - 0.9).abs() < 1e-6);
        assert!(found[1].metadata.is_empty());
        assert!(
            decode_query(
                &json!({ "ids": [["a"]], "distances": [[]] }),
                Metric::Cosine
            )
            .is_err()
        );
    }

    #[test]
    fn upserts_remove_fields_the_new_metadata_no_longer_has() {
        let stored = stored_metadata(&json!({
            "ids": ["a", "b"],
            "metadatas": [{ "lang": "es", "draft": true }, null],
        }))
        .unwrap();
        let records = [
            Record::new("a", vec![1.0]).with("lang", "en"),
            Record::new("b", vec![1.0]),
            Record::new("c", vec![1.0]).with("n", 1),
        ];
        assert_eq!(
            upsert_body(&records, &stored)["metadatas"],
            json!([{ "lang": "en", "draft": null }, null, { "n": 1 }])
        );
        assert!(stored_metadata(&json!({})).is_err());
    }

    #[test]
    fn arrays_in_metadata_are_rejected_before_any_request() {
        let records = [Record::new("a", vec![1.0]).with("tags", json!(["x"]))];
        assert!(matches!(
            check_scalar_metadata(&records),
            Err(VectorError::Invalid {
                field: "metadata",
                ..
            })
        ));
    }

    #[test]
    fn config_validates_names_and_redacts_the_token() {
        let config = ChromaConfig::new("http://127.0.0.1:8000").token("s3cret");
        assert!(!format!("{config:?}").contains("s3cret"));
        assert!(config.validate().is_ok());
        let mut bad = ChromaConfig::new("http://127.0.0.1:8000");
        bad.tenant = "a/b".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn collection_descriptions_are_checked() {
        let store = ChromaStore::new(ChromaConfig::new("http://127.0.0.1:8000")).unwrap();
        let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
        let info = |space: &str, dimension: Value| {
            json!({ "id": "9a3ef024-6d78-496d-ace7-cd3177ec7007",
                    "configuration_json": { "hnsw": { "space": space } }, "dimension": dimension })
        };
        assert!(store.remember(&docs, &info("cosine", Value::Null)).is_ok());
        assert!(matches!(
            store.remember(&docs, &info("l2", Value::Null)),
            Err(VectorError::Mismatch { what: "metric" })
        ));
        assert!(matches!(
            store.remember(&docs, &info("cosine", json!(3))),
            Err(VectorError::Mismatch { what: "dimension" })
        ));
        let mut bad_id = info("cosine", json!(2));
        bad_id["id"] = json!("../../x");
        assert!(matches!(
            store.remember(&docs, &bad_id),
            Err(VectorError::Decode)
        ));
    }
}
