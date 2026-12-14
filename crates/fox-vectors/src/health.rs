//! A readiness check shared by every backend.

use crate::{BoxFuture, VectorError};
use fox_framework::health::{CheckFuture, HealthCheck};
use std::time::Duration;

/// Something a [`StoreHealth`] can probe: a cheap call that proves the
/// backend is reachable and the credentials work.
pub trait Probe: Send + Sync + 'static {
    /// Run the probe once.
    fn probe(&self) -> BoxFuture<'_, Result<(), VectorError>>;
}

/// A readiness [`HealthCheck`] around a backend [`Probe`]. Required by
/// default and named after the backend (`qdrant`, `chroma`, `pinecone`,
/// `pgvector`). Failures report only the error kind.
#[derive(Clone, Debug)]
pub struct StoreHealth<P> {
    probe: P,
    name: String,
    required: bool,
    timeout: Duration,
}

impl<P: Probe> StoreHealth<P> {
    /// A required check called `name` with a `timeout` deadline.
    pub fn new(probe: P, name: impl Into<String>, timeout: Duration) -> Self {
        Self {
            probe,
            name: name.into(),
            required: true,
            timeout,
        }
    }

    /// Rename the check (1–64 bytes of `a-z`, `0-9`, `-`, `_`, `.`).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Make a failure only degrade readiness.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Change the deadline.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl<P: Probe> HealthCheck for StoreHealth<P> {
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
        Box::pin(async move { self.probe.probe().await.map_err(Into::into) })
    }
}
