use crate::{App, Bytes, Response, StatusCode, text};
use http::{HeaderValue, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::{
    body::{Body, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpListener,
    sync::{Semaphore, mpsc, watch},
    task::{JoinError, JoinSet},
    time::{Instant, Sleep, sleep, timeout},
};

/// Pause before retrying `accept` after a resource error such as EMFILE, so a
/// saturated process does not spin while descriptors are exhausted.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

pub(crate) type UpgradeTask = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Clone)]
struct Transport {
    #[cfg(feature = "streaming")]
    lifecycle: crate::streaming::Lifecycle,
}

#[cfg(feature = "streaming")]
type TransportResponse = http::Response<crate::streaming::WireBody>;
#[cfg(not(feature = "streaming"))]
type TransportResponse = Response;

/// Resolve when the process is asked to stop: `SIGTERM` (sent by Docker,
/// Kubernetes and systemd) or `SIGINT` (Ctrl-C) on Unix, Ctrl-C elsewhere.
///
/// Pass it to [`Server::serve_until`] so readiness starts failing, the
/// configured health grace period runs and connections drain before exit.
/// The handlers are installed on the first poll and replace the default
/// "terminate immediately" action for the rest of the process. If a handler
/// cannot be installed the error is logged and that signal is ignored, so a
/// broken signal setup never triggers a shutdown on its own.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        async fn wait(kind: SignalKind, name: &'static str) {
            match signal(kind) {
                Ok(mut stream) => {
                    stream.recv().await;
                    tracing::info!(signal = name, "shutdown signal received");
                }
                Err(error) => {
                    tracing::error!(%error, signal = name, "cannot listen for signal");
                    std::future::pending::<()>().await
                }
            }
        }
        tokio::select! {
            _ = wait(SignalKind::terminate(), "SIGTERM") => {}
            _ = wait(SignalKind::interrupt(), "SIGINT") => {}
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await
        }
        tracing::info!(signal = "ctrl_c", "shutdown signal received");
    }
}

/// A bound server. Readiness means `App::bind` has succeeded.
pub struct Server {
    pub(crate) listener: TcpListener,
    pub(crate) app: Arc<App>,
    /// Shuts plugins down if the server is dropped before `serve_until` did.
    #[cfg(feature = "plugins")]
    pub(crate) _plugin_guard: crate::plugins::ShutdownGuard,
}

impl Server {
    /// Return the actual bound address, including an OS-assigned port.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accept HTTP/1.1 connections until `shutdown` resolves, then stop accepting,
    /// gracefully drain connections and enforce the configured shutdown deadline.
    ///
    /// Accept errors (aborted handshakes, descriptor or buffer exhaustion) are
    /// logged and retried after a short backoff; they never stop the server.
    /// Handler panics become `500` responses and panicking connection or
    /// upgrade tasks are logged without stopping other connections. Every task
    /// is drained until the shutdown deadline; the first task failure is then
    /// returned, and an exceeded deadline returns `TimedOut`.
    ///
    /// With the `plugins` feature, plugins are shut down in reverse start
    /// order once connections have drained, within what is left of the same
    /// deadline (each plugin still gets its
    /// [`Plugin::shutdown_floor`](crate::plugins::Plugin::shutdown_floor)). A
    /// plugin shutdown that returns an error returns `Other`, and one that
    /// only times out or panics returns `TimedOut`, both wrapping a
    /// [`PluginError`](crate::plugins::PluginError), unless the connection
    /// drain already failed.
    pub async fn serve_until<F: Future<Output = ()>>(self, shutdown: F) -> io::Result<()> {
        let slots = Arc::new(Semaphore::new(self.app.config.max_connections));
        let (stop, _) = watch::channel(false);
        let (_upgrades, mut upgrades) =
            mpsc::channel::<UpgradeTask>(self.app.config.max_connections);
        let mut tasks = JoinSet::new();
        let mut first_failure: Option<io::Error> = None;
        let backoff = sleep(Duration::ZERO);
        let mut paused = false;
        let grace_period = sleep(Duration::ZERO);
        #[cfg_attr(not(feature = "health"), allow(unused_mut))]
        let mut shutting_down = false;
        tokio::pin!(shutdown, backoff, grace_period);
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown, if !shutting_down => {
                    #[cfg(feature = "health")]
                    if let Some(health) = &self.app.health {
                        let grace = health.begin_drain();
                        if !grace.is_zero() {
                            shutting_down = true;
                            tracing::info!(?grace, "shutdown requested; readiness failing during grace period");
                            grace_period.as_mut().reset(Instant::now() + grace);
                            continue;
                        }
                    }
                    break;
                }
                _ = &mut grace_period, if shutting_down => break,
                result = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(error)) = result {
                        record_task_failure(&self.app, error, &mut first_failure);
                    }
                }
                Some(upgrade) = upgrades.recv() => {
                    tasks.spawn(upgrade);
                }
                _ = &mut backoff, if paused => paused = false,
                accepted = self.listener.accept(), if !paused => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            if transient_accept_error(&error) {
                                tracing::debug!(%error, "client aborted before accept");
                            } else {
                                tracing::warn!(%error, "accept failed; backing off");
                                backoff.as_mut().reset(Instant::now() + ACCEPT_BACKOFF);
                                paused = true;
                            }
                            continue;
                        }
                    };
                    let Ok(slot) = slots.clone().try_acquire_owned() else {
                        if let Some(observer) = &self.app.observability {
                            observer.connection_rejected();
                        }
                        tracing::warn!(%peer, "connection limit reached; closing client");
                        continue;
                    };
                    let app = self.app.clone();
                    let mut stopping = stop.subscribe();
                    #[cfg(feature = "streaming")]
                    let (expiry, expired) = watch::channel(None);
                    let transport = Transport {
                        #[cfg(feature = "streaming")]
                        lifecycle: crate::streaming::Lifecycle {
                            stop: stop.subscribe(),
                            upgrades: _upgrades.clone(),
                            expiry,
                        },
                    };
                    tasks.spawn(async move {
                        let _slot = slot;
                        #[cfg(feature = "streaming")]
                        let _lifetime = crate::streaming::ConnectionLifetime(transport.lifecycle.expiry.clone());
                        let mut builder = http1::Builder::new();
                        builder.timer(TokioTimer::new()).header_read_timeout(app.config.request_timeout);
                        let observer = app.observability.clone();
                        let write_timeout = app.config.write_timeout;
                        let service = service_fn(move |request| handle(app.clone(), request, peer, transport.clone()));
                        let stream = WriteDeadline::new(stream, write_timeout);
                        let connection = builder.serve_connection(TokioIo::new(stream), service);
                        #[cfg(feature = "streaming")]
                        let connection = connection.with_upgrades();
                        tokio::pin!(connection);
                        #[cfg(feature = "streaming")]
                        let deadline = crate::streaming::connection_expired(expired);
                        #[cfg(not(feature = "streaming"))]
                        let deadline = std::future::pending::<()>();
                        tokio::pin!(deadline);
                        let mut draining = false;
                        loop {
                            tokio::select! {
                                result = &mut connection => {
                                    if let Err(error) = result {
                                        if let Some(observer) = &observer {
                                            observer.transport_error();
                                        }
                                        tracing::warn!(%peer, %error, "HTTP connection ended with an error");
                                    }
                                    break;
                                }
                                _ = stopping.changed(), if !draining => {
                                    connection.as_mut().graceful_shutdown();
                                    draining = true;
                                }
                                _ = &mut deadline => {
                                    tracing::warn!("SSE connection lifetime exceeded; closing stalled transport");
                                    break;
                                }
                            }
                        }
                    });
                }
            }
        }
        drop(self.listener);
        stop.send_replace(true);
        upgrades.close();
        while let Ok(upgrade) = upgrades.try_recv() {
            tasks.spawn(upgrade);
        }
        #[cfg(feature = "plugins")]
        let deadline = std::time::Instant::now() + self.app.config.shutdown_timeout;
        let drained = drain(
            &self.app,
            &mut tasks,
            self.app.config.shutdown_timeout,
            first_failure,
        )
        .await;
        // Plugins stop after connections, so in-flight requests can still use
        // their services, within what is left of the same deadline.
        #[cfg(feature = "plugins")]
        if let Err(error) = self.app.plugins.shutdown(deadline).await {
            tracing::warn!(%error, "plugin shutdown incomplete");
            drained?;
            // `Other` when a plugin reported an error, `TimedOut` when the
            // plugins only ran out of time (or panicked).
            let kind = if std::error::Error::source(&error).is_some() {
                io::ErrorKind::Other
            } else {
                io::ErrorKind::TimedOut
            };
            return Err(io::Error::new(kind, error));
        }
        drained
    }
}

/// Wait for every task until `deadline`, recording failures without
/// abandoning the remaining in-flight connections. Returns the first failure
/// once all tasks finished, or `TimedOut` after aborting the stragglers.
async fn drain(
    app: &App,
    tasks: &mut JoinSet<()>,
    deadline: Duration,
    mut first_failure: Option<io::Error>,
) -> io::Result<()> {
    let drained = timeout(deadline, async {
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                record_task_failure(app, error, &mut first_failure);
            }
        }
    })
    .await;
    if drained.is_err() {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "connection drain deadline exceeded",
        ));
    }
    first_failure.map_or(Ok(()), Err)
}

fn record_task_failure(app: &App, error: JoinError, first_failure: &mut Option<io::Error>) {
    if let Some(observer) = &app.observability {
        observer.transport_error();
    }
    tracing::error!(%error, "connection task failed; continuing to serve");
    first_failure.get_or_insert_with(|| io::Error::other(error.to_string()));
}

/// Errors that concern one aborted client rather than the listener.
fn transient_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    )
}

/// Bounds how long a single write may stay blocked. A client that stops
/// reading its response (zero receive window) fails the connection after
/// `limit` instead of holding a connection slot forever. Progress resets it.
struct WriteDeadline<T> {
    inner: T,
    limit: Duration,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<T> WriteDeadline<T> {
    fn new(inner: T, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            stalled: None,
        }
    }

    fn guard<R>(&mut self, cx: &mut Context<'_>, poll: Poll<io::Result<R>>) -> Poll<io::Result<R>> {
        if poll.is_ready() {
            self.stalled = None;
            return poll;
        }
        let limit = self.limit;
        let stalled = self.stalled.get_or_insert_with(|| Box::pin(sleep(limit)));
        if stalled.as_mut().poll(cx).is_ready() {
            self.stalled = None;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "response write deadline exceeded",
            )));
        }
        Poll::Pending
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for WriteDeadline<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.guard(cx, poll)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.guard(cx, poll)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.inner).poll_flush(cx);
        self.guard(cx, poll)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.guard(cx, poll)
    }
}

/// Converts a panic while polling the wrapped future into `Err(())`.
pub(crate) struct CatchPanic<F>(pub(crate) Pin<Box<F>>);

impl<F: Future> Future for CatchPanic<F> {
    type Output = Result<F::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let future = self.0.as_mut();
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(Err(())),
        }
    }
}

async fn handle(
    app: Arc<App>,
    mut request: http::Request<Incoming>,
    peer: SocketAddr,
    transport: Transport,
) -> Result<TransportResponse, Infallible> {
    let head = request.method() == http::Method::HEAD;
    #[cfg(feature = "streaming")]
    request.extensions_mut().insert(transport.lifecycle.clone());
    let pattern = crate::router::pattern(&app.routes, request.method(), request.uri().path());
    let trace_context = crate::telemetry::TraceContext::from_headers(request.headers());
    let start = crate::telemetry::RequestStart {
        method: crate::telemetry::method_label(request.method()),
        route: pattern,
        trace_context: trace_context.as_ref(),
    };
    // Calls `Telemetry::finish` exactly once, also when hyper drops this
    // future (client disconnect, forced shutdown) before a response exists.
    let telemetry = RequestTelemetry::start(&app, start);
    let observation = if let Some(observer) = &app.observability {
        let observation = match observer.begin(request.method(), pattern) {
            Ok(observation) => observation,
            Err(error) => {
                let response = finish_response(error.into_response(), head, &transport);
                telemetry.complete(response.status().as_u16());
                return Ok(response);
            }
        };
        let metadata = observation.metadata(pattern);
        telemetry
            .span
            .record(crate::telemetry::REQUEST_ID, metadata.id.as_str());
        request.extensions_mut().insert(metadata);
        Some(observation)
    } else {
        None
    };
    if let Some(context) = &trace_context {
        request.extensions_mut().insert(context.clone());
    }
    let processing = tracing::Instrument::instrument(
        CatchPanic(Box::pin(process(&app, request, peer))),
        telemetry.span.clone(),
    );
    let response = match timeout(app.config.request_timeout, processing).await {
        Ok(Ok(response)) => response,
        Ok(Err(())) => {
            tracing::error!(%peer, "request handler panicked");
            closing_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Err(_) => {
            tracing::warn!(%peer, "request deadline exceeded");
            closing_response(StatusCode::REQUEST_TIMEOUT)
        }
    };
    let mut response = finish_response(response, head, &transport);
    let status = response.status().as_u16();
    telemetry.complete(status);
    if let Some(observation) = observation {
        let id = observation.finish(status);
        response.headers_mut().insert(
            http::HeaderName::from_static("x-request-id"),
            HeaderValue::from_str(&id).expect("generated identifier is a valid header"),
        );
    }
    Ok(response)
}

/// The request pipeline of [`handle`] for an already buffered request on a
/// transport without connections (see [`crate::Dispatcher`]): same telemetry,
/// observability, body limit, deadline, panic and HEAD handling. SSE bodies
/// are collected into the response; upgrades are not available.
pub(crate) async fn handle_buffered(
    app: &App,
    mut request: http::Request<Bytes>,
    peer: SocketAddr,
    limit: Option<std::time::Instant>,
) -> Response {
    let mut deadline = Instant::now() + app.config.request_timeout;
    if let Some(limit) = limit {
        deadline = deadline.min(Instant::from_std(limit));
    }
    let head = request.method() == http::Method::HEAD;
    let pattern = crate::router::pattern(&app.routes, request.method(), request.uri().path());
    let trace_context = crate::telemetry::TraceContext::from_headers(request.headers());
    let start = crate::telemetry::RequestStart {
        method: crate::telemetry::method_label(request.method()),
        route: pattern,
        trace_context: trace_context.as_ref(),
    };
    let telemetry = RequestTelemetry::start(app, start);
    let observation = if let Some(observer) = &app.observability {
        match observer.begin(request.method(), pattern) {
            Ok(observation) => {
                let metadata = observation.metadata(pattern);
                telemetry
                    .span
                    .record(crate::telemetry::REQUEST_ID, metadata.id.as_str());
                request.extensions_mut().insert(metadata);
                Some(observation)
            }
            Err(error) => {
                let response = finish_buffered(error.into_response(), head);
                telemetry.complete(response.status().as_u16());
                return response;
            }
        }
    } else {
        None
    };
    if let Some(context) = &trace_context {
        request.extensions_mut().insert(context.clone());
    }
    let processing = async {
        if request.body().len() > app.config.max_body_bytes {
            tracing::warn!(%peer, "request body limit exceeded");
            return closing_response(StatusCode::PAYLOAD_TOO_LARGE);
        }
        match app.dispatch(request, peer).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        }
    };
    let processing =
        tracing::Instrument::instrument(CatchPanic(Box::pin(processing)), telemetry.span.clone());
    let response = match tokio::time::timeout_at(deadline, processing).await {
        Ok(Ok(response)) => response,
        Ok(Err(())) => {
            tracing::error!(%peer, "request handler panicked");
            closing_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Err(_) => {
            tracing::warn!(%peer, "request deadline exceeded");
            closing_response(StatusCode::REQUEST_TIMEOUT)
        }
    };
    #[cfg(feature = "streaming")]
    let response = if !crate::streaming::is_event_stream(&response) {
        finish_buffered(response, head)
    } else if head {
        let mut response = response;
        crate::streaming::discard_events(&mut response);
        response.headers_mut().remove(header::CONTENT_LENGTH);
        *response.body_mut() = Full::new(Bytes::new());
        response
    } else {
        crate::streaming::buffer_events(response, deadline).await
    };
    #[cfg(not(feature = "streaming"))]
    let response = finish_buffered(response, head);
    let mut response = response;
    response.headers_mut().remove(header::CONNECTION);
    let status = response.status().as_u16();
    telemetry.complete(status);
    if let Some(observation) = observation {
        let id = observation.finish(status);
        response.headers_mut().insert(
            http::HeaderName::from_static("x-request-id"),
            HeaderValue::from_str(&id).expect("generated identifier is a valid header"),
        );
    }
    response
}

/// HEAD keeps the headers and length of the GET response, without its body.
fn finish_buffered(mut response: Response, head: bool) -> Response {
    if head {
        if !response.headers().contains_key(header::CONTENT_LENGTH)
            && let Some(length) = response.body().size_hint().exact()
        {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        *response.body_mut() = Full::new(Bytes::new());
    }
    response
}

/// Pairs `Telemetry::start` with exactly one `Telemetry::finish`.
struct RequestTelemetry<'a> {
    app: &'a App,
    span: tracing::Span,
    start: crate::telemetry::RequestStart<'a>,
    started: std::time::Instant,
    finished: bool,
}

impl<'a> RequestTelemetry<'a> {
    fn start(app: &'a App, start: crate::telemetry::RequestStart<'a>) -> Self {
        Self {
            span: app.telemetry.start(&start),
            app,
            start,
            started: std::time::Instant::now(),
            finished: false,
        }
    }

    fn complete(mut self, status: u16) {
        crate::telemetry::record_status(&self.span, status);
        self.finish(Some(status));
    }

    fn finish(&mut self, status: Option<u16>) {
        self.finished = true;
        self.app.telemetry.finish(
            &self.span,
            &crate::telemetry::RequestEnd {
                start: &self.start,
                status,
                elapsed: self.started.elapsed(),
            },
        );
    }
}

impl Drop for RequestTelemetry<'_> {
    fn drop(&mut self) {
        if !self.finished {
            crate::telemetry::record_cancelled(&self.span);
            self.finish(None);
        }
    }
}

fn finish_response(
    mut response: Response,
    head: bool,
    _transport: &Transport,
) -> TransportResponse {
    #[cfg(feature = "streaming")]
    let stream = crate::streaming::is_event_stream(&response);
    #[cfg(not(feature = "streaming"))]
    let stream = false;
    if head {
        if stream {
            response.headers_mut().remove(header::CONTENT_LENGTH);
            response.headers_mut().remove(header::TRANSFER_ENCODING);
        } else if !response.headers().contains_key(header::CONTENT_LENGTH)
            && let Some(length) = response.body().size_hint().exact()
        {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        *response.body_mut() = Full::new(Bytes::new());
    }
    #[cfg(feature = "streaming")]
    {
        crate::streaming::into_wire(
            response,
            head,
            _transport.lifecycle.stop.clone(),
            _transport.lifecycle.expiry.clone(),
        )
    }
    #[cfg(not(feature = "streaming"))]
    response
}

async fn process(app: &App, request: http::Request<Incoming>, peer: SocketAddr) -> Response {
    let (parts, body) = request.into_parts();
    let body = match Limited::new(body, app.config.max_body_bytes)
        .collect()
        .await
    {
        Ok(body) => body.to_bytes(),
        Err(error) => {
            if error.downcast_ref::<LengthLimitError>().is_some() {
                tracing::warn!(%peer, "request body limit exceeded");
                return closing_response(StatusCode::PAYLOAD_TOO_LARGE);
            }
            tracing::warn!(%peer, %error, "failed to read request body");
            return closing_response(StatusCode::BAD_REQUEST);
        }
    };
    match app
        .dispatch(http::Request::from_parts(parts, body), peer)
        .await
    {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

fn closing_response(status: StatusCode) -> Response {
    let mut response = text(status.canonical_reason().unwrap_or("Request rejected"));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FoxFactory, ServerConfig};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn drain_waits_for_every_task_after_a_panic() {
        let app = FoxFactory::create(ServerConfig::default()).unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        let mut tasks = JoinSet::new();
        tasks.spawn(async { panic!("connection bug") });
        let flag = finished.clone();
        tasks.spawn(async move {
            sleep(Duration::from_millis(200)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let result = drain(&app, &mut tasks, Duration::from_secs(5), None).await;
        assert!(result.is_err(), "the panic is still reported");
        assert!(
            finished.load(Ordering::SeqCst),
            "in-flight task was aborted"
        );
    }

    #[test]
    fn only_per_client_accept_errors_skip_the_backoff() {
        assert!(transient_accept_error(
            &io::ErrorKind::ConnectionAborted.into()
        ));
        // EMFILE: descriptor exhaustion backs off instead of spinning.
        assert!(!transient_accept_error(&io::Error::from_raw_os_error(24)));
    }
}
