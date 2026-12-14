#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use fox_framework::{
    health::{CheckError, CheckFuture, DEFAULT_CHECK_TIMEOUT, HealthCheck},
    resilience::{Failure, PolicyConfigError, Resilience, ResilienceError, Retry, RetryConfig},
};
use futures_util::TryStreamExt;
use mongodb::{
    Client, Collection,
    bson::{Bson, Document, doc},
    error::{ErrorKind, WriteFailure},
    options::{ClientOptions, FindOptions, ReplaceOptions},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fmt,
    future::Future,
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing::{Instrument, field::Empty};

pub use mongodb::bson;

/// `db.system` value attached to every span.
pub const DB_SYSTEM: &str = "mongodb";
/// Largest page a [`Repository`] returns, whatever the configuration.
pub const MAX_PAGE_SIZE: u32 = 1_000;
/// Largest accepted document id, in bytes.
pub const MAX_ID_BYTES: usize = 1_024;
/// Largest serialized document accepted, in bytes (MongoDB's own limit).
pub const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_POOL: u32 = 1_000;
const DUPLICATE_KEY: i32 = 11_000;

/// Field names used in stored documents: `_id`, the version counter and the
/// application data. Filters passed to [`Repository::find`] address data
/// fields as `data.<field>`.
pub const VERSION_FIELD: &str = "version";
/// See [`VERSION_FIELD`].
pub const DATA_FIELD: &str = "data";

// ---------------------------------------------------------------------------
// Errors

/// Why a repository operation failed. Messages never contain document data,
/// connection strings or credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The document does not exist.
    NotFound,
    /// The document already exists, or its version did not match.
    Conflict,
    /// The server asked the client to slow down.
    Throttled,
    /// The operation exceeded its deadline.
    Timeout,
    /// The server could not be reached, or a resilience policy rejected the call.
    Unavailable,
    /// The configuration or an argument is out of range.
    Invalid(String),
    /// A value could not be converted to or from BSON.
    Serialization(String),
    /// Any other driver or server error.
    Other(String),
}

impl Error {
    /// Whether retrying the same idempotent operation may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Throttled | Self::Timeout | Self::Unavailable)
    }

    /// Low-cardinality label recorded as `error.type` on spans.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Throttled => "throttled",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::Invalid(_) => "invalid",
            Self::Serialization(_) => "serialization",
            Self::Other(_) => "other",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("document not found"),
            Self::Conflict => f.write_str("document exists or its version changed"),
            Self::Throttled => f.write_str("mongodb throttled the request"),
            Self::Timeout => f.write_str("mongodb operation timed out"),
            Self::Unavailable => f.write_str("mongodb is unavailable"),
            Self::Invalid(message) => write!(f, "invalid mongodb configuration: {message}"),
            Self::Serialization(message) => write!(f, "bson conversion failed: {message}"),
            Self::Other(message) => write!(f, "mongodb error: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<PolicyConfigError> for Error {
    fn from(error: PolicyConfigError) -> Self {
        Self::Invalid(error.to_string())
    }
}

impl From<ResilienceError<Error>> for Error {
    fn from(error: ResilienceError<Error>) -> Self {
        match error {
            ResilienceError::Timeout => Self::Timeout,
            ResilienceError::CircuitOpen | ResilienceError::BulkheadFull => Self::Unavailable,
            ResilienceError::Inner(error) => error,
            ResilienceError::RetriesExhausted { last, .. } => (*last).into(),
        }
    }
}

/// Map a driver error to [`Error`]. Duplicate keys are conflicts; network,
/// pool and server-selection failures are `Unavailable`.
pub fn classify(error: &mongodb::error::Error) -> Error {
    match error.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(write)) if write.code == DUPLICATE_KEY => {
            Error::Conflict
        }
        ErrorKind::InsertMany(failure)
            if failure
                .write_errors
                .as_ref()
                .is_some_and(|errors| errors.iter().any(|e| e.code == DUPLICATE_KEY)) =>
        {
            Error::Conflict
        }
        ErrorKind::Command(command) if command.code == DUPLICATE_KEY => Error::Conflict,
        ErrorKind::Command(command) if THROTTLE_CODES.contains(&command.code) => Error::Throttled,
        ErrorKind::Command(command) if command.code == MAX_TIME_EXPIRED => Error::Timeout,
        ErrorKind::Io(_)
        | ErrorKind::ConnectionPoolCleared { .. }
        | ErrorKind::ServerSelection { .. }
        | ErrorKind::DnsResolve { .. }
        | ErrorKind::Shutdown => Error::Unavailable,
        ErrorKind::BsonDeserialization(_) => Error::Serialization(DECODE_FAILED.into()),
        ErrorKind::BsonSerialization(_) => Error::Serialization(ENCODE_FAILED.into()),
        ErrorKind::InvalidArgument { .. } => Error::Invalid("invalid argument".into()),
        _ if error.contains_label("SystemOverloadedError") => Error::Throttled,
        _ => Error::Other(kind_name(&error.kind).into()),
    }
}

/// Server codes for exceeded rate or memory limits.
const THROTTLE_CODES: [i32; 2] = [16_500, 462];

/// Fixed messages for conversion failures: serde errors quote the offending
/// value, which may be personal data, so they are never surfaced.
const ENCODE_FAILED: &str = "data could not be encoded as bson";
const DECODE_FAILED: &str = "stored data does not match the requested type";

/// `MaxTimeMSExpired`.
const MAX_TIME_EXPIRED: i32 = 50;

/// A stable name for the driver error kind; the driver's own messages may echo
/// connection details, so they are not surfaced.
fn kind_name(kind: &ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Authentication { .. } => "authentication failed",
        ErrorKind::Command(_) => "command failed",
        ErrorKind::Write(_) => "write failed",
        ErrorKind::Transaction { .. } => "transaction failed",
        ErrorKind::InvalidResponse { .. } => "invalid server response",
        ErrorKind::IncompatibleServer { .. } => "incompatible server",
        _ => "driver error",
    }
}

// ---------------------------------------------------------------------------
// Configuration

/// A connection string. Its `Debug` output is redacted because it usually
/// carries credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionString(String);

impl ConnectionString {
    /// Wrap a `mongodb://` or `mongodb+srv://` URI.
    pub fn new(uri: impl Into<String>) -> Self {
        Self(uri.into())
    }

    /// The raw URI. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ConnectionString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConnectionString(<redacted>)")
    }
}

/// Explicit configuration for [`MongoStore`]. Nothing is read from the
/// environment.
#[derive(Debug, Clone, PartialEq)]
pub struct MongoConfig {
    /// Connection string (`mongodb://…` or `mongodb+srv://…`).
    pub uri: ConnectionString,
    /// Database that holds the repositories' collections.
    pub database: String,
    /// Optional `appName` reported to the server.
    pub app_name: Option<String>,
    /// Pool bounds: `1..=1000`, with `min_pool_size <= max_pool_size`.
    pub max_pool_size: u32,
    /// Connections kept open while idle.
    pub min_pool_size: u32,
    /// Deadline for establishing a connection; `(0, 300s]`.
    pub connect_timeout: Duration,
    /// Deadline for finding a suitable server; `(0, 300s]`.
    pub server_selection_timeout: Duration,
    /// Deadline for each operation attempt; `(0, 300s]`.
    pub operation_timeout: Duration,
    /// Retry policy for idempotent operations (reads, unconditional deletes).
    /// `None` disables retries.
    pub retry: Option<RetryConfig>,
    /// Default and maximum page sizes; `1..=1000`.
    pub default_page_size: u32,
    /// See [`MongoConfig::default_page_size`].
    pub max_page_size: u32,
    /// Largest serialized document accepted on writes; `1..=16 MiB`.
    pub max_document_bytes: usize,
    /// Health check name and deadline.
    pub health_name: String,
    /// See [`MongoConfig::health_name`].
    pub health_timeout: Duration,
}

impl MongoConfig {
    /// Defaults for everything except the connection string and database.
    pub fn new(uri: ConnectionString, database: impl Into<String>) -> Self {
        Self {
            uri,
            database: database.into(),
            app_name: None,
            max_pool_size: 10,
            min_pool_size: 0,
            connect_timeout: Duration::from_secs(5),
            server_selection_timeout: Duration::from_secs(5),
            operation_timeout: Duration::from_secs(5),
            retry: Some(RetryConfig::default()),
            default_page_size: 100,
            max_page_size: MAX_PAGE_SIZE,
            max_document_bytes: MAX_DOCUMENT_BYTES,
            health_name: "mongodb".into(),
            health_timeout: DEFAULT_CHECK_TIMEOUT,
        }
    }

    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), Error> {
        let uri = self.uri.expose();
        if !(uri.starts_with("mongodb://") || uri.starts_with("mongodb+srv://")) {
            return Err(invalid("uri must start with mongodb:// or mongodb+srv://"));
        }
        validate_database(&self.database)?;
        if let Some(name) = &self.app_name
            && (name.is_empty() || name.len() > 128)
        {
            return Err(invalid("app_name must be 1 to 128 bytes"));
        }
        if self.max_pool_size == 0 || self.max_pool_size > MAX_POOL {
            return Err(invalid("max_pool_size must be between 1 and 1000"));
        }
        if self.min_pool_size > self.max_pool_size {
            return Err(invalid("min_pool_size must not exceed max_pool_size"));
        }
        for (name, value) in [
            ("connect_timeout", self.connect_timeout),
            ("server_selection_timeout", self.server_selection_timeout),
            ("operation_timeout", self.operation_timeout),
            ("health_timeout", self.health_timeout),
        ] {
            if value.is_zero() || value > MAX_TIMEOUT {
                return Err(invalid(format!(
                    "{name} must be greater than zero and at most 300s"
                )));
            }
        }
        if let Some(retry) = &self.retry {
            retry.validate()?;
        }
        if self.max_page_size == 0 || self.max_page_size > MAX_PAGE_SIZE {
            return Err(invalid("max_page_size must be between 1 and 1000"));
        }
        if self.default_page_size == 0 || self.default_page_size > self.max_page_size {
            return Err(invalid(
                "default_page_size must be between 1 and max_page_size",
            ));
        }
        if self.max_document_bytes == 0 || self.max_document_bytes > MAX_DOCUMENT_BYTES {
            return Err(invalid("max_document_bytes must be between 1 and 16 MiB"));
        }
        validate_health_name(&self.health_name)?;
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn validate_database(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.len() > 63 || name.chars().any(|c| "/\\. \"$*<>:|?\0".contains(c)) {
        return Err(invalid(
            "database must be 1 to 63 bytes without /\\. \"$*<>:|? or NUL",
        ));
    }
    Ok(())
}

/// Collection names: 1 to 120 bytes, no `$` or NUL, not `system.*`.
pub fn validate_collection(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 120
        || name.contains(['$', '\0'])
        || name.starts_with("system.")
    {
        return Err(invalid(
            "collection must be 1 to 120 bytes, without $ or NUL, not system.*",
        ));
    }
    Ok(())
}

fn validate_health_name(name: &str) -> Result<(), Error> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
    if valid {
        Ok(())
    } else {
        Err(invalid("health_name must be 1 to 64 bytes of [a-z0-9-_.]"))
    }
}

fn validate_id(id: &str) -> Result<(), Error> {
    if id.is_empty() || id.len() > MAX_ID_BYTES {
        return Err(invalid("id must be 1 to 1024 bytes"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Store

/// A pooled MongoDB client bound to one database.
#[derive(Clone)]
pub struct MongoStore {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client,
    database: mongodb::Database,
    config: MongoConfig,
    policy: Resilience,
    closed: AtomicBool,
}

impl fmt::Debug for MongoStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MongoStore")
            .field("database", &self.inner.config.database)
            .finish_non_exhaustive()
    }
}

impl MongoStore {
    /// Validate `config` and build the client. Connections open lazily on the
    /// first operation, except that `mongodb+srv://` URIs resolve DNS here.
    pub async fn connect(config: MongoConfig) -> Result<Self, Error> {
        config.validate()?;
        let mut options = ClientOptions::parse(config.uri.expose())
            .await
            .map_err(|error| match classify(&error) {
                Error::Other(_) | Error::Invalid(_) => invalid("uri could not be parsed"),
                other => other,
            })?;
        options.app_name = config.app_name.clone().or(options.app_name);
        options.max_pool_size = Some(config.max_pool_size);
        options.min_pool_size = Some(config.min_pool_size);
        options.connect_timeout = Some(config.connect_timeout);
        options.server_selection_timeout = Some(config.server_selection_timeout);
        // Reads are retried by the Fox policy (idempotent operations only).
        // Retryable writes stay on: the server deduplicates them.
        options.retry_reads = Some(false);
        let client = Client::with_options(options).map_err(|error| classify(&error))?;
        let database = client.database(&config.database);
        let mut policy = Resilience::new("mongodb").timeout(config.operation_timeout)?;
        if let Some(retry) = &config.retry {
            policy = policy.retry(Retry::new(retry.clone())?);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                database,
                config,
                policy,
                closed: AtomicBool::new(false),
            }),
        })
    }

    /// The validated configuration.
    pub fn config(&self) -> &MongoConfig {
        &self.inner.config
    }

    /// The underlying driver database, for operations this crate does not wrap
    /// (indexes, aggregation). Calls made through it bypass Fox policies.
    pub fn database(&self) -> &mongodb::Database {
        &self.inner.database
    }

    /// A typed repository over `collection`.
    pub fn repository<T>(&self, collection: &str) -> Result<Repository<T>, Error>
    where
        T: Serialize + DeserializeOwned + Send + Sync,
    {
        validate_collection(collection)?;
        Ok(Repository {
            store: self.clone(),
            collection: self.inner.database.collection(collection),
            name: collection.to_owned(),
            marker: PhantomData,
        })
    }

    /// A readiness check that runs `ping` against the database.
    pub fn health_check(&self) -> MongoHealth {
        MongoHealth {
            store: self.clone(),
            required: true,
        }
    }

    /// Close the shared pool for every clone of this store, including its
    /// repositories and health checks. New operations fail with
    /// [`Error::Unavailable`] at once; the driver waits for sessions and
    /// cursors that are still in use before closing connections.
    pub async fn close(&self) {
        if !self.inner.closed.swap(true, Ordering::SeqCst) {
            self.inner.client.clone().shutdown().await;
        }
    }

    /// Whether [`MongoStore::close`] has been called on any clone.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    async fn run<R, F, Fut>(
        &self,
        operation: &'static str,
        collection: &str,
        idempotent: bool,
        call: F,
    ) -> Result<R, Error>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<R, Error>>,
    {
        let span = tracing::info_span!(
            "db.operation",
            otel.name = format!("{operation} {collection}"),
            otel.kind = "client",
            db.system = DB_SYSTEM,
            db.namespace = %self.inner.config.database,
            db.collection.name = collection,
            db.operation.name = operation,
            error.type = Empty,
            otel.status_code = Empty,
        );
        if self.is_closed() {
            return Err(Error::Unavailable);
        }
        let policy = &self.inner.policy;
        let result = async {
            if idempotent {
                policy
                    .call_classified(
                        |failure| match failure {
                            Failure::Timeout => true,
                            Failure::Inner(error) => error.is_transient(),
                        },
                        call,
                    )
                    .await
            } else {
                policy.call(call).await
            }
        }
        .instrument(span.clone())
        .await
        .map_err(Error::from);
        if let Err(error) = &result
            && !matches!(error, Error::NotFound | Error::Conflict)
        {
            span.record("error.type", error.kind());
            span.record("otel.status_code", "ERROR");
        }
        result
    }
}

/// Readiness check for a [`MongoStore`]; see [`MongoStore::health_check`].
pub struct MongoHealth {
    store: MongoStore,
    required: bool,
}

impl MongoHealth {
    /// Only degrade readiness instead of failing it.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

impl HealthCheck for MongoHealth {
    fn name(&self) -> &str {
        &self.store.inner.config.health_name
    }

    fn required(&self) -> bool {
        self.required
    }

    fn timeout(&self) -> Duration {
        self.store.inner.config.health_timeout
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            if self.store.is_closed() {
                return Err(Box::new(Error::Unavailable) as CheckError);
            }
            self.store
                .inner
                .database
                .run_command(doc! { "ping": 1 })
                .await
                .map(|_| ())
                .map_err(|error| Box::new(classify(&error)) as CheckError)
        })
    }
}

// ---------------------------------------------------------------------------
// Repository

/// A stored document with its id and optimistic-concurrency version.
#[derive(Debug, Clone, PartialEq)]
pub struct Versioned<T> {
    /// Document id (`_id`).
    pub id: String,
    /// Starts at 1 and increases by one on every update.
    pub version: u64,
    /// Application data.
    pub data: T,
}

/// A page request. `limit` defaults to the store's `default_page_size` and is
/// capped by `max_page_size`; `cursor` is the previous page's `next`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageRequest {
    /// Items per page.
    pub limit: Option<u32>,
    /// Opaque continuation token.
    pub cursor: Option<String>,
}

/// One page of results, ordered by id.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    /// Documents in id order.
    pub items: Vec<Versioned<T>>,
    /// Token for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// Typed access to one collection. Documents are stored as
/// `{ _id, version, data }`.
pub struct Repository<T> {
    store: MongoStore,
    collection: Collection<Document>,
    name: String,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Repository<T> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            collection: self.collection.clone(),
            name: self.name.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> fmt::Debug for Repository<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("collection", &self.name)
            .finish_non_exhaustive()
    }
}

impl<T> Repository<T>
where
    T: Serialize + DeserializeOwned + Send + Sync,
{
    /// The collection name.
    pub fn collection(&self) -> &str {
        &self.name
    }

    /// Fetch a document. Retried on transient failures.
    pub async fn get(&self, id: &str) -> Result<Option<Versioned<T>>, Error> {
        validate_id(id)?;
        let filter = doc! { "_id": id };
        self.store
            .run("find_one", &self.name, true, || async {
                let found = self
                    .collection
                    .find_one(filter.clone())
                    .await
                    .map_err(|error| classify(&error))?;
                found.map(decode).transpose()
            })
            .await
    }

    /// Insert a new document with version 1. Fails with [`Error::Conflict`]
    /// when the id exists. Not retried by Fox.
    pub async fn insert(&self, id: &str, data: &T) -> Result<Versioned<T>, Error>
    where
        T: Clone,
    {
        validate_id(id)?;
        let document = self.encode(id, 1, data)?;
        self.store
            .run("insert", &self.name, false, || async {
                self.collection
                    .insert_one(document.clone())
                    .await
                    .map_err(|error| classify(&error))
            })
            .await?;
        Ok(Versioned {
            id: id.to_owned(),
            version: 1,
            data: data.clone(),
        })
    }

    /// Replace a document if its stored version equals `expected_version`.
    /// Fails with [`Error::NotFound`] when the id is missing and
    /// [`Error::Conflict`] when the version changed. Not retried.
    pub async fn update(
        &self,
        id: &str,
        expected_version: u64,
        data: &T,
    ) -> Result<Versioned<T>, Error>
    where
        T: Clone,
    {
        validate_id(id)?;
        let next = expected_version
            .checked_add(1)
            .ok_or_else(|| invalid("version overflow"))?;
        let document = self.encode(id, next, data)?;
        let filter = doc! { "_id": id, VERSION_FIELD: version_bson(expected_version)? };
        let matched = self
            .store
            .run("replace", &self.name, false, || async {
                self.collection
                    .replace_one(filter.clone(), document.clone())
                    .with_options(ReplaceOptions::builder().upsert(false).build())
                    .await
                    .map(|result| result.matched_count)
                    .map_err(|error| classify(&error))
            })
            .await?;
        if matched == 1 {
            return Ok(Versioned {
                id: id.to_owned(),
                version: next,
                data: data.clone(),
            });
        }
        match self.get(id).await? {
            Some(_) => Err(Error::Conflict),
            None => Err(Error::NotFound),
        }
    }

    /// Delete a document. With `expected_version` the delete is conditional
    /// (not retried, [`Error::Conflict`] on mismatch); without it, it is
    /// idempotent and retried. Returns whether a document was removed.
    pub async fn delete(&self, id: &str, expected_version: Option<u64>) -> Result<bool, Error> {
        validate_id(id)?;
        let mut filter = doc! { "_id": id };
        if let Some(version) = expected_version {
            filter.insert(VERSION_FIELD, version_bson(version)?);
        }
        let deleted = self
            .store
            .run("delete", &self.name, expected_version.is_none(), || async {
                self.collection
                    .delete_one(filter.clone())
                    .await
                    .map(|result| result.deleted_count == 1)
                    .map_err(|error| classify(&error))
            })
            .await?;
        if !deleted && expected_version.is_some() && self.get(id).await?.is_some() {
            return Err(Error::Conflict);
        }
        Ok(deleted)
    }

    /// List documents in id order, a bounded page at a time.
    pub async fn list(&self, page: PageRequest) -> Result<Page<T>, Error> {
        self.find(Document::new(), page).await
    }

    /// List documents matching `filter`, in id order. Address data fields as
    /// `data.<field>`. The filter must not mention `_id`, which pagination owns.
    pub async fn find(&self, filter: Document, page: PageRequest) -> Result<Page<T>, Error> {
        if filter.contains_key("_id") {
            return Err(invalid(
                "filters must not constrain _id; it is used for pagination",
            ));
        }
        let limit = self.page_limit(page.limit)?;
        let mut filter = filter;
        if let Some(cursor) = &page.cursor {
            validate_id(cursor)?;
            filter.insert("_id", doc! { "$gt": cursor.as_str() });
        }
        let options = FindOptions::builder()
            .sort(doc! { "_id": 1 })
            .limit(i64::from(limit) + 1)
            .build();
        let mut documents: Vec<Document> = self
            .store
            .run("find", &self.name, true, || async {
                self.collection
                    .find(filter.clone())
                    .with_options(options.clone())
                    .await
                    .map_err(|error| classify(&error))?
                    .try_collect()
                    .await
                    .map_err(|error| classify(&error))
            })
            .await?;
        let more = documents.len() > limit as usize;
        documents.truncate(limit as usize);
        let items = documents
            .into_iter()
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if more {
            items.last().map(|item| item.id.clone())
        } else {
            None
        };
        Ok(Page { items, next })
    }

    fn page_limit(&self, requested: Option<u32>) -> Result<u32, Error> {
        let config = &self.store.inner.config;
        page_limit(requested, config.default_page_size, config.max_page_size)
    }

    fn encode(&self, id: &str, version: u64, data: &T) -> Result<Document, Error> {
        let data = bson::serialize_to_bson(data)
            .map_err(|_| Error::Serialization(ENCODE_FAILED.into()))?;
        let document = doc! { "_id": id, VERSION_FIELD: version_bson(version)?, DATA_FIELD: data };
        let size = document
            .to_vec()
            .map_err(|_| Error::Serialization(ENCODE_FAILED.into()))?
            .len();
        if size > self.store.inner.config.max_document_bytes {
            return Err(invalid("document exceeds max_document_bytes"));
        }
        Ok(document)
    }
}

/// Resolve a requested page size against the configured default and maximum.
pub fn page_limit(requested: Option<u32>, default: u32, max: u32) -> Result<u32, Error> {
    match requested {
        None => Ok(default),
        Some(0) => Err(invalid("page limit must be at least 1")),
        Some(limit) if limit > max => Err(invalid(format!("page limit must be at most {max}"))),
        Some(limit) => Ok(limit),
    }
}

fn version_bson(version: u64) -> Result<Bson, Error> {
    i64::try_from(version)
        .map(Bson::Int64)
        .map_err(|_| invalid("version out of range"))
}

fn decode<T: DeserializeOwned>(mut document: Document) -> Result<Versioned<T>, Error> {
    let id = match document.remove("_id") {
        Some(Bson::String(id)) => id,
        _ => return Err(Error::Serialization("document _id is not a string".into())),
    };
    let version = match document.get(VERSION_FIELD) {
        Some(Bson::Int64(version)) if *version > 0 => *version as u64,
        Some(Bson::Int32(version)) if *version > 0 => *version as u64,
        _ => {
            return Err(Error::Serialization(
                "document version is missing or invalid".into(),
            ));
        }
    };
    let data = document
        .remove(DATA_FIELD)
        .ok_or_else(|| Error::Serialization("document data is missing".into()))?;
    // serde messages quote the offending stored value; never surface them.
    let data = bson::deserialize_from_bson(data)
        .map_err(|_| Error::Serialization(DECODE_FAILED.into()))?;
    Ok(Versioned { id, version, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MongoConfig {
        MongoConfig::new(
            ConnectionString::new("mongodb://user:s3cret@localhost:27017"),
            "app",
        )
    }

    #[test]
    fn defaults_validate_and_secrets_are_redacted() {
        let config = config();
        config.validate().unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn invalid_configuration_is_rejected() {
        type Mutation = Box<dyn Fn(&mut MongoConfig)>;
        let cases: Vec<Mutation> = vec![
            Box::new(|c| c.uri = ConnectionString::new("postgres://x")),
            Box::new(|c| c.database = "a.b".into()),
            Box::new(|c| c.database = String::new()),
            Box::new(|c| c.max_pool_size = 0),
            Box::new(|c| c.min_pool_size = 11),
            Box::new(|c| c.operation_timeout = Duration::ZERO),
            Box::new(|c| c.connect_timeout = Duration::from_secs(301)),
            Box::new(|c| c.max_page_size = MAX_PAGE_SIZE + 1),
            Box::new(|c| c.default_page_size = 0),
            Box::new(|c| {
                c.max_page_size = 10;
                c.default_page_size = 11;
            }),
            Box::new(|c| c.max_document_bytes = MAX_DOCUMENT_BYTES + 1),
            Box::new(|c| c.health_name = "Mongo".into()),
            Box::new(|c| {
                c.retry = Some(RetryConfig {
                    max_attempts: 0,
                    ..RetryConfig::default()
                })
            }),
        ];
        for (index, mutate) in cases.iter().enumerate() {
            let mut config = config();
            mutate(&mut config);
            assert!(
                matches!(config.validate(), Err(Error::Invalid(_))),
                "case {index} should be rejected"
            );
        }
    }

    #[test]
    fn collection_and_id_bounds() {
        assert!(validate_collection("posts").is_ok());
        for bad in ["", "a$b", "system.users", &"x".repeat(121)] {
            assert!(validate_collection(bad).is_err(), "{bad}");
        }
        assert!(validate_id("a").is_ok());
        assert!(validate_id("").is_err());
        assert!(validate_id(&"x".repeat(MAX_ID_BYTES + 1)).is_err());
    }

    #[test]
    fn page_limits_are_bounded() {
        assert_eq!(page_limit(None, 100, 1000).unwrap(), 100);
        assert_eq!(page_limit(Some(5), 100, 1000).unwrap(), 5);
        assert!(page_limit(Some(0), 100, 1000).is_err());
        assert!(page_limit(Some(1001), 100, 1000).is_err());
    }

    #[test]
    fn resilience_errors_map_to_typed_errors() {
        assert_eq!(
            Error::from(ResilienceError::<Error>::Timeout),
            Error::Timeout
        );
        assert_eq!(
            Error::from(ResilienceError::<Error>::CircuitOpen),
            Error::Unavailable
        );
        assert_eq!(
            Error::from(ResilienceError::<Error>::BulkheadFull),
            Error::Unavailable
        );
        assert_eq!(
            Error::from(ResilienceError::Inner(Error::Conflict)),
            Error::Conflict
        );
        assert_eq!(
            Error::from(ResilienceError::RetriesExhausted {
                attempts: 3,
                last: Box::new(ResilienceError::Inner(Error::Throttled)),
            }),
            Error::Throttled
        );
        assert!(Error::Throttled.is_transient());
        assert!(!Error::Conflict.is_transient());
    }

    #[test]
    fn driver_errors_are_classified() {
        let io = mongodb::error::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused by 10.0.0.1",
        ));
        assert_eq!(classify(&io), Error::Unavailable);
        let shutdown = mongodb::error::Error::from(ErrorKind::Shutdown);
        assert_eq!(classify(&shutdown), Error::Unavailable);
    }

    #[test]
    fn documents_round_trip() {
        let document = doc! { "_id": "a", VERSION_FIELD: 3_i64, DATA_FIELD: { "n": 1 } };
        let decoded: Versioned<std::collections::BTreeMap<String, i32>> = decode(document).unwrap();
        assert_eq!(decoded.id, "a");
        assert_eq!(decoded.version, 3);
        assert_eq!(decoded.data["n"], 1);
        assert!(matches!(
            decode::<i32>(doc! { "_id": 1, VERSION_FIELD: 1_i64, DATA_FIELD: 1 }),
            Err(Error::Serialization(_))
        ));
    }

    #[test]
    fn conversion_errors_never_quote_stored_values() {
        #[derive(Debug, serde::Deserialize)]
        struct Account {
            #[allow(dead_code)]
            email: i32,
        }
        let document = doc! {
            "_id": "a",
            VERSION_FIELD: 1_i64,
            DATA_FIELD: { "email": "alice@example.com" },
        };
        let error = decode::<Account>(document).unwrap_err();
        assert_eq!(error, Error::Serialization(DECODE_FAILED.into()));
        assert!(!error.to_string().contains("alice"), "{error}");
        assert!(!format!("{error:?}").contains("alice"), "{error:?}");
    }

    #[tokio::test]
    async fn close_shuts_down_every_clone() {
        let mut config = MongoConfig::new(ConnectionString::new("mongodb://127.0.0.1:1"), "app");
        config.server_selection_timeout = Duration::from_millis(200);
        let store = MongoStore::connect(config).await.unwrap();
        let repository = store.repository::<i32>("posts").unwrap();
        let health = store.health_check();
        let other = store.clone();
        tokio::time::timeout(Duration::from_secs(10), other.close())
            .await
            .expect("close must not wait for clones to be dropped");
        assert!(store.is_closed());
        assert_eq!(repository.get("a").await, Err(Error::Unavailable));
        assert!(health.check().await.is_err());
        // Closing again is a no-op.
        store.close().await;
    }
}
