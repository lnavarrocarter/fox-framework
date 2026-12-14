# Getting started: available today

[Guide](index.md) | [Español](../es/getting-started.md)

## Run the Rust HTTP example

Install rustup and Python 3 for the documentation tools. Rustup installs the
toolchain pinned by this checkout. Node.js and npm are not required.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Before the stacked Rust/website PRs merge, use the website branch, which
includes the engine and its conformance tests:

```sh
git switch docs/bilingual-website
```

After those PRs merge, use `main`. No Rust release is published. Then:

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

This generates a Rust HTTP app, **not a `.fox` site**. The local dependency is
required until this crate version is published. Existing directories are not
overwritten. `fox build`, `fox preview` and template generators are planned,
not current CLI commands.

## Documentation and checks

From the Fox checkout:

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/docs.py build
cargo test --doc --locked
```

Open `target/doc/index.html` for the bilingual landing, guides, examples and API.
The builder uses standalone rustdoc Markdown rendering and local CSS, not Next.js
or Fox itself. Source links are pinned to the built Git commit. Spanish pages
declare their document language and the language switch preserves the page.
The README Rust example is checked as a doctest; executable template examples
and shared contracts have real-engine tests. Historical proposed syntax is not
therefore fully implemented.

For full Rust checks see [the README](../../README.md). For future websites,
start with [the language contract](fox-language.md) and [roadmap](roadmap.md),
not an unsupported command. See [website preview commands](examples.md#build-this-documentation-website);
public Pages deployment remains gated on `main`, not a PR build.
