# H1: Bilingual contract and documentation

Parent: https://github.com/lnavarrocarter/fox-framework/issues/45
Milestone: https://github.com/lnavarrocarter/fox-framework/milestone/4
Infrastructure prerequisite: PR #44, still unmerged.

## Approved scope

Document vision, actual/proposed architecture, a reviewable Fox language draft,
security requirements, migration and a seven-milestone roadmap in ES/EN.
Input:: supports values and pure JavaScript-like functions with registered Rust
helpers; no full JavaScript. The first engine must support both static and
dynamic rendering. Exact unapproved grammar details remain marked proposed.

No engine, helper, authentication or database implementation in H1. Static
documentation uses Python standard-library checks and rustdoc Markdown rendering,
not a new dependency or website framework.

## Acceptance

- [ ] #46: bilingual vision and current/proposed architecture.
- [ ] #47: language contract distinguishing approved choices from draft details.
- [ ] #48: trust/security model without claiming an audit or implementation.
- [ ] #49: current migration/status matrix and honest executable quick start.
- [ ] #50: counterpart/local-link checks, static bilingual navigation and CI.
- [ ] Documentation reviewed and merged before marking H1 complete.

Source guides: `docs/en/` and `docs/es/`. The tooling checks counterpart files,
shared command/code samples and links, not semantic translation quality or
conformance of a nonexistent `.fox` engine.

## Validation before review

16 paired guide pages built with rustdoc; source and generated guide/API
navigation resources checked. Four focused documentation-tool tests and the
existing Rust README doctest passed. No runtime engine implementation or
language-conformance claim accompanies this documentation.
