//! Runs only with `FOX_IT_QDRANT=1`; `FOX_IT_QDRANT_URL` overrides
//! `http://127.0.0.1:6333`. Collections are prefixed `fox-it-<pid>`.

use fox_framework::health::HealthCheck;
use fox_qdrant::{QdrantConfig, QdrantStore};
use fox_vectors::{Collection, Metric, VectorError, VectorStore, conformance};

fn store() -> Option<QdrantStore> {
    if std::env::var("FOX_IT_QDRANT").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_QDRANT=1 to run");
        return None;
    }
    let url = std::env::var("FOX_IT_QDRANT_URL").unwrap_or_else(|_| "http://127.0.0.1:6333".into());
    Some(QdrantStore::new(QdrantConfig::new(url)).expect("valid config"))
}

#[tokio::test]
async fn qdrant_passes_the_conformance_suite() {
    let Some(store) = store() else { return };
    let prefix = format!("fox-it-{}", std::process::id());
    conformance::run(&store, &prefix).await.unwrap();
    assert!(store.health_check().check().await.is_ok());
    store.close();
    assert!(store.health_check().check().await.is_err());
    let collection = Collection::new("closed", 3, Metric::Cosine).unwrap();
    assert!(matches!(
        store.count(&collection).await,
        Err(VectorError::Closed)
    ));
}
