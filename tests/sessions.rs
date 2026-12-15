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
