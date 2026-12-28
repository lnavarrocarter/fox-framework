# ADR: plugin system

[Guide](index.md) | [Español](../es/plugins.md)

**Status:** accepted by the owner on 2026-12-15 ([#55](https://github.com/lnavarrocarter/fox-framework/issues/55)).
Phase 1 ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137))
is implemented behind the `plugins` feature; see the [plugin guide](plugin-api.md),
which also lists where the implementation differs from the API proposed here.
Phase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138))
is implemented: `fox-otel`, `fox-redis`, `fox-sql` and `fox-events` have a
`plugin` feature, and `deploy/app` is built from plugins (see
[plugins for the integration crates](plugin-api.md#plugins-for-the-integration-crates)
and the differences [below](#existing-crates-as-plugins)). Phase 3 (WASM
component plugins) is not implemented and still needs its own decision.

## Context

The TypeScript framework had a runtime plugin system (`tsfox/core/plugins`,
removed in the Rust replacement):

- A plugin was an npm module with a `plugin.json` manifest (name, version,
  `main`, dependencies, declared permissions, JSON config schema). The loader
  scanned directories and `require()`d the entry file; hot reload deleted the
  module from Node's `require` cache.
- `IPlugin` had optional `initialize(context)`, `configure(config)`,
  `destroy()`, `onHook`, `onEvent` and `healthCheck`, with ten lifecycle states
  from `registered` to `stopped`/`error`.
- The context gave every plugin the whole app, a logger, string-named hooks
  with priorities (`app:request`…), an event bus and a service container
  (singleton, transient and scoped factories looked up by string).
- Permissions (`filesystem`, `network`, `database`, `process`…) were declared
  and checked against an allowlist, but nothing enforced them at runtime: the
  "sandbox" only logged a message. A plugin ran with the full rights of the
  process.

Most of what TS plugins were used for already has a typed home in Rust:
routes and middleware (`App::route`, `App::middleware`), readiness checks
(`health`), telemetry hooks (`App::telemetry`, `fox-otel`), events
(`fox-events`), and one crate per integration under the
[adapter contract](adapters.md). What is missing is a way to package several of
those registrations, plus startup and shutdown work, as one reusable unit with
dependencies and a predictable order.

## Options

| Option | How it works | Safety and isolation | Stability | Cost | Fit |
| --- | --- | --- | --- | --- | --- |
| **A. Compile-time `Plugin` trait** | Crates implement a trait; the app calls `App::plugin(…)` in `main`. | Same process and rights as the app, like any dependency; reviewed through `Cargo.lock` and `cargo audit`. No pretence of a sandbox. | Ordinary semver of the trait; lockstep with the core. | No runtime loader; only the crates used are compiled. | Matches the adapter ADR: explicit config, `validate()`, no env reading. |
| **B. Dynamic libraries** (`libloading`, `abi_stable`) | Load `.so`/`.dylib` files at runtime. | Native code with full rights, loaded from disk; unsafe FFI boundary. | Rust has no stable ABI: plugins must match the exact compiler and core version, or go through `abi_stable`'s restricted types. | Loader, version checks, per-platform builds, no `async` across the boundary without extra glue. | Poor: breaks lockstep guarantees and the trust model. |
| **C. WebAssembly components** (`wasmtime` + WIT) | Plugins compiled to WASM components; the host exposes WIT interfaces. | Real sandbox: memory isolation, only the capabilities the host grants, fuel/time limits. | WIT interfaces are versioned and language-neutral. | Large dependency (`wasmtime`), copy of every request/response across the boundary, slower cold start. | Good for untrusted or third-party extensions; consistent with the WASM template engine's bounded model. |

## Decision

1. **Phase 1–2: option A.** Add a `plugins` feature to `fox-framework` with a
   `Plugin` trait and `App::plugin`. Plugins are ordinary crates, trusted like
   any dependency. The docs must say so plainly: permissions are **not**
   enforced, because nothing in the process can enforce them.
2. **No dynamic loading (option B).** Without a stable ABI it would add unsafe
   code and version coupling for little gain over recompiling.
3. **Phase 3, opt-in: option C** for untrusted extensions, as a separate
   `fox-wasm-plugins` crate behind its own decision, only if a real use case
   appears (for example user-supplied request filters). Capabilities are
   granted explicitly per plugin.

## Proposed API (phase 1)

```rust
pub trait Plugin: Send + Sync + 'static {
    /// Unique, stable id: lowercase ASCII letters, digits and `-`, ≤ 48 bytes.
    fn name(&self) -> &'static str;

    /// Plugins that must be registered and started before this one.
    fn depends_on(&self) -> &'static [&'static str] {
        &[]
    }

    /// Build time, synchronous: add routes, middleware, health checks,
    /// a telemetry hook and shared services. No I/O here.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError>;

    /// After `bind`/`into_dispatcher`, before the first request: connect,
    /// warm caches, spawn background tasks through the given handle.
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async { Ok(()) })
    }

    /// During graceful shutdown, within the remaining drain deadline,
    /// in reverse start order.
    fn shutdown<'a>(&'a self, ctx: &'a ShutdownContext) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

let app = App::create(config)?
    .plugin(FoxOtelPlugin::new(otel_config)?)?
    .plugin(RedisPlugin::new(redis_config)?)?
    .plugin(EventsPlugin::new(bus_config).depends_on_redis())?;
```

**Lifecycle.** *Configure* is the plugin's constructor: an explicit config
struct with `validate()`, like every adapter; Fox never hands a plugin a
generic config map or the environment. *Register* runs when `App::plugin` is
called, in dependency order. *Start* runs once the server is bound, sequentially
in topological order, each with a timeout; a failure aborts startup and calls
`shutdown` on the plugins already started. *Shutdown* runs when the drain
begins, in reverse order, sharing the server's shutdown deadline.

**Ordering.** Duplicate names, unknown dependencies and cycles are
configuration errors at registration time, never at runtime. Registration
order breaks ties.

**What a plugin may touch,** through `PluginRegistrar`: add routes (conflicts
are errors, as today), append middleware, add health checks, set the telemetry
hook (only one plugin may do so), and insert typed shared services. **What it
may not touch:** routes or middleware of other plugins, the server config
(listen address, limits, timeouts), the template engine's trust settings, or
another plugin's services except by type through the public registry.

**Shared services.** A typed registry replaces TS's string service container:
`registrar.provide(Arc<T>)` at build time, `request.service::<T>()` in
handlers and `ctx.service::<T>()` in `start`. One value per type; providing a
type twice is an error. There are no scoped or transient factories: per-request
state stays in the handler, per-app state is an `Arc`.

**Hooks and events.** TS's string hooks become typed extension points that
already exist (middleware for `app:request`, telemetry for request spans,
health for status). Application events go through `fox-events`; there is no
second event bus in the core.

## Existing crates as plugins

Each crate keeps its current API and adds a thin `…Plugin` wrapper behind a
`plugin` feature, so apps that do not use plugins pay nothing:

| Crate | Plugin registers | Start / shutdown |
| --- | --- | --- |
| `fox-otel` | telemetry hook, optional `/metrics` route | flush and shut down exporters |
| `fox-redis` | health check, `Redis` client as a service | connect; close the pool |
| `fox-sql` | health check, `Database` as a service | connect; close the pool |
| `fox-mongo`, `fox-dynamodb` | health check, client as a service | connect; close |
| `fox-events` | `EventBus` as a service; depends on `fox-redis`/`fox-sql` when brokers or the outbox are used | start relays and consumers; drain queues |
| model and vector crates | client as a service, provider health check | none |
| `fox-lambda` | not a plugin: it is a transport (`Dispatcher`), not an app feature | — |

**As implemented in phase 2.** The four required crates follow the table,
except:

- The Redis client and the SQL pool open in `start`, after `register`, so
  they are provided as `plugins::Started<Redis>` and `Started<Database<D>>`
  (set once in `start`). `EventBus` and `FoxOtel` are provided as themselves.
- `SqlPlugin` never migrates: a start past its deadline is dropped, and a
  migration dropped midway can leave a half-applied schema (MySQL and
  MariaDB do not roll DDL back). Apps call `fox_sql::plugin::migrate` before
  `bind` or as a one-shot job: it waits for the connection, then runs to the
  end. A detached task was rejected (a failed start ends the process and
  cancels it anyway), and so was a declared start budget (a guess that only
  moves the cancellation).
- `OtelPlugin::new` takes the built `FoxOtel`: the app installs its
  `tracing` layer first, since Fox has no global subscriber.
- `EventsPlugin` derives `depends_on` from what it runs (`relay_outbox` adds
  `sql`, `consume_redis_stream` adds `redis`) and subscribes the declared
  handlers in `start`.
- `fox-mongo`, `fox-dynamodb`, the model and vector crates and NATS are not
  wrapped yet; nothing in their design prevents it.

## Migration from TS plugins

| TypeScript | Rust |
| --- | --- |
| `plugin.json` manifest | `Cargo.toml` of the plugin crate; version in lockstep |
| `initialize(context)` | `register` (build time) + `start` (async I/O) |
| `configure(config)` | the plugin's typed config struct and `validate()` |
| `destroy()` | `shutdown` |
| `hooks.register('app:request', …)` | `registrar.middleware(…)` |
| `events.on(…)` | `fox-events` subscriptions |
| `services.singleton('name', …)` | `registrar.provide(Arc<T>)` |
| `healthCheck()` | `registrar.health_check(…)` |
| declared permissions, "sandbox" | none in phase 1 (documented as trusted code); WIT capabilities in phase 3 |
| directory scan, hot reload | not supported: plugins are compiled in; restart to change them |

## Implementation plan

Tracked under #55: P1 in [#137](https://github.com/lnavarrocarter/fox-framework/issues/137), P2 in [#138](https://github.com/lnavarrocarter/fox-framework/issues/138); P3 needs its own decision.

1. **P1: core `Plugin` trait and registry** (feature `plugins`).
   Acceptance: `Plugin`, `PluginRegistrar`, `StartContext`,
   `ShutdownContext`, `PluginError`; `App::plugin`; topological order with
   errors for duplicates, unknown dependencies and cycles; typed service
   registry with `Request::service` and `StartContext::service`; start timeouts
   and rollback; shutdown in reverse order within the drain deadline, also
   through `Dispatcher`; unit tests for every error and ordering case; EN/ES
   guide.
2. **P2: plugin wrappers for existing crates.** Acceptance: `plugin` feature
   in `fox-otel`, `fox-redis`, `fox-sql`, `fox-events` (others optional) with
   tests that start and stop them in a real app (integration jobs reuse the
   existing service containers); `deploy/app` rewritten with plugins as the
   reference example; migration matrix updated. **Done** in #138.
3. **P3 (optional, separate decision): WASM component plugins.** Acceptance:
   a `fox-wasm-plugins` crate with a versioned WIT world for request filters,
   explicit capability grants, fuel and memory limits, and tests that a
   plugin cannot reach the filesystem, network or environment unless granted;
   dependency review of `wasmtime` before merging.

## Consequences

- Plugins are as safe as any other dependency, no more; the docs say so
  instead of promising a sandbox the process cannot provide.
- No runtime loading or hot reload, a deliberate loss compared with TS.
- Integrations become one line in `main` with a guaranteed start and stop
  order, which today each app writes by hand.
