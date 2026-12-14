# Document stores: MongoDB and DynamoDB

[Guide](index.md) | [Español](../es/documents.md)

**Available** in the `fox-mongo` and `fox-dynamodb` crates ([#109](https://github.com/lnavarrocarter/fox-framework/issues/109)).
Both follow the [adapter contract](adapters.md): explicit configuration,
[health checks](health.md), [resilience policies](resilience.md) and the
[telemetry conventions](telemetry.md).

## Shared model

Both crates expose a typed `Repository<T>` for any `T: Serialize + DeserializeOwned`.
Every record carries a string id and a version that starts at 1:

| Operation | Behaviour | Retried by Fox |
| --- | --- | --- |
| `get(id)` | `Ok(None)` when missing | Yes, on transient errors |
| `insert(id, &data)` | Version 1; `Conflict` if the id exists | No |
| `update(id, expected_version, &data)` | Replaces only if the stored version matches; `NotFound` or `Conflict` otherwise | No |
| `delete(id, None)` | Unconditional; returns whether something was removed | Yes |
| `delete(id, Some(version))` | Only if the version matches; `Conflict` on mismatch | No |
| `list`/`find` (MongoDB), `scan` (DynamoDB) | Bounded pages with an opaque `next` cursor | Yes |

Errors are a typed enum: `NotFound`, `Conflict`, `Throttled`, `Timeout`,
`Unavailable`, `Invalid`, `Serialization` and `Other`. Only `Throttled`,
`Timeout` and `Unavailable` are transient. Messages never include record data,
connection strings, credentials or request ids.

Limits are explicit and validated: ids (1 KiB for MongoDB, 2 KiB for
DynamoDB), page sizes (`default_page_size`, `max_page_size` up to 1000),
record size (`max_document_bytes` up to 16 MiB, `max_item_bytes` up to
400 KiB), and every timeout in `(0, 300s]`.

## MongoDB (`fox-mongo`)

```rust,ignore
use fox_mongo::{ConnectionString, MongoConfig, MongoStore, PageRequest, bson::doc};

let store = MongoStore::connect(MongoConfig::new(
    ConnectionString::new("mongodb://127.0.0.1:27017"),
    "app",
)).await?;
let posts = store.repository::<Post>("posts")?;
let page = posts.find(doc! { "data.published": true }, PageRequest::default()).await?;
let app = app.health_check(store.health_check())?;
```

- Documents are stored as `{ _id, version, data }`; filters address
  application fields as `data.<field>` and must not constrain `_id`, which
  pagination owns. Pages are ordered by `_id`.
- The connection string is wrapped in `ConnectionString` and redacted in
  `Debug`. TLS uses `rustls` only; `mongodb+srv://` resolves DNS at connect.
- The driver's read retries are off so Fox policies are the only retry layer
  for reads. Driver retryable writes stay on: the server deduplicates them.
- The health check runs `ping`. `close()` shuts the shared pool down for every
  clone, repository and health check: later calls fail with `Unavailable`
  and the check fails.

## DynamoDB (`fox-dynamodb`)

```rust,ignore
use fox_dynamodb::{DynamoConfig, DynamoStore, StaticCredentials};

let store = DynamoStore::new(DynamoConfig::new("eu-west-1", Some(StaticCredentials {
    access_key_id, secret_access_key, session_token: None,
})))?;
let posts = store.repository::<Post>("posts")?;
let app = app.health_check(posts.health_check())?;
```

- Tables need a string partition key named `key_attribute` (`id` by default)
  and no sort key. Items are `{ id: S, version: N, data: M }`, converted with
  `serde_dynamo`.
- `DynamoStore::new` uses only the credentials, region and optional endpoint
  in the configuration. The opt-in `default-chain` feature adds
  `DynamoStore::from_default_chain`, which reads the AWS default provider
  chain (environment, shared profiles, container and instance metadata;
  SSO profiles are not compiled in).
- The SDK's own retries are disabled; Fox policies retry idempotent calls.
  Reads are strongly consistent by default (`consistent_reads`).
- Scans are unordered and a page can be empty while `next` is still set:
  keep reading until `next` is `None`.
- The health check runs `DescribeTable` and requires the table to be `ACTIVE`.
  Rename it with `named()` when registering several tables.
- A `TransactionConflictException` (contention with a concurrent transaction)
  is reported as `Throttled`, so idempotent calls retry it; only a failed
  condition becomes `Conflict` or `NotFound`.
- `close()` applies to every clone, repository and health check: new calls
  fail with `Unavailable` and the check fails. The SDK has no background
  tasks to stop.
- Footprint: about 160 crates with default features (the core alone is
  about 84), all TLS through `rustls`; no OpenSSL or native-tls.

## Telemetry

Each call runs in a `db.operation` client span with `otel.name` set to
`<operation> <collection>`, `db.system` (`mongodb` or `dynamodb`),
`db.collection.name`, `db.operation.name` and `db.namespace` (MongoDB
database) or `cloud.region` (DynamoDB). Failures other than `NotFound` and
`Conflict` set `error.type` and `otel.status_code = ERROR`. Record contents,
ids and filters are never recorded.

## Testing

Unit tests need no network. Integration tests run against real services only
when enabled:

| Variable | Default |
| --- | --- |
| `FOX_IT_MONGO=1`, `FOX_MONGO_URI` | `mongodb://127.0.0.1:27017` |
| `FOX_IT_DYNAMODB=1`, `FOX_DYNAMODB_ENDPOINT` | `http://localhost:8000` (DynamoDB Local) |

CI runs them in the `documents` job with `mongo:7` and
`amazon/dynamodb-local` service containers.
