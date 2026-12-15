//! Shared conformance suite for `auth::SessionStore` implementations.
//!
//! Every case drives a real `Auth` through the server pipeline (a
//! `Dispatcher`, no sockets) with a fresh store from `make`, so it checks the
//! guarantees `Auth` relies on: hashed tokens only, atomic challenge
//! promotion, revocation, bounded pending challenges and expiry. The core
//! runs it against the SQLite default (`tests/sessions.rs`); `fox-redis`
//! runs it against `RedisSessionStore`.
#![allow(dead_code)]

use fox_framework::{
    Bytes, Dispatcher, FoxFactory, HttpError, Method, Response, ServerConfig,
    auth::{Auth, AuthConfig, AuthError, AuthLimits, Role},
    json,
};
use http::{HeaderValue, header};
use http_body_util::BodyExt;
use serde_json::{Value, json as value};
use std::{future::Future, net::SocketAddr, time::Duration};

pub const ORIGIN: &str = "http://127.0.0.1:38080";
pub const PASSWORD: &str = "correct horse battery staple";

/// A loopback development configuration with an in-memory SQLite database,
/// for stores that plug in with `AuthConfig::session_store`.
pub fn memory_config(limits: AuthLimits) -> AuthConfig {
    let mut config = AuthConfig::loopback_development(":memory:", ORIGIN);
    config.limits = limits;
    config
}

#[derive(Clone, Debug)]
pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

pub struct Reply {
    pub status: u16,
    pub cookie: Option<String>,
    pub body: Value,
}

impl Reply {
    /// The `AuthError` variant name of a failed call.
    pub fn error(&self) -> Option<&str> {
        self.body["error"].as_str()
    }

    fn browser(&self) -> Browser {
        assert_eq!(self.status, 200, "{}", self.body);
        Browser {
            cookie: self.cookie.clone().expect("set-cookie"),
            csrf: self.body["csrf"].as_str().unwrap().to_owned(),
        }
    }
}

pub struct Harness {
    pub auth: Auth,
    dispatcher: Dispatcher,
}

fn failure(error: AuthError) -> HttpError {
    HttpError::bad_request(format!("{error:?}"))
}

fn with_cookie(session: fox_framework::auth::Session) -> Result<Response, HttpError> {
    let mut response = json(&value!({"csrf": session.csrf_token(), "user": session.user()}))?;
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(session.set_cookie()).unwrap(),
    );
    Ok(response)
}

impl Harness {
    pub async fn open(config: AuthConfig) -> Self {
        let auth = Auth::open(config).await.expect("open auth");
        // Reopening a database that already has its owner is fine.
        match auth.bootstrap_owner("owner", PASSWORD).await {
            Ok(_) | Err(AuthError::Conflict) => {}
            Err(error) => panic!("bootstrap failed: {error:?}"),
        }
        let routes = auth.clone();
        let dispatcher = FoxFactory::create(ServerConfig::default())
            .unwrap()
            .route(Method::POST, "/:op", move |request| {
                let auth = routes.clone();
                async move {
                    let data: Value = request.json()?;
                    let op = request.param("op").unwrap();
                    match op {
                        "challenge" => {
                            return with_cookie(auth.challenge(&request).await.map_err(failure)?);
                        }
                        "login" => {
                            return with_cookie(
                                auth.login(
                                    &request,
                                    data["name"].as_str().unwrap(),
                                    data["password"].as_str().unwrap(),
                                )
                                .await
                                .map_err(failure)?,
                            );
                        }
                        "whoami" => {
                            let principal = auth.authenticate(&request).await.map_err(failure)?;
                            return json(&value!({"name": principal.user().name}));
                        }
                        _ => {}
                    }
                    let mutation = auth.authorize_mutation(&request).await.map_err(failure)?;
                    match op {
                        "logout" => {
                            let cookie = auth.logout(&mutation).await.map_err(failure)?;
                            let mut response = json(&value!({"ok": true}))?;
                            response.headers_mut().insert(
                                header::SET_COOKIE,
                                HeaderValue::from_str(&cookie).unwrap(),
                            );
                            Ok(response)
                        }
                        "create_user" => json(
                            &auth
                                .create_user(
                                    &mutation,
                                    data["name"].as_str().unwrap(),
                                    PASSWORD,
                                    Role::Editor,
                                )
                                .await
                                .map_err(failure)?,
                        ),
                        "set_user" => {
                            auth.set_user(
                                &mutation,
                                data["id"].as_i64().unwrap(),
                                serde_json::from_value(data["role"].clone())
                                    .unwrap_or(Role::Editor),
                                data["disabled"].as_bool().unwrap(),
                            )
                            .await
                            .map_err(failure)?;
                            json(&value!({"ok": true}))
                        }
                        "revoke" => {
                            auth.revoke_sessions(&mutation, data["id"].as_i64().unwrap())
                                .await
                                .map_err(failure)?;
                            json(&value!({"ok": true}))
                        }
                        _ => Err(HttpError::not_found("missing operation")),
                    }
                }
            })
            .unwrap()
            .into_dispatcher();
        Self { auth, dispatcher }
    }

    pub async fn call(&self, op: &str, data: Value, browser: Option<&Browser>) -> Reply {
        let mut request = http::Request::new(Bytes::from(data.to_string()));
        *request.method_mut() = Method::POST;
        *request.uri_mut() = format!("/{op}").parse().unwrap();
        let headers = request.headers_mut();
        headers.insert("origin", HeaderValue::from_static(ORIGIN));
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if let Some(browser) = browser {
            headers.insert("cookie", browser.cookie.parse().unwrap());
            headers.insert("x-fox-csrf", browser.csrf.parse().unwrap());
        }
        let peer: SocketAddr = "127.0.0.1:38080".parse().unwrap();
        let response = self.dispatcher.dispatch(request, peer).await;
        let status = response.status().as_u16();
        let cookie = response.headers().get(header::SET_COOKIE).map(|value| {
            value
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        });
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        // Fox's error body carries the message; surface the AuthError name.
        let body = if status == 200 {
            body
        } else {
            let message = body["error"]
                .as_str()
                .or_else(|| body["message"].as_str())
                .unwrap_or_default()
                .to_owned();
            value!({"error": message})
        };
        Reply {
            status,
            cookie,
            body,
        }
    }

    pub async fn challenge(&self) -> Browser {
        self.call("challenge", value!({}), None).await.browser()
    }

    pub async fn login(&self, name: &str) -> Browser {
        let challenge = self.challenge().await;
        self.call(
            "login",
            value!({"name": name, "password": PASSWORD}),
            Some(&challenge),
        )
        .await
        .browser()
    }

    pub async fn whoami(&self, browser: &Browser) -> Reply {
        self.call("whoami", value!({}), Some(browser)).await
    }
}

/// Run every case; `make` returns a configuration with a fresh, empty store.
pub async fn run_all<F, Fut>(make: F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    login_rotates_the_challenge_and_logout_revokes(&make).await;
    login_checks_csrf_and_consumes_the_challenge_once(&make).await;
    concurrent_logins_promote_one_challenge_once(&make).await;
    revocation_and_disabling_end_sessions_for_good(&make).await;
    pending_challenges_are_bounded_without_touching_sessions(&make).await;
    sessions_expire(&make).await;
}

async fn harness<F, Fut>(make: &F, limits: AuthLimits) -> Harness
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    Harness::open(make(limits).await).await
}

pub async fn login_rotates_the_challenge_and_logout_revokes<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(make, AuthLimits::default()).await;
    let challenge = h.challenge().await;
    assert_eq!(h.whoami(&challenge).await.error(), Some("Unauthenticated"));
    let session = h
        .call(
            "login",
            value!({"name": "owner", "password": PASSWORD}),
            Some(&challenge),
        )
        .await
        .browser();
    assert_ne!(
        session.cookie, challenge.cookie,
        "login must rotate the cookie"
    );
    assert_eq!(h.whoami(&session).await.body["name"], "owner");
    // The consumed challenge is gone.
    assert_eq!(h.whoami(&challenge).await.error(), Some("Unauthenticated"));
    let out = h.call("logout", value!({}), Some(&session)).await;
    assert_eq!(out.status, 200);
    assert!(out.cookie.unwrap().ends_with('='));
    assert_eq!(h.whoami(&session).await.error(), Some("Unauthenticated"));
    assert_eq!(
        h.call("logout", value!({}), Some(&session)).await.error(),
        Some("Forbidden")
    );
}

pub async fn login_checks_csrf_and_consumes_the_challenge_once<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(make, AuthLimits::default()).await;
    let challenge = h.challenge().await;
    let other = h.challenge().await;
    let crossed = Browser {
        cookie: challenge.cookie.clone(),
        csrf: other.csrf.clone(),
    };
    let login = value!({"name": "owner", "password": PASSWORD});
    assert_eq!(
        h.call("login", login.clone(), Some(&crossed)).await.error(),
        Some("Forbidden")
    );
    // A wrong password leaves the challenge usable.
    assert_eq!(
        h.call(
            "login",
            value!({"name": "owner", "password": "wrong password here"}),
            Some(&challenge)
        )
        .await
        .error(),
        Some("BadCredentials")
    );
    let session = h
        .call("login", login.clone(), Some(&challenge))
        .await
        .browser();
    // Replaying the consumed challenge, or using a signed-in session as one, fails.
    assert_eq!(
        h.call("login", login.clone(), Some(&challenge))
            .await
            .error(),
        Some("Forbidden")
    );
    assert_eq!(
        h.call("login", login, Some(&session)).await.error(),
        Some("Forbidden")
    );
    // A pending challenge is not a session for mutations either.
    assert_eq!(
        h.call("revoke", value!({"id": 1}), Some(&other))
            .await
            .error(),
        Some("Unauthenticated")
    );
}

pub async fn concurrent_logins_promote_one_challenge_once<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(
        make,
        AuthLimits {
            max_work: 16,
            ..AuthLimits::default()
        },
    )
    .await;
    let challenge = h.challenge().await;
    let login = value!({"name": "owner", "password": PASSWORD});
    let attempts = (0..6).map(|_| h.call("login", login.clone(), Some(&challenge)));
    let replies = futures_join(attempts).await;
    let won: Vec<_> = replies.iter().filter(|reply| reply.status == 200).collect();
    assert_eq!(won.len(), 1, "exactly one login may consume the challenge");
    for reply in replies.iter().filter(|reply| reply.status != 200) {
        assert_eq!(reply.error(), Some("Forbidden"));
    }
    assert_eq!(h.whoami(&won[0].browser()).await.body["name"], "owner");
}

pub async fn revocation_and_disabling_end_sessions_for_good<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(make, AuthLimits::default()).await;
    let owner = h.login("owner").await;
    let created = h
        .call("create_user", value!({"name": "editor"}), Some(&owner))
        .await;
    assert_eq!(created.status, 200, "{}", created.body);
    let id = created.body["id"].as_i64().unwrap();

    let first = h.login("editor").await;
    let second = h.login("editor").await;
    assert_eq!(
        h.call("revoke", value!({"id": id}), Some(&owner))
            .await
            .status,
        200
    );
    for session in [&first, &second] {
        assert_eq!(h.whoami(session).await.error(), Some("Unauthenticated"));
    }
    // The owner's own session is untouched.
    assert_eq!(h.whoami(&owner).await.body["name"], "owner");

    let third = h.login("editor").await;
    let disable = value!({"id": id, "disabled": true});
    assert_eq!(h.call("set_user", disable, Some(&owner)).await.status, 200);
    assert_eq!(h.whoami(&third).await.error(), Some("Unauthenticated"));
    let enable = value!({"id": id, "disabled": false});
    assert_eq!(h.call("set_user", enable, Some(&owner)).await.status, 200);
    // Re-enabling the account does not bring its old session back.
    assert_eq!(h.whoami(&third).await.error(), Some("Unauthenticated"));
    assert_eq!(
        h.whoami(&h.login("editor").await).await.body["name"],
        "editor"
    );
}

pub async fn pending_challenges_are_bounded_without_touching_sessions<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(
        make,
        AuthLimits {
            pending_challenges: 3,
            ..AuthLimits::default()
        },
    )
    .await;
    let signed_in = h.login("owner").await;
    let oldest = h.challenge().await;
    for _ in 0..10 {
        h.challenge().await;
    }
    let login = value!({"name": "owner", "password": PASSWORD});
    assert_eq!(
        h.call("login", login.clone(), Some(&oldest)).await.error(),
        Some("Forbidden"),
        "the oldest pending challenge must have been evicted"
    );
    let fresh = h.challenge().await;
    assert_eq!(h.call("login", login, Some(&fresh)).await.status, 200);
    assert_eq!(h.whoami(&signed_in).await.body["name"], "owner");
}

pub async fn sessions_expire<F, Fut>(make: &F)
where
    F: Fn(AuthLimits) -> Fut,
    Fut: Future<Output = AuthConfig>,
{
    let h = harness(
        make,
        AuthLimits {
            session_ttl: Duration::from_secs(1),
            ..AuthLimits::default()
        },
    )
    .await;
    let session = h.login("owner").await;
    // Second-resolution stores may expire a 1 s session at any point in its
    // last second; two seconds is past it for every store.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(h.whoami(&session).await.error(), Some("Unauthenticated"));
}

async fn futures_join<T>(futures: impl Iterator<Item = impl Future<Output = T>>) -> Vec<T> {
    let handles: Vec<_> = futures.map(Box::pin).collect();
    let mut out = Vec::with_capacity(handles.len());
    // Poll all attempts together so they race on the store.
    let mut pending: Vec<_> = handles.into_iter().map(Some).collect();
    let mut results: Vec<Option<T>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut done = true;
        for (slot, result) in pending.iter_mut().zip(results.iter_mut()) {
            if let Some(future) = slot {
                match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(value) => {
                        *result = Some(value);
                        *slot = None;
                    }
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.extend(results.into_iter().map(Option::unwrap));
    out
}
