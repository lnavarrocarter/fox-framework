# Getting started: available today

[Guide](index.md) | [Español](../es/getting-started.md)

## Run the Rust HTTP example

Install rustup and Python 3 for the documentation tools. Rustup installs the
toolchain pinned by this checkout. Node.js and npm are not required.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Use `main`, which includes the engine and its conformance tests. No Rust
release is published to crates.io. Then:

```sh
cargo run --locked --example hello
```

From another terminal:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/hello/Fox
```

Set `FOX_ADDR` to change the actual bind address. Ctrl-C requests graceful
shutdown. The [example source](../../examples/hello.rs) demonstrates independent
configuration, explicit readiness, JSON routes and middleware.

## Generate an HTTP application

```sh
cargo run --locked --bin fox -- new ../my-app --framework-path .
cd ../my-app
cargo run
```

This generates a Rust HTTP app, **not a `.fox` site**: `src/lib.rs` builds
the app (`pub fn app`), `src/main.rs` serves it, and `examples/fox-describe.rs`
describes it for [`fox inspect`](inspect.md). The local dependency is
required until this crate version is published. Existing directories are not
overwritten. For actual `.fox` sites use the separate explicit
[`fox site new/build/preview` commands](sites.md), not top-level `fox build`.

## Documentation and checks

From the Fox checkout:

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
rustup toolchain install nightly-2026-11-30 --profile minimal
python3 scripts/docs.py build
cargo test --doc --locked
```

Open `target/fox-website-source/dist/index.html` for landing, guides and API.
Python prepares trusted inputs and public metadata; Fox renders every page.
No rustdoc HTML/Next.js service is used. Source links pin the built commit. Spanish pages
declare their document language and the language switch preserves the page.
The README Rust example is checked as a doctest; executable template examples
and shared contracts have real-engine tests. Historical proposed syntax is not
therefore fully implemented.

For full Rust checks see [the README](../../README.md). For websites,
start with [implemented site support](sites.md) and [roadmap](roadmap.md).
See [website preview commands](examples.md#build-this-documentation-website);
public Pages deployment remains gated on `main`, not a PR build.
