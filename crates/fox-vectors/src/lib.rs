//! Vector stores for Fox applications.
//!
//! `fox-vectors` defines the backend-neutral contract — [`VectorStore`],
//! [`Collection`] (name, dimension and [`Metric`]), [`Record`], [`Query`],
//! [`Match`] and a small portable [`Filter`] language (`Eq`, `In`, `Range`,
//! `And`, `Or`) — plus an exact [`MemoryStore`] for tests and development,
//! an [`Embedder`] trait and a [`Retriever`] that embeds documents and
//! retrieves the closest ones (the retrieval half of RAG).
//!
//! Backends live in their own crates and follow the Fox
//! [adapter contract]: `fox-sql` (feature `pgvector`), `fox-qdrant`,
//! `fox-chroma` and `fox-pinecone`. The `http` feature holds their shared
//! REST plumbing.
//!
//! Every argument is validated against the collection before any backend is
//! called: vector length and finiteness, batch sizes (≤ 1000), `top_k`
//! (≤ 1000), metadata (booleans, numbers, strings or arrays of strings,
//! ≤ 40 KiB) and filters (≤ 8 levels, ≤ 64 nodes). Errors never contain
//! vectors, metadata, ids, URLs or credentials.
//!
//! ```
//! use fox_vectors::{Collection, Filter, MemoryStore, Metric, Query, Record, VectorStore};
//!
//! # tokio_test();
//! # fn tokio_test() { let rt = tokio::runtime::Runtime::new().unwrap(); rt.block_on(async {
//! let store = MemoryStore::new();
//! let docs = Collection::new("docs", 3, Metric::Cosine)?;
//! store.ensure_collection(&docs).await?;
//! store
//!     .upsert(&docs, &[
//!         Record::new("a", vec![1.0, 0.0, 0.0]).with("lang", "es"),
//!         Record::new("b", vec![0.0, 1.0, 0.0]).with("lang", "en"),
//!     ])
//!     .await?;
//! let found = store
//!     .query(&docs, &Query::new(vec![0.9, 0.1, 0.0], 1).filter(Filter::eq("lang", "es")))
//!     .await?;
//! assert_eq!(found[0].id, "a");
//! # Ok::<_, fox_vectors::VectorError>(()) }).unwrap(); }
//! ```
//!
//! [adapter contract]: https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/adapters.md

pub mod conformance;
mod embed;
mod error;
mod health;
#[cfg(feature = "http")]
pub mod http;
mod model;
mod store;

pub use embed::{
    Document, Embedder, HashingEmbedder, MAX_EMBED_BATCH, Retrieved, Retriever, TEXT_FIELD,
};
pub use error::{BoxError, VectorError};
pub use health::{Probe, StoreHealth};
pub use model::{
    Bounds, Collection, Filter, MAX_BATCH, MAX_DELETE, MAX_DIMENSION, MAX_FILTER_DEPTH,
    MAX_FILTER_NODES, MAX_ID_BYTES, MAX_IN_VALUES, MAX_METADATA_BYTES, MAX_TOP_K, Match, Metric,
    Query, RESERVED_PREFIX, Record, Scalar, check_field, check_id, check_metadata,
};
pub use store::{BoxFuture, MemoryStore, VectorStore};
