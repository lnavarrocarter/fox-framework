# Roadmap and milestones

[Guide](index.md) | [Español](../es/roadmap.md)

## Delivery sequence

H1 remains in documentation review. H2 has an [experimental implementation](engine.md)
in [#58](https://github.com/lnavarrocarter/fox-framework/issues/58); H3-H7 remain planned.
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

## Review before implementation

Binding/null/optional rules and the [type palette](types.md) are approved.
The [expression/dependency contract](expressions.md) approves scalar lexical
rules, precedence, forward references, static cycle rejection and deterministic
calculation order. Finalize remaining lexical boundaries, exact numeric notation,
concrete helper APIs/version format/resource budgets, alias and literal-dollar compatibility,
HTML context rules, and composition syntax. Define static/dynamic equivalence
fixtures. Record accepted changes in both languages before implementing them.
The [helper registration/signature/purity policy](helpers.md) is approved;
native code isolation is not promised.
The [resource policy](resources.md) is approved: finite engine ceilings,
independent render budgets, metered work and cooperative cancellation.
Numerical limits, exact costs and the Rust API are not finalized.

Later milestone umbrella issues must be split into bounded tasks with real
dependencies and acceptance evidence when their work begins. No automatic
merge, release or closing of obsolete npm PRs is part of this plan.
