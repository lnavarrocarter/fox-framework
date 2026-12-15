//! Opt-in bounded SSE and WebSockets. Buffered [`Response`] and middleware stay
//! unchanged; stream bodies are single-use transport extensions, not `Full` data.

use crate::{Bytes, ConfigError, HttpError, Request, Response, StatusCode, text};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderValue, header};
use http_body_util::Full;
use hyper::body::{Body, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use std::{
    collections::HashSet,
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::{Instant, Sleep, timeout_at},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::WebSocketConfig};

pub mod rooms;

/// WebSocket protocol messages, validated and bounded by the protocol library.
pub use tokio_tungstenite::tungstenite::Message;

/// Finite per-stream budgets and shared concurrent SSE/WebSocket capacity.
#[derive(Clone, Debug)]
pub struct StreamLimits {
    /// Maximum queued SSE events, between 1 and 256.
    pub queue_capacity: usize,
    /// Maximum encoded SSE event or WebSocket frame/message, up to 1 MiB.
    pub max_item_bytes: usize,
    /// Maximum admitted bytes, both directions combined for WebSockets.
    pub max_total_bytes: usize,
    /// Maximum admitted events/messages, including WebSocket controls.
    pub max_items: usize,
    /// Absolute lifetime, not a resettable idle timeout.
    pub lifetime: Duration,
    /// Concurrent SSE bodies and upgraded sockets sharing this instance.
    pub max_concurrent: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            queue_capacity: 16,
            max_item_bytes: 64 * 1024,
            max_total_bytes: 8 * 1024 * 1024,
            max_items: 4096,
            lifetime: Duration::from_secs(60),
            max_concurrent: 64,
        }
    }
}

/// Sanitized transport errors. Provider payloads and protocol internals are absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamError {
    /// The peer/body closed, including HEAD suppression or middleware rejection.
    Closed,
    /// A finite item, aggregate-byte, or item-count limit was reached.
    Limit,
    /// An SSE field is invalid or serialization failed.
    InvalidEvent,
    /// The absolute stream deadline elapsed.
    Deadline,
    /// The peer violated the WebSocket protocol or the transport failed.
    Protocol,
    /// An internal stream invariant failed.
    Internal,
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "stream closed",
            Self::Limit => "stream budget exceeded",
            Self::InvalidEvent => "invalid SSE event",
            Self::Deadline => "stream lifetime exceeded",
            Self::Protocol => "WebSocket transport or protocol failure",
            Self::Internal => "stream state failure",
        })
    }
}

impl Error for StreamError {}

#[derive(Default)]
struct Budget {
    bytes: usize,
    items: usize,
}

impl Budget {
    fn admit(&mut self, length: usize, limits: &StreamLimits) -> Result<(), StreamError> {
        let bytes = self.bytes.checked_add(length).ok_or(StreamError::Limit)?;
        let items = self.items.checked_add(1).ok_or(StreamError::Limit)?;
        if length > limits.max_item_bytes
            || bytes > limits.max_total_bytes
            || items > limits.max_items
        {
            return Err(StreamError::Limit);
        }
        self.bytes = bytes;
        self.items = items;
        Ok(())
    }
}

/// Cloneable, finite stream admission policy. No endpoint is registered implicitly.
#[derive(Clone)]
pub struct Realtime {
    limits: Arc<StreamLimits>,
    slots: Arc<Semaphore>,
}

impl Realtime {
    /// Validate finite policy and initialize shared immediate-rejection capacity.
    pub fn new(limits: StreamLimits) -> Result<Self, ConfigError> {
        if !(1..=256).contains(&limits.queue_capacity)
            || !(1..=1024 * 1024).contains(&limits.max_item_bytes)
            || limits.max_total_bytes < limits.max_item_bytes
            || limits.max_total_bytes > isize::MAX as usize
            || limits.max_items == 0
            || limits.max_concurrent == 0
            || limits.max_concurrent > Semaphore::MAX_PERMITS
            || limits.lifetime.is_zero()
            || Instant::now().checked_add(limits.lifetime).is_none()
        {
            return Err(ConfigError("invalid finite stream limits"));
        }
        Ok(Self {
            slots: Arc::new(Semaphore::new(limits.max_concurrent)),
            limits: Arc::new(limits),
        })
    }

    fn permit(&self) -> Result<OwnedSemaphorePermit, HttpError> {
        self.slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| HttpError::service_unavailable("realtime capacity exhausted"))
    }

    /// Create a single-use event-stream response and bounded asynchronous sender.
    ///
    /// Return the response from an ordinary route. Sending waits for queue space;
    /// success means admission, not peer delivery. Drop all senders to finish.
    /// HEAD/middleware rejection/disconnect closes the sender and frees capacity.
    pub fn sse(&self) -> Result<(Response, SseSender), HttpError> {
        let permit = self.permit()?;
        let (sender, receiver) = mpsc::channel(self.limits.queue_capacity);
        let mut response = text("");
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
            .extensions_mut()
            .insert(PendingBody(Arc::new(Mutex::new(Some(EventBody {
                receiver,
                deadline: Instant::now() + self.limits.lifetime,
                timer: None,
                stopping: None,
                permit: Some(permit),
                ended: false,
            })))));
        Ok((
            response,
            SseSender {
                sender,
                limits: self.limits.clone(),
                budget: Arc::new(Mutex::new(Budget::default())),
            },
        ))
    }

    /// Validate a GET upgrade and exact Origin policy, then run a tracked socket.
    ///
    /// The callback begins only after the actual HTTP upgrade. It is cancelled
    /// on server shutdown or lifetime expiry, holding capacity until it ends.
    /// Middleware may still reject or replace the handshake response.
    pub fn websocket<F, Fut>(
        &self,
        mut request: Request,
        origins: &WebSocketOrigins,
        handler: F,
    ) -> Result<Response, HttpError>
    where
        F: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), StreamError>> + Send + 'static,
    {
        if request.method() != http::Method::GET
            || request.inner.version() != http::Version::HTTP_11
            || !request.body().is_empty()
            || !header_token(request.headers(), header::CONNECTION, "upgrade")
            || single_header(request.headers(), header::UPGRADE)
                .is_none_or(|value| !value.eq_ignore_ascii_case("websocket"))
        {
            return Err(HttpError::bad_request("invalid WebSocket handshake"));
        }
        match single_header(request.headers(), header::SEC_WEBSOCKET_VERSION) {
            Some("13") => {}
            Some(_) => {
                let mut response = text("Unsupported WebSocket version");
                *response.status_mut() = StatusCode::UPGRADE_REQUIRED;
                response.headers_mut().insert(
                    header::SEC_WEBSOCKET_VERSION,
                    HeaderValue::from_static("13"),
                );
                return Ok(response);
            }
            None => return Err(HttpError::bad_request("missing WebSocket version")),
        }
        origins.check(request.headers())?;
        let key = single_header(request.headers(), header::SEC_WEBSOCKET_KEY)
            .filter(|value| {
                value.len() == 24 && STANDARD.decode(value).is_ok_and(|bytes| bytes.len() == 16)
            })
            .ok_or_else(|| HttpError::bad_request("invalid WebSocket key"))?;
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        let lifecycle = request
            .inner
            .extensions()
            .get::<Lifecycle>()
            .cloned()
            .ok_or_else(|| HttpError::internal("WebSocket requires Fox server lifecycle"))?;
        if *lifecycle.stop.borrow() {
            return Err(HttpError::service_unavailable("server stopping"));
        }
        let permit = self.permit()?;
        let upgrade = hyper::upgrade::on(&mut request.inner);
        let limits = self.limits.clone();
        let deadline = Instant::now() + limits.lifetime;
        let mut stop = lifecycle.stop.clone();
        let task = Box::pin(async move {
            let _permit = permit;
            let work = async move {
                let upgraded = upgrade.await.map_err(|_| StreamError::Protocol)?;
                let config = WebSocketConfig::default()
                    .read_buffer_size(8192)
                    .write_buffer_size(0)
                    .max_write_buffer_size(limits.max_item_bytes * 2 + 1024)
                    .max_message_size(Some(limits.max_item_bytes))
                    .max_frame_size(Some(limits.max_item_bytes));
                let inner = WebSocketStream::from_raw_socket(
                    TokioIo::new(upgraded),
                    tokio_tungstenite::tungstenite::protocol::Role::Server,
                    Some(config),
                )
                .await;
                handler(WebSocket {
                    inner,
                    limits,
                    budget: Budget::default(),
                    deadline,
                })
                .await
            };
            let result = tokio::select! {
                biased;
                _ = stopped(&mut stop) => Ok(()),
                _ = tokio::time::sleep_until(deadline) => Err(StreamError::Deadline),
                result = work => result,
            };
            if let Err(error) = result {
                tracing::warn!(%error, "WebSocket ended");
            }
        });
        lifecycle
            .upgrades
            .try_send(task)
            .map_err(|_| HttpError::service_unavailable("server upgrade queue unavailable"))?;
        let mut response = text("");
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        response
            .headers_mut()
            .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        response.headers_mut().insert(
            header::SEC_WEBSOCKET_ACCEPT,
            HeaderValue::from_str(&accept).expect("base64 handshake is a valid header"),
        );
        Ok(response)
    }
}

fn single_header(headers: &http::HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn header_token(headers: &http::HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers.get_all(name).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|value| value.trim().eq_ignore_ascii_case(token))
        })
    })
}

/// Exact allowed browser Origins. Missing Origin is denied unless explicitly opted in.
#[derive(Clone)]
pub struct WebSocketOrigins {
    allowed: HashSet<String>,
    allow_missing: bool,
}

impl WebSocketOrigins {
    /// Accept at most 64 unique canonical HTTP(S) origins, with no trailing slash.
    pub fn new(origins: impl IntoIterator<Item = String>) -> Result<Self, ConfigError> {
        let mut allowed = HashSet::new();
        for origin in origins {
            let url =
                url::Url::parse(&origin).map_err(|_| ConfigError("invalid WebSocket origin"))?;
            if origin.len() > 2048
                || !matches!(url.scheme(), "http" | "https")
                || url.origin().ascii_serialization() != origin
                || !allowed.insert(origin)
                || allowed.len() > 64
            {
                return Err(ConfigError("invalid or duplicate WebSocket origin"));
            }
        }
        Ok(Self {
            allowed,
            allow_missing: false,
        })
    }

    /// Explicitly allow non-browser clients that omit Origin; browser policy stays exact.
    pub fn allow_non_browser_clients(mut self, allow: bool) -> Self {
        self.allow_missing = allow;
        self
    }

    fn check(&self, headers: &http::HeaderMap) -> Result<(), HttpError> {
        if !headers.contains_key(header::ORIGIN) && self.allow_missing {
            return Ok(());
        }
        if single_header(headers, header::ORIGIN)
            .is_some_and(|origin| self.allowed.contains(origin))
        {
            Ok(())
        } else {
            Err(HttpError::forbidden("WebSocket origin denied"))
        }
    }
}

/// SSE data with optional event name and last-event identifier.
#[derive(Clone)]
pub struct SseEvent {
    data: String,
    event: Option<String>,
    id: Option<String>,
}

impl SseEvent {
    /// Create text data. CR and CRLF normalize to LF as required by event-stream.
    pub fn new(data: impl Into<String>) -> Self {
        Self {
            data: data.into(),
            event: None,
            id: None,
        }
    }

    /// Serialize data as JSON; serialization details are not exposed in errors.
    pub fn json(value: &(impl Serialize + ?Sized)) -> Result<Self, StreamError> {
        serde_json::to_string(value)
            .map(Self::new)
            .map_err(|_| StreamError::InvalidEvent)
    }

    /// Set an event name, rejecting newlines/NUL and names above 128 bytes.
    pub fn event(mut self, event: impl Into<String>) -> Result<Self, StreamError> {
        let event = event.into();
        validate_field(&event)?;
        self.event = Some(event);
        Ok(self)
    }

    /// Set a last-event identifier, with the same bounded injection-safe field rules.
    pub fn id(mut self, id: impl Into<String>) -> Result<Self, StreamError> {
        let id = id.into();
        validate_field(&id)?;
        self.id = Some(id);
        Ok(self)
    }

    fn encode(self, maximum: usize) -> Result<Bytes, StreamError> {
        if self.data.len() > maximum {
            return Err(StreamError::Limit);
        }
        let mut encoded = Vec::with_capacity(self.data.len().min(maximum));
        let mut append = |value: &[u8]| -> Result<(), StreamError> {
            if encoded.len().saturating_add(value.len()) > maximum {
                return Err(StreamError::Limit);
            }
            encoded.extend_from_slice(value);
            Ok(())
        };
        for (prefix, field) in [("event: ", self.event), ("id: ", self.id)] {
            if let Some(value) = field {
                append(prefix.as_bytes())?;
                append(value.as_bytes())?;
                append(b"\n")?;
            }
        }
        let data = self.data.replace("\r\n", "\n").replace('\r', "\n");
        for line in data.split('\n') {
            append(b"data: ")?;
            append(line.as_bytes())?;
            append(b"\n")?;
        }
        append(b"\n")?;
        Ok(Bytes::from(encoded))
    }
}

fn validate_field(value: &str) -> Result<(), StreamError> {
    if value.is_empty() || value.len() > 128 || value.contains(['\r', '\n', '\0']) {
        Err(StreamError::InvalidEvent)
    } else {
        Ok(())
    }
}

/// Bounded cloneable sender. Dropping every sender cleanly ends the body.
#[derive(Clone)]
pub struct SseSender {
    sender: mpsc::Sender<Bytes>,
    limits: Arc<StreamLimits>,
    budget: Arc<Mutex<Budget>>,
}

impl SseSender {
    /// Wait for queue space and admit an encoded event against shared budgets.
    pub async fn send(&self, event: SseEvent) -> Result<(), StreamError> {
        let permit = self
            .sender
            .reserve()
            .await
            .map_err(|_| StreamError::Closed)?;
        let bytes = event.encode(self.limits.max_item_bytes)?;
        self.budget
            .lock()
            .map_err(|_| StreamError::Internal)?
            .admit(bytes.len(), &self.limits)?;
        permit.send(bytes);
        Ok(())
    }

    /// Wait until HEAD, rejection, disconnect, lifetime expiry, or shutdown closes the body.
    pub async fn closed(&self) {
        self.sender.closed().await;
    }
}

/// A bounded upgraded connection, owned by a tracked callback until completion.
pub struct WebSocket {
    inner: WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>,
    limits: Arc<StreamLimits>,
    budget: Budget,
    deadline: Instant,
}

impl WebSocket {
    /// Receive a message, counting data and controls against shared direction budgets.
    pub async fn receive(&mut self) -> Result<Option<Message>, StreamError> {
        let message = timeout_at(self.deadline, self.inner.next())
            .await
            .map_err(|_| StreamError::Deadline)?
            .transpose()
            .map_err(|_| StreamError::Protocol)?;
        if let Some(message) = &message {
            self.budget.admit(message.len(), &self.limits)?;
        }
        Ok(message)
    }

    /// Send and flush a message with finite lifetime and aggregate budgets.
    pub async fn send(&mut self, message: Message) -> Result<(), StreamError> {
        self.budget.admit(message.len(), &self.limits)?;
        timeout_at(self.deadline, self.inner.send(message))
            .await
            .map_err(|_| StreamError::Deadline)?
            .map_err(|_| StreamError::Protocol)
    }

    /// Flush a normal close handshake, including an automatically queued peer reply.
    pub async fn close(&mut self) -> Result<(), StreamError> {
        timeout_at(self.deadline, SinkExt::close(&mut self.inner))
            .await
            .map_err(|_| StreamError::Deadline)?
            .map_err(|_| StreamError::Protocol)
    }
}

#[derive(Clone)]
struct PendingBody(Arc<Mutex<Option<EventBody>>>);

pub(crate) struct EventBody {
    receiver: mpsc::Receiver<Bytes>,
    deadline: Instant,
    timer: Option<Pin<Box<Sleep>>>,
    stopping: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    permit: Option<OwnedSemaphorePermit>,
    ended: bool,
}

impl Body for EventBody {
    type Data = Bytes;
    type Error = StreamError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, StreamError>>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if self
            .stopping
            .as_mut()
            .is_some_and(|stop| stop.as_mut().poll(context).is_ready())
        {
            self.ended = true;
            self.receiver.close();
            return Poll::Ready(None);
        }
        let deadline = self.deadline;
        if self
            .timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline)))
            .as_mut()
            .poll(context)
            .is_ready()
        {
            self.ended = true;
            self.receiver.close();
            tracing::warn!("SSE lifetime exceeded");
            return Poll::Ready(Some(Err(StreamError::Deadline)));
        }
        match self.receiver.poll_recv(context) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) => {
                self.ended = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ended
    }
}

pub(crate) enum WireBody {
    Full(Full<Bytes>),
    Events(EventBody),
    Head,
}

impl Body for WireBody {
    type Data = Bytes;
    type Error = StreamError;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, StreamError>>> {
        match self.get_mut() {
            Self::Full(body) => Pin::new(body)
                .poll_frame(context)
                .map(|frame| frame.map(|frame| frame.map_err(|never| match never {}))),
            Self::Events(body) => Pin::new(body).poll_frame(context),
            Self::Head => Poll::Ready(None),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Full(body) => body.size_hint(),
            Self::Events(_) | Self::Head => SizeHint::default(),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Full(body) => body.is_end_stream(),
            Self::Events(body) => body.is_end_stream(),
            Self::Head => false,
        }
    }
}

/// Identify an SSE transport response before applying buffered-body middleware.
pub fn is_event_stream(response: &Response) -> bool {
    response.extensions().get::<PendingBody>().is_some()
}

/// Buffer an SSE response for transports without streaming (Lambda): collect
/// the events until every sender is dropped, the stream lifetime ends or
/// `deadline` passes, then return them as one body. The stream's own byte and
/// item budgets still bound what is collected.
pub(crate) async fn buffer_events(mut response: Response, deadline: Instant) -> Response {
    use http_body_util::BodyExt as _;
    let Some(pending) = response.extensions_mut().remove::<PendingBody>() else {
        return response;
    };
    let event = match pending.0.lock() {
        Ok(mut body) => body.take(),
        Err(_) => None,
    };
    let Some(mut event) = event else {
        return HttpError::internal("SSE body was consumed or state failed").into_response();
    };
    if response.status() != StatusCode::OK {
        return HttpError::internal("SSE status must remain 200").into_response();
    }
    let mut collected = Vec::new();
    loop {
        match timeout_at(deadline, event.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    collected.extend_from_slice(&data);
                }
            }
            // The stream ended or its lifetime expired: keep what was sent.
            Ok(Some(Err(_)) | None) => break,
            Err(_) => {
                tracing::warn!("request deadline ended a buffered SSE response");
                event.receiver.close();
                break;
            }
        }
    }
    response.headers_mut().remove(header::CONTENT_LENGTH);
    response.headers_mut().remove(header::TRANSFER_ENCODING);
    *response.body_mut() = Full::new(Bytes::from(collected));
    response
}

/// Drop the SSE body of a response that will not be sent (HEAD).
pub(crate) fn discard_events(response: &mut Response) {
    response.extensions_mut().remove::<PendingBody>();
}

pub(crate) fn into_wire(
    mut response: Response,
    head: bool,
    mut stop: watch::Receiver<bool>,
    expiry: watch::Sender<Option<Arc<ConnectionDeadline>>>,
) -> http::Response<WireBody> {
    let pending = response.extensions_mut().remove::<PendingBody>();
    let head_stream = pending.is_some() && head;
    let body = if let Some(pending) = pending {
        let event = match pending.0.lock() {
            Ok(mut body) => body.take(),
            Err(_) => {
                tracing::error!("SSE body state poisoned");
                None
            }
        };
        if head {
            drop(event);
            None
        } else if let Some(mut event) = event {
            if response.status() != StatusCode::OK {
                response = HttpError::internal("SSE status must remain 200").into_response();
                None
            } else {
                response.headers_mut().remove(header::CONTENT_LENGTH);
                response.headers_mut().remove(header::TRANSFER_ENCODING);
                response
                    .headers_mut()
                    .insert(header::CONNECTION, HeaderValue::from_static("close"));
                let active = Arc::new(ConnectionDeadline {
                    deadline: event.deadline,
                    _permit: event
                        .permit
                        .take()
                        .expect("unregistered SSE body owns capacity"),
                });
                expiry.send_replace(Some(active));
                event.stopping = Some(Box::pin(async move { stopped(&mut stop).await }));
                Some(event)
            }
        } else {
            response = HttpError::internal("SSE body was consumed or state failed").into_response();
            None
        }
    } else {
        None
    };
    let (parts, full) = response.into_parts();
    http::Response::from_parts(
        parts,
        match body {
            Some(body) => WireBody::Events(body),
            None if head_stream => WireBody::Head,
            None => WireBody::Full(full),
        },
    )
}

#[derive(Clone)]
pub(crate) struct Lifecycle {
    pub(crate) stop: watch::Receiver<bool>,
    pub(crate) upgrades: mpsc::Sender<crate::server::UpgradeTask>,
    pub(crate) expiry: watch::Sender<Option<Arc<ConnectionDeadline>>>,
}

pub(crate) struct ConnectionDeadline {
    deadline: Instant,
    _permit: OwnedSemaphorePermit,
}

pub(crate) struct ConnectionLifetime(pub(crate) watch::Sender<Option<Arc<ConnectionDeadline>>>);

impl Drop for ConnectionLifetime {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

pub(crate) async fn connection_expired(
    mut expiry: watch::Receiver<Option<Arc<ConnectionDeadline>>>,
) {
    loop {
        let current = expiry.borrow_and_update().clone();
        if let Some(active) = current {
            tokio::select! {
                biased;
                change = expiry.changed() => if change.is_err() {
                    std::future::pending::<()>().await;
                },
                _ = tokio::time::sleep_until(active.deadline) => return,
            }
        } else if expiry.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    if !*stop.borrow() {
        let _ = stop.changed().await;
    }
}
