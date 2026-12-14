//! A behaviour suite every [`VectorStore`] must pass.
//!
//! Backend crates call [`run`] from their integration tests against a real
//! server; this crate runs it against [`MemoryStore`](crate::MemoryStore).
//! It needs a store with read-your-writes consistency (Pinecone serverless
//! is eventually consistent and is tested with HTTP doubles instead).

use crate::{Bounds, Collection, Filter, Metric, Query, Record, VectorError, VectorStore};

fn fail(what: &'static str) -> VectorError {
    VectorError::invalid("conformance", what)
}

/// Run the suite in collections whose names start with `prefix` (3–40
/// bytes, a valid collection name start). Collections are left behind with
/// their records deleted.
pub async fn run(store: &dyn VectorStore, prefix: &str) -> Result<(), VectorError> {
    for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
        let collection = Collection::new(format!("{prefix}-{}", metric.as_str()), 3, metric)?;
        roundtrip(store, &collection).await?;
    }
    let collection = Collection::new(format!("{prefix}-cosine"), 3, Metric::Cosine)?;
    let wider = Collection::new(collection.name(), 4, Metric::Cosine)?;
    match store.ensure_collection(&wider).await {
        Err(VectorError::Mismatch { what: "dimension" }) => {}
        _ => return Err(fail("a different dimension must be a mismatch")),
    }
    let wrong = Record::new("x", vec![1.0, 0.0]);
    match store.upsert(&collection, &[wrong]).await {
        Err(VectorError::Invalid {
            field: "vector", ..
        }) => {}
        _ => return Err(fail("a short vector must be rejected before any request")),
    }
    let missing = Collection::new(format!("{prefix}-missing"), 3, Metric::Cosine)?;
    match store.count(&missing).await {
        Err(VectorError::NotFound) | Ok(0) => Ok(()),
        _ => Err(fail("an unknown collection must be NotFound or empty")),
    }
}

async fn roundtrip(store: &dyn VectorStore, collection: &Collection) -> Result<(), VectorError> {
    store.ensure_collection(collection).await?;
    // Idempotent.
    store.ensure_collection(collection).await?;
    let records = [
        Record::new("a", vec![1.0, 0.0, 0.0])
            .with("lang", "es")
            .with("year", 2021),
        Record::new("b", vec![0.0, 1.0, 0.0])
            .with("lang", "en")
            .with("year", 2023),
        Record::new("c", vec![0.9, 0.1, 0.0])
            .with("lang", "en")
            .with("year", 2025)
            .with("draft", true),
    ];
    store.upsert(collection, &records).await?;
    // Upserting again replaces, it does not duplicate.
    store.upsert(collection, &records[..1]).await?;
    if store.count(collection).await? != 3 {
        return Err(fail("count after upsert must be 3"));
    }

    let near_a = vec![1.0, 0.05, 0.0];
    let found = store
        .query(collection, &Query::new(near_a.clone(), 2))
        .await?;
    let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
    if ids != ["a", "c"] {
        return Err(fail("nearest neighbours must be a then c"));
    }
    if found[0].metadata.get("lang").and_then(|v| v.as_str()) != Some("es") {
        return Err(fail("matches must carry their metadata"));
    }
    let ordered = found
        .windows(2)
        .all(|w| collection.metric().compare(w[0].score, w[1].score).is_le());
    if !ordered {
        return Err(fail("matches must be ordered closest first"));
    }

    let filters = [
        (Filter::eq("lang", "en"), vec!["c", "b"]),
        (Filter::is_in("lang", ["es", "fr"]), vec!["a"]),
        (
            Filter::range(
                "year",
                Bounds {
                    gt: Some(2021.0),
                    lte: Some(2025.0),
                    ..Bounds::default()
                },
            ),
            vec!["c", "b"],
        ),
        (
            Filter::or([Filter::eq("draft", true), Filter::eq("year", 2021)]),
            vec!["a", "c"],
        ),
        (
            Filter::and([
                Filter::eq("lang", "en"),
                Filter::between("year", None, Some(2024.0)),
            ]),
            vec!["b"],
        ),
    ];
    for (filter, expected) in filters {
        let found = store
            .query(collection, &Query::new(near_a.clone(), 3).filter(filter))
            .await?;
        let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
        if ids != expected {
            return Err(fail("filtered query returned unexpected ids"));
        }
    }

    store
        .delete(collection, &["a".to_owned(), "zzz".to_owned()])
        .await?;
    if store.count(collection).await? != 2 {
        return Err(fail("count after delete must be 2"));
    }
    store
        .delete(collection, &["b".to_owned(), "c".to_owned()])
        .await?;
    Ok(())
}
