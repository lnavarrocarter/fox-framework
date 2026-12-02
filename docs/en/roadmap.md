# Roadmap and milestones

[Guide](index.md) | [Español](../es/roadmap.md)

## Delivery sequence

H1 remains in documentation review. H2 has an [experimental implementation](engine.md)
in [#58](https://github.com/lnavarrocarter/fox-framework/issues/58) and executable
shared contracts in [#60](https://github.com/lnavarrocarter/fox-framework/issues/60).
H3-H7 framework capabilities remain planned; provisional website work is tracked
separately in [#63](https://github.com/lnavarrocarter/fox-framework/issues/63).
The HTTP alpha comes from PR #44. Neither branch means the template roadmap is complete.

| Milestone | Scope | Dependencies | Tracking |
| --- | --- | --- | --- |
| H1 | Bilingual contract, architecture, language, security, migration | Rust infrastructure in #44 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/4), [#45](https://github.com/lnavarrocarter/fox-framework/issues/45) |
| H2 | Restricted Fox parser/evaluator and static/dynamic rendering | Reviewed H1 and conformance fixtures | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/5), [#51](https://github.com/lnavarrocarter/fox-framework/issues/51) |
| H3 | Real static site, composition, assets and CLI | H2 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/3), [#52](https://github.com/lnavarrocarter/fox-framework/issues/52) |
| H4 | Dynamic HTTP integration, web/API controls and observability | H2; parallel to H3 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/1), [#53](https://github.com/lnavarrocarter/fox-framework/issues/53) |
| H5 | Authentication/authorization and persistence | H4; first adapter selected by use case | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/2), [#54](https://github.com/lnavarrocarter/fox-framework/issues/54) |
| H6 | Streaming/WebSockets, agents/AI and other ecosystem recovery | H4; individual data-backed work may need H5 | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/6), [#55](https://github.com/lnavarrocarter/fox-framework/issues/55) |
| H7 | First stable compatibility/security/package/release gate | H3 and H4; H1/H2 inherited | [Milestone](https://github.com/lnavarrocarter/fox-framework/milestone/7), [#56](https://github.com/lnavarrocarter/fox-framework/issues/56) |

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
   The [H3/H4 contract proposal](sites-web.md) still requires detailed approval
   before adding layouts, components, iteration or the new adapters.
4. Build a real Fox reference site under H3; integrate the renderer with HTTP
   under H4. Neither adapter is implied by the shared render primitive.

The [engine guide](engine.md) now records implemented numeric formatting,
helper APIs, HTML rules and numerical limits. H1 pages remain historical
design references, not the current implementation checklist. Native helpers
are cooperative trusted code, not isolated execution.

## Documentation and provisional website

Approved scope: landing, ES/EN guides and runnable examples using the current
Python/rustdoc static generator, without Node. This can improve independently
of engine features. Public Pages deployment stays gated on `main`; a PR
artifact is not a public release or deployment.
The owner's updated publication gate requires real Fox rendering and mobile
validation: the Python/rustdoc website is a content/design prototype, not an
approved public product launch. The separate WASM demo does not migrate it.

The later migration to Fox belongs to H3 and must preserve content, language
navigation and routes. The provisional website is **not** evidence that Fox
already has a site generator or preview CLI.

Later milestone umbrella issues must be split into bounded tasks with real
dependencies and acceptance evidence when their work begins. No automatic
merge, release or closing of obsolete npm PRs is part of this plan.
