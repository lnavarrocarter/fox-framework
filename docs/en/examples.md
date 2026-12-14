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
website still uses Python/rustdoc and is not approved for public product launch.

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
```

Open `target/doc/index.html`, or serve the generated directory locally:

```sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory target/doc
```

Visit `http://127.0.0.1:8000/`. Stop with Ctrl-C.
This is Python's local static server, **not an implemented `fox preview` command**.
The website needs Python 3, Git and the pinned Rust toolchain, not Node.js.
It is a provisional Python/rustdoc site; migration to Fox belongs to H3.
