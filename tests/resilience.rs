//! Deterministic resilience tests: time is paused, so sleeps and timeouts
//! advance instantly and exactly.

use fox_framework::resilience::{
    BreakerPermit, BreakerState, Bulkhead, BulkheadConfig, CircuitBreaker, CircuitBreakerConfig,
    Failure, MAX_DURATION, Resilience, ResilienceError, Retry, RetryConfig, TripCondition,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

fn retry(max_attempts: u32) -> Retry {
    Retry::new(RetryConfig {
        max_attempts,
        initial_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_millis(1_000),
        multiplier: 2.0,
        max_elapsed: None,
        seed: Some(42),
    })
    .unwrap()
}

fn consecutive_breaker(failures: u32, probes: u32) -> Arc<CircuitBreaker> {
    CircuitBreaker::new(
        "test",
        CircuitBreakerConfig {
            trip: TripCondition::ConsecutiveFailures(failures),
            cooldown: Duration::from_secs(10),
            half_open_probes: probes,
        },
    )
    .unwrap()
}

#[test]
fn backoff_ceilings_grow_exponentially_up_to_the_cap() {
    let retry = retry(10);
    let expected = [100, 200, 400, 800, 1_000, 1_000];
    for (index, millis) in expected.iter().enumerate() {
        assert_eq!(
            retry.backoff_ceiling(index as u32 + 1),
            Duration::from_millis(*millis)
        );
    }
    assert_eq!(
        retry.backoff_ceiling(u32::MAX),
        Duration::from_millis(1_000)
    );
}

#[test]
fn full_jitter_stays_within_the_ceiling_and_spreads() {
    let retry = retry(10);
    let ceiling = retry.backoff_ceiling(3);
    let delays: Vec<_> = (0..1_000).map(|_| retry.delay(3)).collect();
    assert!(delays.iter().all(|delay| *delay <= ceiling));
    let low = delays.iter().filter(|d| **d < ceiling / 2).count();
    assert!((350..650).contains(&low), "jitter is not spread: {low}");
}

#[test]
fn seeded_jitter_is_reproducible() {
    let a: Vec<_> = (1..20).map(|n| retry(30).delay(n)).collect();
    let b: Vec<_> = (1..20).map(|n| retry(30).delay(n)).collect();
    assert_eq!(a, b);
}

#[tokio::test(start_paused = true)]
async fn idempotent_calls_retry_with_bounded_sleeps() {
    let policy = Resilience::new("idempotent").retry(retry(4));
    let calls = AtomicU32::new(0);
    let started = Instant::now();
    let mut stamps = Vec::new();
    let result: Result<(), ResilienceError<&str>> = policy
        .call_idempotent(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            stamps.push(started.elapsed());
            async { Err("down") }
        })
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    match result {
        Err(ResilienceError::RetriesExhausted { attempts: 4, last }) => {
            assert!(matches!(*last, ResilienceError::Inner("down")));
        }
        other => panic!("unexpected result: {other:?}"),
    }
    for (retry_index, pair) in stamps.windows(2).enumerate() {
        let slept = pair[1] - pair[0];
        let ceiling = Duration::from_millis(100 << retry_index);
        assert!(slept <= ceiling, "retry {retry_index} slept {slept:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn non_idempotent_calls_never_retry() {
    let policy = Resilience::new("payment").retry(retry(5));
    let calls = AtomicU32::new(0);
    let result: Result<(), ResilienceError<&str>> = policy
        .call(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err("declined") }
        })
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(result, Err(ResilienceError::Inner("declined"))));
}

#[tokio::test(start_paused = true)]
async fn the_classifier_decides_which_failures_retry() {
    let policy = Resilience::new("classified").retry(retry(5));
    let calls = AtomicU32::new(0);
    let result: Result<u32, ResilienceError<&str>> = policy
        .call_classified(
            |failure| matches!(failure, Failure::Inner(&"not sent")),
            || {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    match call {
                        0 | 1 => Err("not sent"),
                        _ => Err("rejected"),
                    }
                }
            },
        )
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    match result {
        Err(ResilienceError::RetriesExhausted { attempts: 3, last }) => {
            assert_eq!(last.inner(), Some(&"rejected"));
        }
        other => panic!("unexpected result: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn max_elapsed_stops_retrying_early() {
    let policy = Resilience::new("elapsed").retry(
        Retry::new(RetryConfig {
            max_attempts: 50,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(1),
            multiplier: 1.0,
            max_elapsed: Some(Duration::from_secs(3)),
            seed: Some(1),
        })
        .unwrap(),
    );
    let started = Instant::now();
    let calls = AtomicU32::new(0);
    let _: Result<(), ResilienceError<()>> = policy
        .call_idempotent(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(()) }
        })
        .await;
    assert!(started.elapsed() <= Duration::from_secs(3));
    assert!(calls.load(Ordering::SeqCst) < 50);
}

#[tokio::test(start_paused = true)]
async fn attempts_time_out_and_timeouts_follow_the_idempotency_gate() {
    let policy = Resilience::new("slow")
        .timeout(Duration::from_millis(50))
        .unwrap()
        .retry(retry(3));
    let slow = || async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok::<_, ()>(())
    };
    assert!(matches!(
        policy.call(slow).await,
        Err(ResilienceError::Timeout)
    ));
    match policy.call_idempotent(slow).await {
        Err(ResilienceError::RetriesExhausted { attempts: 3, last }) => {
            assert!(matches!(*last, ResilienceError::Timeout));
        }
        other => panic!("unexpected result: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn breaker_opens_rejects_probes_and_closes() {
    let breaker = consecutive_breaker(3, 1);
    let policy = Resilience::new("dep").circuit_breaker(breaker.clone());
    for _ in 0..3 {
        let _: Result<(), _> = policy.call(|| async { Err("boom") }).await;
    }
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
    assert_eq!(breaker.snapshot().opened_total, 1);

    let calls = AtomicU32::new(0);
    let rejected: Result<(), ResilienceError<&str>> = policy
        .call(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
        .await;
    assert!(matches!(rejected, Err(ResilienceError::CircuitOpen)));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "open circuit ran the call");
    assert_eq!(breaker.snapshot().rejected_total, 1);

    // After the cooldown a failing probe reopens the circuit...
    tokio::time::advance(Duration::from_secs(10)).await;
    let _: Result<(), _> = policy.call(|| async { Err("still down") }).await;
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
    assert_eq!(breaker.snapshot().opened_total, 2);

    // ...and a successful one closes it.
    tokio::time::advance(Duration::from_secs(10)).await;
    let ok: Result<(), ResilienceError<&str>> = policy.call(|| async { Ok(()) }).await;
    assert!(ok.is_ok());
    assert_eq!(breaker.snapshot().state, BreakerState::Closed);
}

#[tokio::test(start_paused = true)]
async fn half_open_admits_only_the_configured_probes() {
    let breaker = consecutive_breaker(1, 2);
    breaker.acquire::<()>().unwrap().failure();
    tokio::time::advance(Duration::from_secs(10)).await;

    let first = breaker.acquire::<()>().unwrap();
    let second = breaker.acquire::<()>().unwrap();
    assert_eq!(breaker.snapshot().state, BreakerState::HalfOpen);
    assert!(matches!(
        breaker.acquire::<()>(),
        Err(ResilienceError::CircuitOpen)
    ));
    // A cancelled probe frees its slot without deciding anything.
    drop(second);
    let third = breaker.acquire::<()>().unwrap();
    first.success();
    assert_eq!(breaker.snapshot().state, BreakerState::HalfOpen);
    third.success();
    assert_eq!(breaker.snapshot().state, BreakerState::Closed);
}

#[tokio::test(start_paused = true)]
async fn failure_rate_trips_only_after_minimum_calls() {
    let breaker = CircuitBreaker::new(
        "rate",
        CircuitBreakerConfig {
            trip: TripCondition::FailureRate {
                rate: 0.5,
                window: 4,
                minimum_calls: 4,
            },
            cooldown: Duration::from_secs(1),
            half_open_probes: 1,
        },
    )
    .unwrap();
    breaker.acquire::<()>().unwrap().failure();
    breaker.acquire::<()>().unwrap().failure();
    breaker.acquire::<()>().unwrap().success();
    assert_eq!(breaker.snapshot().state, BreakerState::Closed);
    assert_eq!(breaker.snapshot().window_failures, 2);
    breaker.acquire::<()>().unwrap().success();
    // 2 failures out of 4 reaches 50%.
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
}

#[tokio::test(start_paused = true)]
async fn failure_rate_window_forgets_old_outcomes() {
    let breaker = CircuitBreaker::new(
        "window",
        CircuitBreakerConfig {
            trip: TripCondition::FailureRate {
                rate: 0.75,
                window: 4,
                minimum_calls: 4,
            },
            cooldown: Duration::from_secs(1),
            half_open_probes: 1,
        },
    )
    .unwrap();
    for success in [false, false, true, true, true, false, false] {
        let permit = breaker.acquire::<()>().unwrap();
        if success {
            permit.success();
        } else {
            permit.failure();
        }
    }
    let snapshot = breaker.snapshot();
    assert_eq!(snapshot.window_calls, 4);
    assert_eq!(snapshot.window_failures, 2);
    assert_eq!(snapshot.state, BreakerState::Closed);
}

#[tokio::test(start_paused = true)]
async fn bulkhead_rejects_when_full_and_queues_within_limits() {
    let bulkhead = Bulkhead::new(
        "pool",
        BulkheadConfig {
            max_concurrent: 1,
            max_queue: 1,
            max_wait: Some(Duration::from_millis(100)),
        },
    )
    .unwrap();
    let held = bulkhead.acquire::<()>().await.unwrap();
    assert_eq!(bulkhead.snapshot().in_flight, 1);

    // One caller may queue; a second queued caller is rejected at once.
    let queued = {
        let bulkhead = bulkhead.clone();
        tokio::spawn(async move { bulkhead.acquire::<()>().await.is_ok() })
    };
    tokio::task::yield_now().await;
    assert_eq!(bulkhead.snapshot().waiting, 1);
    assert!(matches!(
        bulkhead.acquire::<()>().await,
        Err(ResilienceError::BulkheadFull)
    ));

    // The queued caller gives up when its wait expires.
    tokio::time::advance(Duration::from_millis(150)).await;
    assert!(!queued.await.unwrap());
    assert_eq!(bulkhead.snapshot().waiting, 0);
    assert_eq!(bulkhead.snapshot().rejected_total, 2);

    drop(held);
    assert!(bulkhead.acquire::<()>().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn bulkhead_without_queue_rejects_through_the_policy() {
    let bulkhead = Bulkhead::new(
        "single",
        BulkheadConfig {
            max_concurrent: 1,
            max_queue: 0,
            max_wait: None,
        },
    )
    .unwrap();
    let policy = Resilience::new("single").bulkhead(bulkhead.clone());
    let _held = bulkhead.acquire::<()>().await.unwrap();
    let calls = AtomicU32::new(0);
    let result: Result<(), ResilienceError<()>> = policy
        .call_idempotent(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
        .await;
    assert!(matches!(result, Err(ResilienceError::BulkheadFull)));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn retries_stop_when_the_circuit_opens() {
    let breaker = consecutive_breaker(2, 1);
    let policy = Resilience::new("combo")
        .circuit_breaker(breaker.clone())
        .retry(retry(10));
    let calls = AtomicU32::new(0);
    let result: Result<(), ResilienceError<&str>> = policy
        .call_idempotent(|| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err("boom") }
        })
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    match result {
        Err(ResilienceError::RetriesExhausted { attempts: 3, last }) => {
            assert!(matches!(*last, ResilienceError::CircuitOpen));
        }
        other => panic!("unexpected result: {other:?}"),
    }
}

/// Opens a two-probe breaker, starts a slow probe in round 1, fails round 1
/// with a second probe, and waits for the cooldown. Returns the breaker and
/// the still-running round-1 probe.
async fn breaker_with_stale_probe() -> (Arc<CircuitBreaker>, BreakerPermit) {
    let breaker = consecutive_breaker(1, 2);
    breaker.acquire::<()>().unwrap().failure();
    tokio::time::advance(Duration::from_secs(10)).await;
    let slow = breaker.acquire::<()>().unwrap();
    breaker.acquire::<()>().unwrap().failure();
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
    tokio::time::advance(Duration::from_secs(10)).await;
    (breaker, slow)
}

#[tokio::test(start_paused = true)]
async fn stale_probe_outcomes_do_not_decide_the_next_round() {
    let (breaker, slow) = breaker_with_stale_probe().await;
    let first = breaker.acquire::<()>().unwrap();
    let second = breaker.acquire::<()>().unwrap();
    // The round-1 probe finishes now: it must not free a slot or count.
    slow.success();
    assert!(
        matches!(breaker.acquire::<()>(), Err(ResilienceError::CircuitOpen)),
        "a stale probe freed a slot of the new round"
    );
    first.success();
    assert_eq!(
        breaker.snapshot().state,
        BreakerState::HalfOpen,
        "a stale probe counted towards closing the new round"
    );
    second.success();
    assert_eq!(breaker.snapshot().state, BreakerState::Closed);
}

#[tokio::test(start_paused = true)]
async fn dropped_stale_probes_do_not_free_new_round_slots() {
    let (breaker, slow) = breaker_with_stale_probe().await;
    let _first = breaker.acquire::<()>().unwrap();
    let _second = breaker.acquire::<()>().unwrap();
    drop(slow); // a cancelled probe from the previous round
    assert!(matches!(
        breaker.acquire::<()>(),
        Err(ResilienceError::CircuitOpen)
    ));
}

#[tokio::test(start_paused = true)]
async fn failure_rate_trips_exactly_at_the_threshold() {
    let breaker = CircuitBreaker::new(
        "exact",
        CircuitBreakerConfig {
            trip: TripCondition::FailureRate {
                rate: 0.3,
                window: 10,
                minimum_calls: 10,
            },
            cooldown: Duration::from_secs(1),
            half_open_probes: 1,
        },
    )
    .unwrap();
    for index in 0..10 {
        let permit = breaker.acquire::<()>().unwrap();
        if index < 3 {
            permit.failure();
        } else {
            permit.success();
        }
    }
    // 3 / 10 is exactly the configured 30% (0.3 × 10 would be 3.0000000000000004).
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
}

#[test]
fn durations_beyond_one_day_are_rejected() {
    let huge = Duration::MAX;
    let base = RetryConfig {
        seed: Some(1),
        ..RetryConfig::default()
    };
    for config in [
        RetryConfig {
            max_backoff: huge,
            ..base.clone()
        },
        RetryConfig {
            initial_backoff: huge,
            max_backoff: huge,
            ..base.clone()
        },
        RetryConfig {
            max_elapsed: Some(huge),
            ..base.clone()
        },
    ] {
        assert!(Retry::new(config).is_err());
    }
    let breaker = CircuitBreakerConfig {
        cooldown: huge,
        ..CircuitBreakerConfig::default()
    };
    assert!(CircuitBreaker::new("huge", breaker).is_err());
    let bulkhead = BulkheadConfig {
        max_concurrent: 1,
        max_queue: 1,
        max_wait: Some(huge),
    };
    assert!(Bulkhead::new("huge", bulkhead).is_err());
    assert!(Resilience::new("huge").timeout(huge).is_err());
    assert!(Resilience::new("day").timeout(MAX_DURATION).is_ok());
}

#[tokio::test(start_paused = true)]
async fn maximum_durations_do_not_panic_at_call_time() {
    let retry = Retry::new(RetryConfig {
        max_attempts: 100,
        initial_backoff: MAX_DURATION,
        max_backoff: MAX_DURATION,
        multiplier: 1e300,
        max_elapsed: Some(MAX_DURATION),
        seed: Some(3),
    })
    .unwrap();
    assert_eq!(retry.backoff_ceiling(u32::MAX), MAX_DURATION);
    let breaker = CircuitBreaker::new(
        "day",
        CircuitBreakerConfig {
            trip: TripCondition::ConsecutiveFailures(1),
            cooldown: MAX_DURATION,
            half_open_probes: 1,
        },
    )
    .unwrap();
    let policy = Resilience::new("day")
        .timeout(MAX_DURATION)
        .unwrap()
        .retry(retry)
        .circuit_breaker(breaker.clone());
    let result: Result<(), ResilienceError<()>> =
        policy.call_idempotent(|| async { Err(()) }).await;
    assert!(result.is_err());
    assert_eq!(breaker.snapshot().state, BreakerState::Open);
}
