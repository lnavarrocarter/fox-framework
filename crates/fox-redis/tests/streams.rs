//! Redis Streams tests against a real Redis. They do
//! nothing unless `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL` overrides
//! `redis://127.0.0.1:6379`. Each test uses its own key prefix.

use fox_redis::{Redis, RedisConfig, RedisError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn enabled() -> bool {
    std::env::var("FOX_IT_REDIS").as_deref() == Ok("1")
}

fn url() -> String {
    std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into())
}

fn config(test: &str) -> RedisConfig {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RedisConfig::new(url(), format!("fox-it:{test}:{nonce}:"))
}

#[tokio::test]
async fn streams_redeliver_pending_entries_and_claim_stale_ones() {
    if !enabled() {
        return;
    }
    let redis = Redis::connect(config("streams")).await.unwrap();
    redis.stream_group("orders", "billing").await.unwrap();
    // Creating the group again is a no-op.
    redis.stream_group("orders", "billing").await.unwrap();
    for n in 0..3u8 {
        redis
            .stream_add(
                "orders",
                &[("n", &[b'0' + n][..]), ("kind", b"created")],
                1000,
            )
            .await
            .unwrap();
    }
    let mut first = redis.stream_consumer("orders", "billing", "a").unwrap();
    // Nothing is pending yet, so the first read finds nothing and switches
    // to new entries.
    assert!(
        first
            .read(2, Duration::from_millis(100))
            .await
            .unwrap()
            .is_empty()
    );
    let read = first.read(2, Duration::from_millis(100)).await.unwrap();
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].fields["n"], b"0");
    assert_eq!(read[0].fields["kind"], b"created");

    // A restarted consumer with the same name sees its unacknowledged
    // entries again before new ones.
    let mut restarted = redis.stream_consumer("orders", "billing", "a").unwrap();
    let again = restarted
        .read(10, Duration::from_millis(100))
        .await
        .unwrap();
    assert_eq!(
        again.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
        read.iter().map(|entry| &entry.id).collect::<Vec<_>>()
    );
    let ids: Vec<&str> = again.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(restarted.ack(&ids).await.unwrap(), 2);
    assert_eq!(restarted.ack(&ids).await.unwrap(), 0);

    // The last entry is read by `a`, never acknowledged, and taken over by
    // `b`.
    assert!(
        restarted
            .read(10, Duration::from_millis(100))
            .await
            .unwrap()
            .is_empty()
    );
    let third = restarted
        .read(10, Duration::from_millis(100))
        .await
        .unwrap();
    assert_eq!(third.len(), 1);
    let other = redis.stream_consumer("orders", "billing", "b").unwrap();
    let claimed = other.claim_stale(Duration::ZERO, 10).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, third[0].id);
    assert_eq!(other.ack(&[claimed[0].id.as_str()]).await.unwrap(), 1);
    assert!(
        restarted
            .read(1, Duration::from_millis(50))
            .await
            .unwrap()
            .is_empty()
    );
    // A zero (or sub-millisecond) block returns at once instead of sending
    // `BLOCK 0`, which Redis treats as "wait forever".
    for block in [Duration::ZERO, Duration::from_micros(100)] {
        let started = std::time::Instant::now();
        let read = tokio::time::timeout(Duration::from_secs(3), restarted.read(1, block))
            .await
            .expect("a zero block must not wait forever")
            .unwrap();
        assert!(read.is_empty());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    assert!(matches!(
        redis.stream_add("orders", &[], 10).await,
        Err(RedisError::Config(_))
    ));
    assert!(matches!(
        restarted.read(1, Duration::from_secs(61)).await,
        Err(RedisError::Config(_))
    ));
}
