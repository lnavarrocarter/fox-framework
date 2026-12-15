//! NATS JetStream as an event broker, through `async-nats` (rustls with
//! `ring`, no OpenSSL).
//!
//! [`JetStreamPublisher`] publishes each envelope to `{prefix}.{event name}`
//! and waits for the stream's acknowledgement, with the envelope id as
//! `Nats-Msg-Id` so the stream drops duplicates inside its duplicate window
//! (for example when the outbox relay publishes a row again).
//! [`JetStreamConsumer`] reads a durable pull consumer, hands each envelope
//! to an [`EventBus`] and acknowledges it only after every subscriber
//! handled or dead-lettered it. Envelopes the bus could not take are
//! redelivered after `redeliver_backoff`; after `max_deliver` deliveries
//! they go to the dead-letter sink. Delivery is at least once.
//!
//! [`CorePublisher`] publishes over core NATS without JetStream: it is
//! **at most once** (nothing is stored, a subscriber that is down misses the
//! event), so do not use it behind the outbox when events must survive.
//!
//! ```no_run
//! # async fn demo(bus: fox_events::EventBus) -> Result<(), fox_events::EventError> {
//! use fox_events::{LogDeadLetters, nats::*};
//! use std::sync::Arc;
//!
//! let nats = Nats::connect(NatsConfig::new(["nats://127.0.0.1:4222"])).await?;
//! nats.ensure_stream(&StreamSettings::new("EVENTS", "events")).await?;
//! let publisher = JetStreamPublisher::new(nats.clone(), "events")?;
//! let consumer = JetStreamConsumer::new(
//!     nats.clone(),
//!     bus,
//!     Arc::new(LogDeadLetters),
//!     JetStreamConsumerConfig::new("EVENTS", "billing"),
//! )
//! .await?;
//! tokio::spawn(consumer.run(std::future::pending()));
//! # let _ = publisher; Ok(()) }
//! ```

use crate::{
    BoxFuture, DeadLetter, DeadLetterSink, Envelope, EventBus, EventError, Publisher, TARGET,
};
use async_nats::{
    ConnectOptions, HeaderMap, ServerAddr,
    jetstream::{
        self, AckKind,
        consumer::{AckPolicy, PullConsumer, pull},
        stream,
    },
};
use fox_framework::health::{CheckFuture, HealthCheck};
use futures_util::{FutureExt, StreamExt};
use std::{
    error::Error as StdError, fmt, future::Future, path::PathBuf, str::FromStr, sync::Arc,
    time::Duration,
};
use tracing::Instrument;

/// Most servers one [`NatsConfig`] may list.
pub const MAX_SERVERS: usize = 32;

/// Longest subject prefix, in bytes. The event name (up to 128 bytes) is
/// appended to it.
pub const MAX_PREFIX_BYTES: usize = 120;

/// Most envelopes one fetch asks for.
pub const MAX_BATCH: usize = 1000;

const MAX_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(60 * 60);

fn backend(error: impl StdError + Send + Sync + 'static) -> EventError {
    EventError::Backend(Box::new(error))
}

fn boxed(error: async_nats::Error) -> EventError {
    EventError::Backend(error)
}

/// How the client authenticates. `Debug` never prints secrets.
#[derive(Clone, Default)]
#[non_exhaustive]
pub enum NatsAuth {
    /// No credentials.
    #[default]
    None,
    /// A server token.
    Token(String),
    /// User and password.
    UserPassword {
        /// User name.
        user: String,
        /// Password.
        password: String,
    },
}

impl fmt::Debug for NatsAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Token(_) => "Token(<redacted>)",
            Self::UserPassword { .. } => "UserPassword(<redacted>)",
        })
    }
}

impl NatsAuth {
    fn validate(&self) -> Result<(), EventError> {
        let filled = |value: &str| !value.is_empty() && !value.chars().any(char::is_control);
        let ok = match self {
            Self::None => true,
            Self::Token(token) => filled(token),
            Self::UserPassword { user, password } => filled(user) && filled(password),
        };
        if ok {
            Ok(())
        } else {
            Err(EventError::Invalid(
                "NATS credentials must be non-empty without control characters",
            ))
        }
    }

    fn apply(&self, options: ConnectOptions) -> ConnectOptions {
        match self {
            Self::None => options,
            Self::Token(token) => options.token(token.clone()),
            Self::UserPassword { user, password } => {
                options.user_and_password(user.clone(), password.clone())
            }
        }
    }
}

/// Connection settings of a [`Nats`] client. Nothing is read from the
/// environment.
#[derive(Clone, Debug)]
pub struct NatsConfig {
    /// Server URLs, `nats://host:port` or `tls://host:port`, 1 – 32. Put
    /// credentials in `auth`, never in the URL.
    pub servers: Vec<String>,
    /// Credentials.
    pub auth: NatsAuth,
    /// Refuse plain-text connections even to `nats://` URLs.
    pub require_tls: bool,
    /// Extra root certificates (PEM file) to trust, for a private CA.
    pub root_certificates: Option<PathBuf>,
    /// Client certificate and key (PEM files) for mutual TLS.
    pub client_certificate: Option<(PathBuf, PathBuf)>,
    /// Connection name shown by the server, 1 – 64 bytes.
    pub name: String,
    /// Deadline of each connection attempt, 1 ms – 60 s.
    pub connection_timeout: Duration,
    /// Deadline of JetStream API calls and publish acknowledgements,
    /// 1 ms – 60 s.
    pub request_timeout: Duration,
    /// Reconnection attempts after a lost connection, at least 1; `None`
    /// retries forever. `Some(0)` is refused: async-nats would read it as
    /// "forever".
    pub max_reconnects: Option<usize>,
    /// Commands the client queues while the connection is busy or down,
    /// 1 – 65,536. Publishing waits for room, within `request_timeout`.
    pub client_capacity: usize,
}

impl NatsConfig {
    /// Defaults: no credentials, TLS as the URLs say, name `fox`, 5 s
    /// connection and request timeouts, reconnect forever, room for 2048
    /// queued commands.
    pub fn new<S: Into<String>>(servers: impl IntoIterator<Item = S>) -> Self {
        Self {
            servers: servers.into_iter().map(Into::into).collect(),
            auth: NatsAuth::None,
            require_tls: false,
            root_certificates: None,
            client_certificate: None,
            name: "fox".to_owned(),
            connection_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
            max_reconnects: None,
            client_capacity: 2048,
        }
    }

    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        self.addresses().map(drop)?;
        self.auth.validate()?;
        if self.name.is_empty() || self.name.len() > 64 || self.name.chars().any(char::is_control) {
            return Err(EventError::Invalid(
                "name must be 1-64 bytes without control characters",
            ));
        }
        for timeout in [self.connection_timeout, self.request_timeout] {
            if timeout.is_zero() || timeout > MAX_TIMEOUT {
                return Err(EventError::Invalid("NATS timeouts must be 1 ms - 60 s"));
            }
        }
        if !(1..=65_536).contains(&self.client_capacity) {
            return Err(EventError::Invalid("client_capacity must be 1-65536"));
        }
        // async-nats reads Some(0) as "retry forever", the opposite of what
        // it says.
        if self.max_reconnects == Some(0) {
            return Err(EventError::Invalid(
                "max_reconnects must be at least 1; use None to retry forever",
            ));
        }
        Ok(())
    }

    fn addresses(&self) -> Result<Vec<ServerAddr>, EventError> {
        if self.servers.is_empty() || self.servers.len() > MAX_SERVERS {
            return Err(EventError::Invalid("list 1-32 NATS servers"));
        }
        self.servers
            .iter()
            .map(|server| {
                if !(server.starts_with("nats://") || server.starts_with("tls://")) {
                    return Err(EventError::Invalid(
                        "NATS server URLs start with nats:// or tls://",
                    ));
                }
                let address = ServerAddr::from_str(server)
                    .map_err(|_| EventError::Invalid("invalid NATS server URL"))?;
                if address.has_user_pass() {
                    return Err(EventError::Invalid(
                        "put NATS credentials in auth, not in server URLs",
                    ));
                }
                Ok(address)
            })
            .collect()
    }
}

/// A connected NATS client with its JetStream context. Cheap to clone;
/// clones share the connection.
#[derive(Clone)]
pub struct Nats {
    client: async_nats::Client,
    jetstream: jetstream::Context,
    servers: usize,
    request_timeout: Duration,
}

impl fmt::Debug for Nats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nats")
            .field("servers", &self.servers)
            .field("state", &self.client.connection_state())
            .finish_non_exhaustive()
    }
}

impl Nats {
    /// Validate `config` and connect. Fails if no server answers within
    /// `connection_timeout`.
    pub async fn connect(config: NatsConfig) -> Result<Self, EventError> {
        config.validate()?;
        let addresses = config.addresses()?;
        let mut options = config
            .auth
            .apply(ConnectOptions::new())
            .name(&config.name)
            .connection_timeout(config.connection_timeout)
            .request_timeout(Some(config.request_timeout))
            .max_reconnects(config.max_reconnects)
            .client_capacity(config.client_capacity)
            .require_tls(config.require_tls);
        if let Some(roots) = &config.root_certificates {
            options = options.add_root_certificates(roots.clone());
        }
        if let Some((cert, key)) = &config.client_certificate {
            options = options.add_client_certificate(cert.clone(), key.clone());
        }
        let client = options.connect(addresses).await.map_err(backend)?;
        let mut jetstream = jetstream::new(client.clone());
        jetstream.set_timeout(config.request_timeout);
        Ok(Self {
            client,
            jetstream,
            servers: config.servers.len(),
            request_timeout: config.request_timeout,
        })
    }

    /// Create the stream if it does not exist. An existing stream is left
    /// as it is, even if its settings differ.
    pub async fn ensure_stream(&self, settings: &StreamSettings) -> Result<(), EventError> {
        settings.validate()?;
        self.bounded(async {
            self.jetstream
                .get_or_create_stream(settings.to_config())
                .await
                .map(drop)
                .map_err(backend)
        })
        .await
    }

    /// Run one NATS call under `request_timeout`: sending waits for room in
    /// the client's queue, which stops draining while the server stalls.
    async fn bounded<T>(
        &self,
        call: impl Future<Output = Result<T, EventError>>,
    ) -> Result<T, EventError> {
        tokio::time::timeout(self.request_timeout, call)
            .await
            .map_err(|_| EventError::Backend("NATS call timed out".into()))?
    }

    /// A readiness check that asks JetStream for the account info, so it
    /// fails both when the server is unreachable and when JetStream is off.
    pub fn health_check(&self) -> NatsHealth {
        NatsHealth {
            nats: self.clone(),
            name: "nats".to_owned(),
            required: true,
            timeout: self.request_timeout,
        }
    }

    /// Drain the connection: stop subscriptions, flush what was published
    /// and close. Every clone stops working.
    pub async fn close(&self) -> Result<(), EventError> {
        self.bounded(async { self.client.drain().await.map_err(backend) })
            .await
    }
}

/// Where a JetStream stream keeps its messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Storage {
    /// On disk (the default).
    #[default]
    File,
    /// In memory; lost when the server restarts.
    Memory,
}

/// Settings of the stream [`Nats::ensure_stream`] creates.
#[derive(Clone, Debug)]
pub struct StreamSettings {
    /// Stream name: 1 – 128 ASCII letters, digits, `_` or `-`.
    pub name: String,
    /// The subject prefix publishers use; the stream stores `{prefix}.>`.
    pub subject_prefix: String,
    /// Drop messages older than this, at least `duplicate_window`; `None`
    /// keeps them until limits hit.
    pub max_age: Option<Duration>,
    /// Cap on stored bytes; `None` for no cap.
    pub max_bytes: Option<u64>,
    /// Window in which the stream drops a second message with the same
    /// `Nats-Msg-Id` (the envelope id), 1 s – 24 h and at most `max_age`.
    pub duplicate_window: Duration,
    /// Replicas in a cluster, 1 – 5.
    pub replicas: usize,
    /// File or memory storage.
    pub storage: Storage,
}

impl StreamSettings {
    /// Defaults: keep messages until limits, no byte cap, 2 min duplicate
    /// window, one replica, file storage.
    pub fn new(name: &str, subject_prefix: &str) -> Self {
        Self {
            name: name.to_owned(),
            subject_prefix: subject_prefix.to_owned(),
            max_age: None,
            max_bytes: None,
            duplicate_window: Duration::from_secs(120),
            replicas: 1,
            storage: Storage::File,
        }
    }

    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        check_stream_name(&self.name)?;
        check_prefix(&self.subject_prefix)?;
        if self.duplicate_window < Duration::from_secs(1)
            || self.duplicate_window > Duration::from_secs(24 * 60 * 60)
        {
            return Err(EventError::Invalid("duplicate_window must be 1 s - 24 h"));
        }
        if !(1..=5).contains(&self.replicas) {
            return Err(EventError::Invalid("replicas must be 1-5"));
        }
        if self
            .max_bytes
            .is_some_and(|bytes| bytes == 0 || bytes > i64::MAX as u64)
        {
            return Err(EventError::Invalid("max_bytes must be at least 1"));
        }
        if self.max_age.is_some_and(|age| age < Duration::from_secs(1)) {
            return Err(EventError::Invalid("max_age must be at least 1 s"));
        }
        // The server refuses a stream that forgets messages before it
        // forgets their ids.
        if self.max_age.is_some_and(|age| self.duplicate_window > age) {
            return Err(EventError::Invalid(
                "duplicate_window must not exceed max_age",
            ));
        }
        Ok(())
    }

    fn to_config(&self) -> stream::Config {
        stream::Config {
            name: self.name.clone(),
            subjects: vec![format!("{}.>", self.subject_prefix)],
            max_age: self.max_age.unwrap_or_default(),
            max_bytes: self.max_bytes.map_or(-1, |bytes| bytes as i64),
            duplicate_window: self.duplicate_window,
            num_replicas: self.replicas,
            storage: match self.storage {
                Storage::File => stream::StorageType::File,
                Storage::Memory => stream::StorageType::Memory,
            },
            ..Default::default()
        }
    }
}

fn check_stream_name(name: &str) -> Result<(), EventError> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(EventError::Invalid(
            "stream and consumer names are 1-128 ASCII letters, digits, '_' or '-'",
        ));
    }
    Ok(())
}

/// A subject prefix: dot-separated tokens of ASCII letters, digits, `_` or
/// `-`, no wildcards.
fn check_prefix(prefix: &str) -> Result<(), EventError> {
    if prefix.is_empty()
        || prefix.len() > MAX_PREFIX_BYTES
        || !prefix.split('.').all(|token| {
            !token.is_empty()
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
    {
        return Err(EventError::Invalid(
            "subject prefixes are 1-120 bytes of dot-separated ASCII tokens without wildcards",
        ));
    }
    Ok(())
}

/// A filter subject: like a prefix, but `*` and a final `>` are allowed.
fn check_filter(filter: &str) -> Result<(), EventError> {
    let tokens: Vec<&str> = filter.split('.').collect();
    let ok = !filter.is_empty()
        && filter.len() <= 256
        && tokens.iter().enumerate().all(|(index, token)| {
            *token == "*"
                || (*token == ">" && index == tokens.len() - 1)
                || (!token.is_empty()
                    && token
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
        });
    if ok {
        Ok(())
    } else {
        Err(EventError::Invalid("invalid NATS filter subject"))
    }
}

fn encode(
    prefix: &str,
    envelope: &Envelope,
) -> Result<(String, HeaderMap, bytes::Bytes), EventError> {
    envelope.validate()?;
    // Event names allow any dots, but a subject token cannot be empty.
    if envelope.name.split('.').any(str::is_empty) {
        return Err(EventError::Invalid(
            "NATS needs event names without empty dot-separated parts",
        ));
    }
    let body = serde_json::to_vec(envelope).map_err(EventError::Serialization)?;
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Msg-Id", envelope.id.as_str());
    headers.insert("Fox-Event-Name", envelope.name.as_str());
    headers.insert("Fox-Event-Version", envelope.version.to_string());
    Ok((
        format!("{prefix}.{}", envelope.name),
        headers,
        bytes::Bytes::from(body),
    ))
}

fn decode(payload: &[u8]) -> Option<Envelope> {
    let envelope: Envelope = serde_json::from_slice(payload).ok()?;
    envelope.validate().ok().map(|()| envelope)
}

fn finish<T>(span: &tracing::Span, outcome: &Result<T, EventError>) {
    if let Err(error) = outcome {
        span.record("error.type", error.kind());
        span.record("otel.status_code", "ERROR");
    }
}

/// Publishes envelopes to JetStream and waits for the stream's
/// acknowledgement. The body is the envelope as JSON; the headers carry
/// `Nats-Msg-Id` (the envelope id), `Fox-Event-Name` and
/// `Fox-Event-Version`. A publish the stream reports as a duplicate counts
/// as success. Publishing is never retried here: on an error the caller
/// (for example the outbox relay) publishes again, and the duplicate window
/// absorbs the repeat.
#[derive(Clone, Debug)]
pub struct JetStreamPublisher {
    nats: Nats,
    prefix: String,
}

impl JetStreamPublisher {
    /// Publish to `{subject_prefix}.{event name}`; a stream must cover those
    /// subjects (see [`Nats::ensure_stream`]).
    pub fn new(nats: Nats, subject_prefix: &str) -> Result<Self, EventError> {
        check_prefix(subject_prefix)?;
        Ok(Self {
            nats,
            prefix: subject_prefix.to_owned(),
        })
    }
}

impl Publisher for JetStreamPublisher {
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>> {
        let span = tracing::info_span!(
            target: "fox::events",
            "messaging",
            otel.kind = "producer",
            otel.name = "send",
            messaging.system = "nats",
            messaging.operation.type = "send",
            messaging.operation.name = "publish",
            messaging.destination.name = %self.prefix,
            messaging.message.id = %envelope.id,
            error.type = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        Box::pin(
            async move {
                let (subject, headers, body) = encode(&self.prefix, envelope)?;
                // One deadline for sending and the stream's acknowledgement.
                self.nats
                    .bounded(async {
                        let ack = self
                            .nats
                            .jetstream
                            .publish_with_headers(subject, headers, body)
                            .await
                            .map_err(backend)?;
                        ack.await.map(drop).map_err(backend)
                    })
                    .await
            }
            .instrument(span.clone())
            .map(move |outcome| {
                finish(&span, &outcome);
                outcome
            }),
        )
    }
}

/// Publishes envelopes over core NATS, without JetStream, and flushes.
/// **At most once**: nothing is stored, so subscribers that are offline miss
/// the event, and a flush that succeeded does not prove anyone received it.
/// Same subject and headers as [`JetStreamPublisher`]. Publish and flush
/// together are bounded by `request_timeout`.
#[derive(Clone, Debug)]
pub struct CorePublisher {
    nats: Nats,
    prefix: String,
}

impl CorePublisher {
    /// Publish to `{subject_prefix}.{event name}`.
    pub fn new(nats: Nats, subject_prefix: &str) -> Result<Self, EventError> {
        check_prefix(subject_prefix)?;
        Ok(Self {
            nats,
            prefix: subject_prefix.to_owned(),
        })
    }
}

impl Publisher for CorePublisher {
    fn publish<'a>(&'a self, envelope: &'a Envelope) -> BoxFuture<'a, Result<(), EventError>> {
        let span = tracing::info_span!(
            target: "fox::events",
            "messaging",
            otel.kind = "producer",
            otel.name = "send",
            messaging.system = "nats",
            messaging.operation.type = "send",
            messaging.operation.name = "publish_core",
            messaging.destination.name = %self.prefix,
            messaging.message.id = %envelope.id,
            error.type = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        Box::pin(
            async move {
                let (subject, headers, body) = encode(&self.prefix, envelope)?;
                let client = &self.nats.client;
                // Publishing waits for room in the client's queue, which
                // stops draining while the server is unreachable: bound the
                // publish and the flush together.
                let send = async {
                    client
                        .publish_with_headers(subject, headers, body)
                        .await
                        .map_err(backend)?;
                    client.flush().await.map_err(backend)
                };
                tokio::time::timeout(self.nats.request_timeout, send)
                    .await
                    .map_err(|_| EventError::Backend("NATS publish timed out".into()))?
            }
            .instrument(span.clone())
            .map(move |outcome| {
                finish(&span, &outcome);
                outcome
            }),
        )
    }
}

/// Settings of a [`JetStreamConsumer`].
#[derive(Clone, Debug)]
pub struct JetStreamConsumerConfig {
    /// The stream to read.
    pub stream: String,
    /// The durable consumer, shared by every instance of one service (they
    /// split the messages): 1 – 128 ASCII letters, digits, `_` or `-`.
    pub durable: String,
    /// Only these subjects, e.g. `events.order.>`; `None` for the whole
    /// stream.
    pub filter_subject: Option<String>,
    /// Envelopes asked for per fetch, 1 – 1000.
    pub batch_size: usize,
    /// How long a fetch waits for messages, 10 ms – 60 s.
    pub max_wait: Duration,
    /// How long the server waits for an acknowledgement before it redelivers
    /// a message, 1 s – 1 h, and longer than `max_wait` plus the
    /// connection's `request_timeout` (the longest a fetch is read without
    /// progress acknowledgements). Unsettled envelopes of a batch get a
    /// progress acknowledgement every third of it, so beyond that it only
    /// has to cover a stall of the process, not the batch.
    pub ack_wait: Duration,
    /// Deliveries before an envelope goes to the dead-letter sink, 1 – 10,000.
    pub max_deliver: u32,
    /// Delay before the server redelivers an envelope the bus could not take
    /// (no subscriber, bus closed), up to 1 h.
    pub redeliver_backoff: Duration,
    /// Wait after a NATS error before trying again, 1 ms – 1 h.
    pub error_backoff: Duration,
}

impl JetStreamConsumerConfig {
    /// Defaults: whole stream, fetches of 64 waiting up to 5 s, 60 s ack
    /// wait, 10 deliveries, 5 s redelivery delay, 1 s pause after errors.
    pub fn new(stream: &str, durable: &str) -> Self {
        Self {
            stream: stream.to_owned(),
            durable: durable.to_owned(),
            filter_subject: None,
            batch_size: 64,
            max_wait: Duration::from_secs(5),
            ack_wait: Duration::from_secs(60),
            max_deliver: 10,
            redeliver_backoff: Duration::from_secs(5),
            error_backoff: Duration::from_secs(1),
        }
    }

    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), EventError> {
        check_stream_name(&self.stream)?;
        check_stream_name(&self.durable)?;
        if let Some(filter) = &self.filter_subject {
            check_filter(filter)?;
        }
        if !(1..=MAX_BATCH).contains(&self.batch_size) {
            return Err(EventError::Invalid("batch_size must be 1-1000"));
        }
        if self.max_wait < Duration::from_millis(10) || self.max_wait > MAX_TIMEOUT {
            return Err(EventError::Invalid("max_wait must be 10 ms - 60 s"));
        }
        if self.ack_wait < Duration::from_secs(1) || self.ack_wait > MAX_BACKOFF {
            return Err(EventError::Invalid("ack_wait must be 1 s - 1 h"));
        }
        // No progress goes out while a fetch is read; `new` also adds the
        // connection's request_timeout.
        if self.ack_wait <= self.max_wait {
            return Err(EventError::Invalid("ack_wait must exceed max_wait"));
        }
        if !(1..=10_000).contains(&self.max_deliver) {
            return Err(EventError::Invalid("max_deliver must be 1-10000"));
        }
        if self.redeliver_backoff > MAX_BACKOFF {
            return Err(EventError::Invalid("redeliver_backoff must be at most 1 h"));
        }
        if self.error_backoff.is_zero() || self.error_backoff > MAX_BACKOFF {
            return Err(EventError::Invalid("error_backoff must be 1 ms - 1 h"));
        }
        Ok(())
    }
}

/// Feeds a durable JetStream pull consumer into an [`EventBus`].
pub struct JetStreamConsumer {
    bus: EventBus,
    dead_letters: Arc<dyn DeadLetterSink>,
    config: JetStreamConsumerConfig,
    consumer: PullConsumer,
    /// The durable consumer's own limits, which win over `config`.
    max_deliver: Option<i64>,
    ack_wait: Duration,
    /// Deadline of each acknowledgement, from `NatsConfig::request_timeout`.
    request_timeout: Duration,
}

impl fmt::Debug for JetStreamConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JetStreamConsumer")
            .field("config", &self.config)
            .field("max_deliver", &self.max_deliver)
            .field("ack_wait", &self.ack_wait)
            .finish_non_exhaustive()
    }
}

/// What to do with one fetched message.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ack,
    Term,
    Nak(Option<Duration>),
}

impl Outcome {
    fn kind(&self) -> AckKind {
        match self {
            Self::Ack => AckKind::Ack,
            Self::Term => AckKind::Term,
            Self::Nak(delay) => AckKind::Nak(*delay),
        }
    }

    /// Whether acknowledging it removes the message for good.
    fn settles(&self) -> bool {
        matches!(self, Self::Ack | Self::Term)
    }
}

/// How the rest of a batch is settled. Modes only move forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mode {
    /// Hand envelopes to the bus and acknowledge the outcome.
    Deliver,
    /// Shutdown was asked while the bus is open: deliver only envelopes on
    /// their last delivery (the server would not bring them back) and nak
    /// the others.
    Drain,
    /// The bus closed: hand envelopes back (nak, or dead-letter and term on
    /// the last delivery) and acknowledge that.
    HandBack,
    /// An acknowledgement failed: leave the rest of the batch to the
    /// server, dead-lettering only what is on its last delivery.
    Detached,
}

/// How the bus took an envelope, as far as settling the message goes.
#[derive(Debug)]
enum Taken {
    Handled,
    /// The bus is closing: hand the message back.
    Stopping,
    Refused,
}

/// Settle a readable envelope. `delivered` is `None` when the message
/// carries no JetStream delivery info, which can never be counted towards
/// `max_deliver`, so it is dead-lettered instead of retried forever. A
/// message on its last delivery is dead-lettered whatever the reason it was
/// not handled, the bus closing included, because the server will not
/// deliver it again.
fn verdict(
    taken: &Taken,
    delivered: Option<i64>,
    max_deliver: Option<i64>,
    backoff: Duration,
) -> (Outcome, Option<&'static str>) {
    let Some(delivered) = delivered else {
        return (Outcome::Term, Some("delivery_info"));
    };
    let last = max_deliver.is_some_and(|max| delivered >= max);
    match taken {
        Taken::Handled => (Outcome::Ack, None),
        _ if last => (Outcome::Term, Some("max_deliver")),
        Taken::Stopping => (Outcome::Nak(None), None),
        Taken::Refused => (Outcome::Nak(Some(backoff)), None),
    }
}

/// Send progress acknowledgements for the unsettled messages, all at once
/// under one `request_timeout`. A failure only costs an earlier redelivery,
/// so it is logged.
async fn progress(waiting: &[jetstream::Message], timeout: Duration) {
    let all = futures_util::future::join_all(
        waiting
            .iter()
            .map(|message| message.ack_with(AckKind::Progress)),
    );
    let sent = tokio::time::timeout(timeout, all).await;
    if !sent.is_ok_and(|outcomes| outcomes.iter().all(Result::is_ok)) {
        tracing::warn!(target: TARGET, "NATS progress acknowledgement failed");
    }
}

/// Progress acknowledgements for a batch, sent from a task that lives as
/// long as the batch: a fan-out is never cut short because an envelope
/// finished, and the task stops when the batch is dropped.
struct KeepAlive {
    next: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl KeepAlive {
    /// At once and then every `period`, call `send(items, first unsettled
    /// index)` and wait for it before the next tick.
    fn start<M, F, Fut>(items: Arc<Vec<M>>, period: Duration, send: F) -> Self
    where
        M: Send + Sync + 'static,
        F: Fn(Arc<Vec<M>>, usize) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let from = next.clone();
        let task = tokio::spawn(async move {
            // The first tick is immediate: the batch may have waited out a
            // whole fetch without progress.
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let start = from.load(std::sync::atomic::Ordering::SeqCst);
                if start >= items.len() {
                    return;
                }
                send(items.clone(), start).await;
            }
        });
        Self { next, task }
    }

    /// Items up to `index` need no more progress.
    fn settled_through(&self, index: usize) {
        self.next
            .store(index + 1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An acknowledgement is a core publish, which waits for room in the
/// client's queue while the server is unreachable: bound it.
async fn acknowledge(
    message: &jetstream::Message,
    kind: AckKind,
    timeout: Duration,
) -> Result<(), EventError> {
    match tokio::time::timeout(timeout, message.ack_with(kind)).await {
        Ok(outcome) => outcome.map_err(boxed),
        Err(_) => Err(EventError::Backend("NATS acknowledgement timed out".into())),
    }
}

/// Read a fetched batch into `batch`; on an error what arrived stays there.
async fn collect<T, E>(
    mut items: impl futures_util::Stream<Item = Result<T, E>> + Unpin,
    batch: &mut Vec<T>,
) -> Result<(), E> {
    while let Some(item) = items.next().await {
        batch.push(item?);
    }
    Ok(())
}

/// Whether an existing consumer reads the subjects the configuration asks
/// for (`None` = the whole stream).
fn same_filter(server: &jetstream::consumer::Config, wanted: Option<&str>) -> bool {
    let wanted = wanted.unwrap_or_default();
    match server.filter_subjects.as_slice() {
        [] => server.filter_subject == wanted,
        [only] => server.filter_subject.is_empty() && only == wanted,
        _ => false,
    }
}

impl JetStreamConsumer {
    /// Create the durable consumer if needed (explicit acks, `ack_wait`,
    /// `max_deliver`, the filter). An existing durable consumer keeps its
    /// own settings and they win: its `max_deliver` decides when envelopes
    /// are dead-lettered and its `ack_wait` paces the progress
    /// acknowledgements. An existing consumer without explicit acks, or one
    /// that filters other subjects than `filter_subject`, is refused with
    /// [`EventError::Invalid`]. Envelopes that reach
    /// `max_deliver` go to `dead_letters` with reason `max_deliver`.
    pub async fn new(
        nats: Nats,
        bus: EventBus,
        dead_letters: Arc<dyn DeadLetterSink>,
        config: JetStreamConsumerConfig,
    ) -> Result<Self, EventError> {
        config.validate()?;
        // Checked before anything is created, so a bad setting never
        // reaches the server; an existing consumer is checked below.
        if config.ack_wait <= config.max_wait + nats.request_timeout {
            return Err(EventError::Invalid(
                "ack_wait must exceed max_wait + request_timeout",
            ));
        }
        let stream = nats
            .bounded(async {
                nats.jetstream
                    .get_stream(&config.stream)
                    .await
                    .map_err(backend)
            })
            .await?;
        let consumer: PullConsumer = nats
            .bounded(async {
                stream
                    .get_or_create_consumer(
                        &config.durable,
                        pull::Config {
                            durable_name: Some(config.durable.clone()),
                            ack_policy: AckPolicy::Explicit,
                            ack_wait: config.ack_wait,
                            max_deliver: i64::from(config.max_deliver),
                            filter_subject: config.filter_subject.clone().unwrap_or_default(),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(backend)
            })
            .await?;
        let server = &consumer.cached_info().config;
        if server.ack_policy != AckPolicy::Explicit {
            return Err(EventError::Invalid(
                "the durable NATS consumer must use explicit acknowledgements",
            ));
        }
        if !same_filter(server, config.filter_subject.as_deref()) {
            return Err(EventError::Invalid(
                "the durable NATS consumer filters other subjects than filter_subject",
            ));
        }
        // Zero or negative means unlimited deliveries.
        let max_deliver = (server.max_deliver > 0).then_some(server.max_deliver);
        let ack_wait = if server.ack_wait.is_zero() {
            config.ack_wait
        } else {
            server.ack_wait
        };
        if ack_wait <= config.max_wait + nats.request_timeout {
            return Err(EventError::Invalid(
                "the consumer's ack_wait must exceed max_wait + request_timeout",
            ));
        }
        if max_deliver != Some(i64::from(config.max_deliver)) || ack_wait != config.ack_wait {
            tracing::warn!(
                target: TARGET,
                durable = %config.durable,
                "existing NATS consumer settings differ from the configuration; using the server's"
            );
        }
        Ok(Self {
            bus,
            dead_letters,
            config,
            consumer,
            max_deliver,
            ack_wait,
            request_timeout: nats.request_timeout,
        })
    }

    /// The `max_deliver` in force (the durable consumer's), `None` if
    /// unlimited.
    pub fn max_deliver(&self) -> Option<u32> {
        self.max_deliver
            .map(|max| u32::try_from(max).unwrap_or(u32::MAX))
    }

    /// Fetch, deliver and settle one batch. Returns how many envelopes were
    /// acknowledged (handled, or dropped as unreadable or dead-lettered).
    /// See [`Self::run`] for how a batch is settled.
    pub async fn poll_once(&mut self) -> Result<usize, EventError> {
        self.poll_batch(&mut std::future::pending()).await.0
    }

    /// Read what the server has, up to `batch_size`. With nothing pending
    /// the pull waits up to `max_wait` for messages (JetStream answers a
    /// no-wait pull with an expiry only when it expires or messages come),
    /// so an idle consumer does not spin. The read is bounded by
    /// `max_wait + request_timeout`; what arrived before an error or that
    /// deadline is kept.
    async fn fetch(&self, batch: &mut Vec<jetstream::Message>) -> Option<EventError> {
        let read = async {
            let fetched = self
                .consumer
                .fetch()
                .max_messages(self.config.batch_size)
                .expires(self.config.max_wait)
                .messages()
                .await
                .map_err(backend)?;
            collect(fetched, batch).await.map_err(boxed)
        };
        match tokio::time::timeout(self.config.max_wait + self.request_timeout, read).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some(EventError::Backend("NATS fetch timed out".into())),
        }
    }

    /// One batch as a small state machine; also says whether `shutdown`
    /// completed.
    async fn poll_batch<S>(&self, shutdown: &mut S) -> (Result<usize, EventError>, bool)
    where
        S: Future<Output = ()> + Unpin,
    {
        // The fetch is not raced with shutdown: what it pulled is settled.
        let mut batch = Vec::new();
        let mut failure = self.fetch(&mut batch).await;
        if failure.is_some() {
            tracing::warn!(target: TARGET, "reading a NATS batch failed; settling what arrived");
        }
        let batch = Arc::new(batch);
        let timeout = self.request_timeout;
        let keep_alive = KeepAlive::start(
            batch.clone(),
            (self.ack_wait / 3).max(Duration::from_millis(100)),
            move |messages, from| async move { progress(&messages[from..], timeout).await },
        );
        let mut mode = Mode::Deliver;
        let mut shut = false;
        let mut settled = 0;
        for (index, message) in batch.iter().enumerate() {
            if mode == Mode::Detached {
                self.detach(&batch[index..]).await;
                break;
            }
            if !shut && (&mut *shutdown).now_or_never().is_some() {
                shut = true;
                mode = mode.max(Mode::Drain);
            }
            let (outcome, closing) = self.settle(message, mode).await;
            if closing {
                mode = mode.max(Mode::HandBack);
            }
            match acknowledge(message, outcome.kind(), timeout).await {
                Ok(()) => settled += usize::from(outcome.settles()),
                Err(error) => {
                    tracing::warn!(target: TARGET, "settling a NATS message failed");
                    mode = Mode::Detached;
                    failure.get_or_insert(error);
                }
            }
            keep_alive.settled_through(index);
        }
        drop(keep_alive);
        let outcome = match failure {
            Some(error) => Err(error),
            None => Ok(settled),
        };
        (outcome, shut)
    }

    /// Once acknowledgements fail, the rest of a batch is neither delivered
    /// nor acknowledged: the server redelivers it after `ack_wait`. Only a
    /// message on its last delivery (by its known delivery count) would be
    /// lost that way, so it alone is dead-lettered; the server will not
    /// deliver it again, so there is no duplicate.
    async fn detach(&self, rest: &[jetstream::Message]) {
        for message in rest {
            let delivered = message.info().ok().map(|info| info.delivered);
            let last =
                delivered.is_some_and(|count| self.max_deliver.is_some_and(|max| count >= max));
            let envelope = decode(&message.payload);
            if let (true, Some(delivered), Some(envelope)) = (last, delivered, envelope) {
                self.dead_letters
                    .store(DeadLetter {
                        envelope,
                        subscriber: self.config.durable.clone(),
                        attempts: u32::try_from(delivered).unwrap_or(u32::MAX),
                        reason: "max_deliver",
                        error: "an acknowledgement failed before this envelope was handled"
                            .to_owned(),
                    })
                    .await;
            }
        }
    }

    /// Decide one message, handing it to the bus as `mode` allows; also
    /// says whether the bus is closing.
    async fn settle(&self, message: &jetstream::Message, mode: Mode) -> (Outcome, bool) {
        let span = tracing::info_span!(
            target: "fox::events",
            "messaging",
            otel.kind = "consumer",
            otel.name = "receive",
            messaging.system = "nats",
            messaging.operation.type = "receive",
            messaging.operation.name = "fetch",
            messaging.destination.name = %self.config.stream,
            messaging.consumer.group.name = %self.config.durable,
            messaging.message.id = tracing::field::Empty,
            error.type = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
        );
        let fail = |kind: &str| {
            span.record("error.type", kind);
            span.record("otel.status_code", "ERROR");
        };
        let Some(envelope) = decode(&message.payload) else {
            // A malformed message can never be handled: drop it for good.
            fail("decode");
            tracing::warn!(target: TARGET, "terminated an unreadable NATS message");
            return (Outcome::Term, false);
        };
        span.record("messaging.message.id", envelope.id.as_str());
        let delivered = match message.info() {
            Ok(info) => Some(info.delivered),
            Err(_) => {
                fail("delivery_info");
                tracing::warn!(target: TARGET, "NATS message without delivery info");
                None
            }
        };
        let last = delivered.is_some_and(|count| self.max_deliver.is_some_and(|max| count >= max));
        let deliver = match mode {
            Mode::Deliver => true,
            Mode::Drain => last,
            Mode::HandBack | Mode::Detached => false,
        };
        let (taken, error) = match delivered {
            None => (
                Taken::Refused,
                "the message carries no JetStream delivery info".to_owned(),
            ),
            Some(_) if !deliver => (
                Taken::Stopping,
                "the batch stopped before this envelope was handled".to_owned(),
            ),
            Some(_) => match self
                .bus
                .deliver(envelope.clone())
                .instrument(span.clone())
                .await
            {
                Ok(_) => (Taken::Handled, String::new()),
                Err(error) => {
                    fail(error.kind());
                    let taken = if matches!(error, EventError::Closed | EventError::Interrupted) {
                        Taken::Stopping
                    } else {
                        Taken::Refused
                    };
                    (taken, error.to_string())
                }
            },
        };
        let closing = deliver && matches!(taken, Taken::Stopping);
        let (outcome, reason) = verdict(
            &taken,
            delivered,
            self.max_deliver,
            self.config.redeliver_backoff,
        );
        if let Some(reason) = reason {
            self.dead_letters
                .store(DeadLetter {
                    envelope,
                    subscriber: self.config.durable.clone(),
                    attempts: delivered.map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX)),
                    reason,
                    error,
                })
                .await;
        }
        (outcome, closing)
    }

    /// Consume until `shutdown` completes or the bus closes.
    ///
    /// Each batch is a small state machine over its messages, in order,
    /// with four modes that only move forward:
    ///
    /// - **deliver**: hand the envelope to the bus, then acknowledge the
    ///   outcome (ack when handled, nak with `redeliver_backoff` when
    ///   refused, term after dead-lettering on the last delivery);
    /// - **drain**, once `shutdown` completes (checked between envelopes)
    ///   while the bus is open: deliver only envelopes on their last
    ///   delivery, which the server would not bring back, and nak the rest;
    /// - **hand back**, once the bus closes: do not deliver; nak, or
    ///   dead-letter and term on the last delivery;
    /// - **detached**, once an acknowledgement fails: stop. The rest of the
    ///   batch is neither delivered nor acknowledged and the server
    ///   redelivers it after `ack_wait`; only messages whose known delivery
    ///   count reached `max_deliver` (which the server will not redeliver)
    ///   are dead-lettered.
    ///
    /// A task that lives as long as the batch sends progress
    /// acknowledgements for the unsettled messages every third of
    /// `ack_wait`; their failures are only logged. Every acknowledgement is bounded by `request_timeout` and
    /// the fetch by `max_wait + request_timeout`, so a stalled server
    /// cannot hold shutdown. NATS errors are logged and retried after
    /// `error_backoff`.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            if (&mut shutdown).now_or_never().is_some() || self.bus.is_closed() {
                return;
            }
            let (outcome, shut) = self.poll_batch(&mut shutdown).await;
            if shut {
                return;
            }
            if let Err(error) = outcome {
                tracing::warn!(
                    target: TARGET,
                    error_type = error.kind(),
                    "nats consumer batch failed"
                );
                tokio::select! {
                    () = &mut shutdown => return,
                    () = tokio::time::sleep(self.config.error_backoff) => {}
                }
            }
        }
    }
}

/// JetStream readiness check from [`Nats::health_check`].
#[derive(Clone, Debug)]
pub struct NatsHealth {
    nats: Nats,
    name: String,
    required: bool,
    timeout: Duration,
}

impl NatsHealth {
    /// Report under another name (see the core health naming rules).
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Only degrade readiness when NATS is down.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Deadline of one probe; defaults to `request_timeout`.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl HealthCheck for NatsHealth {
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
        Box::pin(async move {
            self.nats
                .jetstream
                .query_account()
                .await
                .map(drop)
                .map_err(Into::into)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_settings_are_checked_and_secrets_redacted() {
        let config = NatsConfig::new(["nats://127.0.0.1:4222", "tls://nats.example:4222"]);
        config.validate().unwrap();
        let reject = |change: fn(&mut NatsConfig)| {
            let mut config = NatsConfig::new(["nats://127.0.0.1:4222"]);
            change(&mut config);
            assert!(config.validate().is_err(), "{config:?}");
        };
        reject(|c| c.servers.clear());
        reject(|c| c.servers = vec!["http://127.0.0.1:4222".into()]);
        reject(|c| c.servers = vec!["127.0.0.1:4222".into()]);
        reject(|c| c.servers = vec!["nats://ana:secret@127.0.0.1:4222".into()]);
        reject(|c| c.servers = vec!["nats://s3cr3t-token@127.0.0.1:4222".into()]);
        reject(|c| c.servers = vec!["nats://127.0.0.1:4222".into(); 33]);
        reject(|c| c.auth = NatsAuth::Token(String::new()));
        reject(|c| c.name = String::new());
        reject(|c| c.connection_timeout = Duration::ZERO);
        reject(|c| c.request_timeout = Duration::from_secs(61));
        reject(|c| c.client_capacity = 0);
        reject(|c| c.max_reconnects = Some(0));
        let mut config = NatsConfig::new(["nats://127.0.0.1:4222"]);
        config.max_reconnects = Some(1);
        config.validate().unwrap();

        let config = NatsConfig {
            auth: NatsAuth::UserPassword {
                user: "ana".into(),
                password: "hunter2".into(),
            },
            ..config
        };
        let debug = format!("{config:?}");
        assert!(
            !debug.contains("hunter2") && !debug.contains("ana"),
            "{debug}"
        );
        let token = format!("{:?}", NatsAuth::Token("s3cr3t".into()));
        assert!(!token.contains("s3cr3t"), "{token}");
    }

    #[test]
    fn names_prefixes_and_filters_are_checked() {
        StreamSettings::new("EVENTS", "app.events")
            .validate()
            .unwrap();
        for (name, prefix) in [
            ("", "events"),
            ("has.dot", "events"),
            ("EVENTS", ""),
            ("EVENTS", "events.>"),
            ("EVENTS", "events.*"),
            ("EVENTS", "events..x"),
            ("EVENTS", "has space"),
        ] {
            assert!(
                StreamSettings::new(name, prefix).validate().is_err(),
                "{name} {prefix}"
            );
        }
        let settings = StreamSettings {
            replicas: 6,
            ..StreamSettings::new("EVENTS", "events")
        };
        assert!(settings.validate().is_err());
        let settings = StreamSettings {
            duplicate_window: Duration::ZERO,
            ..StreamSettings::new("EVENTS", "events")
        };
        assert!(settings.validate().is_err());

        for filter in ["events.>", "events.*.placed", "events.order.placed"] {
            check_filter(filter).unwrap();
        }
        for filter in ["", "events.>.x", "events..x", "events.a b"] {
            assert!(check_filter(filter).is_err(), "{filter}");
        }
    }

    #[test]
    fn consumer_settings_are_bounded() {
        let config = JetStreamConsumerConfig::new("EVENTS", "billing");
        config.validate().unwrap();
        let reject = |change: fn(&mut JetStreamConsumerConfig)| {
            let mut config = JetStreamConsumerConfig::new("EVENTS", "billing");
            change(&mut config);
            assert!(config.validate().is_err(), "{config:?}");
        };
        reject(|c| c.batch_size = 0);
        reject(|c| c.batch_size = 1001);
        reject(|c| c.max_wait = Duration::from_millis(5));
        reject(|c| c.ack_wait = Duration::from_millis(500));
        reject(|c| c.max_deliver = 0);
        // A fetch is read without progress acknowledgements.
        reject(|c| {
            c.ack_wait = Duration::from_secs(5);
            c.max_wait = Duration::from_secs(5);
        });
        let config = JetStreamConsumerConfig {
            ack_wait: Duration::from_secs(2),
            max_wait: Duration::from_secs(1),
            ..JetStreamConsumerConfig::new("EVENTS", "billing")
        };
        config.validate().unwrap();
        reject(|c| c.error_backoff = Duration::ZERO);
        reject(|c| c.durable = "bad.name".into());
        reject(|c| c.filter_subject = Some("events.>.x".into()));
    }

    #[test]
    fn envelopes_round_trip_with_dedup_headers() {
        let envelope = Envelope {
            id: "order-7".into(),
            name: "order.placed".into(),
            version: 2,
            occurred_at_ms: 1,
            payload: serde_json::json!({"id": 7}),
        };
        let (subject, headers, body) = encode("app.events", &envelope).unwrap();
        assert_eq!(subject, "app.events.order.placed");
        assert_eq!(headers.get("Nats-Msg-Id").unwrap().as_str(), "order-7");
        assert_eq!(headers.get("Fox-Event-Version").unwrap().as_str(), "2");
        assert_eq!(decode(&body).unwrap(), envelope);
        assert!(decode(b"not json").is_none());
        for name in ["order.", ".order", "order..placed"] {
            let envelope = Envelope {
                name: name.into(),
                ..envelope.clone()
            };
            assert!(
                matches!(encode("app", &envelope), Err(EventError::Invalid(_))),
                "{name}"
            );
        }
        assert!(
            decode(br#"{"id":"","name":"x","version":1,"occurred_at_ms":0,"payload":null}"#)
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_first_progress_goes_out_at_once() {
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = sent.clone();
        let _keep_alive = KeepAlive::start(
            Arc::new(vec![1u32]),
            Duration::from_secs(60),
            move |_, _| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn progress_fan_outs_outlive_fast_envelopes() {
        // Each fan-out takes 150 ms; envelopes settle every 20 ms. A
        // fan-out tied to one envelope would always be cut short.
        let finished = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = finished.clone();
        let keep_alive = KeepAlive::start(
            Arc::new((0..100).collect::<Vec<u32>>()),
            Duration::from_millis(100),
            move |_, _| {
                let counter = counter.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            },
        );
        for index in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            keep_alive.settled_through(index);
        }
        assert!(finished.load(std::sync::atomic::Ordering::SeqCst) >= 3);
        // Nothing left to keep alive: the task ends by itself.
        keep_alive.settled_through(99);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(keep_alive.task.is_finished());
    }

    #[test]
    fn the_duplicate_window_fits_in_max_age() {
        let settings = |age: u64| StreamSettings {
            max_age: Some(Duration::from_secs(age)),
            ..StreamSettings::new("EVENTS", "events")
        };
        // The default window is 2 min.
        assert!(matches!(
            settings(60).validate(),
            Err(EventError::Invalid(_))
        ));
        settings(120).validate().unwrap();
        StreamSettings {
            duplicate_window: Duration::from_secs(30),
            ..settings(60)
        }
        .validate()
        .unwrap();
    }

    #[tokio::test]
    async fn a_read_error_keeps_what_arrived_for_delivery() {
        let mut batch = Vec::new();
        let items = futures_util::stream::iter([Ok(1), Ok(2), Err("409"), Ok(3)]);
        assert_eq!(collect(items, &mut batch).await, Err("409"));
        assert_eq!(batch, [1, 2]);
        let mut batch = Vec::new();
        let items = futures_util::stream::iter([Ok::<_, &str>(1), Ok(2)]);
        assert_eq!(collect(items, &mut batch).await, Ok(()));
        assert_eq!(batch, [1, 2]);
    }

    #[test]
    fn last_deliveries_are_dead_lettered_whatever_stopped_them() {
        let backoff = Duration::from_secs(5);
        let max = Some(3);
        // Before the last delivery: retry, or hand back while stopping.
        assert_eq!(
            verdict(&Taken::Refused, Some(2), max, backoff),
            (Outcome::Nak(Some(backoff)), None)
        );
        assert_eq!(
            verdict(&Taken::Stopping, Some(2), max, backoff),
            (Outcome::Nak(None), None)
        );
        // On it: the server will not deliver again, so dead-letter.
        for taken in [Taken::Refused, Taken::Stopping] {
            assert_eq!(
                verdict(&taken, Some(3), max, backoff),
                (Outcome::Term, Some("max_deliver"))
            );
        }
        assert_eq!(
            verdict(&Taken::Handled, Some(3), max, backoff),
            (Outcome::Ack, None)
        );
        // Unlimited deliveries never dead-letter.
        assert_eq!(
            verdict(&Taken::Refused, Some(500), None, backoff),
            (Outcome::Nak(Some(backoff)), None)
        );
        // No delivery info: never counted, so never retried blindly.
        for taken in [Taken::Refused, Taken::Stopping] {
            assert_eq!(
                verdict(&taken, None, max, backoff),
                (Outcome::Term, Some("delivery_info"))
            );
        }
    }
}
