//! Typed events for Fox applications: an in-process bus with bounded queues,
//! retries and a dead-letter sink, a transactional outbox over `fox-sql`
//! (features `postgres`, `mysql`), Redis Streams (feature `redis`) and NATS
//! JetStream (feature `nats`).
//!
//! Events are serde types with a stable [`Event::NAME`] and
//! [`Event::VERSION`]. They travel as an [`Envelope`] whose `id` doubles as
//! the idempotency key: delivery is **at least once** everywhere (a handler
//! can see the same envelope again after a retry, a crash or a relay
//! restart), so handlers must be idempotent, for example by recording
//! processed ids.
//!
//! ```no_run
//! use fox_events::{BusConfig, Event, EventBus, MemoryDeadLetters};
//! use serde::{Deserialize, Serialize};
//! use std::sync::Arc;
//!
//! #[derive(Serialize, Deserialize)]
//! struct OrderPlaced { id: u64 }
//!
//! impl Event for OrderPlaced {
//!     const NAME: &'static str = "order.placed";
//!     const VERSION: u32 = 1;
//! }
//!
//! # async fn demo() -> Result<(), fox_events::EventError> {
//! let bus = EventBus::new(BusConfig::default(), Arc::new(MemoryDeadLetters::new(100)))?;
//! bus.subscribe("billing", |order: OrderPlaced, _envelope| async move {
//!     println!("bill order {}", order.id);
//!     Ok(())
//! })?;
//! bus.publish(&OrderPlaced { id: 7 }).await?;
//! bus.shutdown().await?;
//! # Ok(())
//! # }
//! ```

mod bus;
mod envelope;
#[cfg(feature = "nats")]
pub mod nats;
#[cfg(feature = "outbox")]
pub mod outbox;
#[cfg(feature = "plugin")]
pub mod plugin;
#[cfg(feature = "redis")]
pub mod redis;

pub use bus::{
    BusConfig, DeadLetter, DeadLetterSink, EventBus, HandlerError, LogDeadLetters, MAX_CONCURRENCY,
    MAX_QUEUE, MemoryDeadLetters,
};
pub use envelope::{Envelope, Event, EventError, MAX_NAME_BYTES};

use std::{future::Future, pin::Pin};

/// `tracing` target of every span and event emitted by this crate.
pub const TARGET: &str = "fox::events";

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Something that accepts envelopes: the in-process [`EventBus`], a broker
/// such as Redis Streams, or a test double. The outbox relay publishes
/// through one.
pub trait Publisher: Send + Sync + 'static {
    /// Publish one envelope. Returning `Ok` means it was handed off durably
    /// enough for the caller to forget it; an error makes the caller retry.
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>>;
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}
