//! Optional native local-user authentication and transactional SQLite content store.
//!
//! See `docs/en/auth.md`. Secrets deliberately do not implement `Debug`.
use crate::Request;
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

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
}

impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            max_work: 4,
            busy_timeout: Duration::from_secs(2),
            session_ttl: Duration::from_secs(8 * 60 * 60),
        }
    }
}

/// Explicit store/origin configuration; does not expose its path through `Debug`.
pub struct AuthConfig {
    path: PathBuf,
    origin: String,
    development: bool,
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
}

struct Inner {
    store: Store,
    capacity: Arc<Semaphore>,
    config: AuthConfig,
}

/// Cloneable, owned native adapter. No global connection, implicit user or logger.
#[derive(Clone)]
pub struct Auth(Arc<Inner>);

/// Opaque authenticated session capability, tied to its originating store.
///
/// The user snapshot is for presentation only; operations reload current state.
pub struct Principal {
    token: [u8; 32],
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
                1 => {}
                _ => return Err(AuthError::Schema),
            }
            verify_schema(&tx)?;
            tx.commit().map_err(|_| AuthError::Internal)?;
            let dummy_password = hash_password(&random_token()?)?;
            Ok(Self(Arc::new(Inner {
                store: Store {
                    connection: Mutex::new(connection),
                    dummy_password,
                },
                capacity: Arc::new(Semaphore::new(config.limits.max_work)),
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
        let permit = self
            .0
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| AuthError::Busy)?;
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || {
            // The permit lives in the native closure, even if its async waiter is dropped.
            let _permit = permit;
            let mut connection = inner
                .store
                .connection
                .lock()
                .map_err(|_| AuthError::Internal)?;
            operation(&mut connection, &inner.store.dummy_password)
        })
        .await
        .map_err(|_| AuthError::Internal)?
    }

    /// Explicit, atomic first-owner bootstrap. Refuses any nonempty user table.
    ///
    /// Read the password from a protected input channel, never argv or a log.
    pub async fn bootstrap_owner(&self, name: &str, password: &str) -> Result<User> {
        validate_user(name, password)?;
        let (name, password) = (name.to_owned(), password.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let count: i64 = tx
                .query_row("SELECT count(*) FROM users", [], |row| row.get(0))
                .map_err(internal)?;
            if count != 0 {
                return Err(AuthError::Conflict);
            }
            let hash = hash_password(&password)?;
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

    fn token(&self, request: &Request) -> Result<[u8; 32]> {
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

    fn csrf(&self, request: &Request) -> Result<[u8; 32]> {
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
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let now = now()?;
            tx.execute("DELETE FROM sessions WHERE expires<=?1", [now])
                .map_err(internal)?;
            // A finite store bound also limits unauthenticated challenge growth.
            let count: i64 = tx
                .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
                .map_err(internal)?;
            if count >= 10_000 {
                return Err(AuthError::Busy);
            }
            tx.execute(
                "INSERT INTO sessions(token,csrf,expires) VALUES(?1,?2,?3)",
                params![token_hash.as_slice(), csrf_hash.as_slice(), now + 300],
            )
            .map_err(internal)?;
            tx.commit().map_err(internal)?;
            Ok(())
        })
        .await?;
        Ok(Session {
            cookie: self.cookie(&token, 300),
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
        let (name, password) = (name.to_owned(), password.to_owned());
        let token = random_token()?;
        let csrf = random_token()?;
        let (new_token, new_csrf) = (digest(&token), digest(&csrf));
        let ttl = self.0.config.limits.session_ttl.as_secs();
        let user = self
            .work(move |connection, dummy| {
                let tx = transaction(connection)?;
                check_csrf(&tx, &old_token, &csrf_hash)?;
                let anonymous: bool = tx
                    .query_row(
                        "SELECT user_id IS NULL FROM sessions WHERE token=?1",
                        [old_token.as_slice()],
                        |row| row.get(0),
                    )
                    .map_err(internal)?;
                if !anonymous {
                    return Err(AuthError::Forbidden);
                }
                let record = tx
                    .query_row(
                        "SELECT id,name,role,disabled,password FROM users WHERE name=?1",
                        [&name],
                        |row| Ok((read_user(row)?, row.get::<_, String>(4)?)),
                    )
                    .optional()
                    .map_err(internal)?;
                let hash = record.as_ref().map_or(dummy, |(_, hash)| hash.as_str());
                let parsed = PasswordHash::new(hash).map_err(|_| AuthError::Internal)?;
                let verified = Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok();
                let user = match record {
                    Some((user, _)) if verified && !user.disabled => user,
                    _ => return Err(AuthError::BadCredentials),
                };
                tx.execute(
                    "DELETE FROM sessions WHERE token=?1",
                    [old_token.as_slice()],
                )
                .map_err(internal)?;
                tx.execute(
                    "INSERT INTO sessions(token,csrf,user_id,expires) VALUES(?1,?2,?3,?4)",
                    params![
                        new_token.as_slice(),
                        new_csrf.as_slice(),
                        user.id,
                        now()? + ttl as i64
                    ],
                )
                .map_err(internal)?;
                tx.commit().map_err(internal)?;
                Ok(user)
            })
            .await?;
        Ok(Session {
            cookie: self.cookie(&token, ttl),
            csrf,
            user: Some(user),
        })
    }

    /// Authenticate a cookie against the current session and enabled user.
    pub async fn authenticate(&self, request: &Request) -> Result<Principal> {
        let token = self.token(request)?;
        let user = self
            .work(move |connection, _| {
                let tx = connection.transaction().map_err(internal)?;
                current_user(&tx, &token)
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
        let user = self
            .work(move |connection, _| {
                let tx = connection.transaction().map_err(internal)?;
                check_csrf(&tx, &token, &csrf)?;
                current_user(&tx, &token)
            })
            .await?;
        Ok(Mutation(Principal {
            token,
            store: self.0.clone(),
            user,
        }))
    }

    fn key(&self, principal: &Principal) -> Result<[u8; 32]> {
        if !Arc::ptr_eq(&self.0, &principal.store) {
            return Err(AuthError::Unauthenticated);
        }
        Ok(principal.token)
    }

    /// Revoke this session transactionally and return its clearing Set-Cookie.
    pub async fn logout(&self, mutation: &Mutation) -> Result<String> {
        let token = self.key(&mutation.0)?;
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            current_user(&tx, &token)?;
            tx.execute("DELETE FROM sessions WHERE token=?1", [token.as_slice()])
                .map_err(internal)?;
            tx.commit().map_err(internal)
        })
        .await?;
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
        let token = self.key(&mutation.0)?;
        validate_user(name, password)?;
        let (name, password) = (name.to_owned(), password.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, &token)?)?;
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE name=?1)",
                    [&name],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if exists {
                return Err(AuthError::Conflict);
            }
            let hash = hash_password(&password)?;
            tx.execute(
                "INSERT INTO users(name,password,role) VALUES(?1,?2,?3)",
                params![name, hash, role.as_str()],
            )
            .map_err(internal)?;
            let user = User {
                id: tx.last_insert_rowid(),
                name,
                role,
                disabled: false,
            };
            tx.commit().map_err(internal)?;
            Ok(user)
        })
        .await
    }

    /// Owner-only role/disable update; refuses to remove the last enabled owner.
    ///
    /// Disabling revokes all target sessions; role changes affect every next operation.
    pub async fn set_user(
        &self,
        mutation: &Mutation,
        user_id: i64,
        role: Role,
        disabled: bool,
    ) -> Result<()> {
        let token = self.key(&mutation.0)?;
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, &token)?)?;
            let user = tx
                .query_row(
                    "SELECT id,name,role,disabled FROM users WHERE id=?1",
                    [user_id],
                    read_user,
                )
                .optional()
                .map_err(internal)?
                .ok_or(AuthError::NotFound)?;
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
            if disabled {
                tx.execute("DELETE FROM sessions WHERE user_id=?1", [user_id])
                    .map_err(internal)?;
            }
            tx.commit().map_err(internal)
        })
        .await
    }

    /// Owner-only revocation of every session belonging to a user.
    pub async fn revoke_sessions(&self, mutation: &Mutation, user_id: i64) -> Result<()> {
        let token = self.key(&mutation.0)?;
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, &token)?)?;
            tx.execute("DELETE FROM sessions WHERE user_id=?1", [user_id])
                .map_err(internal)?;
            tx.commit().map_err(internal)
        })
        .await
    }

    /// List at most 200 users for an owner, after an exclusive identifier cursor.
    pub async fn users(&self, principal: &Principal, after: i64) -> Result<Vec<User>> {
        let token = self.key(principal)?;
        self.work(move |connection, _| {
            let tx = connection.transaction().map_err(internal)?;
            require_owner(&current_user(&tx, &token)?)?;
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
        let token = self.key(&mutation.0)?;
        let (title, body) = (title.to_owned(), body.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let user = current_user(&tx, &token)?;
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
        let token = self.key(&mutation.0)?;
        let (title, body) = (title.to_owned(), body.to_owned());
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            let user = current_user(&tx, &token)?;
            let mut post = get_post(&tx, id)?;
            if user.role == Role::Reader || (user.role != Role::Owner && user.id != post.author_id)
            {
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
        let token = self.key(&mutation.0)?;
        self.work(move |connection, _| {
            let tx = transaction(connection)?;
            require_owner(&current_user(&tx, &token)?)?;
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
        let token = self.key(principal)?;
        self.work(move |connection, _| {
            let tx = connection.transaction().map_err(internal)?;
            let user = current_user(&tx, &token)?;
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

fn verify_schema(tx: &Transaction<'_>) -> Result<()> {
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
    for (name, expected) in ["users", "sessions", "posts"]
        .into_iter()
        .zip(SCHEMA.split(';').map(str::trim))
    {
        let actual: String = tx
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .map_err(|_| AuthError::Schema)?;
        if actual != expected {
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

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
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
    let salt = SaltString::encode_b64(&random_bytes()?).map_err(|_| AuthError::Internal)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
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

fn check_csrf(tx: &Transaction<'_>, token: &[u8; 32], csrf: &[u8; 32]) -> Result<()> {
    let expected: Option<Vec<u8>> = tx
        .query_row(
            "SELECT csrf FROM sessions WHERE token=?1 AND expires>?2",
            params![token.as_slice(), now()?],
            |row| row.get(0),
        )
        .optional()
        .map_err(internal)?;
    if !expected.is_some_and(|expected| bool::from(expected.as_slice().ct_eq(csrf))) {
        return Err(AuthError::Forbidden);
    }
    Ok(())
}

fn current_user(tx: &Transaction<'_>, token: &[u8; 32]) -> Result<User> {
    tx.query_row(
        "SELECT u.id,u.name,u.role,u.disabled FROM users u JOIN sessions s ON s.user_id=u.id
         WHERE s.token=?1 AND s.expires>?2 AND u.disabled=0",
        params![token.as_slice(), now()?],
        read_user,
    )
    .optional()
    .map_err(internal)?
    .ok_or(AuthError::Unauthenticated)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    params![token.as_slice(), user_id, now()? + 300],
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
