//! Redis Streams as an event broker, through `fox-redis`.
//!
//! [`RedisStreamPublisher`] appends envelopes to a stream (for example from
//! the outbox relay); [`RedisStreamConsumer`] reads them with a consumer
//! group, hands each one to an [`EventBus`] and acknowledges it only after
//! every subscriber handled or dead-lettered it. Entries that a crashed
//! consumer left unacknowledged are claimed by the others after
//! `claim_idle`. Delivery is at least once.
//!
//! ```no_run
//! # async fn demo(redis: fox_redis::Redis, bus: fox_events::EventBus) -> Result<(), fox_events::EventError> {
//! use fox_events::redis::{RedisStreamConsumer, RedisStreamPublisher, StreamConsumerConfig};
//!
//! let publisher = RedisStreamPublisher::new(redis.clone(), "events", 100_000)?;
//! let consumer = RedisStreamConsumer::new(
//!     redis,
//!     bus,
//!     StreamConsumerConfig::new("events", "billing", "billing-1"),
//! )
//! .await?;
//! tokio::spawn(consumer.run(std::future::pending()));
//! # let _ = publisher; Ok(()) }
//! ```

use crate::{BoxFuture, Envelope, EventBus, EventError, Publisher, TARGET};
use fox_redis::{Redis, RedisError, StreamConsumer, StreamEntry};
use futures_util::FutureExt;
use std::{future::Future, time::Duration};
use tracing::Instrument;

fn backend(error: RedisError) -> EventError {
    EventError::Backend(Box::new(error))
}

/// Publishes envelopes to a Redis stream (`XADD`), trimmed to about
/// `max_len` entries. Each entry holds the fields `id`, `name`, `version`,
/// `occurred_at_ms` and `payload` (JSON). `XADD` is never retried, so on an
/// error the entry may or may not exist; publishing again can duplicate it,
/// which consumers absorb by envelope id.
#[derive(Clone, Debug)]
pub struct RedisStreamPublisher {
    redis: Redis,
    stream: String,
    max_len: usize,
}

impl RedisStreamPublisher {
    /// Publish to `stream` (namespaced by the client's key prefix).
    pub fn new(redis: Redis, stream: &str, max_len: usize) -> Result<Self, EventError> {
        if stream.is_empty() || stream.len() > 512 || stream.chars().any(char::is_control) {
            return Err(EventError::Invalid(
                "stream names are 1-512 bytes without control characters",
            ));
        }
        if max_len == 0 {
            return Err(EventError::Invalid("max_len must be at least 1"));
        }
        Ok(Self {
            redis,
            stream: stream.to_owned(),
            max_len,
        })
    }
}

impl Publisher for RedisStreamPublisher {
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>> {
        let span = tracing::info_span!(
            target: "fox::events",
            "messaging",
            otel.kind = "producer",
            otel.name = "send",
            messaging.system = "redis",
            messaging.operation.type = "send",
            messaging.operation.name = "xadd",
            messaging.destination.name = %self.stream,
            messaging.message.id = %envelope.id,
            error.type = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        Box::pin(
            async move {
                envelope.validate()?;
                let payload =
                    serde_json::to_vec(&envelope.payload).map_err(EventError::Serialization)?;
                let version = envelope.version.to_string();
                let occurred = envelope.occurred_at_ms.to_string();
                self.redis
                    .stream_add(
                        &self.stream,
                        &[
                            ("id", envelope.id.as_bytes()),
                            ("name", envelope.name.as_bytes()),
                            ("version", version.as_bytes()),
                            ("occurred_at_ms", occurred.as_bytes()),
                            ("payload", &payload),
                        ],
                        self.max_len,
                    )
                    .await
                    .map(drop)
                    .map_err(backend)
            }
            .instrument(span.clone())
            .map(move |outcome| {
                if let Err(error) = &outcome {
                    span.record("error.type", error.kind());
                    span.record("otel.status_code", "ERROR");
                }
                outcome
            }),
        )
    }
}

fn decode(entry: &StreamEntry) -> Option<Envelope> {
    let text = |field: &str| {
        entry
            .fields
            .get(field)
            .and_then(|value| std::str::from_utf8(value).ok())
    };
    let envelope = Envelope {
        id: text("id")?.to_owned(),
        name: text("name")?.to_owned(),
        version: text("version")?.parse().ok()?,
        occurred_at_ms: text("occurred_at_ms")?.parse().ok()?,
        payload: serde_json::from_slice(entry.fields.get("payload")?).ok()?,
    };
    envelope.validate().ok().map(|()| envelope)
}

/// Settings of a [`RedisStreamConsumer`].
#[derive(Clone, Debug)]
pub struct StreamConsumerConfig {
    /// The stream (namespaced by the client's key prefix).
    pub stream: String,
    /// The consumer group, shared by every instance of one service.
    pub group: String,
    /// This instance's name in the group; keep it stable across restarts so
    /// it re-reads its own pending entries first.
    pub consumer: String,
    /// Entries read per batch, 1 – 10,000.
    pub batch_size: usize,
    /// How long a read waits for new entries: 1 ms – 60 s. Zero is rejected,
    /// since the consumer would poll Redis in a tight loop.
    pub block: Duration,
    /// Claim entries other consumers left unacknowledged this long.
    pub claim_idle: Duration,
    /// Wait after a Redis error before trying again.
    pub error_backoff: Duration,
}

impl StreamConsumerConfig {
    /// Defaults: batches of 64, 5 s blocking reads, claim after 60 s idle,
    /// 1 s pause after errors.
    pub fn new(stream: &str, group: &str, consumer: &str) -> Self {
        Self {
            stream: stream.to_owned(),
            group: group.to_owned(),
            consumer: consumer.to_owned(),
            batch_size: 64,
            block: Duration::from_secs(5),
            claim_idle: Duration::from_secs(60),
            error_backoff: Duration::from_secs(1),
        }
    }

    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        if !(1..=fox_redis::MAX_BATCH).contains(&self.batch_size) {
            return Err(EventError::Invalid("batch_size must be 1-10000"));
        }
        if self.block < Duration::from_millis(1) || self.block > fox_redis::MAX_BLOCK {
            return Err(EventError::Invalid("block must be 1 ms - 60 s"));
        }
        if self.error_backoff.is_zero() || self.error_backoff > Duration::from_secs(3600) {
            return Err(EventError::Invalid("error_backoff must be 1 ms - 1 h"));
        }
        Ok(())
    }
}

/// Feeds a Redis consumer group into an [`EventBus`].
pub struct RedisStreamConsumer {
    bus: EventBus,
    config: StreamConsumerConfig,
    reader: StreamConsumer,
}

impl std::fmt::Debug for RedisStreamConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisStreamConsumer")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl RedisStreamConsumer {
    /// Create the consumer group if needed and prepare the reader.
    pub async fn new(
        redis: Redis,
        bus: EventBus,
        config: StreamConsumerConfig,
    ) -> Result<Self, EventError> {
        config.validate()?;
        redis
            .stream_group(&config.stream, &config.group)
            .await
            .map_err(backend)?;
        let reader = redis
            .stream_consumer(&config.stream, &config.group, &config.consumer)
            .map_err(backend)?;
        Ok(Self {
            bus,
            config,
            reader,
        })
    }

    /// Read, deliver and acknowledge one batch: stale entries of other
    /// consumers first, then this consumer's own. Returns how many entries
    /// were acknowledged. An entry whose delivery was interrupted (bus
    /// shutdown) stays pending and is read again later.
    pub async fn poll_once(&mut self) -> Result<usize, EventError> {
        let mut entries = self
            .reader
            .claim_stale(self.config.claim_idle, self.config.batch_size)
            .await
            .map_err(backend)?;
        if entries.is_empty() {
            entries = self
                .reader
                .read(self.config.batch_size, self.config.block)
                .await
                .map_err(backend)?;
        }
        let mut done = Vec::with_capacity(entries.len());
        for entry in &entries {
            let span = tracing::info_span!(
                target: "fox::events",
                "messaging",
                otel.kind = "consumer",
                otel.name = "receive",
                messaging.system = "redis",
                messaging.operation.type = "receive",
                messaging.operation.name = "xreadgroup",
                messaging.destination.name = %self.config.stream,
                messaging.consumer.group.name = %self.config.group,
                messaging.message.id = tracing::field::Empty,
                error.type = tracing::field::Empty,
                otel.status_code = tracing::field::Empty,
            );
            let Some(envelope) = decode(entry) else {
                // A malformed entry can never be handled: drop it.
                span.record("error.type", "decode");
                span.record("otel.status_code", "ERROR");
                tracing::warn!(target: TARGET, "acknowledged an unreadable stream entry");
                done.push(entry.id.as_str());
                continue;
            };
            span.record("messaging.message.id", envelope.id.as_str());
            match self.bus.deliver(envelope).instrument(span.clone()).await {
                Ok(_) => done.push(entry.id.as_str()),
                Err(error) => {
                    span.record("error.type", error.kind());
                    span.record("otel.status_code", "ERROR");
                    if matches!(error, EventError::Closed | EventError::Interrupted) {
                        break;
                    }
                }
            }
        }
        let acked = done.len();
        self.reader.ack(&done).await.map_err(backend)?;
        Ok(acked)
    }

    /// Consume until `shutdown` completes or the bus closes. Shutdown is
    /// checked between batches, so the batch in progress is delivered and
    /// acknowledged first (a blocking read may delay it by up to `block`).
    /// Redis errors are logged and retried after `error_backoff`.
    pub async fn run(mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            if (&mut shutdown).now_or_never().is_some() || self.bus.is_closed() {
                return;
            }
            if let Err(error) = self.poll_once().await {
                tracing::warn!(
                    target: TARGET,
                    error_type = error.kind(),
                    "redis stream consumer batch failed"
                );
                tokio::select! {
                    () = &mut shutdown => return,
                    () = tokio::time::sleep(self.config.error_backoff) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumer_settings_reject_a_zero_block() {
        let config = StreamConsumerConfig::new("events", "billing", "b-1");
        config.validate().unwrap();
        for block in [
            Duration::ZERO,
            Duration::from_micros(500),
            Duration::from_secs(61),
        ] {
            let config = StreamConsumerConfig {
                block,
                ..config.clone()
            };
            assert!(config.validate().is_err(), "{block:?}");
        }
    }
}
