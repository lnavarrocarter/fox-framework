# fox-mongo

Typed MongoDB document repositories for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, following the [adapter contract](../../docs/en/adapters.md).

- Explicit [`MongoConfig`] with bounded pool, timeouts and page sizes; nothing
  is read from the environment. The connection string is redacted in `Debug`.
- [`Repository`] stores `{ _id, version, data }` documents: get, insert,
  optimistic-concurrency update and delete, and id-ordered pagination.
- Every call runs under Fox [`resilience`](fox_framework::resilience)
  policies: a per-attempt timeout, and retries only for idempotent operations
  (reads and unconditional deletes) on transient errors.
- Spans named `db.operation` with `db.system = "mongodb"`, the collection and
  operation names; never document contents.
- [`MongoStore::health_check`] runs `ping` for `/readyz`.

```no_run
use fox_mongo::{ConnectionString, MongoConfig, MongoStore, PageRequest};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
struct Post { title: String }

# async fn run() -> Result<(), fox_mongo::Error> {
let store = MongoStore::connect(MongoConfig::new(
    ConnectionString::new("mongodb://localhost:27017"),
    "app",
)).await?;
let posts = store.repository::<Post>("posts")?;
let created = posts.insert("hello", &Post { title: "Hello".into() }).await?;
let updated = posts.update("hello", created.version, &Post { title: "Hi".into() }).await?;
let page = posts.list(PageRequest::default()).await?;
# let _ = (updated, page);
store.close().await;
# Ok(()) }
```

See the [document stores guide](../../docs/en/documents.md).
