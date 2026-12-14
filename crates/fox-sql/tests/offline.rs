//! Tests that need no database server: configuration errors, an unreachable
//! server, retries, health checks and span conventions.
#![cfg(feature = "postgres")]

use fox_framework::{
    health::HealthCheck,
    resilience::{BreakerState, CircuitBreaker, CircuitBreakerConfig, Resilience, TripCondition},
};
use fox_sql::{Database, SqlConfig, SqlError, TARGET, sqlx, sqlx::Postgres};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tracing::{
    Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{Layer, layer::Context, prelude::*, registry::LookupSpan};

/// A URL with a password for a local port nothing listens on.
fn unreachable() -> SqlConfig {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut config = SqlConfig::new(format!("postgres://app:hunter2@127.0.0.1:{port}/app"));
    config.acquire_timeout = Duration::from_millis(300);
    config
}

fn assert_no_secret(error: &SqlError) {
    let mut text = format!("{error} {error:?}");
    let mut source = std::error::Error::source(error);
    while let Some(next) = source {
        text.push_str(&next.to_string());
        source = next.source();
    }
    assert!(!text.contains("hunter2"), "{text}");
}

#[tokio::test]
async fn invalid_urls_are_rejected_without_echoing_them() {
    let error = Database::<Postgres>::connect_lazy(SqlConfig::new(
        "postgres://app:hunter2@db:not-a-port/app",
    ))
    .unwrap_err();
    assert!(
        matches!(error, SqlError::Invalid { field: "url", .. }),
        "{error:?}"
    );
    assert_no_secret(&error);

    let mut config = SqlConfig::new("postgres://app:hunter2@db/app");
    config.max_connections = 0;
    let error = Database::<Postgres>::connect(config).await.unwrap_err();
    assert!(matches!(
        error,
        SqlError::Invalid {
            field: "max_connections",
            ..
        }
    ));
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable_and_unready() {
    let db = Database::<Postgres>::connect_lazy(unreachable()).unwrap();
    let error = db.ping().await.unwrap_err();
    assert!(error.is_transient(), "{error:?}");
    assert!(
        matches!(error, SqlError::Unavailable { .. } | SqlError::Timeout),
        "{error:?}"
    );
    assert_no_secret(&error);
    assert!(!format!("{db:?}").contains("hunter2"));

    let check = db
        .health_check()
        .optional()
        .with_timeout(Duration::from_secs(3));
    assert_eq!(check.name(), "postgresql");
    assert!(!check.required());
    let error = check.check().await.unwrap_err();
    assert!(!error.to_string().contains("hunter2"));

    let eager = Database::<Postgres>::connect(unreachable())
        .await
        .unwrap_err();
    assert!(eager.is_transient(), "{eager:?}");
    assert_no_secret(&eager);
}

#[tokio::test]
async fn only_idempotent_operations_retry_transient_failures() {
    let db = Database::<Postgres>::connect_lazy(unreachable()).unwrap();
    let calls = Arc::new(AtomicU32::new(0));

    let counter = calls.clone();
    let once = db
        .run("write", move |pool| {
            counter.fetch_add(1, Ordering::SeqCst);
            async move { sqlx::query("SELECT 1").execute(&pool).await.map(drop) }
        })
        .await;
    assert!(once.unwrap_err().is_transient());
    assert_eq!(calls.swap(0, Ordering::SeqCst), 1);

    let counter = calls.clone();
    let retried = db
        .run_idempotent("read", move |pool| {
            counter.fetch_add(1, Ordering::SeqCst);
            async move { sqlx::query("SELECT 1").execute(&pool).await.map(drop) }
        })
        .await;
    assert!(retried.unwrap_err().is_transient());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "default policy: three attempts"
    );
}

#[tokio::test]
async fn non_transient_failures_are_not_retried() {
    let db = Database::<Postgres>::connect_lazy(unreachable()).unwrap();
    let calls = AtomicU32::new(0);
    let result: Result<(), SqlError> = db
        .run_idempotent("missing", |_pool| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(sqlx::Error::RowNotFound) }
        })
        .await;
    assert!(matches!(result, Err(SqlError::NotFound)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn only_infrastructure_failures_open_the_circuit_breaker() {
    let breaker = CircuitBreaker::new(
        "postgresql",
        CircuitBreakerConfig {
            trip: TripCondition::ConsecutiveFailures(2),
            ..CircuitBreakerConfig::default()
        },
    )
    .unwrap();
    let db = Database::<Postgres>::connect_lazy(unreachable())
        .unwrap()
        .with_resilience(Resilience::new("postgresql").circuit_breaker(breaker.clone()));

    // Errors about the request say nothing about the database's health.
    for _ in 0..5 {
        let missing: Result<(), SqlError> = db
            .run("find_user", |_pool| async { Err(sqlx::Error::RowNotFound) })
            .await;
        assert!(matches!(missing, Err(SqlError::NotFound)), "{missing:?}");
        let idempotent: Result<(), SqlError> = db
            .run_idempotent("find_user", |_pool| async { Err(sqlx::Error::RowNotFound) })
            .await;
        assert!(matches!(idempotent, Err(SqlError::NotFound)));
        let rolled_back: Result<(), SqlError> = db
            .transaction("noop", |_tx| Box::pin(async { Err(SqlError::NotFound) }))
            .await;
        assert!(rolled_back.is_err());
    }
    assert_eq!(breaker.snapshot().state, BreakerState::Closed);
    assert_eq!(breaker.snapshot().window_failures, 0);

    // An unreachable server does.
    for _ in 0..2 {
        assert!(db.ping().await.unwrap_err().is_transient());
    }
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
}

#[tokio::test]
async fn the_query_timeout_bounds_each_attempt() {
    let mut config = unreachable();
    config.query_timeout = Duration::from_millis(50);
    let db = Database::<Postgres>::connect_lazy(config).unwrap();
    let result: Result<(), SqlError> = db
        .run("slow", |_pool| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(SqlError::Timeout)), "{result:?}");
}

/// Collects the fields of `fox::db` spans.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Spans {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if attrs.metadata().target() != TARGET {
            return;
        }
        let mut fields = BTreeMap::new();
        fields.insert("name".to_owned(), attrs.metadata().name().to_owned());
        attrs.record(&mut Fields(&mut fields));
        let span = ctx.span(id).unwrap();
        // Take the index and push under one lock: spans from tests on other
        // threads would otherwise shift it and send later fields to the
        // wrong entry.
        let index = {
            let mut all = self.0.lock().unwrap();
            all.push(fields);
            all.len() - 1
        };
        span.extensions_mut().insert(index);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let span = ctx.span(id).unwrap();
        if let Some(index) = span.extensions().get::<usize>() {
            values.record(&mut Fields(&mut self.0.lock().unwrap()[*index]));
        }
    }
}

#[tokio::test]
async fn spans_follow_the_conventions_without_sql_or_secrets() {
    // Global, not `set_default`: a thread-local subscriber races with tests
    // running the same callsites on other threads (the callsite interest is
    // cached process-wide), which drops spans at random. Spans of other tests
    // are filtered out by their operation name below.
    let spans = Spans::default();
    tracing_subscriber::registry()
        .with(spans.clone())
        .try_init()
        .unwrap();
    let db = Database::<Postgres>::connect_lazy(unreachable()).unwrap();
    let _ = db
        .run("insert_user", |pool| async move {
            sqlx::query("INSERT INTO users (email) VALUES ($1)")
                .bind("ana@example.com")
                .execute(&pool)
                .await
        })
        .await;

    let spans: Vec<_> = spans
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|span| span.get("db.operation.name").map(String::as_str) == Some("insert_user"))
        .cloned()
        .collect();
    assert_eq!(spans.len(), 1);
    let span = &spans[0];
    assert_eq!(span["name"], "db.operation");
    assert_eq!(span["otel.name"], "insert_user");
    assert_eq!(span["otel.kind"], "client");
    assert_eq!(span["db.system"], "postgresql");
    assert_eq!(span["db.operation.name"], "insert_user");
    assert_eq!(span["otel.status_code"], "ERROR");
    assert!(matches!(
        span["error.type"].as_str(),
        "unavailable" | "timeout"
    ));
    let all = format!("{span:?}");
    assert!(!all.contains("INSERT"), "{all}");
    assert!(!all.contains("ana@example.com"), "{all}");
    assert!(!all.contains("hunter2"), "{all}");
}
