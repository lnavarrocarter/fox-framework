//! The vector store contract and the in-memory implementation.

use crate::{Collection, Match, Query, Record, VectorError};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// A boxed, `Send` future, so [`VectorStore`] stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A store of vectors grouped in [`Collection`]s.
///
/// Every method validates its arguments against the collection before any
/// network call (see [`Collection::check_records`] and friends), so a
/// backend never receives a vector of the wrong dimension. Implementations
/// apply the Fox adapter contract: resilience policies (retries only for
/// idempotent operations — queries, counts, deletes and upserts keyed by id
/// all are), `tracing` spans without vectors or metadata, and typed
/// [`VectorError`]s.
pub trait VectorStore: Send + Sync {
    /// The OpenTelemetry `db.system` value (`qdrant`, `chroma`,
    /// `pinecone`, `postgresql` or `memory`).
    fn system(&self) -> &'static str;

    /// Create the collection when it does not exist; fail with
    /// [`VectorError::Mismatch`] when it exists with another dimension or
    /// metric (where the backend reports them). Idempotent.
    fn ensure_collection<'a>(
        &'a self,
        collection: &'a Collection,
    ) -> BoxFuture<'a, Result<(), VectorError>>;

    /// Insert or replace up to [`MAX_BATCH`](crate::MAX_BATCH) records.
    /// Idempotent: replaying the same batch leaves the same state.
    fn upsert<'a>(
        &'a self,
        collection: &'a Collection,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<(), VectorError>>;

    /// Remove up to [`MAX_DELETE`](crate::MAX_DELETE) records by id. Missing
    /// ids are ignored.
    fn delete<'a>(
        &'a self,
        collection: &'a Collection,
        ids: &'a [String],
    ) -> BoxFuture<'a, Result<(), VectorError>>;

    /// The `top_k` records closest to the query vector, closest first.
    fn query<'a>(
        &'a self,
        collection: &'a Collection,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Vec<Match>, VectorError>>;

    /// Number of records in the collection.
    fn count<'a>(&'a self, collection: &'a Collection) -> BoxFuture<'a, Result<u64, VectorError>>;

    /// Stop accepting operations; later calls fail with
    /// [`VectorError::Closed`]. Affects every clone of the store.
    fn close(&self);
}

#[derive(Default)]
struct Space {
    dimension: usize,
    metric: Option<crate::Metric>,
    records: HashMap<String, Record>,
}

impl Space {
    /// The stored space must have the collection's dimension and metric.
    fn matches(&self, collection: &Collection) -> Result<(), VectorError> {
        if self.dimension != collection.dimension() {
            return Err(VectorError::Mismatch { what: "dimension" });
        }
        if self.metric != Some(collection.metric()) {
            return Err(VectorError::Mismatch { what: "metric" });
        }
        Ok(())
    }
}

/// A process-local store for tests, development and small corpora. Exact
/// (brute-force) search; data is lost when the last clone is dropped.
#[derive(Clone, Default)]
pub struct MemoryStore {
    spaces: Arc<RwLock<HashMap<String, Space>>>,
    closed: Arc<AtomicBool>,
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryStore")
            .field("collections", &self.read().map(|s| s.len()).unwrap_or(0))
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, HashMap<String, Space>>, VectorError> {
        self.open()?;
        self.spaces
            .read()
            .map_err(|_| VectorError::unavailable("memory store lock poisoned"))
    }

    fn write(
        &self,
    ) -> Result<std::sync::RwLockWriteGuard<'_, HashMap<String, Space>>, VectorError> {
        self.open()?;
        self.spaces
            .write()
            .map_err(|_| VectorError::unavailable("memory store lock poisoned"))
    }

    fn open(&self) -> Result<(), VectorError> {
        if self.closed.load(Ordering::SeqCst) {
            Err(VectorError::Closed)
        } else {
            Ok(())
        }
    }

    fn ensure(&self, collection: &Collection) -> Result<(), VectorError> {
        let mut spaces = self.write()?;
        let space = spaces
            .entry(collection.name().to_owned())
            .or_insert_with(|| Space {
                dimension: collection.dimension(),
                metric: Some(collection.metric()),
                records: HashMap::new(),
            });
        space.matches(collection)
    }

    fn with_space<T>(
        &self,
        collection: &Collection,
        f: impl FnOnce(&mut Space) -> T,
    ) -> Result<T, VectorError> {
        let mut spaces = self.write()?;
        let space = spaces
            .get_mut(collection.name())
            .ok_or(VectorError::NotFound)?;
        space.matches(collection)?;
        Ok(f(space))
    }

    fn search(&self, collection: &Collection, query: &Query) -> Result<Vec<Match>, VectorError> {
        collection.check_query(query)?;
        let spaces = self.read()?;
        let space = spaces.get(collection.name()).ok_or(VectorError::NotFound)?;
        space.matches(collection)?;
        let metric = collection.metric();
        let mut matches: Vec<Match> = space
            .records
            .values()
            .filter(|record| {
                query
                    .filter
                    .as_ref()
                    .is_none_or(|filter| filter.matches(&record.metadata))
            })
            .map(|record| Match {
                id: record.id.clone(),
                score: metric.score(&query.vector, &record.vector),
                metadata: record.metadata.clone(),
            })
            .collect();
        matches.sort_by(|a, b| {
            metric
                .compare(a.score, b.score)
                .then_with(|| a.id.cmp(&b.id))
        });
        matches.truncate(query.top_k);
        Ok(matches)
    }
}

impl VectorStore for MemoryStore {
    fn system(&self) -> &'static str {
        "memory"
    }

    fn ensure_collection<'a>(
        &'a self,
        collection: &'a Collection,
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(async move { self.ensure(collection) })
    }

    fn upsert<'a>(
        &'a self,
        collection: &'a Collection,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(async move {
            collection.check_records(records)?;
            self.with_space(collection, |space| {
                for record in records {
                    space.records.insert(record.id.clone(), record.clone());
                }
            })
        })
    }

    fn delete<'a>(
        &'a self,
        collection: &'a Collection,
        ids: &'a [String],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(async move {
            collection.check_ids(ids)?;
            self.with_space(collection, |space| {
                for id in ids {
                    space.records.remove(id);
                }
            })
        })
    }

    fn query<'a>(
        &'a self,
        collection: &'a Collection,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Vec<Match>, VectorError>> {
        Box::pin(async move { self.search(collection, query) })
    }

    fn count<'a>(&'a self, collection: &'a Collection) -> BoxFuture<'a, Result<u64, VectorError>> {
        Box::pin(async move { self.with_space(collection, |space| space.records.len() as u64) })
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}
