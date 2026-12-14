//! Resilience policies for outgoing calls: per-attempt timeouts, retries with
//! exponential backoff and full jitter, circuit breakers and bulkheads.
//!
//! Policies are composed with [`Resilience`]. Each attempt passes, in order,
//! through the circuit breaker, the bulkhead and the timeout; the retry loop
//! wraps the attempts and never holds a bulkhead slot while it sleeps.
//!
//! Retries are opt-in per call. [`Resilience::call`] never repeats an
//! operation, [`Resilience::call_idempotent`] repeats any failure, and
//! [`Resilience::call_classified`] asks a caller-supplied classifier. This
//! keeps non-idempotent operations, such as a payment or an `INSERT`, from
//! running twice by accident.
//!
//! Every component emits `tracing` events named `fox.resilience.*` with only
//! the static policy name and small counters as fields, and exposes a state
//! snapshot for metrics.
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! use fox_framework::resilience::{Resilience, Retry, RetryConfig, ResilienceError};
//! use std::time::Duration;
//!
//! let policy = Resilience::new("inventory")
//!     .timeout(Duration::from_secs(2))
//!     .unwrap()
//!     .retry(Retry::new(RetryConfig::default()).unwrap());
//!
//! let result: Result<u32, ResilienceError<&str>> =
//!     policy.call_idempotent(|| async { Ok(42) }).await;
//! assert_eq!(result.unwrap(), 42);
//! # }
//! ```

use std::{
    collections::VecDeque,
    error::Error as StdError,
    fmt,
    future::Future,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// Upper bound on retry attempts, so a misconfiguration cannot loop forever.
pub const MAX_ATTEMPTS: u32 = 100;
/// Upper bound on the circuit breaker's outcome window.
pub const MAX_WINDOW: usize = 10_000;
/// Upper bound on bulkhead concurrency and queue length.
pub const MAX_BULKHEAD: usize = 100_000;
/// Upper bound on every configured duration (timeouts, backoffs, cooldowns,
/// waits): one day. Larger values would overflow time arithmetic.
pub const MAX_DURATION: Duration = Duration::from_secs(24 * 60 * 60);

fn bounded(field: &'static str, value: Duration) -> Result<(), PolicyConfigError> {
    if value.is_zero() {
        Err(invalid(field, "must be greater than zero"))
    } else if value > MAX_DURATION {
        Err(invalid(field, "must be at most one day"))
    } else {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// An invalid policy configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyConfigError {
    /// The offending field.
    pub field: &'static str,
    /// Why it was rejected.
    pub reason: &'static str,
}

impl fmt::Display for PolicyConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid resilience policy: {} {}",
            self.field, self.reason
        )
    }
}

impl StdError for PolicyConfigError {}

fn invalid(field: &'static str, reason: &'static str) -> PolicyConfigError {
    PolicyConfigError { field, reason }
}

/// Why a resilient call failed.
#[derive(Debug)]
pub enum ResilienceError<E> {
    /// The only attempt exceeded the per-attempt timeout.
    Timeout,
    /// The circuit breaker rejected the call without running it.
    CircuitOpen,
    /// The bulkhead had no free slot (or the queue wait expired).
    BulkheadFull,
    /// The operation failed and the failure was not retried.
    Inner(E),
    /// Every allowed attempt failed; `last` holds the final failure
    /// ([`ResilienceError::Timeout`] or [`ResilienceError::Inner`]).
    RetriesExhausted {
        /// Attempts made, including the first.
        attempts: u32,
        /// The final failure.
        last: Box<ResilienceError<E>>,
    },
}

impl<E> ResilienceError<E> {
    /// The operation's own error, if the final failure was one.
    pub fn inner(&self) -> Option<&E> {
        match self {
            Self::Inner(error) => Some(error),
            Self::RetriesExhausted { last, .. } => last.inner(),
            _ => None,
        }
    }
}

impl<E: fmt::Display> fmt::Display for ResilienceError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("attempt timed out"),
            Self::CircuitOpen => f.write_str("circuit breaker is open"),
            Self::BulkheadFull => f.write_str("bulkhead is full"),
            Self::Inner(error) => error.fmt(f),
            Self::RetriesExhausted { attempts, last } => {
                write!(f, "failed after {attempts} attempts: {last}")
            }
        }
    }
}

impl<E: StdError + 'static> StdError for ResilienceError<E> {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Inner(error) => Some(error),
            Self::RetriesExhausted { last, .. } => Some(last.as_ref()),
            _ => None,
        }
    }
}

/// A failed attempt, as seen by a retry classifier.
#[derive(Debug)]
pub enum Failure<'a, E> {
    /// The attempt exceeded the per-attempt timeout. The operation may still
    /// have taken effect remotely.
    Timeout,
    /// The operation returned an error.
    Inner(&'a E),
}

// ---------------------------------------------------------------------------
// Retry

/// Retry configuration. Delays use exponential backoff with full jitter: the
/// delay before retry `n` (1-based) is uniform in
/// `[0, min(max_backoff, initial_backoff × multiplier^(n-1))]`.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryConfig {
    /// Total attempts including the first; `1..=MAX_ATTEMPTS`.
    pub max_attempts: u32,
    /// Ceiling of the first retry's delay; greater than zero.
    pub initial_backoff: Duration,
    /// Cap on every delay ceiling; at least `initial_backoff`.
    pub max_backoff: Duration,
    /// Growth factor of the ceiling; finite and `>= 1`.
    pub multiplier: f64,
    /// Stop retrying when the next delay would end after this much time since
    /// the first attempt started.
    pub max_elapsed: Option<Duration>,
    /// Seed for the jitter generator. `None` seeds from the process's hash
    /// randomness; set it for reproducible tests.
    pub seed: Option<u64>,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(5),
            multiplier: 2.0,
            max_elapsed: Some(Duration::from_secs(30)),
            seed: None,
        }
    }
}

impl RetryConfig {
    /// Check the bounds documented on each field.
    pub fn validate(&self) -> Result<(), PolicyConfigError> {
        if self.max_attempts == 0 || self.max_attempts > MAX_ATTEMPTS {
            return Err(invalid("max_attempts", "must be between 1 and 100"));
        }
        bounded("initial_backoff", self.initial_backoff)?;
        bounded("max_backoff", self.max_backoff)?;
        if self.max_backoff < self.initial_backoff {
            return Err(invalid("max_backoff", "must be at least initial_backoff"));
        }
        if !self.multiplier.is_finite() || self.multiplier < 1.0 {
            return Err(invalid("multiplier", "must be finite and at least 1"));
        }
        if let Some(elapsed) = self.max_elapsed {
            bounded("max_elapsed", elapsed)?;
        }
        Ok(())
    }
}

/// SplitMix64: small, fast and good enough for jitter. Not cryptographic.
#[derive(Debug)]
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn process_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(0x5EED);
    hasher.finish()
}

/// A retry policy with exponential backoff and full jitter.
#[derive(Debug)]
pub struct Retry {
    config: RetryConfig,
    rng: Mutex<SplitMix>,
}

impl Retry {
    /// Validate `config` and build the policy.
    pub fn new(config: RetryConfig) -> Result<Self, PolicyConfigError> {
        config.validate()?;
        let seed = config.seed.unwrap_or_else(process_seed);
        Ok(Self {
            config,
            rng: Mutex::new(SplitMix(seed)),
        })
    }

    /// The configuration this policy was built from.
    pub fn config(&self) -> &RetryConfig {
        &self.config
    }

    /// The jitter ceiling before retry `retry` (1 = first retry).
    pub fn backoff_ceiling(&self, retry: u32) -> Duration {
        let exponent = retry.saturating_sub(1).min(1_000) as i32;
        let ceiling =
            self.config.initial_backoff.as_secs_f64() * self.config.multiplier.powi(exponent);
        let max = self.config.max_backoff;
        if !ceiling.is_finite() || ceiling >= max.as_secs_f64() {
            return max;
        }
        Duration::try_from_secs_f64(ceiling).map_or(max, |ceiling| ceiling.min(max))
    }

    /// A jittered delay before retry `retry`, uniform in `[0, ceiling]`.
    pub fn delay(&self, retry: u32) -> Duration {
        let unit = lock(&self.rng).unit();
        self.backoff_ceiling(retry).mul_f64(unit)
    }
}

// ---------------------------------------------------------------------------
// Circuit breaker

/// When a closed circuit opens.
#[derive(Debug, Clone, PartialEq)]
pub enum TripCondition {
    /// Open after this many consecutive failures (at least 1).
    ConsecutiveFailures(u32),
    /// Open when, over the last `window` calls (and at least `minimum_calls`
    /// of them), the failure share reaches `rate` (in `(0, 1]`).
    FailureRate {
        /// Share of failures that trips the breaker.
        rate: f64,
        /// Outcomes remembered; `1..=MAX_WINDOW`.
        window: usize,
        /// Outcomes required before the rate is evaluated; `1..=window`.
        minimum_calls: usize,
    },
}

/// Circuit breaker configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CircuitBreakerConfig {
    /// When the closed circuit opens.
    pub trip: TripCondition,
    /// How long the circuit stays open before allowing probes; greater than zero.
    pub cooldown: Duration,
    /// Calls admitted at once while half-open; at least 1. All of them must
    /// succeed to close the circuit; any failure reopens it.
    pub half_open_probes: u32,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            trip: TripCondition::FailureRate {
                rate: 0.5,
                window: 20,
                minimum_calls: 10,
            },
            cooldown: Duration::from_secs(30),
            half_open_probes: 1,
        }
    }
}

impl CircuitBreakerConfig {
    /// Check the bounds documented on each field.
    pub fn validate(&self) -> Result<(), PolicyConfigError> {
        match &self.trip {
            TripCondition::ConsecutiveFailures(0) => {
                return Err(invalid("trip", "needs at least one consecutive failure"));
            }
            TripCondition::ConsecutiveFailures(_) => {}
            TripCondition::FailureRate {
                rate,
                window,
                minimum_calls,
            } => {
                if !(rate.is_finite() && *rate > 0.0 && *rate <= 1.0) {
                    return Err(invalid("trip.rate", "must be in (0, 1]"));
                }
                if *window == 0 || *window > MAX_WINDOW {
                    return Err(invalid("trip.window", "must be between 1 and 10000"));
                }
                if *minimum_calls == 0 || minimum_calls > window {
                    return Err(invalid(
                        "trip.minimum_calls",
                        "must be between 1 and window",
                    ));
                }
            }
        }
        bounded("cooldown", self.cooldown)?;
        if self.half_open_probes == 0 {
            return Err(invalid("half_open_probes", "must be at least 1"));
        }
        Ok(())
    }
}

/// The state of a circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    /// Calls flow and outcomes are recorded.
    Closed,
    /// Calls are rejected until the cooldown ends.
    Open,
    /// A limited number of probe calls decide whether to close or reopen.
    HalfOpen,
}

impl BreakerState {
    /// A stable, low-cardinality label for metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::HalfOpen => "half_open",
        }
    }
}

/// Counters and state of a circuit breaker, for metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakerSnapshot {
    /// Current state.
    pub state: BreakerState,
    /// Failures among the remembered outcomes (closed state).
    pub window_failures: usize,
    /// Remembered outcomes (closed state).
    pub window_calls: usize,
    /// Calls rejected since creation.
    pub rejected_total: u64,
    /// Times the circuit opened since creation.
    pub opened_total: u64,
}

#[derive(Debug)]
enum Phase {
    Closed {
        outcomes: VecDeque<bool>,
        failures: usize,
        consecutive: u32,
    },
    Open {
        until: Instant,
    },
    HalfOpen {
        /// Identifies this half-open round; probes from earlier rounds are ignored.
        round: u64,
        in_flight: u32,
        successes: u32,
    },
}

/// A circuit breaker shared by every call to one dependency.
#[derive(Debug)]
pub struct CircuitBreaker {
    name: &'static str,
    config: CircuitBreakerConfig,
    phase: Mutex<Phase>,
    rejected: AtomicU64,
    opened: AtomicU64,
    rounds: AtomicU64,
}

/// Admission to run one call through a [`CircuitBreaker`]. Report the outcome
/// with [`BreakerPermit::success`] or [`BreakerPermit::failure`]; dropping it
/// unreported (for example on cancellation) records nothing.
#[must_use = "report the outcome with success() or failure()"]
#[derive(Debug)]
pub struct BreakerPermit {
    breaker: Arc<CircuitBreaker>,
    /// The half-open round this permit probes, if it is a probe.
    probe: Option<u64>,
    reported: bool,
}

impl BreakerPermit {
    /// Record a successful call.
    pub fn success(mut self) {
        self.reported = true;
        self.breaker.record(self.probe, true);
    }

    /// Record a failed call.
    pub fn failure(mut self) {
        self.reported = true;
        self.breaker.record(self.probe, false);
    }
}

impl Drop for BreakerPermit {
    fn drop(&mut self) {
        if let (false, Some(probe)) = (self.reported, self.probe) {
            let mut phase = lock(&self.breaker.phase);
            if let Phase::HalfOpen {
                round, in_flight, ..
            } = &mut *phase
                && *round == probe
            {
                *in_flight = in_flight.saturating_sub(1);
            }
        }
    }
}

impl CircuitBreaker {
    /// Validate `config` and build a closed breaker. `name` is a static,
    /// low-cardinality label used in events.
    pub fn new(
        name: &'static str,
        config: CircuitBreakerConfig,
    ) -> Result<Arc<Self>, PolicyConfigError> {
        config.validate()?;
        Ok(Arc::new(Self {
            name,
            config,
            phase: Mutex::new(Self::closed()),
            rejected: AtomicU64::new(0),
            opened: AtomicU64::new(0),
            rounds: AtomicU64::new(0),
        }))
    }

    fn closed() -> Phase {
        Phase::Closed {
            outcomes: VecDeque::new(),
            failures: 0,
            consecutive: 0,
        }
    }

    /// Ask to run a call. Fails with [`ResilienceError::CircuitOpen`] while
    /// the circuit is open or every half-open probe slot is taken.
    pub fn acquire<E>(self: &Arc<Self>) -> Result<BreakerPermit, ResilienceError<E>> {
        let mut phase = lock(&self.phase);
        let probe = match &mut *phase {
            Phase::Closed { .. } => None,
            Phase::Open { until } => {
                if Instant::now() < *until {
                    drop(phase);
                    return Err(self.reject());
                }
                let round = self.rounds.fetch_add(1, Ordering::Relaxed) + 1;
                *phase = Phase::HalfOpen {
                    round,
                    in_flight: 1,
                    successes: 0,
                };
                self.transition(BreakerState::Open, BreakerState::HalfOpen);
                Some(round)
            }
            Phase::HalfOpen {
                round, in_flight, ..
            } => {
                if *in_flight >= self.config.half_open_probes {
                    drop(phase);
                    return Err(self.reject());
                }
                *in_flight += 1;
                Some(*round)
            }
        };
        Ok(BreakerPermit {
            breaker: self.clone(),
            probe,
            reported: false,
        })
    }

    fn reject<E>(&self) -> ResilienceError<E> {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(name: "fox.resilience.circuit_rejected", policy = self.name);
        ResilienceError::CircuitOpen
    }

    fn transition(&self, from: BreakerState, to: BreakerState) {
        if to == BreakerState::Open {
            self.opened.fetch_add(1, Ordering::Relaxed);
        }
        tracing::info!(
            name: "fox.resilience.circuit_state",
            policy = self.name,
            from = from.as_str(),
            to = to.as_str()
        );
    }

    fn open(&self, phase: &mut Phase, from: BreakerState) {
        *phase = Phase::Open {
            until: Instant::now()
                .checked_add(self.config.cooldown)
                .unwrap_or_else(|| Instant::now() + MAX_DURATION),
        };
        self.transition(from, BreakerState::Open);
    }

    fn record(&self, probe: Option<u64>, success: bool) {
        let mut phase = lock(&self.phase);
        match &mut *phase {
            Phase::Closed {
                outcomes,
                failures,
                consecutive,
            } => {
                if probe.is_some() {
                    return; // A stale probe from an earlier half-open round.
                }
                let trip = match &self.config.trip {
                    TripCondition::ConsecutiveFailures(limit) => {
                        *consecutive = if success { 0 } else { *consecutive + 1 };
                        *consecutive >= *limit
                    }
                    TripCondition::FailureRate {
                        rate,
                        window,
                        minimum_calls,
                    } => {
                        outcomes.push_back(success);
                        if !success {
                            *failures += 1;
                        }
                        if outcomes.len() > *window && outcomes.pop_front() == Some(false) {
                            *failures -= 1;
                        }
                        // Divide rather than multiply: `0.3 * 10.0` is
                        // 3.0000000000000004, which 3 failures would miss,
                        // while `3.0 / 10.0` rounds to exactly `0.3`.
                        outcomes.len() >= *minimum_calls
                            && *failures as f64 / outcomes.len() as f64 >= *rate
                    }
                };
                if trip {
                    self.open(&mut phase, BreakerState::Closed);
                }
            }
            Phase::Open { .. } => {}
            Phase::HalfOpen {
                round,
                in_flight,
                successes,
            } => {
                if probe != Some(*round) {
                    // Started while closed, or a probe from an earlier
                    // round: only this round's probes decide.
                    return;
                }
                *in_flight = in_flight.saturating_sub(1);
                if !success {
                    self.open(&mut phase, BreakerState::HalfOpen);
                } else {
                    *successes += 1;
                    if *successes >= self.config.half_open_probes {
                        *phase = Self::closed();
                        self.transition(BreakerState::HalfOpen, BreakerState::Closed);
                    }
                }
            }
        }
    }

    /// Current state and counters. An open circuit whose cooldown has ended
    /// still reports `Open` until the next call probes it.
    pub fn snapshot(&self) -> BreakerSnapshot {
        let phase = lock(&self.phase);
        let (state, window_failures, window_calls) = match &*phase {
            Phase::Closed {
                outcomes, failures, ..
            } => (BreakerState::Closed, *failures, outcomes.len()),
            Phase::Open { .. } => (BreakerState::Open, 0, 0),
            Phase::HalfOpen { .. } => (BreakerState::HalfOpen, 0, 0),
        };
        BreakerSnapshot {
            state,
            window_failures,
            window_calls,
            rejected_total: self.rejected.load(Ordering::Relaxed),
            opened_total: self.opened.load(Ordering::Relaxed),
        }
    }
}

// ---------------------------------------------------------------------------
// Bulkhead

/// Bulkhead configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkheadConfig {
    /// Calls allowed to run at once; `1..=MAX_BULKHEAD`.
    pub max_concurrent: usize,
    /// Calls allowed to wait for a slot; `0..=MAX_BULKHEAD`. With 0, a call
    /// that finds no free slot is rejected at once.
    pub max_queue: usize,
    /// How long a queued call waits before it is rejected; required when
    /// `max_queue > 0`.
    pub max_wait: Option<Duration>,
}

impl Default for BulkheadConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 64,
            max_queue: 0,
            max_wait: None,
        }
    }
}

impl BulkheadConfig {
    /// Check the bounds documented on each field.
    pub fn validate(&self) -> Result<(), PolicyConfigError> {
        if self.max_concurrent == 0 || self.max_concurrent > MAX_BULKHEAD {
            return Err(invalid("max_concurrent", "must be between 1 and 100000"));
        }
        if self.max_queue > MAX_BULKHEAD {
            return Err(invalid("max_queue", "must be at most 100000"));
        }
        match self.max_wait {
            None if self.max_queue > 0 => {
                Err(invalid("max_wait", "is required when max_queue is set"))
            }
            Some(wait) => bounded("max_wait", wait),
            _ => Ok(()),
        }
    }
}

/// Counters of a bulkhead, for metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkheadSnapshot {
    /// Calls running now.
    pub in_flight: usize,
    /// Calls waiting for a slot now.
    pub waiting: usize,
    /// Calls rejected since creation.
    pub rejected_total: u64,
}

/// Limits how many calls to one dependency run at once.
#[derive(Debug)]
pub struct Bulkhead {
    name: &'static str,
    config: BulkheadConfig,
    slots: Arc<Semaphore>,
    waiting: AtomicUsize,
    rejected: AtomicU64,
}

/// A running slot in a [`Bulkhead`]; released on drop.
#[derive(Debug)]
pub struct BulkheadPermit {
    _permit: OwnedSemaphorePermit,
}

struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Bulkhead {
    /// Validate `config` and build the bulkhead. `name` is a static label.
    pub fn new(name: &'static str, config: BulkheadConfig) -> Result<Arc<Self>, PolicyConfigError> {
        config.validate()?;
        Ok(Arc::new(Self {
            name,
            slots: Arc::new(Semaphore::new(config.max_concurrent)),
            config,
            waiting: AtomicUsize::new(0),
            rejected: AtomicU64::new(0),
        }))
    }

    /// Take a slot, waiting in the bounded queue if configured.
    pub async fn acquire<E>(&self) -> Result<BulkheadPermit, ResilienceError<E>> {
        if let Ok(permit) = self.slots.clone().try_acquire_owned() {
            return Ok(BulkheadPermit { _permit: permit });
        }
        let (Some(wait), true) = (self.config.max_wait, self.config.max_queue > 0) else {
            return Err(self.reject());
        };
        let queued = self
            .waiting
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < self.config.max_queue).then_some(count + 1)
            });
        if queued.is_err() {
            return Err(self.reject());
        }
        let _waiting = Waiting(&self.waiting);
        match tokio::time::timeout(wait, self.slots.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(BulkheadPermit { _permit: permit }),
            _ => Err(self.reject()),
        }
    }

    fn reject<E>(&self) -> ResilienceError<E> {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(name: "fox.resilience.bulkhead_full", policy = self.name);
        ResilienceError::BulkheadFull
    }

    /// Current counters.
    pub fn snapshot(&self) -> BulkheadSnapshot {
        BulkheadSnapshot {
            in_flight: self.config.max_concurrent - self.slots.available_permits(),
            waiting: self.waiting.load(Ordering::Acquire),
            rejected_total: self.rejected.load(Ordering::Relaxed),
        }
    }
}

// ---------------------------------------------------------------------------
// Composition

/// A composed set of policies for calls to one dependency. Cheap to clone;
/// breakers and bulkheads are shared between clones.
#[derive(Debug, Clone)]
pub struct Resilience {
    name: &'static str,
    timeout: Option<Duration>,
    retry: Option<Arc<Retry>>,
    breaker: Option<Arc<CircuitBreaker>>,
    bulkhead: Option<Arc<Bulkhead>>,
}

impl Resilience {
    /// An empty policy set. `name` is a static, low-cardinality label (for
    /// example the dependency name) attached to every event.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            timeout: None,
            retry: None,
            breaker: None,
            bulkhead: None,
        }
    }

    /// Bound each attempt to `timeout`, which must be greater than zero and at
    /// most [`MAX_DURATION`].
    pub fn timeout(mut self, timeout: Duration) -> Result<Self, PolicyConfigError> {
        bounded("timeout", timeout)?;
        self.timeout = Some(timeout);
        Ok(self)
    }

    /// Retry failures that the call mode allows (see [`Resilience::call`]).
    pub fn retry(mut self, retry: Retry) -> Self {
        self.retry = Some(Arc::new(retry));
        self
    }

    /// Guard attempts with a shared circuit breaker.
    pub fn circuit_breaker(mut self, breaker: Arc<CircuitBreaker>) -> Self {
        self.breaker = Some(breaker);
        self
    }

    /// Limit concurrent attempts with a shared bulkhead.
    pub fn bulkhead(mut self, bulkhead: Arc<Bulkhead>) -> Self {
        self.bulkhead = Some(bulkhead);
        self
    }

    /// The policy name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Run a non-idempotent operation once. Retries never apply.
    pub async fn call<T, E, F, Fut>(&self, operation: F) -> Result<T, ResilienceError<E>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        self.call_classified(|_| false, operation).await
    }

    /// Run an idempotent operation, retrying any failure (error or timeout).
    pub async fn call_idempotent<T, E, F, Fut>(&self, operation: F) -> Result<T, ResilienceError<E>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        self.call_classified(|_| true, operation).await
    }

    /// Run an operation and retry only the failures `retryable` accepts, for
    /// example errors known to happen before a request was sent.
    pub async fn call_classified<T, E, F, Fut, C>(
        &self,
        retryable: C,
        mut operation: F,
    ) -> Result<T, ResilienceError<E>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, E>>,
        C: Fn(Failure<'_, E>) -> bool,
    {
        let started = Instant::now();
        let mut attempt = 1u32;
        loop {
            let failure = match self.attempt(&mut operation).await {
                Ok(value) => return Ok(value),
                Err(error @ (ResilienceError::CircuitOpen | ResilienceError::BulkheadFull)) => {
                    return Err(Self::exhausted(attempt, error));
                }
                Err(error) => error,
            };
            let classified = match &failure {
                ResilienceError::Timeout => retryable(Failure::Timeout),
                ResilienceError::Inner(error) => retryable(Failure::Inner(error)),
                _ => false,
            };
            let Some(retry) = self.retry.as_ref().filter(|_| classified) else {
                return Err(Self::exhausted(attempt, failure));
            };
            if attempt >= retry.config.max_attempts {
                return Err(Self::exhausted(attempt, failure));
            }
            let delay = retry.delay(attempt);
            if retry
                .config
                .max_elapsed
                .is_some_and(|limit| started.elapsed().saturating_add(delay) > limit)
            {
                return Err(Self::exhausted(attempt, failure));
            }
            tracing::debug!(
                name: "fox.resilience.retry",
                policy = self.name,
                attempt,
                delay_ms = delay.as_millis() as u64
            );
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    fn exhausted<E>(attempts: u32, last: ResilienceError<E>) -> ResilienceError<E> {
        if attempts <= 1 {
            last
        } else {
            ResilienceError::RetriesExhausted {
                attempts,
                last: Box::new(last),
            }
        }
    }

    async fn attempt<T, E, F, Fut>(&self, operation: &mut F) -> Result<T, ResilienceError<E>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let permit = match &self.breaker {
            Some(breaker) => Some(breaker.acquire()?),
            None => None,
        };
        let _slot = match &self.bulkhead {
            Some(bulkhead) => Some(bulkhead.acquire().await?),
            None => None,
        };
        let outcome = match self.timeout {
            Some(limit) => match tokio::time::timeout(limit, operation()).await {
                Ok(result) => result.map_err(ResilienceError::Inner),
                Err(_) => {
                    tracing::debug!(name: "fox.resilience.timeout", policy = self.name);
                    Err(ResilienceError::Timeout)
                }
            },
            None => operation().await.map_err(ResilienceError::Inner),
        };
        if let Some(permit) = permit {
            if outcome.is_ok() {
                permit.success();
            } else {
                permit.failure();
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix_unit_is_in_range_and_seeded() {
        let mut a = SplitMix(7);
        let mut b = SplitMix(7);
        for _ in 0..10_000 {
            let x = a.unit();
            assert!((0.0..1.0).contains(&x));
            assert_eq!(x, b.unit());
        }
    }

    #[test]
    fn configs_reject_out_of_range_values() {
        let retry = RetryConfig {
            max_attempts: 0,
            ..RetryConfig::default()
        };
        assert_eq!(retry.validate().unwrap_err().field, "max_attempts");
        let retry = RetryConfig {
            multiplier: f64::NAN,
            ..RetryConfig::default()
        };
        assert_eq!(retry.validate().unwrap_err().field, "multiplier");
        let breaker = CircuitBreakerConfig {
            trip: TripCondition::FailureRate {
                rate: 0.5,
                window: 5,
                minimum_calls: 6,
            },
            ..CircuitBreakerConfig::default()
        };
        assert_eq!(breaker.validate().unwrap_err().field, "trip.minimum_calls");
        let bulkhead = BulkheadConfig {
            max_concurrent: 1,
            max_queue: 4,
            max_wait: None,
        };
        assert_eq!(bulkhead.validate().unwrap_err().field, "max_wait");
        assert!(Resilience::new("x").timeout(Duration::ZERO).is_err());
    }
}
