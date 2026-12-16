# Fox Framework

**A Rust web framework that people and models understand the same way.**

Fox started as a framework to help people automate work and write code faster.
Its direction now is to help **language models build software faster and more
safely**, with code, contracts and errors that humans and machines read the
same way. One rule drives every design decision: each API, error, contract and
page of documentation must be readable **and verifiable** by a person and by a
model.

- **Explicit by default:** typed configuration with `validate()`, no hidden
  environment reads, typed errors.
- **Bounded and checkable:** explicit limits on size, time, concurrency,
  retries and render budgets; JSON Schema and OpenAPI 3.1 contracts.
- **A clear AI boundary:** models never run inside the template engine;
  generated data is validated before rendering, and agents act under budgets
  and approval.

Read the [vision](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/vision.md)
([español](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/es/vision.md))
and the planned [H13: AI + human](https://github.com/lnavarrocarter/fox-framework/milestone/13)
work: `fox inspect --json`, fixable diagnostics, an MCP server, safe generators
and a benchmark that measures the result. Models can read the guides as
[`llms.txt`](https://lnavarrocarter.github.io/fox-framework/llms.txt) and
[`llms-full.txt`](https://lnavarrocarter.github.io/fox-framework/llms-full.txt);
coding agents working on Fox start with
[`AGENTS.md`](https://github.com/lnavarrocarter/fox-framework/blob/main/AGENTS.md).

## Status

Fox 2.0.0-beta.1 is a **breaking Rust replacement** for the former TypeScript
framework. It is not feature-compatible with Fox 1.x and has not been released
to crates.io. The npm packages are not Rust bindings. The beta adds health,
resilience and telemetry, database/Redis/document-store adapters, model
providers, agents, vector stores, events, socket rooms and deployment templates
as separate crates; see the [release notes](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/release-notes.md) and the
[changelog](https://github.com/lnavarrocarter/fox-framework/blob/main/CHANGELOG.md). It is a beta, not a stable or production release.

Fox owns its router, middleware pipeline and server lifecycle. Hyper supplies
HTTP/1.1 protocol handling and Tokio supplies asynchronous I/O. No Axum, Actix
or other HTTP application framework is used.

The experimental H2 engine adds a typed `.fox` compiler and bounded HTML
renderer, with registered Rust helpers and JSON Schema export for AI authoring.
Static, HTTP and WASM callers share typed bundle composition, lexical slots,
ordered loops and one render budget. The H3/H4 implementation adds
confined static sites, a preview CLI, bounded HTTP rendering, typed JSON,
explicit OpenAPI 3.1, CORS, peer quotas and transport observations.
The pure evaluator invokes no models. Optional native H5/H6 adapters add a
SQLite-backed content editor, bounded SSE/WebSockets, and configurable AI
generation of validated JSON data outside the engine. This is not a general
JavaScript runtime, a full legacy-adapter port, or a production release.

The bilingual website now renders its landing, guides **and API reference**
through Fox. Python's standard library prepares trusted inputs; an isolated
pinned nightly extracts public API metadata, not rustdoc HTML. No Node service
is required. Publication and real-mobile acceptance remain separate gates.

A separate real-engine browser proof compiles `.fox` inside a WASM Worker,
edits typed JSON and views sandboxed HTML. See the [WASM guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/wasm.md). Desktop Chromium and a mobile-emulated
viewport are checked, **not real Android/iOS devices or native bindings**.
The documentation website remains a prototype, not approved for publication.

[English guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/index.md) |
[Guía en español](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/es/index.md) |
[Roadmap](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/roadmap.md) |
[Contrato `.fox`](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/es/fox-language.md)

## Run from source

Install Rust with rustup, then:
Use `main`; the historical TypeScript 1.x tree is preserved in Git. `marketing` demonstrates shared content
contracts; `web_api` demonstrates actual HTTP rendering and validated JSON.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
cargo run --locked --example hello
# In another terminal:
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/hello/Fox
```

The example listens on `127.0.0.1:3000`. Override it with `FOX_ADDR`, for example
`FOX_ADDR=127.0.0.1:8080 cargo run --locked --example hello`.
Ctrl-C stops accepting connections and drains active requests.

## Public API

The HTTP API requires the `server` feature, enabled by default. For the template
core without HTTP, use `default-features = false`.

```no_run
# #[cfg(feature = "server")]
# mod server_example {
use fox_framework::{FoxFactory, Method, ServerConfig, json, middleware};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = ServerConfig {
        listen_addr: "127.0.0.1:8080".parse()?,
        ..ServerConfig::default()
    };
    let app = FoxFactory::create(config)?
        .middleware(middleware::security_headers)
        .route(Method::GET, "/hello/:name", |request| async move {
            json(&serde_json::json!({ "hello": request.param("name") }))
        })?;
    let server = app.bind().await?;
    println!("Ready at {}", server.local_addr()?);
    // SIGTERM or Ctrl-C: stop accepting and drain connections.
    server.serve_until(fox_framework::shutdown_signal()).await?;
    Ok(())
}
# }
```

The factory is publicly exported, instances are independent, paths have no
implicit `/api` prefix, and readiness is established by successful binding, not
an early callback. Capture an `Arc` in handlers to share application state.

## Create an application

Before a crates.io release, generate against a local checkout:

```sh
cargo run --locked --features site --bin fox -- new ../my-app --framework-path .
cd ../my-app
cargo run
```

Or install the CLI locally with `cargo install --path . --locked --features site` and run
`fox new ../my-app --framework-path /absolute/path/to/fox-framework`.
The CLI never overwrites an existing directory. Omitting `--framework-path`
generates a crates.io dependency; that only works after this version is published.
There is no `npx`, npm runtime, deployment command or controller generator.

## Supported scope

- HTTP/1.1 method routing, named UTF-8 parameters and deterministic literal precedence.
- GET-to-HEAD fallback, explicit HEAD handlers, 404 and 405 with `Allow`.
- Async middleware, short-circuiting, typed JSON and explicit handler errors.
- Body limits, header/request deadlines, connection limits and bounded graceful shutdown.
- Tracing request logging and optional conservative response headers.
- Rust HTTP/site CLIs and runnable examples.
- Experimental typed template engine, normalized HTML, cooperative limits and
  machine-readable content contracts; see the engine guide.
- Shared typed composition for static/HTTP/WASM, confined site build/preview,
  and a real Fox-rendered bilingual guide/API website.
- Opt-in bounded SSR, registered JSON validation/OpenAPI, static snapshots,
  exact CORS, peer token buckets and bounded transport observations.
- Opt-in `auth`: local Argon2id identities, revocable hashed sessions, Origin/CSRF
  checks, transactional SQLite permissions and a Fox-rendered content editor.
- Opt-in `streaming`: bounded SSE and WebSockets with explicit Origin policy
  and upgraded connections tracked through server shutdown, plus bounded
  rooms with presence and a pluggable cross-instance backplane.
- Opt-in `ai`: configurable OpenAI-compatible generation of data validated
  against the same engine schema, with no automatic generated-source execution.

Since the beta, separate crates cover PostgreSQL/MySQL, Redis, MongoDB,
DynamoDB, Anthropic/Ollama/GitHub Models, agents, vector stores, events,
deployment templates and AWS Lambda. Other historical identity adapters,
plugins, NATS and the Next.js website are **not ported**. TLS and HTTP/2
remain outside this beta. Put public deployments behind an
appropriately configured TLS reverse proxy. Header middleware is not an
authentication or CSRF system. No benchmark, coverage or production-readiness
claims are made.

The engine requires reviewed templates. Generated source needs review and an
isolated preview; compilation is not HTML sanitization or a native-helper
sandbox. See the implemented composition/site/HTTP guides alongside the
[engine guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/engine.md).

The H5/H6 work is merged and follows the
[owner-selected contract](https://github.com/lnavarrocarter/fox-framework/pull/87).
See the paired [auth](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/auth.md),
[realtime](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/realtime.md),
[AI](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/ai.md) and
[mobile acceptance](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/mobile-acceptance.md) guides.
H7 remains gated by physical Safari/iPhone and Chrome/Android reports and owner
review. A desktop smoke report is not physical-device acceptance.

## Validation and documentation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
cargo test --workspace --all-features --doc --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --lib --locked
cargo doc --no-deps --lib --open
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
RUSTDOCFLAGS="-D warnings" python3 scripts/docs.py build
```

Install metadata-only `nightly-2026-11-30` before the website build.
Open `target/fox-website-source/dist/index.html`, or run
`cargo run --locked --features site --bin fox -- site preview target/fox-website-source/fox.site.json`.
Fox renders every page; public API metadata excludes private items.
Checks cover paired guides, links, API anchors and source-publication boundaries,
not semantic translation accuracy or real-device compatibility.

```sh
cargo run --locked --features site --bin fox -- site new ../my-site
cargo run --locked --features site --bin fox -- site build ../my-site/fox.site.json
cargo run --locked --features site --bin fox -- site preview ../my-site/fox.site.json
```

See the [migration guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/migration.md),
[architecture](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/architecture.md)
and [contributing guide](https://github.com/lnavarrocarter/fox-framework/blob/main/CONTRIBUTING.md).
The documentation workflow builds the real Fox website on PRs and deploys
static pages only after a push to `main` or a manual run on `main`.

MIT licensed. Historical TypeScript sources are available in Git history at
`fd888a62bd762a986094cfb9b9ca9a216034a3c0`.
