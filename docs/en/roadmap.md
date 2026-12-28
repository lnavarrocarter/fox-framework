# Roadmap and milestones

[Guide](index.md) | [Español](../es/roadmap.md)

## Delivery sequence

H1 remains in documentation review. H2 has an [experimental implementation](engine.md)
in [#58](https://github.com/lnavarrocarter/fox-framework/issues/58) and executable
shared contracts in [#60](https://github.com/lnavarrocarter/fox-framework/issues/60).
H3–H6 and the H8–H12 plan are merged on `main`: the selected H5/H6 adapters,
the mobile artifact, operations, data, models and agents, vectors, events and
deployment. H7 still requires physical-device evidence and owner acceptance.
The [real Fox website](sites.md) replaces the provisional generator, including API pages.
The HTTP alpha came from PR #44. The next milestone is `2.0.0-beta.1`
([release notes](release-notes.md)), prepared on `main` and tagged only after
owner approval; it is not the H7 stable release.

| Milestone | Scope | Dependencies | Tracking |
| --- | --- | --- | --- |
| H1 | Bilingual contract, architecture, language, security, migration | Rust infrastructure in #44 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/4), [#45](https://github.com/lnavarrocarter/fox-framework/issues/45) |
| H2 | Restricted Fox parser/evaluator and static/dynamic rendering | Reviewed H1 and conformance fixtures | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/5), [#51](https://github.com/lnavarrocarter/fox-framework/issues/51) |
| H3 | Real static site, composition, assets and CLI | H2 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/3), [#52](https://github.com/lnavarrocarter/fox-framework/issues/52) |
| H4 | Dynamic HTTP integration, web/API controls and observability | H2; parallel to H3 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/1), [#53](https://github.com/lnavarrocarter/fox-framework/issues/53) |
| H5 | Authentication/authorization and persistence | H4; first adapter selected by use case | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/2), [#54](https://github.com/lnavarrocarter/fox-framework/issues/54) |
| H6 | Streaming/WebSockets, agents/AI and other ecosystem recovery | H4; individual data-backed work may need H5 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/6), [#55](https://github.com/lnavarrocarter/fox-framework/issues/55); plugins P1 [#137](https://github.com/lnavarrocarter/fox-framework/issues/137) in [plugins](plugin-api.md), P2 [#138](https://github.com/lnavarrocarter/fox-framework/issues/138) (crate wrappers, `deploy/app`) in [plugins](plugin-api.md#plugins-for-the-integration-crates) |
| H7 | First stable compatibility/security/package/release gate | H3 and H4; H1/H2 inherited | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/7), [#56](https://github.com/lnavarrocarter/fox-framework/issues/56) |
| H8 | Operations: health/readiness, resilience and OpenTelemetry | #92 closed; [adapter ADR](adapters.md) | [#104](https://github.com/lnavarrocarter/fox-framework/issues/104) implemented in [health](health.md); [#105](https://github.com/lnavarrocarter/fox-framework/issues/105) in [resilience](resilience.md); [#106](https://github.com/lnavarrocarter/fox-framework/issues/106) in [telemetry](telemetry.md) |
| H9 | Data: PostgreSQL, MySQL/MariaDB, Redis, MongoDB, DynamoDB | H8 | [#107](https://github.com/lnavarrocarter/fox-framework/issues/107) in [SQL](sql.md), [#108](https://github.com/lnavarrocarter/fox-framework/issues/108) in [Redis](redis.md) (sessions: [#124](https://github.com/lnavarrocarter/fox-framework/issues/124)), [#109](https://github.com/lnavarrocarter/fox-framework/issues/109) in [document stores](documents.md) |
| H10 | AI and agents: Anthropic, Ollama, GitHub Models, agents and vectors | H8; pgvector needs H9 | [#110](https://github.com/lnavarrocarter/fox-framework/issues/110) in [model providers](models.md), [#111](https://github.com/lnavarrocarter/fox-framework/issues/111) in [agents](agents.md), [#112](https://github.com/lnavarrocarter/fox-framework/issues/112) in [vector stores](vectors.md) |
| H11 | Events and sockets: typed bus, outbox, rooms and pub/sub | H8; Redis from H9 | [#113](https://github.com/lnavarrocarter/fox-framework/issues/113) implemented in [events](events.md) (NATS JetStream: [#129](https://github.com/lnavarrocarter/fox-framework/issues/129)); [#114](https://github.com/lnavarrocarter/fox-framework/issues/114) in [rooms](rooms.md) |
| H12 | Deployment: Docker/Compose, Helm, Lambda, systemd and LXC | H8 | [#115](https://github.com/lnavarrocarter/fox-framework/issues/115), [#116](https://github.com/lnavarrocarter/fox-framework/issues/116), [#118](https://github.com/lnavarrocarter/fox-framework/issues/118) in [deployment](deploy.md); [#117](https://github.com/lnavarrocarter/fox-framework/issues/117) in [AWS Lambda](lambda.md) |
| Beta | `2.0.0-beta.1`: H8–H12 done; version, changelog and release notes | H8–H12 merged | [Release notes](release-notes.md); tagged `v2.0.0-beta.1` (pre-release, 2026-12-15) |
| H14 | Interactive islands: browser interactivity hydrated with the Fox engine in WASM | Accepted; implementation after [#147](https://github.com/lnavarrocarter/fox-framework/issues/147) | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/14), [#166](https://github.com/lnavarrocarter/fox-framework/issues/166); [islands ADR](islands.md) (accepted; not implemented) |

Do not make all H5/H6 features release prerequisites without an explicit scope
decision. Do not guess dates or advertise throughput/coverage before measuring.

## H1 acceptance

- [#46](https://github.com/lnavarrocarter/fox-framework/issues/46): bilingual vision and current/proposed architecture.
- [#47](https://github.com/lnavarrocarter/fox-framework/issues/47): reviewable `.fox` contract, approved choices separated from draft grammar.
- [#48](https://github.com/lnavarrocarter/fox-framework/issues/48): security/trust model and future verification requirements.
- [#49](https://github.com/lnavarrocarter/fox-framework/issues/49): honest migration matrix and current quick start.
- [#50](https://github.com/lnavarrocarter/fox-framework/issues/50): matching guide navigation, local-link checks, static docs and CI.

H1 is complete after review and merge, not merely after writing docs or opening
a PR. Proposed grammar remains subject to explicit decisions before H2.

## Next bounded blocks

The [WASM MVP](wasm.md), tracked in
[#65](https://github.com/lnavarrocarter/fox-framework/issues/65), proves
in-browser `.fox` execution and native-output parity. Mobile-emulated Chromium
layout is checked; actual Android/iOS acceptance is still pending.

1. [#62](https://github.com/lnavarrocarter/fox-framework/issues/62): directed
   type/access/HTML/resource boundaries and independent JSON Schema/render
   coherence tests are implemented on the working branch. See the
   [scope and semantic exclusions](engine.md); review is still required.
2. [#68](https://github.com/lnavarrocarter/fox-framework/issues/68) adds
   [bounded compiler/render fuzzing](fuzzing.md), reviewed seeds and CI artifacts.
   Longer campaigns and review of the open PR stack remain pending.
   Passing CI does not finish H1/H2 or authorize automatic merges.
3. [#70](https://github.com/lnavarrocarter/fox-framework/issues/70):
   [consolidation review](stack-review.md) of the pinned stack. The owner approved
   shared-engine composition for static/HTTP/WASM and preparing PRs without merging.
   The [H3/H4 contract](sites-web.md) is now owner-approved, including rendering
   the API reference through Fox. Technical #70 verification is complete;
   review/merge authority remains with the owner.
4. [Shared composition](composition.md), [site CLI/website](sites.md),
   [HTTP/OpenAPI/observations](http-adapters.md) and [web controls](web-controls.md)
   are implemented for review. H3 tracks #75/#77/#78; H4 tracks #74/#73/#76.
   Completion still requires exact-head CI evidence and owner review, not merely code.

The [engine guide](engine.md) now records implemented numeric formatting,
helper APIs, HTML rules and numerical limits. H1 pages remain historical
design references, not the current implementation checklist. Native helpers
are cooperative trusted code, not isolated execution.

## Documentation and publication

The actual Fox pipeline now renders landing, paired guides and public API
from structured compiler metadata, preserving navigation, routes and anchors.
Python only prepares inputs; no rustdoc HTML or Node service is required.
See [build/preview, confinement and ownership details](sites.md).
Pages deploys from `main`; no release has been tagged or published yet. A PR artifact is not a release. Desktop/emulated Chromium proof
is not real Android/iOS acceptance; that publication gate remains open.

Later milestone umbrella issues must be split into bounded tasks with real
dependencies and acceptance evidence when their work begins. No automatic
merge, release or closing of obsolete npm PRs is part of this plan.
