# Inspect: the app as structure

[Guide](index.md) | [Español](../es/inspect.md)

`fox inspect` describes a Fox application as data: its routes, middleware,
plugins, health checks, OpenAPI document, enabled features and the schema of
its configuration ([#144](https://github.com/lnavarrocarter/fox-framework/issues/144)).
It is how a coding agent, or a person new to the code, learns what an app is
without reading all of it, and how either checks a change afterwards.
Status: **experimental**; the JSON shape is versioned and stable within
`format_version` 1.

```sh
fox inspect            # a short summary
fox inspect --json     # the full description, as JSON
fox inspect path/to/app --json -- --offline --bin api
```

## How it works

A CLI cannot see the routes of a compiled Rust program by itself, so the
application opts in, explicitly:

1. The library builds the description. `App::describe()` returns an
   `AppDescription` and is pure: it does not bind, start plugins, run health
   checks, call handlers, connect anything or read the environment.
2. The app's `main` calls `fox_framework::inspect::maybe_describe(&app)`
   after the app is built and before `bind`. When the process was started
   with `--fox-describe` as its only argument, it prints the description as
   one line of JSON and returns `Ok(true)`, and `main` returns. Otherwise it
   returns `Ok(false)` and prints nothing. `--fox-describe` with other
   arguments is an error, never a silent server start.
3. `fox inspect` resolves the binary with `cargo metadata`, builds it with
   `cargo build`, runs it with `--fox-describe` and takes the last stdout
   line that is a JSON object with a `format_version`, so log lines printed
   before or after the description do not break it.

```rust,ignore
let app = FoxFactory::create(config)?
    .middleware(middleware::request_logging)
    .route(Method::GET, "/", |_| async { Ok(text("hello")) })?;
// `fox inspect` runs the app with `--fox-describe`: print the app's
// structure as JSON and stop before binding anything.
if fox_framework::inspect::maybe_describe(&app)? {
    return Ok(());
}
let server = app.bind().await?;
```

Projects created by `fox new` already make this call. There is no
environment variable and no hidden behaviour: the flag is a command-line
argument that only `maybe_describe` reads, and an app without the call
ignores it.

The code in `main` before the call does run, so keep the call after the last
route, middleware and plugin, and before anything that binds or connects.
Plugins connect in `Plugin::start`, which `describe` never calls.

### Why this mechanism

- A static reading of the source would miss routes added by plugins, loops
  or helper functions; the app's own description is exact.
- Running the real binary with a flag answers from the same build that would
  serve requests, with the same features.
- An explicit call keeps the behaviour visible in `main`, where an agent or
  reviewer reads it. A hidden hook, or an environment variable, could make a
  production process print instead of serving.

## Options and failures

- `<directory>` defaults to the current directory, which must contain
  `Cargo.toml`.
- `--timeout <seconds>` bounds the run of the app (default 30, at most
  3600).
- `--build-timeout <seconds>` bounds `cargo build` (default 600, at most
  86400); a slower build is stopped and the error names this option.
- `--assume-opt-in` skips the static check described below, for apps that
  call `maybe_describe` through a wrapper or from another crate. The risk:
  the binary then runs, and may start serving, until it prints a
  description or `--timeout` passes; then it is stopped with every process
  it started.
- Arguments after `--` go to `cargo build`, for example `--offline`,
  `--release`, `--features ...` or `--bin <name>` when the project has
  several binaries. Unless you pass `-p`, `fox inspect` adds
  `-p <package>` for the selected binary, so a binary outside a virtual
  workspace's `default-members` is found.
- `cargo` is taken from the `CARGO` variable that cargo sets for its
  subprocesses, else from `PATH`.

Every failure exits with status 1 and explains what to do:

- When the selected binary never calls `maybe_describe(` (or
  `maybe_describe_with(`, or a name imported with
  `use ...::maybe_describe as name`), `fox inspect` stops **before building
  or running anything** and prints the line to add and the
  `--assume-opt-in` escape hatch. It reads only that binary's crate and its
  package's library crate: the root file and the files reachable through
  `mod` declarations (including `#[path]` and attributes on the same line),
  ignoring comments and strings. Another binary's call does not count, and
  neither do wrappers or calls in other crates: use `--assume-opt-in` for
  those.
- When the binary exits without printing a description, or does not finish
  within the timeout (it probably started serving), it is stopped and the
  same hint is printed. On Unix the app runs in its own process group, and
  the whole group is stopped, including any process it started that still
  holds its output. SIGINT (Ctrl-C), SIGTERM, SIGHUP (terminal closed) or
  SIGQUIT on `fox inspect` stops that group too before `fox inspect`
  exits. SIGKILL cannot be caught: if `fox inspect` is killed that way, the
  app keeps running. Linux's `PR_SET_PDEATHSIG` would avoid that, but
  setting it on the child needs `unsafe` code, which the CLI forbids. The group is signalled in-process, and
  only while its leader has not been reaped, so its id cannot belong to an
  unrelated group yet. If the group cannot be signalled, or on platforms
  without process groups, only the app itself is stopped and
  `fox inspect` prints a warning saying so.
- Output is read as it arrives. A process the app started outside its
  process group (a `setsid` daemon, for example) may keep stdout open after
  the app exits; `fox inspect` then keeps what it read within 5 seconds,
  and says that the output was cut short if no description is in it.
- A description with an unknown `format_version` names the version and asks
  for the matching `fox` CLI.

## The description

The JSON shape is published as a JSON Schema in
[`docs/contracts/app-description-v1.schema.json`](../contracts/app-description-v1.schema.json);
the test suite validates golden output against it. Within `format_version` 1
fields may be added; removing a field or changing its meaning bumps the
version. `fox inspect --json` prints object keys in alphabetical order; their
order carries no meaning. Abridged output for an app created by `fox new`:

```json
{
  "format_version": 1,
  "fox_version": "2.0.0-beta.1",
  "features": ["server"],
  "routes": [
    {"method": "GET", "path": "/", "name": null, "openapi": false, "plugin": null},
    {"method": "GET", "path": "/hello/:name", "name": null, "openapi": false, "plugin": null}
  ],
  "middleware": [
    {"name": "fox_framework::middleware::request_logging", "plugin": null},
    {"name": "fox_framework::middleware::security_headers", "plugin": null}
  ],
  "plugins": {"format_version": 1, "plugins": []},
  "health": {"endpoints": null, "checks": []},
  "openapi": null,
  "telemetry": {"custom_hook": false, "observability": false},
  "config": [
    {
      "name": "ServerConfig",
      "fields": [
        {"name": "max_body_bytes", "type": "integer", "unit": "bytes", "default": 1048576,
         "min": 1, "max": null, "rule": "between 1 and isize::MAX"}
      ]
    }
  ]
}
```

| Field | Contents | Order |
| --- | --- | --- |
| `features` | Enabled cargo features of `fox-framework` | alphabetical |
| `routes` | Method, pattern, `name`, whether it is a `JsonApi` operation (`openapi`), and the `plugin` that added it | by path, then method |
| `middleware` | Rust type name of each middleware function, and its `plugin` | execution order |
| `plugins` | `App::plugins()`, the [plugin snapshot](plugin-api.md), unchanged; every state is `registered` | registration order |
| `health` | Endpoint paths, and each check's name, `required`, `timeout_ms` and `plugin` | checks by name |
| `openapi` | The path that serves the OpenAPI document, or `null` | |
| `telemetry` | Whether a custom telemetry hook and transport observability are installed | |
| `config` | Schema of `ServerConfig` and, with `health`, `HealthConfig` | declaration order |

Routing does not depend on registration order, so routes are sorted; the
same app always gives byte-identical output.

- **Route names.** `JsonApi` routes are named by their operation id. Routes
  Fox mounts itself are named `fox.health.liveness`, `fox.health.readiness`
  and `fox.openapi`. Other routes have no name.
- **OpenAPI.** `JsonApi::mount_with_openapi(app, path, title, version)`
  mounts the operations and serves `JsonApi::document` at `GET path`; that
  path is what `openapi` reports. A document served by a route of your own
  is an ordinary route: Fox cannot know what it returns.
- **Middleware names** are Rust type names, such as
  `fox_framework::middleware::security_headers` or
  `my_app::main::{{closure}}`. They are stable for one compiler version, not
  across versions: use them to read the order, not as identifiers.

## No values, no secrets

The description is structure only. `config` is Fox's static schema (field
names, types, units, Fox's defaults and limits), identical for every app; it
never contains the values your app was built with, such as its listen
address. Handlers, health checks and plugins are never called, and plugin
configuration is not read. A test plants a secret in a plugin's
configuration, a handler and a health check, plus unusual config values, and
asserts that none of them appears.

Fox's defaults appear (`127.0.0.1:3000` for `listen_addr`, for example)
because they are part of the framework, not of the app.

## Limits

- Building the app is required, and the code in `main` before
  `maybe_describe` runs.
- The description covers what Fox knows: it does not list the fields of your
  own configuration types, the bodies routes accept (use the OpenAPI
  document for `JsonApi` routes), nor services outside plugins.
- `fox inspect` runs one binary of one package; workspaces with several
  apps are inspected one `--bin` (or directory) at a time.

The API reference documents `fox_framework::inspect`, `App::describe` and
`JsonApi::mount_with_openapi`.
