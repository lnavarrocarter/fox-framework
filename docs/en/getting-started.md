# Getting started: available today

[Guide](index.md) | [Español](../es/getting-started.md)

## Run the Rust HTTP example

Install rustup and Python 3 for the documentation tools. Rustup installs the
toolchain pinned by this checkout. Node.js and npm are not required.

```sh
git clone https://github.com/lnavarrocarter/fox-framework.git
cd fox-framework
```

Before the Rust/documentation PRs merge, check out `docs/h1-fox-contract`.
After merging, use `main`. Then:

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

Open `target/doc/index.html` for the bilingual guide and API navigation.
The builder uses standalone rustdoc Markdown rendering, not Next.js.
The existing Rust README example is checked as a doctest. Proposed `.fox`
samples cannot be executed or validated by the current engine.

For full Rust checks see [the README](../../README.md). For future websites,
start with [the language contract](fox-language.md) and [roadmap](roadmap.md),
not an unsupported command.
