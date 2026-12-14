# Vector stores: pgvector, Qdrant, Chroma and Pinecone

[Guide](index.md) | [Español](../es/vectors.md)

**Status:** available in the `fox-vectors`, `fox-qdrant`, `fox-chroma` and
`fox-pinecone` crates and the `pgvector` feature of `fox-sql`. Tracked in
[#112](https://github.com/lnavarrocarter/fox-framework/issues/112); it follows
the [adapter ADR](adapters.md).

Every backend implements one trait, `fox_vectors::VectorStore`, so an
application can start on the in-memory store and move to a server without
changing its retrieval code:

| Backend | Crate | `db.system` | Collection is | Tested against |
| --- | --- | --- | --- | --- |
| In memory (exact) | `fox-vectors` | `memory` | a map | unit tests |
| pgvector | `fox-sql`, feature `pgvector` | `postgresql` | a table | `pgvector/pgvector:0.8.0-pg16` (also checked on 0.7.4 and 1.0.0) |
| Qdrant | `fox-qdrant` | `qdrant` | a collection | `qdrant/qdrant` |
| Chroma (1.x, v2 API) | `fox-chroma` | `chroma` | a collection | `chromadb/chroma` |
| Pinecone | `fox-pinecone` | `pinecone` | a namespace of one index | HTTP doubles |

## Collections, records and queries

A `Collection` declares a name, a dimension and a `Metric` (`Cosine`, `Dot`
or `Euclidean`). Names are 3–63 bytes of `a-z`, `0-9`, `_` or `-`, so the
same name is valid as a table, a collection or a namespace.

```rust
use fox_vectors::{Collection, Filter, MemoryStore, Metric, Query, Record, VectorStore};

let store = MemoryStore::new();
let docs = Collection::new("docs", 3, Metric::Cosine)?;
store.ensure_collection(&docs).await?;
store
    .upsert(&docs, &[
        Record::new("a", vec![1.0, 0.0, 0.0]).with("lang", "es").with("year", 2024),
        Record::new("b", vec![0.0, 1.0, 0.0]).with("lang", "en").with("year", 2021),
    ])
    .await?;
let found = store
    .query(&docs, &Query::new(vec![0.9, 0.1, 0.0], 5).filter(Filter::and([
        Filter::eq("lang", "es"),
        Filter::between("year", Some(2022.0), None),
    ])))
    .await?;
```

The trait has five operations: `ensure_collection` (create or check),
`upsert`, `delete`, `query` and `count`, plus `close`. All of them are
idempotent — upserts are keyed by id — so every backend retries transient
failures (timeouts, connection errors, HTTP 429 and 5xx) under its retry
policy.

`Match::score` follows the metric, closest first: cosine similarity, dot
product (higher is closer) or Euclidean distance (lower is closer). Backends
convert their native distances so the same query gives comparable scores on
every store.

### Limits

Arguments are checked against the collection **before** any request, so a
backend never receives a vector of the wrong size:

| What | Limit |
| --- | --- |
| Dimension | 1–16000 (pgvector's HNSW index covers up to 2000) |
| Records per `upsert`, ids per `delete` | 1–1000 (Qdrant and Chroma send 256 per request, Pinecone 100 and under 2 MB) |
| `top_k` | 1–1000 |
| Record id | 1–256 bytes, no control characters |
| Metadata | booleans, finite numbers, strings or arrays of strings; at most 40 KiB; field names 1–64 bytes of letters, digits, `_`, `-`, `.`; the `_fox` prefix is reserved |
| Filter | at most 8 levels and 64 nodes; `In` with 1–256 values |

Vectors must be finite; cosine collections reject zero vectors. Chroma only
stores scalar metadata, so `fox-chroma` rejects arrays with
`VectorError::Invalid`.

### Portable filters

`Filter` has `Eq`, `In`, `Range` (`gt`, `gte`, `lt`, `lte`), `And` and `Or`.
Each backend translates it, with unit tests for every translation:

| Backend | Translation |
| --- | --- |
| pgvector | SQL over `jsonb`; field names and values are always bound parameters |
| Qdrant | `must` / `should` conditions with `match.value`, `match.any` and `range` |
| Chroma, Pinecone | `$eq`, `$in`, `$gt`/`$gte`/`$lt`/`$lte`, `$and`, `$or` |

A record without the field never matches. Numbers compare numerically
(`2024` equals `2024.0`) on every backend: Qdrant gets numeric equality as
a closed range, and integral range bounds are sent as JSON integers for
Chroma's typed indexes.

## Backends

### pgvector

```rust
use fox_sql::{PgDatabase, SqlConfig, pgvector::PgVectorStore};

let db = PgDatabase::connect(SqlConfig::new("postgres://app:secret@db/app")).await?;
let store = PgVectorStore::new(db).with_prefix("app_vectors_")?;
```

Each collection is a table `<prefix><name>` (`id text`, `embedding
vector(n)`, `metadata jsonb`) with an HNSW index for the metric. The metric
is stored in the table comment so a later `ensure_collection` with another
metric fails with `VectorError::Mismatch`. Every statement runs through
`Database::run_idempotent`, so the pool, timeouts, retries and `fox::db` spans
of [`fox-sql`](sql.md) apply. `ensure_collection` runs `CREATE EXTENSION IF
NOT EXISTS vector`; call `without_create_extension()` when a migration
installs it instead. `close()` stops vector operations; close the pool with
`store.database().close().await`.

`ensure_collection` runs its DDL in one transaction under a PostgreSQL
advisory lock, so concurrent calls from several processes do not race on
`CREATE ... IF NOT EXISTS`. Each query raises `hnsw.ef_search` to `top_k`
(an HNSW scan returns at most that many candidates) and, on pgvector 0.8 or
later, enables `hnsw.iterative_scan = strict_order` so filtered queries keep
scanning until `top_k` rows pass the filter. Before 0.8 a filtered query
uses the maximum `ef_search` (1000) and may still return fewer than `top_k`
rows on large tables with very selective filters.

pgvector lives in `fox-sql`, as the ADR decided, because it is PostgreSQL:
it reuses the pool, TLS, migrations and error mapping instead of opening a
second connection pool.

### Qdrant

```rust
use fox_qdrant::{QdrantConfig, QdrantStore};

let store = QdrantStore::new(QdrantConfig::new("http://127.0.0.1:6333"))?;
```

Qdrant point ids must be integers or UUIDs, so each record id becomes a
deterministic UUID (from its SHA-256) and the original id is kept in the
reserved `_fox_id` payload field. Set `api_key` for Qdrant Cloud.

### Chroma

```rust
use fox_chroma::{ChromaConfig, ChromaStore};

let store = ChromaStore::new(ChromaConfig::new("http://127.0.0.1:8000"))?;
```

Uses the v2 REST API of Chroma 1.x with `default_tenant` and
`default_database` unless configured; `token` is sent as `x-chroma-token`.
Collection ids are cached and looked up again if a collection is recreated.
Chroma merges metadata on upsert, so `fox-chroma` first reads the stored
metadata of the batch and sends `null` for fields the new record no longer
has: an upsert replaces the metadata, as on every other backend.

### Pinecone

```rust
use fox_pinecone::{PineconeConfig, PineconeStore};
use fox_vectors::Metric;

let config = PineconeConfig::new("https://docs-abc123.svc.aped-4627-b74a.pinecone.io", api_key, Metric::Cosine);
let store = PineconeStore::new(config)?;
```

One `PineconeStore` talks to one index through its host; each collection is
a namespace of that index. Pinecone does not report the metric on the data
plane, so the configuration declares it and collections with another metric
fail with `Mismatch`. `require_tls` is on by default. Serverless indexes are
eventually consistent: a query right after an upsert may not see it yet.

## Contract

| Requirement | How |
| --- | --- |
| Explicit configuration | `QdrantConfig`, `ChromaConfig`, `PineconeConfig` and `PgVectorStore` builders, each with `validate()`; nothing is read from the environment and HTTP proxies from the environment are ignored |
| Secrets | API keys and tokens are `Secret`s: redacted from `Debug`, sent as sensitive headers; URLs with credentials are rejected |
| TLS | rustls only; `require_tls` rejects `http://` URLs |
| Resilience | timeout per attempt, retries with backoff for transient failures, bulkhead (`HttpSettings`; pgvector uses the database's policy) |
| Responses | bodies above `max_response_bytes` (64 MiB by default, above the largest valid query response of about 41 MiB) fail with `VectorError::TooLarge` |
| Tracing | one `fox::vectors` span per operation (`db.vector`) with `db.system`, `db.operation.name`, `db.collection.name`, `server.address` and `error.type`; never vectors, metadata, ids or keys |
| Errors | `VectorError` with fixed messages: `Invalid`, `NotFound`, `Mismatch`, `Rejected`, `Unauthorized`, `Throttled`, `Timeout`, `Unavailable`, `Decode`, `TooLarge`, `Closed` |
| Health | `health_check()` on every store: Qdrant `/readyz`, Chroma heartbeat, Pinecone `describe_index_stats`, pgvector checks the extension |
| Close | `close()` makes later calls fail with `Closed`, on every clone |

## Embeddings and retrieval

`fox-vectors` defines a small `Embedder` trait (dimension and `embed` of up
to 256 texts) so stores do not depend on any model provider; providers from
[#110](https://github.com/lnavarrocarter/fox-framework/issues/110) can
implement it. `HashingEmbedder` is a deterministic, dependency-free embedder
for tests and demos — it has no semantic knowledge.

`Retriever` combines an embedder, a store and a collection: `add` embeds and
upserts documents (their text is kept in the `text` metadata field) and
`retrieve` returns the closest ones for a question, optionally filtered. The
`rag` example builds a prompt from the retrieved context:

```sh
cargo run -p fox-vectors --example rag -- "how do I retry failed requests?"
```

## Testing

`fox_vectors::conformance::run` is one behaviour suite for every store
(upsert, replace, count, ordering, each filter kind, integer/float
comparisons, metadata replacement, `top_k` above 40 and selective filters
over 120 records, delete, dimension mismatch). It runs against `MemoryStore` in unit tests and against real
servers in integration tests, which only run when enabled:

```sh
FOX_IT_PGVECTOR=1 FOX_IT_PGVECTOR_URL=postgres://postgres:fox@127.0.0.1:5432/fox cargo test -p fox-sql --all-features --test pgvector
FOX_IT_QDRANT=1 cargo test -p fox-qdrant --test integration
FOX_IT_CHROMA=1 cargo test -p fox-chroma --test integration
```

`FOX_IT_QDRANT_URL` and `FOX_IT_CHROMA_URL` override
`http://127.0.0.1:6333` and `http://127.0.0.1:8000`. CI runs them in the
`vectors` job with pinned service containers. Pinecone has no local server:
`fox-pinecone` is tested with HTTP doubles that check chunking, headers,
filters, retries and error mapping.
