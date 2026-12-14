# fox-pinecone

[Pinecone](https://www.pinecone.io) for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, over its REST data plane: a `fox_vectors::VectorStore` for one
index, where each collection is a namespace. The API key is required,
redacted from `Debug` and never read from the environment; TLS (rustls) is
required by default. Core resilience policies, chunked upserts (at most 100
vectors and under 2 MB per request), `fox::vectors` spans without vectors or metadata and a
`describe_index_stats` readiness check.

```rust
use fox_pinecone::{PineconeConfig, PineconeStore};
use fox_vectors::Metric;

let config = PineconeConfig::new("https://docs-abc123.svc.aped-4627-b74a.pinecone.io", api_key, Metric::Cosine);
let store = PineconeStore::new(config)?;
```

See the guide: [English](../../docs/en/vectors.md) · [Español](../../docs/es/vectors.md).

Pinecone has no local server; the tests use HTTP doubles on 127.0.0.1.
