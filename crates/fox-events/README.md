# fox-events

Typed events for [Fox](https://github.com/lnavarrocarter/fox-framework)
applications:

- events as serde types with a stable name and version, carried in an
  `Envelope` whose id is the idempotency key;
- an in-process `EventBus` with bounded per-subscriber queues, bounded handler
  concurrency, retries with backoff through the core resilience policies, a
  dead-letter sink and a shutdown that drains;
- a transactional outbox over `fox-sql` (features `postgres`, `mysql`) with a
  relay that claims bounded batches with `SKIP LOCKED`;
- Redis Streams with consumer groups (feature `redis`) through `fox-redis`;
- NATS JetStream with durable pull consumers (feature `nats`) through
  `async-nats` (rustls, no OpenSSL);
- (feature `plugin`) `plugin::EventsPlugin`, which runs the bus, the outbox
  relay and Redis Streams consumers as a Fox plugin.

Delivery is **at least once** everywhere: handlers must be idempotent.

```rust,no_run
use fox_events::{BusConfig, Event, EventBus, LogDeadLetters};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
struct OrderPlaced { id: u64 }

impl Event for OrderPlaced {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

# async fn run() -> Result<(), fox_events::EventError> {
let bus = EventBus::new(BusConfig::default(), Arc::new(LogDeadLetters))?;
bus.subscribe("billing", |order: OrderPlaced, _envelope| async move {
    println!("bill order {}", order.id);
    Ok(())
})?;
bus.publish(&OrderPlaced { id: 7 }).await?;
bus.shutdown().await?;
# Ok(()) }
```

See the guide: [English](../../docs/en/events.md) · [Español](../../docs/es/events.md).

Outbox tests run against real databases only with `FOX_IT_POSTGRES=1` /
`FOX_IT_MYSQL=1` (plus `*_URL`); Redis Streams tests with `FOX_IT_REDIS=1`;
NATS tests with `FOX_IT_NATS=1` against a server started with `-js`.
