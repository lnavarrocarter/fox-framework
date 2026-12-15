//! A [`SessionStore`] for the core `auth` feature over Redis, so several
//! instances share sessions while users and content stay in SQLite.

use crate::{Redis, RedisError, record};
use fox_framework::auth::{AuthError, SessionFuture, SessionRecord, SessionStore, TokenDigest};
use redis::Script;
use std::{
    fmt::Write as _,
    sync::LazyLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tracing::Instrument;

/// Default bound on live sessions per user; see
/// [`RedisSessionStore::max_sessions_per_user`].
pub const DEFAULT_SESSIONS_PER_USER: usize = 64;

/// Largest accepted [`RedisSessionStore::max_sessions_per_user`].
pub const MAX_SESSIONS_PER_USER: usize = 10_000;

// Values are `<csrf digest hex>|<user id>`, with an empty user id for a
// pending challenge. Every key name is a hex SHA-256 digest or a user id;
// raw tokens never reach Redis. The client passes the current time: scripts
// that call `TIME` before writing need Redis 5 or later, and index scores
// only order and prune entries (expiry itself is each key's `PX`).

/// KEYS: pending index, challenge key.
/// ARGV: csrf hex, ttl ms, max pending, token hex, token key base, now ms.
const INSERT_CHALLENGE: &str = r#"
local now = tonumber(ARGV[6])
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now)
local max = tonumber(ARGV[3])
local count = redis.call('ZCARD', KEYS[1])
if count >= max then
  local evicted = redis.call('ZPOPMIN', KEYS[1], count - max + 1)
  for i = 1, #evicted, 2 do
    redis.call('DEL', ARGV[5] .. evicted[i])
  end
end
local ttl = tonumber(ARGV[2])
redis.call('SET', KEYS[2], ARGV[1] .. '|', 'PX', ttl)
redis.call('ZADD', KEYS[1], now + ttl, ARGV[4])
redis.call('PEXPIRE', KEYS[1], ttl)
return 1
"#;

/// KEYS: challenge key, session key, pending index, user index.
/// ARGV: expected csrf hex, session value, ttl ms, challenge hex,
/// session hex, max per user, token key base, now ms.
const PROMOTE: &str = r#"
local value = redis.call('GET', KEYS[1])
if not value or value ~= ARGV[1] .. '|' then
  return 0
end
redis.call('DEL', KEYS[1])
redis.call('ZREM', KEYS[3], ARGV[4])
local now = tonumber(ARGV[8])
local ttl = tonumber(ARGV[3])
redis.call('ZREMRANGEBYSCORE', KEYS[4], '-inf', now)
local max = tonumber(ARGV[6])
local count = redis.call('ZCARD', KEYS[4])
if count >= max then
  local evicted = redis.call('ZPOPMIN', KEYS[4], count - max + 1)
  for i = 1, #evicted, 2 do
    redis.call('DEL', ARGV[7] .. evicted[i])
  end
end
redis.call('SET', KEYS[2], ARGV[2], 'PX', ttl)
redis.call('ZADD', KEYS[4], now + ttl, ARGV[5])
local last = redis.call('ZRANGE', KEYS[4], -1, -1, 'WITHSCORES')
redis.call('PEXPIREAT', KEYS[4], tonumber(last[2]))
return 1
"#;

/// KEYS: token key, pending index. ARGV: token hex, user index base.
const REVOKE: &str = r#"
local value = redis.call('GET', KEYS[1])
redis.call('DEL', KEYS[1])
redis.call('ZREM', KEYS[2], ARGV[1])
if value then
  local user = string.match(value, '|(%-?%d+)$')
  if user then
    redis.call('ZREM', ARGV[2] .. user, ARGV[1])
  end
end
return 1
"#;

/// KEYS: user index. ARGV: token key base.
const REVOKE_USER: &str = r#"
local members = redis.call('ZRANGE', KEYS[1], 0, -1)
for _, member in ipairs(members) do
  redis.call('DEL', ARGV[1] .. member)
end
redis.call('DEL', KEYS[1])
return #members
"#;

static SCRIPTS: LazyLock<[Script; 4]> = LazyLock::new(|| {
    [
        Script::new(INSERT_CHALLENGE),
        Script::new(PROMOTE),
        Script::new(REVOKE),
        Script::new(REVOKE_USER),
    ]
});

/// Sessions and login challenges for `fox_framework::auth` in Redis.
///
/// Plug it in with `AuthConfig::session_store`; users, roles and content
/// stay in the SQLite database, and every request still reloads the user
/// from it. Keys live under `{key_prefix}s:{namespace}:` and name only
/// SHA-256 digests of tokens (as hex) and numeric user ids:
///
/// - `t:<digest>`: one session or challenge, expiring with Redis `PX`;
/// - `pending`: sorted set of pending challenges, bounded by
///   `AuthLimits::pending_challenges` (oldest evicted first);
/// - `u:<user id>`: sorted set of a user's sessions, bounded by
///   [`max_sessions_per_user`](Self::max_sessions_per_user) (oldest evicted
///   first) and used by revocation.
///
/// Creating a challenge, promoting it to a session and revoking run as Lua
/// scripts, so each is atomic. Only revocation and lookups are retried on
/// transport failures; spans (target `fox::redis`) carry no keys. The
/// scripts touch keys they derive from their arguments, so the store needs a
/// single Redis primary (standalone or Sentinel), not Redis Cluster.
///
/// ```no_run
/// use fox_framework::auth::{Auth, AuthConfig};
/// use fox_redis::{Redis, RedisConfig, RedisSessionStore};
///
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// let redis = Redis::connect(RedisConfig::new("redis://127.0.0.1:6379", "app:")).await?;
/// let config = AuthConfig::secure("data/app.sqlite", "https://example.com")
///     .session_store(RedisSessionStore::new(redis, "auth")?);
/// let auth = Auth::open(config).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct RedisSessionStore {
    redis: Redis,
    base: String,
    max_per_user: usize,
}

impl RedisSessionStore {
    /// A store under `namespace`, inside the client's key prefix.
    pub fn new(redis: Redis, namespace: &str) -> Result<Self, RedisError> {
        if namespace.contains(['{', '}']) {
            return Err(RedisError::Config(
                "session namespaces must not contain '{' or '}'",
            ));
        }
        let base = format!("{}:", redis.namespaced("s:", namespace)?);
        Ok(Self {
            redis,
            base,
            max_per_user: DEFAULT_SESSIONS_PER_USER,
        })
    }

    /// Keep at most `max` live sessions per user (default
    /// [`DEFAULT_SESSIONS_PER_USER`]); signing in once more ends the oldest.
    /// The SQLite default store has no such bound.
    pub fn max_sessions_per_user(mut self, max: usize) -> Result<Self, RedisError> {
        if !(1..=MAX_SESSIONS_PER_USER).contains(&max) {
            return Err(RedisError::Config("max_sessions_per_user must be 1-10000"));
        }
        self.max_per_user = max;
        Ok(self)
    }

    fn tokens(&self) -> String {
        format!("{}t:", self.base)
    }

    fn token(&self, token: &TokenDigest) -> String {
        format!("{}{}", self.tokens(), hex(token))
    }

    fn pending(&self) -> String {
        format!("{}pending", self.base)
    }

    fn users(&self) -> String {
        format!("{}u:", self.base)
    }

    async fn script(
        &self,
        operation: &'static str,
        script: usize,
        idempotent: bool,
        keys: Vec<String>,
        args: Vec<String>,
    ) -> Result<i64, AuthError> {
        let span = self.redis.span(operation);
        let manager = self.redis.0.manager.clone();
        let call = self.redis.guarded(idempotent, || {
            let mut manager = manager.clone();
            let mut invocation = SCRIPTS[script].prepare_invoke();
            for key in &keys {
                invocation.key(key);
            }
            for arg in &args {
                invocation.arg(arg);
            }
            async move {
                invocation
                    .invoke_async::<i64>(&mut manager)
                    .await
                    .map_err(RedisError::Redis)
            }
        });
        record(&span, call.instrument(span.clone()).await).map_err(auth_error)
    }
}

fn auth_error(error: RedisError) -> AuthError {
    match error {
        RedisError::Overloaded => AuthError::Busy,
        _ => AuthError::Internal,
    }
}

fn hex(digest: &TokenDigest) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest.as_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<TokenDigest> {
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(TokenDigest::from_bytes(bytes))
}

fn now_ms() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
        .to_string()
}

fn millis(ttl: Duration) -> Result<String, AuthError> {
    match ttl.as_millis() {
        0 => Err(AuthError::InvalidInput),
        ms => Ok(ms.to_string()),
    }
}

fn parse(value: &str) -> Option<SessionRecord> {
    let (csrf, user) = value.split_once('|')?;
    Some(SessionRecord {
        csrf: unhex(csrf)?,
        user_id: if user.is_empty() {
            None
        } else {
            Some(user.parse().ok()?)
        },
    })
}

impl SessionStore for RedisSessionStore {
    fn insert_challenge(
        &self,
        token: TokenDigest,
        csrf: TokenDigest,
        ttl: Duration,
        max_pending: usize,
    ) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            let keys = vec![self.pending(), self.token(&token)];
            let args = vec![
                hex(&csrf),
                millis(ttl)?,
                max_pending.max(1).to_string(),
                hex(&token),
                self.tokens(),
                now_ms(),
            ];
            self.script("SESSION_CHALLENGE", 0, false, keys, args)
                .await
                .map(drop)
        })
    }

    fn get(&self, token: TokenDigest) -> SessionFuture<'_, Option<SessionRecord>> {
        Box::pin(async move {
            let key = self.token(&token);
            let value: Option<String> = self
                .redis
                .run("SESSION_GET", true, redis::cmd("GET").arg(&key))
                .await
                .map_err(auth_error)?;
            match value {
                None => Ok(None),
                // A value this store did not write is a corrupted store.
                Some(value) => parse(&value).map(Some).ok_or(AuthError::Internal),
            }
        })
    }

    fn promote(
        &self,
        challenge: TokenDigest,
        csrf: TokenDigest,
        session: SessionRecord,
        token: TokenDigest,
        ttl: Duration,
    ) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            let user = session.user_id.ok_or(AuthError::InvalidInput)?;
            let keys = vec![
                self.token(&challenge),
                self.token(&token),
                self.pending(),
                format!("{}{user}", self.users()),
            ];
            let args = vec![
                hex(&csrf),
                format!("{}|{user}", hex(&session.csrf)),
                millis(ttl)?,
                hex(&challenge),
                hex(&token),
                self.max_per_user.to_string(),
                self.tokens(),
                now_ms(),
            ];
            match self.script("SESSION_PROMOTE", 1, false, keys, args).await {
                Ok(1) => Ok(()),
                Ok(_) => Err(AuthError::Forbidden),
                Err(error) => {
                    // The script is not retried, but it may still have run
                    // (for example a timeout after Redis received it). Redis
                    // runs commands on one connection in order, so deleting
                    // the new session now leaves no orphan behind. Plain
                    // commands, so a cold script cache cannot drop it.
                    let session_key = self.token(&token);
                    let index = format!("{}{user}", self.users());
                    let _: Result<i64, _> = self
                        .redis
                        .run("DEL", true, redis::cmd("DEL").arg(&session_key))
                        .await;
                    let _: Result<i64, _> = self
                        .redis
                        .run(
                            "ZREM",
                            true,
                            redis::cmd("ZREM").arg(&index).arg(hex(&token)),
                        )
                        .await;
                    Err(error)
                }
            }
        })
    }

    fn revoke(&self, token: TokenDigest) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            let keys = vec![self.token(&token), self.pending()];
            let args = vec![hex(&token), self.users()];
            self.script("SESSION_REVOKE", 2, true, keys, args)
                .await
                .map(drop)
        })
    }

    fn revoke_user(&self, user_id: i64) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            let keys = vec![format!("{}{user_id}", self.users())];
            let args = vec![self.tokens()];
            self.script("SESSION_REVOKE_USER", 3, true, keys, args)
                .await
                .map(drop)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_and_reject_garbage() {
        let digest = TokenDigest::from_bytes([0xab; 32]);
        assert_eq!(unhex(&hex(&digest)), Some(digest));
        let record = parse(&format!("{}|42", hex(&digest))).unwrap();
        assert_eq!(record.user_id, Some(42));
        assert_eq!(parse(&format!("{}|", hex(&digest))).unwrap().user_id, None);
        assert!(parse("zz|1").is_none());
        assert!(parse(&hex(&digest)).is_none());
        assert!(millis(Duration::ZERO).is_err());
    }

    #[test]
    fn scripts_bound_their_indexes() {
        assert!(INSERT_CHALLENGE.contains("ZPOPMIN"));
        assert!(PROMOTE.contains("ZPOPMIN"));
        assert!(PROMOTE.contains("PEXPIREAT"));
        assert!(REVOKE_USER.contains("redis.call('DEL', KEYS[1])"));
    }

    #[test]
    fn scripts_take_the_time_from_the_client() {
        // `TIME` followed by writes is refused before Redis 5.
        for script in [INSERT_CHALLENGE, PROMOTE, REVOKE, REVOKE_USER] {
            assert!(!script.contains("'TIME'"));
        }
        assert!(INSERT_CHALLENGE.contains("tonumber(ARGV[6])"));
        assert!(PROMOTE.contains("tonumber(ARGV[8])"));
    }
}
