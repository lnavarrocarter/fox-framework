//! `auth::SessionStore`: the shared conformance suite against the SQLite
//! default and a minimal in-memory store plugged in through
//! `AuthConfig::session_store`.
#![cfg(feature = "auth")]

#[path = "support/session_conformance.rs"]
mod conformance;

use fox_framework::auth::{
    AuthConfig, AuthError, SessionFuture, SessionRecord, SessionStore, TokenDigest,
};
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Entries = HashMap<[u8; 32], (SessionRecord, Instant, u64)>;

/// Reference implementation of the trait contract, kept deliberately small.
#[derive(Clone, Default)]
struct MemorySessions(Arc<Mutex<Entries>>);

impl MemorySessions {
    fn locked<T>(&self, operation: impl FnOnce(&mut Entries) -> T) -> Result<T, AuthError> {
        let mut map = self.0.lock().map_err(|_| AuthError::Internal)?;
        let now = Instant::now();
        map.retain(|_, (_, expires, _)| *expires > now);
        Ok(operation(&mut map))
    }
}

static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl SessionStore for MemorySessions {
    fn insert_challenge(
        &self,
        token: TokenDigest,
        csrf: TokenDigest,
        ttl: Duration,
        max_pending: usize,
    ) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            self.locked(|map| {
                let mut pending: Vec<_> = map
                    .iter()
                    .filter(|(_, (record, _, _))| record.user_id.is_none())
                    .map(|(key, (_, _, order))| (*order, *key))
                    .collect();
                pending.sort();
                let excess = (pending.len() + 1).saturating_sub(max_pending);
                for (_, key) in pending.into_iter().take(excess) {
                    map.remove(&key);
                }
                let order = ORDER.fetch_add(1, Ordering::Relaxed);
                let record = SessionRecord {
                    csrf,
                    user_id: None,
                    epoch: 0,
                };
                map.insert(*token.as_bytes(), (record, Instant::now() + ttl, order));
            })
        })
    }

    fn get(&self, token: TokenDigest) -> SessionFuture<'_, Option<SessionRecord>> {
        Box::pin(async move { self.locked(|map| map.get(token.as_bytes()).map(|entry| entry.0)) })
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
            self.locked(|map| {
                match map.get(challenge.as_bytes()) {
                    Some((record, _, _))
                        if record.user_id.is_none() && record.csrf.ct_eq(&csrf) => {}
                    _ => return Err(AuthError::Forbidden),
                }
                map.remove(challenge.as_bytes());
                map.insert(*token.as_bytes(), (session, Instant::now() + ttl, 0));
                Ok(())
            })?
        })
    }

    fn revoke(&self, token: TokenDigest) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            self.locked(|map| {
                map.remove(token.as_bytes());
            })
        })
    }

    fn revoke_user(&self, user_id: i64) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            self.locked(|map| map.retain(|_, (record, _, _)| record.user_id != Some(user_id)))
        })
    }
}

struct Database(PathBuf);

impl Drop for Database {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn the_sqlite_default_passes_the_session_store_conformance_suite() {
    std::fs::create_dir_all("target/auth-tests").unwrap();
    let databases = Mutex::new(Vec::new());
    conformance::run_all(|limits| {
        // A file database per case: the default store shares it with users.
        let path = PathBuf::from(format!(
            "target/auth-tests/sessions-{}-{}.sqlite",
            std::process::id(),
            ORDER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut config = AuthConfig::loopback_development(&path, conformance::ORIGIN);
        config.limits = limits;
        databases.lock().unwrap().push(Database(path));
        async move { config }
    })
    .await;
}

#[tokio::test]
async fn a_custom_store_plugs_in_and_passes_the_suite() {
    let store = MemorySessions::default();
    let seen = store.clone();
    conformance::run_all(|limits| {
        let config = conformance::memory_config(limits).session_store(MemorySessions::default());
        async move { config }
    })
    .await;
    // The plugged-in store, not SQLite, holds the sessions.
    let h = conformance::Harness::open(
        conformance::memory_config(Default::default()).session_store(store),
    )
    .await;
    let session = h.login("owner").await;
    assert_eq!(seen.0.lock().unwrap().len(), 1);
    assert_eq!(h.whoami(&session).await.body["name"], "owner");
}

#[test]
fn token_digests_do_not_print_their_bytes() {
    let digest = TokenDigest::from_bytes([7; 32]);
    assert_eq!(format!("{digest:?}"), "TokenDigest(..)");
    assert!(digest.ct_eq(&TokenDigest::from_bytes([7; 32])));
    assert!(!digest.ct_eq(&TokenDigest::from_bytes([8; 32])));
}

/// `MemorySessions` whose `revoke_user` can fail or never finish.
#[derive(Clone, Default)]
struct Hooked {
    inner: MemorySessions,
    failing: Arc<AtomicBool>,
    hanging: Arc<AtomicBool>,
}

impl SessionStore for Hooked {
    fn insert_challenge(
        &self,
        token: TokenDigest,
        csrf: TokenDigest,
        ttl: Duration,
        max_pending: usize,
    ) -> SessionFuture<'_, ()> {
        self.inner.insert_challenge(token, csrf, ttl, max_pending)
    }

    fn get(&self, token: TokenDigest) -> SessionFuture<'_, Option<SessionRecord>> {
        self.inner.get(token)
    }

    fn promote(
        &self,
        challenge: TokenDigest,
        csrf: TokenDigest,
        session: SessionRecord,
        token: TokenDigest,
        ttl: Duration,
    ) -> SessionFuture<'_, ()> {
        self.inner.promote(challenge, csrf, session, token, ttl)
    }

    fn revoke(&self, token: TokenDigest) -> SessionFuture<'_, ()> {
        self.inner.revoke(token)
    }

    fn revoke_user(&self, user_id: i64) -> SessionFuture<'_, ()> {
        Box::pin(async move {
            if self.hanging.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if self.failing.load(Ordering::SeqCst) {
                return Err(AuthError::Internal);
            }
            self.inner.revoke_user(user_id).await
        })
    }
}

async fn hooked() -> (Hooked, conformance::Harness, conformance::Browser, i64) {
    let store = Hooked::default();
    let h = conformance::Harness::open(
        conformance::memory_config(Default::default()).session_store(store.clone()),
    )
    .await;
    let owner = h.login("owner").await;
    let created = h
        .call("create_user", json!({"name": "editor"}), Some(&owner))
        .await;
    let id = created.body["id"].as_i64().unwrap();
    (store, h, owner, id)
}

async fn set_user(
    h: &conformance::Harness,
    owner: &conformance::Browser,
    id: i64,
    role: &str,
    disabled: bool,
) -> conformance::Reply {
    let data = json!({"id": id, "role": role, "disabled": disabled});
    h.call("set_user", data, Some(owner)).await
}

/// The digest `Auth` stores for a raw cookie or CSRF token.
fn digest_of(raw: &str) -> TokenDigest {
    use sha2::Digest as _;
    TokenDigest::from_bytes(sha2::Sha256::digest(raw.as_bytes()).into())
}

fn cookie_token(browser: &conformance::Browser) -> &str {
    browser.cookie.split_once('=').unwrap().1
}

fn raw_token(byte: u8) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([byte; 32])
}

/// Store a session directly, as a login that verified its password earlier
/// would, and return the browser that uses it.
async fn planted(store: &Hooked, record: SessionRecord, byte: u8) -> conformance::Browser {
    let (token, csrf) = (raw_token(byte), raw_token(byte + 100));
    let challenge = TokenDigest::from_bytes([byte; 32]);
    let ttl = Duration::from_secs(60);
    store
        .insert_challenge(challenge, digest_of("challenge"), ttl, 100)
        .await
        .unwrap();
    let session = SessionRecord {
        csrf: digest_of(&csrf),
        ..record
    };
    store
        .promote(
            challenge,
            digest_of("challenge"),
            session,
            digest_of(&token),
            ttl,
        )
        .await
        .unwrap();
    conformance::Browser {
        cookie: format!("fox-dev-session={token}"),
        csrf,
    }
}

#[tokio::test]
async fn revocation_holds_when_the_store_cleanup_fails() {
    let (store, h, owner, id) = hooked().await;
    let editor = h.login("editor").await;
    store.failing.store(true, Ordering::SeqCst);
    // The owner sees success: the account is disabled and its sessions are
    // revoked in SQLite even though the store still holds them.
    assert_eq!(set_user(&h, &owner, id, "editor", true).await.status, 200);
    let left = store.get(digest_of(cookie_token(&editor))).await.unwrap();
    assert!(left.is_some(), "the cleanup really failed");
    assert_eq!(h.whoami(&editor).await.error(), Some("Unauthenticated"));
    assert_eq!(set_user(&h, &owner, id, "editor", false).await.status, 200);
    assert_eq!(h.whoami(&editor).await.error(), Some("Unauthenticated"));
    // revoke_sessions too, and the account itself still works.
    let again = h.login("editor").await;
    let revoked = h.call("revoke", json!({"id": id}), Some(&owner)).await;
    assert_eq!(revoked.status, 200);
    assert_eq!(h.whoami(&again).await.error(), Some("Unauthenticated"));
    let fresh = h.login("editor").await;
    assert_eq!(h.whoami(&fresh).await.body["name"], "editor");
}

#[tokio::test]
async fn a_session_promoted_while_the_account_was_disabled_stays_refused() {
    let (store, h, owner, id) = hooked().await;
    let editor = h.login("editor").await;
    let record = store
        .get(digest_of(cookie_token(&editor)))
        .await
        .unwrap()
        .unwrap();
    // Control: a planted session with the current epoch is accepted.
    let current = planted(&store, record, 1).await;
    assert_eq!(h.whoami(&current).await.body["name"], "editor");
    assert_eq!(set_user(&h, &owner, id, "editor", true).await.status, 200);
    // A login that read the account before it was disabled promotes now.
    let racing = planted(&store, record, 2).await;
    assert_eq!(set_user(&h, &owner, id, "editor", false).await.status, 200);
    for session in [&editor, &current, &racing] {
        assert_eq!(h.whoami(session).await.error(), Some("Unauthenticated"));
    }
}

#[tokio::test]
async fn cancelling_set_user_after_its_commit_still_revokes() {
    let (store, h, owner, id) = hooked().await;
    let editor = h.login("editor").await;
    let record = store
        .get(digest_of(cookie_token(&editor)))
        .await
        .unwrap()
        .unwrap();
    store.hanging.store(true, Ordering::SeqCst);
    let disable = set_user(&h, &owner, id, "editor", true);
    let cancelled = tokio::time::timeout(Duration::from_millis(500), disable).await;
    assert!(cancelled.is_err(), "the cleanup was still pending");
    // Nothing was deleted from the store, a racing login promotes now, and
    // the store keeps failing while the account is enabled again.
    let racing = planted(&store, record, 3).await;
    store.hanging.store(false, Ordering::SeqCst);
    store.failing.store(true, Ordering::SeqCst);
    assert_eq!(h.whoami(&editor).await.error(), Some("Unauthenticated"));
    assert_eq!(set_user(&h, &owner, id, "editor", false).await.status, 200);
    for session in [&editor, &racing] {
        assert_eq!(h.whoami(session).await.error(), Some("Unauthenticated"));
    }
}

#[tokio::test]
async fn owner_changes_with_a_failing_store_keep_an_enabled_owner() {
    let (store, h, owner, id) = hooked().await;
    store.failing.store(true, Ordering::SeqCst);
    assert_eq!(set_user(&h, &owner, id, "owner", true).await.status, 200);
    assert_eq!(set_user(&h, &owner, id, "owner", false).await.status, 200);
    // The second owner is enabled, so the first may step down...
    assert_eq!(set_user(&h, &owner, 1, "editor", false).await.status, 200);
    let create = json!({"name": "third"});
    let refused = h.call("create_user", create.clone(), Some(&owner)).await;
    assert_eq!(refused.error(), Some("Forbidden"));
    // ...and the new one is the last enabled owner, who cannot.
    let second = h.login("editor").await;
    assert_eq!(
        h.call("create_user", create, Some(&second)).await.status,
        200
    );
    let last = set_user(&h, &second, id, "editor", false).await;
    assert_eq!(last.error(), Some("Conflict"));
}

#[tokio::test]
async fn going_back_to_the_default_store_revives_no_session() {
    std::fs::create_dir_all("target/auth-tests").unwrap();
    let path = PathBuf::from(format!(
        "target/auth-tests/switch-{}-{}.sqlite",
        std::process::id(),
        ORDER.fetch_add(1, Ordering::Relaxed)
    ));
    let _database = Database(path.clone());
    let config = || AuthConfig::loopback_development(&path, conformance::ORIGIN);
    let sqlite = conformance::Harness::open(config()).await;
    let session = sqlite.login("owner").await;
    assert_eq!(sqlite.whoami(&session).await.body["name"], "owner");
    drop(sqlite);
    let version = || -> i64 {
        rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    };
    // The default store keeps schema 1, which older releases can open.
    assert_eq!(version(), 1);
    // Switching to another store migrates the schema and clears the rows.
    let external =
        conformance::Harness::open(config().session_store(MemorySessions::default())).await;
    assert_eq!(
        external.whoami(&session).await.error(),
        Some("Unauthenticated")
    );
    drop(external);
    assert_eq!(version(), 2);
    let back = conformance::Harness::open(config()).await;
    assert_eq!(back.whoami(&session).await.error(), Some("Unauthenticated"));
    let again = back.login("owner").await;
    assert_eq!(back.whoami(&again).await.body["name"], "owner");
}
