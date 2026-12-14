# Health: liveness and readiness

[Guide](index.md) | [Español](../es/health.md)

The opt-in `health` feature implements
[#104](https://github.com/lnavarrocarter/fox-framework/issues/104) (H8-A).
It adds no external dependencies and registers no endpoints automatically.

```rust,ignore
use fox_framework::health::{self, HealthConfig};
use std::time::Duration;

let app = app
    .health_check(health::from_fn("db", || async { Ok(()) }))?
    .health_check(health::from_fn("search", || async { Ok(()) }).optional())?
    .health_endpoints(HealthConfig {
        shutdown_grace: Duration::from_secs(5),
        ..HealthConfig::default()
    })?;
```

```sh
cargo test --locked --features health --test health
```

## Endpoints

| Path (default) | Answers | Runs checks |
| --- | --- | --- |
| `/healthz` | `200 {"status":"pass"}` while the process serves requests | No |
| `/readyz` | `200` with `pass`/`degraded`, `503` with `fail` | Yes |

Both paths are configurable, accept `HEAD` and send `Cache-Control: no-store`.
The readiness response contains only the aggregate status and `pass`/`fail`
per check name, for example
`{"status":"degraded","checks":{"db":"pass","search":"fail"}}`.
Check errors are logged with `tracing` and never sent to the client.

## Checks

`HealthCheck` is the trait adapters (H9–H11) implement, and any app can
implement it. `health::from_fn` wraps an async closure.

- **Name:** 1 to 64 bytes of lowercase ASCII letters, digits, `-`, `_` or `.`;
  unique per app. At most 64 checks.
- **Required or optional:** a failing required check makes the app `fail`
  (503). An optional one (`.optional()`) only makes it `degraded` (200).
- **Deadline:** 2 s by default (`.with_timeout(...)`), further capped by
  `HealthConfig::total_timeout` (5 s by default). A check that exceeds its
  deadline, returns an error or panics counts as `fail`.

Checks run concurrently. Each evaluation is kept for `cache_ttl` (1 s by
default, 0 disables it, at most 60 s) and simultaneous probes wait for a single
evaluation, so probes do not multiply the load on dependencies.

## Graceful shutdown

Once shutdown is requested, readiness answers `503 {"status":"fail","draining":true}`
without consulting the cache. With a non-zero `shutdown_grace` (at most 300 s)
the server keeps accepting connections for that long so the load balancer
stops sending traffic, then closes the listener and drains connections within
`ServerConfig::shutdown_timeout`. Liveness stays `200` throughout.

Shutdown is requested when the future passed to `Server::serve_until`
resolves. `fox_framework::shutdown_signal()` resolves on `SIGTERM` (Docker,
Kubernetes, systemd) or `SIGINT`; see [deployment](deploy.md).

## Limits

Checks are application code: a check that ignores cancellation may keep using
resources after its deadline, even though its result already counts as
`fail`. Readiness is not authentication; expose these paths only to the
orchestration network if check names are sensitive.
