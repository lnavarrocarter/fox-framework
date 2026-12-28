# AGENTS.md

Instructions for coding agents working on this application. It is a Rust HTTP
server built with Fox (`fox-framework` 2.0.0-beta.1), created by `fox new`.
Fox is a beta: check a feature's status in the guides before you use it.

## Build, test and run

```sh
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run
```

`cargo run` listens on `FOX_ADDR` (default `127.0.0.1:3000`); `RUST_LOG` sets
the log filter (default `info`). Try `curl http://127.0.0.1:3000/health`.
Ctrl-C or SIGTERM drains open connections before the process exits.

A change is done when build, tests, fmt and clippy pass, not when it compiles.

`fox check --json` reports problems in `.fox` templates and site files as
JSON diagnostics with a stable code (`FOX-T0063`…), the file, the line and
column, and a fix hint; it exits 1 when there are errors. Fix by `code` and
`hint`, not by parsing `message`. Install `fox` with the `site` feature
(`cargo install --path <fox-framework> --locked --features site`): a `fox`
without it cannot check `fox.site.json` and fails with `FOX-P0002`. Configuration errors in Rust also carry a
code: `ConfigError::fox_code()` and `hint()`.

## Inspect the app

```sh
fox inspect          # short summary
fox inspect --json   # routes, middleware, plugins, health checks, OpenAPI path,
                     # features and config schema, as versioned JSON
```

`fox inspect` builds and runs `examples/fox-describe.rs`, which calls the
same `app()` as `src/main.rs` and prints its description without binding or
serving. The output never contains config values or secrets. Read it before
changing routes, and check it again after.

## Generate routes, plugins and adapters

```sh
fox gen route users --method GET --path /users/:id   # dry run: prints the diff
fox gen route users --method GET --path /users/:id --write
fox gen plugin audit_log --write
fox gen adapter billing --write
```

`fox gen` (experimental) writes `src/routes/<name>.rs`, `src/plugins/<name>.rs`
or `src/adapters/<name>.rs` with tests, and registers it with one line in
`pub fn app`. Without `--write` it is a dry run that writes nothing; it never
overwrites a file without `--force`; `--json` prints the plan. It changes
existing files only at the marker lines `// fox:gen:modules` and
`// fox:gen:register` in `src/lib.rs` (keep them, once each), the
`fox-framework` line of `Cargo.toml` (to enable `plugins` or `health`) and
`[dev-dependencies]`. The first adapter also mounts `GET /healthz` and
`GET /readyz` with one `app.health_endpoints(...)` line; `/readyz` answers
503 until each adapter's `Client::ping` is written. A refusal has a `FOX-G`
code and a hint. After
writing, run the build, test, fmt and clippy commands above and `fox inspect`.

## Fox over MCP

A `fox` installed with the `mcp` feature
(`cargo install --path <fox-framework> --locked --features mcp`) serves these
checks to an MCP client on stdio: `claude mcp add fox -- fox mcp --root .`.
Its tools are `fox_check` and `fox_inspect` (the same JSON as above;
`fox_inspect` builds the project and runs `examples/fox-describe.rs`),
`fox_gen_plan` (the `fox gen --json` dry run, which never writes), and
`fox_docs_search` and `fox_docs_read` over the guides of this Fox version.
Every path argument must stay inside the root, and no tool writes files;
`fox_inspect` still runs cargo and this project's code, which are not confined.

## Where things live

- `src/lib.rs`: `pub fn app(config: ServerConfig)` builds the app:
  middleware and routes, then one `let app = <module>::register(app)?;` line
  per generated route, plugin or adapter. Keep it free of side effects (no connections, no
  environment reads); connect in a plugin's `start` or after `bind`. A route is
  `.route(Method::GET, "/hello/:name", |request| async move { ... })?`; read
  path parameters with `request.param("name")` and JSON bodies with
  `request.json::<T>()`. Handlers return `Result<Response, HttpError>`:
  `json(&value)` and `Ok(text(...))` build responses, and `HttpError::bad_request`,
  `not_found` and the like build errors.
- `src/main.rs`: reads the environment, builds the `ServerConfig`, calls
  `app(config)`, binds and serves.
- `examples/fox-describe.rs`: what `fox inspect` runs. It calls
  `app(ServerConfig::default())` and prints
  `fox_framework::inspect::describe_json(&app)`; keep it that way.
- Configuration: `ServerConfig` in `src/main.rs` holds the listen address and
  limits (body size, timeouts, connections). Environment variables are read
  there, by the application; Fox itself never reads them.
- Templates: this project has none. `.fox` templates and static sites are a
  separate, experimental part of Fox (`fox site new`); see the engine and
  sites guides before adding them.
- `Cargo.toml`: the `fox-framework` dependency. Optional features (`health`,
  `resilience`, `streaming`, `auth`, `site`, `ai`, `models`) and adapter
  crates (`fox-sql`, `fox-redis`, `fox-agents`…) are opt-in. Fox is not on
  crates.io: take every Fox crate from the same Git tag or checkout.

## Conventions

- Keep configuration explicit: build config values in `main`, read
  environment variables only there, and call `validate()` where a config
  type has one.
- Return typed errors instead of panicking; a panic in a handler becomes a 500.
- Do not log secrets, tokens or personal data.
- Add a test for every route you add. Build the app with `app(...)`;
  `App::into_dispatcher()` runs the full request pipeline without a socket.
  Build its `http::Request` and read the body with the `http` and
  `http-body-util` dev-dependencies; the tests `fox gen` writes show how.
- Do not use anything the guides mark as planned or design only. Do not add
  a dependency without a reason.

## Fox documentation

- <https://lnavarrocarter.github.io/fox-framework/llms.txt>: index of the
  guides for models, with a status for each.
- <https://lnavarrocarter.github.io/fox-framework/llms-full.txt>: the full
  text of those guides in one file.
- <https://lnavarrocarter.github.io/fox-framework/en/index.html>: guides for
  people, also in Spanish.
- <https://lnavarrocarter.github.io/fox-framework/fox_framework/index.html>:
  API reference.
