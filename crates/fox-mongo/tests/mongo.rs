//! Integration tests against a real MongoDB. They run only with
//! `FOX_IT_MONGO=1`; `FOX_MONGO_URI` defaults to `mongodb://127.0.0.1:27017`.

use fox_framework::health::HealthCheck;
use fox_mongo::{ConnectionString, Error, MongoConfig, MongoStore, PageRequest, bson::doc};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Post {
    title: String,
    published: bool,
}

fn enabled() -> bool {
    std::env::var("FOX_IT_MONGO").as_deref() == Ok("1")
}

async fn store() -> MongoStore {
    let uri = std::env::var("FOX_MONGO_URI").unwrap_or_else(|_| "mongodb://127.0.0.1:27017".into());
    MongoStore::connect(MongoConfig::new(ConnectionString::new(uri), "fox_it"))
        .await
        .unwrap()
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}_{nanos}")
}

fn post(title: &str, published: bool) -> Post {
    Post {
        title: title.into(),
        published,
    }
}

#[tokio::test]
async fn crud_and_optimistic_concurrency() {
    if !enabled() {
        return;
    }
    let store = store().await;
    let posts = store.repository::<Post>(&unique("posts")).unwrap();

    assert_eq!(posts.get("a").await.unwrap(), None);
    let created = posts.insert("a", &post("A", false)).await.unwrap();
    assert_eq!(created.version, 1);
    assert_eq!(
        posts.insert("a", &post("again", false)).await,
        Err(Error::Conflict)
    );

    let updated = posts.update("a", 1, &post("A2", true)).await.unwrap();
    assert_eq!(updated.version, 2);
    assert_eq!(
        posts.get("a").await.unwrap().unwrap().data,
        post("A2", true)
    );
    assert_eq!(
        posts.update("a", 1, &post("stale", false)).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        posts.update("missing", 1, &post("x", false)).await,
        Err(Error::NotFound)
    );

    assert_eq!(posts.delete("a", Some(1)).await, Err(Error::Conflict));
    assert!(posts.delete("a", Some(2)).await.unwrap());
    assert!(!posts.delete("a", None).await.unwrap());
    assert_eq!(posts.get("a").await.unwrap(), None);
    store
        .database()
        .collection::<fox_mongo::bson::Document>(posts.collection())
        .drop()
        .await
        .unwrap();
}

#[tokio::test]
async fn pagination_and_filters() {
    if !enabled() {
        return;
    }
    let store = store().await;
    let posts = store.repository::<Post>(&unique("pages")).unwrap();
    for index in 0..7 {
        posts
            .insert(
                &format!("p{index}"),
                &post(&format!("P{index}"), index % 2 == 0),
            )
            .await
            .unwrap();
    }
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = posts
            .list(PageRequest {
                limit: Some(3),
                cursor,
            })
            .await
            .unwrap();
        assert!(page.items.len() <= 3);
        seen.extend(page.items.into_iter().map(|item| item.id));
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, (0..7).map(|i| format!("p{i}")).collect::<Vec<_>>());

    let published = posts
        .find(doc! { "data.published": true }, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(published.items.len(), 4);
    assert!(published.next.is_none());
    assert!(matches!(
        posts
            .find(doc! { "_id": "p1" }, PageRequest::default())
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        posts
            .list(PageRequest {
                limit: Some(1_001),
                cursor: None
            })
            .await,
        Err(Error::Invalid(_))
    ));
    store
        .database()
        .collection::<fox_mongo::bson::Document>(posts.collection())
        .drop()
        .await
        .unwrap();
}

#[tokio::test]
async fn health_check_reports_reachability() {
    if !enabled() {
        return;
    }
    let store = store().await;
    let check = store.health_check();
    assert_eq!(check.name(), "mongodb");
    check.check().await.unwrap();

    let mut config = MongoConfig::new(ConnectionString::new("mongodb://127.0.0.1:1"), "fox_it");
    config.server_selection_timeout = std::time::Duration::from_millis(300);
    config.connect_timeout = std::time::Duration::from_millis(300);
    let unreachable = MongoStore::connect(config).await.unwrap();
    assert!(unreachable.health_check().check().await.is_err());
    let repository = unreachable.repository::<Post>("posts").unwrap();
    let error = repository.get("a").await.unwrap_err();
    assert!(
        matches!(error, Error::Unavailable | Error::Timeout),
        "{error:?}"
    );
    store.close().await;
}
