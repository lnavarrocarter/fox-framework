//! `RedisSessionStore` against the shared `auth::SessionStore` conformance
//! suite. It does nothing unless `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL`
//! overrides `redis://127.0.0.1:6379`. Each case gets its own key prefix.

#[path = "../../../tests/support/session_conformance.rs"]
mod conformance;

use fox_framework::auth::{AuthError, SessionRecord, SessionStore, TokenDigest};
use fox_framework::resilience::BulkheadConfig;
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

/// `CLIENT PAUSE` and `CONFIG SET maxmemory` affect every client of the
/// server: tests that use them hold this exclusively, the others shared.
static SERVER: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn redis() -> Redis {
    redis_with(Duration::from_secs(2)).await
}

async fn redis_with(command_timeout: Duration) -> Redis {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let case = CASE.fetch_add(1, Ordering::Relaxed);
    let prefix = format!("fox-it:sessions:{nonce}:{case}:");
    let mut config = RedisConfig::new(url(), prefix);
    config.command_timeout = command_timeout;
    Redis::connect(config).await.unwrap()
}

#[tokio::test]
async fn a_promotion_that_times_out_leaves_no_orphan_session() {
    if !enabled() {
        return;
    }
    let _server = SERVER.write().await;
    let redis = redis_with(Duration::from_millis(60)).await;
    let prefix = redis.config().key_prefix.clone();
    let store = RedisSessionStore::new(redis, "auth").unwrap();
    let ttl = Duration::from_secs(60);
    // Load the scripts first, so the paused call below is a real EVALSHA.
    store
        .insert_challenge(digest(1), digest(100), ttl, 10)
        .await
        .unwrap();
    store
        .promote(digest(1), digest(100), session(8), digest(11), ttl)
        .await
        .unwrap();
    store
        .insert_challenge(digest(2), digest(100), ttl, 10)
        .await
        .unwrap();
    let mut connection = redis::Client::open(url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    // Redis holds writes for 300 ms: the client gives up after 60 ms, but
    // the promotion still runs once the pause ends.
    let _: () = redis::cmd("CLIENT")
        .arg("PAUSE")
        .arg(300)
        .arg("WRITE")
        .query_async(&mut connection)
        .await
        .unwrap();
    let timed_out = store
        .promote(digest(2), digest(100), session(8), digest(12), ttl)
        .await;
    assert!(matches!(timed_out, Err(AuthError::Internal)));
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(store.get(digest(12)).await.unwrap(), None);
    let indexed: usize = redis::cmd("ZCARD")
        .arg(format!("{prefix}s:auth:u:8"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(indexed, 1, "only the first session counts toward the bound");
}

#[tokio::test]
async fn redis_store_passes_the_session_store_conformance_suite() {
    if !enabled() {
        return;
    }
    let _server = SERVER.read().await;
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
        epoch: 0,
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
    let _server = SERVER.read().await;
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

async fn raw() -> redis::aio::MultiplexedConnection {
    redis::Client::open(url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_promoted_session_has_its_full_ttl_at_once() {
    if !enabled() {
        return;
    }
    let _server = SERVER.read().await;
    let redis = redis().await;
    let prefix = redis.config().key_prefix.clone();
    let store = RedisSessionStore::new(redis, "auth").unwrap();
    let ttl = Duration::from_secs(3600);
    store
        .insert_challenge(digest(1), digest(100), ttl, 10)
        .await
        .unwrap();
    store
        .promote(digest(1), digest(100), session(5), digest(11), ttl)
        .await
        .unwrap();
    let mut connection = raw().await;
    let hex: String = digest(11)
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let remaining: i64 = redis::cmd("PTTL")
        .arg(format!("{prefix}s:auth:t:{hex}"))
        .query_async(&mut connection)
        .await
        .unwrap();
    // Set by the promotion script itself: no second command to fail.
    let floor = 3_600_000 - 60_000;
    assert!(remaining > floor, "PTTL {remaining} ms");
    // The index lives at least as long as its longest member, server-side.
    let index: i64 = redis::cmd("PTTL")
        .arg(format!("{prefix}s:auth:u:5"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(index > floor, "index PTTL {index} ms");
}

#[tokio::test]
async fn a_full_bulkhead_refuses_the_promotion_before_consuming_the_challenge() {
    if !enabled() {
        return;
    }
    let _server = SERVER.write().await;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut config = RedisConfig::new(url(), format!("fox-it:sessions:{nonce}:bulkhead:"));
    config.bulkhead = BulkheadConfig {
        max_concurrent: 1,
        max_queue: 0,
        max_wait: None,
    };
    let redis = Redis::connect(config).await.unwrap();
    let store = RedisSessionStore::new(redis, "auth").unwrap();
    let ttl = Duration::from_secs(60);
    store
        .insert_challenge(digest(1), digest(100), ttl, 10)
        .await
        .unwrap();
    // Hold the only slot: Redis pauses every client for 300 ms, so this
    // lookup stays in flight while the promotion is attempted.
    let mut connection = raw().await;
    let _: () = redis::cmd("CLIENT")
        .arg("PAUSE")
        .arg(300)
        .arg("ALL")
        .query_async(&mut connection)
        .await
        .unwrap();
    let holder = store.clone();
    let held = tokio::spawn(async move { holder.get(digest(9)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let refused = store
        .promote(digest(1), digest(100), session(6), digest(11), ttl)
        .await;
    assert!(matches!(refused, Err(AuthError::Busy)), "{refused:?}");
    held.await.unwrap().unwrap();
    // The challenge was never touched: the login can simply be retried.
    let pending = store.get(digest(1)).await.unwrap().unwrap();
    assert_eq!(pending.user_id, None);
    store
        .promote(digest(1), digest(100), session(6), digest(11), ttl)
        .await
        .unwrap();
    assert_eq!(store.get(digest(11)).await.unwrap(), Some(session(6)));
}

#[tokio::test]
async fn expired_challenges_are_pruned_by_expiry_and_live_ones_stay_indexed() {
    if !enabled() {
        return;
    }
    let _server = SERVER.read().await;
    let redis = redis().await;
    let prefix = redis.config().key_prefix.clone();
    let store = RedisSessionStore::new(redis, "auth").unwrap();
    for n in 1..=5 {
        store
            .insert_challenge(digest(n), digest(100), Duration::from_millis(50), 3)
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let ttl = Duration::from_secs(60);
    for n in 10..=12 {
        store
            .insert_challenge(digest(n), digest(100), ttl, 3)
            .await
            .unwrap();
    }
    let mut connection = raw().await;
    let pending = format!("{prefix}s:auth:pending");
    let count: usize = redis::cmd("ZCARD")
        .arg(&pending)
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(count, 3, "expired members went first");
    for n in 10..=12 {
        assert!(store.get(digest(n)).await.unwrap().is_some(), "live {n}");
    }
    // At the bound, the oldest live challenge is evicted with its key.
    store
        .insert_challenge(digest(13), digest(100), ttl, 3)
        .await
        .unwrap();
    assert_eq!(store.get(digest(10)).await.unwrap(), None);
    for n in 11..=13 {
        assert!(store.get(digest(n)).await.unwrap().is_some(), "live {n}");
    }
}

fn hex(digest: TokenDigest) -> String {
    digest
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn expired_sessions_anywhere_in_the_index_do_not_count_toward_the_bound() {
    if !enabled() {
        return;
    }
    let _server = SERVER.read().await;
    let store = RedisSessionStore::new(redis().await, "auth")
        .unwrap()
        .max_sessions_per_user(10)
        .unwrap();
    let long = Duration::from_secs(60);
    // Nine live sessions, then a short one above them (a rollout that
    // lowered session_ttl): it expires while the older ones live on.
    for n in 1..=10u8 {
        let ttl = if n == 10 {
            Duration::from_millis(50)
        } else {
            long
        };
        store
            .insert_challenge(digest(n), digest(100), long, 100)
            .await
            .unwrap();
        store
            .promote(digest(n), digest(100), session(4), digest(n + 20), ttl)
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    store
        .insert_challenge(digest(11), digest(100), long, 100)
        .await
        .unwrap();
    store
        .promote(digest(11), digest(100), session(4), digest(31), long)
        .await
        .unwrap();
    // Ten live sessions fit the bound of ten: none was evicted.
    for n in 1..=9u8 {
        assert!(store.get(digest(n + 20)).await.unwrap().is_some(), "{n}");
    }
    assert!(store.get(digest(31)).await.unwrap().is_some());
}

#[tokio::test]
async fn a_tombstoned_promotion_is_refused_whatever_the_order() {
    if !enabled() {
        return;
    }
    let _server = SERVER.read().await;
    let redis = redis().await;
    let prefix = redis.config().key_prefix.clone();
    let store = RedisSessionStore::new(redis, "auth").unwrap();
    let ttl = Duration::from_secs(60);
    store
        .insert_challenge(digest(1), digest(100), ttl, 10)
        .await
        .unwrap();
    // The cleanup of an ambiguous promotion ran first, as after a
    // reconnect that replays the buffered script behind newer commands.
    let mut connection = raw().await;
    let _: () = redis::cmd("SET")
        .arg(format!("{prefix}s:auth:x:{}", hex(digest(11))))
        .arg(1)
        .arg("PX")
        .arg(60_000)
        .query_async(&mut connection)
        .await
        .unwrap();
    let late = store
        .promote(digest(1), digest(100), session(3), digest(11), ttl)
        .await;
    assert!(matches!(late, Err(AuthError::Forbidden)), "{late:?}");
    assert_eq!(store.get(digest(11)).await.unwrap(), None);
    let indexed: usize = redis::cmd("ZCARD")
        .arg(format!("{prefix}s:auth:u:3"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(indexed, 0);
}

#[tokio::test]
async fn out_of_memory_refuses_scripts_before_they_delete_anything() {
    if !enabled() {
        return;
    }
    let _server = SERVER.write().await;
    let store = RedisSessionStore::new(redis().await, "auth").unwrap();
    let ttl = Duration::from_secs(60);
    store
        .insert_challenge(digest(1), digest(100), ttl, 1)
        .await
        .unwrap();
    store
        .insert_challenge(digest(2), digest(100), ttl, 2)
        .await
        .unwrap();
    store.revoke(digest(2)).await.unwrap();
    store
        .insert_challenge(digest(3), digest(100), ttl, 2)
        .await
        .unwrap();
    let mut connection = raw().await;
    let config = |value: &str| {
        redis::cmd("CONFIG")
            .arg("SET")
            .arg("maxmemory")
            .arg(value)
            .clone()
    };
    let _: () = config("1").query_async(&mut connection).await.unwrap();
    // With a bound of one, a new challenge would evict challenge 1 before
    // failing to write; a promotion would consume challenge 3.
    let challenge = store.insert_challenge(digest(4), digest(100), ttl, 1).await;
    let promotion = store
        .promote(digest(3), digest(100), session(2), digest(13), ttl)
        .await;
    // Deleting still works while out of memory.
    let revoked = store.revoke_user(2).await;
    let _: () = config("0").query_async(&mut connection).await.unwrap();
    assert!(
        challenge.is_err() && promotion.is_err(),
        "{challenge:?} {promotion:?}"
    );
    revoked.unwrap();
    assert!(store.get(digest(1)).await.unwrap().is_some(), "not evicted");
    let pending = store.get(digest(3)).await.unwrap().unwrap();
    assert_eq!(pending.user_id, None, "not consumed");
    assert_eq!(store.get(digest(13)).await.unwrap(), None);
}
