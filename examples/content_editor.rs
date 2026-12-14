//! Permission-aware local SQLite editor; see `docs/en/auth.md`.
use fox_framework::{
    FoxFactory, HttpError, Method, Request, Response, ServerConfig,
    auth::{Auth, AuthConfig, AuthError, Role, Session},
    json, middleware,
    render::HttpRenderer,
    template::{EngineBuilder, Field, Limits, Record, Type},
    text,
    web::{RateLimitConfig, RateLimiter},
};
use http::{HeaderValue, header};
use http_body_util::{BodyExt, Full};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json as value;
use std::{collections::BTreeMap, error::Error, io::Read, net::SocketAddr, sync::Arc};

const START: &str = r#"Input::identity: string = () => data.identity;
Input::content: string = () => data.content;
Input::next: string = () => data.next;
<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Fox content editor</title></head><body>
<h1>Fox SQLite editor</h1><p>$identity</p><p id="status" role="status"></p>
"#;
const LOGIN: &str = r#"<form id="login" method="post"><label>User <input name="name" autocomplete="username" required maxlength="64"></label><label>Password <input name="password" type="password" autocomplete="current-password" required maxlength="1024"></label><button>Sign in / reauthenticate</button></form>"#;
const DRAFT: &str = r#"<h2>Create a draft</h2><form id="create" method="post"><label>Title <input name="title" required maxlength="200"></label><label>Body <textarea name="body" maxlength="65536"></textarea></label><button>Create draft</button></form>
<h2>Update your draft</h2><form id="update" method="post"><label>Post ID <input name="id" type="number" min="1" required></label><label>Current revision <input name="revision" type="number" min="1" required></label><label>Title <input name="title" required maxlength="200"></label><label>Body <textarea name="body" maxlength="65536"></textarea></label><button>Update draft</button></form>"#;
const OWNER: &str = r#"<h2>Owner controls</h2>
<form id="user" method="post"><label>New username <input name="name" required maxlength="64" autocomplete="off"></label><label>Initial password <input name="password" type="password" minlength="12" maxlength="1024" autocomplete="new-password" required></label><label>Role <select name="role"><option>reader</option><option>editor</option><option>owner</option></select></label><button>Create local user</button></form>
<form id="permissions" method="post"><label>User ID <input name="id" type="number" min="1" required></label><label>Role <select name="role"><option>reader</option><option>editor</option><option>owner</option></select></label><label>Disabled <input name="disabled" type="checkbox"></label><button>Set permissions</button></form>
<form id="revoke" method="post"><label>User ID <input name="id" type="number" min="1" required></label><button>Revoke user sessions</button></form>
<form id="publish" method="post"><label>Post ID <input name="id" type="number" min="1" required></label><label>Current revision <input name="revision" type="number" min="1" required></label><label>Published <input name="published" type="checkbox"></label><button>Set publication</button></form>"#;
const END: &str = r#"<h2>Visible content (up to four posts)</h2><pre>$content</pre><p><a href="$next">Next content page</a> <a href="/">First page</a></p></body></html>"#;
const SCRIPT: &str = r#"'use strict';
const status = document.getElementById('status');
async function send(path, data, csrf) {
  const response = await fetch(path, {method:'POST', credentials:'same-origin',
    headers:{'Content-Type':'application/json', ...(csrf ? {'X-Fox-CSRF':csrf} : {})},
    body:JSON.stringify(data)});
  const result = await response.json();
  if (!response.ok) throw new Error(result.error || 'Operation failed');
  return result;
}
for (const form of document.forms) form.addEventListener('submit', async event => {
  event.preventDefault();
  const data = Object.fromEntries(new FormData(form));
  try {
    let csrf = sessionStorage.getItem('fox-csrf');
    if (form.id === 'login') {
      const challenge = await send('/auth/challenge', {});
      const session = await send('/auth/login', data, challenge.csrf);
      sessionStorage.setItem('fox-csrf', session.csrf);
      form.reset(); location.reload(); return;
    }
    if (!csrf) throw new Error('Sign in again in this tab before making changes');
    let path;
    if (form.id === 'logout') path = '/auth/logout';
    if (form.id === 'create') path = '/api/posts';
    if (form.id === 'user') path = '/api/users';
    if (form.id === 'update' || form.id === 'publish') {
      path = '/api/posts/' + Number(data.id) + (form.id === 'publish' ? '/publication' : '');
      delete data.id; data.revision = Number(data.revision);
      if (form.id === 'publish') data.published = form.elements.published.checked;
    }
    if (form.id === 'permissions' || form.id === 'revoke') {
      path = '/api/users/' + Number(data.id) + (form.id === 'revoke' ? '/revoke' : '');
      delete data.id;
      if (form.id === 'permissions') data.disabled = form.elements.disabled.checked;
    }
    await send(path, data, csrf);
    if (form.id === 'logout') sessionStorage.removeItem('fox-csrf');
    form.reset(); location.reload();
  } catch (error) { form.reset(); status.textContent = error.message; }
});
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    name: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewUser {
    name: String,
    password: String,
    role: Role,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permissions {
    role: Role,
    disabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    title: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    revision: i64,
    title: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    revision: i64,
    published: bool,
}

fn input<T: DeserializeOwned>(request: &Request) -> Result<T, HttpError> {
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        != Some("application/json")
    {
        return Err(HttpError::bad_request("expected application/json"));
    }
    serde_json::from_slice(request.body()).map_err(|_| HttpError::bad_request("invalid input"))
}

fn id(request: &Request) -> Result<i64, HttpError> {
    request
        .param("id")
        .and_then(|s| s.parse().ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| HttpError::bad_request("invalid identifier"))
}

fn after(request: &Request) -> Result<i64, HttpError> {
    let mut after = None;
    for (name, value) in url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
    {
        if name != "after" || after.is_some() {
            return Err(HttpError::bad_request("invalid pagination"));
        }
        after = Some(
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id >= 0)
                .ok_or_else(|| HttpError::bad_request("invalid pagination"))?,
        );
    }
    Ok(after.unwrap_or(0))
}

fn failure(error: AuthError) -> HttpError {
    match error {
        AuthError::BadCredentials | AuthError::Unauthenticated => {
            HttpError::unauthorized(error.to_string())
        }
        AuthError::Forbidden => HttpError::forbidden(error.to_string()),
        AuthError::NotFound => HttpError::not_found(error.to_string()),
        AuthError::InvalidInput | AuthError::Conflict => HttpError::bad_request(error.to_string()),
        AuthError::Busy => HttpError::service_unavailable("authentication busy"),
        _ => HttpError::internal("authentication unavailable"),
    }
}

fn session_response(session: Session) -> Result<Response, HttpError> {
    let mut response = json(&value!({"csrf":session.csrf_token(), "user":session.user()}))?;
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(session.set_cookie())
            .map_err(|_| HttpError::internal("cookie unavailable"))?,
    );
    Ok(response)
}

fn renderer(role: Option<Role>) -> Result<HttpRenderer, Box<dyn Error>> {
    let mut source = START.to_owned();
    source.push_str(LOGIN);
    if role.is_some() {
        source.push_str(r#"<form id="logout" method="post"><button>Sign out</button></form>"#);
    }
    if matches!(role, Some(Role::Owner | Role::Editor)) {
        source.push_str(DRAFT);
    }
    if role == Some(Role::Owner) {
        source.push_str(OWNER);
    }
    source.push_str(END);
    let engine = EngineBuilder::new("Page")
        .limits(Limits {
            work: 4_000_000,
            ..Limits::default()
        })
        .record(
            "Page",
            Record::new([
                ("identity", Field::required(Type::String)),
                ("content", Field::required(Type::String)),
                ("next", Field::required(Type::String)),
            ])?,
        )?
        .build()?;
    let bundle = Arc::new(engine).compile_bundle(
        "editor.fox",
        &BTreeMap::from([("editor.fox".into(), source)]),
    )?;
    Ok(HttpRenderer::new(Arc::new(bundle), 4)?)
}

async fn page(renderer: &HttpRenderer, data: serde_json::Value) -> Result<Response, HttpError> {
    let response = renderer.render(data, value!({})).await?;
    if response.status() != http::StatusCode::OK {
        return Ok(response);
    }
    let (parts, body) = response.into_parts();
    let bytes = body
        .collect()
        .await
        .map_err(|_| HttpError::internal("page unavailable"))?
        .to_bytes();
    let mut html =
        String::from_utf8(bytes.to_vec()).map_err(|_| HttpError::internal("page unavailable"))?;
    let end = html
        .rfind("</body>")
        .ok_or_else(|| HttpError::internal("page unavailable"))?;
    // Executable application assets are host-owned, never Fox source or content data.
    html.insert_str(end, r#"<script src="/editor.js" defer></script>"#);
    Ok(Response::from_parts(parts, Full::new(html.into())))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path =
        std::env::var_os("FOX_EDITOR_DB").ok_or("set FOX_EDITOR_DB to a private database path")?;
    let origin = std::env::var("FOX_EDITOR_ORIGIN")
        .map_err(|_| "set FOX_EDITOR_ORIGIN to an explicit HTTP loopback origin")?;
    let address: SocketAddr = origin
        .strip_prefix("http://")
        .ok_or("HTTP loopback origin required")?
        .parse()
        .map_err(|_| "literal loopback origin with explicit port required")?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("loopback origin with nonzero port required".into());
    }
    let auth = Auth::open(AuthConfig::loopback_development(path, origin)).await?;
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.len() == 1 && arguments[0] == "--bootstrap-owner" {
        let name = std::env::var("FOX_BOOTSTRAP_USER").map_err(|_| "set FOX_BOOTSTRAP_USER")?;
        let mut password = String::new();
        std::io::stdin()
            .take(1026)
            .read_to_string(&mut password)
            .map_err(|_| "cannot read bootstrap secret")?;
        if password.ends_with('\n') {
            password.pop();
            if password.ends_with('\r') {
                password.pop();
            }
        }
        auth.bootstrap_owner(&name, &password).await?;
        println!("First owner created. No server was started.");
        return Ok(());
    }
    if !arguments.is_empty() {
        return Err(
            "usage: content_editor [--bootstrap-owner]; never pass a password in argv".into(),
        );
    }
    let pages = Arc::new([
        renderer(None)?,
        renderer(Some(Role::Reader))?,
        renderer(Some(Role::Editor))?,
        renderer(Some(Role::Owner))?,
    ]);
    let limiter = RateLimiter::new(RateLimitConfig {
        capacity: 12,
        refill_per_second: 0.2,
        max_keys: 64,
    })?;
    let state = auth.clone();
    let app = FoxFactory::create(ServerConfig { listen_addr: address, max_body_bytes: 512 * 1024, ..ServerConfig::default() })?
        .middleware(middleware::security_headers)
        .middleware(move |request, next| {
            let limiter = limiter.clone();
            async move {
                if matches!(request.uri().path(), "/auth/challenge" | "/auth/login") {
                    limiter.run(request, next).await
                } else {
                    next.run(request).await
                }
            }
        })
        .middleware(|request, next| async move {
            let mut response = next.run(request).await?;
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"));
            Ok(response)
        })
        .route(Method::GET, "/", move |request| {
            let (auth, pages) = (state.clone(), pages.clone());
            async move {
                let after = after(&request)?;
                let mut next = after;
                let (index, identity, content) = match auth.authenticate(&request).await {
                    Ok(principal) => {
                        let posts = auth.posts(&principal, after).await.map_err(failure)?;
                        next = posts.iter().take(4).next_back().map_or(after, |post| post.id);
                        let mut content = posts.iter().take(4).map(|post| format!(
                            "Post {} / revision {} / author {} / {}\n{}\n{}\n",
                            post.id, post.revision, post.author_id,
                            if post.published { "published" } else { "draft" }, post.title, post.body
                        )).collect::<Vec<_>>().join("\n");
                        if principal.user().role == Role::Owner {
                            let users = auth.users(&principal, 0).await.map_err(failure)?;
                            content.push_str("\nLocal users (first 200):\n");
                            for user in users {
                                content.push_str(&format!("{}: {} / {:?} / disabled={}\n", user.id, user.name, user.role, user.disabled));
                            }
                        }
                        let index = match principal.user().role { Role::Reader => 1, Role::Editor => 2, Role::Owner => 3 };
                        (index, format!("Signed in as {} ({:?})", principal.user().name, principal.user().role), content)
                    }
                    Err(AuthError::Unauthenticated) => (0, "Sign in with a local account.".into(), String::new()),
                    Err(error) => return Err(failure(error)),
                };
                page(&pages[index], value!({"identity":identity, "content":content, "next":format!("/?after={next}")})).await
            }
        })?
        .route(Method::GET, "/editor.js", |_| async {
            let mut response = text(SCRIPT);
            response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"));
            Ok(response)
        })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/auth/challenge", move |request| {
        let auth = state.clone();
        async move { session_response(auth.challenge(&request).await.map_err(failure)?) }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/auth/login", move |request| {
        let auth = state.clone();
        async move {
            let data: Credentials = input(&request)?;
            session_response(
                auth.login(&request, &data.name, &data.password)
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/auth/logout", move |request| {
        let auth = state.clone();
        async move {
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            let cookie = auth.logout(&permit).await.map_err(failure)?;
            let mut response = json(&value!({"ok":true}))?;
            response.headers_mut().insert(
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie)
                    .map_err(|_| HttpError::internal("cookie unavailable"))?,
            );
            Ok(response)
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/api/users", move |request| {
        let auth = state.clone();
        async move {
            let data: NewUser = input(&request)?;
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            json(
                &auth
                    .create_user(&permit, &data.name, &data.password, data.role)
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/api/users/:id", move |request| {
        let auth = state.clone();
        async move {
            let data: Permissions = input(&request)?;
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            auth.set_user(&permit, id(&request)?, data.role, data.disabled)
                .await
                .map_err(failure)?;
            json(&value!({"ok":true}))
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/api/users/:id/revoke", move |request| {
        let auth = state.clone();
        async move {
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            auth.revoke_sessions(&permit, id(&request)?)
                .await
                .map_err(failure)?;
            json(&value!({"ok":true}))
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::GET, "/api/posts", move |request| {
        let auth = state.clone();
        async move {
            let principal = auth.authenticate(&request).await.map_err(failure)?;
            json(
                &auth
                    .posts(&principal, after(&request)?)
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/api/posts", move |request| {
        let auth = state.clone();
        async move {
            let data: Draft = input(&request)?;
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            json(
                &auth
                    .create_draft(&permit, &data.title, &data.body)
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let state = auth.clone();
    let app = app.route(Method::POST, "/api/posts/:id", move |request| {
        let auth = state.clone();
        async move {
            let data: Update = input(&request)?;
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            json(
                &auth
                    .update_draft(
                        &permit,
                        id(&request)?,
                        data.revision,
                        &data.title,
                        &data.body,
                    )
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let app = app.route(Method::POST, "/api/posts/:id/publication", move |request| {
        let auth = auth.clone();
        async move {
            let data: Publication = input(&request)?;
            let permit = auth.authorize_mutation(&request).await.map_err(failure)?;
            json(
                &auth
                    .publish(&permit, id(&request)?, data.revision, data.published)
                    .await
                    .map_err(failure)?,
            )
        }
    })?;
    let server = app.bind().await?;
    println!("Local Fox editor ready at http://{}", server.local_addr()?);
    let (shutdown, receiver) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = receiver.await;
    }));
    tokio::signal::ctrl_c().await?;
    shutdown
        .send(())
        .map_err(|_| "server stopped before shutdown")?;
    task.await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_fox_renderer_escapes_content_and_selects_role_controls() {
        for role in [
            None,
            Some(Role::Reader),
            Some(Role::Editor),
            Some(Role::Owner),
        ] {
            let response = page(
                &renderer(role).unwrap(),
                value!({"identity":"<owner>", "content":"<script>private</script>", "next":"/?after=0"}),
            )
            .await
            .unwrap();
            let html = String::from_utf8(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .to_vec(),
            )
            .unwrap();
            assert!(html.contains("&lt;script&gt;private&lt;/script&gt;"));
            assert!(!html.contains("<script>private"));
            assert!(html.contains("id=\"login\""));
            assert_eq!(
                html.contains("id=\"create\""),
                matches!(role, Some(Role::Owner | Role::Editor))
            );
            assert_eq!(html.contains("Owner controls"), role == Some(Role::Owner));
        }
    }

    #[tokio::test]
    async fn maximum_sized_content_page_remains_within_explicit_render_bounds() {
        let content = "<".repeat(4 * (65_536 + 200) + 32_000);
        let response = page(
            &renderer(Some(Role::Owner)).unwrap(),
            value!({"identity":"owner", "content":content, "next":"/?after=4"}),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
    }
}
