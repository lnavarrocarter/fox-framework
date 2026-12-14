//! A [`RoomBackplane`] over Redis pub/sub, so [`Rooms`] on several
//! instances share broadcasts and presence events.
//!
//! [`Rooms`]: fox_framework::streaming::rooms::Rooms

use crate::{Redis, RedisError, TARGET};
use fox_framework::{
    resilience::{Retry, RetryConfig},
    streaming::rooms::{BackplaneError, BackplaneFuture, BackplaneMessage, RoomBackplane},
};
use std::time::Duration;
use tokio::sync::mpsc;

/// Messages buffered between the Redis subscription and the rooms registry.
const BUFFER: usize = 1024;

/// Fan-out for [`Rooms`] over one Redis pub/sub channel.
///
/// Unlike [`Redis::subscribe`], the subscription behind
/// [`RoomBackplane::subscribe`] survives connection drops: it resubscribes
/// with exponential backoff and full jitter (100 ms up to 10 s by default)
/// until the client is closed or the receiver is dropped. Messages published
/// while disconnected are lost (pub/sub is at most once). Each [`Rooms`]
/// skips messages carrying its own instance id, so local members never see a
/// broadcast twice.
///
/// [`Rooms`]: fox_framework::streaming::rooms::Rooms
///
/// ```no_run
/// use fox_framework::streaming::rooms::{Rooms, RoomsConfig};
/// use fox_redis::{Redis, RedisConfig, RedisRoomBackplane};
/// use std::sync::Arc;
///
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// let redis = Redis::connect(RedisConfig::new("redis://127.0.0.1:6379", "app:")).await?;
/// let rooms = Rooms::new(RoomsConfig::default())?;
/// rooms
///     .attach_backplane(Arc::new(RedisRoomBackplane::new(redis, "rooms")?))
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct RedisRoomBackplane {
    redis: Redis,
    channel: String,
    backoff: RetryConfig,
}

impl RedisRoomBackplane {
    /// A backplane on `channel` (namespaced like every channel of `redis`).
    pub fn new(redis: Redis, channel: &str) -> Result<Self, RedisError> {
        crate::namespaced("", "", channel)?;
        Ok(Self {
            redis,
            channel: channel.to_owned(),
            backoff: RetryConfig {
                max_attempts: 100,
                initial_backoff: Duration::from_millis(100),
                max_backoff: Duration::from_secs(10),
                multiplier: 2.0,
                max_elapsed: None,
                seed: None,
            },
        })
    }

    /// Change the resubscription backoff. Only `initial_backoff`,
    /// `max_backoff`, `multiplier` and `seed` are used: resubscription never
    /// gives up while the client is open.
    pub fn with_backoff(mut self, backoff: RetryConfig) -> Result<Self, RedisError> {
        backoff
            .validate()
            .map_err(|_| RedisError::Config("invalid backplane backoff"))?;
        self.backoff = backoff;
        Ok(self)
    }
}

impl RoomBackplane for RedisRoomBackplane {
    fn publish(
        &self,
        message: BackplaneMessage,
    ) -> BackplaneFuture<'_, Result<(), BackplaneError>> {
        Box::pin(async move {
            self.redis
                .publish(&self.channel, &message)
                .await
                .map(drop)
                .map_err(|error| {
                    tracing::warn!(target: TARGET, error = %error, "room backplane publish failed");
                    BackplaneError
                })
        })
    }

    fn subscribe(
        &self,
    ) -> BackplaneFuture<'_, Result<mpsc::Receiver<BackplaneMessage>, BackplaneError>> {
        Box::pin(async move {
            // The first subscription must succeed, so misconfiguration shows
            // up at startup instead of as a silent retry loop.
            let first = self
                .redis
                .subscribe(&[&self.channel])
                .await
                .map_err(|error| {
                    tracing::warn!(target: TARGET, error = %error, "room backplane subscribe failed");
                    BackplaneError
                })?;
            let retry = Retry::new(self.backoff.clone()).map_err(|_| BackplaneError)?;
            let (sender, receiver) = mpsc::channel(BUFFER);
            let redis = self.redis.clone();
            let channel = self.channel.clone();
            tokio::spawn(async move {
                let mut subscription = Some(first);
                let mut failures = 0u32;
                loop {
                    if let Some(mut current) = subscription.take() {
                        loop {
                            let next = tokio::select! {
                                next = current.recv() => next,
                                () = sender.closed() => return,
                            };
                            let Some(message) = next else { break };
                            // A message proves the subscription is healthy.
                            failures = 0;
                            match message.json::<BackplaneMessage>() {
                                Ok(message) => {
                                    if sender.send(message).await.is_err() {
                                        return;
                                    }
                                }
                                Err(_) => tracing::warn!(
                                    target: TARGET,
                                    "ignored a malformed room backplane message"
                                ),
                            }
                        }
                    }
                    if redis.is_closed() || sender.is_closed() {
                        return;
                    }
                    failures = failures.saturating_add(1);
                    let delay = retry.delay(failures);
                    tracing::warn!(
                        target: TARGET,
                        attempt = failures,
                        delay_ms = delay.as_millis() as u64,
                        "room backplane subscription lost; resubscribing"
                    );
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        () = sender.closed() => return,
                    }
                    match redis.subscribe(&[&channel]).await {
                        Ok(next) => {
                            tracing::info!(target: TARGET, "room backplane resubscribed");
                            subscription = Some(next);
                        }
                        Err(RedisError::Closed) => return,
                        Err(_) => {}
                    }
                }
            });
            Ok(receiver)
        })
    }
}
