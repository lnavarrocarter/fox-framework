use fox_framework::health::HealthCheck;
use fox_framework::resilience::ResilienceError;
use fox_vectors::{
    Bounds, Collection, Document, Filter, HashingEmbedder, MemoryStore, Metric, Probe, Query,
    Record, Retriever, StoreHealth, VectorError, VectorStore, conformance,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn memory_store_passes_the_conformance_suite() {
    let store = MemoryStore::new();
    conformance::run(&store, "conf").await.unwrap();
}

#[tokio::test]
async fn unknown_collections_and_closed_stores_fail_typed() {
    let store = MemoryStore::new();
    let docs = Collection::new("docs", 2, Metric::Dot).unwrap();
    assert!(matches!(
        store
            .upsert(&docs, &[Record::new("a", vec![1.0, 0.0])])
            .await,
        Err(VectorError::NotFound)
    ));
    store.ensure_collection(&docs).await.unwrap();
    let other_metric = Collection::new("docs", 2, Metric::Cosine).unwrap();
    assert!(matches!(
        store.ensure_collection(&other_metric).await,
        Err(VectorError::Mismatch { what: "metric" })
    ));
    let clone = store.clone();
    store.close();
    assert!(matches!(clone.count(&docs).await, Err(VectorError::Closed)));
}

#[test]
fn collections_and_arguments_are_validated() {
    for name in ["ab", "Docs", "1docs", "docs-", "docs/x", &"a".repeat(64)] {
        assert!(Collection::new(name, 3, Metric::Cosine).is_err(), "{name}");
    }
    assert!(Collection::new("docs", 0, Metric::Cosine).is_err());
    assert!(Collection::new("docs", 16_001, Metric::Cosine).is_err());
    let docs = Collection::new("my_docs-2", 2, Metric::Cosine).unwrap();
    assert!(
        docs.check_vector(&[0.0, 0.0]).is_err(),
        "zero vector under cosine"
    );
    assert!(docs.check_vector(&[f32::NAN, 1.0]).is_err());
    assert!(docs.check_records(&[]).is_err());
    let too_many: Vec<Record> = (0..1001)
        .map(|i| Record::new(i.to_string(), vec![1.0, 0.0]))
        .collect();
    assert!(docs.check_records(&too_many).is_err());
    assert!(
        docs.check_records(&[Record::new("", vec![1.0, 0.0])])
            .is_err()
    );
    assert!(
        docs.check_records(&[Record::new("a", vec![1.0, 0.0]).with("_fox_id", "x")])
            .is_err()
    );
    assert!(
        docs.check_records(&[Record::new("a", vec![1.0, 0.0]).with("nested", json!({"a": 1}))])
            .is_err()
    );
    assert!(
        docs.check_records(&[Record::new("a", vec![1.0, 0.0]).with("big", "x".repeat(41 * 1024))])
            .is_err()
    );
    assert!(
        docs.check_records(&[Record::new("a", vec![1.0, 0.0]).with("tags", json!(["x", "y"]))])
            .is_ok()
    );
    assert!(docs.check_query(&Query::new(vec![1.0, 0.0], 0)).is_err());
    assert!(docs.check_query(&Query::new(vec![1.0, 0.0], 1001)).is_err());
}

#[test]
fn filters_are_bounded_and_evaluated() {
    let mut deep = Filter::eq("a", 1);
    for _ in 0..8 {
        deep = Filter::and([deep]);
    }
    assert!(deep.validate().is_err());
    assert!(
        Filter::and((0..64).map(|i| Filter::eq("a", i)))
            .validate()
            .is_err()
    );
    assert!(Filter::and([]).validate().is_err());
    assert!(Filter::is_in("a", Vec::<i64>::new()).validate().is_err());
    assert!(Filter::range("a", Bounds::default()).validate().is_err());
    assert!(Filter::eq("a", f64::NAN).validate().is_err());
    assert!(Filter::eq("bad field", 1).validate().is_err());

    let metadata = json!({ "lang": "es", "year": 2022, "score": 0.5, "draft": false });
    let metadata = metadata.as_object().unwrap();
    assert!(Filter::eq("year", 2022).matches(metadata));
    assert!(Filter::eq("year", 2022.0).matches(metadata));
    assert!(!Filter::eq("year", "2022").matches(metadata));
    assert!(Filter::eq("draft", false).matches(metadata));
    assert!(!Filter::eq("missing", 1).matches(metadata));
    assert!(Filter::between("score", Some(0.5), Some(0.5)).matches(metadata));
    assert!(
        !Filter::range(
            "score",
            Bounds {
                gt: Some(0.5),
                ..Bounds::default()
            }
        )
        .matches(metadata)
    );
    assert!(
        Filter::or([Filter::eq("lang", "en"), Filter::is_in("lang", ["es"])]).matches(metadata)
    );
}

#[test]
fn errors_map_and_never_leak_values() {
    assert!(matches!(
        VectorError::from_status(401),
        VectorError::Unauthorized
    ));
    assert!(matches!(
        VectorError::from_status(404),
        VectorError::NotFound
    ));
    assert!(matches!(
        VectorError::from_status(422),
        VectorError::Rejected
    ));
    assert!(VectorError::from_status(429).is_transient());
    assert!(VectorError::from_status(503).is_transient());
    assert!(!VectorError::from_status(400).is_transient());
    let exhausted: VectorError = ResilienceError::RetriesExhausted {
        attempts: 3,
        last: Box::new(ResilienceError::Inner(VectorError::Throttled)),
    }
    .into();
    assert!(matches!(exhausted, VectorError::Throttled));
    assert!(matches!(
        VectorError::from(ResilienceError::<VectorError>::Timeout),
        VectorError::Timeout
    ));
    assert_eq!(VectorError::Closed.kind(), "closed");
    let message = VectorError::invalid("vector", "length does not match the collection dimension")
        .to_string();
    assert!(!message.contains('['));
}

#[test]
fn metrics_score_and_order() {
    let q = [1.0, 0.0];
    assert!((Metric::Cosine.score(&q, &[2.0, 0.0]) - 1.0).abs() < 1e-6);
    assert!((Metric::Dot.score(&q, &[2.0, 0.0]) - 2.0).abs() < 1e-6);
    assert!((Metric::Euclidean.score(&q, &[1.0, 3.0]) - 3.0).abs() < 1e-6);
    assert!(Metric::Euclidean.compare(1.0, 2.0).is_lt());
    assert!(Metric::Cosine.compare(1.0, 2.0).is_gt());
}

#[tokio::test]
async fn retriever_finds_the_relevant_document() {
    let embedder = Arc::new(HashingEmbedder::new(64).unwrap());
    let store = Arc::new(MemoryStore::new());
    let collection = Collection::new("knowledge", 64, Metric::Cosine).unwrap();
    assert!(
        Retriever::new(
            embedder.clone(),
            store.clone(),
            Collection::new("knowledge", 32, Metric::Cosine).unwrap()
        )
        .is_err()
    );
    let retriever = Retriever::new(embedder, store, collection).unwrap();
    retriever.ensure().await.unwrap();
    retriever
        .add(&[
            Document::new("rust", "Rust ownership and borrowing rules").with("topic", "lang"),
            Document::new("bread", "Bake bread with flour water and yeast").with("topic", "food"),
            Document::new("tea", "Brew green tea with water below boiling").with("topic", "food"),
        ])
        .await
        .unwrap();
    let found = retriever
        .retrieve("how does borrowing work in Rust", 1, None)
        .await
        .unwrap();
    assert_eq!(found[0].id, "rust");
    assert!(found[0].text.starts_with("Rust ownership"));
    assert!(!found[0].metadata.contains_key("text"));
    let food = retriever
        .retrieve("water", 3, Some(Filter::eq("topic", "food")))
        .await
        .unwrap();
    assert_eq!(food.len(), 2);
}

struct Up(bool);
impl Probe for Up {
    fn probe(&self) -> fox_vectors::BoxFuture<'_, Result<(), VectorError>> {
        let up = self.0;
        Box::pin(async move {
            if up {
                Ok(())
            } else {
                Err(VectorError::unavailable("down"))
            }
        })
    }
}

#[tokio::test]
async fn store_health_wraps_a_probe() {
    let check = StoreHealth::new(Up(true), "qdrant", Duration::from_secs(1));
    assert_eq!(check.name(), "qdrant");
    assert!(check.required());
    assert!(check.check().await.is_ok());
    let check = StoreHealth::new(Up(false), "qdrant", Duration::from_secs(1))
        .named("vectors")
        .optional();
    assert_eq!(check.name(), "vectors");
    assert!(!check.required());
    assert_eq!(
        check.check().await.unwrap_err().to_string(),
        "vector store unavailable: down"
    );
}

#[tokio::test]
async fn every_operation_checks_the_stored_dimension_and_metric() {
    let store = MemoryStore::new();
    let docs = Collection::new("docs", 2, Metric::Cosine).unwrap();
    store.ensure_collection(&docs).await.unwrap();
    store
        .upsert(&docs, &[Record::new("a", vec![1.0, 0.0])])
        .await
        .unwrap();
    let dot = Collection::new("docs", 2, Metric::Dot).unwrap();
    let wide = Collection::new("docs", 3, Metric::Cosine).unwrap();
    assert!(matches!(
        store.query(&dot, &Query::new(vec![1.0, 0.0], 1)).await,
        Err(VectorError::Mismatch { what: "metric" })
    ));
    assert!(matches!(
        store
            .query(&wide, &Query::new(vec![1.0, 0.0, 0.0], 1))
            .await,
        Err(VectorError::Mismatch { what: "dimension" })
    ));
    assert!(matches!(
        store
            .upsert(&dot, &[Record::new("b", vec![1.0, 0.0])])
            .await,
        Err(VectorError::Mismatch { what: "metric" })
    ));
    assert!(matches!(
        store.count(&dot).await,
        Err(VectorError::Mismatch { .. })
    ));
}

#[test]
fn integral_range_bounds_are_sent_as_integers() {
    let filter = Filter::range(
        "year",
        Bounds {
            gte: Some(2024.0),
            lt: Some(2025.5),
            ..Bounds::default()
        },
    );
    assert_eq!(
        filter.to_operator_json().to_string(),
        r#"{"$and":[{"year":{"$gte":2024}},{"year":{"$lt":2025.5}}]}"#
    );
}

#[test]
fn the_default_response_cap_fits_the_largest_valid_response() {
    let largest =
        fox_vectors::MAX_TOP_K * (fox_vectors::MAX_METADATA_BYTES + fox_vectors::MAX_ID_BYTES + 64);
    assert!(fox_vectors::http::DEFAULT_RESPONSE_BYTES > largest);
    assert_eq!(
        fox_vectors::http::HttpSettings::default().max_response_bytes,
        fox_vectors::http::DEFAULT_RESPONSE_BYTES
    );
    assert_eq!(VectorError::TooLarge.kind(), "too_large");
}
