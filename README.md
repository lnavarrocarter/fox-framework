# Fox Framework

Fox 2.0.0-alpha.1 is a **breaking, reduced Rust replacement** for the former
TypeScript framework. It is not feature-compatible with Fox 1.x and has not
been released to crates.io. The npm packages are not Rust bindings.

Fox owns its router, middleware pipeline and server lifecycle. Hyper supplies
HTTP/1.1 protocol handling and Tokio supplies asynchronous I/O. No Axum, Actix
or other HTTP application framework is used.

The experimental H2 branch adds a typed `.fox` compiler and bounded HTML
renderer, with registered Rust helpers and JSON Schema export for AI authoring.
Static and dynamic callers share the same render API. It invokes no models
and is not a full JavaScript runtime, site builder or production-ready engine.

The provisional bilingual website lives on `docs/bilingual-website`, stacked
on the engine conformance PR. Its landing, guides and runnable-example catalog
use the existing Python/rustdoc generator, without Node. Migration of the
website to Fox itself is later H3 work, not an implemented capability.

The `feat/wasm-mobile-mvp` branch adds a separate real-engine browser proof:
compile `.fox` inside a WASM Worker, edit typed JSON and view sandboxed HTML.
See the [WASM guide](https://github.com/lnavarrocarter/fox-framework/blob/feat/wasm-mobile-mvp/docs/en/wasm.md). Desktop Chromium and a mobile-emulated
viewport are checked, **not real Android/iOS devices or native bindings**.
The documentation website remains a prototype, not approved for publication.

[English guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/index.md) |
[Guía en español](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/es/index.md) |
[Roadmap](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/roadmap.md) |
[Contrato `.fox`](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/es/fox-language.md)

## Run from source

Install Rust with rustup, then:
Before this migration is merged, check out `migration/rust-framework` before
running Cargo commands.
The experimental engine is on `feat/h2-template-engine`, stacked on the
unmerged migration and contract PRs. Run `cargo run --locked --example marketing`
there for the schema/compile/render example with human and simulated AI content.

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
    server.serve_until(async {
        tokio::signal::ctrl_c().await.expect("cannot receive Ctrl-C");
    }).await?;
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
cargo run --locked --bin fox -- new ../my-app --framework-path .
cd ../my-app
cargo run
```

Or install the CLI locally with `cargo install --path . --locked` and run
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
- A Rust project CLI, runnable example, Cargo tests and static rustdoc.
- Experimental typed template engine, normalized HTML, cooperative limits and
  machine-readable content contracts; see the engine guide.

Authentication, databases, model providers, agents, vectors, caching, events, plugins,
cloud deployment and the Next.js website are **not ported**. TLS, HTTP/2 and
WebSockets are also outside this alpha. Put public deployments behind an
appropriately configured TLS reverse proxy. Header middleware is not an
authentication or CSRF system. No benchmark, coverage or production-readiness
claims are made.

The engine requires reviewed templates. Generated source needs review and an
isolated preview; compilation is not HTML sanitization or a native-helper
sandbox. Layouts/components/loops, site commands and dedicated HTTP template
integration are not included. See the
[engine guide](https://github.com/lnavarrocarter/fox-framework/blob/feat/h2-template-engine/docs/en/engine.md).

## Validation and documentation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo test --doc --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --lib --locked
cargo doc --no-deps --lib --open
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
RUSTDOCFLAGS="-D warnings" python3 scripts/docs.py build
```

On `docs/bilingual-website`, open `target/doc/index.html` after the Python build
for the landing, English/Spanish guides, examples and API navigation.
Python 3 uses only its standard library; rustdoc renders
the Markdown. Checks cover counterpart files and local links, not semantic
translation accuracy or execution of proposed `.fox` samples.

See the [migration guide](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/migration.md),
[architecture](https://github.com/lnavarrocarter/fox-framework/blob/main/docs/en/architecture.md)
and [contributing guide](https://github.com/lnavarrocarter/fox-framework/blob/main/CONTRIBUTING.md).
The documentation workflow builds paired guides and rustdoc on PRs and deploys
static pages only after a push to `main` or a manual run on `main`.

MIT licensed. Historical TypeScript sources are available in Git history at
`fd888a62bd762a986094cfb9b9ca9a216034a3c0`.
