# MCP: Fox tools for coding agents

[Guide](index.md) | [Español](../es/mcp.md)

`fox mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server on stdio ([#146](https://github.com/lnavarrocarter/fox-framework/issues/146)).
It gives a coding agent five tools for one project: `fox_check`,
`fox_inspect`, `fox_gen_plan`, and a search and a reader over the Fox guides
embedded in the `fox` binary, so the agent checks its work, plans generated
code and reads the documentation of the exact Fox version it builds with.
Status: **experimental**. No tool writes files.

```sh
cargo install --path . --locked --features mcp
fox mcp --root path/to/app
```

## Install

The server is behind the `mcp` cargo feature, which is not a default, so
library users never build it. `mcp` includes `site`, so `fox_check` checks
`fox.site.json` files. From a Fox checkout:

```sh
cargo install --path . --locked --features mcp
```

A `fox` built without the feature answers `fox mcp` with a message that
says how to install it, and exits with status 2. The protocol is handled by
[`rmcp`](https://crates.io/crates/rmcp), the official Rust SDK, built with
its stdio server only: no HTTP transport, no TLS, no client.

## Connect a client

`fox mcp [--root <dir>]` serves one project root: `<dir>`, or the
directory the client starts it in. The root is resolved once, with every
symbolic link, when the server starts. Stdout carries only protocol
messages; logs go to stderr.

### Claude Code

```sh
claude mcp add fox -- fox mcp --root /path/to/app
```

Or, to share it with everyone who works on the project, a `.mcp.json` at
the project's root:

```json
{
  "mcpServers": {
    "fox": {
      "command": "fox",
      "args": ["mcp", "--root", "."]
    }
  }
}
```

A relative `--root` is resolved against the directory the client starts
the server in. If your client starts servers somewhere else, give an
absolute path.

### Other clients

Any client that speaks MCP over stdio can start it: the command is `fox`,
the arguments `mcp --root <dir>`. The protocol version is negotiated by
`rmcp`; the tests use the `2025-11-25` handshake. The server's
`instructions` tell the agent when to use each tool.

## Tools

| Tool | What it does | Annotations |
| --- | --- | --- |
| `fox_check` | The `fox check --json` report for a path | read-only, idempotent, closed world |
| `fox_inspect` | The `fox inspect --json` description of the app | **not read-only**, not destructive, closed world |
| `fox_gen_plan` | The `fox gen --json` dry run: files, diffs and contents | read-only, idempotent, closed world |
| `fox_docs_search` | Search the embedded guides | read-only, idempotent, closed world |
| `fox_docs_read` | Read a guide or one section | read-only, idempotent, closed world |

Every tool has an input schema with bounds that refuses unknown fields
(`additionalProperties: false`), and an output schema for its structured
result. A successful result has two text blocks, for clients that read
only `content`: the structured result as JSON, complete, and then a short
summary. Where a result is cut (`fox_docs_read`), both forms say so.

### `fox_check {path?}`

Checks a directory, a `fox.site.json` or a `.fox` file (default: the root)
and returns the report of [`fox check --json`](diagnostics.md): every
problem with its stable code, file, line, column and hint. Finding errors is
a successful call; read `summary.errors`. It never builds or runs code. For
a `.fox` path, the search for the `fox.site.json` that references it stops
at the root, so nothing above the root is read.

### `fox_inspect {path?, timeout_seconds?, build_timeout_seconds?}`

Returns the description of [`fox inspect --json`](inspect.md) for the
project at `path` (default: the root): routes, middleware, plugins, health
checks, OpenAPI path, features and config schema, never configuration
values. It is **not read-only**: it builds the project with cargo, which
writes `target/` and may download dependencies, and runs the project's own
`examples/fox-describe.rs`. Its annotations say so, so a client that asks
before each call that is not read-only asks here.

- Only the `fox-describe` target runs. There is no way to pass cargo
  arguments or run another binary through the tool.
- `timeout_seconds` (1 to 3600, default 30) bounds the describe run and
  `build_timeout_seconds` (1 to 86400, default 600) the build. On a timeout
  the process is stopped with every process it started, as `fox inspect`
  does.
- When the client cancels the call (`notifications/cancelled`), or the
  server gets SIGINT, SIGTERM or SIGHUP or its stdin closes, the build or
  run is stopped the same way, and the server stays responsive meanwhile.
- Calls run one at a time; a second waits for the first.
- Its output schema requires only what every fox-framework version prints
  in `format_version` 1 (`format_version`, `kind`, `fox_version`, and
  `routes` with `method` and `path`) and leaves the rest open, because the
  app may be built with another Fox version than the `fox` serving it. The
  full contract of this version stays in
  `docs/contracts/app-description-v1.schema.json`. A description without
  that core is an `invalid_description` error.

### `fox_gen_plan {generator, name, method?, path?, depends_on?, timeout_ms?, force?, project?}`

Returns the plan of [`fox gen`](generators.md) for the project at `project`
(default: the root), the same JSON as `fox gen <generator> <name> --json`
without `--write` (`docs/contracts/gen-plan-v1.schema.json`): every file it
would create or change, with a unified diff and the full new content, the
`command` that applies it, what it registers on the app and the
`next_steps` that verify it. It never writes, builds or runs anything.

- `generator` is `route`, `plugin` or `adapter`. `method` applies to routes,
  `path` to routes and plugins, `depends_on` to plugins and `timeout_ms` to
  adapters; any other combination is `invalid_arguments`.
- A refused plan (an invalid name, a route already registered, a module that
  exists without `force`, a missing marker...) is a successful call with no
  files and `FOX-G` diagnostics, each with a hint, as `fox_check` reports
  errors. Read `diagnostics`.
- To apply a plan, run its `command` with `--write` in the project: `fox gen`
  checks again that every file is as planned and writes all of them or none.
  An agent may also apply the `content` of each file with its own tools.

### `fox_docs_search {query, lang?, limit?}`

Searches the guides embedded in the binary (`lang` `en`, the default, or
`es`) and returns up to `limit` sections (1 to 20, default 5), each with
the guide name, the section heading and anchor, a snippet and a score.
Matching is by whole words and word prefixes, ignoring case. Sections with
more of the query's words rank first, then headings count more than text;
ties keep the guides' order, so the same query always gives the same result.

### Guide status

Every hit and every `fox_docs_read` result carries the guide's `status` and
`notice`. The status comes from the reviewed catalog `website/llms.json`, the
source of `llms.txt`: `available`, `experimental`, `design`, `planned` or
`reference` for a listed guide, `unlisted` for an internal guide the catalog
leaves out. A test fails when the table built into `fox` and the catalog
differ.

The status says what kind of document a guide is, not that everything in it
is built. A non-null `notice` means the guide may describe things this fox
version does not have:

| Guide | `notice` |
| --- | --- |
| Marked `"full": false` in the catalog (only allowed on a `design` guide; today the [islands ADR](islands.md)) | `Design, not implemented in this fox version` |
| Any other `design` or `planned` guide, such as the [plugins ADR](plugins.md) | `Design document: parts may not be built yet; check with fox check or fox inspect before relying on it` |
| `available`, `experimental`, `reference` or `unlisted` | `null` |

The search summary shows the notice next to the guide. A read of a guide with
a notice, whole or one section, starts its `text` (and the summary) with a
`> <notice>. (Guide "<name>", status <status>.)` line and a blank line, within
the same 24 000-byte limit. No guide is a guarantee: verify code written from
any of them with `fox_check` and the compiler, and `fox_inspect` for the app
as built.

```json
{"guide": "islands", "status": "design", "notice": "Design, not implemented in this fox version", "section": "5. Hydration and DOM updates"}
{"guide": "plugins", "status": "design", "notice": "Design document: parts may not be built yet; check with fox check or fox inspect before relying on it", "section": "Implementation plan"}
{"guide": "inspect", "status": "experimental", "notice": null, "section": "How it works"}
```

### `fox_docs_read {guide, lang?, section?}`

Returns a guide as Markdown, or one section with its subsections (by heading
or anchor, as the search returns them). Text over 24 000 bytes is cut at a
line end and marked `truncated: true`, with a note; the result lists the
guide's headings so the rest can be read by section. An unknown guide or
section is an error that lists the valid names.

## Safety and confinement

- Every path argument is resolved against the root and canonicalized. A
  path with `..`, an absolute path outside the root, and a symbolic link
  that leads out of it are refused with `path_outside_root`.
- A path is checked as given, links not followed, as `fox check` does;
  only its fully resolved form decides whether it is inside the root.
- `fox_check`, `fox_docs_search` and `fox_docs_read` read nothing outside
  the root, apart from the guides compiled into the binary.
- `fox_inspect` is not confined to the root. Only its `path` is. It runs
  cargo, and cargo works as it always does: it reads `Cargo.toml` and
  `.cargo/config.toml` in the directories above the project (a workspace
  root or a config there can set a `rustc-wrapper`, the target directory or
  environment variables), its own configuration and registry
  (`CARGO_HOME`), and writes the target directory (`target/`, or
  `CARGO_TARGET_DIR`). Build scripts, procedural macros and
  `examples/fox-describe.rs` are the project's own code and run with the
  server's environment and your permissions; the describe target runs with
  stdin closed and its output captured, and is stopped as described above.
  Run `fox mcp` only on projects whose code you would build yourself.
- No tool writes or edits files. `fox_gen_plan` reads the project's
  `Cargo.toml` and `src/` inside the root, without following links, and
  returns the plan; writing it is left to `fox gen --write`, which the
  agent's client runs (and asks about) like any other command, so the server
  needs no write switch.

## Errors

A failed call is a tool result with `isError: true` and one text block
`error[<code>]: <message>`, where the message says what to change. An
unknown tool name is a JSON-RPC error (`-32602`) that lists the tools.

| Code | Meaning |
| --- | --- |
| `invalid_arguments` | An unknown field, a wrong type or a value out of bounds |
| `path_outside_root` | `..`, an absolute path outside the root, or a link out of it |
| `path_not_found` | The path does not exist inside the root |
| `cannot_check` | The path is not a directory, a `fox.site.json` or a `.fox` file |
| `unknown_guide`, `unknown_section` | The guide or section does not exist; the message lists the valid ones |
| `not_a_project`, `no_describe_target` | No `Cargo.toml`, or no `fox-describe` example or binary |
| `build_failed`, `build_timeout` | `cargo build` failed or ran past `build_timeout_seconds` |
| `describe_failed`, `describe_timeout`, `no_description` | The describe target failed, ran past `timeout_seconds`, or printed no description |
| `invalid_description` | The description lacks the core every `format_version` 1 description has |
| `cancelled`, `interrupted` | The call was cancelled, or the server is shutting down |
| `ambiguous_target`, `cargo_metadata_failed`, `terminal_input`, `unsupported_format_version`, `io` | The other `fox inspect` failures; the message says what to do |

Diagnostics inside a `fox_check` report keep their own stable codes
(`FOX-T0063`...), listed in [Diagnostics](diagnostics.md).
