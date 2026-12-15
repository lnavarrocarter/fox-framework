//! `auth::SessionStore`: the shared conformance suite against the SQLite
//! default and a minimal in-memory store plugged in through
//! `AuthConfig::session_store`.
#![cfg(feature = "auth")]

#[path = "support/session_conformance.rs"]
mod conformance;

use fox_framework::auth::{
    AuthConfig, AuthError, SessionFuture, SessionRecord, SessionStore, TokenDigest,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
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
                let order = ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let record = SessionRecord {
                    csrf,
                    user_id: None,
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
            ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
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

/// Challenge, its CSRF digest, the user and the session token of a racing login.
type Race = (TokenDigest, TokenDigest, i64, TokenDigest);

/// `MemorySessions` with scripted `revoke_user` failures and a hook that
/// promotes a challenge right after a `revoke_user`, like a login racing an
/// owner who disables and enables an account again.
#[derive(Clone, Default)]
struct Hooked {
    inner: MemorySessions,
    /// One entry per `revoke_user` call: `true` fails it. Empty: succeed.
    failures: Arc<Mutex<std::collections::VecDeque<bool>>>,
    race: Arc<Mutex<Option<Race>>>,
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
            if self.failures.lock().unwrap().pop_front() == Some(true) {
                return Err(AuthError::Internal);
            }
            self.inner.revoke_user(user_id).await?;
            let race = self.race.lock().unwrap().take();
            if let Some((challenge, csrf, user, token)) = race {
                let session = SessionRecord {
                    csrf: TokenDigest::from_bytes([9; 32]),
                    user_id: Some(user),
                };
                let ttl = Duration::from_secs(60);
                self.inner
                    .promote(challenge, csrf, session, token, ttl)
                    .await?;
            }
            Ok(())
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
        .call(
            "create_user",
            serde_json::json!({"name": "editor"}),
            Some(&owner),
        )
        .await;
    let id = created.body["id"].as_i64().unwrap();
    (store, h, owner, id)
}

async fn set_disabled(
    h: &conformance::Harness,
    owner: &conformance::Browser,
    id: i64,
    disabled: bool,
) -> conformance::Reply {
    let data = serde_json::json!({"id": id, "disabled": disabled});
    h.call("set_user", data, Some(owner)).await
}

async fn editor_login_error(h: &conformance::Harness) -> Option<String> {
    let challenge = h.challenge().await;
    let data = serde_json::json!({"name": "editor", "password": conformance::PASSWORD});
    let reply = h.call("login", data, Some(&challenge)).await;
    reply.error().map(str::to_owned)
}

#[tokio::test]
async fn a_failed_revocation_after_disabling_still_reports_success() {
    let (store, h, owner, id) = hooked().await;
    let editor = h.login("editor").await;
    store.failures.lock().unwrap().extend([true, true]);
    // The account is disabled even though its sessions could not be deleted,
    // so the owner sees success and the session is refused.
    assert_eq!(set_disabled(&h, &owner, id, true).await.status, 200);
    assert_eq!(h.whoami(&editor).await.error(), Some("Unauthenticated"));
    // Enabling first revokes what was left; if that fails nothing changes.
    store.failures.lock().unwrap().push_back(true);
    let reply = set_disabled(&h, &owner, id, false).await;
    assert_eq!(reply.error(), Some("Internal"));
    assert_eq!(
        editor_login_error(&h).await.as_deref(),
        Some("BadCredentials")
    );
    // Once the store works again, enabling succeeds without reviving it.
    assert_eq!(set_disabled(&h, &owner, id, false).await.status, 200);
    assert_eq!(h.whoami(&editor).await.error(), Some("Unauthenticated"));
    assert_eq!(editor_login_error(&h).await, None);
}

#[tokio::test]
async fn a_session_created_while_the_account_was_disabled_does_not_survive_enabling() {
    let (store, h, owner, id) = hooked().await;
    assert_eq!(set_disabled(&h, &owner, id, true).await.status, 200);
    // A login that verified the password before the account was disabled
    // promotes its challenge just after the pre-enable revocation.
    let (challenge, csrf, token) = (
        TokenDigest::from_bytes([1; 32]),
        TokenDigest::from_bytes([2; 32]),
        TokenDigest::from_bytes([3; 32]),
    );
    store
        .insert_challenge(challenge, csrf, Duration::from_secs(60), 10)
        .await
        .unwrap();
    *store.race.lock().unwrap() = Some((challenge, csrf, id, token));
    assert_eq!(set_disabled(&h, &owner, id, false).await.status, 200);
    assert!(
        store.race.lock().unwrap().is_none(),
        "the race was injected"
    );
    assert_eq!(store.get(token).await.unwrap(), None);
}

#[tokio::test]
async fn enabling_stays_undone_when_the_window_cannot_be_closed() {
    let (store, h, owner, id) = hooked().await;
    assert_eq!(set_disabled(&h, &owner, id, true).await.status, 200);
    // The pre-enable revocation works; both tries after the commit fail.
    store.failures.lock().unwrap().extend([false, true, true]);
    let reply = set_disabled(&h, &owner, id, false).await;
    assert_eq!(reply.error(), Some("Internal"));
    assert_eq!(
        editor_login_error(&h).await.as_deref(),
        Some("BadCredentials")
    );
}
