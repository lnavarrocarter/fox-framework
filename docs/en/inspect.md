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
fox inspect path/to/app --json -- --offline -p api
```

## How it works

A CLI cannot see the routes of a compiled Rust program by itself, and
running the application's server to ask it would be unsafe. So the project
has a dedicated **describe target** that never serves:

1. The app is built by one function, `pub fn app(config: ServerConfig)` in
   `src/lib.rs`. `src/main.rs` calls it and binds the result.
2. `examples/fox-describe.rs` calls the same function and prints
   `fox_framework::inspect::describe_json(&app)`, one line of JSON from the
   pure `App::describe()`. It never binds, starts plugins, runs health
   checks or connects anything.
3. `fox inspect` finds that target with `cargo metadata`, builds it with
   `cargo build --example fox-describe`, runs it and reads the last stdout
   line that is an app description (a JSON object with `"kind": "fox.app"`,
   a `format_version` and a `fox_version`), so log lines before or after
   it, including other Fox JSON such as a logged plugin snapshot, do not
   break it.

Projects created by `fox new` have this layout:

```text
src/lib.rs                pub fn app(config: ServerConfig) -> Result<App, ...>
src/main.rs               reads FOX_ADDR, calls app(config), binds and serves
examples/fox-describe.rs  calls app(ServerConfig::default()), prints the description
```

The describe target is this file, with your library's name:

```rust,ignore
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = my_app::app(fox_framework::ServerConfig::default())?;
    println!("{}", fox_framework::inspect::describe_json(&app));
    Ok(())
}
```

Keep `app` free of side effects (no connections, no environment reads):
connect in a plugin's `start` or after `bind`. The describe target passes
`ServerConfig::default()`; config values never reach the description
anyway.

`fox inspect` looks for a target named `fox-describe` in the selected
package (the user's `-p`, the package in the directory, or every member of a
virtual workspace). An example is preferred over a binary of that name,
because examples are never installed or deployed.

### Why this mechanism

- The app's own description is exact: a static reading of the source would
  miss routes added by plugins, loops or helper functions.
- The describe target builds the app with the same function as `main`, so
  what is described is what is served.
- The safe default never runs the server: there is no flag that a
  production process could receive by mistake, and no source scanning that
  could guess wrong.

## Options and failures

- `<directory>` defaults to the current directory, which must contain
  `Cargo.toml`.
- `--timeout <seconds>` bounds the run of the describe target (default 30,
  at most 3600).
- `--build-timeout <seconds>` bounds `cargo build` (default 600, at most
  86400); a slower build is stopped and the error names this option.
- Arguments after `--` go to `cargo build` unchanged, for example
  `--offline`, `--release`, `--features ...` or `-p <package>` in a
  workspace (`-p name`, `-pname`, `--package=name`, `name@version` and
  globs such as `-p 'svc-*'` all work; a `-p` that matches no package is an
  error that lists the packages). When you give no `-p`, `fox inspect`
  adds `-p` with the package id `cargo metadata` gives for the package it
  found (so a dependency with the same name is never meant), also for a
  target named
  with `--example` or `--bin`, so a package outside a virtual workspace's
  `default-members` is built; when several packages have a target of that
  name it asks for `-p`. Two exceptions:
  `--manifest-path` and `--message-format` are set by `fox inspect` itself
  and refused after `--`; pass the project's directory as
  `fox inspect <directory>` instead.
- `-- --example <name>` runs another example instead of `fox-describe`.
- `--assume-opt-in -- --bin <name>` runs a binary that prints the
  description when started without arguments. Once it has printed a
  description line, it gets 1 second to exit, or less if `--timeout`
  comes first; if it is still running then (it went on to serve), it is
  stopped with every process it started and the description is used. The risk: if it serves without printing a
  description, it runs until `--timeout` passes; then it is stopped with
  every process it started. The same applies to an example that keeps
  running after printing its description. `--bin` without `--assume-opt-in` is refused before
  anything is built.
- `cargo` is taken from the `CARGO` variable that cargo sets for its
  subprocesses, else from `PATH`.

Every failure exits with status 1 and explains what to do:

- Without a `fox-describe` target (and without `--example` or
  `--assume-opt-in -- --bin`), `fox inspect` stops **before building or
  running anything** and prints the five-line example file to add.
- On Unix the describe target runs in its own process group. When it
  fails or does not finish within the timeout, the whole group is stopped,
  including any process it started that still holds its output; after a
  successful exit, what it started is left alone. SIGINT (Ctrl-C),
  SIGTERM, SIGHUP (terminal closed) or SIGQUIT on `fox inspect` stops that
  group too, whenever it arrives during the command (Ctrl-C on Windows),
  including while it waits for the rest of a finished target's output or
  for cargo to exit after SIGTERM; a signal after the last run makes
  `fox inspect` fail without printing the description.
  `cargo metadata` and `cargo build` also run in their own process group,
  but it is stopped only on timeout or on one of those signals: SIGTERM to
  the whole group (cargo does not pass SIGTERM on to rustc or build
  scripts), then SIGKILL once only exited processes are left or 3 seconds
  have passed (Linux checks `/proc`; elsewhere the wait lasts the 3
  seconds; on Windows cargo is killed). When cargo exits by itself nothing
  is stopped, so helpers a build leaves running (an `sccache` server, for
  example) keep running; after a timeout or a signal they are stopped too,
  and `sccache` starts again on demand.
- In that background group a process that reads the terminal (a git
  credentials prompt for a private dependency, for example) is stopped by
  the system instead of prompting. `fox inspect` sets
  `GIT_TERMINAL_PROMPT=0` for cargo unless you set it, and when the build
  stops anyway it fails at once with "the build stopped waiting for
  terminal input": run `cargo build` once in the directory, then retry.
  Linux sees any stopped process of the group; elsewhere only cargo
  itself, and a stopped helper shows as a timeout. A signal `fox inspect`
  started with ignored stays ignored, so `nohup fox inspect` survives a
  closed terminal and a background job ignores Ctrl-C. Linux reads that
  from `/proc/self/status`; other Unix systems offer no safe way to ask, so
  there `fox inspect` handles all four signals even under `nohup`. The group is signalled in-process, and only
  while its leader has not been reaped, so its id cannot belong to an
  unrelated group yet. If the group cannot be signalled, or on platforms
  without process groups, only the target itself is stopped and
  `fox inspect` prints a warning saying so. SIGKILL cannot be caught: if
  `fox inspect` is killed that way, the target keeps running. Linux's
  `PR_SET_PDEATHSIG` would avoid that, but setting it on the child needs
  `unsafe` code, which the CLI forbids.
- Output is read as it arrives. A process the target started outside its
  process group (a `setsid` daemon, for example) may keep stdout open after
  the target exits; `fox inspect` then keeps what it read within 5 seconds,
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
  "kind": "fox.app",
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
| `kind` | Always `fox.app`: what tells an app description apart from other Fox JSON with a `format_version` | |
| `features` | Enabled cargo features of `fox-framework` | alphabetical |
| `routes` | Method, pattern, `name`, whether it is in the served OpenAPI document (`openapi`: a `JsonApi` operation mounted with `mount_with_openapi`), and the `plugin` that added it | by path, then method |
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

- Building the describe target is required, and it runs whatever `app`
  does; keep `app` free of side effects.
- The description covers what Fox knows: it does not list the fields of your
  own configuration types, the bodies routes accept (use the OpenAPI
  document for `JsonApi` routes), nor services outside plugins.
- `fox inspect` runs one target of one package; workspaces with several
  apps are inspected one `-p` (or directory) at a time.

The API reference documents `fox_framework::inspect` (`describe_json`),
`App::describe` and
`JsonApi::mount_with_openapi`.
