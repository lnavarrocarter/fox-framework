//! Runs only with `FOX_IT_CHROMA=1`; `FOX_IT_CHROMA_URL` overrides
//! `http://127.0.0.1:8000`. Collections are prefixed `fox-it-<pid>`.

use fox_chroma::{ChromaConfig, ChromaStore};
use fox_framework::health::HealthCheck;
use fox_vectors::{Collection, Metric, Record, VectorError, VectorStore, conformance};
use serde_json::json;

fn store() -> Option<ChromaStore> {
    if std::env::var("FOX_IT_CHROMA").as_deref() != Ok("1") {
        eprintln!("skipped: set FOX_IT_CHROMA=1 to run");
        return None;
    }
    let url = std::env::var("FOX_IT_CHROMA_URL").unwrap_or_else(|_| "http://127.0.0.1:8000".into());
    Some(ChromaStore::new(ChromaConfig::new(url)).expect("valid config"))
}

#[tokio::test]
async fn chroma_passes_the_conformance_suite() {
    let Some(store) = store() else { return };
    let prefix = format!("fox-it-{}", std::process::id());
    conformance::run(&store, &prefix).await.unwrap();
    assert!(store.health_check().check().await.is_ok());

    let collection = Collection::new(format!("{prefix}-cosine"), 3, Metric::Cosine).unwrap();
    let arrays = [Record::new("x", vec![1.0, 0.0, 0.0]).with("tags", json!(["a"]))];
    assert!(matches!(
        store.upsert(&collection, &arrays).await,
        Err(VectorError::Invalid { .. })
    ));

    store.close();
    assert!(store.health_check().check().await.is_err());
    assert!(matches!(
        store.count(&collection).await,
        Err(VectorError::Closed)
    ));
}
