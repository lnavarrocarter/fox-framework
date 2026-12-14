//! Integration tests against DynamoDB Local. They run only with
//! `FOX_IT_DYNAMODB=1`; `FOX_DYNAMODB_ENDPOINT` defaults to
//! `http://localhost:8000`.

use fox_dynamodb::{
    DynamoConfig, DynamoStore, Error, PageRequest, StaticCredentials,
    aws_sdk_dynamodb::types::{
        AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType,
    },
};
use fox_framework::health::HealthCheck;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Post {
    title: String,
    tags: Vec<String>,
}

fn enabled() -> bool {
    std::env::var("FOX_IT_DYNAMODB").as_deref() == Ok("1")
}

fn config(endpoint: &str) -> DynamoConfig {
    let mut config = DynamoConfig::new(
        "us-east-1",
        Some(StaticCredentials {
            access_key_id: "fox".into(),
            secret_access_key: "local".into(),
            session_token: None,
        }),
    );
    config.endpoint = Some(endpoint.into());
    config
}

fn store() -> DynamoStore {
    let endpoint =
        std::env::var("FOX_DYNAMODB_ENDPOINT").unwrap_or_else(|_| "http://localhost:8000".into());
    DynamoStore::new(config(&endpoint)).unwrap()
}

async fn table(store: &DynamoStore, prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("{prefix}_{nanos}");
    store
        .client()
        .create_table()
        .table_name(&name)
        .billing_mode(BillingMode::PayPerRequest)
        .attribute_definitions(
            AttributeDefinition::builder()
                .attribute_name("id")
                .attribute_type(ScalarAttributeType::S)
                .build()
                .unwrap(),
        )
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name("id")
                .key_type(KeyType::Hash)
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    name
}

async fn drop_table(store: &DynamoStore, name: &str) {
    store
        .client()
        .delete_table()
        .table_name(name)
        .send()
        .await
        .unwrap();
}

fn post(title: &str) -> Post {
    Post {
        title: title.into(),
        tags: vec!["fox".into()],
    }
}

#[tokio::test]
async fn crud_and_optimistic_concurrency() {
    if !enabled() {
        return;
    }
    let store = store();
    let name = table(&store, "posts").await;
    let posts = store.repository::<Post>(&name).unwrap();

    assert_eq!(posts.get("a").await.unwrap(), None);
    assert_eq!(posts.insert("a", &post("A")).await.unwrap().version, 1);
    assert_eq!(
        posts.insert("a", &post("again")).await,
        Err(Error::Conflict)
    );

    let updated = posts.update("a", 1, &post("A2")).await.unwrap();
    assert_eq!(updated.version, 2);
    let stored = posts.get("a").await.unwrap().unwrap();
    assert_eq!((stored.version, stored.data), (2, post("A2")));
    assert_eq!(
        posts.update("a", 1, &post("stale")).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        posts.update("missing", 1, &post("x")).await,
        Err(Error::NotFound)
    );

    assert_eq!(posts.delete("a", Some(1)).await, Err(Error::Conflict));
    assert!(posts.delete("a", Some(2)).await.unwrap());
    assert!(!posts.delete("a", None).await.unwrap());
    assert!(!posts.delete("a", Some(2)).await.unwrap());
    drop_table(&store, &name).await;
}

#[tokio::test]
async fn scans_are_paginated_and_bounded() {
    if !enabled() {
        return;
    }
    let store = store();
    let name = table(&store, "pages").await;
    let posts = store.repository::<Post>(&name).unwrap();
    for index in 0..7 {
        posts
            .insert(&format!("p{index}"), &post(&format!("P{index}")))
            .await
            .unwrap();
    }
    let mut seen = BTreeSet::new();
    let mut cursor = None;
    for _ in 0..10 {
        let page = posts
            .scan(PageRequest {
                limit: Some(3),
                cursor,
            })
            .await
            .unwrap();
        assert!(page.items.len() <= 3);
        seen.extend(page.items.into_iter().map(|item| item.id));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert!(cursor.is_none(), "scan did not finish");
    assert_eq!(seen, (0..7).map(|i| format!("p{i}")).collect());
    assert!(matches!(
        posts
            .scan(PageRequest {
                limit: Some(0),
                cursor: None
            })
            .await,
        Err(Error::Invalid(_))
    ));
    drop_table(&store, &name).await;
}

#[tokio::test]
async fn health_check_requires_an_active_table() {
    if !enabled() {
        return;
    }
    let store = store();
    let name = table(&store, "health").await;
    let check = store.repository::<Post>(&name).unwrap().health_check();
    assert_eq!(check.name(), "dynamodb");
    check.check().await.unwrap();
    let missing = store
        .repository::<Post>("fox_missing_table")
        .unwrap()
        .health_check();
    assert!(missing.check().await.is_err());
    drop_table(&store, &name).await;

    let mut unreachable = config("http://127.0.0.1:1");
    unreachable.connect_timeout = Duration::from_millis(300);
    unreachable.retry = None;
    let store = DynamoStore::new(unreachable).unwrap();
    let error = store
        .repository::<Post>("posts_table")
        .unwrap()
        .get("a")
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Unavailable | Error::Timeout),
        "{error:?}"
    );
}
