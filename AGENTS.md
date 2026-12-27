# AGENTS.md

Instructions for coding agents that change Fox itself. To build an application
*with* Fox, read the published guides instead:
<https://lnavarrocarter.github.io/fox-framework/llms.txt>.

Fox is a Rust web framework, `2.0.0-beta.1`. It exists so that models and the
people working with them build faster and more safely, so every API, error and
page of documentation must be readable and verifiable by both. Do not claim
anything is implemented, measured or production-ready unless a test shows it.

## Setup

- Rust comes from rustup, pinned by `rust-toolchain.toml` (1.100.1 with
  rustfmt and clippy). If your shell manages tools with mise, run
  `eval "$(mise env -s bash)"` first so `cargo` is rustup's.
- The website build also needs `rustup toolchain install nightly-2026-11-30 --profile minimal`
  (structured rustdoc JSON only).
- Scripts use Python 3's standard library. The browser proof needs Node 22+
  and an installed Chromium (`CHROME_BIN`). Node is not needed otherwise.

## Repository layout

| Path | Contents |
| --- | --- |
| `src/` | The `fox-framework` crate: router, server, middleware, `template` engine, `diagnostics` (codes, `fox check`), `inspect` (`App::describe`), `site`, `auth`, `streaming`, `health`, `resilience`, `models`, `ai` (features in `Cargo.toml`) |
| `src/bin/fox.rs` | The `fox` CLI: `fox new` (templates in `src/scaffold/`), `fox check` (`src/bin/fox/check.rs`), `fox gen` (`src/bin/fox/generate.rs`), `fox inspect` (`src/bin/fox/inspect.rs`), `fox mcp` (`src/bin/fox/mcp.rs`, the guides it embeds in `src/bin/fox/docs.rs`; `mcp` feature) and `fox site new/build/preview` |
| `crates/` | One crate per integration (`fox-sql`, `fox-redis`, `fox-agents`, `fox-events`…), versioned in lockstep |
| `tests/`, `examples/` | Core integration tests and runnable examples |
| `deploy/` | Docker, Compose, Helm, systemd, LXC and Lambda templates, and the `deploy/app` crate |
| `docs/en/`, `docs/es/` | Paired guides; `docs/contracts/` holds the engine's JSON contracts |
| `scripts/`, `website/` | Docs checks, the website generator and its verifier; `website/llms.json` orders `llms.txt` |
| `fuzz/` | Separate fuzz workspace with its own nightly toolchain |

## Verify a change

Run what CI runs (`.github/workflows/ci.yml` and `docs.yml`) for what you
touched. For Rust:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
cargo test -p fox-framework --no-default-features --lib --test template --test composition --locked
cargo test -p fox-framework --locked --test check_without_site
cargo test --workspace --all-features --doc --locked
cargo test -p fox-framework --no-default-features --doc --locked
```

For documentation, scripts or the website:

```sh
python3 scripts/docs.py check
python3 -m unittest discover -s scripts -p 'test_*.py'
RUSTDOCFLAGS="-D warnings" python3 scripts/docs.py build
CHROME_BIN=chromium python3 scripts/verify_website.py target/fox-website-source/fox.site.json --metadata target/api-metadata/doc/fox_framework.json --browser
```

Integration tests against real services skip unless their variable is set,
for example `FOX_IT_POSTGRES=1` with `FOX_IT_POSTGRES_URL`; see `ci.yml` for
each service. A change is done when these pass, not when it compiles.

## Conventions

- Routing and middleware stay Fox-owned. No HTTP application framework,
  `unsafe` code, global singletons or implicit route prefixes.
- Adapters (see `docs/en/adapters.md`) take explicit configuration structs
  with bounded limits and `validate()`, and never read environment variables
  themselves; the application does.
- Secrets are redacted in `Debug` output and errors.
- Spans follow `docs/en/telemetry.md`, with no personal data, secrets or
  high-cardinality values.
- Errors are typed enums, mapped to the core categories, not strings to parse.
- `fox gen` edits existing files only at the `// fox:gen:modules` and
  `// fox:gen:register` markers of `src/scaffold/lib.rs`. Changing the
  scaffold or a generator template means the generated project must still
  pass `cargo fmt --check`, clippy and its tests (`tests/generate.rs`).
- A new template diagnostic kind, `ConfigError` message or site error needs
  an entry with a hint in `src/diagnostics/catalogue.rs` (tests enforce it).
  `FOX_BLESS=1 cargo test --all-features --test diagnostic_catalogue` appends the code
  to `docs/contracts/diagnostic-codes.tsv` and regenerates the catalogue in
  `docs/{en,es}/diagnostics.md`. Never renumber, reuse or delete a code; mark
  it `Status::Reserved`.
- Every adapter has offline unit tests and integration tests gated by
  `FOX_IT_<SERVICE>=1`, run in CI against service containers.
- New dependencies need a reason in the issue; TLS is `rustls` only.
- Every guide exists in `docs/en/` and `docs/es/` with the same name and the
  same code samples. Keep "available", "approved direction", "proposed" and
  "planned" distinct. A new English guide must be listed or excluded in
  `website/llms.json`.
- Add user-visible changes to `CHANGELOG.md` under `## Unreleased`.

## Safety rules

- Never publish to crates.io, create tags or releases, or merge a pull request.
  The owner does these.
- Never commit secrets, tokens or credentials, including in tests, fixtures and
  examples.
- Work on a branch and open a pull request; do not push to `main`.
- Do not weaken, skip or delete a check or test to make it pass; fix the
  cause. Website inventory conflicts are resolved explicitly, not by deleting
  `target/` (see `website/README.md`).
