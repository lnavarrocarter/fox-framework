//! A [`SessionStore`] for the core `auth` feature over Redis, so several
//! instances share sessions while users and content stay in SQLite.

use crate::{Redis, RedisError, TARGET, record};
use fox_framework::auth::{AuthError, SessionFuture, SessionRecord, SessionStore, TokenDigest};
use redis::Script;
use std::{fmt::Write as _, sync::LazyLock, time::Duration};
use tracing::Instrument;

/// Default bound on live sessions per user; see
/// [`RedisSessionStore::max_sessions_per_user`].
pub const DEFAULT_SESSIONS_PER_USER: usize = 64;

/// Largest accepted [`RedisSessionStore::max_sessions_per_user`].
pub const MAX_SESSIONS_PER_USER: usize = 10_000;

/// How long a promotion is refused after its cleanup ran. Longer than the
/// five-minute challenge lifetime, so a promotion that reaches Redis late
/// (for example buffered across a reconnect) finds the tombstone or no
/// challenge.
const TOMBSTONE_TTL: Duration = Duration::from_secs(600);

// Values are `<csrf digest hex>|` for a pending challenge and
// `<csrf digest hex>|<user id>|<epoch>` for a session. Every key name is a
// hex SHA-256 digest, a user id or `pending`; raw tokens never reach Redis.
//
// Index scores are expiry times from the server clock (`TIME` in the script
// plus the TTL), the same clock that expires the keys themselves (`PX`), so
// pruning by score drops exactly the expired members and `cap` counts and
// evicts only live ones, whatever TTLs are mixed in one index. Redis 7
// freezes the clock while a script runs.
//
// The `#!lua` shebang (Redis 7) makes Redis refuse the scripts that add data
// up front when it is out of memory, instead of failing halfway after
// deleting or consuming something: Lua scripts are not rolled back. The
// scripts that only delete allow running out of memory.

/// Shared helpers, prepended to the scripts that index.
const PRELUDE: &str = r#"
local function now()
  local clock = redis.call('TIME')
  return tonumber(clock[1]) * 1000 + math.floor(tonumber(clock[2]) / 1000)
end
local function cap(index, base, max, clock)
  redis.call('ZREMRANGEBYSCORE', index, '-inf', clock)
  local count = redis.call('ZCARD', index)
  if count >= max then
    local evicted = redis.call('ZPOPMIN', index, count - max + 1)
    for i = 1, #evicted, 2 do
      redis.call('DEL', base .. evicted[i])
    end
  end
end
local function extend(index, ttl)
  if redis.call('PTTL', index) < ttl then
    redis.call('PEXPIRE', index, ttl)
  end
end
"#;

/// KEYS: pending index, challenge key.
/// ARGV: csrf hex, ttl ms, max pending, token hex, token key base.
const INSERT_CHALLENGE: &str = r#"
local clock = now()
cap(KEYS[1], ARGV[5], tonumber(ARGV[3]), clock)
local ttl = tonumber(ARGV[2])
redis.call('SET', KEYS[2], ARGV[1] .. '|', 'PX', ttl)
redis.call('ZADD', KEYS[1], clock + ttl, ARGV[4])
extend(KEYS[1], ttl)
return 1
"#;

/// KEYS: challenge key, session key, pending index, user index, tombstone.
/// ARGV: expected csrf hex, session value, session ttl ms, challenge hex,
/// session hex, max per user, token key base.
const PROMOTE: &str = r#"
if redis.call('EXISTS', KEYS[5]) == 1 then
  return 0
end
local value = redis.call('GET', KEYS[1])
if not value or value ~= ARGV[1] .. '|' then
  return 0
end
redis.call('DEL', KEYS[1])
redis.call('ZREM', KEYS[3], ARGV[4])
local clock = now()
local ttl = tonumber(ARGV[3])
cap(KEYS[4], ARGV[7], tonumber(ARGV[6]), clock)
redis.call('SET', KEYS[2], ARGV[2], 'PX', ttl)
redis.call('ZADD', KEYS[4], clock + ttl, ARGV[5])
extend(KEYS[4], ttl)
return 1
"#;

/// KEYS: token key, pending index. ARGV: token hex, user index base.
const REVOKE: &str = r#"
local value = redis.call('GET', KEYS[1])
redis.call('DEL', KEYS[1])
redis.call('ZREM', KEYS[2], ARGV[1])
if value then
  local user = string.match(value, '^[^|]*|(%-?%d+)|')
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

/// Scripts that add data: refused while Redis is out of memory.
const ADDS: &str = "#!lua\n";
/// Scripts that only delete: allowed while Redis is out of memory.
const DELETES: &str = "#!lua flags=allow-oom\n";

static SCRIPTS: LazyLock<[Script; 4]> = LazyLock::new(|| {
    [
        Script::new(&format!("{ADDS}{PRELUDE}{INSERT_CHALLENGE}")),
        Script::new(&format!("{ADDS}{PRELUDE}{PROMOTE}")),
        Script::new(&format!("{DELETES}{REVOKE}")),
        Script::new(&format!("{DELETES}{REVOKE_USER}")),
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
///   `AuthLimits::pending_challenges` (soonest to expire evicted first);
/// - `u:<user id>`: sorted set of a user's sessions, bounded by
///   [`max_sessions_per_user`](Self::max_sessions_per_user) (soonest to
///   expire evicted first) and used to delete them;
/// - `x:<digest>`: a short-lived tombstone that refuses a promotion after
///   its cleanup ran.
///
/// Requires Redis 7: the scripts declare flags so that Redis refuses them up
/// front when out of memory, and index scores use the server clock.
///
/// Creating a challenge, promoting it to a session (with its full TTL) and
/// revoking run as Lua scripts, so each is atomic: once the promotion has
/// run, nothing else has to succeed for the login. Only revocation and
/// lookups are retried on transport failures; spans (target `fox::redis`)
/// carry no keys. The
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

    fn tombstone(&self, token: &TokenDigest) -> String {
        format!("{}x:{}", self.base, hex(token))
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

impl RedisSessionStore {
    /// `MULTI`: tombstone, delete and unindex a session. Idempotent.
    async fn clean_up(
        &self,
        tombstone: &str,
        session: &str,
        index: &str,
        member: &str,
    ) -> Result<(), RedisError> {
        let span = self.redis.span("SESSION_CLEANUP");
        let manager = self.redis.0.manager.clone();
        let tombstone_ms = TOMBSTONE_TTL.as_millis().to_string();
        let call = self.redis.guarded(true, || {
            let mut manager = manager.clone();
            let mut pipe = redis::pipe();
            pipe.atomic()
                .cmd("SET")
                .arg(tombstone)
                .arg(1)
                .arg("PX")
                .arg(&tombstone_ms)
                .ignore()
                .cmd("DEL")
                .arg(session)
                .ignore()
                .cmd("ZREM")
                .arg(index)
                .arg(member)
                .ignore();
            async move {
                pipe.query_async::<()>(&mut manager)
                    .await
                    .map_err(RedisError::Redis)
            }
        });
        record(&span, call.instrument(span.clone()).await)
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

fn millis(ttl: Duration) -> Result<String, AuthError> {
    match ttl.as_millis() {
        0 => Err(AuthError::InvalidInput),
        ms => Ok(ms.to_string()),
    }
}

fn parse(value: &str) -> Option<SessionRecord> {
    let (csrf, rest) = value.split_once('|')?;
    let csrf = unhex(csrf)?;
    if rest.is_empty() {
        return Some(SessionRecord {
            csrf,
            user_id: None,
            epoch: 0,
        });
    }
    let (user, epoch) = rest.split_once('|')?;
    Some(SessionRecord {
        csrf,
        user_id: Some(user.parse().ok()?),
        epoch: epoch.parse().ok()?,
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
            let session_key = self.token(&token);
            let index = format!("{}{user}", self.users());
            let keys = vec![
                self.token(&challenge),
                session_key.clone(),
                self.pending(),
                index.clone(),
                self.tombstone(&token),
            ];
            let args = vec![
                hex(&csrf),
                format!("{}|{user}|{}", hex(&session.csrf), session.epoch),
                millis(ttl)?,
                hex(&challenge),
                hex(&token),
                self.max_per_user.to_string(),
                self.tokens(),
            ];
            // A bulkhead refusal (`Busy`) happens before the script is sent,
            // so the challenge is still pending. Any other failure is
            // ambiguous: the script may have run (for example a timeout after
            // Redis received it).
            let error = match self.script("SESSION_PROMOTE", 1, false, keys, args).await {
                Ok(1) => return Ok(()),
                Ok(_) => return Err(AuthError::Forbidden),
                Err(AuthError::Busy) => return Err(AuthError::Busy),
                Err(error) => error,
            };
            // The script may still run later, even after this cleanup (a
            // reconnect can replay it after newer commands). One transaction
            // writes a tombstone the script refuses, deletes the session and
            // unindexes it, so the outcome does not depend on the order. If
            // the cleanup fails too, the orphan is inert (its token never
            // reached a browser) and holds one per-user slot until it is
            // evicted or expires. A session the promotion evicted to respect
            // the bound stays gone.
            if self
                .clean_up(&self.tombstone(&token), &session_key, &index, &hex(&token))
                .await
                .is_err()
            {
                tracing::warn!(
                    target: TARGET,
                    "cleanup after a failed session promotion failed; the unused session expires on its own"
                );
            }
            Err(error)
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
        let record = parse(&format!("{}|42|7", hex(&digest))).unwrap();
        assert_eq!((record.user_id, record.epoch), (Some(42), 7));
        let challenge = parse(&format!("{}|", hex(&digest))).unwrap();
        assert_eq!(challenge.user_id, None);
        assert!(parse(&format!("{}|42", hex(&digest))).is_none());
        assert!(parse("zz|1|0").is_none());
        assert!(parse(&hex(&digest)).is_none());
        assert!(millis(Duration::ZERO).is_err());
    }

    #[test]
    fn scripts_count_only_live_members_and_are_refused_when_out_of_memory() {
        // Scores are server expiry times: expired members are pruned exactly
        // before counting, whatever their position in the index.
        assert!(PRELUDE.contains("redis.call('ZREMRANGEBYSCORE', index, '-inf', clock)"));
        for script in [INSERT_CHALLENGE, PROMOTE] {
            assert!(script.contains("cap(KEYS["));
            assert!(script.contains("clock + ttl"));
            assert!(!script.contains("'INCR'"));
        }
        // Flagged scripts: no partial writes under maxmemory.
        assert_eq!(ADDS, "#!lua\n");
        assert!(DELETES.starts_with("#!lua flags=allow-oom"));
        // The promotion refuses a tombstoned session before touching anything.
        let tombstone = PROMOTE.find("EXISTS', KEYS[5]").unwrap();
        assert!(tombstone < PROMOTE.find("'DEL'").unwrap());
        // It writes the full TTL itself: nothing else can fail the login.
        assert!(PROMOTE.contains("redis.call('SET', KEYS[2], ARGV[2], 'PX', ttl)"));
        assert!(REVOKE_USER.contains("redis.call('DEL', KEYS[1])"));
        assert!(TOMBSTONE_TTL > Duration::from_secs(300));
    }
}
