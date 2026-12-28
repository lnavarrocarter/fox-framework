# fox-sql

PostgreSQL and MySQL/MariaDB for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications, on [`sqlx`](https://docs.rs/sqlx): pooling, transactions,
explicit migrations, the core resilience policies, `fox::db` tracing spans, a
readiness check and typed errors that never carry the connection URL.

```rust,no_run
use fox_framework::{FoxFactory, ServerConfig, health::HealthConfig};
use fox_sql::{Database, SqlConfig, sqlx, sqlx::Postgres};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let db = Database::<Postgres>::connect(SqlConfig::new("postgres://app:secret@db/app")).await?;
db.migrate_dir("migrations").await?;

let count: i64 = db
    .run_idempotent("count_users", |pool| async move {
        sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&pool).await
    })
    .await?;

let app = FoxFactory::create(ServerConfig::default())?
    .health_check(db.health_check())?
    .health_endpoints(HealthConfig::default())?;
# let _ = (count, app);
# Ok(()) }
```

Features: `postgres` (default) and `mysql` (MySQL 8 and MariaDB). Enable at
least one. `pgvector` adds `fox_sql::pgvector::PgVectorStore`, a
`fox_vectors::VectorStore` over the same pool: see the
[vector stores guide](../../docs/en/vectors.md). `plugin` adds
`fox_sql::plugin::SqlPlugin`, which opens the pool in a Fox plugin's `start`
and closes it on shutdown, and `plugin::migrate`, which migrates before
serving.

Guide: [English](../../docs/en/sql.md) · [Español](../../docs/es/sql.md).
