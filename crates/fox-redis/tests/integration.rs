//! Integration tests against a real Redis. They do nothing unless
//! `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL` overrides `redis://127.0.0.1:6379`.
//! Each test uses its own key prefix so runs never collide.

use fox_framework::{
    FoxFactory, Method, ServerConfig,
    health::HealthCheck,
    text,
    web::{QuotaDecision, QuotaStore, RateLimitConfig, RateLimiter},
};
use fox_redis::{Redis, RedisConfig, RedisError};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};

fn enabled() -> bool {
    std::env::var("FOX_IT_REDIS").as_deref() == Ok("1")
}

fn config(test: &str) -> RedisConfig {
    let url = std::env::var("FOX_IT_REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RedisConfig::new(url, format!("fox-it:{test}:{nonce}:"))
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Profile {
    name: String,
    visits: u32,
}

#[tokio::test]
async fn cache_round_trips_json_and_expires() {
    if !enabled() {
        return;
    }
    let redis = Redis::connect(config("cache")).await.unwrap();
    let profile = Profile {
        name: "Ada".into(),
        visits: 3,
    };
    redis
        .set("profile:1", &profile, Duration::from_millis(300))
        .await
        .unwrap();
    assert_eq!(
        redis.get::<Profile>("profile:1").await.unwrap(),
        Some(profile)
    );
    assert!(matches!(
        redis.get::<u32>("profile:1").await,
        Err(RedisError::Serialization(_))
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(redis.get::<Profile>("profile:1").await.unwrap(), None);

    redis
        .set("gone", &1, Duration::from_secs(60))
        .await
        .unwrap();
    assert!(redis.delete("gone").await.unwrap());
    assert!(!redis.delete("gone").await.unwrap());

    let mut small = config("cache-limit");
    small.max_value_bytes = 8;
    let small = Redis::connect(small).await.unwrap();
    assert!(matches!(
        small
            .set("big", &"x".repeat(32), Duration::from_secs(1))
            .await,
        Err(RedisError::TooLarge { .. })
    ));
}

#[tokio::test]
async fn quota_is_shared_between_clients() {
    if !enabled() {
        return;
    }
    let shared = config("quota");
    let first = Redis::connect(shared.clone()).await.unwrap().quota_store();
    let second = Redis::connect(shared).await.unwrap().quota_store();
    let limits = RateLimitConfig {
        capacity: 3,
        refill_per_second: 0.5,
        ..RateLimitConfig::default()
    };
    let peer = IpAddr::from([203, 0, 113, 7]);
    let mut decisions = Vec::new();
    for store in [&first, &second, &first, &second] {
        decisions.push(store.admit(peer, &limits).await.unwrap());
    }
    assert_eq!(&decisions[..3], &[QuotaDecision::Allowed; 3]);
    let QuotaDecision::Limited {
        retry_after_seconds,
    } = decisions[3]
    else {
        panic!("fourth request should be limited: {decisions:?}");
    };
    assert!((1..=2).contains(&retry_after_seconds));
    // Another peer has its own bucket.
    assert_eq!(
        second
            .admit(IpAddr::from([203, 0, 113, 8]), &limits)
            .await
            .unwrap(),
        QuotaDecision::Allowed
    );
}

#[tokio::test]
async fn limiter_middleware_answers_429_across_two_apps() {
    if !enabled() {
        return;
    }
    let shared = config("limiter");
    let limits = RateLimitConfig {
        capacity: 2,
        refill_per_second: 0.01,
        ..RateLimitConfig::default()
    };
    let mut servers = Vec::new();
    for _ in 0..2 {
        let store = Redis::connect(shared.clone()).await.unwrap().quota_store();
        let limiter = RateLimiter::with_store(limits.clone(), store).unwrap();
        let app = FoxFactory::create(ServerConfig {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            ..ServerConfig::default()
        })
        .unwrap()
        .middleware(move |request, next| {
            let limiter = limiter.clone();
            async move { limiter.run(request, next).await }
        })
        .route(Method::GET, "/", |_| async { Ok(text("ok")) })
        .unwrap();
        let server = app.bind().await.unwrap();
        let address = server.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(server.serve_until(async {
            let _ = stopped.await;
        }));
        servers.push((address, stop, task));
    }
    let mut statuses = Vec::new();
    for index in [0, 1, 0] {
        let mut stream = TcpStream::connect(servers[index].0).await.unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        statuses.push(response[9..12].to_owned());
    }
    assert_eq!(statuses, ["200", "200", "429"]);
    for (_, stop, task) in servers {
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn pub_sub_delivers_namespaced_json_and_ends_on_close() {
    if !enabled() {
        return;
    }
    let redis = Redis::connect(config("pubsub")).await.unwrap();
    let mut subscription = redis.subscribe(&["news", "alerts"]).await.unwrap();
    // Subscription is confirmed before `subscribe` returns.
    assert_eq!(
        redis
            .publish(
                "news",
                &Profile {
                    name: "x".into(),
                    visits: 1
                }
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(redis.publish("unrelated", &1).await.unwrap(), 0);
    let message = timeout(Duration::from_secs(5), subscription.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.channel, "news");
    assert_eq!(message.json::<Profile>().unwrap().visits, 1);
    assert_eq!(subscription.dropped(), 0);

    redis.close();
    assert!(
        timeout(Duration::from_secs(5), subscription.recv())
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        redis.get::<u32>("any").await,
        Err(RedisError::Closed)
    ));
}

#[tokio::test]
async fn full_buffers_drop_and_count_messages() {
    if !enabled() {
        return;
    }
    let mut tiny = config("buffer");
    tiny.subscription_buffer = 1;
    let redis = Redis::connect(tiny).await.unwrap();
    let mut subscription = redis.subscribe(&["burst"]).await.unwrap();
    for value in 0..5 {
        redis.publish("burst", &value).await.unwrap();
    }
    let first = timeout(Duration::from_secs(5), subscription.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.json::<u32>().unwrap(), 0);
    // Give the reader task time to observe the remaining messages.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        subscription.dropped() >= 3,
        "dropped {}",
        subscription.dropped()
    );
}

#[tokio::test]
async fn health_check_pings_and_fails_when_unreachable() {
    if !enabled() {
        return;
    }
    let redis = Redis::connect(config("health")).await.unwrap();
    let check = redis.health_check();
    assert_eq!(check.name(), "redis");
    assert!(check.required());
    check.check().await.unwrap();
    assert!(!redis.health_check().optional().named("cache").required());

    let mut unreachable = config("health-down");
    unreachable.url = "redis://127.0.0.1:1".into();
    unreachable.connect_timeout = Duration::from_millis(200);
    assert!(Redis::connect(unreachable).await.is_err());
}

#[tokio::test]
async fn subscription_outlives_the_client_that_created_it() {
    if !enabled() {
        return;
    }
    let shared = config("detached");
    let mut subscription = {
        let temporary = Redis::connect(shared.clone()).await.unwrap();
        temporary.subscribe(&["updates"]).await.unwrap()
        // `temporary`, the last handle of that client, is dropped here.
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let publisher = Redis::connect(shared).await.unwrap();
    assert_eq!(publisher.publish("updates", &42).await.unwrap(), 1);
    let message = timeout(Duration::from_secs(5), subscription.recv())
        .await
        .expect("no message arrived")
        .expect("the subscription ended when its client was dropped");
    assert_eq!(message.json::<u32>().unwrap(), 42);
}

#[tokio::test]
async fn glacial_refill_rates_do_not_break_admission() {
    if !enabled() {
        return;
    }
    let store = Redis::connect(config("glacial"))
        .await
        .unwrap()
        .quota_store();
    let limits = RateLimitConfig {
        // Full refill takes ~1e17 s: an uncapped TTL in ms would overflow
        // PEXPIRE's 64-bit range.
        capacity: 1_000_000,
        refill_per_second: 1e-11,
        ..RateLimitConfig::default()
    };
    let peer = IpAddr::from([198, 51, 100, 1]);
    for _ in 0..3 {
        assert_eq!(
            store.admit(peer, &limits).await.unwrap(),
            QuotaDecision::Allowed
        );
    }
    let tiny = RateLimitConfig {
        capacity: 1,
        refill_per_second: 1e-11,
        ..RateLimitConfig::default()
    };
    let other = IpAddr::from([198, 51, 100, 2]);
    assert_eq!(
        store.admit(other, &tiny).await.unwrap(),
        QuotaDecision::Allowed
    );
    assert!(matches!(
        store.admit(other, &tiny).await.unwrap(),
        QuotaDecision::Limited { .. }
    ));
}

#[tokio::test]
async fn default_bulkhead_absorbs_bursts_beyond_its_concurrency() {
    if !enabled() {
        return;
    }
    let store = Redis::connect(config("burst")).await.unwrap().quota_store();
    let limits = RateLimitConfig {
        capacity: 10_000,
        refill_per_second: 100.0,
        ..RateLimitConfig::default()
    };
    let calls: Vec<_> = (0..1000u32)
        .map(|index| {
            let store = store.clone();
            let limits = limits.clone();
            tokio::spawn(async move {
                let peer = IpAddr::from([10, 0, (index / 256) as u8, (index % 256) as u8]);
                store
                    .admit(peer, &limits)
                    .await
                    .map_err(|error| error.to_string())
            })
        })
        .collect();
    let mut failures = Vec::new();
    for call in calls {
        match call.await.unwrap() {
            Ok(QuotaDecision::Allowed) => {}
            other => failures.push(format!("{other:?}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures: {:?}",
        failures.len(),
        &failures[..failures.len().min(3)]
    );
}
