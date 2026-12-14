# fox-chroma

[Chroma](https://www.trychroma.com) for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, over the v2 REST API of Chroma 1.x: a
`fox_vectors::VectorStore` with explicit configuration (token redacted from
`Debug`, nothing read from the environment), rustls, core resilience
policies, `fox::vectors` spans without vectors or metadata and a heartbeat
readiness check.

Chroma stores scalar metadata only; arrays are rejected before any request.

```rust
use fox_chroma::{ChromaConfig, ChromaStore};
use fox_vectors::{Collection, Metric, VectorStore};

let store = ChromaStore::new(ChromaConfig::new("http://127.0.0.1:8000"))?;
store.ensure_collection(&Collection::new("docs", 384, Metric::Cosine)?).await?;
```

See the guide: [English](../../docs/en/vectors.md) · [Español](../../docs/es/vectors.md).

Integration tests run against a real server only with `FOX_IT_CHROMA=1`
(`FOX_IT_CHROMA_URL` defaults to `http://127.0.0.1:8000`).
