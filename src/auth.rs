//! Optional native local-user authentication and transactional SQLite content store.
//!
//! Users and content live in SQLite. Sessions live in a [`SessionStore`]: the
//! same SQLite database by default, or another backend (for example
//! `fox_redis::RedisSessionStore`) set with [`AuthConfig::session_store`].
//!
//! See `docs/en/auth.md`. Secrets deliberately do not implement `Debug`.
use crate::Request;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::{OsRng, RngCore};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const SCHEMA: &str = "
CREATE TABLE users (
 id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, password TEXT NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('owner','editor','reader')),
 disabled INTEGER NOT NULL DEFAULT 0 CHECK(disabled IN (0,1)));
CREATE TABLE sessions (
 token BLOB PRIMARY KEY, csrf BLOB NOT NULL, user_id INTEGER REFERENCES users(id),
 expires INTEGER NOT NULL);
CREATE TABLE posts (
 id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL REFERENCES users(id),
 title TEXT NOT NULL, body TEXT NOT NULL,
 published INTEGER NOT NULL DEFAULT 0 CHECK(published IN (0,1)),
 revision INTEGER NOT NULL DEFAULT 1);
PRAGMA user_version=1;";

/// Schema version 2: a per-user session epoch. Applied (additively) only when
/// an external [`SessionStore`] is configured; the SQLite default keeps
/// version 1 so older releases can still open its databases.
const EPOCH_MIGRATION: &str = "
ALTER TABLE users ADD COLUMN session_epoch INTEGER NOT NULL DEFAULT 0;
PRAGMA user_version=2;";

/// Sanitized adapter failures. No variant contains database or credential details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthError {
    /// Invalid explicit adapter configuration.
    Configuration,
    /// Invalid bounded input.
    InvalidInput,
    /// The username/password pair could not be authenticated.
    BadCredentials,
    /// Missing, expired, disabled or revoked session.
    Unauthenticated,
    /// Invalid Origin/CSRF or insufficient current permissions.
    Forbidden,
    /// A record is unavailable to the current user.
    NotFound,
    /// Bootstrap, uniqueness or optimistic revision conflict.
    Conflict,
    /// The configured native-work capacity is exhausted.
    Busy,
    /// Unsupported or incompatible persistent schema.
    Schema,
    /// Sanitized persistent-store or native-worker failure.
    Internal,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Configuration => "invalid authentication configuration",
            Self::InvalidInput => "invalid authentication or content input",
            Self::BadCredentials => "invalid credentials",
            Self::Unauthenticated => "authentication required",
            Self::Forbidden => "operation forbidden",
            Self::NotFound => "record not found",
            Self::Conflict => "operation conflicts with current state",
            Self::Busy => "authentication capacity exhausted",
            Self::Schema => "unsupported authentication schema",
            Self::Internal => "authentication store unavailable",
        })
    }
}

impl std::error::Error for AuthError {}

type Result<T> = std::result::Result<T, AuthError>;

/// SHA-256 digest of a session or CSRF token. Stores only ever see digests,
/// never the raw tokens sent to browsers. `Debug` does not print the bytes,
/// and `==` is the constant-time [`ct_eq`](Self::ct_eq).
#[derive(Clone, Copy)]
pub struct TokenDigest([u8; 32]);

impl TokenDigest {
    /// Wrap digest bytes read back from a store.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest bytes, for use as a storage key or value.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Constant-time comparison.
    pub fn ct_eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl PartialEq for TokenDigest {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl Eq for TokenDigest {}

impl fmt::Debug for TokenDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenDigest(..)")
    }
}

/// An unexpired session or pending login challenge, as a [`SessionStore`]
/// returns it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionRecord {
    /// Digest of the session's CSRF token.
    pub csrf: TokenDigest,
    /// The signed-in user; `None` for a pending login challenge.
    pub user_id: Option<i64>,
    /// The user's session epoch when the session was created (0 for a
    /// challenge). `Auth` refuses the session once the epoch has moved on.
    pub epoch: i64,
}

/// Boxed future returned by [`SessionStore`] methods.
pub type SessionFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Where sessions and pending login challenges live.
///
/// [`Auth`] keeps users, roles and content in SQLite and asks the store only
/// about sessions. Every operation still reloads the user from SQLite, so a
/// disabled account or a changed role takes effect on its next request
/// whatever the store returns. Revocation is authoritative in SQLite too:
/// disabling a user or revoking its sessions moves the user's session epoch
/// in the same transaction, and a session from an older epoch is refused, so
/// [`revoke_user`](Self::revoke_user) is only cleanup. Implementations must:
///
/// - store only the digests they are given, and the record as given, and
///   never log them;
/// - never return an expired record;
/// - make [`promote`](Self::promote) atomic: the challenge is consumed and the
///   session created together, or nothing changes;
/// - keep pending challenges bounded as
///   [`insert_challenge`](Self::insert_challenge) describes;
/// - map backend failures to [`AuthError::Internal`] (or [`AuthError::Busy`]
///   when overloaded) without backend details.
///
/// `tests/support/session_conformance.rs` in the repository is a shared
/// conformance suite for implementations.
pub trait SessionStore: Send + Sync + 'static {
    /// Store a pending (anonymous) login challenge that expires after `ttl`.
    /// When `max_pending` challenges are already pending, evict the oldest
    /// ones first; authenticated sessions are never evicted by this.
    fn insert_challenge(
        &self,
        token: TokenDigest,
        csrf: TokenDigest,
        ttl: Duration,
        max_pending: usize,
    ) -> SessionFuture<'_, ()>;

    /// The unexpired session or challenge for `token`, if any.
    fn get(&self, token: TokenDigest) -> SessionFuture<'_, Option<SessionRecord>>;

    /// Atomically replace the unexpired pending challenge `challenge`, whose
    /// CSRF digest must equal `csrf`, with the authenticated `session` stored
    /// under `token` for `ttl`. Fail with [`AuthError::Forbidden`] and change
    /// nothing when the challenge is missing, expired, already signed in or
    /// has another CSRF digest.
    fn promote(
        &self,
        challenge: TokenDigest,
        csrf: TokenDigest,
        session: SessionRecord,
        token: TokenDigest,
        ttl: Duration,
    ) -> SessionFuture<'_, ()>;

    /// Delete one session or challenge. Deleting a missing one succeeds.
    fn revoke(&self, token: TokenDigest) -> SessionFuture<'_, ()>;

    /// Delete every session of `user_id`.
    fn revoke_user(&self, user_id: i64) -> SessionFuture<'_, ()>;
}

/// Current local-user role, reloaded inside each store operation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Manages users, all content and publication.
    Owner,
    /// Creates and edits only their own unpublished drafts.
    Editor,
    /// Reads published content only.
    Reader,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Editor => "editor",
            Self::Reader => "reader",
        }
    }

    fn parse(value: &str) -> rusqlite::Result<Self> {
        match value {
            "owner" => Ok(Self::Owner),
            "editor" => Ok(Self::Editor),
            "reader" => Ok(Self::Reader),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

/// Non-secret user information. Never use this snapshot to authorize a write.
#[derive(Clone, Debug, Serialize)]
pub struct User {
    /// Stable local database identifier.
    pub id: i64,
    /// Explicit local login name.
    pub name: String,
    /// Role when the snapshot was read.
    pub role: Role,
    /// Whether this account is disabled.
    pub disabled: bool,
}

/// Bounded native-work and session settings.
#[derive(Clone, Debug)]
pub struct AuthLimits {
    /// Maximum queued/running native closures; excess requests fail immediately.
    pub max_work: usize,
    /// Finite SQLite lock-wait timeout, at most 30 seconds.
    pub busy_timeout: Duration,
    /// Absolute, non-sliding session lifetime, at most 30 days.
    pub session_ttl: Duration,
    /// Maximum pending (anonymous) login challenges, 1 to 100,000. When full,
    /// the oldest pending challenge is evicted, so a challenge flood cannot
    /// stop new logins and never touches authenticated sessions.
    pub pending_challenges: usize,
}

impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            max_work: 4,
            busy_timeout: Duration::from_secs(2),
            session_ttl: Duration::from_secs(8 * 60 * 60),
            pending_challenges: 10_000,
        }
    }
}

/// Explicit store/origin configuration; does not expose its path through `Debug`.
pub struct AuthConfig {
    path: PathBuf,
    origin: String,
    development: bool,
    sessions: Option<Arc<dyn SessionStore>>,
    /// Resource bounds, validated by [`Auth::open`].
    pub limits: AuthLimits,
}

impl AuthConfig {
    /// Use a host-only `__Host-fox-session` Secure cookie and an exact HTTPS origin.
    ///
    /// The caller must actually provide TLS; forwarding headers are never trusted.
    pub fn secure(path: impl AsRef<Path>, origin: impl Into<String>) -> Self {
        Self {
            path: path.as_ref().to_owned(),
            origin: origin.into(),
            development: false,
            sessions: None,
            limits: AuthLimits::default(),
        }
    }

    /// Explicit HTTP development mode, restricted to literal loopback origins/peers.
    ///
    /// Uses the distinct `fox-dev-session` cookie. Bind the server to loopback too.
    pub fn loopback_development(path: impl AsRef<Path>, origin: impl Into<String>) -> Self {
        Self {
            development: true,
            ..Self::secure(path, origin)
        }
    }

    /// Keep sessions and login challenges in `store` instead of the SQLite
    /// database. Users and content stay in SQLite.
    pub fn session_store(mut self, store: impl SessionStore) -> Self {
        self.sessions = Some(Arc::new(store));
        self
    }

    fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.origin).map_err(|_| AuthError::Configuration)?;
        let origin = url.origin().ascii_serialization();
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback());
        if origin != self.origin
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || if self.development {
                url.scheme() != "http" || !loopback
            } else {
                url.scheme() != "https"
            }
            || !(1..=64).contains(&self.limits.max_work)
            || !(1..=100_000).contains(&self.limits.pending_challenges)
            || self.limits.busy_timeout.is_zero()
            || self.limits.busy_timeout > Duration::from_secs(30)
            || self.limits.session_ttl < Duration::from_secs(1)
            || self.limits.session_ttl > Duration::from_secs(30 * 24 * 60 * 60)
            || self.path.as_os_str().is_empty()
        {
            return Err(AuthError::Configuration);
        }
        Ok(())
    }
}

struct Store {
    connection: Mutex<Connection>,
    dummy_password: String,
    /// Schema version 2: `users.session_epoch` exists and must move on
    /// every revocation.
    epochs: bool,
    capacity: Arc<Semaphore>,
    /// `max_work` permits taken so far, for tests that bound them.
    #[cfg(test)]
    acquired: std::sync::atomic::AtomicUsize,
}

impl Store {
    /// Hold the connection only for one short database step. Password hashing
    /// and verification run between steps, never under this lock.
    fn with<T>(&self, operation: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut connection = self.connection.lock().map_err(|_| AuthError::Internal)?;
        operation(&mut connection)
    }
}

struct Inner {
    store: Arc<Store>,
    /// `None`: sessions live in the SQLite `sessions` table and are checked
    /// in the same transaction as the user.
    sessions: Option<Arc<dyn SessionStore>>,
    config: AuthConfig,
}

/// Who a capability acts for, as far as the async side knows: a session the
/// SQLite transaction still has to check, or a user an external store vouched
/// for.
#[derive(Clone, Copy)]
enum Actor {
    Session(TokenDigest),
    User { id: i64, epoch: i64 },
}

impl Actor {
    fn of(record: SessionRecord) -> Option<Self> {
        record.user_id.map(|id| Actor::User {
            id,
            epoch: record.epoch,
        })
    }
}

/// Cloneable, owned native adapter. No global connection, implicit user or logger.
#[derive(Clone)]
pub struct Auth(Arc<Inner>);

/// Opaque authenticated session capability, tied to its originating store.
///
/// The user snapshot is for presentation only; operations reload current state.
pub struct Principal {
    token: TokenDigest,
    store: Arc<Inner>,
    user: User,
}

impl Principal {
    /// Non-secret presentation snapshot.
    pub fn user(&self) -> &User {
        &self.user
    }
}

/// Opaque session capability whose exact Origin and CSRF have been verified.
pub struct Mutation(Principal);

/// Login challenge or successful login response; never log/debug this value.
pub struct Session {
    cookie: String,
    csrf: String,
    user: Option<User>,
}

impl Session {
    /// Set-Cookie value, including expiry, HttpOnly and explicit SameSite policy.
    pub fn set_cookie(&self) -> &str {
        &self.cookie
    }

    /// CSRF token to return only to the same-origin caller, never in URLs.
    pub fn csrf_token(&self) -> &str {
        &self.csrf
    }

    /// Authenticated user, absent on a pre-login challenge.
    pub fn user(&self) -> Option<&User> {
        self.user.as_ref()
    }
}

/// Content visible to the authorized caller.
#[derive(Clone, Serialize)]
pub struct Post {
    /// Persistent identifier.
    pub id: i64,
    /// Creator's user identifier.
    pub author_id: i64,
    /// Plain-text title; escape it when rendering.
    pub title: String,
    /// Plain-text body; never treat it as trusted Fox source or HTML.
    pub body: String,
    /// Whether readers may see this content.
    pub published: bool,
    /// Optimistic concurrency version.
    pub revision: i64,
}

impl Auth {
    /// Open/create a versioned database off-thread; never creates a user.
    ///
    /// The parent directory must already exist and be private to the application.
    /// Incompatible version-zero databases are refused rather than overwritten.
    pub async fn open(config: AuthConfig) -> Result<Self> {
        config.validate()?;
        tokio::task::spawn_blocking(move || {
            let mut connection = Connection::open(&config.path).map_err(|_| AuthError::Internal)?;
            connection
                .busy_timeout(config.limits.busy_timeout)
                .map_err(|_| AuthError::Internal)?;
            connection
                .execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
                .map_err(|_| AuthError::Internal)?;
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| AuthError::Internal)?;
            let version: i64 = tx
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(|_| AuthError::Schema)?;
            match version {
                0 => {
                    let tables: i64 = tx
                        .query_row(
                            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                            [],
                            |row| row.get(0),
                        )
                        .map_err(|_| AuthError::Schema)?;
                    if tables != 0 {
                        return Err(AuthError::Schema);
                    }
                    tx.execute_batch(SCHEMA).map_err(|_| AuthError::Schema)?;
                }
                1 | 2 => {}
                _ => return Err(AuthError::Schema),
            }
            let external = config.sessions.is_some();
            let version = if external && version < 2 {
                // Additive: one column with a default. Rows stay readable.
                tx.execute_batch(EPOCH_MIGRATION)
                    .map_err(|_| AuthError::Schema)?;
                2
            } else {
                version.max(1)
            };
            verify_schema(&tx, version)?;
            if external {
                // Sessions stored here are unusable while another store is
                // configured, and nothing would revoke them; clear them so
                // going back to the default store cannot revive any.
                tx.execute("DELETE FROM sessions", [])
                    .map_err(|_| AuthError::Internal)?;
            }
            tx.commit().map_err(|_| AuthError::Internal)?;
            let dummy_password = hash_password(&random_token()?)?;
            let store = Arc::new(Store {
                connection: Mutex::new(connection),
                dummy_password,
                epochs: version == 2,
                capacity: Arc::new(Semaphore::new(config.limits.max_work)),
                #[cfg(test)]
                acquired: Default::default(),
            });
            let mut config = config;
            let sessions = config.sessions.take();
            Ok(Self(Arc::new(Inner {
                store,
                sessions,
                config,
            })))
        })
        .await
        .map_err(|_| AuthError::Internal)?
    }

    async fn work<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.native(move |store| {
            store.with(|connection| operation(connection, &store.dummy_password))
        })
        .await
    }

    /// Run native work under one `max_work` permit with access to the store,
    /// so the operation can take the connection lock for short steps only.
    async fn native<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.permit()?;
        Ok(self.blocking(permit, operation).await?.1)
    }

    /// Admit one unit of native work, or fail with `Busy` at once.
    fn permit(&self) -> Result<OwnedSemaphorePermit> {
        let permit = self
            .0
            .store
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| AuthError::Busy)?;
        #[cfg(test)]
        self.0
            .store
            .acquired
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(permit)
    }

    /// Run `operation` on a blocking thread under an already admitted permit
    /// and hand the permit back, so one operation can await between native
    /// steps without being admitted twice.
    async fn blocking<T: Send + 'static>(
        &self,
        permit: OwnedSemaphorePermit,
        operation: impl FnOnce(&Store) -> Result<T> + Send + 'static,
    ) -> Result<(OwnedSemaphorePermit, T)> {
        let store = self.0.store.clone();
        tokio::task::spawn_blocking(move || {
            // The permit lives in the native closure, even if its async waiter is dropped.
            let value = operation(&store)?;
            Ok((permit, value))
        })
        .await
        .map_err(|_| AuthError::Internal)?
    }

    /// Who a session token acts for. With the SQLite default the check is
    /// left to the transaction that also loads the user.
    async fn actor(&self, token: TokenDigest) -> Result<Actor> {
        match &self.0.sessions {
            None => Ok(Actor::Session(token)),
            Some(sessions) => sessions
                .get(token)
                .await?
                .and_then(Actor::of)
                .ok_or(AuthError::Unauthenticated),
        }
    }

    /// Explicit, atomic first-owner bootstrap. Refuses any nonempty user table.
    ///
    /// Read the password from a protected input channel, never argv or a log.
    pub async fn bootstrap_owner(&self, name: &str, password: &str) -> Result<User> {
        validate_user(name, password)?;
        let (name, password) = (name.to_owned(), password.to_owned());
        self.native(move |store| {
            let empty = |connection: &Connection| {
                let count: i64 = connection
                    .query_row("SELECT count(*) FROM users", [], |row| row.get(0))
                    .map_err(internal)?;
                if count != 0 {
                    return Err(AuthError::Conflict);
                }
                Ok(())
            };
            store.with(|connection| empty(connection))?;
            let hash = hash_password(&password)?;
            store.with(|connection| {
                let tx = transaction(connection)?;
                empty(&tx)?;
                tx.execute(
                    "INSERT INTO users(name,password,role) VALUES(?1,?2,'owner')",
                    params![name, hash],
                )
                .map_err(internal)?;
                let user = User {
                    id: tx.last_insert_rowid(),
                    name,
                    role: Role::Owner,
                    disabled: false,
                };
                tx.commit().map_err(internal)?;
                Ok(user)
            })
        })
        .await
    }

    fn cookie_name(&self) -> &'static str {
        if self.0.config.development {
            "fox-dev-session"
        } else {
            "__Host-fox-session"
        }
    }

    fn cookie(&self, token: &str, seconds: u64) -> String {
        format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{}",
            self.cookie_name(),
            if self.0.config.development {
                ""
            } else {
                "; Secure"
            }
        )
    }

    fn peer(&self, request: &Request) -> Result<()> {
        if self.0.config.development && !request.peer_addr().ip().is_loopback() {
            return Err(AuthError::Forbidden);
        }
        Ok(())
    }

    fn origin(&self, request: &Request) -> Result<()> {
        self.peer(request)?;
        let mut origins = request.headers().get_all("origin").iter();
        if origins.next().and_then(|v| v.to_str().ok()) != Some(self.0.config.origin.as_str())
            || origins.next().is_some()
        {
            return Err(AuthError::Forbidden);
        }
        Ok(())
    }

    fn token(&self, request: &Request) -> Result<TokenDigest> {
        self.peer(request)?;
        let mut found = None;
        for header in request.headers().get_all("cookie") {
            let header = header.to_str().map_err(|_| AuthError::Unauthenticated)?;
            for entry in header.split(';') {
                if let Some((name, value)) = entry.trim().split_once('=')
                    && name == self.cookie_name()
                {
                    if found.is_some() || !valid_token(value) {
                        return Err(AuthError::Unauthenticated);
                    }
                    found = Some(digest(value));
                }
            }
        }
        found.ok_or(AuthError::Unauthenticated)
    }

    fn csrf(&self, request: &Request) -> Result<TokenDigest> {
        self.origin(request)?;
        let mut values = request.headers().get_all("x-fox-csrf").iter();
        let token = values
            .next()
            .and_then(|value| value.to_str().ok())
            .filter(|value| valid_token(value))
            .ok_or(AuthError::Forbidden)?;
        if values.next().is_some() {
            return Err(AuthError::Forbidden);
        }
        Ok(digest(token))
    }

    /// Issue a five-minute pre-login cookie and CSRF token.
    ///
    /// Requires the exact configured Origin. Return with `Cache-Control: no-store`;
    /// applications must rate-limit this and login endpoints.
    pub async fn challenge(&self, request: &Request) -> Result<Session> {
        self.origin(request)?;
        let token = random_token()?;
        let csrf = random_token()?;
        let (token_hash, csrf_hash) = (digest(&token), digest(&csrf));
        let pending = self.0.config.limits.pending_challenges;
        match &self.0.sessions {
            None => {
                self.work(move |connection, _| {
                    let tx = transaction(connection)?;
                    insert_challenge(&tx, token_hash, csrf_hash, CHALLENGE_TTL, pending)?;
                    tx.commit().map_err(internal)
                })
                .await?
            }
            Some(sessions) => {
                sessions
                    .insert_challenge(token_hash, csrf_hash, CHALLENGE_TTL, pending)
                    .await?
            }
        }
        Ok(Session {
            cookie: self.cookie(&token, CHALLENGE_TTL.as_secs()),
            csrf,
            user: None,
        })
    }

    /// Verify a bounded local password and rotate the pre-login session.
    ///
    /// Requires the challenge cookie, exact Origin and `X-Fox-CSRF` header.
    /// Unknown and disabled users take the same Argon2id verification path.
    pub async fn login(&self, request: &Request, name: &str, password: &str) -> Result<Session> {
        let csrf_hash = self.csrf(request)?;
        let old_token = self.token(request)?;
        if name.len() > 64 || password.len() > 1024 {
            return Err(AuthError::BadCredentials);
        }
        let external = self.0.sessions.clone();
        // An external challenge must be pending and match the CSRF header
        // before any password work; SQLite checks it under the lock below.
        if let Some(sessions) = &external {
            match sessions.get(old_token).await? {
                Some(record) if record.user_id.is_none() && record.csrf.ct_eq(&csrf_hash) => {}
                _ => return Err(AuthError::Forbidden),
            }
        }
        let token = random_token()?;
        let csrf = random_token()?;
        let session = SessionRecord {
            csrf: digest(&csrf),
            user_id: None,
            epoch: 0,
        };
        let new_token = digest(&token);
        let ttl = self.0.config.limits.session_ttl;
        let (login_name, password) = (name.to_owned(), password.to_owned());
        let inline = external.is_none();
        let (user, epoch) = self
            .native(move |store| {
                // Step 1 (locked): check the challenge and read the stored
                // hash and, with an external store, the session epoch.
                let record = store.with(|connection| {
                    let tx = connection.transaction().map_err(internal)?;
                    if inline {
                        pending_challenge(&tx, old_token, csrf_hash)?;
                    }
                    let record = read_login(&tx, &login_name)?;
                    match record {
                        Some((user, hash)) if !inline => {
                            let epoch = session_epoch(&tx, user.id)?;
                            Ok(Some((user, hash, epoch)))
                        }
                        record => Ok(record.map(|(user, hash)| (user, hash, 0))),
                    }
                })?;
                // Step 2 (unlocked): Argon2id verification, on the dummy hash
                // for unknown users so both paths cost the same.
                let hash = record
                    .as_ref()
                    .map_or(store.dummy_password.as_str(), |(_, hash, _)| hash.as_str());
                let parsed = PasswordHash::new(hash).map_err(|_| AuthError::Internal)?;
                let verified = Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok();
                let (user, hash, epoch) = match record {
                    Some((user, hash, epoch)) if verified && !user.disabled => (user, hash, epoch),
                    _ => return Err(AuthError::BadCredentials),
                };
                if inline {
                    // Step 3 (one transaction): the challenge is still
                    // pending, the account unchanged; rotate the session.
                    let session = SessionRecord {
                        user_id: Some(user.id),
                        ..session
                    };
                    store.with(|connection| {
                        let tx = transaction(connection)?;
                        pending_challenge(&tx, old_token, csrf_hash)?;
                        if !unchanged(&tx, &user, &hash)? {
                            return Err(AuthError::BadCredentials);
                        }
                        promote(&tx, old_token, session, new_token, ttl)?;
                        tx.commit().map_err(internal)
                    })?;
                }
                Ok((user, epoch))
            })
            .await?;
        if let Some(sessions) = external {
            // Step 3: consume the challenge and create the session
            // atomically. It carries the epoch read with the hash: if the
            // account was disabled or its sessions revoked since, the epoch
            // has moved on and the session is refused on its first use.
            let session = SessionRecord {
                user_id: Some(user.id),
                epoch,
                ..session
            };
            sessions
                .promote(old_token, csrf_hash, session, new_token, ttl)
                .await?;
        }
        Ok(Session {
            cookie: self.cookie(&token, ttl.as_secs()),
            csrf,
            user: Some(user),
        })
    }

    /// Authenticate a cookie against the current session and enabled user.
    pub async fn authenticate(&self, request: &Request) -> Result<Principal> {
        let token = self.token(request)?;
        let actor = self.actor(token).await?;
        let user = self
            .work(move |connection, _| {
                let tx = connection.transaction().map_err(internal)?;
                current_user(&tx, actor)
            })
            .await?;
        Ok(Principal {
            token,
            store: self.0.clone(),
            user,
        })
    }

    /// Verify exact Origin, CSRF, session expiry and the currently enabled user.
    pub async fn authorize_mutation(&self, request: &Request) -> Result<Mutation> {
        let csrf = self.csrf(request)?;
        let token = self.token(request)?;
        let checked = move |record: Option<SessionRecord>| {
            let record = record
                .filter(|record| record.csrf.ct_eq(&csrf))
                .ok_or(AuthError::Forbidden)?;
            Actor::of(record).ok_or(AuthError::Unauthenticated)
        };
        let actor = match &self.0.sessions {
            None => Actor::Session(token),
            Some(sessions) => checked(sessions.get(token).await?)?,
        };
        let user = self
            .work(move |connection, _| {
                let tx = connection.transaction().map_err(internal)?;
                if let Actor::Session(token) = actor {
                    // SQLite sessions carry no epoch: check the CSRF digest
                    // here and let `current_user` load the session's user.
                    checked(read_session(&tx, token)?)?;
                }
                current_user(&tx, actor)
            })
            .await?;
        Ok(Mutation(Principal {
            token,
            store: self.0.clone(),
            user,
        }))
    }

    /// Who the capability acts for, rechecked in the session store.
    async fn key(&self, principal: &Principal) -> Result<Actor> {
        if !Arc::ptr_eq(&self.0, &principal.store) {
            return Err(AuthError::Unauthenticated);
        }
        self.actor(principal.token).await
    }

    /// Revoke this session transactionally and return its clearing Set-Cookie.
    pub async fn logout(&self, mutation: &Mutation) -> Result<String> {
        let actor = self.key(&mutation.0).await?;
        let token = mutation.0.token;
        let inline = self.0.sessions.is_none();
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            current_user(&tx, actor)?;
            if inline {
                revoke(&tx, token)?;
            }
            tx.commit().map_err(internal)
        })
        .await?;
        if let Some(sessions) = &self.0.sessions {
            sessions.revoke(token).await?;
        }
        Ok(self.cookie("", 0))
    }

    /// Owner-only creation; no public signup or default account exists.
    pub async fn create_user(
        &self,
        mutation: &Mutation,
        name: &str,
        password: &str,
        role: Role,
    ) -> Result<User> {
        let actor = self.key(&mutation.0).await?;
        validate_user(name, password)?;
        let (name, password) = (name.to_owned(), password.to_owned());
        self.native(move |store| {
            let allowed = |connection: &Connection| {
                require_owner(&current_user(connection, actor)?)?;
                let exists: bool = connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE name=?1)",
                        [&name],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                if exists {
                    return Err(AuthError::Conflict);
                }
                Ok(())
            };
            store.with(|connection| allowed(connection))?;
            let hash = hash_password(&password)?;
            store.with(|connection| {
                let tx = transaction(connection)?;
                allowed(&tx)?;
                tx.execute(
                    "INSERT INTO users(name,password,role) VALUES(?1,?2,?3)",
                    params![name, hash, role.as_str()],
                )
                .map_err(internal)?;
                let user = User {
                    id: tx.last_insert_rowid(),
                    name: name.clone(),
                    role,
                    disabled: false,
                };
                tx.commit().map_err(internal)?;
                Ok(user)
            })
        })
        .await
    }

    /// Owner-only role/disable update; refuses to remove the last enabled owner.
    ///
    /// Disabling revokes all target sessions in the same transaction; role
    /// changes affect every next operation. With an external session store
    /// the revocation is the user's session epoch moving on; deleting the
    /// sessions from the store afterwards is best-effort cleanup.
    pub async fn set_user(
        &self,
        mutation: &Mutation,
        user_id: i64,
        role: Role,
        disabled: bool,
    ) -> Result<()> {
        let actor = self.key(&mutation.0).await?;
        let (inline, epochs) = (self.0.sessions.is_none(), self.0.store.epochs);
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            update_user(&tx, actor, user_id, role, disabled)?;
            if disabled {
                revoke_in(&tx, user_id, inline, epochs)?;
            }
            tx.commit().map_err(internal)
        })
        .await?;
        if disabled {
            self.clean_up(user_id).await;
        }
        Ok(())
    }

    /// Owner-only revocation of every session belonging to a user.
    pub async fn revoke_sessions(&self, mutation: &Mutation, user_id: i64) -> Result<()> {
        let actor = self.key(&mutation.0).await?;
        let (inline, epochs) = (self.0.sessions.is_none(), self.0.store.epochs);
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, actor)?)?;
            revoke_in(&tx, user_id, inline, epochs)?;
            tx.commit().map_err(internal)
        })
        .await?;
        self.clean_up(user_id).await;
        Ok(())
    }

    /// Delete a revoked user's sessions from an external store. They are
    /// already refused (their epoch is stale), so a failure only leaves
    /// entries that expire on their own.
    async fn clean_up(&self, user_id: i64) {
        if let Some(sessions) = &self.0.sessions
            && sessions.revoke_user(user_id).await.is_err()
        {
            tracing::warn!(
                target: "fox::auth",
                "deleting revoked sessions from the session store failed; they stay refused"
            );
        }
    }

    /// List at most 200 users for an owner, after an exclusive identifier cursor.
    pub async fn users(&self, principal: &Principal, after: i64) -> Result<Vec<User>> {
        let actor = self.key(principal).await?;
        self.work(move |connection, _| {
            let tx = connection.transaction().map_err(internal)?;
            require_owner(&current_user(&tx, actor)?)?;
            let mut statement = tx
                .prepare(
                    "SELECT id,name,role,disabled FROM users WHERE id>?1 ORDER BY id LIMIT 200",
                )
                .map_err(internal)?;
            statement
                .query_map([after], read_user)
                .map_err(internal)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(internal)
        })
        .await
    }

    /// Create a private draft; readers cannot create content.
    pub async fn create_draft(&self, mutation: &Mutation, title: &str, body: &str) -> Result<Post> {
        validate_content(title, body)?;
        let actor = self.key(&mutation.0).await?;
        let (title, body) = (title.to_owned(), body.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let user = current_user(&tx, actor)?;
            if user.role == Role::Reader {
                return Err(AuthError::Forbidden);
            }
            tx.execute(
                "INSERT INTO posts(author_id,title,body) VALUES(?1,?2,?3)",
                params![user.id, title, body],
            )
            .map_err(internal)?;
            let post = Post {
                id: tx.last_insert_rowid(),
                author_id: user.id,
                title,
                body,
                published: false,
                revision: 1,
            };
            tx.commit().map_err(internal)?;
            Ok(post)
        })
        .await
    }

    /// Update an accessible unpublished draft with optimistic concurrency.
    ///
    /// Editors may update only their own drafts; published content is immutable
    /// until an owner explicitly unpublishes it.
    pub async fn update_draft(
        &self,
        mutation: &Mutation,
        id: i64,
        revision: i64,
        title: &str,
        body: &str,
    ) -> Result<Post> {
        validate_content(title, body)?;
        let actor = self.key(&mutation.0).await?;
        let (title, body) = (title.to_owned(), body.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let user = current_user(&tx, actor)?;
            let mut post = get_post(&tx, id)?;
            let own = user.role == Role::Owner
                || (user.role == Role::Editor && user.id == post.author_id);
            // Same visibility as `posts`: someone else's draft does not exist
            // for this caller, so it must not answer differently from a
            // missing identifier.
            if !post.published && !own {
                return Err(AuthError::NotFound);
            }
            if !own {
                return Err(AuthError::Forbidden);
            }
            if post.published {
                return Err(AuthError::Forbidden);
            }
            if post.revision != revision || revision == i64::MAX {
                return Err(AuthError::Conflict);
            }
            tx.execute(
                "UPDATE posts SET title=?1,body=?2,revision=revision+1 WHERE id=?3 AND revision=?4",
                params![title, body, id, revision],
            )
            .map_err(internal)?;
            post.title = title;
            post.body = body;
            post.revision += 1;
            tx.commit().map_err(internal)?;
            Ok(post)
        })
        .await
    }

    /// Owner-only explicit publication/unpublication with revision checking.
    pub async fn publish(
        &self,
        mutation: &Mutation,
        id: i64,
        revision: i64,
        published: bool,
    ) -> Result<Post> {
        let actor = self.key(&mutation.0).await?;
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, actor)?)?;
            let mut post = get_post(&tx, id)?;
            if post.revision != revision || revision == i64::MAX {
                return Err(AuthError::Conflict);
            }
            tx.execute(
                "UPDATE posts SET published=?1,revision=revision+1 WHERE id=?2 AND revision=?3",
                params![published, id, revision],
            )
            .map_err(internal)?;
            post.published = published;
            post.revision += 1;
            tx.commit().map_err(internal)?;
            Ok(post)
        })
        .await
    }

    /// List at most 50 visible posts after an exclusive identifier cursor.
    ///
    /// Readers see published content; editors additionally see their own drafts;
    /// owners see all content. Current roles and revocations are checked here.
    pub async fn posts(&self, principal: &Principal, after: i64) -> Result<Vec<Post>> {
        let actor = self.key(principal).await?;
        self.work(move |connection, _| {
            let tx = connection.transaction().map_err(internal)?;
            let user = current_user(&tx, actor)?;
            let mut statement = tx
                .prepare(
                    "SELECT id,author_id,title,body,published,revision FROM posts
                 WHERE id>?1 AND (published=1 OR ?2='owner' OR (?2='editor' AND author_id=?3))
                 ORDER BY id LIMIT 50",
                )
                .map_err(internal)?;
            statement
                .query_map(params![after, user.role.as_str(), user.id], read_post)
                .map_err(internal)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(internal)
        })
        .await
    }
}

fn internal(_: rusqlite::Error) -> AuthError {
    AuthError::Internal
}

fn verify_schema(tx: &Transaction<'_>, version: i64) -> Result<()> {
    let count: i64 = tx
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| AuthError::Schema)?;
    if count != 3 {
        return Err(AuthError::Schema);
    }
    // The exact table text a fresh database has at this version, so a
    // migrated database must match what the migration itself produces.
    let reference = Connection::open_in_memory().map_err(|_| AuthError::Internal)?;
    reference
        .execute_batch(SCHEMA)
        .map_err(|_| AuthError::Internal)?;
    if version == 2 {
        reference
            .execute_batch(EPOCH_MIGRATION)
            .map_err(|_| AuthError::Internal)?;
    }
    let sql = |connection: &Connection, name: &str| -> Result<String> {
        connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .map_err(|_| AuthError::Schema)
    };
    for name in ["users", "sessions", "posts"] {
        if sql(tx, name)? != sql(&reference, name)? {
            return Err(AuthError::Schema);
        }
    }
    Ok(())
}

fn transaction(connection: &mut Connection) -> Result<Transaction<'_>> {
    connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)
}

fn now() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .map_err(|_| AuthError::Internal)
}

fn digest(value: &str) -> TokenDigest {
    TokenDigest(Sha256::digest(value.as_bytes()).into())
}

fn random_token() -> Result<String> {
    let mut bytes = [0; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| AuthError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn valid_token(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn hash_password(password: &str) -> Result<String> {
    let salt = random_bytes()?;
    Argon2::default()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| AuthError::Internal)
}

fn random_bytes() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| AuthError::Internal)?;
    Ok(bytes)
}

fn validate_user(name: &str, password: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        || !(12..=1024).contains(&password.len())
    {
        return Err(AuthError::InvalidInput);
    }
    Ok(())
}

fn validate_content(title: &str, body: &str) -> Result<()> {
    if title.trim().is_empty() || title.len() > 200 || body.len() > 65_536 {
        return Err(AuthError::InvalidInput);
    }
    Ok(())
}

fn read_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        role: Role::parse(&row.get::<_, String>(2)?)?,
        disabled: row.get(3)?,
    })
}

fn read_post(row: &rusqlite::Row<'_>) -> rusqlite::Result<Post> {
    Ok(Post {
        id: row.get(0)?,
        author_id: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        published: row.get(4)?,
        revision: row.get(5)?,
    })
}

fn get_post(tx: &Transaction<'_>, id: i64) -> Result<Post> {
    tx.query_row(
        "SELECT id,author_id,title,body,published,revision FROM posts WHERE id=?1",
        [id],
        read_post,
    )
    .optional()
    .map_err(internal)?
    .ok_or(AuthError::NotFound)
}

fn require_owner(user: &User) -> Result<()> {
    if user.role != Role::Owner {
        Err(AuthError::Forbidden)
    } else {
        Ok(())
    }
}

fn current_user(tx: &Connection, actor: Actor) -> Result<User> {
    let user = match actor {
        // External stores always run on schema 2, with epochs.
        Actor::User { id, epoch } => tx.query_row(
            "SELECT id,name,role,disabled FROM users
             WHERE id=?1 AND disabled=0 AND session_epoch=?2",
            [id, epoch],
            read_user,
        ),
        Actor::Session(token) => {
            let user_id = read_session(tx, token)?
                .and_then(|record| record.user_id)
                .ok_or(AuthError::Unauthenticated)?;
            tx.query_row(
                "SELECT id,name,role,disabled FROM users WHERE id=?1 AND disabled=0",
                [user_id],
                read_user,
            )
        }
    };
    user.optional()
        .map_err(internal)?
        .ok_or(AuthError::Unauthenticated)
}

fn session_epoch(tx: &Connection, user_id: i64) -> Result<i64> {
    tx.query_row(
        "SELECT session_epoch FROM users WHERE id=?1",
        [user_id],
        |row| row.get(0),
    )
    .map_err(internal)
}

/// Revoke every session of a user inside the caller's transaction: delete
/// SQLite rows when they are the store, and move the epoch when it exists.
fn revoke_in(tx: &Connection, user_id: i64, inline: bool, epochs: bool) -> Result<()> {
    if inline {
        tx.execute("DELETE FROM sessions WHERE user_id=?1", [user_id])
            .map_err(internal)?;
    }
    if epochs {
        tx.execute(
            "UPDATE users SET session_epoch=session_epoch+1 WHERE id=?1",
            [user_id],
        )
        .map_err(internal)?;
    }
    Ok(())
}

fn target_user(tx: &Connection, actor: Actor, user_id: i64) -> Result<User> {
    require_owner(&current_user(tx, actor)?)?;
    tx.query_row(
        "SELECT id,name,role,disabled FROM users WHERE id=?1",
        [user_id],
        read_user,
    )
    .optional()
    .map_err(internal)?
    .ok_or(AuthError::NotFound)
}

/// Apply a role/disable change and return the user as it was before.
fn update_user(
    tx: &Connection,
    actor: Actor,
    user_id: i64,
    role: Role,
    disabled: bool,
) -> Result<User> {
    let user = target_user(tx, actor, user_id)?;
    if user.role == Role::Owner && !user.disabled && (disabled || role != Role::Owner) {
        let owners: i64 = tx
            .query_row(
                "SELECT count(*) FROM users WHERE role='owner' AND disabled=0",
                [],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if owners <= 1 {
            return Err(AuthError::Conflict);
        }
    }
    tx.execute(
        "UPDATE users SET role=?1,disabled=?2 WHERE id=?3",
        params![role.as_str(), disabled, user_id],
    )
    .map_err(internal)?;
    Ok(user)
}

fn read_login(connection: &Connection, name: &str) -> Result<Option<(User, String)>> {
    connection
        .query_row(
            "SELECT id,name,role,disabled,password FROM users WHERE name=?1",
            [name],
            |row| Ok((read_user(row)?, row.get::<_, String>(4)?)),
        )
        .optional()
        .map_err(internal)
}

/// Whether `user` is still enabled with the password hash that was verified.
fn unchanged(connection: &Connection, user: &User, hash: &str) -> Result<bool> {
    Ok(matches!(
        read_login(connection, &user.name)?,
        Some((current, current_hash))
            if current.id == user.id && !current.disabled && current_hash == hash
    ))
}

/// Lifetime of a pending login challenge.
const CHALLENGE_TTL: Duration = Duration::from_secs(300);

fn seconds(ttl: Duration) -> i64 {
    i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX)
}

// The SQLite `sessions` table: the default session store.

fn insert_challenge(
    tx: &Connection,
    token: TokenDigest,
    csrf: TokenDigest,
    ttl: Duration,
    max_pending: usize,
) -> Result<()> {
    let pending = i64::try_from(max_pending).unwrap_or(i64::MAX);
    let now = now()?;
    tx.execute("DELETE FROM sessions WHERE expires<=?1", [now])
        .map_err(internal)?;
    // Pending challenges have their own finite bound. Evicting the oldest
    // keeps login available under a flood instead of refusing every new
    // challenge; authenticated sessions are never evicted.
    let count: i64 = tx
        .query_row(
            "SELECT count(*) FROM sessions WHERE user_id IS NULL",
            [],
            |row| row.get(0),
        )
        .map_err(internal)?;
    if count >= pending {
        tx.execute(
            "DELETE FROM sessions WHERE rowid IN (SELECT rowid FROM sessions
             WHERE user_id IS NULL ORDER BY expires, rowid LIMIT ?1)",
            [count - pending + 1],
        )
        .map_err(internal)?;
    }
    tx.execute(
        "INSERT INTO sessions(token,csrf,expires) VALUES(?1,?2,?3)",
        params![
            token.as_bytes().as_slice(),
            csrf.as_bytes().as_slice(),
            now.saturating_add(seconds(ttl))
        ],
    )
    .map_err(internal)?;
    Ok(())
}

/// The unexpired pending challenge `token` exists and has CSRF digest `csrf`.
fn pending_challenge(connection: &Connection, token: TokenDigest, csrf: TokenDigest) -> Result<()> {
    match read_session(connection, token)? {
        Some(record) if record.user_id.is_none() && record.csrf.ct_eq(&csrf) => Ok(()),
        _ => Err(AuthError::Forbidden),
    }
}

/// Replace a checked challenge with a session, inside the caller's transaction.
fn promote(
    tx: &Connection,
    challenge: TokenDigest,
    session: SessionRecord,
    token: TokenDigest,
    ttl: Duration,
) -> Result<()> {
    revoke(tx, challenge)?;
    tx.execute(
        "INSERT INTO sessions(token,csrf,user_id,expires) VALUES(?1,?2,?3,?4)",
        params![
            token.as_bytes().as_slice(),
            session.csrf.as_bytes().as_slice(),
            session.user_id,
            now()?.saturating_add(seconds(ttl))
        ],
    )
    .map_err(internal)?;
    Ok(())
}

fn revoke(tx: &Connection, token: TokenDigest) -> Result<()> {
    tx.execute(
        "DELETE FROM sessions WHERE token=?1",
        [token.as_bytes().as_slice()],
    )
    .map(drop)
    .map_err(internal)
}

fn read_session(connection: &Connection, token: TokenDigest) -> Result<Option<SessionRecord>> {
    connection
        .query_row(
            "SELECT csrf,user_id FROM sessions WHERE token=?1 AND expires>?2",
            params![token.as_bytes().as_slice(), now()?],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .map_err(internal)?
        .map(|(csrf, user_id)| {
            let csrf = <[u8; 32]>::try_from(csrf.as_slice()).map_err(|_| AuthError::Internal)?;
            Ok(SessionRecord {
                csrf: TokenDigest(csrf),
                user_id,
                epoch: 0,
            })
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hash written by argon2 0.5 (Fox 2.0.0-beta.1) with the default
    /// parameters, the salt `fox-fixture-salt` and the password below.
    const ARGON2_05_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$Zm94LWZpeHR1cmUtc2FsdA$bVRfJPUz2aT1XTu17DnKZTcTOHp5YAThmUXDH/jGpNw";

    #[test]
    fn password_hashes_from_argon2_0_5_still_verify() {
        let parsed = PasswordHash::new(ARGON2_05_HASH).unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"correct horse battery", &parsed)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong horse battery", &parsed)
                .is_err()
        );
        let same = Argon2::default()
            .hash_password_with_salt(b"correct horse battery", b"fox-fixture-salt")
            .unwrap()
            .to_string();
        assert_eq!(same, ARGON2_05_HASH);
    }

    #[test]
    fn new_password_hashes_use_the_default_argon2id_parameters() {
        let hash = hash_password("a long enough password").unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        let parsed = PasswordHash::new(&hash).unwrap();
        assert_eq!(parsed.salt.unwrap().as_ref().len(), 16);
        assert!(
            Argon2::default()
                .verify_password(b"a long enough password", &parsed)
                .is_ok()
        );
    }

    async fn memory_auth() -> Auth {
        Auth::open(AuthConfig::loopback_development(
            ":memory:",
            "http://127.0.0.1:38080",
        ))
        .await
        .unwrap()
    }

    async fn capability(auth: &Auth, user: User) -> Mutation {
        let token = digest(&random_token().unwrap());
        let user_id = user.id;
        auth.work(move |connection, _| {
            connection
                .execute(
                    "INSERT INTO sessions(token,csrf,user_id,expires) VALUES(?1,?1,?2,?3)",
                    params![token.as_bytes().as_slice(), user_id, now()? + 300],
                )
                .map_err(internal)?;
            Ok(())
        })
        .await
        .unwrap();
        Mutation(Principal {
            token,
            store: auth.0.clone(),
            user,
        })
    }

    #[tokio::test]
    async fn native_capacity_survives_async_waiter_cancellation() {
        let mut config = AuthConfig::loopback_development(":memory:", "http://127.0.0.1:38080");
        config.limits.max_work = 1;
        let auth = Auth::open(config).await.unwrap();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let worker = auth.clone();
        let task = tokio::spawn(async move {
            worker
                .work(move |_, _| {
                    entered.send(()).unwrap();
                    blocked.recv().unwrap();
                    Ok(())
                })
                .await
        });
        started.await.unwrap();
        task.abort();
        assert_eq!(auth.work(|_, _| Ok(())).await, Err(AuthError::Busy));
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match auth.work(|_, _| Ok(())).await {
                    Ok(()) => break,
                    Err(AuthError::Busy) => tokio::task::yield_now().await,
                    other => panic!("unexpected native work result: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cached_capabilities_reload_roles_disabled_state_and_revocation() {
        let auth = memory_auth().await;
        let password = random_token().unwrap();
        let owner = auth.bootstrap_owner("owner", &password).await.unwrap();
        let owner_id = owner.id;
        let owner = capability(&auth, owner).await;
        assert_eq!(
            auth.set_user(&owner, owner_id, Role::Reader, false).await,
            Err(AuthError::Conflict)
        );
        let user = auth
            .create_user(&owner, "editor", &password, Role::Editor)
            .await
            .unwrap();
        let user_id = user.id;
        let editor = capability(&auth, user).await;
        auth.set_user(&owner, user_id, Role::Reader, false)
            .await
            .unwrap();
        assert!(matches!(
            auth.create_draft(&editor, "x", "x").await,
            Err(AuthError::Forbidden)
        ));
        auth.revoke_sessions(&owner, user_id).await.unwrap();
        assert!(matches!(
            auth.posts(&editor.0, 0).await,
            Err(AuthError::Unauthenticated)
        ));
        let user = auth
            .create_user(&owner, "other", &password, Role::Editor)
            .await
            .unwrap();
        let user_id = user.id;
        let other = capability(&auth, user).await;
        auth.set_user(&owner, user_id, Role::Editor, true)
            .await
            .unwrap();
        assert!(matches!(
            auth.create_draft(&other, "x", "x").await,
            Err(AuthError::Unauthenticated)
        ));
        let second = memory_auth().await;
        assert!(matches!(
            second.posts(&owner.0, 0).await,
            Err(AuthError::Unauthenticated)
        ));
    }

    fn browser(session: Option<&Session>) -> Request {
        let mut inner = http::Request::new(crate::Bytes::new());
        let headers = inner.headers_mut();
        headers.insert("origin", "http://127.0.0.1:38080".parse().unwrap());
        if let Some(session) = session {
            let cookie = session.set_cookie().split(';').next().unwrap();
            headers.insert("cookie", cookie.parse().unwrap());
            headers.insert("x-fox-csrf", session.csrf_token().parse().unwrap());
        }
        Request {
            inner,
            params: Default::default(),
            peer_addr: ([127, 0, 0, 1], 38080).into(),
        }
    }

    #[tokio::test]
    async fn challenge_flood_evicts_oldest_pending_and_keeps_login_available() {
        let mut config = AuthConfig::loopback_development(":memory:", "http://127.0.0.1:38080");
        config.limits.pending_challenges = 3;
        let auth = Auth::open(config).await.unwrap();
        auth.bootstrap_owner("owner", "correct horse battery")
            .await
            .unwrap();
        let first = auth.challenge(&browser(None)).await.unwrap();
        let signed_in = auth
            .login(&browser(Some(&first)), "owner", "correct horse battery")
            .await
            .unwrap();
        let oldest = auth.challenge(&browser(None)).await.unwrap();
        for _ in 0..10 {
            auth.challenge(&browser(None)).await.unwrap();
        }
        let pending: i64 = auth
            .work(|connection, _| {
                connection
                    .query_row(
                        "SELECT count(*) FROM sessions WHERE user_id IS NULL",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(internal)
            })
            .await
            .unwrap();
        assert_eq!(pending, 3);
        assert_eq!(
            auth.login(&browser(Some(&oldest)), "owner", "correct horse battery")
                .await
                .err(),
            Some(AuthError::Forbidden)
        );
        let fresh = auth.challenge(&browser(None)).await.unwrap();
        auth.login(&browser(Some(&fresh)), "owner", "correct horse battery")
            .await
            .unwrap();
        assert!(auth.authenticate(&browser(Some(&signed_in))).await.is_ok());
    }

    /// Minimal external store: a map without expiry or bounds.
    #[derive(Clone, Default)]
    struct MapSessions(Arc<Mutex<std::collections::HashMap<[u8; 32], SessionRecord>>>);

    impl SessionStore for MapSessions {
        fn insert_challenge(
            &self,
            token: TokenDigest,
            csrf: TokenDigest,
            _: Duration,
            _: usize,
        ) -> SessionFuture<'_, ()> {
            let record = SessionRecord {
                csrf,
                user_id: None,
                epoch: 0,
            };
            self.0.lock().unwrap().insert(token.0, record);
            Box::pin(async { Ok(()) })
        }

        fn get(&self, token: TokenDigest) -> SessionFuture<'_, Option<SessionRecord>> {
            let record = self.0.lock().unwrap().get(&token.0).copied();
            Box::pin(async move { Ok(record) })
        }

        fn promote(
            &self,
            challenge: TokenDigest,
            csrf: TokenDigest,
            session: SessionRecord,
            token: TokenDigest,
            _: Duration,
        ) -> SessionFuture<'_, ()> {
            let mut map = self.0.lock().unwrap();
            let outcome = match map.get(&challenge.0) {
                Some(record) if record.user_id.is_none() && record.csrf == csrf => {
                    map.remove(&challenge.0);
                    map.insert(token.0, session);
                    Ok(())
                }
                _ => Err(AuthError::Forbidden),
            };
            Box::pin(async move { outcome })
        }

        fn revoke(&self, token: TokenDigest) -> SessionFuture<'_, ()> {
            self.0.lock().unwrap().remove(&token.0);
            Box::pin(async { Ok(()) })
        }

        fn revoke_user(&self, user_id: i64) -> SessionFuture<'_, ()> {
            self.0
                .lock()
                .unwrap()
                .retain(|_, record| record.user_id != Some(user_id));
            Box::pin(async { Ok(()) })
        }
    }

    /// Each login, session check and capability operation is admitted once,
    /// so it cannot fail with `Busy` halfway (for example after the
    /// challenge was consumed), whichever store holds the sessions.
    #[tokio::test]
    async fn every_operation_takes_one_native_permit() {
        for external in [false, true] {
            let mut config = AuthConfig::loopback_development(":memory:", "http://127.0.0.1:38080");
            config.limits.max_work = 1;
            if external {
                config = config.session_store(MapSessions::default());
            }
            let auth = Auth::open(config).await.unwrap();
            auth.bootstrap_owner("owner", "correct horse battery")
                .await
                .unwrap();
            let taken = || {
                auth.0
                    .store
                    .acquired
                    .load(std::sync::atomic::Ordering::SeqCst)
            };
            let challenge = auth.challenge(&browser(None)).await.unwrap();
            let before = taken();
            let session = auth
                .login(&browser(Some(&challenge)), "owner", "correct horse battery")
                .await
                .unwrap();
            assert_eq!(taken() - before, 1, "login, external={external}");
            let before = taken();
            let principal = auth.authenticate(&browser(Some(&session))).await.unwrap();
            assert_eq!(taken() - before, 1, "authenticate, external={external}");
            let before = taken();
            let mutation = auth
                .authorize_mutation(&browser(Some(&session)))
                .await
                .unwrap();
            assert_eq!(taken() - before, 1, "authorize, external={external}");
            let before = taken();
            auth.posts(&principal, 0).await.unwrap();
            auth.create_draft(&mutation, "title", "body").await.unwrap();
            assert_eq!(taken() - before, 2, "operations, external={external}");
            // Administration, including revocation, is admitted once too.
            let before = taken();
            let editor = auth
                .create_user(&mutation, "editor", "correct horse battery", Role::Editor)
                .await
                .unwrap();
            auth.set_user(&mutation, editor.id, Role::Editor, true)
                .await
                .unwrap();
            auth.set_user(&mutation, editor.id, Role::Owner, false)
                .await
                .unwrap();
            auth.revoke_sessions(&mutation, editor.id).await.unwrap();
            assert_eq!(taken() - before, 4, "administration, external={external}");
            let before = taken();
            auth.logout(&mutation).await.unwrap();
            assert_eq!(taken() - before, 1, "logout, external={external}");
            assert_eq!(
                auth.authenticate(&browser(Some(&session))).await.err(),
                Some(AuthError::Unauthenticated)
            );
        }
    }

    #[test]
    fn digest_equality_is_the_constant_time_comparison() {
        let digest = TokenDigest([3; 32]);
        assert_eq!(digest, TokenDigest([3; 32]));
        assert_ne!(digest, TokenDigest([4; 32]));
        assert_eq!(format!("{digest:?}"), "TokenDigest(..)");
    }

    #[tokio::test]
    async fn secure_cookie_and_loopback_peer_are_explicit() {
        let secure = Auth::open(AuthConfig::secure(":memory:", "https://example.test"))
            .await
            .unwrap();
        let cookie = secure.cookie(&random_token().unwrap(), 60);
        assert!(cookie.starts_with("__Host-fox-session="));
        assert!(cookie.ends_with("; Secure"));
        assert!(!cookie.contains("Domain="));
        let auth = memory_auth().await;
        let request = Request {
            inner: http::Request::new(crate::Bytes::new()),
            params: Default::default(),
            peer_addr: ([192, 0, 2, 1], 38080).into(),
        };
        assert_eq!(auth.peer(&request), Err(AuthError::Forbidden));
    }
}
