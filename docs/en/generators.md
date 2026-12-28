# Generators: `fox gen route|plugin|adapter`

[Guide](index.md) | [Español](../es/generators.md)

`fox gen` adds a route, a plugin or an adapter to a project made by
[`fox new`](getting-started.md) ([#147](https://github.com/lnavarrocarter/fox-framework/issues/147)).
It writes idiomatic code that compiles, passes `cargo fmt --check`,
`cargo clippy -D warnings` and its own tests, and registers it in
`pub fn app` so [`fox inspect`](inspect.md) lists it. A coding agent and a
person get the same code from the same command, and see every change as a
diff before anything is written. Status: **experimental**; the JSON plan is
versioned and stable within `format_version` 1.

```sh
fox gen route users --method GET --path /users/:id
fox gen route users --method GET --path /users/:id --write
fox gen plugin audit_log --write
fox gen adapter billing --timeout-ms 2000 --write
fox gen route users --json
```

## Dry run, `--write` and `--force`

Without `--write`, `fox gen` is a **dry run**: it reads the project, prints
the unified diff of every file it would create or change, and writes
nothing. There is no `--dry-run` flag; passing one is a usage error that
says so. The dry run is the default because it is the safe and reviewable
step for both readers: an agent can show or check the diff, a person can
read it, and changing the project always takes one explicit flag.

- `--write` applies the plan. It first checks that every file is still as
  it was when planned (otherwise `FOX-G0013`, nothing written), then writes
  each file to a temporary file beside its target and renames them into
  place. If any step fails, the files already replaced are restored and the
  temporary files removed, so the project is changed completely or not at
  all (`FOX-G0014` says which).
- An existing file is never overwritten without `--force`. Generated modules
  are new files; asking for one that exists is `FOX-G0003`. With `--force`
  the module file is regenerated (action `overwrite`, losing your edits to
  it) and its registration lines, already present, are not added again.
- `--json` prints the plan as JSON instead of text (see below).
- `--project <dir>` names the project; the default is the current directory.
  The plan's command repeats it, so the printed `Apply with:` line writes
  into the same project when run from the same directory.

Exit status: 0 when planned (or written), 1 when refused, with diagnostics,
2 for a usage error (unknown option, missing name). `fox gen route --help`
lists every option.

## What each generator writes

Every generator writes one module with tests, declares it, registers it with
one line in `pub fn app`, and enables what it needs in `Cargo.toml`. Every
`<name>` is snake_case and becomes the module name.

| Command | Options (defaults) | New files | Registers |
| --- | --- | --- | --- |
| `fox gen route <name>` | `--method GET\|POST\|PUT\|PATCH\|DELETE` (`GET`), `--path` (`/<name with - for _>`) | `src/routes/<name>.rs`, `src/routes.rs` the first time | the route |
| `fox gen plugin <name>` | `--path` of its route (`/<name with - for _>`), `--depends-on <plugin>` repeatable | `src/plugins/<name>.rs`, `src/plugins.rs` | the plugin `<name with - for _>` and its `GET` route |
| `fox gen adapter <name>` | `--timeout-ms 1-5000` (`2000`) | `src/adapters/<name>.rs`, `src/adapters.rs` | the health check `<name>`; the first adapter also mounts `GET /healthz` and `GET /readyz` |

**Route.** `src/routes/<name>.rs` holds `pub const METHOD`, `pub const PATH`,
`pub fn register(app: App) -> Result<App, RouteError>` and
`pub async fn handle(request: Request) -> Result<Response, HttpError>`, which
answers JSON with the route pattern as `route` and the path parameters
under `params` (so a parameter named `route` cannot replace a key);
`POST`, `PUT` and `PATCH` routes also parse a JSON body and echo it as
`received`. Its
tests run the route alone through `App::into_dispatcher()` (the full request
pipeline, without a socket) and check that `app()` registers it.

**Plugin.** `src/plugins/<name>.rs` follows the [plugin ADR](plugins.md):
an explicit `Config` with `validate()` and a `Default`, checked in the
constructor; a `State` service and a `GET` route added in `register`, which
does no I/O; `start` and `shutdown` for async work; `depends_on` when
`--depends-on` is given. `register(app)` uses `Config::default()`, and
`register_with(app, config)` takes a config built in `main`. It enables the
`plugins` feature. Its tests start the app as `pub fn app` builds it, call
the route, shut it down, and check the config bounds. A dependency must be a
plugin made by `fox gen plugin` and registered already, so registration
order stays a valid start order.

**Adapter.** `src/adapters/<name>.rs` follows the
[adapter contract](adapters.md): a `Config` (`endpoint`, `api_key`,
`timeout`) with bounded limits and `validate()`, never read from the
environment; `api_key` redacted from `Debug`; a typed `Error` with
`From<Error> for HttpError` (500 for configuration, 503 for an unavailable
service); a `Client`; and a required `Health` check with the config's
timeout, registered on the app. It enables the `health` feature. The
first adapter also adds
`let app = app.health_endpoints(fox_framework::health::HealthConfig::default())?;`
after its registration line, which mounts liveness at `GET /healthz` and
readiness at `GET /readyz` ([health](health.md)); later adapters' checks join
the same readiness report, and the line is not added again, nor when
`src/lib.rs` already calls `health_endpoints(`. The generated
`Client::ping` makes no network call: it returns `Error::NotImplemented`,
so `GET /readyz` answers `503` (**fails closed**) until you write the
service's cheapest call there and add the crate it needs. Its tests check
the config bounds, the redaction and the health check registration.

The adapter's timeout is at most 5 s (`--timeout-ms` 1 to 5000, and
`MAX_TIMEOUT` in the generated module): `HealthConfig::default()` gives the
readiness endpoint a `total_timeout` of 5 s, which caps every check, so a
longer check timeout would never take effect. To allow more, raise the
`total_timeout` in that `health_endpoints` line and `MAX_TIMEOUT` together.

Every generated module documents what to change and what to keep in step.
The generated code has no `TODO` that breaks the build.

## Insertion points

`fox gen` never edits arbitrary code. It writes new files and changes
existing ones only at these documented places:

- `src/lib.rs`: a `pub mod routes;` (or `plugins`, `adapters`) line just
  above the `// fox:gen:modules` marker, in the byte order rustfmt sorts
  module declarations in (`v10` before `v2`: the 2024 style's version
  sort applies to `use` lists, not to `mod` lines), and one `let app = <module>::<name>::register(app)?;`
  line just above `// fox:gen:register`, with the marker's indentation, so
  registrations stay in generation order (plus, for the first adapter, the
  `health_endpoints` line above). A declaration with any visibility
  (`mod routes;`, `pub(crate) mod routes;`) counts as present.
- `src/routes.rs`, `src/plugins.rs`, `src/adapters.rs`: created by `fox gen`
  with their own `// fox:gen:modules` marker, which takes the
  `pub mod <name>;` lines.
- `Cargo.toml`: the `fox-framework` line of `[dependencies]`, when it is one
  line (`"<version>"` or `{ ... }`), gets the `features` it needs; and the
  `http` and `http-body-util` dev-dependencies the tests use are added after `[dev-dependencies]` (or in a new table at the end) when
  missing. A dotted key (`http.workspace = true`) or a
  `[dev-dependencies.http]` table counts as present. Table headers are
  read as TOML reads them: `[ dev-dependencies ]`, `["dev-dependencies"]`
  and `[dev-dependencies] # tests` are the same table, and a header it
  cannot read, or a table given twice, is `FOX-G0010`.

A line that is already there is not added again. `fox new` writes both
markers and the dev-dependencies:

```rust
use fox_framework::{App, FoxFactory, Method, ServerConfig, json, middleware};
use serde_json::json;

// fox:gen:modules (`fox gen` adds `pub mod` lines above this line)

pub fn app(config: ServerConfig) -> Result<App, Box<dyn std::error::Error>> {
    let app = FoxFactory::create(config)?
        .middleware(middleware::request_logging)
        .route(Method::GET, "/", |_| async {
            json(&json!({ "message": "Hello Fox!" }))
        })?;
    // fox:gen:register (`fox gen` adds `let app = ...;` lines above this line)
    Ok(app)
}
```

A marker that is missing or repeated is `FOX-G0009`, with the exact line to
add and where: projects created before `fox gen`, or whose markers were
removed, need the two lines above added once. A `[dependencies.fox-framework]`
table, a multi-line entry, a trailing comment or `workspace = true` is
`FOX-G0010`, which names the features to add by hand. A `src/routes/mod.rs`
layout is refused too: generated modules are listed in `src/routes.rs`.

Every path `fox gen` reads or writes is a plain relative path inside the
project root. A symbolic link on the way (for example `src/routes` pointing
elsewhere) is `FOX-G0011`, so a link cannot redirect a write out of the
project.

## Names and collisions

`<name>` is a lowercase ASCII letter followed by lowercase letters, digits
and single `_`, at most 48 bytes, without a trailing `_` (`FOX-G0001`, with a
suggestion such as `user_audit` for `userAudit`). Rust keywords, including
`gen`, and the crates the generated code uses (`std`, `http`, `serde_json`,
`tokio`...) are `FOX-G0002`, and so are `routes`, `plugins` and
`adapters`, the module lists themselves (`routes::routes` fails clippy's
`module_inception`).

A route path starts with `/`, has no empty segment or trailing `/`, is at
most 200 bytes, and has segments of `A-Z a-z 0-9 . _ ~ -` or `:param` with a
snake_case name used once (`FOX-G0005`). A plugin's route takes no
parameters. Before planning, `fox gen` scans `src/` for routes with the same
method and the same shape (equal literal segments, parameters in the same
places), as Fox's router compares them: a literal `Method::GET, "/path"` (as
in `.route(Method::GET, "/path", ...)`) or a generated module's `METHOD` and
`PATH`. A match is `FOX-G0006`, naming the file. Once the health
endpoints are mounted, a `GET` route on `/healthz` or `/readyz` is refused
too, and an adapter is refused while a literal route takes either path.
Routes built any other way are still checked when `app()` runs, which the
generated tests do.

A `--depends-on` plugin counts as registered only by its exact generated
line, `let app = plugins::<name>::register(app)?;`, in `pub fn app` above
the register marker and outside comments.

## The JSON plan

`fox gen ... --json` prints one object, described by
[`docs/contracts/gen-plan-v1.schema.json`](../contracts/gen-plan-v1.schema.json).
The same object is printed for a dry run, a write and a refusal.

```json
{
  "format_version": 1,
  "kind": "fox.gen.plan",
  "generator": "route",
  "name": "users",
  "mode": "dry_run",
  "written": false,
  "command": "fox gen route users --method GET --path /users/:id",
  "registers": {"module": "routes::users", "method": "GET", "path": "/users/:id", "plugin": null, "health_check": null},
  "features": [],
  "files": [
    {"path": "src/lib.rs", "action": "modify", "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ ...", "content": "..."},
    {"path": "src/routes.rs", "action": "create", "diff": "--- /dev/null\n+++ b/src/routes.rs\n@@ ...", "content": "..."},
    {"path": "src/routes/users.rs", "action": "create", "diff": "...", "content": "..."}
  ],
  "next_steps": ["cargo fmt --check", "cargo clippy --all-targets -- -D warnings", "cargo test", "fox inspect"],
  "diagnostics": []
}
```

- `command` is the request with every option explicit, `--project` too
  when one was given, each value quoted for a POSIX shell when needed
  (`--project 'my app'`): run it with `--write` to apply the plan. `files` is sorted by path; `action` is
  `create`, `modify` or `overwrite`; `diff` is a unified diff with three
  lines of context (from `/dev/null` for new files) and `content` the whole
  new file.
- A refused plan has `diagnostics` (every problem found at once, each with
  `code`, `message`, `hint` and `file`), empty `features`, `files` and
  `next_steps`, null `command` and `registers`, and `written` false. A
  `--write` that fails (`FOX-G0013`, `FOX-G0014`) is reported the same way,
  with `mode` `write`; the schema enforces this shape. Fix by `code` and `hint`, not by parsing
  `message`.
- The plan is deterministic: the same project and request give the same
  bytes.

## Errors

| Code | When |
| --- | --- |
| `FOX-G0001` | The name is not snake_case or longer than 48 bytes |
| `FOX-G0002` | The name is a Rust keyword, a crate the generated code uses, or `routes`, `plugins` or `adapters` |
| `FOX-G0003` | The module file exists and `--force` was not given |
| `FOX-G0004` | The method is not GET, POST, PUT, PATCH or DELETE |
| `FOX-G0005` | The route path is not accepted |
| `FOX-G0006` | A route with the same method and shape is registered |
| `FOX-G0007` | A `--depends-on` plugin is not a generated, registered plugin |
| `FOX-G0008` | The directory is not a project made by `fox new` |
| `FOX-G0009` | An insertion marker is missing or repeated |
| `FOX-G0010` | The `fox-framework` dependency cannot be edited |
| `FOX-G0011` | A path leaves the project through a symbolic link |
| `FOX-G0012` | An option value is out of range or repeated (`--timeout-ms` above 5000, for one) |
| `FOX-G0013` | A planned file changed before `--write` wrote it |
| `FOX-G0014` | Writing failed; the files already written were restored |

Every code has its explanation and fix in the
[diagnostic catalogue](diagnostics.md) (section "Generators").

## Over MCP

[`fox mcp`](mcp.md) serves the dry run as the read-only `fox_gen_plan` tool,
with the same arguments and the same JSON plan; its `command` names the
project by its absolute path, so it works from any directory. It never
writes: an agent
applies a plan by running its `command` with `--write`, which its client
shows and asks about like any other command.

## Limits

- Generators exist for routes, plugins and adapters only; middleware, JSON
  APIs (`JsonApi`) and templates are written by hand.
- `fox gen` adds; it does not rename or remove a generated module. To remove
  one, delete its file and its two lines.
- `register(app)` uses each config's `Default`, because `pub fn app` takes
  only a `ServerConfig`. To configure a plugin or adapter from the
  environment, read it in `main`, pass the config to `app` and call
  `register_with`.
- The route scan sees literal routes only; see above.
