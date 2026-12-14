//! pgvector integration tests. They need PostgreSQL with the `vector`
//! extension available (e.g. `pgvector/pgvector:pg16`) and only run with
//! `FOX_IT_PGVECTOR=1` and `FOX_IT_PGVECTOR_URL=postgres://…`. Tables are
//! prefixed `fox_it_<pid>_<test>_`.
#![cfg(feature = "pgvector")]

use fox_framework::health::HealthCheck;
use fox_sql::{PgDatabase, SqlConfig, pgvector::PgVectorStore};
use fox_vectors::{Collection, Metric, Query, Record, VectorError, VectorStore, conformance};

fn url() -> Option<String> {
    if std::env::var("FOX_IT_PGVECTOR").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_PGVECTOR=1 and FOX_IT_PGVECTOR_URL to run");
        return None;
    }
    Some(std::env::var("FOX_IT_PGVECTOR_URL").expect("FOX_IT_PGVECTOR_URL"))
}

async fn store_at(url: &str, test: &str) -> PgVectorStore {
    let db = PgDatabase::connect(SqlConfig::new(url)).await.unwrap();
    PgVectorStore::new(db)
        .with_prefix(format!("fox_it_{}_{test}_", std::process::id()))
        .unwrap()
}

#[tokio::test]
async fn pgvector_passes_the_conformance_suite() {
    let Some(url) = url() else { return };
    let store = store_at(&url, "conf").await;
    conformance::run(&store, "conf").await.unwrap();
    assert!(store.health_check().check().await.is_ok());

    // A collection re-declared with another metric is a mismatch.
    let dot = Collection::new("conf-cosine", 3, Metric::Dot).unwrap();
    assert!(matches!(
        store.ensure_collection(&dot).await,
        Err(VectorError::Mismatch { what: "metric" })
    ));

    // Duplicate ids in one batch keep the last record.
    let docs = Collection::new("conf-euclidean", 3, Metric::Euclidean).unwrap();
    store
        .upsert(
            &docs,
            &[
                Record::new("d", vec![1.0, 1.0, 1.0]).with("v", 1),
                Record::new("d", vec![2.0, 2.0, 2.0]).with("v", 2),
            ],
        )
        .await
        .unwrap();
    let found = store
        .query(&docs, &Query::new(vec![2.0, 2.0, 2.0], 1))
        .await
        .unwrap();
    assert_eq!(found[0].id, "d");
    assert_eq!(found[0].metadata["v"], 2);
    assert!(found[0].score.abs() < 1e-6);

    store.close();
    assert!(matches!(store.count(&docs).await, Err(VectorError::Closed)));
    store.database().close().await;
}

/// With sequential scans disabled every query goes through the HNSW index,
/// whose scan stops at `hnsw.ef_search` candidates (40 by default): large
/// `top_k` and selective filters must still return every match.
#[tokio::test]
async fn queries_through_the_hnsw_index_return_every_match() {
    let Some(url) = url() else { return };
    let separator = if url.contains('?') { '&' } else { '?' };
    let forced = format!("{url}{separator}options=-c%20enable_seqscan%3Doff");
    let store = store_at(&forced, "idx").await;
    conformance::run(&store, "idx").await.unwrap();
    store.database().close().await;
}

#[tokio::test]
async fn concurrent_ensure_collection_calls_all_succeed() {
    let Some(url) = url() else { return };
    let store = store_at(&url, "race").await;
    let docs = Collection::new("race", 3, Metric::Cosine).unwrap();
    let results = futures_join(&store, &docs).await;
    for result in results {
        result.unwrap();
    }
    assert_eq!(store.count(&docs).await.unwrap(), 0);
    store.database().close().await;
}

async fn futures_join(store: &PgVectorStore, docs: &Collection) -> [Result<(), VectorError>; 4] {
    let (a, b, c, d) = tokio::join!(
        store.ensure_collection(docs),
        store.ensure_collection(docs),
        store.ensure_collection(docs),
        store.ensure_collection(docs),
    );
    [a, b, c, d]
}
