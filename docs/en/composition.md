# Shared-engine composition

[Guide](index.md) | [Español](../es/composition.md)

`Engine::compile_bundle` compiles an explicit, immutable registry of reviewed
UTF-8 sources. The language identifier is **`fox-composition-0.1`**, separate
from single-source `fox-0.1`, exported as `COMPOSITION_LANGUAGE`.
Existing `Engine::compile` behavior is unchanged.
The native engine and the experimental fixed-schema WASM demo use the same
compiler, expression evaluator, HTML backend and resource accounting.

## Modules and headers

Registry keys are lowercase ASCII relative module IDs. Empty, dot and parent
segments, absolute names, backslashes and escapes are forbidden. They are not
filesystem paths: the engine never discovers or loads files.
`Use` aliases literal IDs; imports are resolved at compilation, including unused
aliases. Unknown IDs, cycles and registries larger than 128 modules fail.
The source ceiling counts each unique reachable source once.

Headers precede markup. `Use`, `Fragment`, `Slot` and existing `Input`
declarations may be interspersed. This entry delegates its entire document to
a layout, while its fill retains the entry's Inputs and lexical locals:

```text
Use::shell = "layout.fox";
Input::title: string = () => data.title;
Use::item = "item.fox";
<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <h1>$title</h1>
    <fox:each items="data.features" as="feature">
      <fox:component name="item" props='{"text": locals.feature}'></fox:component>
    </fox:each>
  </fox:fill>
</fox:component>
```

```text
Input::title: string;
Slot::body: flow;
Slot::aside?: phrasing;
<!DOCTYPE html>
<html>
  <head><title>$title</title></head>
  <body>
    <main><fox:slot name="body"></fox:slot></main>
    <p><fox:slot name="aside"></fox:slot></p>
  </body>
</html>
```

```text
Fragment::phrasing;
Input::text: string;
<span>$text</span>
```

Register a closed root record with `title: string` and `features: string[]` for
this example. Other named prop types use the same registered records as Inputs.
`Type::parse` exposes the existing bounded type grammar for host adapters;
`Engine::validate_data` measures and validates the registered root directly,
without rendering or invoking helpers.
`Engine::data_schema` exports that same root and its definitions as a standalone
draft 2020-12 JSON Schema, without compiling a placeholder template.

## Props, slots and lexical controls

`props` must be an object expression in the existing Fox grammar. Only external
Inputs can be supplied; unknown/computed keys, wrong types and missing required
Inputs fail statically. Literal defaults, optional/Missing values, explicit null
and computed Input ordering retain their existing meaning. Every invocation
resolves its own Inputs once. Parent Inputs are never implicitly inherited;
`data` remains the explicit immutable root shared by all modules.

Required slots need a matching named fill; optional slots emit nothing when
absent. An explicit empty fill is valid and distinct from absence. Duplicate or
unknown fills and content outside fills fail. Multiple insertion sites for one
slot fail statically, including sites in skipped branches. If a single insertion
site runs repeatedly in a loop, its second execution fails for that component
instance. Slots are compiler-owned lexical nodes, never JSON strings or helper
HTML. Fills see their caller's Inputs/locals, not the callee's.

`fox:each` accepts only ordered arrays; optional/nullable arrays require an
explicit coalesce. It binds a non-shadowing `locals` alias and emits nothing
for an empty array. `$name` continues to mean an Input, not a local.
`fox:if` requires a boolean expression. False branches invoke no components or
helpers, but all their references, types and import cycles are checked.
There is no else, raw-HTML value, recursion, dynamic import or second expression
language.

Fragments declare `flow` or `phrasing`; their categories and insertion contexts
are checked. Transparent elements (a, del, ins, map, audio, video) take their
parent's content model, so `<a><div>…</div></a>` is flow content and cannot be
inserted into `<p>`. Composition also never nests `a`/`button` inside
`a`/`button`, or `form` inside `form`, across component, slot, fill, if or each
boundaries (`nested_interactive_content`): the browser would restructure such
markup and its DOM would differ from the checked tree. A document layout can only be the entry's sole root component.
The result contains exactly one HTML document; fragment parsing never emits
synthetic html/head/body wrappers. New controls are restricted to ordinary
flow/phrasing content, never attributes, comments, RCDATA, tables, select,
executable or foreign content. Ordinary single-source HTML5 table normalization
is unchanged. Dynamic text, attributes and URLs retain the existing escaping
and whole-URL validation.
Bundles additionally allow escaped dynamic `lang` on html/a, `hreflang` on
a/link, and `content` on meta with a static `name="description"` and no
http-equiv/charset. This does not enable refresh metadata or change the
single-source attribute allowlist.

## Rendering and failures

`CompiledBundle::render` takes explicit data and entry bindings.
`render_with` accepts the existing `RenderOptions`: limits can only tighten
engine ceilings and cancellation is cooperative. All modules, fills, loop
iterations, expressions and output share **one** budget/token. Component calls,
HTML, loops and expressions contribute to depth. Failure returns no partial
HTML and does not poison subsequent renders. Trusted native helpers must still
cooperate; they are not a panic or forced-interruption sandbox.

`BundleDiagnostic` wraps the unchanged `Diagnostic` in `diagnostic`, with an
optional validated virtual ID in `module`. UTF-8 byte spans refer to original
module sources; failures never include submitted values or host paths.
`contract()` exports the entry schema, module categories and slot interfaces.

## Reproducible proof

```sh
cargo test --locked --no-default-features --lib --test template --test composition
cargo test --locked -p fox-wasm-demo
python3 scripts/wasm.py build
GITHUB_ACTIONS=true node scripts/test_wasm.mjs
```

The browser proof runs the same bundle fixtures as the native proof, comparing
complete HTML and diagnostics for scopes/slots, ordered/empty loops, skipped
branch types, unused cycles, limits, cancellation and recovery. The existing
single-document Worker demo remains intact. Chromium responsive emulation is
not a claim of real-device acceptance or a stable generic browser API.
