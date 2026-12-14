use crate::{BoxFuture, Envelope, Event, EventError, Publisher, TARGET, envelope::check_name};
use fox_framework::resilience::{Resilience, ResilienceError, Retry, RetryConfig};
use futures_util::FutureExt;
use std::{
    collections::VecDeque,
    error::Error as StdError,
    fmt,
    future::Future,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};
use tracing::Instrument;

/// Largest per-subscriber queue.
pub const MAX_QUEUE: usize = 65_536;

/// Most handlers one subscriber may run at once.
pub const MAX_CONCURRENCY: usize = 1024;

/// Longest error message kept in a [`DeadLetter`].
const MAX_ERROR_BYTES: usize = 4096;

const MAX_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// The error a handler returns. Any error type converts into it with `?`.
pub type HandlerError = Box<dyn StdError + Send + Sync>;

/// Finite bus limits. [`EventBus::new`] validates them.
#[derive(Clone, Debug)]
pub struct BusConfig {
    /// Envelopes queued per subscriber, 1 – [`MAX_QUEUE`]. A full queue
    /// makes [`EventBus::publish`] wait and [`EventBus::try_publish`] fail.
    pub queue_capacity: usize,
    /// Handlers in flight per subscriber, 1 – [`MAX_CONCURRENCY`]. With 1,
    /// a subscriber handles events in publication order.
    pub max_concurrency: usize,
    /// Deadline of each handler attempt, 1 ms – 1 h.
    pub handler_timeout: Duration,
    /// Attempts and backoff before an envelope goes to the dead-letter sink.
    /// Every failure (error, timeout or panic) is retried.
    pub retry: RetryConfig,
    /// How long [`EventBus::shutdown`] waits for queues to drain, 1 ms – 1 h.
    pub shutdown_timeout: Duration,
    /// What durable sources do with an envelope no subscriber handles.
    /// `false` (the default): [`EventBus::deliver`] and the bus as a
    /// [`Publisher`] fail with [`EventError::NoSubscribers`], so the outbox
    /// retries the row and Redis Streams leaves the entry pending instead of
    /// acknowledging a message nobody saw. `true`: such envelopes count as
    /// handled and are dropped.
    pub drop_unrouted: bool,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 1024,
            max_concurrency: 16,
            handler_timeout: Duration::from_secs(30),
            retry: RetryConfig {
                max_attempts: 5,
                initial_backoff: Duration::from_millis(100),
                max_backoff: Duration::from_secs(10),
                multiplier: 2.0,
                max_elapsed: Some(Duration::from_secs(120)),
                seed: None,
            },
            shutdown_timeout: Duration::from_secs(30),
            drop_unrouted: false,
        }
    }
}

impl BusConfig {
    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        if !(1..=MAX_QUEUE).contains(&self.queue_capacity) {
            return Err(EventError::Invalid("queue_capacity must be 1-65536"));
        }
        if !(1..=MAX_CONCURRENCY).contains(&self.max_concurrency) {
            return Err(EventError::Invalid("max_concurrency must be 1-1024"));
        }
        for duration in [self.handler_timeout, self.shutdown_timeout] {
            if duration.is_zero() || duration > MAX_TIMEOUT {
                return Err(EventError::Invalid("timeouts must be 1 ms - 1 h"));
            }
        }
        self.retry
            .validate()
            .map_err(|_| EventError::Invalid("invalid retry policy"))
    }
}

/// An envelope a subscriber could not handle.
pub struct DeadLetter {
    /// The envelope, unchanged.
    pub envelope: Envelope,
    /// The subscriber that gave up.
    pub subscriber: String,
    /// Attempts made, including the first.
    pub attempts: u32,
    /// `handler_error`, `timeout`, `panic` or `decode`.
    pub reason: &'static str,
    /// The last error's message. It may contain data from the handler, so
    /// `Debug` omits it and the crate never logs it.
    pub error: String,
}

impl fmt::Debug for DeadLetter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeadLetter")
            .field("envelope", &self.envelope)
            .field("subscriber", &self.subscriber)
            .field("attempts", &self.attempts)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Where envelopes go after their last failed attempt: a table, a queue, an
/// alert. Implementations should not fail; log and drop instead.
pub trait DeadLetterSink: Send + Sync + 'static {
    /// Keep `letter`.
    fn store(&self, letter: DeadLetter) -> BoxFuture<'_, ()>;
}

/// Keeps the most recent dead letters in memory, dropping the oldest beyond
/// its capacity. Useful for tests and small deployments.
#[derive(Debug)]
pub struct MemoryDeadLetters {
    capacity: usize,
    letters: Mutex<VecDeque<DeadLetter>>,
    discarded: AtomicU64,
}

impl MemoryDeadLetters {
    /// Keep at most `capacity` letters (at least 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            letters: Mutex::new(VecDeque::new()),
            discarded: AtomicU64::new(0),
        }
    }

    /// Remove and return the stored letters, oldest first.
    pub fn take(&self) -> Vec<DeadLetter> {
        lock(&self.letters).drain(..).collect()
    }

    /// Letters currently stored.
    pub fn len(&self) -> usize {
        lock(&self.letters).len()
    }

    /// Whether no letter is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Letters dropped because the store was full.
    pub fn discarded(&self) -> u64 {
        self.discarded.load(Ordering::Relaxed)
    }
}

impl DeadLetterSink for MemoryDeadLetters {
    fn store(&self, letter: DeadLetter) -> BoxFuture<'_, ()> {
        let mut letters = lock(&self.letters);
        if letters.len() == self.capacity {
            letters.pop_front();
            self.discarded.fetch_add(1, Ordering::Relaxed);
        }
        letters.push_back(letter);
        Box::pin(async {})
    }
}

/// Logs each dead letter (name, id, subscriber, attempts, reason; never the
/// payload or error message) at `warn` and drops it.
#[derive(Clone, Copy, Debug, Default)]
pub struct LogDeadLetters;

impl DeadLetterSink for LogDeadLetters {
    fn store(&self, letter: DeadLetter) -> BoxFuture<'_, ()> {
        tracing::warn!(
            target: TARGET,
            event = %letter.envelope.name,
            message_id = %letter.envelope.id,
            subscriber = %letter.subscriber,
            attempts = letter.attempts,
            reason = letter.reason,
            "event dead-lettered"
        );
        Box::pin(async {})
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

type Item = (Envelope, Option<oneshot::Sender<()>>);
type Attempt = BoxFuture<'static, Result<(), HandlerError>>;
type RawHandler = dyn Fn(Envelope) -> Result<Attempt, EventError> + Send + Sync;

struct Subscriber {
    name: String,
    event: String,
    sender: mpsc::Sender<Item>,
}

struct Inner {
    config: BusConfig,
    policy: Resilience,
    dead_letters: Arc<dyn DeadLetterSink>,
    subscribers: RwLock<Vec<Subscriber>>,
    closed: AtomicBool,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

/// An in-process event bus. Cheap to clone; clones share subscribers.
///
/// Each subscriber has its own bounded queue and worker, which runs up to
/// `max_concurrency` handlers at once under the core resilience policy (a
/// per-attempt timeout and retries with exponential backoff and jitter).
/// After the last attempt the envelope goes to the [`DeadLetterSink`].
/// Delivery is at least once: handlers must tolerate duplicates.
#[derive(Clone)]
pub struct EventBus(Arc<Inner>);

impl fmt::Debug for EventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventBus")
            .field("config", &self.0.config)
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl EventBus {
    /// Validate `config` and create a bus that sends failed envelopes to
    /// `dead_letters`.
    pub fn new(
        config: BusConfig,
        dead_letters: Arc<dyn DeadLetterSink>,
    ) -> Result<Self, EventError> {
        config.validate()?;
        let retry =
            Retry::new(config.retry.clone()).map_err(|_| EventError::Invalid("invalid retry"))?;
        let policy = Resilience::new("events")
            .timeout(config.handler_timeout)
            .map_err(|_| EventError::Invalid("invalid handler_timeout"))?
            .retry(retry);
        Ok(Self(Arc::new(Inner {
            config,
            policy,
            dead_letters,
            subscribers: RwLock::new(Vec::new()),
            closed: AtomicBool::new(false),
            workers: Mutex::new(Vec::new()),
        })))
    }

    /// Whether [`EventBus::shutdown`] has been called.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }

    /// Handle events of type `E` as `subscriber` (unique per event). The
    /// handler gets the decoded event and its envelope (for the id, to
    /// deduplicate). Envelopes whose payload does not decode go straight to
    /// the dead-letter sink. Needs a Tokio runtime.
    pub fn subscribe<E, H, Fut>(&self, subscriber: &str, handler: H) -> Result<(), EventError>
    where
        E: Event,
        H: Fn(E, Envelope) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.register(
            subscriber,
            E::NAME,
            Arc::new(move |envelope: Envelope| {
                let event = envelope.decode::<E>()?;
                let handler = handler.clone();
                Ok(Box::pin(async move { handler(event, envelope).await }) as Attempt)
            }),
        )
    }

    /// Handle every envelope named `event`, whatever its version, without
    /// decoding. Useful to bridge to brokers or to handle several versions.
    pub fn subscribe_envelopes<H, Fut>(
        &self,
        subscriber: &str,
        event: &str,
        handler: H,
    ) -> Result<(), EventError>
    where
        H: Fn(Envelope) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        check_name(event)?;
        let handler = Arc::new(handler);
        self.register(
            subscriber,
            event,
            Arc::new(move |envelope: Envelope| {
                let handler = handler.clone();
                Ok(Box::pin(async move { handler(envelope).await }) as Attempt)
            }),
        )
    }

    fn register(
        &self,
        subscriber: &str,
        event: &str,
        handler: Arc<RawHandler>,
    ) -> Result<(), EventError> {
        check_name(subscriber)?;
        if self.is_closed() {
            return Err(EventError::Closed);
        }
        let (sender, receiver) = mpsc::channel(self.0.config.queue_capacity);
        {
            let mut subscribers = self
                .0
                .subscribers
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if subscribers
                .iter()
                .any(|existing| existing.name == subscriber && existing.event == event)
            {
                return Err(EventError::Invalid("a subscriber name is unique per event"));
            }
            subscribers.push(Subscriber {
                name: subscriber.to_owned(),
                event: event.to_owned(),
                sender,
            });
        }
        let worker = tokio::spawn(work(
            Arc::downgrade(&self.0),
            subscriber.to_owned(),
            self.0.config.max_concurrency,
            receiver,
            handler,
        ));
        lock(&self.0.workers).push(worker);
        Ok(())
    }

    /// Publish `event` to its subscribers, waiting while a queue is full.
    /// Returns how many subscribers it was queued for. The handlers run
    /// later; see [`EventBus::deliver`] to wait for them.
    pub async fn publish<E: Event>(&self, event: &E) -> Result<usize, EventError> {
        self.publish_envelope(Envelope::new(event)?).await
    }

    /// [`EventBus::publish`] for an existing envelope.
    pub async fn publish_envelope(&self, envelope: Envelope) -> Result<usize, EventError> {
        envelope.validate()?;
        let senders = self.senders(&envelope.name)?;
        let span = send_span(&envelope);
        async {
            for sender in &senders {
                sender
                    .send((envelope.clone(), None))
                    .await
                    .map_err(|_| EventError::Closed)?;
            }
            Ok(senders.len())
        }
        .instrument(span.clone())
        .await
        .inspect_err(|error: &EventError| fail(&span, error.kind()))
    }

    /// Publish without waiting: fails with [`EventError::Full`] when a
    /// subscriber's queue is full. Subscribers earlier in registration order
    /// may already have received the envelope; it was not queued for that
    /// subscriber or any later one.
    pub fn try_publish<E: Event>(&self, event: &E) -> Result<usize, EventError> {
        let envelope = Envelope::new(event)?;
        let senders = self.senders(&envelope.name)?;
        let span = send_span(&envelope);
        let _entered = span.enter();
        for sender in &senders {
            sender
                .try_send((envelope.clone(), None))
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => EventError::Full,
                    mpsc::error::TrySendError::Closed(_) => EventError::Closed,
                })
                .inspect_err(|error| fail(&span, error.kind()))?;
        }
        Ok(senders.len())
    }

    /// Publish `envelope` and wait until every subscriber has handled it or
    /// dead-lettered it, retries included. Returns how many subscribers it
    /// reached. Fails with [`EventError::Interrupted`] if shutdown abandoned
    /// it first, and with [`EventError::NoSubscribers`] when nobody handles
    /// it (unless `drop_unrouted`). Redis Streams uses it to acknowledge only
    /// handled entries.
    pub async fn deliver(&self, envelope: Envelope) -> Result<usize, EventError> {
        envelope.validate()?;
        let senders = self.routed(&envelope.name)?;
        let span = send_span(&envelope);
        async {
            let mut pending = Vec::with_capacity(senders.len());
            for sender in &senders {
                let (done, finished) = oneshot::channel();
                sender
                    .send((envelope.clone(), Some(done)))
                    .await
                    .map_err(|_| EventError::Closed)?;
                pending.push(finished);
            }
            for finished in pending {
                finished.await.map_err(|_| EventError::Interrupted)?;
            }
            Ok(senders.len())
        }
        .instrument(span.clone())
        .await
        .inspect_err(|error: &EventError| fail(&span, error.kind()))
    }

    /// Like `senders`, failing with `NoSubscribers` when nobody handles the
    /// event and `drop_unrouted` is off.
    fn routed(&self, event: &str) -> Result<Vec<mpsc::Sender<Item>>, EventError> {
        let senders = self.senders(event)?;
        if senders.is_empty() && !self.0.config.drop_unrouted {
            return Err(EventError::NoSubscribers);
        }
        Ok(senders)
    }

    fn senders(&self, event: &str) -> Result<Vec<mpsc::Sender<Item>>, EventError> {
        if self.is_closed() {
            return Err(EventError::Closed);
        }
        Ok(self
            .0
            .subscribers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|subscriber| subscriber.event == event)
            .map(|subscriber| subscriber.sender.clone())
            .collect())
    }

    /// Stop accepting events, let every queue drain and every handler
    /// finish (retries included), within `shutdown_timeout`. On timeout the
    /// remaining work is abandoned and [`EventError::ShutdownTimeout`] is
    /// returned. Calling it again is a no-op.
    pub async fn shutdown(&self) -> Result<(), EventError> {
        self.0.closed.store(true, Ordering::Release);
        // Dropping the senders ends each worker once its queue is empty.
        self.0
            .subscribers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let workers: Vec<_> = lock(&self.0.workers).drain(..).collect();
        let aborts: Vec<_> = workers.iter().map(JoinHandle::abort_handle).collect();
        let drained = tokio::time::timeout(self.0.config.shutdown_timeout, async {
            for worker in workers {
                let _ = worker.await;
            }
        })
        .await;
        if drained.is_err() {
            for abort in aborts {
                abort.abort();
            }
            tracing::warn!(target: TARGET, "event bus shutdown timed out; work abandoned");
            return Err(EventError::ShutdownTimeout);
        }
        Ok(())
    }
}

impl Publisher for EventBus {
    /// Hands the envelope to every subscriber's queue (waiting for room) and
    /// returns without waiting for the handlers or their retries, so a
    /// caller's publish timeout never races handler retries. Fails with
    /// [`EventError::NoSubscribers`] when nobody subscribes (unless
    /// `drop_unrouted`). Once queued, the envelope lives in memory only: a
    /// crash before the handler runs loses it, so put a durable broker such
    /// as Redis Streams between the outbox and handlers that must survive
    /// restarts.
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>> {
        Box::pin(async move {
            envelope.validate()?;
            self.routed(&envelope.name)?;
            self.publish_envelope(envelope.clone()).await.map(drop)
        })
    }
}

fn send_span(envelope: &Envelope) -> tracing::Span {
    tracing::info_span!(
        target: "fox::events",
        "messaging",
        otel.kind = "producer",
        otel.name = "send",
        messaging.system = "fox",
        messaging.operation.type = "send",
        messaging.operation.name = "publish",
        messaging.destination.name = %envelope.name,
        messaging.message.id = %envelope.id,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    )
}

fn fail(span: &tracing::Span, kind: &str) {
    span.record("error.type", kind);
    span.record("otel.status_code", "ERROR");
}

/// One subscriber's worker: take envelopes from the queue and run up to
/// `concurrency` handlers at once; after the queue closes, wait for them.
async fn work(
    bus: std::sync::Weak<Inner>,
    subscriber: String,
    concurrency: usize,
    mut receiver: mpsc::Receiver<Item>,
    handler: Arc<RawHandler>,
) {
    let permits = Arc::new(Semaphore::new(concurrency));
    let mut running = JoinSet::new();
    while let Some((envelope, done)) = receiver.recv().await {
        let Ok(permit) = permits.clone().acquire_owned().await else {
            break;
        };
        while running.try_join_next().is_some() {}
        let Some(inner) = bus.upgrade() else { break };
        let handler = handler.clone();
        let subscriber = subscriber.clone();
        running.spawn(async move {
            handle(&inner, &subscriber, envelope, handler.as_ref()).await;
            if let Some(done) = done {
                let _ = done.send(());
            }
            drop(permit);
        });
    }
    while running.join_next().await.is_some() {}
}

async fn handle(inner: &Inner, subscriber: &str, envelope: Envelope, handler: &RawHandler) {
    let span = tracing::info_span!(
        target: "fox::events",
        "messaging",
        otel.kind = "consumer",
        otel.name = "process",
        messaging.system = "fox",
        messaging.operation.type = "process",
        messaging.operation.name = "process",
        messaging.destination.name = %envelope.name,
        messaging.consumer.group.name = %subscriber,
        messaging.message.id = %envelope.id,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );
    // Decode once up front: a payload that does not decode never will.
    if let Err(error) = handler(envelope.clone()) {
        fail(&span, "decode");
        return dead_letter(inner, subscriber, envelope, 1, "decode", error.to_string()).await;
    }
    let attempts = AtomicU32::new(0);
    let outcome = inner
        .policy
        .call_idempotent(|| {
            attempts.fetch_add(1, Ordering::Relaxed);
            let attempt = handler(envelope.clone());
            async move {
                match attempt {
                    Ok(attempt) => match AssertUnwindSafe(attempt).catch_unwind().await {
                        Ok(result) => result.map_err(Failed::Handler),
                        Err(_) => Err(Failed::Panic),
                    },
                    Err(error) => Err(Failed::Handler(Box::new(error))),
                }
            }
        })
        .instrument(span.clone())
        .await;
    let Err(error) = outcome else { return };
    let last = match error {
        ResilienceError::RetriesExhausted { last, .. } => *last,
        other => other,
    };
    let (reason, message) = match last {
        ResilienceError::Inner(Failed::Handler(error)) => ("handler_error", error.to_string()),
        ResilienceError::Inner(Failed::Panic) => ("panic", "handler panicked".to_owned()),
        ResilienceError::Timeout => ("timeout", "handler timed out".to_owned()),
        other => ("handler_error", other.to_string()),
    };
    fail(&span, reason);
    let attempts = attempts.load(Ordering::Relaxed).max(1);
    dead_letter(inner, subscriber, envelope, attempts, reason, message).await;
}

enum Failed {
    Handler(HandlerError),
    Panic,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handler(error) => error.fmt(f),
            Self::Panic => f.write_str("handler panicked"),
        }
    }
}

async fn dead_letter(
    inner: &Inner,
    subscriber: &str,
    envelope: Envelope,
    attempts: u32,
    reason: &'static str,
    mut error: String,
) {
    if error.len() > MAX_ERROR_BYTES {
        let mut end = MAX_ERROR_BYTES;
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        error.truncate(end);
    }
    tracing::warn!(
        target: TARGET,
        event = %envelope.name,
        message_id = %envelope.id,
        subscriber = %subscriber,
        attempts,
        reason,
        "event handler gave up; sending to the dead-letter sink"
    );
    inner
        .dead_letters
        .store(DeadLetter {
            envelope,
            subscriber: subscriber.to_owned(),
            attempts,
            reason,
            error,
        })
        .await;
}
