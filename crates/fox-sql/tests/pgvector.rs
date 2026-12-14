//! pgvector integration tests. They need PostgreSQL with the `vector`
//! extension available (e.g. `pgvector/pgvector:pg16`) and only run with
//! `FOX_IT_PGVECTOR=1` and `FOX_IT_PGVECTOR_URL=postgres://…`. Tables are
//! prefixed `fox_it_<pid>_`.
#![cfg(feature = "pgvector")]

use fox_framework::health::HealthCheck;
use fox_sql::{PgDatabase, SqlConfig, pgvector::PgVectorStore};
use fox_vectors::{Collection, Metric, Query, Record, VectorError, VectorStore, conformance};

async fn store() -> Option<PgVectorStore> {
    if std::env::var("FOX_IT_PGVECTOR").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_PGVECTOR=1 and FOX_IT_PGVECTOR_URL to run");
        return None;
    }
    let url = std::env::var("FOX_IT_PGVECTOR_URL").expect("FOX_IT_PGVECTOR_URL");
    let db = PgDatabase::connect(SqlConfig::new(url)).await.unwrap();
    Some(
        PgVectorStore::new(db)
            .with_prefix(format!("fox_it_{}_", std::process::id()))
            .unwrap(),
    )
}

#[tokio::test]
async fn pgvector_passes_the_conformance_suite() {
    let Some(store) = store().await else { return };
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
