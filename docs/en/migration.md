# Migration and compatibility

[Guide](index.md) | [Español](../es/migration.md)

## Current replacement

`2.0.0-beta.1` is a Rust replacement, not a feature-parity port or Node
binding. Since the alpha it recovers most 1.x integrations as separate crates
(databases, Redis, model providers, agents, vectors, events, deployment); see the
[release notes](release-notes.md). Existing npm releases remain unchanged. The
complete 1.x tree is preserved at `fd888a62bd762a986094cfb9b9ca9a216034a3c0`.

PR [#44](https://github.com/lnavarrocarter/fox-framework/pull/44) introduced the
Rust replacement and is merged. Documentation does not publish a crate or
close historical npm updates.

## Capability matrix

| Capability | Available in beta | Future direction |
| --- | --- | --- |
| Independent factory, configuration, HTTP/1.1 router | Yes | H4 hardening/integration |
| Async middleware, typed JSON/errors, HTTP limits/drain | Yes | H4 web/API controls |
| Rust HTTP/site CLI | Yes | [Confined site build/preview](sites.md) |
| `.fox` parser, functions/helpers, HTML rendering | Experimental (H2) | [Implemented subset](engine.md), no complete H2 claim |
| Exported schema / render coherence | Directed H2 tests with independent draft 2020-12 validation | [Structural boundaries and semantic exclusions](engine.md) |
| Engine fuzzing | [Bounded native smoke](fuzzing.md), isolated nightly tooling | Longer campaigns and broader targets pending; no certification |
| Layouts, components, assets and site generation | Implemented (H3) | [Shared composition](composition.md), [sites](sites.md) |
| HTTP validation, CORS, rate limiting, OpenAPI | Implemented, opt-in H4 | [Adapters](http-adapters.md), [controls](web-controls.md) |
| Logging, traces and metrics | `http.request` span with OTel conventions and W3C context; the `fox-otel` crate exports traces, RED metrics and logs over OTLP/HTTP, with optional Prometheus | [Telemetry](telemetry.md), [scope and privacy](http-adapters.md) |
| Authentication/authorization, database adapters | Optional `auth`: local sessions/roles and SQLite | [Permission-aware editor](auth.md); other identity/data adapters deferred |
| Streaming/WebSockets | Optional `streaming`: bounded native transports, rooms with presence and a pluggable backplane (Redis in `fox-redis`) | [Wire/lifetime contract](realtime.md), [rooms](rooms.md) |
| Health checks and readiness | Optional `health`: `/healthz`, `/readyz`, bounded checks and draining | [Health](health.md), [resilience](resilience.md), [telemetry](telemetry.md) |
| AI data generation | Optional `ai`: explicit compatible endpoint/model | [Validated data, not generated-source execution](ai.md) |
| Resilience (retries, circuit breaker, bulkheads) | Optional `resilience`: composable policies without the server | [Policies and events](resilience.md); H9–H11 adapters |
| PostgreSQL, MySQL/MariaDB | `fox-sql` crate: pooling, transactions, explicit migrations, health check | [SQL guide](sql.md); `auth` on PostgreSQL pending |
| Redis: cache, distributed rate limiting, pub/sub | `fox-redis` crate: JSON cache with TTLs, shared `QuotaStore` for the core limiter, bounded pub/sub | [Redis](redis.md); Redis-backed auth sessions in [#124](https://github.com/lnavarrocarter/fox-framework/issues/124) |
| Document stores (MongoDB, DynamoDB) | `fox-mongo` and `fox-dynamodb` crates: typed repositories with versions and pagination | [Document stores](documents.md) |
| Vector stores (pgvector, Qdrant, Chroma, Pinecone) | `fox-vectors` contract with portable filters and an in-memory store; `fox-qdrant`, `fox-chroma`, `fox-pinecone` crates and the `pgvector` feature of `fox-sql` | [Vector stores](vectors.md) |
| Chat models (Anthropic, Ollama, GitHub Models/Copilot, OpenAI-compatible) | Optional `models`/`ai` contract plus `fox-anthropic`, `fox-ollama`, `fox-github-models` crates: tools, streaming, typed errors | [Model providers](models.md) |
| Tool-using agents | `fox-agents` crate: bounded loop with validated tools, approval hook and limits | [Agents](agents.md) |
| Events (bus, outbox, brokers) | `fox-events` crate: typed bus with retries and dead letters, transactional outbox over `fox-sql`, Redis Streams, NATS JetStream | [Events](events.md) (NATS: [#129](https://github.com/lnavarrocarter/fox-framework/issues/129)) |
| Deployment (Docker, Compose, Kubernetes/Helm, systemd, LXC) | Templates in `deploy/` running one example service built from plugins; `shutdown_signal()` drains on SIGTERM | [Deployment](deploy.md) |
| Serverless (AWS Lambda) | `fox-lambda` crate: API Gateway REST and HTTP APIs and Function URLs through the normal pipeline, SAM template | [AWS Lambda](lambda.md) |
| Plugins | Optional `plugins`: `Plugin` trait, ordered start/shutdown, typed services and an inspectable snapshot; a `plugin` feature in `fox-otel`, `fox-redis`, `fox-sql` and `fox-events` ([#138](https://github.com/lnavarrocarter/fox-framework/issues/138)), used by `deploy/app`. No runtime loading, manifests or permissions (TS `tsfox/core/plugins`) | [Plugins](plugin-api.md), [ADR](plugins.md); `fox-mongo`, `fox-dynamodb`, model and vector crates and NATS not wrapped |
| TLS and HTTP/2 | No | Not promised by these milestones |
| Next.js/Nextra website | Removed; real Fox-rendered bilingual guide/API website | [Build and publication gates](sites.md) |

The first new local identity/SQLite and compatible-model adapters do not promise
legacy API compatibility. Remaining DB/identity/provider/serverless
integrations remain unported, and plugins are compiled in rather than loaded
at runtime; resilience has its core policies
(`resilience`), Redis its `fox-redis` crate, vector stores the
`fox-vectors` crates and events the `fox-events` crate, not the legacy API.
A roadmap item is not implementation evidence.

## HTTP application migration

Use the public `FoxFactory`, owned `App`, `ServerConfig` and `Server`. Bind
before announcing readiness; use `local_addr` for an ephemeral port. No
singleton, early callback or automatic `/api` prefix exists. Exact paths,
case and trailing slashes matter. Await `serve_until` to drain connections.

Default limits are 1 MiB request bodies, 30-second header and separate
body/handler deadlines, 1,024 concurrent accepted connections and a 10-second
drain. Cooperative async handlers are required; blocking code is not preempted.
Errors from internal handlers are sanitized. Optional headers are not an
authentication, CSRF or TLS system.

See the [available quick start](getting-started.md).

## Historical `.fox` migration boundary

The historical renderer substituted `{{name}}` and `{{object.member}}`.
Separate helpers handled `Input::`, `$name`, sections and legacy actions;
the historical sample mixed those forms. This is not evidence that a single
complete language was integrated.

Do not assume old `.fox` files are compatible. The H2 engine rejects the
legacy interpolation alias and executable directives; classify each sample
as supported, explicitly transformed or rejected.
No JavaScript `Exec::` body is automatically translated or executed.
`Input::` computed values use the approved restricted-function direction;
see the current [implemented subset](engine.md), not only the H1 draft.

Static and dynamic rendering must share that contract from the first engine.
HTTP integration and site commands are implemented in the H4/H3 adapters.

## Release and maintenance

The beta is not published to crates.io; use Git or local dependencies. Historical
npm Dependabot PRs become obsolete when the replacement merges, not when this
documentation is written. Keep unrelated GitHub Projects unchanged unless
explicitly authorized. No throughput, coverage or production-readiness claim
is made. H7 defines the first stable release gate without full ecosystem parity.
