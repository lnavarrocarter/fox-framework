# Fox documentation

[Home](home.md) | [Español](../es/index.md)

Fox is becoming a Rust framework centered on `.fox` web documents, with static
compilation and dynamic rendering. Version `2.0.0-beta.1` (prepared, not yet
tagged) adds operations, data, models and agents, vectors, events and
deployment as separate crates; see the [release notes](release-notes.md).
The [engine](engine.md) remains experimental, without a stable-release claim.

## Start here

- [Release notes: 2.0.0-beta.1](release-notes.md)
- [Getting started: available today](getting-started.md)
- [Runnable examples and website build](examples.md)
- [Experimental engine and AI authoring](engine.md)
- [Shared typed composition](composition.md)
- [Real Fox sites, CLI and website](sites.md)
- [Typed HTTP rendering and OpenAPI](http-adapters.md)
- [Static snapshots, CORS and bounded quotas](web-controls.md)
- [SQLite identities, sessions and permission-aware editor](auth.md)
- [Bounded SSE and WebSockets](realtime.md)
- [Rooms, broadcast and presence over sockets](rooms.md)
- [Health: liveness and readiness](health.md)
- [Plugins: core trait and registry](plugin-api.md)
- [Inspect: the app as structure (`fox inspect --json`)](inspect.md)
- [MCP: Fox tools for coding agents (`fox mcp`)](mcp.md)
- [Generators: routes, plugins and adapters (`fox gen`)](generators.md)
- [Configurable generation of typed AI data](ai.md)
- [Model providers: Anthropic, Ollama, GitHub Models and OpenAI-compatible](models.md)
- [Agents: bounded tool loops over any model](agents.md)
- [Machine-readable docs: llms.txt and AGENTS.md](llms.md)
- [Diagnostics: stable codes and `fox check`](diagnostics.md)
- [Resilience policies: timeouts, retries, circuit breakers and bulkheads](resilience.md)
- [Telemetry: tracing conventions and OpenTelemetry](telemetry.md)
- [SQL databases: PostgreSQL and MySQL/MariaDB](sql.md)
- [Redis: cache, shared rate limiting and pub/sub](redis.md)
- [Document stores: MongoDB and DynamoDB](documents.md)
- [Vector stores: pgvector, Qdrant, Chroma and Pinecone](vectors.md)
- [Events: typed bus, transactional outbox and brokers](events.md)
- [Deployment: Docker, Compose, Kubernetes, systemd and LXC](deploy.md)
- [AWS Lambda: API Gateway and Function URLs](lambda.md)
- [Real iPhone/Android acceptance artifact](mobile-acceptance.md)
- [Real browser render: WebAssembly MVP and mobile limits](wasm.md)
- [Bounded engine fuzzing and reproduction](fuzzing.md)
- [H1/H2 stack consolidation review](stack-review.md)

The engine guide describes implemented behavior and executable conformance.
Use it before the historical design references below.

## Design and reference

- [Vision: Fox for people and models](vision.md)
- [Press kit: copy, announcements and brand](press-kit.md)
- [Architecture: current and proposed](architecture.md)
- [Approved H3/H4 implementation contract](sites-web.md)
- [Owner-selected mobile and H5-H7 contract](mobile-h5-h7.md)
- [Support policy and H7 evidence gates](release-readiness.md)
- [Fox language: proposed specification](fox-language.md)
- [Approved type contract](types.md)
- [Approved expressions and dependency contract](expressions.md)
- [Approved Rust helper contract](helpers.md)
- [Approved resource policy](resources.md)
- [Security model and implementation requirements](security.md)
- [Migration and compatibility](migration.md)
- [Roadmap and GitHub milestones](roadmap.md)
- [ADR: adapter crate layout (H8–H12)](adapters.md)
- [ADR (accepted, phase 1 implemented): plugin system](plugins.md)
- [ADR (accepted, not implemented): interactive islands hydrated with WASM](islands.md)

## Reading status

**Available** means implemented in the Rust beta. **Approved direction** means
an owner-approved design choice, not an implemented feature. **Proposed** means
a draft detail requiring review before implementation. **Planned** means future
work with no completion claim.

H1 pages retain historical design samples; the [engine guide](engine.md)
identifies the implemented subset. Runnable examples include
[HTTP](../../examples/hello.rs) and [template authoring](../../examples/marketing.rs).
Source documentation is bilingual; automatic checks verify counterpart files
and local links, not translation accuracy or implementation of proposed syntax.

Tracking: [H1 #45](https://github.com/lnavarrocarter/fox-framework/issues/45).
