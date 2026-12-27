//! Opt-in liveness and readiness endpoints with bounded, cached health checks.
//!
//! Register checks with [`App::health_check`](crate::App::health_check) and
//! mount the endpoints with [`App::health_endpoints`](crate::App::health_endpoints).
//! Liveness (`/healthz` by default) only reports that the process is serving
//! requests and never runs checks. Readiness (`/readyz` by default) runs every
//! registered check concurrently under a total deadline, caches the result for
//! [`HealthConfig::cache_ttl`] so probes cannot amplify load, and reports `503`
//! while the server drains on shutdown.
//!
//! Responses contain only check names and `pass`/`fail` states. Failure
//! details are logged with `tracing`, never returned to the client.

use crate::{ConfigError, HttpError, Response, StatusCode, json};
use http::{HeaderValue, header};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    error::Error,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{task::JoinSet, time::Instant};

/// Error a health check may return. It is logged, never sent to clients.
pub type CheckError = Box<dyn Error + Send + Sync>;

/// Boxed future returned by [`HealthCheck::check`].
pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = Result<(), CheckError>> + Send + 'a>>;

/// Default per-check deadline.
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

const MAX_NAME_BYTES: usize = 64;
const MAX_CHECKS: usize = 64;
pub(crate) const MAX_CACHE_TTL: Duration = Duration::from_secs(60);
pub(crate) const MAX_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_SHUTDOWN_GRACE: Duration = Duration::from_secs(300);

/// A dependency probe used by the readiness endpoint.
///
/// Adapters implement this trait for their pools and clients; applications can
/// also wrap a closure with [`from_fn`].
pub trait HealthCheck: Send + Sync + 'static {
    /// Stable name reported in readiness responses: 1 to 64 bytes of
    /// lowercase ASCII letters, digits, `-`, `_` or `.`.
    fn name(&self) -> &str;

    /// Whether a failure makes the application unready. Optional checks only
    /// degrade the reported status. Defaults to `true`.
    fn required(&self) -> bool {
        true
    }

    /// Deadline for one run of this check. Exceeding it counts as a failure.
    /// It is additionally capped by [`HealthConfig::total_timeout`].
    fn timeout(&self) -> Duration {
        DEFAULT_CHECK_TIMEOUT
    }

    /// Probe the dependency once.
    fn check(&self) -> CheckFuture<'_>;
}

/// A [`HealthCheck`] built from an async closure. See [`from_fn`].
pub struct FnCheck<F> {
    name: String,
    required: bool,
    timeout: Duration,
    probe: F,
}

/// Build a required health check named `name` from an async closure.
///
/// ```
/// let check = fox_framework::health::from_fn("cache", || async { Ok(()) })
///     .optional()
///     .with_timeout(std::time::Duration::from_millis(500));
/// # let _ = check;
/// ```
pub fn from_fn<F, Fut>(name: impl Into<String>, probe: F) -> FnCheck<F>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), CheckError>> + Send + 'static,
{
    FnCheck {
        name: name.into(),
        required: true,
        timeout: DEFAULT_CHECK_TIMEOUT,
        probe,
    }
}

impl<F> FnCheck<F> {
    /// Report failures as `degraded` instead of making the app unready.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Set this check's deadline.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl<F, Fut> HealthCheck for FnCheck<F>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), CheckError>> + Send + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin((self.probe)())
    }
}

/// Paths and bounds for the health endpoints.
#[derive(Clone, Debug)]
pub struct HealthConfig {
    /// Liveness path. Defaults to `/healthz`.
    pub liveness_path: String,
    /// Readiness path. Defaults to `/readyz`.
    pub readiness_path: String,
    /// How long a readiness result is reused. Defaults to one second; zero
    /// disables caching. At most 60 seconds.
    pub cache_ttl: Duration,
    /// Deadline for one readiness evaluation, across all checks. Checks still
    /// running when it expires are reported as failed. Defaults to 5 seconds.
    pub total_timeout: Duration,
    /// After shutdown is requested, keep accepting connections for this long
    /// while readiness reports `503`, so load balancers stop routing traffic
    /// before the listener closes. Defaults to zero.
    pub shutdown_grace: Duration,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            liveness_path: "/healthz".into(),
            readiness_path: "/readyz".into(),
            cache_ttl: Duration::from_secs(1),
            total_timeout: Duration::from_secs(5),
            shutdown_grace: Duration::ZERO,
        }
    }
}

impl HealthConfig {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.liveness_path == self.readiness_path {
            return Err(ConfigError("health endpoint paths must differ"));
        }
        if self.cache_ttl > MAX_CACHE_TTL {
            return Err(ConfigError("health cache_ttl must be at most 60 seconds"));
        }
        if self.total_timeout.is_zero() || self.total_timeout > MAX_TOTAL_TIMEOUT {
            return Err(ConfigError(
                "health total_timeout must be between 1 ns and 60 seconds",
            ));
        }
        if self.shutdown_grace > MAX_SHUTDOWN_GRACE {
            return Err(ConfigError(
                "health shutdown_grace must be at most 300 seconds",
            ));
        }
        Ok(())
    }
}

/// Aggregate readiness state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Every check passed.
    Pass,
    /// Only optional checks failed; the app still receives traffic.
    Degraded,
    /// A required check failed, or the server is draining.
    Fail,
}

/// Outcome of one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// The check succeeded within its deadline.
    Pass,
    /// The check failed, panicked or timed out.
    Fail,
}

#[derive(Clone, Debug, Serialize)]
struct Report {
    status: Status,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    draining: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    checks: BTreeMap<String, CheckStatus>,
}

/// `(name, required, timeout)` of each check and the `(liveness, readiness)`
/// paths, if mounted.
pub(crate) type CheckOverview = (Vec<(String, bool, Duration)>, Option<(String, String)>);

/// Shared state behind the readiness endpoint and the server's shutdown.
#[derive(Default)]
pub(crate) struct HealthState {
    checks: Mutex<Vec<Arc<dyn HealthCheck>>>,
    config: OnceLock<HealthConfig>,
    draining: AtomicBool,
    cache: tokio::sync::Mutex<Option<(Instant, Report)>>,
    /// Number of completed evaluations, read before waiting for `cache`.
    evaluations: AtomicU64,
}

impl HealthState {
    pub(crate) fn add(&self, check: Arc<dyn HealthCheck>) -> Result<(), ConfigError> {
        let name = check.name();
        if name.is_empty()
            || name.len() > MAX_NAME_BYTES
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
        {
            return Err(ConfigError(
                "health check names must be 1-64 bytes of lowercase letters, digits, '-', '_' or '.'",
            ));
        }
        if check.timeout().is_zero() {
            return Err(ConfigError("health check timeouts must be positive"));
        }
        let mut checks = self.checks.lock().expect("health registry poisoned");
        if checks.len() >= MAX_CHECKS {
            return Err(ConfigError("at most 64 health checks may be registered"));
        }
        if checks.iter().any(|existing| existing.name() == name) {
            return Err(ConfigError("health check names must be unique"));
        }
        checks.push(check);
        Ok(())
    }

    /// Name, required flag and timeout of every check, and the mounted
    /// endpoint paths, for `App::describe`. Never runs a check.
    pub(crate) fn describe(&self) -> CheckOverview {
        let checks = self
            .checks
            .lock()
            .expect("health registry poisoned")
            .iter()
            .map(|check| (check.name().to_owned(), check.required(), check.timeout()))
            .collect();
        let endpoints = self
            .config
            .get()
            .map(|config| (config.liveness_path.clone(), config.readiness_path.clone()));
        (checks, endpoints)
    }

    pub(crate) fn configure(&self, config: HealthConfig) -> Result<(), ConfigError> {
        config.validate()?;
        self.config
            .set(config)
            .map_err(|_| ConfigError("health endpoints are already mounted"))
    }

    /// Mark the server as draining and return how long to keep accepting.
    pub(crate) fn begin_drain(&self) -> Duration {
        self.draining.store(true, Ordering::SeqCst);
        self.config
            .get()
            .map_or(Duration::ZERO, |config| config.shutdown_grace)
    }

    async fn readiness(&self) -> Report {
        if self.draining.load(Ordering::SeqCst) {
            return Report {
                status: Status::Fail,
                draining: true,
                checks: BTreeMap::new(),
            };
        }
        let config = self.config.get().cloned().unwrap_or_default();
        // Single flight: a probe that waited while another evaluation ran
        // reuses that result even when it is already older than `cache_ttl`
        // (including `cache_ttl = 0`), so waiters never evaluate serially.
        let seen = self.evaluations.load(Ordering::Acquire);
        let mut cache = self.cache.lock().await;
        if let Some((at, report)) = cache.as_ref()
            && (self.evaluations.load(Ordering::Acquire) != seen
                || (!config.cache_ttl.is_zero() && at.elapsed() < config.cache_ttl))
        {
            return report.clone();
        }
        let checks = self
            .checks
            .lock()
            .expect("health registry poisoned")
            .clone();
        let report = evaluate(&checks, config.total_timeout).await;
        *cache = Some((Instant::now(), report.clone()));
        self.evaluations.fetch_add(1, Ordering::Release);
        report
    }
}

async fn evaluate(checks: &[Arc<dyn HealthCheck>], total: Duration) -> Report {
    let mut results = vec![CheckStatus::Fail; checks.len()];
    let mut tasks = JoinSet::new();
    for (index, check) in checks.iter().enumerate() {
        let check = check.clone();
        let limit = check.timeout().min(total);
        tasks.spawn(async move {
            let outcome = tokio::time::timeout(limit, check.check()).await;
            let status = match outcome {
                Ok(Ok(())) => CheckStatus::Pass,
                Ok(Err(error)) => {
                    tracing::warn!(check = check.name(), %error, "health check failed");
                    CheckStatus::Fail
                }
                Err(_) => {
                    tracing::warn!(check = check.name(), ?limit, "health check timed out");
                    CheckStatus::Fail
                }
            };
            (index, status)
        });
    }
    let collect = async {
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, status)) => results[index] = status,
                Err(error) => tracing::warn!(%error, "health check task failed"),
            }
        }
    };
    if tokio::time::timeout(total, collect).await.is_err() {
        tracing::warn!(?total, "health evaluation exceeded its total deadline");
    }
    // Dropping the JoinSet aborts checks still running; they stay `fail`.
    let mut status = Status::Pass;
    let mut named = BTreeMap::new();
    for (check, result) in checks.iter().zip(results) {
        if result == CheckStatus::Fail {
            if check.required() {
                status = Status::Fail;
            } else if status == Status::Pass {
                status = Status::Degraded;
            }
        }
        named.insert(check.name().to_owned(), result);
    }
    Report {
        status,
        draining: false,
        checks: named,
    }
}

fn respond(report: &impl Serialize, ok: bool) -> Result<Response, HttpError> {
    let mut response = json(report)?;
    if !ok {
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(crate) fn liveness() -> Result<Response, HttpError> {
    #[derive(Serialize)]
    struct Live {
        status: Status,
    }
    respond(
        &Live {
            status: Status::Pass,
        },
        true,
    )
}

pub(crate) async fn readiness(state: &HealthState) -> Result<Response, HttpError> {
    let report = state.readiness().await;
    respond(&report, report.status != Status::Fail)
}
