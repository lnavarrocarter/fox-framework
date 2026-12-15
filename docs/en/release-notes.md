# Release notes: 2.0.0-beta.1

[Guide](index.md) | [Español](../es/release-notes.md)

**Status:** tagged `v2.0.0-beta.1` and released as a GitHub pre-release on
2026-12-15; nothing is published to crates.io.

The beta completes the H8–H12 plan that followed the alpha: operations, data,
models and agents, vectors, events and sockets, and deployment. Every
integration is its own crate and follows the [adapter contract](adapters.md).
It is feature-complete for that plan. It is not a stable release and makes no
production-readiness, performance or SLA claim. The full list of changes is in
the [changelog](../../CHANGELOG.md).

## Install

The crates are not on crates.io. Depend on the Git tag `v2.0.0-beta.1`, and pick
the same source for every Fox crate so their exact versions match:

```toml
[dependencies]
fox-framework = { git = "https://github.com/lnavarrocarter/fox-framework", tag = "v2.0.0-beta.1", features = ["health", "resilience"] }
fox-sql = { git = "https://github.com/lnavarrocarter/fox-framework", tag = "v2.0.0-beta.1" }
```

## What is in the beta

| Area | Core feature or crate | Guide |
| --- | --- | --- |
| Health and readiness | `health` | [Health](health.md) |
| Resilience | `resilience` | [Resilience](resilience.md) |
| Telemetry | `telemetry` module, `fox-otel` | [Telemetry](telemetry.md) |
| SQL | `fox-sql` (PostgreSQL, MySQL/MariaDB, `pgvector`) | [SQL](sql.md) |
| Redis | `fox-redis` | [Redis](redis.md) |
| Document stores | `fox-mongo`, `fox-dynamodb` | [Document stores](documents.md) |
| Chat models | `models`, `ai`, `fox-anthropic`, `fox-ollama`, `fox-github-models` | [Model providers](models.md) |
| Agents | `fox-agents` | [Agents](agents.md) |
| Vector stores | `fox-vectors`, `fox-qdrant`, `fox-chroma`, `fox-pinecone` | [Vector stores](vectors.md) |
| Events | `fox-events` | [Events](events.md) |
| Socket rooms | `streaming` | [Rooms](rooms.md) |
| Deployment | `deploy/` templates, `shutdown_signal()` | [Deployment](deploy.md) |
| AWS Lambda | `fox-lambda` | [AWS Lambda](lambda.md) |

## Upgrading from 2.0.0-alpha.1

- Bump every Fox crate together; they require each other's exact version.
- Struct literals of `ServerConfig` and `AuthLimits` need the new
  `write_timeout` and `pending_challenges` fields, or `..Default::default()`.
- Matches on `ai::ConfigError` need an arm for the new `Header` variant.
- With `POST /users/:id` registered, `POST /users/new` now reaches it instead
  of answering 405.
- The `ai` feature also enables `models`, `resilience` and `health`.
- Templates with dynamic `href`/`src` outside the allowed elements, `<base>`,
  `<embed>`, `<object>`, unreviewed `<link rel>` or nested interactive content
  no longer compile.
- Replace a Ctrl-C-only shutdown future with `fox_framework::shutdown_signal()`
  so `SIGTERM` drains connections in containers and services.

## Known limits

- Not implemented in this beta: NATS for events
  ([#129](https://github.com/lnavarrocarter/fox-framework/issues/129); on `main` after the beta, see
  [events](events.md#nats-jetstream)) and Redis-backed auth sessions
  ([#124](https://github.com/lnavarrocarter/fox-framework/issues/124)).
- `fox-lambda` buffers responses: no Lambda response streaming, ALB events or
  API Gateway WebSocket APIs.
- Rooms across instances deliver at most once; event delivery is at least
  once, so handlers must be idempotent.
- The LXC recipe has not run on a real Proxmox host; the arm64 Lambda build
  and `sam validate` are not part of CI.
- TLS and HTTP/2 belong to a reverse proxy. Real iPhone/Android acceptance
  (H7) is still pending.
