#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use aws_sdk_dynamodb::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, retry::RetryConfig as SdkRetryConfig,
        timeout::TimeoutConfig,
    },
    error::{ProvideErrorMetadata, SdkError},
    types::{AttributeValue, ReturnValue, ReturnValuesOnConditionCheckFailure},
};
use fox_framework::{
    health::{CheckError, CheckFuture, DEFAULT_CHECK_TIMEOUT, HealthCheck},
    resilience::{Failure, PolicyConfigError, Resilience, ResilienceError, Retry, RetryConfig},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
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

pub use aws_sdk_dynamodb;

/// `db.system` value attached to every span.
pub const DB_SYSTEM: &str = "dynamodb";
/// Largest page a [`Repository`] returns, whatever the configuration.
pub const MAX_PAGE_SIZE: u32 = 1_000;
/// Largest accepted id, in bytes (DynamoDB's partition-key limit).
pub const MAX_ID_BYTES: usize = 2_048;
/// Largest item accepted, in bytes (DynamoDB's own limit).
pub const MAX_ITEM_BYTES: usize = 400 * 1024;
/// Attribute holding the optimistic-concurrency version.
pub const VERSION_ATTRIBUTE: &str = "version";
/// Attribute holding the application data, stored as a map.
pub const DATA_ATTRIBUTE: &str = "data";
const MAX_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------
// Errors

/// Why a repository operation failed. Messages never contain item data,
/// credentials or request ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The item does not exist.
    NotFound,
    /// The item already exists, or its version did not match.
    Conflict,
    /// DynamoDB throttled the request (throughput or request limits), or it
    /// conflicted with a concurrent transaction.
    Throttled,
    /// The operation exceeded its deadline.
    Timeout,
    /// DynamoDB could not be reached, or a resilience policy rejected the call.
    Unavailable,
    /// The configuration or an argument is out of range, or DynamoDB rejected
    /// the request as invalid.
    Invalid(String),
    /// A value could not be converted to or from DynamoDB attributes.
    Serialization(String),
    /// Any other SDK or service error, named by its error code.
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
            Self::NotFound => f.write_str("item not found"),
            Self::Conflict => f.write_str("item exists or its version changed"),
            Self::Throttled => f.write_str("dynamodb throttled the request"),
            Self::Timeout => f.write_str("dynamodb operation timed out"),
            Self::Unavailable => f.write_str("dynamodb is unavailable"),
            Self::Invalid(message) => write!(f, "invalid dynamodb request: {message}"),
            Self::Serialization(message) => write!(f, "attribute conversion failed: {message}"),
            Self::Other(code) => write!(f, "dynamodb error: {code}"),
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

/// Error code DynamoDB returns when a condition expression fails.
const CONDITION_FAILED: &str = "ConditionalCheckFailedException";
/// Fixed messages for conversion failures: serde errors quote the offending
/// value, which may be personal data, so they are never surfaced.
const ENCODE_FAILED: &str = "data could not be converted to attributes";
const DECODE_FAILED: &str = "stored data does not match the requested type";

/// Map a DynamoDB error code (as returned by the service) to [`Error`].
pub fn classify_code(code: Option<&str>) -> Error {
    match code {
        Some(CONDITION_FAILED) => Error::Conflict,
        // Contention with a concurrent transaction: the item may well exist
        // and the condition may hold, so it is transient, not a conflict.
        Some(
            "TransactionConflictException"
            | "ProvisionedThroughputExceededException"
            | "ThrottlingException"
            | "RequestLimitExceeded"
            | "Throttling",
        ) => Error::Throttled,
        Some("InternalServerError" | "ServiceUnavailable" | "InternalFailure") => {
            Error::Unavailable
        }
        Some("ValidationException" | "SerializationException") => {
            Error::Invalid("request rejected by dynamodb".into())
        }
        Some("ResourceNotFoundException") => Error::Other("table not found".into()),
        Some(
            "UnrecognizedClientException"
            | "AccessDeniedException"
            | "InvalidSignatureException"
            | "ExpiredTokenException",
        ) => Error::Other("access denied".into()),
        Some(other) if other.len() <= 64 && other.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Error::Other(other.to_owned())
        }
        _ => Error::Other("unknown".into()),
    }
}

/// Map an SDK error to [`Error`].
pub fn classify<E, R>(error: &SdkError<E, R>) -> Error
where
    E: ProvideErrorMetadata,
{
    match error {
        SdkError::TimeoutError(_) => Error::Timeout,
        SdkError::DispatchFailure(failure) if failure.is_timeout() => Error::Timeout,
        SdkError::DispatchFailure(failure) if failure.is_user() => {
            Error::Invalid("request could not be built".into())
        }
        SdkError::DispatchFailure(_) | SdkError::ResponseError(_) => Error::Unavailable,
        SdkError::ConstructionFailure(_) => Error::Invalid("request could not be built".into()),
        SdkError::ServiceError(context) => classify_code(context.err().code()),
        _ => Error::Other("unknown".into()),
    }
}

// ---------------------------------------------------------------------------
// Configuration

/// Static AWS credentials. Secrets are redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct StaticCredentials {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// Optional session token for temporary credentials.
    pub session_token: Option<String>,
}

impl fmt::Debug for StaticCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Explicit configuration for [`DynamoStore`]. Nothing is read from the
/// environment unless [`DynamoStore::from_default_chain`] is used.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamoConfig {
    /// AWS region, e.g. `eu-west-1`.
    pub region: String,
    /// Custom endpoint such as DynamoDB Local (`http://localhost:8000`).
    pub endpoint: Option<String>,
    /// Credentials; required by [`DynamoStore::new`].
    pub credentials: Option<StaticCredentials>,
    /// Name of the tables' string partition key; defaults to `id`.
    pub key_attribute: String,
    /// Use strongly consistent reads (default `true`).
    pub consistent_reads: bool,
    /// Deadline for opening a connection; `(0, 300s]`.
    pub connect_timeout: Duration,
    /// Deadline for each operation attempt; `(0, 300s]`.
    pub operation_timeout: Duration,
    /// Retry policy for idempotent operations (reads, unconditional deletes
    /// and scans). `None` disables retries. The SDK's own retries are off.
    pub retry: Option<RetryConfig>,
    /// Default page size; `1..=max_page_size`.
    pub default_page_size: u32,
    /// Maximum page size; `1..=1000`.
    pub max_page_size: u32,
    /// Largest item accepted on writes; `1..=400 KiB`.
    pub max_item_bytes: usize,
    /// Health check name and deadline.
    pub health_name: String,
    /// See [`DynamoConfig::health_name`].
    pub health_timeout: Duration,
}

impl DynamoConfig {
    /// Defaults for everything except region and credentials.
    pub fn new(region: impl Into<String>, credentials: Option<StaticCredentials>) -> Self {
        Self {
            region: region.into(),
            endpoint: None,
            credentials,
            key_attribute: "id".into(),
            consistent_reads: true,
            connect_timeout: Duration::from_secs(3),
            operation_timeout: Duration::from_secs(5),
            retry: Some(RetryConfig::default()),
            default_page_size: 100,
            max_page_size: MAX_PAGE_SIZE,
            max_item_bytes: MAX_ITEM_BYTES,
            health_name: "dynamodb".into(),
            health_timeout: DEFAULT_CHECK_TIMEOUT,
        }
    }

    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), Error> {
        let region_ok = !self.region.is_empty()
            && self.region.len() <= 32
            && self
                .region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !region_ok {
            return Err(invalid("region must be 1 to 32 bytes of [a-z0-9-]"));
        }
        if let Some(endpoint) = &self.endpoint
            && (!(endpoint.starts_with("https://") || endpoint.starts_with("http://"))
                || endpoint.len() > 2_048)
        {
            return Err(invalid("endpoint must be an http(s) URL"));
        }
        if let Some(credentials) = &self.credentials
            && (credentials.access_key_id.is_empty() || credentials.secret_access_key.is_empty())
        {
            return Err(invalid("credentials must not be empty"));
        }
        if self.key_attribute.is_empty()
            || self.key_attribute.len() > 255
            || [VERSION_ATTRIBUTE, DATA_ATTRIBUTE].contains(&self.key_attribute.as_str())
        {
            return Err(invalid(
                "key_attribute must be 1 to 255 bytes and not version or data",
            ));
        }
        for (name, value) in [
            ("connect_timeout", self.connect_timeout),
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
        if self.max_item_bytes == 0 || self.max_item_bytes > MAX_ITEM_BYTES {
            return Err(invalid("max_item_bytes must be between 1 and 400 KiB"));
        }
        validate_health_name(&self.health_name)?;
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

/// Table names: 3 to 255 bytes of `[A-Za-z0-9_.-]`.
pub fn validate_table(name: &str) -> Result<(), Error> {
    let valid = (3..=255).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if valid {
        Ok(())
    } else {
        Err(invalid("table must be 3 to 255 bytes of [A-Za-z0-9_.-]"))
    }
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
        Err(invalid("health name must be 1 to 64 bytes of [a-z0-9-_.]"))
    }
}

fn validate_id(id: &str) -> Result<(), Error> {
    if id.is_empty() || id.len() > MAX_ID_BYTES {
        return Err(invalid("id must be 1 to 2048 bytes"));
    }
    Ok(())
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

// ---------------------------------------------------------------------------
// Store

/// A DynamoDB client with Fox policies.
#[derive(Clone)]
pub struct DynamoStore {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client,
    config: DynamoConfig,
    policy: Resilience,
    closed: AtomicBool,
}

impl fmt::Debug for DynamoStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamoStore")
            .field("region", &self.inner.config.region)
            .finish_non_exhaustive()
    }
}

impl DynamoStore {
    /// Build a client from explicit configuration. `config.credentials` is
    /// required; nothing is read from the environment, profiles or instance
    /// metadata.
    pub fn new(config: DynamoConfig) -> Result<Self, Error> {
        config.validate()?;
        let credentials = config.credentials.as_ref().ok_or_else(|| {
            invalid("credentials are required (or use from_default_chain with the default-chain feature)")
        })?;
        let builder = aws_sdk_dynamodb::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(config.region.clone()))
            .credentials_provider(Credentials::new(
                credentials.access_key_id.clone(),
                credentials.secret_access_key.clone(),
                credentials.session_token.clone(),
                None,
                "fox-dynamodb",
            ));
        Self::finish(builder, config)
    }

    /// Build a client whose credentials come from the AWS default provider
    /// chain (environment variables, shared profiles, SSO, container or
    /// instance metadata). `config.region` still applies, and explicit
    /// `config.credentials` take precedence. Opt-in: requires the
    /// `default-chain` feature.
    #[cfg(feature = "default-chain")]
    pub async fn from_default_chain(config: DynamoConfig) -> Result<Self, Error> {
        config.validate()?;
        if config.credentials.is_some() {
            return Self::new(config);
        }
        let shared = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(Region::new(config.region.clone()))
            .load()
            .await;
        Self::finish(aws_sdk_dynamodb::config::Builder::from(&shared), config)
    }

    fn finish(
        builder: aws_sdk_dynamodb::config::Builder,
        config: DynamoConfig,
    ) -> Result<Self, Error> {
        let mut builder = builder
            .retry_config(SdkRetryConfig::disabled())
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(config.connect_timeout)
                    .operation_attempt_timeout(config.operation_timeout)
                    .build(),
            );
        if let Some(endpoint) = &config.endpoint {
            builder = builder.endpoint_url(endpoint);
        }
        let client = Client::from_conf(builder.build());
        let mut policy = Resilience::new("dynamodb").timeout(config.operation_timeout)?;
        if let Some(retry) = &config.retry {
            policy = policy.retry(Retry::new(retry.clone())?);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                config,
                policy,
                closed: AtomicBool::new(false),
            }),
        })
    }

    /// The validated configuration.
    pub fn config(&self) -> &DynamoConfig {
        &self.inner.config
    }

    /// The SDK client, for operations this crate does not wrap (table
    /// management, transactions). Calls made through it bypass Fox policies.
    pub fn client(&self) -> &Client {
        &self.inner.client
    }

    /// A typed repository over `table`, whose partition key is the configured
    /// string `key_attribute` with no sort key.
    pub fn repository<T>(&self, table: &str) -> Result<Repository<T>, Error>
    where
        T: Serialize + DeserializeOwned + Send + Sync,
    {
        validate_table(table)?;
        Ok(Repository {
            store: self.clone(),
            table: table.to_owned(),
            marker: PhantomData,
        })
    }

    /// Close the store for every clone, repository and health check: new
    /// operations fail with [`Error::Unavailable`] at once and health checks
    /// fail. Calls already in flight finish normally. The SDK keeps no
    /// background tasks, so connections are released when the last clone is
    /// dropped.
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
    }

    /// Whether [`DynamoStore::close`] has been called on any clone.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    async fn run<R, F, Fut>(
        &self,
        operation: &'static str,
        table: &str,
        idempotent: bool,
        call: F,
    ) -> Result<R, Error>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<R, Error>>,
    {
        let span = tracing::info_span!(
            "db.operation",
            otel.name = format!("{operation} {table}"),
            otel.kind = "client",
            db.system = DB_SYSTEM,
            db.collection.name = table,
            db.operation.name = operation,
            cloud.region = %self.inner.config.region,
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

// ---------------------------------------------------------------------------
// Repository

/// A stored item with its id and optimistic-concurrency version.
#[derive(Debug, Clone, PartialEq)]
pub struct Versioned<T> {
    /// Partition key value.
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
    /// Items evaluated per page.
    pub limit: Option<u32>,
    /// Opaque continuation token.
    pub cursor: Option<String>,
}

/// One page of a scan. DynamoDB scans are unordered, and a page may be empty
/// while `next` is still set.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    /// Items in scan order.
    pub items: Vec<Versioned<T>>,
    /// Token for the next page; `None` when the scan is complete.
    pub next: Option<String>,
}

type Item = HashMap<String, AttributeValue>;

/// Typed access to one table. Items are stored as
/// `{ <key_attribute>: S, version: N, data: M }`.
pub struct Repository<T> {
    store: DynamoStore,
    table: String,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Repository<T> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            table: self.table.clone(),
            marker: PhantomData,
        }
    }
}

impl<T> fmt::Debug for Repository<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

impl<T> Repository<T>
where
    T: Serialize + DeserializeOwned + Send + Sync,
{
    /// The table name.
    pub fn table(&self) -> &str {
        &self.table
    }

    /// A readiness check that runs `DescribeTable` on this table and requires
    /// it to be `ACTIVE`. Named after the store's `health_name`; use
    /// [`DynamoHealth::named`] when registering several tables.
    pub fn health_check(&self) -> DynamoHealth {
        DynamoHealth {
            store: self.store.clone(),
            table: self.table.clone(),
            name: self.store.inner.config.health_name.clone(),
            required: true,
        }
    }

    fn key_attribute(&self) -> &str {
        &self.store.inner.config.key_attribute
    }

    fn key(&self, id: &str) -> Item {
        HashMap::from([(
            self.key_attribute().to_owned(),
            AttributeValue::S(id.to_owned()),
        )])
    }

    /// Fetch an item. Retried on transient failures.
    pub async fn get(&self, id: &str) -> Result<Option<Versioned<T>>, Error> {
        validate_id(id)?;
        let consistent = self.store.inner.config.consistent_reads;
        self.store
            .run("GetItem", &self.table, true, || async {
                let output = self
                    .store
                    .inner
                    .client
                    .get_item()
                    .table_name(&self.table)
                    .set_key(Some(self.key(id)))
                    .consistent_read(consistent)
                    .send()
                    .await
                    .map_err(|error| classify(&error))?;
                output.item.map(|item| self.decode(item)).transpose()
            })
            .await
    }

    /// Insert a new item with version 1. Fails with [`Error::Conflict`] when
    /// the id exists. Not retried.
    pub async fn insert(&self, id: &str, data: &T) -> Result<Versioned<T>, Error>
    where
        T: Clone,
    {
        validate_id(id)?;
        let item = self.encode(id, 1, data)?;
        self.store
            .run("PutItem", &self.table, false, || async {
                self.store
                    .inner
                    .client
                    .put_item()
                    .table_name(&self.table)
                    .set_item(Some(item.clone()))
                    .condition_expression("attribute_not_exists(#k)")
                    .expression_attribute_names("#k", self.key_attribute())
                    .send()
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

    /// Replace an item if its stored version equals `expected_version`. Fails
    /// with [`Error::NotFound`] when the id is missing and [`Error::Conflict`]
    /// when the version changed. Not retried.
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
        let item = self.encode(id, next, data)?;
        let result = self
            .store
            .run("PutItem", &self.table, false, || async {
                let outcome = self
                    .store
                    .inner
                    .client
                    .put_item()
                    .table_name(&self.table)
                    .set_item(Some(item.clone()))
                    .condition_expression("attribute_exists(#k) AND #v = :expected")
                    .expression_attribute_names("#k", self.key_attribute())
                    .expression_attribute_names("#v", VERSION_ATTRIBUTE)
                    .expression_attribute_values(
                        ":expected",
                        AttributeValue::N(expected_version.to_string()),
                    )
                    .return_values_on_condition_check_failure(
                        ReturnValuesOnConditionCheckFailure::AllOld,
                    )
                    .send()
                    .await;
                match outcome {
                    Ok(_) => Ok(Ok(())),
                    Err(error) if is_condition_failure(&error) => {
                        Ok(Err(condition_failure(&error)))
                    }
                    Err(error) => Err(classify(&error)),
                }
            })
            .await?;
        result.map(|()| Versioned {
            id: id.to_owned(),
            version: next,
            data: data.clone(),
        })
    }

    /// Delete an item. With `expected_version` the delete is conditional (not
    /// retried, [`Error::Conflict`] on mismatch); without it, it is idempotent
    /// and retried. Returns whether an item was removed.
    pub async fn delete(&self, id: &str, expected_version: Option<u64>) -> Result<bool, Error> {
        validate_id(id)?;
        let result = self
            .store
            .run(
                "DeleteItem",
                &self.table,
                expected_version.is_none(),
                || async {
                    let mut request = self
                        .store
                        .inner
                        .client
                        .delete_item()
                        .table_name(&self.table)
                        .set_key(Some(self.key(id)))
                        .return_values(ReturnValue::AllOld);
                    if let Some(version) = expected_version {
                        request = request
                            .condition_expression("attribute_exists(#k) AND #v = :expected")
                            .expression_attribute_names("#k", self.key_attribute())
                            .expression_attribute_names("#v", VERSION_ATTRIBUTE)
                            .expression_attribute_values(
                                ":expected",
                                AttributeValue::N(version.to_string()),
                            )
                            .return_values_on_condition_check_failure(
                                ReturnValuesOnConditionCheckFailure::AllOld,
                            );
                    }
                    match request.send().await {
                        Ok(output) => Ok(Ok(output.attributes.is_some_and(|old| !old.is_empty()))),
                        Err(error) if is_condition_failure(&error) => {
                            Ok(Err(condition_failure(&error)))
                        }
                        Err(error) => Err(classify(&error)),
                    }
                },
            )
            .await?;
        match result {
            Err(Error::NotFound) => Ok(false),
            other => other,
        }
    }

    /// Scan the table a bounded page at a time. Order is unspecified.
    pub async fn scan(&self, page: PageRequest) -> Result<Page<T>, Error> {
        let config = &self.store.inner.config;
        let limit = page_limit(page.limit, config.default_page_size, config.max_page_size)?;
        let start = match &page.cursor {
            Some(cursor) => {
                validate_id(cursor)?;
                Some(self.key(cursor))
            }
            None => None,
        };
        let consistent = config.consistent_reads;
        let (items, last) = self
            .store
            .run("Scan", &self.table, true, || async {
                let output = self
                    .store
                    .inner
                    .client
                    .scan()
                    .table_name(&self.table)
                    .limit(limit as i32)
                    .consistent_read(consistent)
                    .set_exclusive_start_key(start.clone())
                    .send()
                    .await
                    .map_err(|error| classify(&error))?;
                Ok((output.items.unwrap_or_default(), output.last_evaluated_key))
            })
            .await?;
        let items = items
            .into_iter()
            .map(|item| self.decode(item))
            .collect::<Result<Vec<_>, _>>()?;
        let next = match last {
            Some(mut key) => match key.remove(self.key_attribute()) {
                Some(AttributeValue::S(id)) => Some(id),
                _ => {
                    return Err(Error::Serialization(
                        "unexpected scan continuation key".into(),
                    ));
                }
            },
            None => None,
        };
        Ok(Page { items, next })
    }

    fn encode(&self, id: &str, version: u64, data: &T) -> Result<Item, Error> {
        let data: AttributeValue = serde_dynamo::to_attribute_value(data)
            .map_err(|_| Error::Serialization(ENCODE_FAILED.into()))?;
        let mut item = self.key(id);
        item.insert(
            VERSION_ATTRIBUTE.into(),
            AttributeValue::N(version.to_string()),
        );
        item.insert(DATA_ATTRIBUTE.into(), data);
        if item_size(&item) > self.store.inner.config.max_item_bytes {
            return Err(invalid("item exceeds max_item_bytes"));
        }
        Ok(item)
    }

    fn decode(&self, mut item: Item) -> Result<Versioned<T>, Error> {
        let id = match item.remove(self.key_attribute()) {
            Some(AttributeValue::S(id)) => id,
            _ => return Err(Error::Serialization("item key is not a string".into())),
        };
        let version = match item.get(VERSION_ATTRIBUTE) {
            Some(AttributeValue::N(number)) => number
                .parse::<u64>()
                .ok()
                .filter(|version| *version > 0)
                .ok_or_else(|| Error::Serialization("item version is invalid".into()))?,
            _ => return Err(Error::Serialization("item version is missing".into())),
        };
        let data = item
            .remove(DATA_ATTRIBUTE)
            .ok_or_else(|| Error::Serialization("item data is missing".into()))?;
        decode_data(data).map(|data| Versioned { id, version, data })
    }
}

/// Convert a stored `data` attribute. serde messages quote the offending
/// value, so a fixed message is returned instead.
fn decode_data<T: DeserializeOwned>(data: AttributeValue) -> Result<T, Error> {
    serde_dynamo::from_attribute_value(data).map_err(|_| Error::Serialization(DECODE_FAILED.into()))
}

/// Whether `error` is a failed condition expression (and nothing else, such as
/// a transaction conflict).
fn is_condition_failure<E, R>(error: &SdkError<E, R>) -> bool
where
    E: ProvideErrorMetadata,
{
    matches!(error, SdkError::ServiceError(context) if context.err().code() == Some(CONDITION_FAILED))
}

/// A failed condition with the old item returned means a version conflict; with
/// no old item the target did not exist.
fn condition_failure<E, R>(error: &SdkError<E, R>) -> Error
where
    E: ProvideErrorMetadata + ConditionItem,
{
    match error {
        SdkError::ServiceError(context) if context.err().has_item() => Error::Conflict,
        _ => Error::NotFound,
    }
}

/// Access to the item DynamoDB returns with `ConditionalCheckFailedException`.
pub trait ConditionItem {
    /// Whether the failed condition returned the existing item.
    fn has_item(&self) -> bool;
}

impl ConditionItem for aws_sdk_dynamodb::operation::put_item::PutItemError {
    fn has_item(&self) -> bool {
        match self {
            Self::ConditionalCheckFailedException(failure) => {
                failure.item.as_ref().is_some_and(|item| !item.is_empty())
            }
            _ => false,
        }
    }
}

impl ConditionItem for aws_sdk_dynamodb::operation::delete_item::DeleteItemError {
    fn has_item(&self) -> bool {
        match self {
            Self::ConditionalCheckFailedException(failure) => {
                failure.item.as_ref().is_some_and(|item| !item.is_empty())
            }
            _ => false,
        }
    }
}

/// Approximate stored size of an item using DynamoDB's sizing rules: names
/// and string/binary values by length, numbers by digit count, and a small
/// overhead per map or list.
pub fn item_size(item: &Item) -> usize {
    item.iter()
        .map(|(name, value)| name.len() + value_size(value))
        .sum()
}

fn value_size(value: &AttributeValue) -> usize {
    match value {
        AttributeValue::S(text) => text.len(),
        AttributeValue::N(number) => number.len().div_ceil(2) + 1,
        AttributeValue::B(blob) => blob.as_ref().len(),
        AttributeValue::Bool(_) | AttributeValue::Null(_) => 1,
        AttributeValue::M(map) => {
            3 + map
                .iter()
                .map(|(k, v)| k.len() + value_size(v) + 1)
                .sum::<usize>()
        }
        AttributeValue::L(list) => 3 + list.iter().map(|v| value_size(v) + 1).sum::<usize>(),
        AttributeValue::Ss(items) => items.iter().map(String::len).sum(),
        AttributeValue::Ns(items) => items.iter().map(|n| n.len().div_ceil(2) + 1).sum(),
        AttributeValue::Bs(items) => items.iter().map(|b| b.as_ref().len()).sum(),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Health

/// Readiness check for one table; see [`Repository::health_check`].
pub struct DynamoHealth {
    store: DynamoStore,
    table: String,
    name: String,
    required: bool,
}

impl DynamoHealth {
    /// Report under `name` (1 to 64 bytes of `[a-z0-9-_.]`).
    pub fn named(mut self, name: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        validate_health_name(&name)?;
        self.name = name;
        Ok(self)
    }

    /// Only degrade readiness instead of failing it.
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

impl HealthCheck for DynamoHealth {
    fn name(&self) -> &str {
        &self.name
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
            let output = self
                .store
                .inner
                .client
                .describe_table()
                .table_name(&self.table)
                .send()
                .await
                .map_err(|error| Box::new(classify(&error)) as CheckError)?;
            let active = output
                .table
                .and_then(|table| table.table_status)
                .is_some_and(|status| status.as_str() == "ACTIVE");
            if active {
                Ok(())
            } else {
                Err(Box::new(Error::Unavailable) as CheckError)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> StaticCredentials {
        StaticCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "s3cret-key".into(),
            session_token: Some("t0ken".into()),
        }
    }

    fn config() -> DynamoConfig {
        DynamoConfig::new("eu-west-1", Some(credentials()))
    }

    #[test]
    fn defaults_validate_and_secrets_are_redacted() {
        let config = config();
        config.validate().unwrap();
        let debug = format!("{config:?}");
        assert!(
            !debug.contains("s3cret-key") && !debug.contains("t0ken"),
            "{debug}"
        );
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn invalid_configuration_is_rejected() {
        type Mutation = Box<dyn Fn(&mut DynamoConfig)>;
        let cases: Vec<Mutation> = vec![
            Box::new(|c| c.region = "EU West".into()),
            Box::new(|c| c.region = String::new()),
            Box::new(|c| c.endpoint = Some("localhost:8000".into())),
            Box::new(|c| {
                c.credentials = Some(StaticCredentials {
                    access_key_id: String::new(),
                    ..credentials()
                })
            }),
            Box::new(|c| c.key_attribute = "version".into()),
            Box::new(|c| c.key_attribute = String::new()),
            Box::new(|c| c.operation_timeout = Duration::ZERO),
            Box::new(|c| c.connect_timeout = Duration::from_secs(301)),
            Box::new(|c| c.max_page_size = 0),
            Box::new(|c| c.default_page_size = MAX_PAGE_SIZE + 1),
            Box::new(|c| c.max_item_bytes = MAX_ITEM_BYTES + 1),
            Box::new(|c| c.health_name = "Dynamo DB".into()),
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
    fn explicit_construction_requires_credentials() {
        let mut config = config();
        config.credentials = None;
        assert!(matches!(DynamoStore::new(config), Err(Error::Invalid(_))));
    }

    #[tokio::test]
    async fn stores_build_without_network() {
        let mut config = config();
        config.endpoint = Some("http://localhost:8000".into());
        let store = DynamoStore::new(config).unwrap();
        assert!(!format!("{store:?}").contains("s3cret"));
        assert!(store.repository::<i32>("ok_table").is_ok());
        assert!(matches!(
            store.repository::<i32>("x"),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            store.repository::<i32>("bad table"),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn service_codes_are_classified() {
        assert_eq!(
            classify_code(Some("ConditionalCheckFailedException")),
            Error::Conflict
        );
        assert_eq!(
            classify_code(Some("ProvisionedThroughputExceededException")),
            Error::Throttled
        );
        assert_eq!(classify_code(Some("ThrottlingException")), Error::Throttled);
        assert_eq!(
            classify_code(Some("InternalServerError")),
            Error::Unavailable
        );
        assert!(matches!(
            classify_code(Some("ValidationException")),
            Error::Invalid(_)
        ));
        assert_eq!(
            classify_code(Some("UnrecognizedClientException")),
            Error::Other("access denied".into())
        );
        assert_eq!(
            classify_code(Some("weird code <x>")),
            Error::Other("unknown".into())
        );
        assert_eq!(classify_code(None), Error::Other("unknown".into()));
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
            Error::from(ResilienceError::RetriesExhausted {
                attempts: 2,
                last: Box::new(ResilienceError::Inner(Error::Throttled)),
            }),
            Error::Throttled
        );
        assert!(Error::Unavailable.is_transient());
        assert!(!Error::NotFound.is_transient());
    }

    #[test]
    fn page_limits_are_bounded() {
        assert_eq!(page_limit(None, 25, 1000).unwrap(), 25);
        assert!(page_limit(Some(0), 25, 1000).is_err());
        assert!(page_limit(Some(1001), 25, 1000).is_err());
    }

    #[test]
    fn item_sizes_follow_dynamodb_rules() {
        let item = HashMap::from([
            ("id".to_owned(), AttributeValue::S("abc".into())),
            ("version".to_owned(), AttributeValue::N("12".into())),
            (
                "data".to_owned(),
                AttributeValue::M(HashMap::from([(
                    "t".to_owned(),
                    AttributeValue::Bool(true),
                )])),
            ),
        ]);
        // id: 2+3, version: 7+2, data: 4 + (3 + 1+1+1)
        assert_eq!(item_size(&item), 5 + 9 + 10);
    }

    fn service_error(
        error: aws_sdk_dynamodb::operation::put_item::PutItemError,
    ) -> SdkError<
        aws_sdk_dynamodb::operation::put_item::PutItemError,
        aws_sdk_dynamodb::config::http::HttpResponse,
    > {
        let response = aws_sdk_dynamodb::config::http::HttpResponse::new(
            400u16.try_into().unwrap(),
            aws_smithy_types::body::SdkBody::empty(),
        );
        SdkError::service_error(error, response)
    }

    #[test]
    fn transaction_conflicts_are_transient_not_condition_failures() {
        use aws_sdk_dynamodb::{
            error::ErrorMetadata,
            operation::put_item::PutItemError,
            types::error::{ConditionalCheckFailedException, TransactionConflictException},
        };
        assert_eq!(
            classify_code(Some("TransactionConflictException")),
            Error::Throttled
        );
        assert!(classify_code(Some("TransactionConflictException")).is_transient());

        let conflict = service_error(PutItemError::TransactionConflictException(
            TransactionConflictException::builder()
                .meta(
                    ErrorMetadata::builder()
                        .code("TransactionConflictException")
                        .build(),
                )
                .build(),
        ));
        assert!(!is_condition_failure(&conflict));
        assert_eq!(classify(&conflict), Error::Throttled);

        let stale = service_error(PutItemError::ConditionalCheckFailedException(
            ConditionalCheckFailedException::builder()
                .meta(ErrorMetadata::builder().code(CONDITION_FAILED).build())
                .item("id", AttributeValue::S("a".into()))
                .build(),
        ));
        assert!(is_condition_failure(&stale));
        assert_eq!(condition_failure(&stale), Error::Conflict);

        let missing = service_error(PutItemError::ConditionalCheckFailedException(
            ConditionalCheckFailedException::builder()
                .meta(ErrorMetadata::builder().code(CONDITION_FAILED).build())
                .build(),
        ));
        assert!(is_condition_failure(&missing));
        assert_eq!(condition_failure(&missing), Error::NotFound);
    }

    #[test]
    fn conversion_errors_never_quote_stored_values() {
        #[derive(Debug, serde::Deserialize)]
        struct Account {
            #[allow(dead_code)]
            email: i32,
        }
        let stored = AttributeValue::M(HashMap::from([(
            "email".to_owned(),
            AttributeValue::S("alice@example.com".into()),
        )]));
        let error = decode_data::<Account>(stored).unwrap_err();
        assert_eq!(error, Error::Serialization(DECODE_FAILED.into()));
        assert!(!error.to_string().contains("alice"), "{error}");
        assert!(!format!("{error:?}").contains("alice"), "{error:?}");
    }

    #[tokio::test]
    async fn close_applies_to_every_clone() {
        let mut config = config();
        config.endpoint = Some("http://127.0.0.1:1".into());
        let store = DynamoStore::new(config).unwrap();
        let repository = store.repository::<i32>("posts_table").unwrap();
        let health = repository.health_check();
        store.clone().close().await;
        assert!(store.is_closed());
        assert_eq!(repository.get("a").await, Err(Error::Unavailable));
        assert!(health.check().await.is_err());
    }
}
