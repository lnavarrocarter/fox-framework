//! `RedisSessionStore` against the shared `auth::SessionStore` conformance
//! suite. It does nothing unless `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL`
//! overrides `redis://127.0.0.1:6379`. Each case gets its own key prefix.

#[path = "../../../tests/support/session_conformance.rs"]
mod conformance;

use fox_framework::auth::{AuthError, SessionRecord, SessionStore, TokenDigest};
use fox_redis::{Redis, RedisConfig, RedisSessionStore};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn enabled() -> bool {
    std::env::var("FOX_IT_REDIS").as_deref() == Ok("1")
}

fn url() -> String {
    std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into())
}

static CASE: AtomicU64 = AtomicU64::new(0);

async fn redis() -> Redis {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let case = CASE.fetch_add(1, Ordering::Relaxed);
    let prefix = format!("fox-it:sessions:{nonce}:{case}:");
    Redis::connect(RedisConfig::new(url(), prefix))
        .await
        .unwrap()
}

#[tokio::test]
async fn redis_store_passes_the_session_store_conformance_suite() {
    if !enabled() {
        return;
    }
    conformance::run_all(|limits| async move {
        let store = RedisSessionStore::new(redis().await, "auth").unwrap();
        conformance::memory_config(limits).session_store(store)
    })
    .await;
}

fn digest(byte: u8) -> TokenDigest {
    TokenDigest::from_bytes([byte; 32])
}

fn session(user: i64) -> SessionRecord {
    SessionRecord {
        csrf: digest(200),
        user_id: Some(user),
    }
}

async fn keys(connection: &mut redis::aio::MultiplexedConnection, prefix: &str) -> Vec<String> {
    redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(connection)
        .await
        .unwrap()
}

#[tokio::test]
async fn per_user_sessions_are_bounded_and_keys_hold_no_raw_tokens() {
    if !enabled() {
        return;
    }
    let redis = redis().await;
    let prefix = redis.config().key_prefix.clone();
    let store = RedisSessionStore::new(redis.clone(), "auth")
        .unwrap()
        .max_sessions_per_user(2)
        .unwrap();
    let ttl = Duration::from_secs(60);
    for n in 1..=3u8 {
        store
            .insert_challenge(digest(n), digest(100), ttl, 10)
            .await
            .unwrap();
        store
            .promote(digest(n), digest(100), session(7), digest(n + 10), ttl)
            .await
            .unwrap();
    }
    // The oldest of three sessions was evicted to respect the bound of two.
    assert_eq!(store.get(digest(11)).await.unwrap(), None);
    assert_eq!(store.get(digest(13)).await.unwrap(), Some(session(7)));
    // A wrong CSRF digest or a consumed challenge cannot be promoted.
    store
        .insert_challenge(digest(4), digest(100), ttl, 10)
        .await
        .unwrap();
    let wrong = store
        .promote(digest(4), digest(101), session(7), digest(14), ttl)
        .await;
    assert!(matches!(wrong, Err(AuthError::Forbidden)));
    let replay = store
        .promote(digest(1), digest(100), session(7), digest(15), ttl)
        .await;
    assert!(matches!(replay, Err(AuthError::Forbidden)));

    // Every key is the namespace plus `pending`, a user id or a hex digest.
    let mut connection = redis::Client::open(url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let found = keys(&mut connection, &prefix).await;
    assert!(!found.is_empty());
    let namespace = format!("{prefix}s:auth:");
    for key in &found {
        let rest = key.strip_prefix(&namespace).unwrap();
        let digest = rest
            .strip_prefix("t:")
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(
            rest == "pending" || rest == "u:7" || digest,
            "unexpected key {key}"
        );
    }
    store.revoke_user(7).await.unwrap();
    assert_eq!(store.get(digest(13)).await.unwrap(), None);
    store.revoke(digest(4)).await.unwrap();
    let left = keys(&mut connection, &prefix).await;
    assert!(left.is_empty(), "revocation left {left:?}");
}
