# Redis: cache, shared rate limiting and pub/sub

[Guide](index.md) | [Español](../es/redis.md)

**Status:** available in the `fox-redis` crate. Tracked in
[#108](https://github.com/lnavarrocarter/fox-framework/issues/108); it follows
the [adapter ADR](adapters.md).

`fox-redis` gives a Fox application three things on one Redis server:

- a typed JSON **cache** with TTLs;
- a **shared quota store** for the core peer-IP [rate limiter](web-controls.md),
  so several processes enforce one quota;
- bounded **pub/sub**, plus a reconnecting backplane for socket
  [rooms](rooms.md) (feature `rooms`).

Auth sessions still live in SQLite: making them pluggable is
[#124](https://github.com/lnavarrocarter/fox-framework/issues/124).

## Connecting

```rust
use fox_redis::{Redis, RedisConfig};
use std::time::Duration;

let mut config = RedisConfig::new("rediss://:password@cache.internal:6380", "shop:");
config.require_tls = true;
config.command_timeout = Duration::from_millis(500);
let redis = Redis::connect(config).await?;
```

Nothing is read from the environment. `RedisConfig::validate` (also run by
`connect`) enforces:

| Field | Default | Bounds |
| --- | --- | --- |
| `url` | — | `redis://`, `rediss://` (TLS), `redis+unix://`, `unix://` |
| `require_tls` | `false` | When `true`, only `rediss://` |
| `key_prefix` | — | 1–64 bytes of `A-Z a-z 0-9 : _ . -` |
| `connect_timeout` | 5 s | 1 ms – 60 s |
| `command_timeout` | 2 s | 1 ms – 60 s, per attempt |
| `reconnect_retries` | 6 | ≤ 100 |
| `max_value_bytes` | 1 MiB | 1 B – 512 MiB, for cache values and messages |
| `retry` | 3 attempts, 50 ms – 1 s backoff, 5 s total | core `RetryConfig` |
| `bulkhead` | 256 concurrent, 4096 queued for up to 1 s | core `BulkheadConfig` |
| `subscription_buffer` | 1024 | 1 – 1,000,000 messages |

In `Debug` and `RedisConfig::redacted_url`, the URL password and every query
value except `db`, `protocol` and `insecure` are replaced by `***`, so
`?pass=` and `?user=` on unix-socket URLs are hidden too. Errors never contain
the URL, keys or values.

**Sizing the bulkhead:** commands are pipelined on one connection, so the
bulkhead limits how many wait for Redis at once. A command that finds both the
running slots and the queue full fails with `RedisError::Overloaded`; behind
the shared rate limiter that is a 503 even while Redis is healthy. Set
`max_concurrent + max_queue` to at least the peak number of concurrent
requests the process serves.

TLS uses `rustls` with the webpki root certificates, as the ADR requires.

### Why the `redis` crate and one multiplexed connection

`fox-redis` uses [`redis`](https://crates.io/crates/redis) 1.x with its
`ConnectionManager`: one multiplexed connection that pipelines concurrent
commands and reconnects on its own. It is the most widely used Rust client,
supports `rustls`, server-side scripts and pub/sub, and needs no separate pool.
Instead of a pool size, the core `Bulkhead` bounds the commands in flight.
`fred` was the alternative; it brings its own pooling and reconnection layer,
which would duplicate the core resilience policies.

## Cache

```rust
redis.set("product:42", &product, Duration::from_secs(300)).await?;
let cached: Option<Product> = redis.get("product:42").await?;
let existed = redis.delete("product:42").await?;
```

- Values are JSON; a value that does not decode as the requested type is a
  `RedisError::Serialization`.
- TTL is required, between 1 ms and 365 days.
- Values larger than `max_value_bytes` are refused both on write and on read.
- Keys are 1–512 bytes without control characters and are stored as
  `{key_prefix}c:{key}`.

## Shared rate limiting

The core [`RateLimiter`](web-controls.md) accepts any `QuotaStore`:

```rust
use fox_framework::web::{RateLimitConfig, RateLimiter};

let limiter = RateLimiter::with_store(RateLimitConfig::default(), redis.quota_store())?;
let app = app.middleware(move |request, next| {
    let limiter = limiter.clone();
    async move { limiter.run(request, next).await }
});
```

- Each peer IP has one token bucket, `{key_prefix}q:{ip}`, with the limiter's
  capacity and refill rate.
- Admission is one atomic Lua script that uses the Redis server clock, so all
  processes agree on time. Idle buckets expire once they would be full again,
  capped at 30 days (`MAX_BUCKET_TTL`): with refill rates so slow that a full
  refill takes longer, a bucket idle for 30 days restarts full. `max_keys`
  does not apply.
- The script is never retried, so a request consumes at most one token.
- If Redis fails or times out, the limiter answers **503** (fail closed) and
  logs the error without details in the response.

## Pub/sub

```rust
let mut subscription = redis.subscribe(&["orders"]).await?;
redis.publish("orders", &OrderPlaced { id: 7 }).await?;
while let Some(message) = subscription.recv().await {
    let event: OrderPlaced = message.json()?;
}
```

- Channels are namespaced as `{key_prefix}ch:{name}`; `Message::channel` is
  the name without the prefix.
- Each subscription uses its own connection. Up to `subscription_buffer`
  messages wait in memory; when the buffer is full, or a payload exceeds
  `max_value_bytes`, the message is dropped and counted in
  `Subscription::dropped()`. Redis pub/sub is fire-and-forget: durable
  delivery belongs to the H11 event bus.
- `publish` is never retried, so each call sends a message at most once, and it
  returns how many subscribers received it.
- The subscription owns its connection, so it keeps working after the client
  that created it is dropped. It ends (`recv` returns `None`) when its
  connection drops or `close()` is called on that client. Resubscribe to
  continue; the rooms backplane (`RedisRoomBackplane`, feature `rooms`) does
  so on its own, with backoff — see [rooms](rooms.md).

## Resilience, telemetry and health

- Every command runs through the core [resilience](resilience.md) policies
  named `redis`: a per-attempt timeout, the bulkhead, and retries for
  idempotent commands only (`GET`, `SET`, `DEL`) and only for timeouts and
  connection errors, never for server rejections.
- Each command runs in a `db.redis` span with target `fox::redis`:
  `otel.kind=client`, `db.system=redis`, `db.system.name=redis`,
  `db.operation.name` (`GET`, `SET`, `DEL`, `PUBLISH`, `SUBSCRIBE`, `EVALSHA`,
  `PING`), `server.address`, `server.port`, and `error.type` plus
  `otel.status_code=ERROR` on failure. Keys, values and channel names are
  never recorded.
- `redis.health_check()` returns a [`HealthCheck`](health.md) named `redis`
  that sends `PING`; `.optional()`, `.named(..)` and `.with_timeout(..)`
  adjust it.

```rust
let app = app
    .health_check(redis.health_check())?
    .health_endpoints(HealthConfig::default())?;
```

## Shutdown

`redis.close()` rejects new commands with `RedisError::Closed` and ends every
subscription. Commands already running finish, and the connection closes when
the last clone of the client is dropped. Call it after
`serve_until` returns.

## Tests

Unit tests run without a network. The integration tests in
`crates/fox-redis/tests` run only with `FOX_IT_REDIS=1` (and
`FOX_IT_REDIS_URL`, default `redis://127.0.0.1:6379`); CI runs them in the
`redis` job against a Redis 7 service container.
