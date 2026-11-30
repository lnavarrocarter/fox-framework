# Vision and scope

[Guide](index.md) | [Español](../es/vision.md)

## Product direction

Fox should make `.fox` documents the center of building websites in Rust,
without depending on Node.js or another HTTP application framework. Recover
the useful 1.x ecosystem progressively, rather than advertise unported features.

The first usable website milestone is H3. The first stable release does not
need every historical integration: H7 gates the agreed H3/H4 scope.

## Approved choices

- A Fox-owned router and middleware on Hyper/Tokio, without Axum or Actix.
- `Input::` may declare a value or a pure computed value using limited
  JavaScript-like arrow/return syntax and registered Rust helpers.
- No full JavaScript evaluator or arbitrary host code inside `.fox`.
- The first engine must support both static compilation and dynamic rendering.
- Spanish and English documentation; code and public identifiers stay English.

The [experimental H2 engine](engine.md) implements the first vertical slice,
including machine-readable contracts for external AI content generation.
No model provider, autonomous publishing or complete H2 conformance is claimed.

## Boundaries

Static output should be deployable without a dynamic Fox server. Dynamic
rendering must use the same reviewed language semantics with an explicit
request-specific context. Browser JavaScript can be a separately authored
asset; it is not JavaScript executed by the Rust template evaluator.

No promise of browser hydration, a frontend framework, plugin sandboxing,
database/auth integration or historical `.fox` compatibility follows from
these choices. Each needs a separate contract and implementation.

## Completion evidence

H1 delivers reviewed bilingual contracts. H2 delivers a conforming engine.
H3 delivers a real generated site. H4 delivers integrated web/API examples.
Passing HTTP tests alone does not demonstrate any of those template capabilities.
Measured benchmarks and security reviews must precede relevant claims.

See [roadmap](roadmap.md), [language](fox-language.md) and [security](security.md).
