#![cfg(feature = "auth")]

use fox_framework::{
    FoxFactory, HttpError, Method, Response, ServerConfig,
    auth::{Auth, AuthConfig, AuthError},
    json,
};
use http::{HeaderValue, header};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json as value};
use std::{net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const ORIGIN: &str = "http://127.0.0.1:38080";

struct Database(PathBuf);
impl Database {
    fn new() -> Self {
        std::fs::create_dir_all("target/auth-tests").unwrap();
        Self(PathBuf::from(format!(
            "target/auth-tests/{}.sqlite",
            secret()
        )))
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn secret() -> String {
    use base64::Engine as _;
    let mut random = [0; 24];
    OsRng.fill_bytes(&mut random);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
}

struct Running {
    address: SocketAddr,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

#[derive(Clone)]
struct Browser {
    cookie: String,
    csrf: String,
}

struct Reply {
    status: u16,
    headers: String,
    body: Value,
}

fn failure(error: AuthError) -> HttpError {
    match error {
        AuthError::BadCredentials | AuthError::Unauthenticated => {
            HttpError::unauthorized(error.to_string())
        }
        AuthError::Forbidden => HttpError::forbidden(error.to_string()),
        AuthError::NotFound => HttpError::not_found(error.to_string()),
        AuthError::InvalidInput | AuthError::Conflict => HttpError::bad_request(error.to_string()),
        AuthError::Busy => HttpError::service_unavailable("busy"),
        _ => HttpError::internal("store unavailable"),
    }
}

fn with_cookie(session: fox_framework::auth::Session) -> Result<Response, HttpError> {
    let mut response = json(&value!({"csrf":session.csrf_token(), "user":session.user()}))?;
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(session.set_cookie()).unwrap(),
    );
    Ok(response)
}

async fn start(auth: Auth) -> Running {
    let app = FoxFactory::create(ServerConfig {
        listen_addr: ([127, 0, 0, 1], 0).into(),
        ..ServerConfig::default()
    })
    .unwrap()
    .route(Method::POST, "/:op", move |request| {
        let auth = auth.clone();
        async move {
            let data: Value = request.json()?;
            let op = request.param("op").unwrap();
            if op == "challenge" {
                return with_cookie(auth.challenge(&request).await.map_err(failure)?);
            }
            if op == "login" {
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
            if op == "posts" || op == "users" {
                let principal = auth.authenticate(&request).await.map_err(failure)?;
                return if op == "posts" {
                    json(&auth.posts(&principal, 0).await.map_err(failure)?)
                } else {
                    json(&auth.users(&principal, 0).await.map_err(failure)?)
                };
            }
            let mutation = auth.authorize_mutation(&request).await.map_err(failure)?;
            match op {
                "logout" => {
                    let cookie = auth.logout(&mutation).await.map_err(failure)?;
                    let mut response = json(&value!({"ok":true}))?;
                    response
                        .headers_mut()
                        .insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
                    Ok(response)
                }
                "create_user" => json(
                    &auth
                        .create_user(
                            &mutation,
                            data["name"].as_str().unwrap(),
                            data["password"].as_str().unwrap(),
                            serde_json::from_value(data["role"].clone()).unwrap(),
                        )
                        .await
                        .map_err(failure)?,
                ),
                "set_user" => {
                    auth.set_user(
                        &mutation,
                        data["id"].as_i64().unwrap(),
                        serde_json::from_value(data["role"].clone()).unwrap(),
                        data["disabled"].as_bool().unwrap(),
                    )
                    .await
                    .map_err(failure)?;
                    json(&value!({"ok":true}))
                }
                "revoke" => {
                    auth.revoke_sessions(&mutation, data["id"].as_i64().unwrap())
                        .await
                        .map_err(failure)?;
                    json(&value!({"ok":true}))
                }
                "create" => json(
                    &auth
                        .create_draft(
                            &mutation,
                            data["title"].as_str().unwrap(),
                            data["body"].as_str().unwrap(),
                        )
                        .await
                        .map_err(failure)?,
                ),
                "update" => json(
                    &auth
                        .update_draft(
                            &mutation,
                            data["id"].as_i64().unwrap(),
                            data["revision"].as_i64().unwrap(),
                            data["title"].as_str().unwrap(),
                            data["body"].as_str().unwrap(),
                        )
                        .await
                        .map_err(failure)?,
                ),
                "publish" => json(
                    &auth
                        .publish(
                            &mutation,
                            data["id"].as_i64().unwrap(),
                            data["revision"].as_i64().unwrap(),
                            data["published"].as_bool().unwrap(),
                        )
                        .await
                        .map_err(failure)?,
                ),
                _ => Err(HttpError::not_found("missing operation")),
            }
        }
    })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (shutdown, receiver) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = receiver.await;
    }));
    Running {
        address,
        shutdown,
        task,
    }
}

async fn request(
    server: &Running,
    op: &str,
    data: Value,
    browser: Option<&Browser>,
    origin: Option<&str>,
    extra: &str,
) -> Reply {
    timeout(Duration::from_secs(20), async {
        let body = data.to_string();
        let mut headers = format!("POST /{op} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len());
        if let Some(origin) = origin { headers.push_str(&format!("Origin: {origin}\r\n")); }
        if let Some(browser) = browser {
            headers.push_str(&format!("Cookie: {}\r\nX-Fox-CSRF: {}\r\n", browser.cookie, browser.csrf));
        }
        headers.push_str(extra);
        headers.push_str("\r\n");
        headers.push_str(&body);
        let mut socket = TcpStream::connect(server.address).await.unwrap();
        socket.write_all(headers.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await.unwrap();
        let wire = String::from_utf8(bytes).unwrap();
        let (headers, body) = wire.split_once("\r\n\r\n").unwrap();
        Reply {
            status: headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
            headers: headers.to_owned(),
            body: serde_json::from_str(body).unwrap(),
        }
    }).await.expect("auth HTTP deadline exceeded")
}

async fn call(server: &Running, op: &str, data: Value, browser: Option<&Browser>) -> Reply {
    request(server, op, data, browser, Some(ORIGIN), "").await
}

fn browser(reply: Reply) -> Browser {
    assert_eq!(reply.status, 200);
    let cookie = reply
        .headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("set-cookie")
                .then(|| value.trim().split(';').next().unwrap().to_owned())
        })
        .unwrap();
    Browser {
        cookie,
        csrf: reply.body["csrf"].as_str().unwrap().to_owned(),
    }
}

async fn login(server: &Running, name: &str, password: &str) -> Browser {
    let challenge = browser(call(server, "challenge", value!({}), None).await);
    browser(
        call(
            server,
            "login",
            value!({"name":name, "password":password}),
            Some(&challenge),
        )
        .await,
    )
}

async fn stop(server: Running) {
    server.shutdown.send(()).unwrap();
    timeout(Duration::from_secs(5), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn real_http_cookie_rotation_csrf_origin_generic_login_and_logout() {
    let database = Database::new();
    let auth = Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN))
        .await
        .unwrap();
    let password = secret();
    auth.bootstrap_owner("owner", &password).await.unwrap();
    assert_eq!(
        auth.bootstrap_owner("second", &password).await.err(),
        Some(AuthError::Conflict)
    );
    let server = start(auth).await;
    assert_eq!(
        request(&server, "challenge", value!({}), None, None, "")
            .await
            .status,
        403
    );
    assert_eq!(
        request(
            &server,
            "challenge",
            value!({}),
            None,
            Some("http://attacker.invalid"),
            "X-Forwarded-Host: 127.0.0.1\r\n"
        )
        .await
        .status,
        403
    );
    assert_eq!(
        request(
            &server,
            "challenge",
            value!({}),
            None,
            Some(ORIGIN),
            &format!("Origin: {ORIGIN}\r\n")
        )
        .await
        .status,
        403
    );
    let reply = call(&server, "challenge", value!({}), None).await;
    assert!(reply.headers.contains("HttpOnly"));
    assert!(reply.headers.contains("SameSite=Strict"));
    assert!(reply.headers.contains("Max-Age=300"));
    assert!(!reply.headers.contains("Domain="));
    assert!(!reply.headers.contains("; Secure"));
    let challenge = browser(reply);
    let unknown = call(
        &server,
        "login",
        value!({"name":"missing", "password":password}),
        Some(&challenge),
    )
    .await;
    let wrong = call(
        &server,
        "login",
        value!({"name":"owner", "password":secret()}),
        Some(&challenge),
    )
    .await;
    assert_eq!(unknown.status, 401);
    assert_eq!(unknown.body, wrong.body);
    assert!(!wrong.body.to_string().contains(&password));
    let owner = browser(
        call(
            &server,
            "login",
            value!({"name":"owner", "password":password}),
            Some(&challenge),
        )
        .await,
    );
    let connection = rusqlite::Connection::open(&database.0).unwrap();
    let password_hash: String = connection
        .query_row("SELECT password FROM users WHERE name='owner'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(password_hash.starts_with("$argon2id$"));
    let (token, csrf): (Vec<u8>, Vec<u8>) = connection
        .query_row(
            "SELECT token,csrf FROM sessions WHERE user_id IS NOT NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    use sha2::{Digest, Sha256};
    let bearer = owner.cookie.split_once('=').unwrap().1;
    assert!(token.as_slice() == Sha256::digest(bearer.as_bytes()).as_slice());
    assert!(csrf.as_slice() == Sha256::digest(owner.csrf.as_bytes()).as_slice());
    drop(connection);
    assert_ne!(owner.cookie, challenge.cookie);
    assert_eq!(
        call(&server, "posts", value!({}), Some(&challenge))
            .await
            .status,
        401
    );
    let mut forged = owner.clone();
    forged.csrf = secret();
    assert_eq!(
        call(
            &server,
            "create",
            value!({"title":"draft", "body":"private"}),
            Some(&forged)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        request(
            &server,
            "create",
            value!({"title":"draft", "body":"private"}),
            Some(&owner),
            Some("null"),
            ""
        )
        .await
        .status,
        403
    );
    assert_eq!(
        request(
            &server,
            "create",
            value!({"title":"draft", "body":"private"}),
            Some(&owner),
            Some(ORIGIN),
            &format!("X-Fox-CSRF: {}\r\n", owner.csrf)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        call(&server, "posts", value!({}), Some(&owner))
            .await
            .status,
        200
    );
    let logout = call(&server, "logout", value!({}), Some(&owner)).await;
    assert_eq!(logout.status, 200);
    assert!(logout.headers.contains("Max-Age=0"));
    assert_eq!(
        call(&server, "posts", value!({}), Some(&owner))
            .await
            .status,
        401
    );
    stop(server).await;
}

#[tokio::test]
async fn transactional_permissions_cross_user_concurrent_revision_revocation_and_restart() {
    let database = Database::new();
    let password = secret();
    let auth = Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN))
        .await
        .unwrap();
    auth.bootstrap_owner("owner", &password).await.unwrap();
    let server = start(auth).await;
    let owner = login(&server, "owner", &password).await;
    let mut ids = Vec::new();
    for (name, role) in [
        ("alpha", "editor"),
        ("beta", "editor"),
        ("reader", "reader"),
    ] {
        let result = call(
            &server,
            "create_user",
            value!({"name":name, "password":password, "role":role}),
            Some(&owner),
        )
        .await;
        assert_eq!(result.status, 200);
        ids.push(result.body["id"].as_i64().unwrap());
    }
    let alpha = login(&server, "alpha", &password).await;
    let beta = login(&server, "beta", &password).await;
    let reader = login(&server, "reader", &password).await;
    let created = call(
        &server,
        "create",
        value!({"title":"<private> ' ;", "body":"not SQL or trusted HTML"}),
        Some(&alpha),
    )
    .await;
    assert_eq!(created.status, 200);
    let id = created.body["id"].as_i64().unwrap();
    assert_eq!(
        call(&server, "posts", value!({}), Some(&reader)).await.body,
        value!([])
    );
    assert_eq!(
        call(&server, "posts", value!({}), Some(&beta)).await.body,
        value!([])
    );
    assert_eq!(
        call(
            &server,
            "create",
            value!({"title":"x", "body":"x"}),
            Some(&reader)
        )
        .await
        .status,
        403
    );
    let update = value!({"id":id, "revision":1, "title":"updated", "body":"still private"});
    // Another editor's draft is invisible: same answer as a missing post.
    assert_eq!(
        call(&server, "update", update.clone(), Some(&beta))
            .await
            .status,
        404
    );
    assert_eq!(
        call(
            &server,
            "update",
            value!({"id":id + 1000, "revision":1, "title":"x", "body":"x"}),
            Some(&beta)
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(
            &server,
            "publish",
            value!({"id":id,"revision":1,"published":true}),
            Some(&alpha)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        call(&server, "users", value!({}), Some(&alpha))
            .await
            .status,
        403
    );
    let (a, b) = tokio::join!(
        call(&server, "update", update.clone(), Some(&alpha)),
        call(&server, "update", update.clone(), Some(&alpha))
    );
    assert!((a.status == 200 && b.status == 400) || (a.status == 400 && b.status == 200));
    let posts = call(&server, "posts", value!({}), Some(&alpha)).await;
    assert_eq!(posts.body[0]["revision"], 2);
    assert_eq!(
        call(
            &server,
            "publish",
            value!({"id":id,"revision":2,"published":true}),
            Some(&owner)
        )
        .await
        .status,
        200
    );
    assert_eq!(
        call(&server, "posts", value!({}), Some(&reader)).await.body[0]["title"],
        "updated"
    );
    assert_eq!(
        call(
            &server,
            "update",
            value!({"id":id,"revision":3,"title":"bad","body":"bad"}),
            Some(&alpha)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        call(
            &server,
            "set_user",
            value!({"id":ids[0],"role":"reader","disabled":false}),
            Some(&owner)
        )
        .await
        .status,
        200
    );
    assert_eq!(
        call(
            &server,
            "create",
            value!({"title":"x","body":"x"}),
            Some(&alpha)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        call(&server, "revoke", value!({"id":ids[1]}), Some(&owner))
            .await
            .status,
        200
    );
    assert_eq!(
        call(&server, "posts", value!({}), Some(&beta)).await.status,
        401
    );
    assert_eq!(
        call(
            &server,
            "set_user",
            value!({"id":ids[2],"role":"reader","disabled":true}),
            Some(&owner)
        )
        .await
        .status,
        200
    );
    assert_eq!(
        call(&server, "posts", value!({}), Some(&reader))
            .await
            .status,
        401
    );
    let challenge = browser(call(&server, "challenge", value!({}), None).await);
    assert_eq!(
        call(
            &server,
            "login",
            value!({"name":"reader","password":password}),
            Some(&challenge)
        )
        .await
        .status,
        401
    );
    stop(server).await;
    let reopened = Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN))
        .await
        .unwrap();
    let server = start(reopened).await;
    let persisted = call(&server, "posts", value!({}), Some(&owner)).await;
    assert_eq!(persisted.status, 200);
    assert_eq!(persisted.body[0]["revision"], 3);
    assert_eq!(
        call(&server, "posts", value!({}), Some(&beta)).await.status,
        401
    );
    stop(server).await;
}

#[tokio::test]
async fn expiry_schema_and_explicit_configuration_are_enforced() {
    let database = Database::new();
    assert!(matches!(
        Auth::open(AuthConfig::secure(&database.0, ORIGIN)).await,
        Err(AuthError::Configuration)
    ));
    assert!(matches!(
        Auth::open(AuthConfig::loopback_development(
            &database.0,
            "http://0.0.0.0:38080"
        ))
        .await,
        Err(AuthError::Configuration)
    ));
    let mut config = AuthConfig::loopback_development(&database.0, ORIGIN);
    config.limits.session_ttl = Duration::from_secs(1);
    let auth = Auth::open(config).await.unwrap();
    let password = secret();
    auth.bootstrap_owner("owner", &password).await.unwrap();
    let server = start(auth).await;
    let owner = login(&server, "owner", &password).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        call(&server, "posts", value!({}), Some(&owner))
            .await
            .status,
        401
    );
    stop(server).await;
    let connection = rusqlite::Connection::open(&database.0).unwrap();
    connection.pragma_update(None, "user_version", 99).unwrap();
    drop(connection);
    assert!(matches!(
        Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN)).await,
        Err(AuthError::Schema)
    ));
    let connection = rusqlite::Connection::open(&database.0).unwrap();
    connection.pragma_update(None, "user_version", 1).unwrap();
    connection
        .execute_batch("CREATE INDEX unexpected_auth_index ON users(role)")
        .unwrap();
    drop(connection);
    assert!(matches!(
        Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN)).await,
        Err(AuthError::Schema)
    ));
    let unrelated = Database::new();
    let connection = rusqlite::Connection::open(&unrelated.0).unwrap();
    connection
        .execute_batch("CREATE TABLE unrelated(id INTEGER)")
        .unwrap();
    drop(connection);
    assert!(matches!(
        Auth::open(AuthConfig::loopback_development(&unrelated.0, ORIGIN)).await,
        Err(AuthError::Schema)
    ));
}

#[tokio::test]
async fn independent_connections_bootstrap_one_owner_atomically() {
    let database = Database::new();
    let first = Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN))
        .await
        .unwrap();
    let second = Auth::open(AuthConfig::loopback_development(&database.0, ORIGIN))
        .await
        .unwrap();
    let password = secret();
    let (a, b) = tokio::join!(
        first.bootstrap_owner("first", &password),
        second.bootstrap_owner("second", &password),
    );
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(AuthError::Conflict)) | (Err(AuthError::Conflict), Ok(_))
    ));
    let connection = rusqlite::Connection::open(&database.0).unwrap();
    let count: i64 = connection
        .query_row("SELECT count(*) FROM users", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}
