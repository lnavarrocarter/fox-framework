//! Redis for Fox applications: a typed JSON cache with TTLs, a shared
//! [`QuotaStore`] for the core peer-IP [`RateLimiter`], and bounded pub/sub.
//!
//! Every command runs through the core [`resilience`] policies (a per-command
//! timeout, a bulkhead and retries for idempotent commands only), inside a
//! `tracing` span that follows the Fox telemetry conventions, and the client
//! provides a [`HealthCheck`] for the readiness endpoint. Configuration is
//! explicit: nothing is read from the environment.
//!
//! [`RateLimiter`]: fox_framework::web::RateLimiter
//!
//! ```no_run
//! use fox_redis::{Redis, RedisConfig};
//! use std::time::Duration;
//!
//! # async fn example() -> Result<(), fox_redis::RedisError> {
//! let redis = Redis::connect(RedisConfig::new("redis://127.0.0.1:6379", "app:")).await?;
//! redis.set("greeting", &"hello", Duration::from_secs(60)).await?;
//! let cached: Option<String> = redis.get("greeting").await?;
//! assert_eq!(cached.as_deref(), Some("hello"));
//! # Ok(())
//! # }
//! ```

use fox_framework::{
    health::{CheckFuture, HealthCheck},
    resilience::{Bulkhead, BulkheadConfig, Resilience, ResilienceError, Retry, RetryConfig},
    web::{QuotaDecision, QuotaFuture, QuotaStore, RateLimitConfig},
};
use futures_util::StreamExt;
use redis::{
    Client, Cmd, FromRedisValue, Script,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    error::Error as StdError,
    fmt,
    future::Future,
    net::IpAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tracing::Instrument;

#[cfg(feature = "plugin")]
pub mod plugin;
#[cfg(feature = "rooms")]
mod rooms;
#[cfg(feature = "sessions")]
mod sessions;
mod streams;

#[cfg(feature = "rooms")]
pub use rooms::RedisRoomBackplane;
#[cfg(feature = "sessions")]
pub use sessions::{DEFAULT_SESSIONS_PER_USER, MAX_SESSIONS_PER_USER, RedisSessionStore};
pub use streams::{MAX_BATCH, MAX_BLOCK, StreamConsumer, StreamEntry};

/// `tracing` target of every span and event emitted by this crate.
pub const TARGET: &str = "fox::redis";

/// Longest accepted TTL for cache entries: 365 days.
pub const MAX_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

const MAX_KEY_BYTES: usize = 512;
const MAX_PREFIX_BYTES: usize = 64;
const MAX_VALUE_BYTES: usize = 512 * 1024 * 1024;
const MAX_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_SUBSCRIPTION_BUFFER: usize = 1_000_000;
const MAX_CHANNELS: usize = 1024;

/// Longest time an idle rate-limit bucket is kept: 30 days. A bucket idle for
/// longer than it takes to refill is full anyway; with slower refill rates an
/// expired bucket restarts full.
pub const MAX_BUCKET_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Integer PEXPIRE for a bucket: the full-refill time plus one second, capped
/// at [`MAX_BUCKET_TTL`].
fn bucket_ttl_millis(config: &RateLimitConfig) -> u64 {
    let cap = MAX_BUCKET_TTL.as_millis() as f64;
    let refill = f64::from(config.capacity) / config.refill_per_second * 1000.0 + 1000.0;
    // NaN and infinities cannot come from a validated limiter, but stay safe.
    let millis = if refill.is_finite() {
        refill.ceil().min(cap)
    } else {
        cap
    };
    millis.max(1.0) as u64
}

/// Explicit client configuration. Build it with [`RedisConfig::new`] and
/// adjust fields; [`Redis::connect`] validates it.
#[derive(Clone)]
pub struct RedisConfig {
    /// `redis://`, `rediss://` (TLS with webpki roots), `redis+unix://` or
    /// `unix://` URL. Credentials in the URL are redacted from `Debug`.
    pub url: String,
    /// Reject any URL that is not `rediss://`.
    pub require_tls: bool,
    /// Namespace prepended to every key and channel: 1–64 bytes of ASCII
    /// letters, digits, `:`, `_`, `.` or `-`, e.g. `app:`.
    pub key_prefix: String,
    /// Deadline to establish (or re-establish) the connection; 1 ms – 60 s.
    pub connect_timeout: Duration,
    /// Deadline of each command attempt; 1 ms – 60 s.
    pub command_timeout: Duration,
    /// Reconnection attempts of the multiplexed connection after it drops.
    pub reconnect_retries: usize,
    /// Largest cache value or pub/sub payload, in bytes; 1 – 512 MiB.
    pub max_value_bytes: usize,
    /// Retries for idempotent commands (`GET`, `SET`, `DEL`, `PING`). Token
    /// consumption and `PUBLISH` never retry.
    pub retry: RetryConfig,
    /// Bound on commands in flight at once over the shared connection.
    /// Defaults to 256 running plus 4096 queued for up to 1 s. A command that
    /// finds both full fails with [`RedisError::Overloaded`]; behind the shared
    /// rate limiter that is a 503, so size `max_concurrent + max_queue` for the
    /// peak number of concurrent requests.
    pub bulkhead: BulkheadConfig,
    /// Messages buffered per subscription before new ones are dropped;
    /// 1 – 1,000,000.
    pub subscription_buffer: usize,
}

impl RedisConfig {
    /// Defaults for everything except the URL and key prefix.
    pub fn new(url: impl Into<String>, key_prefix: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            require_tls: false,
            key_prefix: key_prefix.into(),
            connect_timeout: Duration::from_secs(5),
            command_timeout: Duration::from_secs(2),
            reconnect_retries: 6,
            max_value_bytes: 1024 * 1024,
            retry: RetryConfig {
                max_attempts: 3,
                initial_backoff: Duration::from_millis(50),
                max_backoff: Duration::from_secs(1),
                multiplier: 2.0,
                max_elapsed: Some(Duration::from_secs(5)),
                seed: None,
            },
            // Commands are pipelined on one connection, so a short queue
            // absorbs bursts instead of failing them while Redis is healthy.
            bulkhead: BulkheadConfig {
                max_concurrent: 256,
                max_queue: 4096,
                max_wait: Some(Duration::from_secs(1)),
            },
            subscription_buffer: 1024,
        }
    }

    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), RedisError> {
        let parsed =
            url::Url::parse(&self.url).map_err(|_| RedisError::Config("url is not a valid URL"))?;
        match parsed.scheme() {
            "rediss" => {}
            "redis" | "redis+unix" | "unix" if !self.require_tls => {}
            "redis" | "redis+unix" | "unix" => {
                return Err(RedisError::Config("require_tls needs a rediss:// URL"));
            }
            _ => {
                return Err(RedisError::Config(
                    "url scheme must be redis, rediss, redis+unix or unix",
                ));
            }
        }
        valid_prefix(&self.key_prefix)?;
        for (field, value) in [
            (
                "connect_timeout must be between 1 ms and 60 s",
                self.connect_timeout,
            ),
            (
                "command_timeout must be between 1 ms and 60 s",
                self.command_timeout,
            ),
        ] {
            if value < Duration::from_millis(1) || value > MAX_TIMEOUT {
                return Err(RedisError::Config(field));
            }
        }
        if self.reconnect_retries > 100 {
            return Err(RedisError::Config("reconnect_retries must be at most 100"));
        }
        if self.max_value_bytes == 0 || self.max_value_bytes > MAX_VALUE_BYTES {
            return Err(RedisError::Config(
                "max_value_bytes must be between 1 and 512 MiB",
            ));
        }
        if self.subscription_buffer == 0 || self.subscription_buffer > MAX_SUBSCRIPTION_BUFFER {
            return Err(RedisError::Config(
                "subscription_buffer must be between 1 and 1000000",
            ));
        }
        self.retry
            .validate()
            .map_err(|_| RedisError::Config("retry policy is out of range"))?;
        self.bulkhead
            .validate()
            .map_err(|_| RedisError::Config("bulkhead policy is out of range"))?;
        Ok(())
    }

    /// The URL with any password replaced by `***`.
    pub fn redacted_url(&self) -> String {
        redact(&self.url)
    }
}

impl fmt::Debug for RedisConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisConfig")
            .field("url", &self.redacted_url())
            .field("require_tls", &self.require_tls)
            .field("key_prefix", &self.key_prefix)
            .field("connect_timeout", &self.connect_timeout)
            .field("command_timeout", &self.command_timeout)
            .field("reconnect_retries", &self.reconnect_retries)
            .field("max_value_bytes", &self.max_value_bytes)
            .field("retry", &self.retry)
            .field("bulkhead", &self.bulkhead)
            .field("subscription_buffer", &self.subscription_buffer)
            .finish()
    }
}

/// URL query keys whose values are shown in `Debug`; every other value is
/// masked.
const SAFE_QUERY_KEYS: &[&str] = &["db", "protocol", "insecure"];

fn redact(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) => {
            if parsed.password().is_some() {
                let _ = parsed.set_password(Some("***"));
            }
            // Credentials may also travel as query parameters (`?pass=`,
            // `?user=`, `?password=` on unix-socket URLs). Keep only values of
            // keys known to be harmless and mask everything else.
            if parsed.query().is_some() {
                let pairs: Vec<(String, String)> = parsed
                    .query_pairs()
                    .map(|(key, value)| {
                        let value = if SAFE_QUERY_KEYS.contains(&key.as_ref()) {
                            value.into_owned()
                        } else {
                            "***".to_owned()
                        };
                        (key.into_owned(), value)
                    })
                    .collect();
                parsed.query_pairs_mut().clear().extend_pairs(pairs);
            }
            parsed.to_string()
        }
        Err(_) => "<invalid url>".to_owned(),
    }
}

fn valid_prefix(prefix: &str) -> Result<(), RedisError> {
    if prefix.is_empty()
        || prefix.len() > MAX_PREFIX_BYTES
        || !prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'.' | b'-'))
    {
        return Err(RedisError::Config(
            "key_prefix must be 1-64 bytes of ASCII letters, digits, ':', '_', '.' or '-'",
        ));
    }
    Ok(())
}

/// Why a Redis operation failed. Messages never include the URL, keys or
/// values.
#[derive(Debug)]
#[non_exhaustive]
pub enum RedisError {
    /// The configuration or an argument is out of range.
    Config(&'static str),
    /// [`Redis::close`] was called.
    Closed,
    /// The command did not finish within `command_timeout`.
    Timeout,
    /// The bulkhead had no free slot.
    Overloaded,
    /// A value or payload exceeds `max_value_bytes`.
    TooLarge {
        /// Size of the rejected value.
        bytes: usize,
        /// The configured limit.
        limit: usize,
    },
    /// A value could not be encoded or decoded as JSON.
    Serialization(serde_json::Error),
    /// The server or the connection reported an error.
    Redis(redis::RedisError),
}

impl fmt::Display for RedisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "invalid redis configuration: {message}"),
            Self::Closed => f.write_str("redis client is closed"),
            Self::Timeout => f.write_str("redis command timed out"),
            Self::Overloaded => f.write_str("too many redis commands in flight"),
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "redis value of {bytes} bytes exceeds the {limit}-byte limit"
                )
            }
            Self::Serialization(_) => f.write_str("redis value is not valid JSON for this type"),
            Self::Redis(error) => write!(f, "redis error: {:?}", error.kind()),
        }
    }
}

impl StdError for RedisError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Serialization(error) => Some(error),
            Self::Redis(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ResilienceError<RedisError>> for RedisError {
    fn from(error: ResilienceError<RedisError>) -> Self {
        match error {
            ResilienceError::Timeout => Self::Timeout,
            ResilienceError::CircuitOpen | ResilienceError::BulkheadFull => Self::Overloaded,
            ResilienceError::Inner(error) => error,
            ResilienceError::RetriesExhausted { last, .. } => Self::from(*last),
        }
    }
}

/// Atomic token bucket. Uses the server clock, so every process agrees on
/// time; idle buckets expire once they would be full again.
const TOKEN_BUCKET: &str = r#"
local capacity = tonumber(ARGV[1])
local rate = tonumber(ARGV[2])
local clock = redis.call('TIME')
local now = tonumber(clock[1]) + tonumber(clock[2]) / 1000000
local state = redis.call('HMGET', KEYS[1], 'tokens', 'at')
local tokens = tonumber(state[1])
local at = tonumber(state[2])
if tokens == nil or at == nil then
  tokens = capacity
  at = now
end
if now > at then
  tokens = math.min(capacity, tokens + (now - at) * rate)
end
local allowed = 0
local retry = 0
if tokens >= 1 then
  tokens = tokens - 1
  allowed = 1
else
  retry = math.max(1, math.ceil((1 - tokens) / rate))
end
redis.call('HSET', KEYS[1], 'tokens', tostring(tokens), 'at', tostring(now))
redis.call('PEXPIRE', KEYS[1], ARGV[3])
return {allowed, retry}
"#;

struct Inner {
    config: RedisConfig,
    client: Client,
    manager: ConnectionManager,
    policy: Resilience,
    closed: AtomicBool,
    stop: watch::Sender<bool>,
    token_bucket: Script,
    address: String,
    port: Option<u16>,
}

/// A Redis client over one multiplexed, auto-reconnecting connection. Cheap
/// to clone; clones share the connection, policies and lifecycle.
#[derive(Clone)]
pub struct Redis(Arc<Inner>);

impl fmt::Debug for Redis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redis")
            .field("config", &self.0.config)
            .field("closed", &self.0.closed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Redis {
    /// Validate `config` and open the connection.
    pub async fn connect(config: RedisConfig) -> Result<Self, RedisError> {
        config.validate()?;
        let client = Client::open(config.url.as_str()).map_err(RedisError::Redis)?;
        let manager_config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(config.connect_timeout))
            .set_response_timeout(Some(config.command_timeout))
            .set_number_of_retries(config.reconnect_retries);
        let manager = tokio::time::timeout(
            config.connect_timeout,
            client.get_connection_manager_with_config(manager_config),
        )
        .await
        .map_err(|_| RedisError::Timeout)?
        .map_err(RedisError::Redis)?;
        let policy = Resilience::new("redis")
            .timeout(config.command_timeout)
            .map_err(|_| RedisError::Config("command_timeout is out of range"))?
            .retry(
                Retry::new(config.retry.clone())
                    .map_err(|_| RedisError::Config("retry policy is out of range"))?,
            )
            .bulkhead(
                Bulkhead::new("redis", config.bulkhead.clone())
                    .map_err(|_| RedisError::Config("bulkhead policy is out of range"))?,
            );
        let parsed = url::Url::parse(&config.url).ok();
        let (address, port) = match &parsed {
            Some(url) if url.scheme().contains("unix") => ("unix".to_owned(), None),
            Some(url) => (
                url.host_str().unwrap_or("unknown").to_owned(),
                Some(url.port().unwrap_or(6379)),
            ),
            None => ("unknown".to_owned(), None),
        };
        let (stop, _) = watch::channel(false);
        Ok(Self(Arc::new(Inner {
            config,
            client,
            manager,
            policy,
            closed: AtomicBool::new(false),
            stop,
            token_bucket: Script::new(TOKEN_BUCKET),
            address,
            port,
        })))
    }

    /// The validated configuration.
    pub fn config(&self) -> &RedisConfig {
        &self.0.config
    }

    /// Stop accepting commands and end every subscription. In-flight commands
    /// finish; the connection closes when the last clone is dropped.
    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        self.0.stop.send_replace(true);
    }

    /// Whether [`Redis::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }

    /// Read and decode a cached JSON value. `None` when the key is absent or
    /// expired.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, RedisError> {
        let key = self.namespaced("c:", key)?;
        let bytes: Option<Vec<u8>> = self.run("GET", true, redis::cmd("GET").arg(&key)).await?;
        match bytes {
            None => Ok(None),
            Some(bytes) => {
                self.check_size(bytes.len())?;
                serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(RedisError::Serialization)
            }
        }
    }

    /// Store `value` as JSON for `ttl` (1 ms – 365 days), replacing any
    /// previous value.
    pub async fn set<T: Serialize + ?Sized>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let key = self.namespaced("c:", key)?;
        if ttl < Duration::from_millis(1) || ttl > MAX_TTL {
            return Err(RedisError::Config("ttl must be between 1 ms and 365 days"));
        }
        let bytes = serde_json::to_vec(value).map_err(RedisError::Serialization)?;
        self.check_size(bytes.len())?;
        let millis = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        let _: () = self
            .run(
                "SET",
                true,
                redis::cmd("SET").arg(&key).arg(bytes).arg("PX").arg(millis),
            )
            .await?;
        Ok(())
    }

    /// Remove a cached value. Returns whether it existed.
    pub async fn delete(&self, key: &str) -> Result<bool, RedisError> {
        let key = self.namespaced("c:", key)?;
        let removed: u64 = self.run("DEL", true, redis::cmd("DEL").arg(&key)).await?;
        Ok(removed > 0)
    }

    /// Publish `message` as JSON on `channel` (namespaced). Returns how many
    /// subscribers received it. Never retried, so a message is sent at most
    /// once per call.
    pub async fn publish<T: Serialize + ?Sized>(
        &self,
        channel: &str,
        message: &T,
    ) -> Result<u64, RedisError> {
        let channel = self.namespaced("ch:", channel)?;
        let bytes = serde_json::to_vec(message).map_err(RedisError::Serialization)?;
        self.check_size(bytes.len())?;
        self.run(
            "PUBLISH",
            false,
            redis::cmd("PUBLISH").arg(&channel).arg(bytes),
        )
        .await
    }

    /// Subscribe to up to 1024 channels on a dedicated connection. Messages
    /// are buffered up to `subscription_buffer`; when the buffer is full, or a
    /// payload exceeds `max_value_bytes`, the message is dropped and counted
    /// in [`Subscription::dropped`]. The subscription ends (yields `None`)
    /// when the connection drops or the client is closed; resubscribe to
    /// continue.
    pub async fn subscribe(&self, channels: &[&str]) -> Result<Subscription, RedisError> {
        if self.is_closed() {
            return Err(RedisError::Closed);
        }
        if channels.is_empty() || channels.len() > MAX_CHANNELS {
            return Err(RedisError::Config("subscribe needs 1 to 1024 channels"));
        }
        let names = channels
            .iter()
            .map(|channel| self.namespaced("ch:", channel))
            .collect::<Result<Vec<_>, _>>()?;
        let span = self.span("SUBSCRIBE");
        let connect = async {
            let mut pubsub = self.0.client.get_async_pubsub().await?;
            for name in &names {
                pubsub.subscribe(name).await?;
            }
            Ok::<_, redis::RedisError>(pubsub)
        };
        let pubsub = match tokio::time::timeout(
            self.0.config.connect_timeout,
            connect.instrument(span.clone()),
        )
        .await
        {
            Ok(Ok(pubsub)) => pubsub,
            Ok(Err(error)) => {
                failed(&span, "redis");
                return Err(RedisError::Redis(error));
            }
            Err(_) => {
                failed(&span, "timeout");
                return Err(RedisError::Timeout);
            }
        };
        let (sender, receiver) = mpsc::channel(self.0.config.subscription_buffer);
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = dropped.clone();
        let mut stop = self.0.stop.subscribe();
        let prefix = format!("{}ch:", self.0.config.key_prefix);
        let limit = self.0.config.max_value_bytes;
        let task = tokio::spawn(async move {
            let mut messages = pubsub.into_on_message();
            // The subscription owns its connection. It ends on an explicit
            // `close()`, not when the last client handle is dropped (which
            // only closes the watch channel).
            let mut watching = true;
            loop {
                tokio::select! {
                    changed = stop.wait_for(|stopped| *stopped), if watching => {
                        if changed.is_ok() {
                            break;
                        }
                        watching = false;
                    }
                    next = messages.next() => {
                        let Some(message) = next else { break };
                        let payload = message.get_payload_bytes();
                        let Some(channel) = message.get_channel_name().strip_prefix(&prefix) else {
                            continue;
                        };
                        if payload.len() > limit {
                            counter.fetch_add(1, Ordering::Relaxed);
                            tracing::warn!(target: TARGET, "dropped an oversized pub/sub message");
                            continue;
                        }
                        let message = Message { channel: channel.to_owned(), payload: payload.to_vec() };
                        match sender.try_send(message) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                counter.fetch_add(1, Ordering::Relaxed);
                                tracing::warn!(target: TARGET, "subscription buffer full; dropped a message");
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        }
                    }
                }
            }
        });
        Ok(Subscription {
            receiver,
            dropped,
            task,
        })
    }

    /// A [`QuotaStore`] that keeps the core rate limiter's token buckets in
    /// Redis, so every process sharing this server enforces one quota per
    /// peer IP.
    pub fn quota_store(&self) -> RedisQuotaStore {
        RedisQuotaStore(self.clone())
    }

    /// A readiness check that sends `PING`. Required by default and named
    /// `redis`.
    pub fn health_check(&self) -> RedisHealth {
        RedisHealth {
            redis: self.clone(),
            name: "redis".to_owned(),
            required: true,
            timeout: self.0.config.command_timeout,
        }
    }

    async fn ping(&self) -> Result<(), RedisError> {
        let reply: String = self.run("PING", false, &mut redis::cmd("PING")).await?;
        if reply == "PONG" {
            Ok(())
        } else {
            Err(RedisError::Config("unexpected PING reply"))
        }
    }

    async fn admit(
        &self,
        peer: IpAddr,
        config: &RateLimitConfig,
    ) -> Result<QuotaDecision, RedisError> {
        let key = self.namespaced("q:", &peer.to_string())?;
        let ttl = bucket_ttl_millis(config);
        let span = self.span("EVALSHA");
        let script = &self.0.token_bucket;
        let manager = self.0.manager.clone();
        let call = self.guarded(false, || {
            let mut manager = manager.clone();
            let mut invocation = script.prepare_invoke();
            invocation
                .key(&key)
                .arg(config.capacity)
                .arg(config.refill_per_second)
                .arg(ttl);
            async move {
                invocation
                    .invoke_async::<(u8, u64)>(&mut manager)
                    .await
                    .map_err(RedisError::Redis)
            }
        });
        let (allowed, retry) = record(&span, call.instrument(span.clone()).await)?;
        Ok(if allowed == 1 {
            QuotaDecision::Allowed
        } else {
            QuotaDecision::Limited {
                retry_after_seconds: retry.max(1),
            }
        })
    }

    async fn run<T: FromRedisValue + Send>(
        &self,
        operation: &'static str,
        idempotent: bool,
        command: &mut Cmd,
    ) -> Result<T, RedisError> {
        let span = self.span(operation);
        let manager = self.0.manager.clone();
        let command = command.clone();
        let call = self.guarded(idempotent, || {
            let mut manager = manager.clone();
            let command = command.clone();
            async move {
                command
                    .query_async::<T>(&mut manager)
                    .await
                    .map_err(RedisError::Redis)
            }
        });
        record(&span, call.instrument(span.clone()).await)
    }

    async fn guarded<T, F, Fut>(&self, idempotent: bool, operation: F) -> Result<T, RedisError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, RedisError>>,
    {
        if self.is_closed() {
            return Err(RedisError::Closed);
        }
        let outcome = if idempotent {
            // Retry transport failures and timeouts, never server-side
            // rejections such as WRONGTYPE.
            self.0
                .policy
                .call_classified(
                    |failure| match failure {
                        fox_framework::resilience::Failure::Timeout => true,
                        fox_framework::resilience::Failure::Inner(RedisError::Redis(error)) => {
                            error.is_io_error()
                                || error.is_connection_dropped()
                                || error.is_timeout()
                        }
                        fox_framework::resilience::Failure::Inner(_) => false,
                    },
                    operation,
                )
                .await
        } else {
            self.0.policy.call(operation).await
        };
        outcome.map_err(RedisError::from)
    }

    fn span(&self, operation: &'static str) -> tracing::Span {
        let span = tracing::info_span!(
            target: "fox::redis",
            "db.redis",
            otel.kind = "client",
            otel.name = operation,
            db.system = "redis",
            db.system.name = "redis",
            db.operation.name = operation,
            server.address = %self.0.address,
            server.port = tracing::field::Empty,
            error.type = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        if let Some(port) = self.0.port {
            span.record("server.port", port);
        }
        span
    }

    fn namespaced(&self, kind: &str, name: &str) -> Result<String, RedisError> {
        namespaced(&self.0.config.key_prefix, kind, name)
    }

    fn check_size(&self, bytes: usize) -> Result<(), RedisError> {
        let limit = self.0.config.max_value_bytes;
        if bytes > limit {
            Err(RedisError::TooLarge { bytes, limit })
        } else {
            Ok(())
        }
    }
}

fn namespaced(prefix: &str, kind: &str, name: &str) -> Result<String, RedisError> {
    if name.is_empty() || name.len() > MAX_KEY_BYTES || name.chars().any(char::is_control) {
        return Err(RedisError::Config(
            "keys and channels must be 1-512 bytes without control characters",
        ));
    }
    Ok(format!("{prefix}{kind}{name}"))
}

fn failed(span: &tracing::Span, kind: &'static str) {
    span.record("error.type", kind);
    span.record("otel.status_code", "ERROR");
}

fn record<T>(span: &tracing::Span, outcome: Result<T, RedisError>) -> Result<T, RedisError> {
    if let Err(error) = &outcome {
        failed(
            span,
            match error {
                RedisError::Timeout => "timeout",
                RedisError::Overloaded => "overloaded",
                RedisError::Closed => "closed",
                _ => "redis",
            },
        );
    }
    outcome
}

/// A message received by a [`Subscription`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// The channel name, without the key prefix.
    pub channel: String,
    /// The raw payload (JSON when published with [`Redis::publish`]).
    pub payload: Vec<u8>,
}

impl Message {
    /// Decode the payload as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, RedisError> {
        serde_json::from_slice(&self.payload).map_err(RedisError::Serialization)
    }
}

/// Messages from [`Redis::subscribe`]. Dropping it unsubscribes.
#[derive(Debug)]
pub struct Subscription {
    receiver: mpsc::Receiver<Message>,
    dropped: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl Subscription {
    /// The next message, or `None` once the subscription has ended.
    pub async fn recv(&mut self) -> Option<Message> {
        self.receiver.recv().await
    }

    /// Messages dropped because the buffer was full or the payload too large.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl futures_util::Stream for Subscription {
    type Item = Message;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Message>> {
        self.receiver.poll_recv(context)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Redis-backed token buckets for
/// [`RateLimiter::with_store`](fox_framework::web::RateLimiter::with_store).
/// Admission is one atomic script call; it is never retried, so a token is
/// consumed at most once per request. Store errors make the limiter answer 503.
#[derive(Clone, Debug)]
pub struct RedisQuotaStore(Redis);

impl QuotaStore for RedisQuotaStore {
    fn admit<'a>(&'a self, peer: IpAddr, config: &'a RateLimitConfig) -> QuotaFuture<'a> {
        Box::pin(async move { self.0.admit(peer, config).await.map_err(Into::into) })
    }
}

/// `PING` readiness check from [`Redis::health_check`].
#[derive(Clone, Debug)]
pub struct RedisHealth {
    redis: Redis,
    name: String,
    required: bool,
    timeout: Duration,
}

impl RedisHealth {
    /// Report under another name (see the core health naming rules).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Only degrade readiness when Redis is down.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Deadline of one probe; defaults to `command_timeout`.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl HealthCheck for RedisHealth {
    fn name(&self) -> &str {
        &self.name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move { self.redis.ping().await.map_err(Into::into) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate_and_bounds_are_enforced() {
        let config = RedisConfig::new("redis://127.0.0.1:6379", "app:");
        config.validate().unwrap();
        let reject = |change: fn(&mut RedisConfig)| {
            let mut config = RedisConfig::new("redis://127.0.0.1:6379", "app:");
            change(&mut config);
            assert!(config.validate().is_err(), "{config:?}");
        };
        reject(|c| c.url = "http://example.com".into());
        reject(|c| c.url = "not a url".into());
        reject(|c| c.require_tls = true);
        reject(|c| c.key_prefix = String::new());
        reject(|c| c.key_prefix = "has space".into());
        reject(|c| c.key_prefix = "x".repeat(65));
        reject(|c| c.connect_timeout = Duration::ZERO);
        reject(|c| c.command_timeout = Duration::from_secs(61));
        reject(|c| c.reconnect_retries = 101);
        reject(|c| c.max_value_bytes = 0);
        reject(|c| c.subscription_buffer = 0);
        reject(|c| c.retry.max_attempts = 0);
        reject(|c| c.bulkhead.max_concurrent = 0);
        let mut tls = RedisConfig::new("rediss://cache.example:6380", "app:");
        tls.require_tls = true;
        tls.validate().unwrap();
        RedisConfig::new("redis+unix:///run/redis.sock", "app:")
            .validate()
            .unwrap();
    }

    #[test]
    fn credentials_never_appear_in_debug_output() {
        let config = RedisConfig::new(
            "rediss://user:s3cret@cache.example:6380/0?password=other",
            "app:",
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(!debug.contains("other"), "{debug}");
        assert!(debug.contains("user:***@cache.example:6380"), "{debug}");
        assert_eq!(redact("::bad::"), "<invalid url>");
    }

    #[test]
    fn unix_socket_query_credentials_are_masked() {
        let config = RedisConfig::new(
            "redis+unix:///run/redis.sock?db=2&user=alice&pass=s3cret&protocol=resp3",
            "app:",
        );
        let shown = config.redacted_url();
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(!shown.contains("alice"), "{shown}");
        assert!(shown.contains("db=2"), "{shown}");
        assert!(shown.contains("protocol=resp3"), "{shown}");
        assert!(
            shown.contains("pass=***") || shown.contains("pass=%2A%2A%2A"),
            "{shown}"
        );
        let debug = format!("{config:?}");
        assert!(
            !debug.contains("s3cret") && !debug.contains("alice"),
            "{debug}"
        );
    }

    #[test]
    fn bucket_ttl_is_an_integer_capped_at_thirty_days() {
        let normal = RateLimitConfig {
            capacity: 100,
            refill_per_second: 10.0,
            ..RateLimitConfig::default()
        };
        assert_eq!(bucket_ttl_millis(&normal), 11_000);
        let glacial = RateLimitConfig {
            capacity: 1000,
            refill_per_second: 1e-11,
            ..RateLimitConfig::default()
        };
        assert_eq!(
            bucket_ttl_millis(&glacial),
            MAX_BUCKET_TTL.as_millis() as u64
        );
        let infinite = RateLimitConfig {
            refill_per_second: 0.0,
            ..RateLimitConfig::default()
        };
        assert_eq!(
            bucket_ttl_millis(&infinite),
            MAX_BUCKET_TTL.as_millis() as u64
        );
    }

    #[test]
    fn default_bulkhead_queues_bursts() {
        let config = RedisConfig::new("redis://127.0.0.1:6379", "app:");
        assert!(config.bulkhead.max_queue > 0);
        assert!(config.bulkhead.max_wait.is_some());
        config.validate().unwrap();
    }

    #[test]
    fn keys_and_channels_are_namespaced_by_kind() {
        assert_eq!(namespaced("app:", "c:", "user:1").unwrap(), "app:c:user:1");
        assert_eq!(namespaced("app:", "ch:", "news").unwrap(), "app:ch:news");
        assert_eq!(
            namespaced("app:", "q:", "127.0.0.1").unwrap(),
            "app:q:127.0.0.1"
        );
        assert!(namespaced("app:", "c:", "").is_err());
        assert!(namespaced("app:", "c:", "line\nbreak").is_err());
        assert!(namespaced("app:", "c:", &"k".repeat(513)).is_err());
    }

    #[test]
    fn errors_hide_details_and_map_policy_failures() {
        assert!(matches!(
            RedisError::from(ResilienceError::Timeout),
            RedisError::Timeout
        ));
        assert!(matches!(
            RedisError::from(ResilienceError::BulkheadFull),
            RedisError::Overloaded
        ));
        let exhausted = ResilienceError::RetriesExhausted {
            attempts: 3,
            last: Box::new(ResilienceError::Inner(RedisError::Closed)),
        };
        assert!(matches!(RedisError::from(exhausted), RedisError::Closed));
        let large = RedisError::TooLarge {
            bytes: 10,
            limit: 5,
        };
        assert_eq!(
            large.to_string(),
            "redis value of 10 bytes exceeds the 5-byte limit"
        );
    }

    #[test]
    fn token_bucket_script_has_the_expected_shape() {
        // The script is exercised against a real server in the integration
        // tests; here we pin the parts the Rust side depends on.
        assert!(TOKEN_BUCKET.contains("redis.call('TIME')"));
        assert!(TOKEN_BUCKET.contains("return {allowed, retry}"));
        assert!(TOKEN_BUCKET.contains("redis.call('PEXPIRE', KEYS[1], ARGV[3])"));
    }
}
