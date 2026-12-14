# fox-qdrant

[Qdrant](https://qdrant.tech) for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, over its REST API: a `fox_vectors::VectorStore` with explicit
configuration (API key redacted from `Debug`, nothing read from the
environment), rustls, core resilience policies, `fox::vectors` spans without
vectors or payloads and a `/readyz` readiness check.

Record ids become deterministic UUIDs; the original id is kept in the
reserved `_fox_id` payload field.

```rust
use fox_qdrant::{QdrantConfig, QdrantStore};
use fox_vectors::{Collection, Metric, VectorStore};

let store = QdrantStore::new(QdrantConfig::new("http://127.0.0.1:6333"))?;
store.ensure_collection(&Collection::new("docs", 384, Metric::Cosine)?).await?;
```

See the guide: [English](../../docs/en/vectors.md) · [Español](../../docs/es/vectors.md).

Integration tests run against a real server only with `FOX_IT_QDRANT=1`
(`FOX_IT_QDRANT_URL` defaults to `http://127.0.0.1:6333`).
