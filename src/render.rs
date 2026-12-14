//! Bounded HTTP rendering; providers and I/O stay in the host handler.

use crate::{
    ConfigError, HttpError, Response, StatusCode, json,
    template::{Cancellation, CompiledBundle, RenderOptions},
};
use http::{HeaderValue, header};
use http_body_util::Full;
use serde_json::{Value, json as value};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// A shared compiled bundle with a finite number of blocking render workers.
///
/// A dropped/timed-out HTTP future cancels cooperative evaluation. Its worker
/// retains the permit until evaluation actually exits, including native helpers.
#[derive(Clone)]
pub struct HttpRenderer {
    bundle: Arc<CompiledBundle>,
    slots: Arc<Semaphore>,
}

struct CancelOnDrop(Cancellation);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl HttpRenderer {
    /// Create a renderer without starting workers or invoking a provider.
    pub fn new(bundle: Arc<CompiledBundle>, concurrency: usize) -> Result<Self, ConfigError> {
        if concurrency == 0 || concurrency > Semaphore::MAX_PERMITS {
            return Err(ConfigError(
                "render concurrency is outside the supported range",
            ));
        }
        Ok(Self {
            bundle,
            slots: Arc::new(Semaphore::new(concurrency)),
        })
    }

    /// Render a complete UTF-8 HTML response off the asynchronous server threads.
    ///
    /// Saturation returns 503 immediately, never an unbounded waiting queue.
    /// Providers resolve data/bindings in the host before calling this method.
    pub async fn render(&self, data: Value, bindings: Value) -> Result<Response, HttpError> {
        let permit = match self.slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let mut response = json(&value!({"error":"render_busy"}))?;
                *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
                return Ok(response);
            }
        };
        let cancellation = Cancellation::default();
        let guard = CancelOnDrop(cancellation.clone());
        let bundle = self.bundle.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            bundle.render_with(
                &data,
                &bindings,
                RenderOptions {
                    cancellation,
                    ..RenderOptions::default()
                },
            )
        })
        .await
        .map_err(|error| HttpError::internal(format!("render worker failed: {error}")))?;
        drop(guard);
        let html = result.map_err(|error| {
            tracing::error!(module = error.module.as_deref().unwrap_or("bundle"), code = %error.diagnostic.code, "bundle render failed");
            HttpError::internal("template render failed")
        })?;
        let mut response = Response::new(Full::new(crate::Bytes::from(html)));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        Ok(response)
    }
}
