# fox-vectors

Vector stores for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications:

- the backend-neutral `VectorStore` trait: `ensure_collection`, `upsert`,
  `delete`, `query` and `count`, with a dimension and metric (cosine, dot,
  Euclidean) per `Collection`;
- a portable `Filter` (`Eq`, `In`, `Range`, `And`, `Or`) translated by every
  backend;
- bounded batches and typed `VectorError`s without vectors, metadata or keys;
- an exact `MemoryStore`, an `Embedder` trait, a deterministic
  `HashingEmbedder` and a `Retriever` for RAG;
- a `conformance` suite every backend runs, and (feature `http`) the shared
  REST plumbing of the HTTP backends.

Backends: `fox-sql` (feature `pgvector`), `fox-qdrant`, `fox-chroma`,
`fox-pinecone`.

```rust
use fox_vectors::{Collection, MemoryStore, Metric, Query, Record, VectorStore};

let store = MemoryStore::new();
let docs = Collection::new("docs", 3, Metric::Cosine)?;
store.ensure_collection(&docs).await?;
store.upsert(&docs, &[Record::new("a", vec![1.0, 0.0, 0.0])]).await?;
let found = store.query(&docs, &Query::new(vec![1.0, 0.0, 0.0], 5)).await?;
```

Try the RAG example: `cargo run -p fox-vectors --example rag`.

See the guide: [English](../../docs/en/vectors.md) · [Español](../../docs/es/vectors.md).
