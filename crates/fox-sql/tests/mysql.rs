//! MySQL and MariaDB integration tests. They need a real server and only run
//! with `FOX_IT_MYSQL=1` and `FOX_IT_MYSQL_URL=mysql://…`; otherwise each test
//! returns immediately. MySQL 8 with `caching_sha2_password` needs TLS
//! (`?ssl-mode=required`), because this crate does not enable `sqlx`'s RSA
//! support. Tables are prefixed `fox_sql_` and rows use unique values.
#![cfg(feature = "mysql")]

use fox_framework::health::HealthCheck;
use fox_sql::{Database, SqlConfig, SqlError, sqlx, sqlx::MySql};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIGRATIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/migrations/mysql");

fn config() -> Option<SqlConfig> {
    if std::env::var("FOX_IT_MYSQL").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_MYSQL=1 and FOX_IT_MYSQL_URL to run");
        return None;
    }
    let url = std::env::var("FOX_IT_MYSQL_URL").expect("FOX_IT_MYSQL_URL");
    Some(SqlConfig::new(url))
}

/// `sqlx`'s migration lock does not serialize concurrent first runs on
/// MariaDB, so the tests in this binary migrate one at a time (see the
/// "Migrations" section of the guide).
static MIGRATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn database(config: SqlConfig) -> Database<MySql> {
    let db = Database::<MySql>::connect(config).await.unwrap();
    let _serial = MIGRATE.lock().await;
    db.migrate_dir(MIGRATIONS).await.unwrap();
    db
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}@example.com")
}

#[derive(Debug, sqlx::FromRow)]
struct User {
    id: i64,
    email: String,
}

async fn insert(db: &Database<MySql>, email: &str) -> Result<i64, SqlError> {
    let email = email.to_owned();
    db.run("insert_user", move |pool| {
        let email = email.clone();
        async move {
            sqlx::query("INSERT INTO fox_sql_users (email) VALUES (?)")
                .bind(email)
                .execute(&pool)
                .await
                .map(|done| done.last_insert_id() as i64)
        }
    })
    .await
}

async fn count(db: &Database<MySql>, email: String) -> i64 {
    db.run_idempotent("count_users", move |pool| {
        let email = email.clone();
        async move {
            sqlx::query_scalar("SELECT COUNT(*) FROM fox_sql_users WHERE email = ?")
                .bind(email)
                .fetch_one(&pool)
                .await
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn migrations_are_explicit_and_idempotent() {
    let Some(config) = config() else { return };
    let db = database(config).await;
    db.migrate_dir(MIGRATIONS).await.unwrap();
    let applied: i64 = db
        .run_idempotent("count_migrations", |pool| async move {
            sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version BETWEEN 20261214000001 AND 20261214000002")
                .fetch_one(&pool)
                .await
        })
        .await
        .unwrap();
    assert_eq!(applied, 2);
}

#[tokio::test]
async fn typed_queries_round_trip_and_map_missing_rows() {
    let Some(config) = config() else { return };
    let db = database(config).await;
    let email = unique("round-trip");
    let id = insert(&db, &email).await.unwrap();

    let user: User = db
        .run_idempotent("find_user", |pool| async move {
            sqlx::query_as("SELECT id, email FROM fox_sql_users WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
        })
        .await
        .unwrap();
    assert_eq!((user.id, user.email.as_str()), (id, email.as_str()));

    let missing = db
        .run_idempotent("find_user", |pool| async move {
            sqlx::query_as::<_, User>("SELECT id, email FROM fox_sql_users WHERE id = ?")
                .bind(-1_i64)
                .fetch_one(&pool)
                .await
        })
        .await;
    assert!(matches!(missing, Err(SqlError::NotFound)), "{missing:?}");
}

#[tokio::test]
async fn unique_violations_are_conflicts() {
    let Some(config) = config() else { return };
    let db = database(config).await;
    let email = unique("conflict");
    insert(&db, &email).await.unwrap();
    let result = insert(&db, &email).await;
    assert!(
        matches!(result, Err(SqlError::Conflict { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn transactions_commit_on_ok_and_roll_back_on_err() {
    let Some(config) = config() else { return };
    let db = database(config).await;
    let committed = unique("tx-commit");
    let rolled_back = unique("tx-rollback");

    let email = committed.clone();
    db.transaction("create_one", move |tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO fox_sql_users (email) VALUES (?)")
                .bind(&email)
                .execute(&mut **tx)
                .await?;
            Ok::<_, SqlError>(())
        })
    })
    .await
    .unwrap();

    let email = rolled_back.clone();
    let result: Result<(), SqlError> = db
        .transaction("create_then_fail", move |tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO fox_sql_users (email) VALUES (?)")
                    .bind(&email)
                    .execute(&mut **tx)
                    .await?;
                sqlx::query("INSERT INTO fox_sql_users (email) VALUES (?)")
                    .bind(&email)
                    .execute(&mut **tx)
                    .await?;
                Ok(())
            })
        })
        .await;
    assert!(
        matches!(result, Err(SqlError::Conflict { .. })),
        "{result:?}"
    );

    assert_eq!(count(&db, committed).await, 1);
    assert_eq!(count(&db, rolled_back).await, 0);
}

#[tokio::test]
async fn statement_timeout_is_enforced_by_the_server() {
    let Some(mut config) = config() else { return };
    config.statement_timeout = Some(Duration::from_millis(100));
    let db = database(config).await;
    // A long-running SELECT: MySQL applies max_execution_time to SELECTs,
    // MariaDB applies max_statement_time to every statement.
    let result = db
        .run("slow_select", |pool| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM information_schema.columns a \
                 CROSS JOIN information_schema.columns b \
                 CROSS JOIN information_schema.columns c",
            )
            .fetch_one(&pool)
            .await
        })
        .await;
    assert!(matches!(result, Err(SqlError::Timeout)), "{result:?}");
}

#[tokio::test]
async fn an_exhausted_pool_times_out() {
    let Some(mut config) = config() else { return };
    config.max_connections = 1;
    config.acquire_timeout = Duration::from_millis(200);
    let db = database(config).await;
    let held = db.pool().acquire().await.unwrap();
    let result = db.ping().await;
    assert!(matches!(result, Err(SqlError::Timeout)), "{result:?}");
    drop(held);
    db.ping().await.unwrap();
}

#[tokio::test]
async fn health_check_reflects_the_pool() {
    let Some(config) = config() else { return };
    let db = database(config).await;
    let check = db.health_check();
    assert_eq!(check.name(), "mysql");
    check.check().await.unwrap();

    db.close().await;
    assert!(check.check().await.is_err());
    let result = db.ping().await;
    assert!(
        matches!(result, Err(SqlError::Unavailable { .. })),
        "{result:?}"
    );
}
