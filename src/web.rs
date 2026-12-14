//! Opt-in HTTP controls: exact CORS policy, peer-IP quotas (process-local, or
//! shared through a [`QuotaStore`]) and immutable, explicitly published
//! in-memory assets.
//!
//! These controls do not provide authentication, CSRF protection, trusted-proxy
//! handling or filesystem confinement.

use crate::{
    App, Bytes, ConfigError, HttpError, Method, Next, Request, Response, RouteError, text,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use std::{
    collections::{BTreeMap, HashSet},
    error::Error,
    fmt,
    future::Future,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Exact CORS allowlists. No policy is installed unless used as middleware.
#[derive(Clone, Debug, Default)]
pub struct CorsConfig {
    /// Canonical HTTP(S) origins, without paths or trailing slashes.
    pub origins: Vec<String>,
    /// Allowed methods, for both actual requests and preflights.
    pub methods: Vec<Method>,
    /// Allowed preflight request header names (case-insensitive).
    pub headers: Vec<String>,
    /// Permit credentials only for the explicitly listed origins.
    pub credentials: bool,
}

/// A validated, clonable CORS policy. This is not authentication or CSRF protection.
#[derive(Clone, Debug)]
pub struct Cors {
    origins: Vec<HeaderValue>,
    methods: Vec<Method>,
    headers: HashSet<HeaderName>,
    allow_methods: HeaderValue,
    allow_headers: Option<HeaderValue>,
    credentials: bool,
}

impl Cors {
    /// Validate exact allowlists. Wildcards, opaque origins and noncanonical
    /// origins are rejected, even when credentials are disabled.
    pub fn new(config: CorsConfig) -> Result<Self, ConfigError> {
        if config.origins.is_empty() || config.methods.is_empty() {
            return Err(ConfigError("CORS origins and methods must not be empty"));
        }
        let mut origins = Vec::new();
        for origin in config.origins {
            let url = url::Url::parse(&origin)
                .map_err(|_| ConfigError("CORS requires canonical HTTP(S) origins"))?;
            if !matches!(url.scheme(), "http" | "https")
                || origin.contains('*')
                || !url.username().is_empty()
                || url.password().is_some()
                || url.origin().ascii_serialization() != origin
            {
                return Err(ConfigError("CORS requires canonical HTTP(S) origins"));
            }
            origins.push(
                HeaderValue::from_str(&origin)
                    .map_err(|_| ConfigError("invalid CORS origin header"))?,
            );
        }
        if config.methods.iter().any(|method| method.as_str() == "*") {
            return Err(ConfigError("CORS wildcard methods are not supported"));
        }
        let allow_methods = HeaderValue::from_str(
            &config
                .methods
                .iter()
                .map(Method::as_str)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .map_err(|_| ConfigError("invalid CORS method list"))?;
        let mut headers = HashSet::new();
        for name in config.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ConfigError("invalid CORS header name"))?;
            if name == "*" {
                return Err(ConfigError("CORS wildcard headers are not supported"));
            }
            headers.insert(name);
        }
        let mut names: Vec<_> = headers.iter().map(HeaderName::as_str).collect();
        names.sort_unstable();
        let allow_headers = if names.is_empty() {
            None
        } else {
            Some(
                HeaderValue::from_str(&names.join(", "))
                    .map_err(|_| ConfigError("invalid CORS header list"))?,
            )
        };
        Ok(Self {
            origins,
            methods: config.methods,
            headers,
            allow_methods,
            allow_headers,
            credentials: config.credentials,
        })
    }

    /// Execute in a standard async middleware closure. Permitted handler errors
    /// become responses so CORS headers survive; internal error details stay private.
    pub async fn run(&self, request: Request, next: Next) -> Result<Response, HttpError> {
        let preflight = request.method() == Method::OPTIONS
            && request
                .headers()
                .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
        let has_origin = request.headers().contains_key(header::ORIGIN);
        let origin = single_header(request.headers(), header::ORIGIN)
            .and_then(|value| self.origins.iter().find(|allowed| *allowed == value))
            .cloned();
        let allowed = !has_origin
            || (origin.is_some()
                && if preflight {
                    self.allows_preflight(request.headers())
                } else {
                    self.methods.contains(request.method())
                });
        let mut response = if !allowed {
            HttpError::forbidden("CORS request denied").into_response()
        } else if has_origin && preflight {
            let mut response = text("");
            *response.status_mut() = StatusCode::NO_CONTENT;
            response
        } else {
            next.run(request)
                .await
                .unwrap_or_else(HttpError::into_response)
        };
        merge_vary(response.headers_mut(), "Origin");
        if has_origin && preflight {
            merge_vary(response.headers_mut(), "Access-Control-Request-Method");
            merge_vary(response.headers_mut(), "Access-Control-Request-Headers");
        }
        if allowed && let Some(origin) = origin {
            let headers = response.headers_mut();
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
            if self.credentials {
                headers.insert(
                    header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                    HeaderValue::from_static("true"),
                );
            }
            if preflight {
                headers.insert(
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    self.allow_methods.clone(),
                );
                if let Some(value) = &self.allow_headers {
                    headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value.clone());
                }
            }
        }
        Ok(response)
    }

    fn allows_preflight(&self, headers: &HeaderMap) -> bool {
        let Some(method) = single_header(headers, header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|value| Method::from_bytes(value.as_bytes()).ok())
        else {
            return false;
        };
        if !self.methods.contains(&method) {
            return false;
        }
        if !headers.contains_key(header::ACCESS_CONTROL_REQUEST_HEADERS) {
            return true;
        }
        let Some(names) = single_header(headers, header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        names.split(',').all(|name| {
            HeaderName::from_bytes(name.trim().as_bytes())
                .is_ok_and(|name| self.headers.contains(&name))
        })
    }
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

fn merge_vary(headers: &mut HeaderMap, field: &'static str) {
    let present = headers.get_all(header::VARY).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|value| value.trim() == "*" || value.trim().eq_ignore_ascii_case(field))
        })
    });
    if !present {
        headers.append(header::VARY, HeaderValue::from_static(field));
    }
}

/// Configuration for one process-local token bucket per TCP peer IP.
#[derive(Clone, Debug)]
pub struct RateLimitConfig {
    /// Whole-token burst capacity, at least one.
    pub capacity: u32,
    /// Tokens replenished per second, finite and positive.
    pub refill_per_second: f64,
    /// Maximum remembered IPs. New keys get 503 if no full bucket can be reclaimed.
    pub max_keys: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            capacity: 100,
            refill_per_second: 10.0,
            max_keys: 4096,
        }
    }
}

/// Outcome of one admission in a shared [`QuotaStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaDecision {
    /// A token was consumed; the request proceeds.
    Allowed,
    /// The bucket is empty; answered with 429 and this `Retry-After`.
    Limited {
        /// Whole seconds until a token is available, at least one.
        retry_after_seconds: u64,
    },
}

/// Error from a [`QuotaStore`]. The limiter logs it and answers 503 without
/// exposing the details.
pub type QuotaError = Box<dyn Error + Send + Sync>;

/// Future returned by [`QuotaStore::admit`].
pub type QuotaFuture<'a> =
    Pin<Box<dyn Future<Output = Result<QuotaDecision, QuotaError>> + Send + 'a>>;

/// Shared token-bucket storage for [`RateLimiter::with_store`], so several
/// processes enforce one quota per peer IP. Implementations must consume a
/// token atomically (for example with a server-side script) and apply the
/// limiter's capacity and refill rate. `max_keys` does not apply: stores bound
/// memory by expiring idle buckets.
pub trait QuotaStore: Send + Sync + 'static {
    /// Consume one token for `peer` under `config`, or report when one will be
    /// available.
    fn admit<'a>(&'a self, peer: IpAddr, config: &'a RateLimitConfig) -> QuotaFuture<'a>;
}

/// A bounded, concurrency-safe peer-IP limiter. Clones share quotas; independent
/// instances do not, unless they share a [`QuotaStore`]. Forwarding headers and
/// peer ports never influence the key.
#[derive(Clone)]
pub struct RateLimiter {
    config: RateLimitConfig,
    state: Arc<Mutex<LimitState>>,
    store: Option<Arc<dyn QuotaStore>>,
}

impl fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimiter")
            .field("config", &self.config)
            .field("shared_store", &self.store.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct LimitState {
    buckets: BTreeMap<IpAddr, Bucket>,
    last_check: Option<Instant>,
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Allowed,
    Limited(u64),
    Unavailable,
}

impl RateLimiter {
    /// Validate capacity, storage and representable nonzero token/refill
    /// durations against the standard monotonic clock.
    pub fn new(config: RateLimitConfig) -> Result<Self, ConfigError> {
        if config.capacity == 0
            || config.max_keys == 0
            || !config.refill_per_second.is_finite()
            || config.refill_per_second <= 0.0
        {
            return Err(ConfigError("rate limits must be finite and positive"));
        }
        for seconds in [
            1.0 / config.refill_per_second,
            f64::from(config.capacity) / config.refill_per_second,
        ] {
            let duration = Duration::try_from_secs_f64(seconds)
                .map_err(|_| ConfigError("rate limit duration is out of range"))?;
            if duration.is_zero() || Instant::now().checked_add(duration).is_none() {
                return Err(ConfigError("rate limit duration is out of clock range"));
            }
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(LimitState::default())),
            store: None,
        })
    }

    /// Like [`RateLimiter::new`], but buckets live in `store`, shared by every
    /// process that uses it. A store error answers 503 for that request.
    pub fn with_store(
        config: RateLimitConfig,
        store: impl QuotaStore,
    ) -> Result<Self, ConfigError> {
        let mut limiter = Self::new(config)?;
        limiter.store = Some(Arc::new(store));
        Ok(limiter)
    }

    /// Consume one token before invoking the next handler (including failures).
    /// Returns explicit 429 + integer `Retry-After`, or 503 on key/clock/lock
    /// failure. No lock is held while awaiting the remaining middleware.
    pub async fn run(&self, request: Request, next: Next) -> Result<Response, HttpError> {
        let admission = match &self.store {
            Some(store) => match store.admit(request.peer_addr().ip(), &self.config).await {
                Ok(QuotaDecision::Allowed) => Admission::Allowed,
                Ok(QuotaDecision::Limited {
                    retry_after_seconds,
                }) => Admission::Limited(retry_after_seconds.max(1)),
                Err(error) => {
                    tracing::warn!(%error, "shared rate-limit store failed; answering 503");
                    Admission::Unavailable
                }
            },
            // Sample time under the lock so concurrent callers cannot reorder samples.
            None => self.check(request.peer_addr().ip()),
        };
        match admission {
            Admission::Allowed => next.run(request).await,
            Admission::Limited(seconds) => {
                let mut response = text("Too Many Requests");
                *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
                response.headers_mut().insert(
                    header::RETRY_AFTER,
                    HeaderValue::from_str(&seconds.to_string())
                        .expect("integer seconds form a valid header"),
                );
                Ok(response)
            }
            Admission::Unavailable => {
                let mut response = text("Service Unavailable");
                *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
                Ok(response)
            }
        }
    }

    fn check(&self, ip: IpAddr) -> Admission {
        let Ok(mut state) = self.state.lock() else {
            return Admission::Unavailable;
        };
        self.admit(&mut state, ip, Instant::now())
    }

    #[cfg(test)]
    fn check_at(&self, ip: IpAddr, now: Instant) -> Admission {
        let Ok(mut state) = self.state.lock() else {
            return Admission::Unavailable;
        };
        self.admit(&mut state, ip, now)
    }

    fn replenished(&self, bucket: &Bucket, now: Instant) -> f64 {
        (bucket.tokens
            + now.duration_since(bucket.at).as_secs_f64() * self.config.refill_per_second)
            .min(f64::from(self.config.capacity))
    }

    fn admit(&self, state: &mut LimitState, ip: IpAddr, now: Instant) -> Admission {
        if state.last_check.is_some_and(|last| now < last) {
            return Admission::Unavailable;
        }
        state.last_check = Some(now);
        if !state.buckets.contains_key(&ip) {
            if state.buckets.len() >= self.config.max_keys {
                state.buckets.retain(|_, bucket| {
                    self.replenished(bucket, now) < f64::from(self.config.capacity)
                });
            }
            if state.buckets.len() >= self.config.max_keys {
                return Admission::Unavailable;
            }
            state.buckets.insert(
                ip,
                Bucket {
                    tokens: f64::from(self.config.capacity),
                    at: now,
                },
            );
        }
        let bucket = state.buckets.get_mut(&ip).expect("bucket was inserted");
        bucket.tokens = self.replenished(bucket, now);
        bucket.at = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Admission::Allowed
        } else {
            let seconds = ((1.0 - bucket.tokens) / self.config.refill_per_second)
                .ceil()
                .max(1.0) as u64;
            Admission::Limited(seconds)
        }
    }
}

/// An explicitly published asset, never a filesystem location.
#[derive(Clone, Debug)]
pub struct StaticAsset {
    /// Canonical absolute ASCII publication path.
    pub path: String,
    /// Immutable snapshot bytes.
    pub bytes: Bytes,
    /// Explicit MIME type, optionally with token-valued parameters.
    pub content_type: String,
}

impl StaticAsset {
    /// Describe an asset. Validation occurs when constructing `StaticAssets`.
    pub fn new(
        path: impl Into<String>,
        bytes: impl Into<Bytes>,
        content_type: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            bytes: bytes.into(),
            content_type: content_type.into(),
        }
    }
}

/// An immutable, validated in-memory public manifest. No filesystem is consulted.
#[derive(Clone, Debug)]
pub struct StaticAssets {
    entries: Vec<(String, Bytes, HeaderValue)>,
}

impl StaticAssets {
    /// Validate publication paths, MIME types and ASCII-casefold collisions.
    ///
    /// The exact root `/` may explicitly publish bytes. Other paths use only
    /// ASCII letters, digits, `-`, `_`, `.`, `~` and `/`, with one optional
    /// trailing slash and no empty interior segments.
    /// Hidden, source, configuration and credential names are rejected as a
    /// conservative guard, not a content scanner or filesystem sandbox.
    pub fn new(entries: impl IntoIterator<Item = StaticAsset>) -> Result<Self, ConfigError> {
        let mut paths = HashSet::new();
        let mut validated = Vec::new();
        for entry in entries {
            if !valid_public_path(&entry.path) {
                return Err(ConfigError("invalid or forbidden static publication path"));
            }
            if !paths.insert(entry.path.to_ascii_lowercase()) {
                return Err(ConfigError("static publication paths collide"));
            }
            if !valid_mime(&entry.content_type) {
                return Err(ConfigError("invalid static MIME type"));
            }
            let mime = HeaderValue::from_str(&entry.content_type)
                .map_err(|_| ConfigError("invalid static MIME header"))?;
            validated.push((entry.path, entry.bytes, mime));
        }
        Ok(Self { entries: validated })
    }

    /// Accept entries whose paths an earlier publication step already
    /// validated (see `site::Publication::assets`). Only collisions and MIME
    /// types are checked here; the router still rejects unmountable paths.
    #[cfg(feature = "site")]
    pub(crate) fn published(
        entries: impl IntoIterator<Item = StaticAsset>,
    ) -> Result<Self, ConfigError> {
        let mut paths = HashSet::new();
        let mut validated = Vec::new();
        for entry in entries {
            if !entry.path.starts_with('/') {
                return Err(ConfigError("invalid static publication path"));
            }
            if !paths.insert(entry.path.to_ascii_lowercase()) {
                return Err(ConfigError("static publication paths collide"));
            }
            if !valid_mime(&entry.content_type) {
                return Err(ConfigError("invalid static MIME type"));
            }
            let mime = HeaderValue::from_str(&entry.content_type)
                .map_err(|_| ConfigError("invalid static MIME header"))?;
            validated.push((entry.path, entry.bytes, mime));
        }
        Ok(Self { entries: validated })
    }

    /// Mount exact GET routes, using the existing router's HEAD fallback,
    /// 404/405 behavior and route-conflict checks. No directory listing exists.
    /// Existing application routes retain the router's normal precedence rules.
    pub fn mount(&self, mut app: App) -> Result<App, RouteError> {
        for (path, bytes, mime) in &self.entries {
            let bytes = bytes.clone();
            let mime = mime.clone();
            app = app.route(Method::GET, path, move |_| {
                let bytes = bytes.clone();
                let mime = mime.clone();
                async move {
                    let mut response = text(bytes);
                    response.headers_mut().insert(header::CONTENT_TYPE, mime);
                    Ok(response)
                }
            })?;
        }
        Ok(app)
    }
}

fn valid_public_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    let path = path.strip_suffix('/').unwrap_or(path);
    path.starts_with('/')
        && path.len() > 1
        && path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~')
        })
        && path[1..].split('/').all(|part| {
            let lower = part.to_ascii_lowercase();
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('~')
                && !forbidden_name(&lower)
        })
}

fn forbidden_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    matches!(
        stem,
        "src"
            | "source"
            | "config"
            | "configuration"
            | "env"
            | "environment"
            | "credential"
            | "credentials"
            | "secret"
            | "secrets"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "authorized_keys"
            | "known_hosts"
            | "settings"
            | "appsettings"
            | "password"
            | "passwords"
            | "passwd"
            | "shadow"
            | "token"
            | "tokens"
            | "private_key"
            | "private-key"
            | "client_secret"
            | "client-secret"
            | "service_account"
            | "service-account"
            | "serviceaccount"
            | "cargo"
            | "dockerfile"
            | "makefile"
            | "node_modules"
            | "target"
    ) || matches!(
        name,
        "package.json"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "composer.json"
            | "composer.lock"
            | "tsconfig.json"
    ) || name.split('.').skip(1).any(|extension| {
        matches!(
            extension,
            "rs" | "fox"
                | "go"
                | "py"
                | "rb"
                | "php"
                | "java"
                | "cs"
                | "swift"
                | "kt"
                | "kts"
                | "scala"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "ps1"
                | "c"
                | "h"
                | "cpp"
                | "ts"
                | "tsx"
                | "jsx"
                | "vue"
                | "svelte"
                | "astro"
                | "map"
                | "toml"
                | "yaml"
                | "yml"
                | "ini"
                | "conf"
                | "config"
                | "env"
                | "pem"
                | "key"
                | "p12"
                | "pfx"
                | "crt"
                | "cer"
                | "sql"
                | "sqlite"
                | "db"
                | "bak"
                | "lock"
        )
    })
}

fn mime_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                )
        })
}

fn valid_mime(value: &str) -> bool {
    let mut parts = value.split(';');
    let Some((kind, subtype)) = parts.next().and_then(|value| value.trim().split_once('/')) else {
        return false;
    };
    mime_token(kind)
        && mime_token(subtype)
        && parts.all(|part| {
            part.trim()
                .split_once('=')
                .is_some_and(|(key, value)| mime_token(key) && mime_token(value))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([127, 0, 0, last])
    }

    #[test]
    fn token_time_storage_and_clock_are_deterministic() {
        let limiter = RateLimiter::new(RateLimitConfig {
            capacity: 2,
            refill_per_second: 0.5,
            max_keys: 1,
        })
        .unwrap();
        let now = Instant::now();
        assert_eq!(limiter.check_at(ip(1), now), Admission::Allowed);
        assert_eq!(limiter.clone().check_at(ip(1), now), Admission::Allowed);
        assert_eq!(limiter.check_at(ip(1), now), Admission::Limited(2));
        assert_eq!(limiter.check_at(ip(2), now), Admission::Unavailable);
        assert_eq!(
            limiter.check_at(ip(1), now + Duration::from_secs(1)),
            Admission::Limited(1)
        );
        assert_eq!(
            limiter.check_at(ip(2), now + Duration::from_secs(2)),
            Admission::Unavailable
        );
        assert_eq!(
            limiter.check_at(ip(2), now + Duration::from_secs(4)),
            Admission::Allowed
        );
        assert_eq!(limiter.check_at(ip(2), now), Admission::Unavailable);
        assert_eq!(limiter.state.lock().unwrap().buckets.len(), 1);
    }

    #[test]
    fn concurrent_clones_cannot_overspend() {
        let limiter = RateLimiter::new(RateLimitConfig {
            capacity: 4,
            refill_per_second: 1.0,
            ..RateLimitConfig::default()
        })
        .unwrap();
        let now = Instant::now();
        let allowed = std::thread::scope(|scope| {
            let tasks: Vec<_> = (0..16)
                .map(|_| {
                    let limiter = limiter.clone();
                    scope.spawn(move || limiter.check_at(ip(1), now))
                })
                .collect();
            tasks
                .into_iter()
                .map(|task| task.join().unwrap())
                .filter(|result| *result == Admission::Allowed)
                .count()
        });
        assert_eq!(allowed, 4);
    }

    #[test]
    fn rate_configuration_rejects_unrepresentable_values() {
        for rate in [
            0.0,
            -1.0,
            f64::NAN,
            f64::INFINITY,
            f64::MAX,
            f64::MIN_POSITIVE,
        ] {
            assert!(
                RateLimiter::new(RateLimitConfig {
                    refill_per_second: rate,
                    ..RateLimitConfig::default()
                })
                .is_err()
            );
        }
        for config in [
            RateLimitConfig {
                capacity: 0,
                ..RateLimitConfig::default()
            },
            RateLimitConfig {
                max_keys: 0,
                ..RateLimitConfig::default()
            },
        ] {
            assert!(RateLimiter::new(config).is_err());
        }
    }

    #[test]
    fn cors_rejects_nonexact_policy_and_merges_all_vary_lines() {
        let config = CorsConfig {
            origins: vec!["https://example.com".into()],
            methods: vec![Method::GET],
            headers: vec!["X-Token".into()],
            credentials: true,
        };
        assert!(Cors::new(CorsConfig::default()).is_err());
        assert!(Cors::new(config.clone()).is_ok());
        assert!(
            Cors::new(CorsConfig {
                origins: vec!["*".into()],
                credentials: false,
                ..config.clone()
            })
            .is_err()
        );
        for origin in [
            "*",
            "null",
            "https://*.example.com",
            "https://example.com/",
            "https://example.com/path",
            "https://user@example.com",
            "https://example.com?x=1",
            "file:///example",
        ] {
            assert!(
                Cors::new(CorsConfig {
                    origins: vec![origin.into()],
                    ..config.clone()
                })
                .is_err(),
                "{origin}"
            );
        }
        for name in ["*", "bad header", "x\r\ninjected"] {
            assert!(
                Cors::new(CorsConfig {
                    headers: vec![name.into()],
                    ..config.clone()
                })
                .is_err()
            );
        }
        assert!(
            Cors::new(CorsConfig {
                methods: vec![Method::from_bytes(b"*").unwrap()],
                ..config
            })
            .is_err()
        );
        let mut headers = HeaderMap::new();
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        headers.append(header::VARY, HeaderValue::from_static("origin, Accept"));
        merge_vary(&mut headers, "Origin");
        merge_vary(&mut headers, "Access-Control-Request-Headers");
        assert_eq!(headers.get_all(header::VARY).iter().count(), 3);
        headers.append(header::VARY, HeaderValue::from_static("*"));
        merge_vary(&mut headers, "Access-Control-Request-Method");
        assert_eq!(headers.get_all(header::VARY).iter().count(), 4);
    }

    #[test]
    fn static_manifest_rejects_sensitive_ambiguous_paths_and_invalid_mime() {
        for path in [
            "relative.css",
            "//",
            "///",
            "/.",
            "/..",
            "/%2f",
            "/a//b.css",
            "/a/../b.css",
            "/./b.css",
            "/a//",
            "/a//b/",
            "/a/./",
            "/a/../",
            "/%2e/",
            "/config/",
            "/.env/",
            "/secret.key/",
            "/a\\b.css",
            "/a%2fb.css",
            "/a?b",
            "/a#b",
            "/:name",
            "/*",
            "/café.css",
            "/.env",
            "/.git/config",
            "/CONFIG.json",
            "/config/app.json",
            "/src/main.js",
            "/Cargo.toml",
            "/view.fox",
            "/private.KEY",
            "/credentials.json",
            "/app.js.map",
            "/settings.json",
            "/service-account.json",
            "/main.rs.gz",
            "/private.key.txt",
            "/production.env.backup",
        ] {
            assert!(
                StaticAssets::new([StaticAsset::new(path, "secret", "text/plain")]).is_err(),
                "{path}"
            );
        }
        assert!(
            StaticAssets::new([
                StaticAsset::new("/App.css", "", "text/css"),
                StaticAsset::new("/app.css", "", "text/css"),
            ])
            .is_err()
        );
        for mime in ["", "text", "text/*", "text/css\r\nx: y", "text/css;broken"] {
            assert!(
                StaticAssets::new([StaticAsset::new("/app.css", "", mime)]).is_err(),
                "{mime}"
            );
        }
        assert!(
            StaticAssets::new([StaticAsset::new(
                "/assets/app.min.js",
                "public",
                "text/javascript; charset=utf-8"
            )])
            .is_ok()
        );
    }
}
