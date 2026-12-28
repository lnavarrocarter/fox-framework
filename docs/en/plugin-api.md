# Plugins: core trait and registry

[Guide](index.md) | [Español](../es/plugin-api.md)

The opt-in `plugins` feature implements phase 1 of the
[plugin ADR](plugins.md) ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137)).
A plugin packages routes, middleware, health checks, a telemetry hook and
typed services as one unit, with an ordered start and shutdown. Phase 2
([#138](https://github.com/lnavarrocarter/fox-framework/issues/138)) adds
plugins for `fox-otel`, `fox-redis`, `fox-sql` and `fox-events`; see
[below](#plugins-for-the-integration-crates).

**Trust model.** A plugin is an ordinary Rust dependency, compiled into the
app. It runs in the same process with the same rights, and nothing restricts
what its code does: there is no manifest, permission list, sandbox or runtime
loading. Review plugin crates like any other dependency (`Cargo.lock`,
`cargo audit`).

```rust,ignore
use fox_framework::plugins::{BoxFuture, Plugin, PluginError, PluginRegistrar, StartContext};
use fox_framework::{Method, text};
use std::sync::Arc;

pub struct Counter(std::sync::atomic::AtomicU64);

pub struct CounterPlugin;

impl Plugin for CounterPlugin {
    fn name(&self) -> &'static str {
        "counter"
    }

    fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {
        app.provide(Arc::new(Counter(Default::default())))?
            .route(Method::POST, "/hits", |request| async move {
                let counter = request.service::<Counter>()?;
                let hits = counter.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                Ok(text(hits.to_string()))
            })?;
        Ok(())
    }

    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {
        Box::pin(async move {
            ctx.service::<Counter>()?;
            Ok(())
        })
    }
}

let server = FoxFactory::create(config)?
    .plugin(CounterPlugin)?
    .bind()
    .await?;
server.serve_until(fox_framework::shutdown_signal()).await?;
```

```sh
cargo test --locked --features plugins --test plugins
```

## Lifecycle

| Step | When | What runs |
| --- | --- | --- |
| Configure | The plugin's constructor | A typed config with `validate()`. Fox never passes plugins a config map or the environment. |
| Register | `App::plugin(…)` | Name, version, start timeout and dependency checks, then `Plugin::register` at once. |
| Start | `App::bind`, after the listener is bound; or `Dispatcher::start` | `Plugin::start` in registration order, one at a time, each within `Plugin::start_timeout` (30 s by default). |
| Shutdown | `Server::serve_until`, after connections drain; or `Dispatcher::shutdown` | `Plugin::shutdown` in reverse order, within what is left of `ServerConfig::shutdown_timeout`. |

If a start fails, times out or panics, the plugins already started are shut
down in reverse order (within `shutdown_timeout`) and the error is returned:
`bind` fails with an `io::Error` that wraps the `PluginError`, and the
listener is closed. Start runs once per app; a second call fails with
`AlreadyStarted`.

Shutdown is called only for plugins that started. Every one is called, even
when an earlier one used up the deadline; a shutdown still running at the
deadline is cancelled and reported in `ShutdownIncomplete`, and
`serve_until` then returns `TimedOut`. Plugins stop after the connections
drain, so in-flight requests can still use their services.

If the `bind` future is cancelled while plugins start, or a `Server` is
dropped, or its `serve_until` future is cancelled, while plugins run, a
bounded best-effort shutdown (within `shutdown_timeout`) is
spawned on the current Tokio runtime and a warning is logged. It cannot run
once the runtime itself is shutting down, so await `serve_until`.

A shutdown requested while plugins are still starting cancels the plugin
being started, shuts down those already started before its deadline and makes
the start fail with `StartCancelled`. A shutdown before any start closes the
app, so a later start fails with `AlreadyStarted`. A shutdown also makes a
rollback or another shutdown in progress finish by its deadline, and it
returns by that deadline, reporting plugins still stopping in
`ShutdownIncomplete`. If a start or shutdown future is dropped midway, the app
refuses requests and the next shutdown retries the plugins left running or
half-stopped. Shutdown only reports success once no plugin is running; a panic in `start` or `shutdown`, even
before the plugin's future exists, is caught like any other failure.

## Order and registration errors

A plugin's dependencies (`Plugin::depends_on`) must already be registered when
it is passed to `App::plugin`. Registration order is therefore always a valid
dependency order, and it is the start order. Every check fails at once, with a
`PluginError` that names the plugin:

| `PluginErrorKind` | Cause |
| --- | --- |
| `InvalidName` | Not 1 to 48 bytes of lowercase ASCII letters, digits and `-`. |
| `InvalidVersion` | Not 1 to 64 printable ASCII characters without spaces. |
| `InvalidStartTimeout` | Zero, or too large for the clock. |
| `DuplicatePlugin` | Another plugin has the same name. |
| `UnknownDependency` | A dependency is not registered yet; register it first. |
| `DependencyCycle` | The plugin depends on itself. Longer cycles cannot be built: one side is always an unknown dependency. |
| `Route` | A route is invalid or conflicts with an existing one. |
| `Config` | A health check name is invalid or taken. |
| `TelemetryConflict` | Another plugin already installed the telemetry hook. |
| `DuplicateService` | A service of the same type was already provided. |
| `Failed` | The plugin's own error (`PluginError::new`). |

At runtime: `MissingService` (no plugin provided that type), `NotStarted`
(a `Started<T>` read before its plugin set it), `AlreadyStarted`,
`StartTimeout`, `StartPanicked`, `StartCancelled` and `ShutdownIncomplete`.

## What a plugin may register

Through `PluginRegistrar`: `route` (as `App::route`), `middleware` (appended
to the global chain, after any middleware added before the plugin),
`health_check` (with the `health` feature), `telemetry` (one plugin at most)
and `provide`. The application's own `App::telemetry` always wins, whether it
is called before or after the plugin is registered; the snapshot's
`telemetry` field says whether the plugin's hook is the installed one. A
plugin cannot see or change the server config, other plugins' routes and
middleware, or the template engine.

**Services.** `provide(Arc<T>)` shares one value per type. Handlers read it
with `request.service::<T>()` and plugins in `start` with
`ctx.service::<T>()`. Both return `Result<Arc<T>, PluginError>`; with `?` in a
handler a missing service becomes a logged `500`. There are no scoped or
transient factories: per-request state stays in the handler.

**Values opened in `start`.** `register` does no I/O, so a plugin that opens
a connection provides an empty `Started<T>` and sets it once in `start`;
handlers read `request.service::<Started<T>>()?.get()?`. Before it is set,
`get` fails with `NotStarted` (requests are only served once every plugin
runs); a second `set` fails with `AlreadyStarted`. A value that exists when
the plugin is built is provided as itself.

## Plugins for the integration crates

Phase 2 ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138))
adds a `plugin` feature, with a `plugin` module, to four crates. Each
constructor checks a typed config and returns the crate's error type;
`register` does no I/O; nothing from the config (URLs, passwords, export
headers) reaches the snapshot. The crates' other APIs are unchanged.

| Crate | Plugin (name) | Provides | `start` / `shutdown` | `depends_on` |
| --- | --- | --- | --- | --- |
| `fox-otel` | `OtelPlugin` (`otel`) | `FoxOtel`; the telemetry hook, optional Prometheus route | nothing / flush and stop the exporters | none |
| `fox-sql` | `SqlPlugin<D>` (`sql`) | `Started<Database<D>>`, readiness check | connect (retrying) or a lazy pool / close; migrations run before, with `plugin::migrate` | none |
| `fox-redis` | `RedisPlugin` (`redis`) | `Started<Redis>`, readiness check | connect (retrying) / close | none |
| `fox-events` | `EventsPlugin` (`events`) | `EventBus`; `Started<Outbox<D>>` with the relay | subscribe, start relay and consumers / stop them, drain the bus | `sql` with `relay_outbox`, `redis` with `consume_redis_stream` |

Register `otel` first so it stops last. [`deploy/app`](../../deploy/app/src/lib.rs)
is the reference app; the [telemetry](telemetry.md#as-a-plugin),
[SQL](sql.md#as-a-plugin), [Redis](redis.md#as-a-plugin) and
[events](events.md#as-a-plugin) guides describe each config.

## Transports without a server

`Dispatcher` (used by `fox-lambda`) has no listener to bind, so it starts and
stops plugins explicitly. With plugins registered, every request is answered
with `503` until `Dispatcher::start` succeeds, and again after
`Dispatcher::shutdown`. An app without plugins needs neither call.
`start_until` (a start deadline and a rollback deadline) and `shutdown_until`
take explicit deadlines for transports that bound initialization or shutdown; `fox-lambda` uses them (see
[AWS Lambda](lambda.md#plugins)).

```rust,ignore
let dispatcher = app.into_dispatcher();
dispatcher.start().await?;
// … dispatch requests …
dispatcher.shutdown().await?;
```

## Inspecting plugins

`App::plugins()`, `Server::plugins()` and `Dispatcher::plugins()` return a
`PluginSnapshot`: every plugin in registration order, its lifecycle state
(`registered`, `starting`, `running`, `stopping`, `stopped`, `failed`) and
what it registered. It is built from names, versions, route patterns, health
check names and Rust type names only, never from config values, so it does
not contain secrets. `fox inspect --json`
([#144](https://github.com/lnavarrocarter/fox-framework/issues/144)) will
print this shape.

```json
{
  "format_version": 1,
  "plugins": [
    {
      "name": "counter",
      "version": "1.0.0",
      "depends_on": [],
      "state": "running",
      "start_timeout_ms": 30000,
      "registered": {
        "routes": [{ "method": "POST", "path": "/hits" }],
        "middleware": 0,
        "health_checks": [],
        "services": ["my_app::Counter"],
        "telemetry": false
      }
    }
  ]
}
```

`format_version` changes only when a field is removed or changes meaning; new
fields may appear within a version. Service type names come from
`std::any::type_name` and are for diagnostics only.

## Differences from the ADR

- `Plugin::version` is required, so the snapshot can report it, and
  `Plugin::start_timeout` (default 30 s) sets each plugin's start deadline,
  like `HealthCheck::timeout`.
- Because registration runs inside `App::plugin`, dependencies must be
  registered before their dependents; only self-dependency is reported as a
  cycle.
- Shutdown starts after the connection drain rather than alongside it, so
  requests in flight keep their services; it shares the same deadline.
- `Dispatcher` gains `start`, `start_until`, `shutdown`, `shutdown_until`,
  `has_plugins` and `plugins`, and answers `503` while plugins are not
  running. `fox-lambda` starts plugins during init and stops them on `SIGTERM`.
- Phase 2 adds `Started<T>` and `PluginErrorKind::NotStarted` for values a
  plugin opens in `start`; the ADR's `provide(Arc<T>)` alone cannot carry
  them, because `register` does no I/O. The [ADR](plugins.md#existing-crates-as-plugins)
  lists how the crate wrappers differ from its table.
