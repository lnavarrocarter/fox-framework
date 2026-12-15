# Local authentication and the SQLite editor

[Guide](index.md) | [Español](../es/auth.md)

The optional native `auth` feature implements the owner-selected H5 local-user,
server-session and SQLite content adapter. It does not add authentication,
password hashing, SQLite or operating-system dependencies to the core-only
engine/WASM. It ships in the beta; this is not a production-readiness or H7 claim.
There is no signup, OIDC, recovery, ORM, cloud adapter or automatic administrator.

## Configuration and trust

Use `Auth::open(AuthConfig::secure(private_path, "https://editor.example"))`.
Origins must be exact canonical origins without paths, trailing slashes,
credentials, query strings or fragments. The default cookie is
`__Host-fox-session; Path=/; Secure; HttpOnly; SameSite=Strict`, without Domain.
The application must actually provide TLS. Fox does not infer a secure transport,
external origin, identity or client address from forwarding headers.

The separate `AuthConfig::loopback_development` constructor accepts only HTTP
origins with literal loopback IPs, checks the real TCP peer on every request and
uses the distinct non-Secure `fox-dev-session` cookie. Bind to loopback as well.
This explicit development mode is not suitable for a LAN, public listener or
deployment. `localhost` DNS names are deliberately not accepted in this mode.

Create the parent directory yourself with private permissions; keep the database,
its journal and backups out of public/static roots. The adapter does not encrypt
SQLite content or protect against an administrator who can modify the database.
Use a persistent local filesystem with correct SQLite locking. Schema version 1
is explicit: unknown versions, incompatible table shapes and nonempty unversioned
databases are refused. There are no implicit destructive migrations. Opening a
database with an external [session store](#session-stores) applies the one
additive migration to version 2 (a `users.session_epoch` column); releases
before it cannot open a version 2 database. The SQLite default never migrates.

## Request flow

1. `challenge(&request)` requires the exact configured Origin. Return its
   `Session::set_cookie()` as Set-Cookie and `csrf_token()` in same-origin JSON.
   The anonymous challenge expires after five minutes.
2. `login(&request, name, password)` requires that cookie, exact Origin and a
   single `X-Fox-CSRF` header containing the challenge CSRF token. A successful
   login deletes the challenge and returns a fresh session cookie and CSRF token.
   Return all session/authenticated responses with `Cache-Control: no-store`;
   never put tokens or passwords in URLs, logs or diagnostic data.
3. Use `authenticate(&request)` for reads and
   `authorize_mutation(&request)` for writes. The latter requires exact Origin,
   session cookie and the session's CSRF header. Missing, duplicated, mismatched,
   expired and revoked credentials are rejected. The adapter does not mount
   routes or change Fox middleware or `Request`.
4. Pass the returned opaque `Principal` or `Mutation` to store operations.
   `Principal::user()` is a presentation snapshot, **not authority**. Every
   operation checks the session's expiry and revocation in the session store,
   then reloads the enabled user and current role in its database transaction. Capabilities cannot be forged from a `User` or
   transferred between independently opened adapters.
5. `logout(&mutation)` deletes the session and returns the clearing Set-Cookie.
   Owners can revoke all sessions for a user with `revoke_sessions`.
   Disabling an account also deletes all its sessions. Re-enabling does not
   restore them. Role changes apply to the next operation, including operations
   using previously issued capabilities.

Use one owned, cloneable `Auth` per application. Its default absolute session
lifetime is eight hours (no sliding renewal), configurable from one second to
30 days through `AuthLimits`. Anonymous challenges have a fixed five-minute
lifetime. Expired sessions are rejected immediately and cleaned up when new
challenges are issued. Pending anonymous challenges are bounded by
`AuthLimits::pending_challenges` (default 10,000): when full, the oldest pending
challenge is evicted, so a challenge flood cannot block new logins and never
removes authenticated sessions.

Passwords are 12–1,024 UTF-8 bytes when creating accounts; login inputs are
bounded to 1,024 bytes. Login names are 1–64 ASCII alphanumeric/`-_.` bytes and
case-sensitive. Maintained Argon2id defaults and fresh OS-random salts are used.
Unknown users perform verification against a precomputed, equally costed dummy
Argon2id hash; disabled and incorrect credentials return the same
`AuthError::BadCredentials`. Randomness failures fail closed. Session and CSRF
tokens each have 256 random bits; only SHA-256 digests are stored. Digest checks
use a constant-time comparison. Secrets/configuration/capabilities do not
implement Debug, and sanitized typed errors carry no private database details.

`AuthLimits::max_work` defaults to four admitted native closures, including
closures waiting for the owned SQLite connection. Argon2id hashing and
verification run between short database steps, never while holding the
connection or a write transaction; the following step re-checks the challenge,
account and stored hash before writing. Argon2id and SQLite run on
`spawn_blocking`, never on async workers. Excess admission returns `Busy`
immediately. A canceled async waiter cannot release capacity before its native
closure ends. One connection serializes this adapter's native work; SQLite
transactions also coordinate independent processes/connections. The default
busy timeout is two seconds, configurable up to 30 seconds. A native transaction
may complete after an HTTP timeout/disconnect; cancellation is not a rollback
guarantee. Clients must reconcile state/revisions before retrying.
Rate-limit login/challenge endpoints separately; concurrency bounds are not
brute-force prevention. The reference does so with Fox's bounded peer-IP limiter.

## Session stores

Sessions and pending login challenges live behind the public
`auth::SessionStore` trait; users, roles and content always stay in SQLite.
The default store is the `sessions` table of the same database, with the
behaviour described above. To share sessions between instances, pass another
store when building the configuration:

```rust
let config = AuthConfig::secure(path, "https://editor.example")
    .session_store(fox_redis::RedisSessionStore::new(redis, "auth")?);
let auth = Auth::open(config).await?;
```

`fox-redis` provides `RedisSessionStore` behind its `sessions` feature (see
[Redis](redis.md#auth-sessions)). A store receives only `TokenDigest` values,
the SHA-256 digests of tokens, whose `Debug` output hides the bytes; raw tokens
never leave `Auth`. It must never return expired records, must keep pending
challenges bounded, and must make `promote` (consume the challenge and create
the session) atomic so a challenge signs in at most once. Backend failures map
to `AuthError::Internal`, or `Busy` when overloaded.

With the SQLite default, the session check, the user reload and any session
change (rotation at login, logout, revocation, disabling) share one database
transaction, as before. Every login, session check and operation takes one
`AuthLimits::max_work` permit, whichever store is used, so a login cannot fail
with `Busy` after its challenge was consumed. An external store may still fail
ambiguously while consuming it (see [Redis](redis.md#auth-sessions)).

With an external store, revocation stays authoritative in SQLite through a
per-user session epoch:

- every session records the user's epoch, read together with the password
  hash at login, and every request reloads the user from SQLite and refuses a
  session whose epoch is not the current one;
- disabling an account and `revoke_sessions` move the epoch in the same
  transaction as the change. A login that read the account before that ends
  with a session that is refused from its first use, and enabling the account
  again does not bring any old session back;
- deleting the user's sessions from the store afterwards is cleanup only. If it
  fails, or the request is cancelled after the commit, `set_user` and
  `revoke_sessions` still succeed (a warning event with target `fox::auth`
  records a failure), and the entries expire on their own;
- `logout` deletes the session from the active store. Opening a database with
  an external store also deletes every row of the SQLite `sessions` table,
  which that configuration never reads, so going back to the default store
  cannot revive a session that was revoked meanwhile.

Login checks the challenge's CSRF digest in constant time before verifying the
password, and the store re-checks it atomically while promoting.

`tests/support/session_conformance.rs` is a shared suite that drives a real
`Auth` against a store: rotation, CSRF, one-time challenges under concurrency,
revocation, the pending bound and expiry. `tests/sessions.rs` runs it against
the SQLite default and an in-memory store, and `fox-redis` runs it against
Redis.

## Permission-aware content operations

| Role | Read | Write | Administration |
| --- | --- | --- | --- |
| Owner | All posts | Draft creation/update; explicit publish/unpublish | Create users, set roles/disabled state, revoke sessions |
| Editor | Published posts and own drafts | Create/update own unpublished drafts only | None |
| Reader | Published posts only | None | None |

`bootstrap_owner(name, password)` is the only initial-owner path. It must be
explicitly called by a privileged operator and atomically refuses **any**
nonempty user table. The store refuses to demote/disable the last enabled owner.
`create_user`, `set_user`, `users` and `revoke_sessions` are owner-only.

`create_draft`, `update_draft`, `publish` and `posts` authorize inside their
transactions, not just at HTTP/UI boundaries. Titles are nonblank and at most
200 UTF-8 bytes; plain-text bodies are at most 65,536 bytes. No content is
automatically published or executed as Fox/HTML/SQL. Updates and publication
require the expected revision; conflicting writes fail atomically with
`Conflict`. Published posts must be explicitly unpublished before editing.
Updating a draft the caller cannot see (another editor's draft) returns
`NotFound`, the same as a missing identifier.
`posts(principal, after_id)` returns at most 50 visible posts in ascending ID
order; `users(principal, after_id)` returns at most 200 users. Continue after the
last returned ID. Use the engine's escaping when rendering these values.

## Run the actual reference application

From the checkout, in Bash, choose your own account name and secret; no default
credentials exist. Do not enable shell tracing. These commands start **only a
loopback development server**, not a deployment:

```sh
umask 077
mkdir -p .local
export FOX_EDITOR_DB="$PWD/.local/editor.sqlite"
export FOX_EDITOR_ORIGIN="http://127.0.0.1:38080"
read -r -p "First owner login name: " FOX_BOOTSTRAP_USER
export FOX_BOOTSTRAP_USER
read -r -s -p "First owner password (12–1024 bytes): " bootstrap_secret
printf '\n'
printf '%s\n' "$bootstrap_secret" |
  cargo run --locked --features auth --example content_editor -- --bootstrap-owner
unset bootstrap_secret FOX_BOOTSTRAP_USER
cargo run --locked --features auth --example content_editor
```

The secret enters the bootstrap process through stdin, not argv, a source file
or a log. Bootstrap exits without starting a server. A second bootstrap fails.
Visit the exact configured origin; stop with Ctrl-C to drain the server.

The reference compiles trusted inline `.fox` templates with the shared
`EngineBuilder` and renders actual permission-filtered database data with
`HttpRenderer`. Reader/editor/owner controls differ, but the store independently
enforces all permissions. The host adds only a reviewed, fixed external
`/editor.js` script tag after rendering; executable scripts remain forbidden in
Fox templates, and private text never becomes source. The application serves
that fixed script under a restrictive same-origin CSP, with no external assets.
All secret-bearing forms have a POST fallback so disabled/broken JavaScript
cannot move passwords into query strings.

The UI shows four complete posts per page with cursor navigation, IDs and
revisions for explicit updates. Owner controls create local users, change
permissions, revoke sessions and set publication; nothing is auto-published.
Authenticated `GET /api/posts?after=ID` returns at most 50 filtered posts.
Mutations are JSON POSTs at `/auth/challenge`, `/auth/login`, `/auth/logout`,
`/api/users`, `/api/users/:id`, `/api/users/:id/revoke`, `/api/posts`,
`/api/posts/:id` and `/api/posts/:id/publication`.

The browser stores only the CSRF token in tab-scoped sessionStorage; the bearer
cookie remains HttpOnly. Reauthenticate in a new tab or after losing that token.
Reauthentication creates a new session; other sessions remain valid until
logout, owner revocation or expiry. This small reference has no recovery,
password-change workflow, rich text, full user-list UI pagination, asset uploads,
automatic conflict retries or public publishing service.

## Focused validation

```sh
cargo test --locked --features auth --lib --test auth --example content_editor
cargo clippy --locked --features auth --lib --test auth --example content_editor -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --features auth --no-deps
```

Tests exercise real ephemeral loopback HTTP login, cookie rotation, Origin/CSRF
rejection, generic bad credentials, logout, expiry, disabled users, revocation,
cross-user permissions, revision conflicts, restart persistence, schema rejection,
native-capacity retention after cancellation and escaped role-aware Fox rendering.
These are not a physical-mobile attestation or a security certification.
