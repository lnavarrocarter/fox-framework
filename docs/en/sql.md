# SQL databases: PostgreSQL and MySQL/MariaDB

[Guide](index.md) | [Español](../es/sql.md)

**Status:** available in the `fox-sql` crate. H9-A, tracked in
[#107](https://github.com/lnavarrocarter/fox-framework/issues/107). It follows
the [adapter ADR](adapters.md).

`fox-sql` wraps [`sqlx`](https://docs.rs/sqlx) with the common adapter
contract: explicit, bounded configuration, the core
[resilience](resilience.md) policies on every call, [telemetry](telemetry.md)
spans, a [readiness check](health.md) and typed errors that never carry the
connection URL.

## Drivers and features

| Feature | Driver | Notes |
| --- | --- | --- |
| `postgres` (default) | `fox_sql::sqlx::Postgres` | PostgreSQL 12+ |
| `mysql` | `fox_sql::sqlx::MySql` | MySQL 8 and MariaDB 10.6+ |

Enable at least one; with no driver the crate refuses to compile. For
MySQL/MariaDB only, use `default-features = false, features = ["mysql"]`.

TLS uses `rustls` only. `sqlx`'s RSA support is not enabled (its `rsa`
dependency has an open advisory), so MySQL 8 accounts using
`caching_sha2_password` must connect over TLS (`?ssl-mode=required`).

Queries use `sqlx`'s runtime API: `sqlx::query`, `query_as` with
`#[derive(sqlx::FromRow)]` and `query_scalar`. Compile-time checked macros and
their `DATABASE_URL` are not required. Use the re-exported `fox_sql::sqlx`
instead of a separate dependency, so versions always match.

## Configuration

`SqlConfig::new(url)` sets the defaults below; `validate()` (also run on
connect) checks every bound. Nothing is read from the environment: load the
URL from your own secret source.

| Field | Default | Bounds |
| --- | --- | --- |
| URL | required | non-empty, at most 4096 bytes; private, `Debug` prints `<redacted>` |
| `max_connections` | 10 | 1–1000 |
| `min_connections` | 0 | at most `max_connections` |
| `acquire_timeout` | 5 s | greater than zero, at most 5 min |
| `query_timeout` | 30 s | client deadline per attempt, at most one day |
| `statement_timeout` | none | server deadline, at least 1 ms, at most one day |
| `idle_timeout` | 10 min | at most one day |
| `max_lifetime` | 30 min | at most one day |
| `health_check_name` | driver name | core health-check naming rules |

`statement_timeout` is set on every new connection: `statement_timeout` on
PostgreSQL (in the startup packet), `max_execution_time` on MySQL (SELECT
statements only) and `max_statement_time` on MariaDB.

## Connecting and querying

```rust
use fox_sql::{Database, SqlConfig, SqlError, sqlx, sqlx::Postgres};

#[derive(sqlx::FromRow)]
struct User { id: i64, email: String }

let db = Database::<Postgres>::connect(SqlConfig::new(url)).await?;

let user: Option<User> = db
    .run_idempotent("find_user", |pool| async move {
        sqlx::query_as("SELECT id, email FROM users WHERE id = $1")
            .bind(7_i64)
            .fetch_optional(&pool)
            .await
    })
    .await?;

let id: i64 = db
    .run("insert_user", |pool| async move {
        sqlx::query_scalar("INSERT INTO users (email) VALUES ($1) RETURNING id")
            .bind("ana@example.com")
            .fetch_one(&pool)
            .await
    })
    .await?;
```

- `Database::connect` opens the pool and checks one connection;
  `Database::connect_lazy` builds it without connecting, so the application can
  start and report itself unready while the database is down.
- The first argument of every call is a static operation name. It becomes the
  span's `db.operation.name` and must not contain SQL or values.
- `db.pool()` exposes the `sqlx` pool for APIs this crate does not wrap; calls
  made directly on it bypass policies and spans.

## Resilience

Every call runs under a `fox_framework::resilience::Resilience` policy named
after the driver:

- **`run`** makes one attempt bounded by `query_timeout`. It never retries:
  a write that timed out may still have been applied.
- **`run_idempotent`** retries timeouts and transient errors (`Timeout`,
  `Contention`, `Unavailable`) with the default retry policy: three attempts,
  jittered exponential backoff from 100 ms. Not-found, conflicts and other
  errors are returned at once.
- **`transaction`**, `migrate` and `ping` make one attempt.

Replace the defaults with `db.with_resilience(policy)`, for example to add a
circuit breaker or a bulkhead shared by every clone of the handle.

## Transactions

```rust
db.transaction("transfer", |tx| {
    Box::pin(async move {
        sqlx::query("UPDATE accounts SET balance = balance - 10 WHERE id = 1")
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE accounts SET balance = balance + 10 WHERE id = 2")
            .execute(&mut **tx)
            .await?;
        Ok::<_, SqlError>(())
    })
})
.await?;
```

The body commits when it returns `Ok` and rolls back when it returns `Err`, when
the attempt times out or when the future is dropped. The error type is yours,
as long as it implements `From<SqlError>`; errors returned by the body do not
count against a circuit breaker. Transactions are never retried
automatically: on `SqlError::Contention` (serialization failure or deadlock)
call `transaction` again if the work is safe to repeat.

## Migrations

Migrations never run on their own. Call one of:

- `db.migrate_dir("migrations")` reads `<version>_<description>.sql` files at
  runtime (the layout `sqlx migrate add` creates).
- `db.migrate(&MIGRATOR)` runs a `sqlx::migrate::Migrator`, for example one
  embedded with `sqlx::migrate!` (enable `sqlx`'s `macros` feature in your
  crate for that).

Applied versions are recorded in `_sqlx_migrations`. Run migrations from a
single process (a release step or one replica): on MariaDB `sqlx`'s migration
lock does not serialize concurrent first runs.

## Errors

`SqlError` never contains the connection URL: driver configuration errors
become `SqlError::Invalid` with a fixed message.

| Variant | When | `is_transient()` |
| --- | --- | --- |
| `NotFound` | `fetch_one` found no row | no |
| `Conflict { constraint }` | unique or primary-key violation; the constraint name on PostgreSQL | no |
| `Timeout` | pool acquire timeout, `query_timeout` or the server's statement timeout | yes |
| `Contention { code }` | serialization failure, deadlock, lock wait timeout | yes |
| `Unavailable { reason, .. }` | network or TLS failure, server shutting down, too many connections, closed pool, open circuit, full bulkhead | yes |
| `Invalid { field, reason }` | configuration or argument rejected | no |
| `Migration(_)` | a migration failed | no |
| `Other(_)` | any other database or decoding error | no |

`kind()` returns a stable, low-cardinality name for metrics.

## Health and shutdown

```rust
let app = FoxFactory::create(ServerConfig::default())?
    .health_check(db.health_check())?
    .health_endpoints(HealthConfig::default())?;
// … serve_until(shutdown) …
db.close().await;
```

The check runs `SELECT 1` with its own timeout (2 s by default;
`.with_timeout(…)`); `.optional()` reports failures as `degraded` instead of
unready. Only the check name reaches the readiness response; the error is
logged. Call `close()` after the server's graceful shutdown to close every
connection.

## Telemetry

Each call runs inside a span with target `fox::db` (`fox_sql::TARGET`):

| Field | Value |
| --- | --- |
| Span name | `db.operation`; `otel.name` is the operation name |
| `otel.kind` | `client` |
| `db.system` | `postgresql` or `mysql` |
| `db.operation.name` | the static operation name |
| `error.type` | `SqlError::kind()` on failure; `rolled_back` when a transaction body returned `Err` |
| `otel.status_code` | `ERROR` on failure, except `not_found` |

No SQL text, bound value, URL, host or user is recorded. Retries and breaker
transitions appear as the core `fox.resilience.*` events inside the span.

## Testing

Unit and offline tests run everywhere. Integration tests need a real server
and only run when enabled:

```sh
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-sql --all-features --test postgres
FOX_IT_MYSQL=1 FOX_IT_MYSQL_URL=mysql://root:fox@127.0.0.1:3306/fox \
  cargo test -p fox-sql --all-features --test mysql
```

CI runs them in the `sql` job against PostgreSQL 16, MariaDB 11 and MySQL 8.4
(over TLS) service containers.

## Not included yet

- The `auth` feature still stores identities in SQLite; running it on
  PostgreSQL is a follow-up.
- No query builder or ORM: `sqlx` queries are the interface.
- No per-route connection metrics; pool size is visible through `Debug` and
  `db.pool()`.
