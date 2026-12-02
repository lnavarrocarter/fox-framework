//! Opt-in transport observations with finite counters and a bounded event ring.

use crate::{ConfigError, HttpError, Method};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static REQUEST_IDS: AtomicU64 = AtomicU64::new(1);

/// One completed request; no raw path, query, body, credentials or peer label.
#[derive(Clone, Debug)]
pub struct Completion {
    /// Generated process-local correlation identifier, never copied from a header.
    pub request_id: String,
    /// A standard HTTP method or the fixed label `OTHER`.
    pub method: &'static str,
    /// Registered route pattern, or `unmatched`; never substituted path values.
    pub route: String,
    /// Response status, or `None` if the request future was dropped.
    pub status: Option<u16>,
    /// Elapsed transport processing time.
    pub elapsed: Duration,
}

/// Approximate concurrent counter snapshot, with no dynamically created labels.
#[derive(Debug)]
pub struct Snapshot {
    /// Requests currently processing headers-complete bodies/handlers.
    pub active: u64,
    /// Completed or dropped request futures.
    pub completed: u64,
    /// Nonzero response counts; key zero means cancellation before a response.
    pub statuses: BTreeMap<u16, u64>,
    /// Connection parse/read errors, including before a request can be formed.
    pub transport_errors: u64,
    /// Connections refused by the configured connection ceiling.
    pub rejected_connections: u64,
}

struct State {
    active: AtomicU64,
    completed: AtomicU64,
    statuses: [AtomicU64; 1000],
    transport_errors: AtomicU64,
    rejected_connections: AtomicU64,
    capacity: usize,
    events: Mutex<VecDeque<Completion>>,
}

/// Shared bounded transport instrumentation; no global metrics or implicit route.
#[derive(Clone)]
pub struct Observability(Arc<State>);

#[derive(Clone)]
pub(crate) struct RequestMetadata {
    pub(crate) id: String,
    pub(crate) pattern: Option<String>,
}

pub(crate) struct Observation {
    observer: Observability,
    event: Completion,
    started: Instant,
    finished: bool,
}

impl Observability {
    /// Retain at most `event_capacity` recent completions (0..=4096).
    ///
    /// Counters and structured tracing remain enabled at capacity zero.
    pub fn new(event_capacity: usize) -> Result<Self, ConfigError> {
        if event_capacity > 4096 {
            return Err(ConfigError(
                "observation event capacity must not exceed 4096",
            ));
        }
        Ok(Self(Arc::new(State {
            active: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            statuses: std::array::from_fn(|_| AtomicU64::new(0)),
            transport_errors: AtomicU64::new(0),
            rejected_connections: AtomicU64::new(0),
            capacity: event_capacity,
            events: Mutex::new(VecDeque::with_capacity(event_capacity)),
        })))
    }

    /// Read finite counters without retaining arbitrary request labels.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            active: self.0.active.load(Ordering::Relaxed),
            completed: self.0.completed.load(Ordering::Relaxed),
            statuses: self
                .0
                .statuses
                .iter()
                .enumerate()
                .filter_map(|(status, count)| {
                    let count = count.load(Ordering::Relaxed);
                    (count != 0).then_some((status as u16, count))
                })
                .collect(),
            transport_errors: self.0.transport_errors.load(Ordering::Relaxed),
            rejected_connections: self.0.rejected_connections.load(Ordering::Relaxed),
        }
    }

    /// Drain the bounded recent-event ring; historical events are not accumulated.
    pub fn take_events(&self) -> Vec<Completion> {
        self.0
            .events
            .lock()
            .expect("observation lock poisoned")
            .drain(..)
            .collect()
    }

    pub(crate) fn begin(
        &self,
        method: &Method,
        pattern: Option<&str>,
    ) -> Result<Observation, HttpError> {
        let id = REQUEST_IDS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| HttpError::internal("request correlation identifier range exhausted"))?;
        let method = match method.as_str() {
            "GET" => "GET",
            "HEAD" => "HEAD",
            "POST" => "POST",
            "PUT" => "PUT",
            "PATCH" => "PATCH",
            "DELETE" => "DELETE",
            "OPTIONS" => "OPTIONS",
            "TRACE" => "TRACE",
            "CONNECT" => "CONNECT",
            _ => "OTHER",
        };
        self.0.active.fetch_add(1, Ordering::Relaxed);
        Ok(Observation {
            observer: self.clone(),
            event: Completion {
                request_id: format!("fox-{id:x}"),
                method,
                route: pattern.unwrap_or("unmatched").into(),
                status: None,
                elapsed: Duration::ZERO,
            },
            started: Instant::now(),
            finished: false,
        })
    }

    pub(crate) fn transport_error(&self) {
        self.0.transport_errors.fetch_add(1, Ordering::Relaxed);
        tracing::warn!("HTTP transport failure");
    }

    pub(crate) fn connection_rejected(&self) {
        self.0.rejected_connections.fetch_add(1, Ordering::Relaxed);
    }
}

impl Observation {
    pub(crate) fn metadata(&self, pattern: Option<&str>) -> RequestMetadata {
        RequestMetadata {
            id: self.event.request_id.clone(),
            pattern: pattern.map(str::to_owned),
        }
    }

    pub(crate) fn finish(mut self, status: u16) -> String {
        self.event.status = Some(status);
        self.record();
        self.event.request_id.clone()
    }

    fn record(&mut self) {
        self.event.elapsed = self.started.elapsed();
        let state = &self.observer.0;
        state.active.fetch_sub(1, Ordering::Relaxed);
        state.completed.fetch_add(1, Ordering::Relaxed);
        let status = self.event.status.unwrap_or(0);
        state.statuses[usize::from(status)].fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            request_id = %self.event.request_id, method = self.event.method,
            route = %self.event.route, status,
            elapsed_micros = self.event.elapsed.as_micros(),
            "HTTP request completed"
        );
        if state.capacity != 0 {
            let mut events = state.events.lock().expect("observation lock poisoned");
            if events.len() == state.capacity {
                events.pop_front();
            }
            events.push_back(self.event.clone());
        }
        self.finished = true;
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        if !self.finished {
            self.record();
        }
    }
}
