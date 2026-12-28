# Events: typed bus, transactional outbox and brokers

[Guide](index.md) | [Español](../es/events.md)

**Status:** available in the `fox-events` crate. Tracked in
[#113](https://github.com/lnavarrocarter/fox-framework/issues/113); it follows
the [adapter ADR](adapters.md); NATS JetStream arrived on `main` after
2.0.0-beta.1 with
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
  [`fox-redis`](redis.md);
- **NATS JetStream** with durable pull consumers (feature `nats`), through
  `async-nats`.

| Feature | Adds |
| --- | --- |
| *(none)* | `Event`, `Envelope`, `EventBus`, dead-letter sinks, `Publisher` |
| `postgres` / `mysql` | `outbox` module over `fox-sql` (MySQL 8, MariaDB 10.6+) |
| `redis` | `redis` module: `RedisStreamPublisher`, `RedisStreamConsumer` |
| `nats` | `nats` module: `Nats`, `JetStreamPublisher`, `JetStreamConsumer`, `CorePublisher` |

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
  When handlers must survive restarts, relay the outbox to Redis Streams or
  NATS JetStream and consume from there.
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

## NATS JetStream

```rust
use fox_events::nats::{
    JetStreamConsumer, JetStreamConsumerConfig, JetStreamPublisher, Nats, NatsAuth, NatsConfig,
    StreamSettings,
};

let nats = Nats::connect(NatsConfig {
    auth: NatsAuth::Token(token_from_your_secret_store),
    ..NatsConfig::new(["tls://nats.internal:4222"])
})
.await?;
nats.ensure_stream(&StreamSettings::new("EVENTS", "app.events")).await?;
outbox.run(Arc::new(JetStreamPublisher::new(nats.clone(), "app.events")?), shutdown_signal).await;

// In each consuming service instance (they share the durable consumer):
let consumer = JetStreamConsumer::new(
    nats.clone(),
    bus,
    Arc::new(LogDeadLetters),
    JetStreamConsumerConfig::new("EVENTS", "billing"),
)
.await?;
consumer.run(shutdown_signal).await;
nats.close().await?;
```

- `NatsConfig` is explicit: `nats://` or `tls://` server URLs (1 – 32),
  credentials in `auth` (`Token` or `UserPassword`), `require_tls`, extra
  root certificates and a client certificate for mutual TLS, a connection
  name, connection and request timeouts, the reconnect limit and
  `client_capacity` (commands queued while the connection is busy or down).
  URLs with embedded credentials are rejected, `Debug` redacts every secret
  and nothing is read from the environment. TLS is rustls with `ring`.
  `max_reconnects` is at least 1 or `None` (retry forever); `Some(0)` is
  rejected because async-nats would read it as "forever".
- `JetStreamPublisher` publishes each envelope as JSON to
  `{prefix}.{event name}` with the headers `Nats-Msg-Id` (the envelope id),
  `Fox-Event-Name` and `Fox-Event-Version`, and waits for the stream's
  acknowledgement (`request_timeout`). The stream drops a repeated id inside
  its `duplicate_window` (2 min by default), so an outbox relay that
  publishes a row again does not duplicate it; a duplicate counts as
  success.
- Event names become subject tokens, so a name with an empty dot-separated
  part (`order.`, `.order`, `order..placed`) is refused with
  `EventError::Invalid` before anything is sent.
- `Nats::ensure_stream` creates the stream over `{prefix}.>` if it does not
  exist (file or memory storage, replicas, `max_age`, `max_bytes`); an
  existing stream keeps its settings. `duplicate_window` may not exceed
  `max_age` (the server refuses such a stream), so `validate` rejects it. Streams can also be managed outside
  the application.
- `JetStreamConsumer` creates (or reuses) a durable pull consumer with
  explicit acks, `ack_wait` (60 s) and `max_deliver` (10), fetches what the
  server has (up to `batch_size`), hands each envelope to the bus with
  `deliver` and acknowledges only what the bus handled or dead-lettered.
  While one envelope is handled, the ones still waiting in the batch get a
  progress acknowledgement every third of `ack_wait`, so another instance
  does not receive them meanwhile. No progress goes out while a fetch is
  read, so `ack_wait` must exceed `max_wait` plus the connection's
  `request_timeout`: `validate` checks it against `max_wait`, and
  `JetStreamConsumer::new` against the consumer's actual `ack_wait`,
  returning `EventError::Invalid`.
- An envelope the bus refuses (no subscriber, for example) gets a negative
  acknowledgement and comes back after `redeliver_backoff`. When the bus
  closes, the rest of the batch is handed back the same way. On its
  `max_deliver`-th delivery, whatever stopped it, it goes to the consumer's
  dead-letter sink with reason `max_deliver` and is terminated, because the
  server will not deliver it again. Unreadable messages are terminated with
  a warning; a message without JetStream delivery info is dead-lettered with
  reason `delivery_info`.
- An existing durable consumer keeps its settings and they win: its
  `max_deliver` decides when envelopes are dead-lettered (a warning says
  when it differs from the configuration). A consumer without explicit
  acknowledgements, or one that filters other subjects than
  `filter_subject`, is refused with `EventError::Invalid`.
- Envelopes that arrived before a batch read failed are delivered
  normally, and the error is returned once the batch is settled. Every
  acknowledgement is bounded by `request_timeout`; once one fails, the
  rest of the batch is neither delivered nor acknowledged and the server
  redelivers it after `ack_wait`. Only messages whose known delivery count
  reached `max_deliver` (which the server will not deliver again) are
  dead-lettered, so there are no duplicates. When `shutdown`
  completes, `run` stops delivering at the next envelope: the rest of the
  batch is nak'd, except envelopes on their last delivery, which are still
  handed to the open bus. A stalled server cannot hold a shutdown. A batch's first progress acknowledgement goes out as soon as
  it is read.
- Messages the consumer never saw, for example pulled by a fetch that hit
  its deadline or held by a process that died, are redelivered by the
  server; after their last delivery they are dropped by the server, not
  dead-lettered here. Watch the JetStream advisory
  `$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.<stream>.<durable>` (for
  example with `nats event` or a subscriber that alerts) to catch them.
- `CorePublisher` publishes over core NATS and flushes, without JetStream,
  within `request_timeout` even when the server stalls. It is **at most
  once**: nothing is stored and offline subscribers miss the event, so do
  not use it behind the outbox when events must survive.
- `Nats::health_check()` asks JetStream for the account info, so readiness
  fails when the server is unreachable or JetStream is off.
  `Nats::close()` drains the connection.

The feature adds `async-nats` without its default features (`jetstream` and
`ring` only: no websockets, key-value, object store or service API) and
four crates the workspace did not have (`async-nats`, `serde_nanos`,
`serde_repr`, `tryhard`). Nkey and `.creds` authentication is not offered
yet: `async-nats` 0.53 brings it through `nkeys` 0.4 and `curve25519-dalek`
4, which has an open advisory (RUSTSEC-2026-0620).

## As a plugin

With the `plugin` feature, `fox_events::plugin::EventsPlugin` (`events`)
runs the bus and its workers as a [plugin](plugin-api.md#plugins-for-the-integration-crates):

```rust,ignore
use fox_events::{EventBus, LogDeadLetters, outbox::{Outbox, OutboxConfig}, plugin::{EventsPlugin, EventsPluginConfig, OutboxTable}};
use fox_framework::plugins::Started;
use fox_sql::sqlx::Postgres;

let events = EventsPlugin::new(EventsPluginConfig::default(), Arc::new(LogDeadLetters))?
    .subscribe("billing", |order: OrderPlaced, _envelope| async move {
        bill(order).await?;
        Ok(())
    })?
    .relay_outbox::<Postgres>(OutboxConfig::default(), OutboxTable::Install)?;
let app = FoxFactory::create(config)?
    .plugin(SqlPlugin::<Postgres>::new(sql)?)? // `events` depends on `sql`
    .plugin(events)?
    .route(Method::POST, "/orders", |request| async move {
        let db = request.service::<Started<PgDatabase>>()?.get()?.clone();
        let outbox = request.service::<Started<Outbox<Postgres>>>()?.get()?.clone();
        // db.transaction(…): write the order and outbox.enqueue(tx, &envelope)
        Ok(text("placed"))
    })?;
```

The bus is built by `EventsPlugin::new` (`EventsPluginConfig { bus,
start_timeout }`), so handlers read `request.service::<EventBus>()?`.
`subscribe` checks names when declared and subscribes in `start`.
`relay_outbox::<D>` depends on `sql`, provides `Started<Outbox<D>>` and
relays to the bus; `consume_redis_stream` depends on `redis`. Shutdown stops
the relay and consumers, then drains the bus, within the deadline. NATS is
not run by the plugin yet.

## Telemetry

Spans use the `fox::events` target and the OpenTelemetry messaging
conventions: `messaging.system` (`fox` for the in-process bus and the outbox,
`redis` for streams, `nats` for NATS), `messaging.destination.name` (event name, outbox table
or stream), `messaging.operation.type` (`send`, `receive`, `process`),
`messaging.operation.name`, `messaging.consumer.group.name`,
`messaging.message.id`, `messaging.batch.message_count`, `error.type` and
`otel.status_code`. Payloads and handler error messages are never recorded.

## Tests

Bus tests run everywhere. Outbox tests need a database:
`FOX_IT_POSTGRES=1` with `FOX_IT_POSTGRES_URL`, and `FOX_IT_MYSQL=1` with
`FOX_IT_MYSQL_URL`. Redis Streams tests need `FOX_IT_REDIS=1`
(`FOX_IT_REDIS_URL` defaults to `redis://127.0.0.1:6379`). NATS tests need
a server started with JetStream (`-js`) and `FOX_IT_NATS=1`
(`FOX_IT_NATS_URL` defaults to `nats://127.0.0.1:4222`). CI runs them in
the existing `sql` (PostgreSQL 16, MariaDB 11, MySQL 8.4) and `redis` jobs;
the `redis` job also starts NATS 2.15 with JetStream.

```sh
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-events --all-features --test outbox
FOX_IT_REDIS=1 cargo test -p fox-events --all-features --test redis
podman run -d --rm --name nats -p 4222:4222 docker.io/library/nats:2.15 -js
FOX_IT_NATS=1 cargo test -p fox-events --all-features --test nats
FOX_IT_REDIS=1 cargo test -p fox-events --all-features --test plugin redis
```
