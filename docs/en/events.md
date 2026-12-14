# Events: typed bus, transactional outbox and brokers

[Guide](index.md) | [Español](../es/events.md)

**Status:** available in the `fox-events` crate. Tracked in
[#113](https://github.com/lnavarrocarter/fox-framework/issues/113); it follows
the [adapter ADR](adapters.md). NATS is deferred to
[#129](https://github.com/lnavarrocarter/fox-framework/issues/129).

`fox-events` gives a Fox application:

- **typed events**: serde types with a stable name and version;
- an in-process **event bus** with bounded per-subscriber queues, bounded
  handler concurrency, retries with backoff through the core
  [resilience](resilience.md) policies, a **dead-letter sink** and a
  draining shutdown;
- a **transactional outbox** over [`fox-sql`](sql.md) (features `postgres`
  and `mysql`) with a relay that claims rows with `SKIP LOCKED`;
- **Redis Streams** with consumer groups (feature `redis`), through
  [`fox-redis`](redis.md).

| Feature | Adds |
| --- | --- |
| *(none)* | `Event`, `Envelope`, `EventBus`, dead-letter sinks, `Publisher` |
| `postgres` / `mysql` | `outbox` module over `fox-sql` (MySQL 8, MariaDB 10.6+) |
| `redis` | `redis` module: `RedisStreamPublisher`, `RedisStreamConsumer` |

## Delivery guarantee: at least once

Every path delivers **at least once**. A handler can see the same envelope
again after a retry, a crash before acknowledgement, a relay that published
but could not mark the row, or a Redis entry claimed from a dead consumer.
Make handlers idempotent: `Envelope::id` is the idempotency key, so record
processed ids (for example in a unique column) or make the effect naturally
repeatable. Nothing is exactly once, and ordering is only kept per
subscriber with `max_concurrency: 1`.

## Events and envelopes

```rust
use fox_events::{Envelope, Event};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
}

impl Event for OrderPlaced {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

let envelope = Envelope::new(&OrderPlaced { id: 7 })?.with_id("order-7-placed")?;
let order: OrderPlaced = envelope.decode()?;
```

An `Envelope` carries `id`, `name`, `version`, `occurred_at_ms` and the JSON
`payload`. Names are 1–128 bytes of ASCII letters, digits, `.`, `_` or `-`.
`decode` checks name and version first. Change a payload incompatibly only
with a new `VERSION`, and keep handling the old one while it may be in
flight (`subscribe_envelopes` sees every version). `Debug` never prints the
payload.

## The bus

```rust
use fox_events::{BusConfig, EventBus, LogDeadLetters};
use std::sync::Arc;

let bus = EventBus::new(BusConfig::default(), Arc::new(LogDeadLetters))?;
bus.subscribe("billing", |order: OrderPlaced, envelope| async move {
    // Use envelope.id to skip duplicates.
    charge(order.id).await?;
    Ok(())
})?;
bus.publish(&OrderPlaced { id: 7 }).await?;
// On shutdown, after the server stopped accepting requests:
bus.shutdown().await?;
```

| `BusConfig` field | Default | Bounds |
| --- | --- | --- |
| `queue_capacity` | 1,024 | 1 – 65,536 envelopes per subscriber |
| `max_concurrency` | 16 | 1 – 1,024 handlers in flight per subscriber |
| `handler_timeout` | 30 s | 1 ms – 1 h per attempt |
| `retry` | 5 attempts, 100 ms – 10 s, ×2, 120 s total | core `RetryConfig` |
| `shutdown_timeout` | 30 s | 1 ms – 1 h |
| `drop_unrouted` | `false` | treat envelopes nobody subscribes to as handled |

- Each subscriber has its own bounded queue and worker. `publish` waits while
  a queue is full; `try_publish` fails with `EventError::Full` instead.
- `deliver` publishes and waits until every subscriber handled the envelope
  or dead-lettered it (retries included); Redis Streams uses it to
  acknowledge only handled work.
- As a `Publisher` (for the outbox relay) the bus hands the envelope to the
  subscriber queues and returns without waiting for handlers or their
  retries, so the relay's `publish_timeout` never races them. From then on
  the envelope lives in memory: a crash before the handler runs loses it.
  When handlers must survive restarts, relay the outbox to Redis Streams and
  consume from there.
- An envelope nobody subscribes to fails `deliver` and the `Publisher` with
  `EventError::NoSubscribers`, so the outbox retries the row and Redis
  leaves the entry pending instead of silently dropping it. Set
  `drop_unrouted: true` to accept such envelopes as handled. Plain `publish`
  just returns 0.
- Every failure (error, timeout or panic) is retried with exponential backoff
  and full jitter. After the last attempt the envelope goes to the
  `DeadLetterSink` with the subscriber, attempt count and reason
  (`handler_error`, `timeout`, `panic`, `decode`). A payload that does not
  decode is dead-lettered at once.
- Sinks: `MemoryDeadLetters` (bounded, drops the oldest), `LogDeadLetters`
  (logs metadata only), or your own (a table, a queue).
- `shutdown` stops new publishes (`EventError::Closed`), lets every queue
  drain and every handler finish, and gives up with
  `EventError::ShutdownTimeout` after `shutdown_timeout`. Envelopes abandoned
  there are lost unless they came from a durable source, which redelivers
  them.

## Transactional outbox

Write the event in the same transaction as the business change; a relay
publishes it afterwards. If the transaction rolls back, the event never
existed.

```rust
use fox_events::outbox::{Outbox, OutboxConfig};

let outbox = Outbox::new(db.clone(), OutboxConfig::default())?;
outbox.install().await?; // or put outbox.schema() in a migration

let envelope = Envelope::new(&OrderPlaced { id: 7 })?;
let writer = outbox.clone();
db.transaction("place_order", move |tx| {
    Box::pin(async move {
        fox_sql::sqlx::query("INSERT INTO orders (id) VALUES (7)")
            .execute(&mut **tx)
            .await?;
        writer.enqueue(tx, &envelope).await?;
        Ok::<_, fox_sql::SqlError>(())
    })
})
.await?;

// One task per process, until shutdown:
outbox.run(Arc::new(bus.clone()), shutdown_signal).await;
```

- `enqueue` inserts into the caller's transaction and returns `false` when
  an envelope with the same id already exists: the id is the idempotency key
  (`ON CONFLICT DO NOTHING` / `INSERT IGNORE`).
- The relay claims up to `batch_size` rows with `SELECT … FOR UPDATE SKIP
  LOCKED` in a short transaction and leases them for `lease`, counting an
  attempt. It then publishes them concurrently, each within
  `publish_timeout`, **outside any transaction**, and records the outcomes
  in a second short transaction. Several relays can run at once; each skips
  rows another one holds or leased.
- A relay that dies mid-batch (or cannot record its outcomes) releases its
  rows when the lease ends; they are published again, which is why the
  lease must exceed `publish_timeout`.
- A failed publish schedules the row after a backoff from `retry`; once
  `retry.max_attempts` attempts are used up the row is marked `failed`, with
  the error kind in `last_error` (`timeout`, `no_subscribers`,
  `lease_expired`, …), and left for an operator.
- `pending()` counts rows still to publish; `purge(older_than, limit)`
  deletes old published rows.
- `run` checks its shutdown future between batches, so the batch in
  progress finishes. Database errors are logged and retried.

| `OutboxConfig` field | Default | Bounds |
| --- | --- | --- |
| `table` | `fox_outbox` | `[a-z][a-z0-9_]*`, up to 48 bytes (index names derive from it) |
| `batch_size` | 100 | 1 – 1,000 |
| `poll_interval` | 500 ms | 1 ms – 1 h |
| `publish_timeout` | 10 s | 1 ms – 1 h |
| `lease` | 60 s | longer than `publish_timeout`, up to 2 h |
| `retry` | 10 attempts, 1 s – 300 s, ×2 | core `RetryConfig` |

PostgreSQL uses a partial index on unpublished rows; MySQL 8 and MariaDB
10.6+ (both support `SKIP LOCKED`) use a composite index. The publisher can
be the bus, a `RedisStreamPublisher` or any `Publisher`.

## Redis Streams

```rust
use fox_events::redis::{RedisStreamConsumer, RedisStreamPublisher, StreamConsumerConfig};

let publisher = RedisStreamPublisher::new(redis.clone(), "events", 100_000)?;
outbox.run(Arc::new(publisher), shutdown_signal).await;

// In each consuming service instance:
let consumer = RedisStreamConsumer::new(
    redis,
    bus,
    StreamConsumerConfig::new("events", "billing", "billing-1"),
)
.await?;
consumer.run(shutdown_signal).await;
```

- `RedisStreamPublisher` appends one entry per envelope (`XADD`, trimmed to
  about `max_len` entries) with the fields `id`, `name`, `version`,
  `occurred_at_ms` and `payload`.
- `RedisStreamConsumer` creates the group if needed, reads batches with
  `XREADGROUP` on a dedicated connection, hands each envelope to the bus with
  `deliver` and acknowledges (`XACK`) only what was handled or
  dead-lettered. A restarted consumer with the same name first re-reads its
  own unacknowledged entries; entries idle longer than `claim_idle` in other
  consumers are claimed (`XAUTOCLAIM`). Entries no subscriber handles are
  left pending and claimed again after `claim_idle`.
- `block` (how long a read waits) must be 1 ms – 60 s: Redis reads
  `BLOCK 0` as "forever", so zero is rejected.
- The stream API (`stream_add`, `stream_group`, `stream_consumer`) lives in
  `fox-redis`; see [Redis](redis.md#streams).

## NATS

The `nats` broker feature is deferred: `async-nats` brings its own dependency
tree (nkeys, nuid, tokio-websockets, JetStream) that needs a supply-chain
review and a minimal rustls-only feature set, and its tests need a NATS
server that no existing CI job provides. It is tracked in
[#129](https://github.com/lnavarrocarter/fox-framework/issues/129). Implement
`Publisher` and feed the bus with `deliver` to bridge another broker today.

## Telemetry

Spans use the `fox::events` target and the OpenTelemetry messaging
conventions: `messaging.system` (`fox` for the in-process bus and the outbox,
`redis` for streams), `messaging.destination.name` (event name, outbox table
or stream), `messaging.operation.type` (`send`, `receive`, `process`),
`messaging.operation.name`, `messaging.consumer.group.name`,
`messaging.message.id`, `messaging.batch.message_count`, `error.type` and
`otel.status_code`. Payloads and handler error messages are never recorded.

## Tests

Bus tests run everywhere. Outbox tests need a database:
`FOX_IT_POSTGRES=1` with `FOX_IT_POSTGRES_URL`, and `FOX_IT_MYSQL=1` with
`FOX_IT_MYSQL_URL`. Redis Streams tests need `FOX_IT_REDIS=1`
(`FOX_IT_REDIS_URL` defaults to `redis://127.0.0.1:6379`). CI runs them in
the existing `sql` (PostgreSQL 16, MariaDB 11, MySQL 8.4) and `redis` jobs.

```sh
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-events --all-features --test outbox
FOX_IT_REDIS=1 cargo test -p fox-events --all-features --test redis
```
