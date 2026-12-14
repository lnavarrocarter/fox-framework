# fox-dynamodb

Typed Amazon DynamoDB repositories for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, following the [adapter contract](../../docs/en/adapters.md).

- Explicit [`DynamoConfig`]: region, optional endpoint (DynamoDB Local) and
  static credentials, redacted in `Debug`. [`DynamoStore::new`] never reads
  environment variables, profiles or instance metadata. The opt-in
  `default-chain` feature adds [`DynamoStore::from_default_chain`] for the AWS
  default provider chain.
- TLS through `rustls` only; the SDK's own retries are disabled so that Fox
  [`resilience`](fox_framework::resilience) policies are the single retry
  layer, and only idempotent operations (reads, scans, unconditional deletes)
  are retried on transient errors.
- [`Repository`] stores `{ <key>: S, version: N, data: M }` items: get,
  insert, optimistic-concurrency update and delete, and bounded scans.
- Spans named `db.operation` with `db.system = "dynamodb"`, the table and
  operation names; never item contents.
- [`Repository::health_check`] runs `DescribeTable` for `/readyz`.

```no_run
use fox_dynamodb::{DynamoConfig, DynamoStore, PageRequest, StaticCredentials};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
struct Post { title: String }

# async fn run() -> Result<(), fox_dynamodb::Error> {
let mut config = DynamoConfig::new("eu-west-1", Some(StaticCredentials {
    access_key_id: "AKID…".into(),
    secret_access_key: "…".into(),
    session_token: None,
}));
config.endpoint = Some("http://localhost:8000".into());
let store = DynamoStore::new(config)?;
let posts = store.repository::<Post>("posts")?;
let created = posts.insert("hello", &Post { title: "Hello".into() }).await?;
posts.update("hello", created.version, &Post { title: "Hi".into() }).await?;
let page = posts.scan(PageRequest::default()).await?;
# let _ = page;
# Ok(()) }
```

See the [document stores guide](../../docs/en/documents.md).
