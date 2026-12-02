# Runnable examples

[Guide](index.md) | [Español](../es/examples.md)

These examples run against the experimental Rust source, not a crates.io
release or the legacy TypeScript default branch. Follow the
[setup guide](getting-started.md) before running them.

## HTTP: a server you can call

```sh
cargo run --locked --example hello
```

From another terminal:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/hello/Fox
```

The [source](../../examples/hello.rs) demonstrates routing, middleware and
graceful shutdown. It starts a local HTTP server; use Ctrl-C to stop it.
It does not render a `.fox` website.

## Templates: human and simulated generated data

```sh
cargo run --locked --example marketing
```

The [source](../../examples/marketing.rs) registers a closed `Page` schema and
`text.upper`, compiles a template, exports its generation contract and prints
two complete HTML documents. Human data and simulated generated JSON use the
same renderer. This command makes no model/network calls, writes no website
and starts no preview server.

## Check the behavior

The [web/API example](../../examples/web_api.rs) adds actual Fox HTTP rendering,
typed JSON and explicitly mounted OpenAPI:

```sh
cargo run --locked --example web_api
```

See [HTTP adapters](http-adapters.md) and [real site commands](sites.md).

```sh
cargo test --locked --test template
cargo test --locked --lib template::conformance -- --nocapture
cargo test --locked --doc
```

See [conformance evidence and exclusions](engine.md#executable-shared-contracts).
The executable sources are authoritative for these examples; historical H1
design samples are not a promise that every proposed construct is implemented.

## Build this documentation website

For real `.fox` compilation inside the browser, follow the separate
[WebAssembly MVP guide](wasm.md). It uses the engine; this documentation
website now renders all pages through Fox, but is not approved for public launch.

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
```

Install isolated `nightly-2026-11-30` for public API metadata first.
Open `target/fox-website-source/dist/index.html`, or preview the frozen publication:

```sh
cargo run --locked --features site --bin fox -- site preview target/fox-website-source/fox.site.json
```

Visit `http://127.0.0.1:4173/`. Stop with Ctrl-C.
Python 3/Git prepare inputs; stable Rust renders HTML with Fox, while isolated
nightly extracts structured API metadata. No Node service or rustdoc HTML is used.
Real-device and publication gates remain open.
