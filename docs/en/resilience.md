# Resilience policies

[Guide](index.md) | [Español](../es/resilience.md)

The optional `resilience` feature provides `fox_framework::resilience`:
per-attempt timeouts, retries with exponential backoff and full jitter,
circuit breakers and bulkheads for calls to other services. It is H8-B
([#105](https://github.com/lnavarrocarter/fox-framework/issues/105)) and the
shared base that the H9–H11 adapters use, as the
[adapter ADR](adapters.md) requires.

The feature depends only on `tokio` and `tracing`. It does not require the
`server` feature, so clients and background jobs can use it without the HTTP
server.

```toml
fox-framework = { version = "2.0.0-alpha.1", default-features = false, features = ["resilience"] }
```

## Composition

`Resilience` combines the policies for one dependency. Each attempt goes
through the circuit breaker, then the bulkhead, then the timeout. The retry
loop wraps the attempts and never holds a bulkhead slot while it sleeps.

```rust,ignore
use fox_framework::resilience::*;
use std::time::Duration;

let breaker = CircuitBreaker::new("inventory", CircuitBreakerConfig::default())?;
let bulkhead = Bulkhead::new("inventory", BulkheadConfig {
    max_concurrent: 32,
    max_queue: 64,
    max_wait: Some(Duration::from_millis(200)),
})?;
let policy = Resilience::new("inventory")
    .timeout(Duration::from_secs(2))?
    .retry(Retry::new(RetryConfig::default())?)
    .circuit_breaker(breaker)
    .bulkhead(bulkhead);

let stock = policy.call_idempotent(|| client.get_stock(sku)).await?;
```

`Resilience` is cheap to clone. Clones share the breaker and the bulkhead, so
build them once per dependency and keep them for the life of the process.

## Retries are explicit

Repeating an operation that already took effect, such as a payment or an
`INSERT`, is a bug. The caller therefore chooses for every call:

| Method | Retries |
| --- | --- |
| `call` | Never. For non-idempotent operations. |
| `call_idempotent` | Any error or timeout. For reads and idempotent writes. |
| `call_classified(classifier, …)` | Only the `Failure` values the classifier accepts, for example errors known to happen before a request was sent. |

A timeout counts as a failure whose effect is unknown: `call` does not retry
it, and a classifier sees it as `Failure::Timeout`.

## Policies

| Policy | Configuration | Behaviour |
| --- | --- | --- |
| Timeout | `Resilience::timeout(d)`, `d > 0` | Bounds each attempt, not the whole call. |
| `Retry` | `RetryConfig`: `max_attempts` (1–100, default 3), `initial_backoff` (100 ms), `max_backoff` (5 s), `multiplier` (2), `max_elapsed` (30 s), `seed` | The delay before retry *n* is uniform in `[0, min(max_backoff, initial × multiplier^(n-1))]` (full jitter). Stops early if the next delay would pass `max_elapsed`. |
| `CircuitBreaker` | `CircuitBreakerConfig`: `trip` (`ConsecutiveFailures(n)` or `FailureRate { rate, window, minimum_calls }`, window ≤ 10,000), `cooldown` (30 s), `half_open_probes` (1) | Closed → open when the trip condition holds; open rejects calls without running them; after `cooldown`, up to `half_open_probes` probes run; all must succeed to close, and any failure reopens. |
| `Bulkhead` | `BulkheadConfig`: `max_concurrent` (64), `max_queue` (0), `max_wait` | Limits concurrent attempts; up to `max_queue` callers wait at most `max_wait`; the rest are rejected at once. |

Every duration (timeout, backoffs, `max_elapsed`, `cooldown`, `max_wait`)
must be greater than zero and at most one day (`MAX_DURATION`). Every
configuration has a `validate()` method, and constructors reject values
outside these bounds with `PolicyConfigError`.

Each half-open phase is a separate round: a slow probe from an earlier round
that finishes later neither frees a slot nor counts towards closing the
current round. The failure-rate trip compares `failures / calls >= rate`, so
the exact threshold (for example 3 of 10 with `rate: 0.3`) trips.

## Errors

Calls return `ResilienceError<E>`:

- `Timeout`: the only attempt timed out.
- `CircuitOpen`: the breaker rejected the call; the operation did not run.
- `BulkheadFull`: no slot and no room or time to wait; the operation did not run.
- `Inner(E)`: the operation failed and was not retried.
- `RetriesExhausted { attempts, last }`: several attempts were made; `last` is
  the final failure. A retry that finds the circuit open stops there, with
  `last = CircuitOpen`.

## Observability

Policies emit `tracing` events with stable names. Their only fields are the
static policy name and small numbers, never call arguments or errors, so they
are safe as metric labels.

| Event | Level | Fields |
| --- | --- | --- |
| `fox.resilience.retry` | debug | `policy`, `attempt`, `delay_ms` |
| `fox.resilience.timeout` | debug | `policy` |
| `fox.resilience.circuit_state` | info | `policy`, `from`, `to` |
| `fox.resilience.circuit_rejected` | debug | `policy` |
| `fox.resilience.bulkhead_full` | debug | `policy` |

`CircuitBreaker::snapshot()` returns the state, the outcomes in the window,
and the rejected and opened totals; `Bulkhead::snapshot()` returns the running
and waiting calls and the rejected total. The H8-C OpenTelemetry exporter
([#106](https://github.com/lnavarrocarter/fox-framework/issues/106)) will
publish them as metrics.

## Limits

- The jitter generator is SplitMix64 seeded from the process's hash
  randomness. It is not cryptographic and does not need to be.
- The breaker counts every error and timeout as a failure. Classifying which
  errors should not count is left to the adapters.
- Policies do not cancel work already sent to a remote service: a timeout only
  stops waiting for it.
