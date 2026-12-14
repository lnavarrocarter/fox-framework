# Experimental Fox engine and AI authoring

[Guide](index.md) | [Español](../es/engine.md)

The H2 implementation branch adds `fox_framework::template`: a typed compiler
and bounded HTML renderer. This guide covers the single-source core, not a
release or complete H2 conformance claim. See the later implemented
[composition](composition.md), [site](sites.md) and [HTTP](http-adapters.md)
adapters separately. The earlier HTTP-only alpha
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

## Executable shared contracts

```sh
cargo test --locked --lib template::conformance -- --nocapture
cargo test --locked --doc
```

The [test harness](../../src/template/conformance.rs) reads the five shared
JSON files directly. Of their 109 cases, **104 exercise the real engine**:
22 Input, 25 type, 19 helper, 25 expression and 13 resource scenarios.
One additional expression case checks the actual parser AST for associativity.
Registry immutability has a separate compile-fail doctest on `Engine`.
Three tagged NaN/infinity cases are explicitly **not engine executions**:
`serde_json::Value` cannot represent them. Tagged states are fixture metadata,
not an accepted template or external-value format. The six Rust harness tests
are runners/regressions, not six individual contract vectors.

Compilation, resolved values/Missing states and normalized HTML use the same
production pipeline. Checks cover helper traces, calculation order, typed
failures, resource names and requested source-span/redaction assertions.
Static/dynamic labels designate this shared primitive; these tests do not
implement or certify site/HTTP adapters.

Resource vectors now specify real source, numerical limits and cooperative
mock workloads: shared helper work, checks before allocation, cancellation,
failure without truncated output, and reuse of a compiled plan after exhaustion.
Mock behaviors are test-only Rust closures, not built-in helpers. Unknown
fixture fields/behaviors fail. Fixtures ship in the crate; CI also executes
the packaged harness.

Historical diagnostic categories are deliberately mapped to concrete codes:
`type_mismatch` includes phase-specific argument/result/addition mismatches;
`incompatible_result_type` maps to `result_type_mismatch`;
`return_type_mismatch` to `helper_return_type_mismatch`;
`missing_argument_value` to static `argument_type_mismatch`;
`duplicate_helper` to `invalid_helper_registration`;
`non_finite_result` to `non_finite_number`;
`invalid_syntax` to `syntax_error`/`invalid_number`;
`budget_exhausted` to `resource_limit` specifically for `work`;
`resource_limit_exceeded` to `resource_limit`;
`invalid_resource_configuration` to `increased_render_limit`;
`render_cancelled` to `cancelled`; and
`collection_requires_transform` to `non_scalar_interpolation`.
Resource labels `source`/`output` map to `source_bytes`/`output_bytes`.
Other categories match exactly; an arbitrary error never satisfies a vector.

The harness exposed an overflow diagnostic divergence: valid JSON-number
syntax `1e400` now reports `non_finite_number`, not `invalid_number`.
Regression tests retain strict JSON numeric grammar and cover signed overflow,
finite underflow, negative zero and binary64 boundaries.

## Boundary coverage and schema coherence

[Issue #62](https://github.com/lnavarrocarter/fox-framework/issues/62) adds
focused cases in [the integration tests](../../tests/template.rs), without
changing the 109 historical vectors or extending the language. Five additional
tests exercise the real compiler/render pipeline with table-driven cases.

The exported `contentSchema` is checked against its draft 2020-12 meta-schema,
then compiled by the independent `jsonschema` validator. The same complete
`data`/`bindings` objects are validated independently and rendered by Fox.
The validator is a development dependency only, with HTTP/file resolution
features disabled; it is not part of the production renderer or WASM adapter.

| Boundary | Exported schema | Actual render |
| --- | --- | --- |
| Nested records, array/map members, optional and nullable fields | Enforces declared structure | Same acceptance/rejection in the directed cases |
| Missing required fields, unknown keys, invalid types, computed overrides | Rejects | Typed diagnostic checked |
| Omitted defaulted input / valid explicit override | Accepts | Applies default / override |
| Negative or fractional array index | Accepts the number type | `invalid_index` |
| Disallowed assembled dynamic URL | Accepts the string type | `invalid_dynamic_url` |
| Finite operands whose addition overflows | Accepts operand types | `non_finite_number` |
| Tighter per-render source/input/output ceilings | Does not encode execution budgets | `resource_limit` |

Schema coherence is structural, not a promise that every schema-valid object
will render successfully. Expression rules, dynamic URL policy, calculation
results and execution budgets are not encoded in this schema; the engine
still checks them. Missing/null collection access must be resolved before
member access, and invalid access is rejected during compilation even with
an outer fallback.

The cases also check empty/missing/null map entries, out-of-range versus
invalid indices, text/attribute escaping without recursive interpolation,
URL-context source spans, and recovery on the same compiled plan. Exact
UTF-8 logical input, escaped HTML output and source-byte limits are checked
at the boundary and one byte below. CI runs these tests from the packaged
crate too. This is directed coverage, not fuzzing, full H2 conformance,
HTML sanitization or production/mobile certification.
The separate [bounded fuzzing smoke](fuzzing.md) adds coverage-guided mutation
and a reproducible corpus; it does not turn these tests into exhaustive proof.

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
Dynamic href is allowed on `a`/`area`, and on `link` only with a static
reviewed `rel`; dynamic src only on `img`/`source`/`audio`/`video`/`track`.
Stylesheet/icon/preload/manifest links must resolve same-origin (relative).
`base`, `embed`, `object` and other elements reject dynamic URLs.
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
Compiler working memory (expanded source, DOM arena, attributes) is bounded by
a ceiling derived from `source_bytes` (256 bytes per source byte plus 64 KiB)
and reported as `source_bytes`; it never consumes `input_bytes`, which only
bounds render data, bindings and helper values. Dense markup costs roughly
5-6 work units per source byte, so `work` remains the practical compile bound.
`data.a.b[0]` chains are resolved by reference: only the selected value is
copied and charged, not the whole data root. Value depth is measured from the
value's own root, independently of the expression or markup that reaches it.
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
No provider, autonomous repair loop or publication pipeline is implemented.
The [WASM MVP](wasm.md) has a fixed-schema sandbox preview, not a general
authoring preview service or native mobile app.
[Composition](composition.md), [site commands](sites.md) and
[HTTP adapters](http-adapters.md) are implemented on the unmerged H3/H4 branch.
Longer fuzzing campaigns, independent security review, real-mobile acceptance
and broader language/HTML conformance remain open. These historical vectors are not a complete
H2 or production-readiness claim.
