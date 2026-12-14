#![cfg(feature = "rooms")]

//! Room backplane tests against a real Redis. They do
//! nothing unless `FOX_IT_REDIS=1`; `FOX_IT_REDIS_URL` overrides
//! `redis://127.0.0.1:6379`. Each test uses its own key prefix.

use fox_redis::{Redis, RedisConfig};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::timeout;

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
async fn room_backplane_fans_out_and_survives_dropped_subscriptions() {
    use fox_framework::streaming::rooms::{Identity, RoomEvent, Rooms, RoomsConfig};
    use fox_redis::RedisRoomBackplane;
    use std::sync::Arc;

    if !enabled() {
        return;
    }
    let config = config("rooms");
    let east_redis = Redis::connect(config.clone()).await.unwrap();
    let west_redis = Redis::connect(config).await.unwrap();
    let east = Rooms::new(RoomsConfig::default()).unwrap();
    let west = Rooms::new(RoomsConfig::default()).unwrap();
    east.attach_backplane(Arc::new(
        RedisRoomBackplane::new(east_redis, "rooms").unwrap(),
    ))
    .await
    .unwrap();
    west.attach_backplane(Arc::new(
        RedisRoomBackplane::new(west_redis, "rooms").unwrap(),
    ))
    .await
    .unwrap();

    let mut ana = east.connect(Identity::user("ana")).unwrap();
    let ben = west.connect(Identity::user("ben")).unwrap();
    ana.join("lobby").unwrap();
    ben.join("lobby").unwrap();
    match timeout(Duration::from_secs(5), ana.recv()).await.unwrap() {
        Some(RoomEvent::Joined { member, .. }) => {
            assert_eq!(member.identity.user.as_deref(), Some("ben"))
        }
        other => panic!("unexpected {other:?}"),
    }
    ben.send("lobby", "hola").await.unwrap();
    match timeout(Duration::from_secs(5), ana.recv()).await.unwrap() {
        Some(RoomEvent::Message { data, .. }) => assert_eq!(&*data, "hola"),
        other => panic!("unexpected {other:?}"),
    }

    // Drop every pub/sub connection on the server, as a failover would.
    let admin = redis::Client::open(url()).unwrap();
    let mut admin = admin.get_multiplexed_async_connection().await.unwrap();
    let killed: u64 = redis::cmd("CLIENT")
        .arg("KILL")
        .arg("TYPE")
        .arg("pubsub")
        .query_async(&mut admin)
        .await
        .unwrap();
    assert!(killed >= 2);

    // The backplanes resubscribe with backoff; keep sending until a message
    // crosses again.
    let mut delivered = false;
    for attempt in 0..100 {
        ben.send("lobby", &format!("again {attempt}")).await.ok();
        if let Ok(Some(RoomEvent::Message { data, .. })) =
            timeout(Duration::from_millis(200), ana.recv()).await
        {
            assert!(data.starts_with("again"));
            delivered = true;
            break;
        }
    }
    assert!(delivered, "the backplane never resubscribed");
    // Ana's own messages never come back to her through Redis.
    while timeout(Duration::from_millis(300), ana.recv())
        .await
        .is_ok()
    {}
    ana.send("lobby", "mine").await.unwrap();
    assert!(
        timeout(Duration::from_millis(500), ana.recv())
            .await
            .is_err()
    );
}
