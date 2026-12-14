# ADR: adapter crate layout

[Guide](index.md) | [Español](../es/adapters.md)

**Status:** approved direction for H8–H12 ([#103](https://github.com/lnavarrocarter/fox-framework/issues/103)).
It describes how operations, data, AI, events and deployment integrations are
packaged. It does not describe implemented features.

## Context

The TypeScript framework shipped one package per integration (`packages/db-postgres`,
`packages/model-anthropic`…). The Rust version currently keeps everything in the
`fox-framework` crate behind features (`server`, `site`, `auth`, `streaming`,
`ai`). Milestones H8–H12 add dozens of integrations with heavy dependencies
(SQL drivers, the AWS SDK, OpenTelemetry, vector clients). Adding them as
features of the main crate would lengthen builds, mix TLS and version policies,
and slow down CI for every change.

## Decision

1. **Contracts in the core, implementations in crates.** `fox-framework` defines
   the shared traits and types behind lightweight features with no new
   external dependencies:
   - `health`: `HealthCheck`, registry and aggregate status (H8-A).
   - `resilience`: timeout, retry, circuit-breaker and concurrency policies on
     `tokio` (H8-B).
   - `tracing` conventions (span names and attributes) that every adapter
     follows; the OpenTelemetry exporter lives outside (H8-C).
   - Data, model, vector and event traits when their milestone arrives
     (H9–H11).
2. **One crate per integration with its own dependencies**, under `crates/`:

   | Milestone | Crates |
   | --- | --- |
   | H8 | `fox-otel` |
   | H9 | `fox-sql` (features `postgres`, `mysql`), `fox-redis`, `fox-mongo`, `fox-dynamodb` |
   | H10 | `fox-anthropic`, `fox-ollama`, `fox-github-models`, `fox-agents`, `fox-qdrant`, `fox-chroma`, `fox-pinecone`; pgvector as the `pgvector` feature of `fox-sql` |
   | H11 | `fox-events` (in-process bus + outbox), brokers as features (`redis`, `nats`) |
   | H12 | `fox-lambda`; Docker, Helm, systemd and LXC are templates in `deploy/`, not crates |

3. **What exists stays put for the beta.** `auth` (SQLite) and `ai`
   (OpenAI-compatible endpoint) remain core features. Moving them into their
   own crates is decided after the beta, with a migration notice.
4. **Lockstep versioning.** All crates share the `fox-framework` version
   (`[workspace.package]`) and are published together. They depend on the core
   with `path` + exact `version`.
5. **Same rules for every crate:** edition 2024, the core's MSRV, `rustls` as
   the only TLS stack, the `tokio` runtime, and no default features that open
   the network or read environment variables implicitly.

## Common adapter contract

Every adapter crate must:

- Take explicit configuration (a struct with bounded limits and `validate()`);
  never read the environment on its own.
- Register a `HealthCheck` with its own timeout that leaks no internal details.
- Wrap outgoing calls in the `resilience` policies; retry only operations
  declared idempotent.
- Emit spans and metrics following the core `tracing` conventions, without
  personal data, secrets or high-cardinality labels.
- Hide secrets in `Debug` output and errors, and map its errors to the core
  error categories.
- Honour the server's graceful shutdown (close pools and connections).

## Testing and CI

- **Unit tests** without network in every crate; they run in the `validate` job.
- **Integration tests** against the real service (Postgres, MySQL, Redis,
  MongoDB, Ollama…) in one CI job per crate with service containers. They are
  enabled by `FOX_IT_<SERVICE>=1`, so locally they do nothing without the
  service.
- Paid providers (Anthropic, Pinecone, real DynamoDB) are tested with HTTP
  doubles in CI; tests against the real service are manual and optional.
- `cargo audit` covers the whole workspace.

## Publishing

No crate is published to crates.io before the beta. Publishing is a release
action and needs explicit owner approval.

## Consequences

- An app compiles only what it uses: `fox-framework` plus the crates it adds.
- Each integration has its own CI and can move without blocking the others.
- The workspace grows; the maintenance cost is bounded by the common contract
  and lockstep versioning.
