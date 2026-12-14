# Opt-in HTTP controls

[Español](../es/web-controls.md) · [Approved scope](sites-web.md)

## Delivered H4-B surface

The default `server` feature exports `fox_framework::web`. It provides CORS,
process-local peer-IP token buckets and immutable in-memory public assets.
Nothing is installed automatically. Core-only/WASM builds do not compile this
module. These controls are not authentication, CSRF protection or TLS.

This block does **not** complete H4: shared composition, SSR, typed validation,
Fox-rendered API reference/OpenAPI and transport-wide observability are separate
work. The owner-approved contract remains [sites-web.md](sites-web.md).

## Integration

This example builds an application; call its existing `bind`/`serve_until` APIs
to run it. Registration order is request order. The limiter is outside CORS, so
preflights, CORS denials, missing routes and handler errors consume quota.
Limiter rejections do not run the inner CORS middleware.

```rust
use fox_framework::{
    App, FoxFactory, HttpError, Method, ServerConfig, middleware, text,
    web::{Cors, CorsConfig, RateLimitConfig, RateLimiter, StaticAsset, StaticAssets},
};

fn application() -> Result<App, Box<dyn std::error::Error>> {
    let cors = Cors::new(CorsConfig {
        origins: vec!["https://client.example".into()],
        methods: vec![Method::GET, Method::HEAD],
        headers: vec!["X-Token".into()],
        credentials: true,
    })?;
    let limiter = RateLimiter::new(RateLimitConfig {
        capacity: 20,
        refill_per_second: 2.0,
        ..RateLimitConfig::default()
    })?;
    let assets = StaticAssets::new([StaticAsset::new(
        "/assets/app.css",
        "body { color: navy; }",
        "text/css; charset=utf-8",
    )])?;
    let app = FoxFactory::create(ServerConfig::default())?
        .middleware(middleware::security_headers)
        .middleware(move |request, next| {
            let limiter = limiter.clone();
            async move { limiter.run(request, next).await }
        })
        .middleware(move |request, next| {
            let cors = cors.clone();
            async move { cors.run(request, next).await }
        })
        .route(Method::GET, "/health", |_| async {
            Ok::<_, HttpError>(text("ok"))
        })?;
    Ok(assets.mount(app)?)
}
```

### CORS

`Cors::new(CorsConfig)` validates nonempty origin/method allowlists. Origins must
be exact canonical HTTP(S) origins: no path, trailing slash, user information,
query, fragment, wildcard or opaque `null`. Canonical spelling includes lowercase
hosts and omission of default ports. No automatic origin reflection exists:
responses use a matching configured value. Wildcard methods/headers are rejected,
even without credentials. Header names are validated and compared
case-insensitively; HTTP methods remain case-sensitive.

Actual requests with `Origin` must match both origin and method. OPTIONS with
`Access-Control-Request-Method` is a preflight: the requested method and every
comma-separated requested header must be allowed. Repeated Origin/preflight
header fields, invalid tokens and disallowed policies return 403 without calling
the handler. Successful preflights return 204. Permitted actual responses,
including sanitized handler errors, carry the configured allow-origin and,
when enabled, allow-credentials headers. Existing handler/security headers survive.

`Vary: Origin` is merged without overwriting existing fields, also for denials and
requests without Origin, to keep caches from mixing policy outcomes. Preflight
responses additionally vary on both request-method and request-headers. Existing
case-insensitive fields and `Vary: *` are respected. Without Origin the normal
handler runs and no access-control headers are added. Without this middleware,
Fox adds neither CORS nor CORS Vary headers. Browser enforcement is not access
control for non-browser clients; this is not authentication or CSRF protection.

### Rate limiting

`RateLimiter::new(RateLimitConfig)` starts each peer IP with a full bucket.
Capacity is a positive `u32` token count; refill is finite, positive tokens per
second. Zero key bounds, unrepresentable refill durations, durations rounding to
zero and monotonic-clock overflow are rejected at construction.
Defaults: capacity 100, refill 10 tokens/second, at most **4,096** keys.

Each admitted request consumes one token, even if a later control or handler
rejects it. Quota exhaustion returns an explicit 429 with integer `Retry-After`
seconds rounded upward (at least one). When storage is full, a new IP gets 503:
there is no bypass and no active-quota eviction. Fully replenished buckets may be
reclaimed in deterministic IP order when admitting a new key at capacity.
Clock regression or poisoned synchronization also fails closed with 503.

Clones share a bounded synchronized map; separate limiter instances have separate
quotas. Time comes from `std::time::Instant` and no lock spans an await. Keys use
the actual TCP peer IP, not its port, `Forwarded` or `X-Forwarded-For`. Behind a
reverse proxy, clients therefore share the proxy's quota. Trusted-proxy
interpretation and authenticated identity policies are not provided.
Middleware cannot cover transport failures rejected before application dispatch.

### Shared quotas

`RateLimiter::with_store(config, store)` keeps the buckets in a `QuotaStore`
instead of the process-local map, so every process using the same store
enforces one quota per peer IP. The store must consume a token atomically with
the limiter's capacity and refill rate; `max_keys` does not apply, since stores
expire idle buckets. `Limited { retry_after_seconds }` becomes 429 with
`Retry-After` (at least one second), and a store error becomes 503 with no
details. The [`fox-redis`](redis.md) crate provides a Redis store.

### Static snapshots

`StaticAssets::new` consumes owned `StaticAsset` entries (path, immutable `Bytes`,
explicit MIME), validating the whole manifest before mounting.
`StaticAssets::mount(&self, App) -> Result<App, RouteError>` installs exact GET
routes; the existing server supplies body-free HEAD with GET's length and MIME.
Missing routes return 404; unsupported methods return 405 with `Allow: GET, HEAD`.
There is no directory listing, prefix mount or fallback file lookup.

The exact root `/` is valid only as an explicitly published byte snapshot; it
does not imply an index lookup or directory listing. Other publication paths
must start with `/`, contain at least one nonempty segment,
and use only ASCII letters/digits, `-`, `_`, `.`, `~` and `/`. One final slash
is allowed for an explicit route such as `/en/`; it does not imply a redirect or
an index lookup, and `/en` remains a distinct route. Empty interior segments,
dot/hidden segments, trailing `~`, backslashes, percent escapes,
queries, fragments and router parameters/wildcards are rejected.
Manifest duplicates and ASCII-casefold collisions fail construction; requests
still match case-sensitively. Mounting uses normal `App.route` conflict and
precedence rules: duplicate GET routes fail, while pre-existing explicit HEAD
routes retain their normal override. Avoid overlapping application routes.

A conservative name guard rejects source/configuration/environment/credential
names, including `src`, `config`, `env`, `credentials`, `secrets`, SSH key names,
Cargo/package manifests, and source/configuration/key/backup extensions such as
`.fox`, `.rs`, `.ts`, `.map`, `.toml`, `.yaml`, `.env`, `.pem`, `.key`, `.db`
and `.bak`. This is a publication-name guard, **not content inspection**: the
caller must never label private bytes as an innocent public asset.
MIME types must be explicit `type/subtype` tokens, optionally with token-valued
parameters such as `charset=utf-8`; wildcards, quoted parameters and header
injection are not accepted.

There is no runtime filesystem access or second filesystem resolver. A site
loader must validate confinement/symlinks **before** constructing its byte
snapshot; `StaticAssets` makes no filesystem-confinement claim. Range responses,
conditional requests, compression, automatic MIME guessing and CDN behavior are
not implemented.

## Focused verification

Run from the checkout with the existing isolated toolchain:

```sh
export CARGO_HOME=/home/lnavarrocarter/.copilot/session-state/aefed6bc-35fc-4dbc-866f-fba266c5145d/files/cargo
export RUSTUP_HOME=/home/lnavarrocarter/.copilot/session-state/aefed6bc-35fc-4dbc-866f-fba266c5145d/files/rustup
export PATH="$CARGO_HOME/bin:$PATH"
cargo test --lib web::tests
cargo test --test web --test http
cargo clippy --lib --test web -- -D warnings
cargo test --no-default-features --lib web::tests --test web
```

Unit tests advance a private monotonic-time seam without sleeping, cover bounded
storage/reclamation and clock failures, and exercise concurrent shared quotas and
invalid configuration. Actual TCP tests cover CORS/Vary/errors, peer-IP/no-XFF
429/503 outcomes, and static GET/HEAD/404/405.
