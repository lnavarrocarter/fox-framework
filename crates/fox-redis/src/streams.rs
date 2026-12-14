//! Redis Streams with consumer groups: append, read, acknowledge and claim.
//!
//! Stream keys are namespaced as `<key_prefix>st:<name>`. Reads block on a
//! dedicated connection per [`StreamConsumer`], so a long `XREADGROUP`
//! never stalls the shared connection used by other commands.

use crate::{Redis, RedisError, failed};
use redis::{
    Value,
    aio::MultiplexedConnection,
    streams::{StreamAutoClaimReply, StreamId, StreamReadReply},
};
use std::{collections::HashMap, fmt, time::Duration};
use tracing::Instrument;

/// Longest block time of one [`StreamConsumer::read`]: 60 s.
pub const MAX_BLOCK: Duration = Duration::from_secs(60);

/// Most entries returned by one read or claim.
pub const MAX_BATCH: usize = 10_000;

/// One stream entry: its id and its fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamEntry {
    /// The entry id assigned by Redis, e.g. `1700000000000-0`.
    pub id: String,
    /// The fields, as raw bytes.
    pub fields: HashMap<String, Vec<u8>>,
}

impl StreamEntry {
    fn from_reply(entry: StreamId) -> Self {
        let fields = entry
            .map
            .into_iter()
            .filter_map(|(name, value)| bytes(value).map(|value| (name, value)))
            .collect();
        Self {
            id: entry.id,
            fields,
        }
    }
}

fn bytes(value: Value) -> Option<Vec<u8>> {
    redis::from_redis_value::<Vec<u8>>(value).ok()
}

impl Redis {
    /// Append an entry to `stream` (namespaced), trimming the stream to
    /// about `max_len` entries (`MAXLEN ~`). Returns the entry id. Never
    /// retried, so a failed call may or may not have appended: give entries
    /// an idempotency key and let consumers deduplicate.
    pub async fn stream_add(
        &self,
        stream: &str,
        fields: &[(&str, &[u8])],
        max_len: usize,
    ) -> Result<String, RedisError> {
        let key = self.namespaced("st:", stream)?;
        if fields.is_empty() || fields.len() > 64 {
            return Err(RedisError::Config("stream entries need 1 to 64 fields"));
        }
        if max_len == 0 {
            return Err(RedisError::Config("stream max_len must be at least 1"));
        }
        self.check_size(
            fields
                .iter()
                .map(|(name, value)| name.len() + value.len())
                .sum(),
        )?;
        let mut command = redis::cmd("XADD");
        command
            .arg(&key)
            .arg("MAXLEN")
            .arg("~")
            .arg(max_len)
            .arg("*");
        for (name, value) in fields {
            command.arg(*name).arg(*value);
        }
        self.run("XADD", false, &mut command).await
    }

    /// Create consumer `group` on `stream` (creating the stream if needed),
    /// starting from the first entry. An existing group is left as is.
    pub async fn stream_group(&self, stream: &str, group: &str) -> Result<(), RedisError> {
        let key = self.namespaced("st:", stream)?;
        check_name(group)?;
        let outcome: Result<(), RedisError> = self
            .run(
                "XGROUP CREATE",
                true,
                redis::cmd("XGROUP")
                    .arg("CREATE")
                    .arg(&key)
                    .arg(group)
                    .arg("0")
                    .arg("MKSTREAM"),
            )
            .await;
        match outcome {
            Err(RedisError::Redis(error)) if error.code() == Some("BUSYGROUP") => Ok(()),
            other => other,
        }
    }

    /// A reader for `consumer` in `group` on `stream`. Create the group with
    /// [`Redis::stream_group`] first.
    pub fn stream_consumer(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
    ) -> Result<StreamConsumer, RedisError> {
        let key = self.namespaced("st:", stream)?;
        check_name(group)?;
        check_name(consumer)?;
        Ok(StreamConsumer {
            redis: self.clone(),
            key,
            group: group.to_owned(),
            consumer: consumer.to_owned(),
            connection: None,
            pending_drained: false,
        })
    }
}

fn check_name(name: &str) -> Result<(), RedisError> {
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        Err(RedisError::Config(
            "group and consumer names must be 1-128 bytes without control characters",
        ))
    } else {
        Ok(())
    }
}

fn check_batch(count: usize) -> Result<(), RedisError> {
    if (1..=MAX_BATCH).contains(&count) {
        Ok(())
    } else {
        Err(RedisError::Config("stream batches hold 1 to 10000 entries"))
    }
}

/// Reads one consumer's entries from a consumer group. Entries stay pending
/// until [`StreamConsumer::ack`]; after a restart the consumer first
/// re-reads its own pending entries, so delivery is at least once.
pub struct StreamConsumer {
    redis: Redis,
    key: String,
    group: String,
    consumer: String,
    connection: Option<MultiplexedConnection>,
    pending_drained: bool,
}

impl fmt::Debug for StreamConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamConsumer")
            .field("group", &self.group)
            .field("consumer", &self.consumer)
            .finish_non_exhaustive()
    }
}

impl StreamConsumer {
    /// Read up to `count` entries, waiting up to `block` (at most
    /// [`MAX_BLOCK`]; zero returns at once) for new ones. Entries this
    /// consumer read before but never acknowledged come first. An empty vector means nothing arrived
    /// in time. Not retried: a transport failure drops the dedicated
    /// connection, and the next call reconnects.
    pub async fn read(
        &mut self,
        count: usize,
        block: Duration,
    ) -> Result<Vec<StreamEntry>, RedisError> {
        check_batch(count)?;
        if block > MAX_BLOCK {
            return Err(RedisError::Config("stream reads block for at most 60 s"));
        }
        if self.redis.is_closed() {
            return Err(RedisError::Closed);
        }
        let span = self.redis.span("XREADGROUP");
        let config = &self.redis.0.config;
        let deadline = config.connect_timeout + block + config.command_timeout;
        let start = if self.pending_drained { ">" } else { "0" };
        let mut command = redis::cmd("XREADGROUP");
        command
            .arg("GROUP")
            .arg(&self.group)
            .arg(&self.consumer)
            .arg("COUNT")
            .arg(count);
        // `BLOCK 0` means "wait forever" to Redis, so a zero `block` sends no
        // BLOCK at all (return at once) and sub-millisecond waits round up.
        if self.pending_drained && !block.is_zero() {
            command.arg("BLOCK").arg((block.as_millis() as u64).max(1));
        }
        command.arg("STREAMS").arg(&self.key).arg(start);
        let client = self.redis.0.client.clone();
        let slot = &mut self.connection;
        let call = async {
            if slot.is_none() {
                *slot = Some(client.get_multiplexed_async_connection().await?);
            }
            let connection = slot.as_mut().expect("connection was just set");
            command
                .query_async::<Option<StreamReadReply>>(connection)
                .await
        };
        let outcome = match tokio::time::timeout(deadline, call.instrument(span.clone())).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(error)) => Err(RedisError::Redis(error)),
            Err(_) => Err(RedisError::Timeout),
        };
        let reply = match outcome {
            Ok(reply) => reply,
            Err(error) => {
                self.connection = None;
                failed(
                    &span,
                    if matches!(error, RedisError::Timeout) {
                        "timeout"
                    } else {
                        "redis"
                    },
                );
                return Err(error);
            }
        };
        let entries: Vec<StreamEntry> = reply
            .map(|reply| reply.keys)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|key| key.ids)
            .map(StreamEntry::from_reply)
            .collect();
        if !self.pending_drained && entries.is_empty() {
            self.pending_drained = true;
        }
        Ok(entries)
    }

    /// Acknowledge entries so they are not delivered again. Idempotent, so
    /// transport failures are retried. Returns how many were pending.
    pub async fn ack(&self, ids: &[&str]) -> Result<u64, RedisError> {
        if ids.is_empty() {
            return Ok(0);
        }
        check_batch(ids.len())?;
        let mut command = redis::cmd("XACK");
        command.arg(&self.key).arg(&self.group).arg(ids);
        self.redis.run("XACK", true, &mut command).await
    }

    /// Take over up to `count` entries that other consumers read but have
    /// not acknowledged for at least `min_idle` (`XAUTOCLAIM`), for example
    /// because they crashed. One pass from the start of the pending list.
    pub async fn claim_stale(
        &self,
        min_idle: Duration,
        count: usize,
    ) -> Result<Vec<StreamEntry>, RedisError> {
        check_batch(count)?;
        let mut command = redis::cmd("XAUTOCLAIM");
        command
            .arg(&self.key)
            .arg(&self.group)
            .arg(&self.consumer)
            .arg(min_idle.as_millis() as u64)
            .arg("0-0")
            .arg("COUNT")
            .arg(count);
        let reply: StreamAutoClaimReply = self.redis.run("XAUTOCLAIM", true, &mut command).await?;
        Ok(reply
            .claimed
            .into_iter()
            .map(StreamEntry::from_reply)
            .collect())
    }
}
