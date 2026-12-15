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
    /// Reconnection attempts after a lost connection; `None` retries forever.
    pub max_reconnects: Option<usize>,
}

impl NatsConfig {
    /// Defaults: no credentials, TLS as the URLs say, name `fox`, 5 s
    /// connection and request timeouts, reconnect forever.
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
        self.jetstream
            .get_or_create_stream(settings.to_config())
            .await
            .map(drop)
            .map_err(backend)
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
        self.client.drain().await.map_err(backend)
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
    /// Drop messages older than this; `None` keeps them until limits hit.
    pub max_age: Option<Duration>,
    /// Cap on stored bytes; `None` for no cap.
    pub max_bytes: Option<u64>,
    /// Window in which the stream drops a second message with the same
    /// `Nats-Msg-Id` (the envelope id), 1 s – 24 h.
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
                let ack = self
                    .nats
                    .jetstream
                    .publish_with_headers(subject, headers, body)
                    .await
                    .map_err(backend)?;
                ack.await.map(drop).map_err(backend)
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
/// Same subject and headers as [`JetStreamPublisher`].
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
                client
                    .publish_with_headers(subject, headers, body)
                    .await
                    .map_err(backend)?;
                tokio::time::timeout(self.nats.request_timeout, client.flush())
                    .await
                    .map_err(|_| EventError::Backend("NATS flush timed out".into()))?
                    .map_err(backend)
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
    /// a message, 1 s – 1 h. Keep it above the time the bus needs to handle
    /// one envelope, retries included.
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
}

impl fmt::Debug for JetStreamConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JetStreamConsumer")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// What to do with one fetched message.
enum Outcome {
    Ack,
    Term,
    Nak(Option<Duration>),
}

impl JetStreamConsumer {
    /// Create the durable consumer if needed (explicit acks, `ack_wait`,
    /// `max_deliver`, the filter). An existing durable consumer keeps its
    /// own settings. Envelopes that reach `max_deliver` go to
    /// `dead_letters` with reason `max_deliver`.
    pub async fn new(
        nats: Nats,
        bus: EventBus,
        dead_letters: Arc<dyn DeadLetterSink>,
        config: JetStreamConsumerConfig,
    ) -> Result<Self, EventError> {
        config.validate()?;
        let stream = nats
            .jetstream
            .get_stream(&config.stream)
            .await
            .map_err(backend)?;
        let consumer = stream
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
            .map_err(backend)?;
        Ok(Self {
            bus,
            dead_letters,
            config,
            consumer,
        })
    }

    /// Fetch, deliver and settle one batch. Returns how many envelopes were
    /// acknowledged (handled, or dropped as unreadable or dead-lettered).
    /// When the bus closes, the rest of the batch is handed back to the
    /// server for redelivery.
    pub async fn poll_once(&mut self) -> Result<usize, EventError> {
        let mut batch = self
            .consumer
            .fetch()
            .max_messages(self.config.batch_size)
            .expires(self.config.max_wait)
            .messages()
            .await
            .map_err(backend)?;
        let mut settled = 0;
        let mut stopping = false;
        while let Some(message) = batch.next().await {
            let message = message.map_err(boxed)?;
            let outcome = if stopping {
                Outcome::Nak(None)
            } else {
                let delivered = message.info().map_or(1, |info| info.delivered);
                let (outcome, stop) = self.handle(&message.payload, delivered).await;
                stopping = stop;
                outcome
            };
            let kind = match outcome {
                Outcome::Ack => {
                    settled += 1;
                    AckKind::Ack
                }
                Outcome::Term => {
                    settled += 1;
                    AckKind::Term
                }
                Outcome::Nak(delay) => AckKind::Nak(delay),
            };
            message.ack_with(kind).await.map_err(boxed)?;
        }
        Ok(settled)
    }

    /// Deliver one payload; also says whether to stop the batch.
    async fn handle(&self, payload: &[u8], delivered: i64) -> (Outcome, bool) {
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
        let Some(envelope) = decode(payload) else {
            // A malformed message can never be handled: drop it for good.
            span.record("error.type", "decode");
            span.record("otel.status_code", "ERROR");
            tracing::warn!(target: TARGET, "terminated an unreadable NATS message");
            return (Outcome::Term, false);
        };
        span.record("messaging.message.id", envelope.id.as_str());
        match self
            .bus
            .deliver(envelope.clone())
            .instrument(span.clone())
            .await
        {
            Ok(_) => (Outcome::Ack, false),
            Err(error) => {
                span.record("error.type", error.kind());
                span.record("otel.status_code", "ERROR");
                if matches!(error, EventError::Closed | EventError::Interrupted) {
                    return (Outcome::Nak(None), true);
                }
                if delivered >= i64::from(self.config.max_deliver) {
                    self.dead_letters
                        .store(DeadLetter {
                            envelope,
                            subscriber: self.config.durable.clone(),
                            attempts: u32::try_from(delivered).unwrap_or(u32::MAX),
                            reason: "max_deliver",
                            error: error.to_string(),
                        })
                        .await;
                    return (Outcome::Term, false);
                }
                (Outcome::Nak(Some(self.config.redeliver_backoff)), false)
            }
        }
    }

    /// Consume until `shutdown` completes or the bus closes. Shutdown is
    /// checked between batches, so the batch in progress is settled first
    /// (a fetch may delay it by up to `max_wait`). NATS errors are logged
    /// and retried after `error_backoff`.
    pub async fn run(mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            if (&mut shutdown).now_or_never().is_some() || self.bus.is_closed() {
                return;
            }
            if let Err(error) = self.poll_once().await {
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
        assert!(
            decode(br#"{"id":"","name":"x","version":1,"occurred_at_ms":0,"payload":null}"#)
                .is_none()
        );
    }
}
