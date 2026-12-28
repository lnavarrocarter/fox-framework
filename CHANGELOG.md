# Changelog

## Unreleased

- Plugins phase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138)):
  a `plugin` feature in `fox-otel`, `fox-redis`, `fox-sql` and `fox-events`,
  each a `plugin` module with a typed config checked by its constructor and
  nothing from the config in the plugin snapshot.
  `fox_otel::plugin::OtelPlugin` (`otel`) installs the request hook, provides
  the `FoxOtel`, optionally serves Prometheus metrics and flushes the
  exporters on shutdown. `fox_redis::plugin::RedisPlugin` (`redis`) and
  `fox_sql::plugin::SqlPlugin<D>` (`sql`) connect in `start` (retrying until
  the start deadline; `sql` can also build a lazy pool; it never migrates: `fox_sql::plugin::migrate` applies migrations before serving, waiting only to connect and never cancelled by a plugin deadline),
  add their readiness check and close on shutdown.
  `fox_events::plugin::EventsPlugin` (`events`) provides the `EventBus`,
  subscribes declared handlers in `start`, can run the outbox relay
  (`relay_outbox`, depends on `sql`) and Redis Streams consumers
  (`consume_redis_stream`, depends on `redis`), and stops them before
  draining the bus. Integration tests serve real apps against the CI
  PostgreSQL, MariaDB, MySQL and Redis containers.
- **Breaking (plugins):** `Plugin::shutdown` returns
  `BoxFuture<'a, Result<(), PluginError>>`. A returned error marks the plugin
  `Failed`, the other plugins still stop, and it is reported in
  `ShutdownIncomplete` (as its `source`); `serve_until` then returns an
  `Other` I/O error instead of `TimedOut`. New `Plugin::shutdown_floor`
  (default zero, at most `MAX_SHUTDOWN_FLOOR`, 60 s, else
  `InvalidShutdownFloor`): the least time a plugin's shutdown gets, even past
  the shared deadline, so shutdown can exceed `shutdown_timeout` by at most
  the sum of the floors. `OtelPlugin` uses it for its final flush
  (`OtelPluginConfig::flush_timeout`, default 10 s, 100 ms to 60 s, never
  under the OTLP export timeout) through the new `FoxOtel::shutdown_within`,
  which bounds the work itself, and returns a failed or unfinished flush as an
  error, so `deploy/app` exits non-zero again when telemetry is lost
  (`deploy/app` uses a 5 s flush and export timeout, and ends its runtime with
  `Runtime::shutdown_timeout`). A shutdown waiting on one in progress allows
  for the floors still to run, and every caller gets the same error cause.
  The `sql` and `events` plugins also report a pool, bus or worker that did
  not stop cleanly (a panicking worker included). `PluginInfo` gains
  `shutdown_floor_ms` (omitted when zero). `fox-lambda` refuses plugins whose
  floors add up to `LambdaConfig::shutdown_timeout` or more
  (`LambdaError::ShutdownFloor`) and shares only the rest, so shutdown and the
  init rollback stay within it. Metrics are not bounded by `flush_timeout`:
  `opentelemetry_sdk` 0.33 waits up to a fixed 5 s for the final metric
  export.
- New `plugins::Started<T>` and `PluginErrorKind::NotStarted`: a service a
  plugin provides empty in `register` and sets once in `start`, read by
  handlers with `request.service::<Started<T>>()?.get()?`.
- `deploy/app` is built from plugins (`otel`, `sql`, `redis`, `events`) as
  the reference example: `src/main.rs` reads the environment, `pub fn app` in
  the new `src/lib.rs` builds the app without I/O, and
  `examples/fox-describe.rs` lets `fox inspect deploy/app` describe it. Its
  environment variables and the Docker, Compose, Helm and systemd templates
  are unchanged.
- New `fox gen route|plugin|adapter <name>`
  ([#147](https://github.com/lnavarrocarter/fox-framework/issues/147),
  experimental): generators for projects made by `fox new`. A route
  (`--method`, `--path`; it answers JSON with `route` and the path
  parameters under `params`), a plugin following the plugin ADR (`--path`,
  `--depends-on`; enables the `plugins` feature) or an adapter following the
  adapter contract (`--timeout-ms`, 1 to 5000 because the mounted
  `HealthConfig::default()` caps every check at its 5 s `total_timeout`;
  enables `health`, and its generated `Client::ping` fails closed with
  `Error::NotImplemented` until written; the first adapter also adds `let
  app =
  app.health_endpoints(fox_framework::health::HealthConfig::default())?;` to
  `pub fn app`, once, mounting `GET /healthz` and `GET /readyz`, which
  answers 503 until every adapter's `ping` is written) is written to
  `src/<routes|plugins|adapters>/<name>.rs` with tests, and registered with
  one `let app = ...::register(app)?;` line in `pub fn app`, so `fox
  inspect` lists it. The default is a dry run that prints a unified diff of
  every file and writes nothing, and the command to apply it, with every
  option (`--project` too) quoted for a shell; `--write` checks that nothing
  changed since planning, stages every file and renames them into place (new
  files by hard link, or a no-clobber copy where the file system has no hard
  links), restoring the originals on failure; an existing file is never
  overwritten without `--force`; every path stays inside the project,
  refusing symbolic links. `--json` prints a plan described by
  `docs/contracts/gen-plan-v1.schema.json`. Existing files change only at
  the new `// fox:gen:modules` and `// fox:gen:register` markers, which `fox
  new` now writes in `src/lib.rs`, at the one-line `fox-framework`
  dependency and at `[dev-dependencies]`, whose headers are read as TOML
  reads them (spaces, quotes and a trailing comment; anything unreadable is
  refused). `fox new` also adds the `http` and `http-body-util`
  dev-dependencies the generated tests use. Refusals, including a `--write`
  that fails (FOX-G0013, FOX-G0014), carry only their diagnostics, as the
  schema requires, and have codes in the new `FOX-G` family
  (`diagnostics::Source::Generator`, `FOX-G0001` to `FOX-G0014`), with
  hints, and exit 1. `fox mcp` gains the read-only `fox_gen_plan` tool,
  which returns the same plan and never writes. Guide:
  `docs/en/generators.md`.
- Docs: ADR for interactive islands hydrated with WASM, accepted by the owner
  ([#166](https://github.com/lnavarrocarter/fox-framework/issues/166), H14),
  `docs/{en,es}/islands.md`: island modules with typed `State::` fields, a
  closed set of `fox:on-*`/`fox:bind` events, pure `Action::` updates, a
  versioned JSON data block, hydration checked against the server DOM
  (reading live bound values first), precompiled plans embedded in `fox`, a
  CSP without `unsafe-inline` or `unsafe-eval`, a new `FOX-R` area, islands in
  `fox inspect`, and stages I1–I5, with the owner's answers recorded. Nothing
  is implemented; `vision.md` and `sites-web.md` now say so. The guide is
  listed in `llms.txt` as design (like the accepted plugins ADR), as a link
  only, and embedded for `fox mcp`.
- Docs tooling: an entry of `website/llms.json` may set `"full": false` to
  appear in `llms.txt` as a link marked "not in llms-full.txt" while its text
  is left out of `llms-full.txt`; the islands ADR uses it. The flag means "a
  design this fox version does not implement" and is only allowed on a
  `design` guide. Documented in `docs/{en,es}/llms.md` and tested in
  `scripts/test_llms.py`.
- `fox mcp`: every `fox_docs_search` hit and `fox_docs_read` result carries
  the guide's `status` and `notice`, from a table a test checks against
  `website/llms.json` (`unlisted` for an excluded guide). A guide marked
  `"full": false` (today the islands ADR) has the notice "Design, not
  implemented in this fox version"; any other `design` or `planned` guide has
  "Design document: parts may not be built yet; check with fox check or fox
  inspect before relying on it"; the rest have `null`. The notice is shown in
  the search summary and starts the text of every read, whole or one section.
  The server instructions say a status is the kind of document, a notice means
  the guide may describe what this version lacks, and generated code must be
  verified with `fox_check` and the compiler. The output schemas pin the new
  fields. Documented in `docs/{en,es}/mcp.md`.
- README: status badges, a "beta, not for production" notice, the problem
  Fox solves, what 2.0.0-beta.1 does, what comes in beta.2 and before 2.0.0
  stable, and a short summary in Spanish.
- New `fox mcp [--root <dir>]` ([#146](https://github.com/lnavarrocarter/fox-framework/issues/146),
  experimental): a Model Context Protocol server on stdio for coding
  agents, behind the new non-default `mcp` cargo feature (which includes
  `site`; install with `cargo install --path . --locked --features mcp`).
  It uses `rmcp` 3 (the official SDK) with its stdio server only: no HTTP
  transport, no TLS, no client. Tools: `fox_check` (the `fox check --json`
  report), `fox_inspect` (the `fox inspect --json` description; annotated
  as not read-only because it builds the project and runs its
  `examples/fox-describe.rs`, bounded by `timeout_seconds` and
  `build_timeout_seconds`, and stopped with everything it started when the
  client cancels or the server shuts down), and `fox_docs_search` and
  `fox_docs_read` over the EN/ES guides embedded in the binary. Every input
  schema refuses unknown fields; every tool has an output schema; failures
  are tool results with `isError` and `error[<code>]: <message>`. Every path
  argument is canonicalized and must stay inside the root (`..`, absolute
  paths outside it and links that leave it are refused). No tool writes
  files. Without the
  feature `fox mcp` says how to install it and exits 2. New
  `diagnostics::check_project_within`, which never reads a `fox.site.json`
  above a given root. The crate package now includes `docs/en` and
  `docs/es`. Guide: `docs/en/mcp.md`.
- Dependencies: `argon2` 0.6, `sha2` 0.11, `cap-std` and `cap-fs-ext` 4,
  `tokio` 1.54.2, `base64` 0.23. Password hashes keep the same Argon2id
  defaults (`m=19456,t=2,p=1`, 16-byte random salt) and hashes written by
  earlier versions still verify; site inventory digests are unchanged.
- `site::build` now releases its build lock explicitly. Before, the `flock`
  could outlive the build while a child process forked by another thread
  still shared the lock file's open description, so an immediate next build
  could see "site build is locked".
- Stable diagnostic codes and `fox check` ([#145](https://github.com/lnavarrocarter/fox-framework/issues/145)).
  Every template, core configuration and site contract failure has a code
  (`FOX-T`, `FOX-C`, `FOX-K`, plus `FOX-P` for the checker) with a title,
  explanation and fix hint in `diagnostics::catalogue()`; codes are never
  reused, and `docs/contracts/diagnostic-codes.tsv` locks them. Additive
  accessors: `template::Diagnostic::fox_code`, `hint` and `catalogue_entry`,
  `BundleDiagnostic::fox_code`, `ConfigError::fox_code`, `hint` and
  `catalogue_entry`, and `site::SiteError::fox_code`. New
  `diagnostics::Diagnostic` and `Report` (JSON, `format_version: 1`) with
  1-based line/column spans, `site::check` (validates a `fox.site.json`, its
  templates, data and bindings without writing), and
  `diagnostics::check_project_with` with a `Check` extension point. New CLI
  command `fox check [--json] [path]` (exit 0 clean, 1 errors, 2 usage).
  Checking site manifests needs the `site` feature (`cargo install --path .
  --locked --features site`); a `fox` built without it reports each manifest
  as an error (`FOX-P0002`, exit 1), never a pass, as is a walk cut short
  (`FOX-P0004`). Publication rules (limits, output, file count, routes,
  assets, module shadowing) are reported alongside other errors; only the
  total byte limits wait for a clean manifest (`FOX-K0023` note). Templates a manifest
  names but no page imports are compiled too. Symbolic links inside the
  project are followed (loops end); broken or outside links are reported
  (`FOX-P0005` error for a manifest, `FOX-P0006` warning otherwise). A directory link into `node_modules`, `target` or a hidden directory is skipped like that directory, unless it leads straight to a `fox.site.json` (`FOX-P0007` error). Template spans are sharper: duplicate inputs point at the
  name, non-literal defaults at the expression, and HTML rejections such as
  `unsupported_html_element` at the line and column where the offending tag
  starts (LF, CRLF and lone CR all count as line breaks) instead of the
  whole body; line spans are computed only when a failure is reported, so
  a parse allocates nothing per line. An unreadable directory or a non-UTF-8 directory name is an
  error anywhere in the project (`FOX-P0003`, `FOX-P0008`); only a
  non-UTF-8 file name outside every site is a warning (`FOX-P0011`).
  Data-mismatch pointers write keys taken from the data as `*`, so no page
  data reaches a diagnostic, and name the field the engine's validation
  stops at. Templates in a directory inside a site
  (`fox check site/pages`) that no manifest inside it covers are checked
  through the manifest above it, as a single `.fox` path is.
  Guide: `docs/en/diagnostics.md`.
- New `fox inspect [--json]` ([#144](https://github.com/lnavarrocarter/fox-framework/issues/144),
  experimental): describes an app as versioned JSON (`format_version: 1`, `kind: "fox.app"`,
  schema in `docs/contracts/app-description-v1.schema.json`): routes (sorted,
  with name, OpenAPI flag and owning plugin), middleware in order, the plugin
  snapshot, health checks and endpoints, the OpenAPI path, telemetry, enabled
  features and the static schema of `ServerConfig`/`HealthConfig`, never
  config values or secrets. The library side is the pure `App::describe()`
  and `inspect::describe_json` in the new `inspect` module. `fox inspect`
  never runs the server: it builds and runs the package's `fox-describe`
  example (or binary), which builds the app with the same function as
  `main` and prints the description, and fails before building, with the
  five-line file to add, when there is none. `-- --example <name>` or
  `--assume-opt-in -- --bin <name>` choose another target; a target still running 1 s after printing its description is stopped and the description is used; cargo arguments
  pass through unchanged (except `--manifest-path` and `--message-format`,
  which `fox inspect` sets and refuses; `-p` globs are matched); `--timeout` and `--build-timeout` bound the run
  and the build. On Unix the target runs in its own process group, stopped
  as a whole on timeout, failure, SIGINT, SIGTERM, SIGHUP or SIGQUIT (an
  inherited ignored signal stays ignored on Linux, so `nohup` works);
  cargo's group is stopped only on timeout or a signal (SIGTERM, then
  SIGKILL once it is done or after 3 s), so build helpers such as
  `sccache` survive normal runs; a build stopped for terminal input (git
  credentials) fails at once with a hint, and git is told not to prompt.
  `routes[].openapi` is true only for operations mounted with
  `mount_with_openapi`.
  `fox new` refuses names whose crate name is one of the generated
  dependencies (`tokio`, `serde-json`, …) or a sysroot crate (`std`,
  `core`, `alloc`, `test`, `proc-macro`).
  `fox new` projects now build the app in `src/lib.rs` (`pub fn app`),
  serve it from `src/main.rs` and describe it in
  `examples/fox-describe.rs`. New `JsonApi::mount_with_openapi` mounts
  operations and serves their OpenAPI document at a path.
- New `plugins` feature ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137),
  phase 1 of the plugin ADR): `plugins::Plugin`, `PluginRegistrar`,
  `StartContext`, `ShutdownContext` and the typed `PluginError`, plus
  `App::plugin`. Plugins register routes, middleware, health checks, one
  telemetry hook and typed services (`Request::service`,
  `StartContext::service`). Dependencies must be registered first;
  duplicates, unknown dependencies and self-cycles are registration errors.
  `App::bind` starts plugins in order with per-plugin timeouts and rolls back
  on failure; `Server::serve_until` shuts them down in reverse after the
  drain, within the same deadline. `Dispatcher` gains `start`, `shutdown` and
  `plugins` and answers `503` while plugins are not running.
  `App::plugins()` returns a serializable `PluginSnapshot`
  (`format_version: 1`) with each plugin's version, dependencies, state and
  contributions, never config values. A shutdown during start cancels it and
  rolls back (`StartCancelled`); a dropped `Server` shuts its plugins down in
  the background, as does a `bind` cancelled during start; a shutdown makes
  a rollback or another shutdown in progress finish by its deadline and
  returns by it; a start or shutdown cancelled midway leaves the app refusing
  requests until a later shutdown retries what still runs. The
  application's `App::telemetry` always wins over a plugin's hook. `Dispatcher` also gains `start_until`, `shutdown_until` and
  `has_plugins`; `start_until` takes a start and a rollback deadline.
- `fox-lambda` starts the app's plugins during init within the new
  `LambdaConfig::start_timeout` (8 s, plus up to `shutdown_timeout` to roll
  back), fails init with `LambdaError::Plugin`
  (`Fox.Plugin`) when one cannot start, and shuts them down on `SIGTERM`
  within `LambdaConfig::shutdown_timeout` (300 ms). `FoxLambda::start` and
  `FoxLambda::shutdown` are public for custom event loops.
- HTML parsing moves to html5ever 0.40. The parser now pauses at
  `<meta charset>`; Fox keeps feeding it, so documents with that tag keep all
  of their content.
- Templates reject elements other than `<option>`, `<optgroup>` and `<hr>`
  inside `<select>` (and any element inside `<option>`) with
  `unsupported_html_element`. Customizable-select browsers keep that content
  and older ones drop it, so the rendered tree would differ by browser.
- CI uses `actions/checkout@v7`.
- Machine-readable docs ([#143](https://github.com/lnavarrocarter/fox-framework/issues/143)):
  the website build generates `llms.txt` and `llms-full.txt` at the site root
  from the English guides, in the order and with the statuses set in
  `website/llms.json`, and every page links to them in its footer.
  `verify_website.py` checks that their links resolve and that
  `llms-full.txt` stays under 400 KiB. A root `AGENTS.md` lists the setup,
  verify commands, conventions and safety rules for agents changing Fox, and
  `fox new` writes an `AGENTS.md` for agents building the app. New guide:
  `docs/{en,es}/llms.md`.
- The documentation site root shows the English landing page (hero, buttons
  and feature cards) instead of a list of links; its language switch opens
  the Spanish landing.
- `fox-events` feature `nats` ([#129](https://github.com/lnavarrocarter/fox-framework/issues/129)):
  NATS JetStream publisher with publish acknowledgements and `Nats-Msg-Id`
  deduplication (usable by the outbox relay), a durable pull consumer that
  acknowledges only handled envelopes and dead-letters them after
  `max_deliver`, an at-most-once core NATS publisher, a JetStream health
  check and a draining close. rustls with `ring`, no OpenSSL. Token and
  user/password authentication; nkeys wait for an `async-nats` release
  without RUSTSEC-2026-0620.

### Pluggable auth session store (#124)

- New public `auth::SessionStore` trait, with `TokenDigest`, `SessionRecord`
  and `SessionFuture`, and `AuthConfig::session_store` to plug one in. Users,
  roles and content stay in SQLite; the default store is still the SQLite
  `sessions` table, with the same schema and behaviour.
- `fox-redis` gains `RedisSessionStore` behind the new `sessions` feature:
  TTL expiry, Lua scripts for challenge creation, promotion and revocation,
  bounded pending and per-user indexes (`max_sessions_per_user`, default 64),
  keys made only of token digests and user ids.
- A shared conformance suite (`tests/support/session_conformance.rs`) runs
  against SQLite, an in-memory store and, with `FOX_IT_REDIS=1`, Redis.
- With the SQLite default, session checks and changes stay in the same
  transaction as the user, the schema stays at version 1, and every login or
  operation takes one `max_work` permit.
- With an external store, revocation is a per-user session epoch in SQLite:
  `SessionRecord::epoch` is checked on every request, and disabling or
  `revoke_sessions` moves it in the same transaction; deleting sessions from
  the store is best-effort cleanup. Opening a database with an external store
  migrates it additively to schema version 2 (`users.session_epoch`), which
  earlier releases cannot open, and clears the SQLite `sessions` table.
- `RedisSessionStore` requires Redis 7. Its indexes are scored by server-side
  expiry time (the clock of the key TTLs), so only live entries count toward
  the bounds; scripts that add data are flagged so Redis refuses them when out
  of memory instead of failing halfway; the promotion script writes the
  session with its full TTL; and an ambiguous promotion failure is cleaned up
  with a tombstone the script refuses, whatever order the two reach Redis. `TokenDigest` equality is constant-time.
- No breaking change: existing `AuthConfig` constructors and `Auth` methods
  keep their signatures.

## 2.0.0-beta.1 - Operations, data, AI, events and deployment (2026-12-15)

The beta completes the H8–H12 plan agreed after the alpha: the core gains
operational contracts, and each integration ships as its own crate behind the
[adapter contract](docs/en/adapters.md) (explicit validated config, redacted
secrets, typed errors, spans without personal data, a health check and a
graceful close). It is feature-complete for that plan, not a stable or
production-ready release. See the [release notes](docs/en/release-notes.md).

All crates share one version (`2.0.0-beta.1`) and depend on each other with
exact `=` requirements. Nothing is published to crates.io.

### Hardening (#119, closes #92)

- The server survives `accept()` errors, handler and connection-task panics
  (handler panics answer 500), and drains every connection before returning
  the first shutdown error. New `ServerConfig::write_timeout` (30 s) frees
  slots held by clients that do not read the response.
- Router precedence is chosen only among routes for the requested method
  (`HEAD` falls back to `GET`); `405` lists every method in `Allow`.
- Template engine: compile memory has its own ceiling, `data` references are
  charged only for the selected value, covariant arrays/maps are accepted, a
  closed list of elements accepts dynamic `href`/`src`, and the new
  `nested_interactive_content` diagnostic rejects nested `a`/`button`/`form`.
- `fox site preview` accepts the same routes as `build`; the website publisher
  is journaled. Auth runs Argon2 outside the lock and evicts the oldest
  anonymous challenges (`AuthLimits::pending_challenges`). Empty or `null`
  `tool_calls`/`function_call`/`refusal` count as absent in AI responses.

### H8: operations (#103, #104, #105, #106)

- ADR for the adapter crate layout and lockstep versioning (#120).
- `health` feature: liveness and readiness endpoints, required and optional
  checks, readiness that drops to 503 during shutdown.
- `resilience` feature: timeouts, retries with backoff (only for idempotent
  calls), circuit breakers and bulkheads.
- `fox_framework::telemetry` request spans with HTTP semantic conventions and
  no personal data; `fox-otel` exports traces and RED metrics, and optionally
  logs, over OTLP/HTTP.

### H9: data (#107, #108, #109)

- `fox-sql`: PostgreSQL and MySQL/MariaDB over sqlx with pooling,
  transactions, migrations on their own connection, health checks and a
  breaker that counts only infrastructure failures.
- `fox-redis`: cache, shared rate limiting, pub/sub and Redis Streams.
- `fox-mongo` and `fox-dynamodb`: document repositories with optimistic
  concurrency and bounded queries.

### H10: models, agents and vectors (#110, #111, #112)

- `models` feature: the provider-neutral `ChatModel` trait with tools,
  streaming and typed `ModelError`; `ai` gains an OpenAI-compatible
  `ChatClient` on a shared HTTP transport.
- `fox-anthropic`, `fox-ollama` and `fox-github-models` (the Copilot option).
- `fox-agents`: bounded tool loops with validated arguments, an approval hook,
  step/token/time limits and cancellation of running tools at the deadline.
- `fox-vectors` (contract, portable filters, in-memory store), `fox-qdrant`,
  `fox-chroma`, `fox-pinecone`, and the `pgvector` feature of `fox-sql`.

### H11: events and sockets (#113, #114)

- `fox-events`: typed bus with retries and dead letters, a transactional
  outbox over `fox-sql` with a leased relay (PostgreSQL, MySQL/MariaDB), and
  Redis Streams consumer groups. Delivery is at least once.
- `streaming` rooms: join/leave, broadcast, presence, bounded per-connection
  queues, a join authorization hook and a `RoomBackplane` for several
  instances (`fox-redis` feature `rooms`).

### H12: deployment (#115, #116, #117, #118)

- `fox_framework::shutdown_signal()` stops on `SIGTERM` or `SIGINT`, so
  containers, pods and systemd services drain instead of being killed.
- `deploy/`: a multi-stage Docker image and Compose stack (PostgreSQL, Redis,
  OpenTelemetry collector), a Helm chart (Kubernetes 1.30+), a hardened
  systemd unit with Caddy/nginx examples, and a Proxmox LXC recipe; CI builds
  and checks all of them.
- `App::into_dispatcher` runs requests through the normal pipeline without
  sockets; `fox-lambda` uses it for API Gateway (REST and HTTP APIs) and
  Function URLs, with a SAM template.

### Breaking changes since 2.0.0-alpha.1

- `ServerConfig` has a new public field `write_timeout`, and `AuthLimits` a
  new field `pending_challenges`: struct literals need the field or
  `..Default::default()`.
- `fox_framework::ai::ConfigError` has a new variant `Header`; exhaustive
  matches need a new arm.
- Router behavior: with `POST /users/:id` registered, `POST /users/new` now
  reaches that handler instead of answering 405.
- The `ai` feature now also enables `models`, `resilience` and `health`.
- Templates that used dynamic `href`/`src` outside the allowed elements,
  `<base>`, `<embed>`, `<object>`, unreviewed `<link rel>` or nested
  interactive content are now rejected at compile time.

### Known limitations and deferred work

- NATS for `fox-events` ([#129](https://github.com/lnavarrocarter/fox-framework/issues/129))
  and Redis-backed auth sessions ([#124](https://github.com/lnavarrocarter/fox-framework/issues/124))
  are not implemented.
- `fox-lambda` buffers responses: no Lambda response streaming, ALB events or
  API Gateway WebSocket APIs. SSE on Lambda returns once, at the end or at the
  invocation deadline.
- Cross-instance rooms deliver at most once; events published while Redis is
  disconnected are lost. The bus used as an outbox publisher keeps events in
  memory once handed off.
- The LXC script has not run on a real Proxmox host, and the arm64 Lambda
  build and `sam validate` were not exercised in CI.
- No crates.io publication, benchmark, coverage, SLA or production-readiness
  claim. TLS and HTTP/2 still belong to a reverse proxy.

## 2.0.0-alpha.1 - Rust replacement (unreleased)

Breaking, intentionally reduced replacement of the TypeScript/Node.js
implementation. This change does not modify or unpublish existing npm releases.

Added a public independent `FoxFactory`, owned app builder, Fox router and async
middleware over Hyper/Tokio, typed request/response/error APIs, exact route
paths, named parameters, HEAD/405 handling, request and connection limits,
bounded shutdown, a Rust project CLI, integration tests and rustdoc CI.

Removed TypeScript, npm manifests, Next.js, legacy deployment workflows,
unported ecosystem packages and unsupported readiness/performance claims.
See `docs/migration.md` for the complete compatibility boundary.

No release, feature-parity, benchmark or production-readiness claim is made.
The 1.x history is preserved in Git.
