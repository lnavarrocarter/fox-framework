# Experimental Fox engine and AI authoring

[Guide](index.md) | [Español](../es/engine.md)

The H2 implementation branch adds `fox_framework::template`: a typed compiler
and bounded HTML renderer. It is not a release, a complete H2 conformance
claim, a site builder or a new HTTP integration. The earlier HTTP-only alpha
and H1 design snapshots must not be confused with this implementation.

## Run the vertical slice

On the engine implementation branch:

```sh
cargo run --locked --example marketing
cargo test --locked --test template
```

The [marketing example](../../examples/marketing.rs) registers a closed `Page`
schema and a versioned Rust helper, compiles one document and renders human
content plus simulated generated JSON content. It also prints the generation
contract. It makes no model/network calls and publishes no files.

## Pipeline and public API

`EngineBuilder` registers named `Record` schemas, a named `data` root, helpers
and limits. `build` validates and freezes the registry. Wrap the engine in
`Arc`, then call `compile` to obtain a reusable `CompiledTemplate`.

The declaration parser creates a positioned expression AST, checks types and
all dependencies, and schedules calculations deterministically. HTML uses a
specialized HTML5 parser and compiles to an owned plan. Static builds and
dynamic applications both call `render(data, bindings)` to obtain complete
HTML. There are no separate static/dynamic language implementations.

`contract()` exports JSON Schema draft 2020-12 under `contentSchema`, plus
helper names, versions and signatures. Validate the entire generated content
object with `data` and `bindings`; `render` independently enforces the engine
types. Helper type references use the content schema's named definitions.
The contract also reports ceilings and the binary64/unordered-map model.
Schemas do not prove factual accuracy, design quality or permission to publish.

## Values, records and expressions

Strings, booleans, finite binary64 numbers, nullable types, arrays, maps and
registered named records are supported. Record fields are required by default
or explicitly optional, without defaults/calculations inside schemas.
Unknown fields/bindings, recursive records and computed overrides fail.

Expressions support `+`, `??`, grouping, typed helper calls, collection literals
and access. `+` binds above `??`; both associate left. Access binds above both.
Record fields use dot access; arrays use numeric indices and maps string keys.
Absent map keys, optional fields and valid out-of-range indices produce Missing.
Invalid indices, unknown record fields and access on null/Missing fail.
Resolve Missing before passing values to helpers or returning a computed input.

Arrays retain order. Maps have no promised iteration order; native helpers
must specify an explicit ordering before observable enumeration. Literal values
evaluate in source order; duplicate keys and trailing commas are rejected.
External JSON is supplied as `serde_json::Value`; duplicate source JSON keys
must be rejected at the application's decoding boundary if that is required.

Declarations precede HTML. Identifiers are case-sensitive ASCII with reserved
language/type names. Scalar strings/numbers use JSON syntax, without comments,
single-quoted expression strings, backticks or lone Unicode surrogates.
Numbers format through serde_json binary64 conversion, normalize negative zero
and remove an unnecessary `.0`, including before an exponent.

## HTML and diagnostics

Interpolate declared inputs with `$name`; `$$` is a literal dollar.
`{{...}}` and historical executable directives are not supported. There is no
raw HTML escape hatch. Collections require explicit transformation to scalars.
The renderer normalizes HTML rather than preserving source formatting.

Interpolation is limited to reviewed text/attribute contexts; unsupported
contexts fail rather than receive generic escaping. Full script/style,
SVG/MathML elements are rejected in this first slice. Use external CSS links.
Dynamic href/src validate the assembled value: relative/fragment/http/https,
plus mailto/tel only for href; controls and other schemes fail.
Dynamic attributes are limited to id/class/title/alt/role/placeholder/value,
aria-label/aria-description and href/src. This slice also rejects template,
noscript, iframe, xmp, noembed, noframes and plaintext elements because their
special parsing contexts are not supported. Static event/style attributes and
static URLs remain trusted author content, not sanitized or URL-filtered.

`Diagnostic` exposes a code, optional original-source byte span and resource
name, not argument values or private helper error text. HTTP status mapping,
preview isolation and publishing remain application responsibilities.
Trusted native helper panics/side effects are not sandboxed.

## Resource accounting

Defaults per operation: 256 KiB source, 1 MiB logical input/value bytes,
2 MiB HTML, depth 64 and 1,000,000 work units. Configurable depth has a hard
implementation ceiling of 128. Render options can only tighten engine limits.

Work charges processed syntax/value nodes and traversed/copied bytes, not CPU
time. Logical value sizes count string/key UTF-8 bytes, collection entries and
eight bytes per scalar. Incoming data and bindings share the input allowance;
materialized values and helper arguments/results are checked as well.
The accounting is conservative logical work, not an allocator/heap meter.
Compiled source/depth ceilings are checked again against render overrides.
Cancellation is cooperative. Native helpers must charge before additional
work/allocation; result validation cannot undo an excessive native allocation.

## AI boundary and remaining work

An external agent reads schemas, generates data or proposes `.fox`, receives
diagnostics and retries under its own limits. It cannot register native helpers
or acquire host capabilities through a template. Prefer reviewed templates
with generated data before allowing generated designs.

Generated templates require review and isolated preview before promotion:
**compilation is not sanitization** of trusted-author static HTML.
No provider, autonomous repair loop, browser preview or publication pipeline is
implemented. Layouts/components/iteration, H3 assets/site CLI, H4 HTTP
integration, fuzzing, independent security review and complete design-vector
conformance remain open. No production-readiness claim follows from this slice.
