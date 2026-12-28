# fox-redis

Redis for [Fox](https://github.com/lnavarrocarter/fox-framework) applications:

- a typed JSON cache with TTLs;
- a shared `QuotaStore` for the core peer-IP `RateLimiter` (one atomic Lua
  token bucket per IP, on the Redis server clock);
- bounded pub/sub with drop counting, and (feature `rooms`) a
  `RedisRoomBackplane` for the core socket rooms that resubscribes with
  backoff after connection drops;
- Redis Streams with consumer groups (`stream_add`, `stream_consumer`,
  acknowledgement and stale-entry claiming);
- a `PING` readiness check, core resilience policies on every command and
  `db.redis` tracing spans without keys or values;
- (feature `plugin`) `plugin::RedisPlugin`, which connects in a Fox plugin's
  `start` and closes the client on shutdown.

Configuration is explicit (`RedisConfig`); nothing is read from the
environment, and credentials are redacted from `Debug`.

```rust
use fox_redis::{Redis, RedisConfig};
use std::time::Duration;

let redis = Redis::connect(RedisConfig::new("redis://127.0.0.1:6379", "app:")).await?;
redis.set("greeting", &"hello", Duration::from_secs(60)).await?;
```

See the guide: [English](../../docs/en/redis.md) · [Español](../../docs/es/redis.md).

Integration tests run against a real server only with `FOX_IT_REDIS=1`
(`FOX_IT_REDIS_URL` defaults to `redis://127.0.0.1:6379`).
