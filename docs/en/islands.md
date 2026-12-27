# ADR: interactive islands hydrated with WASM

[Guide](index.md) | [Español](../es/islands.md)

**Status:** design, proposed for owner review
([#166](https://github.com/lnavarrocarter/fox-framework/issues/166), milestone H14).
The owner chose the model on 2026-12-27: islands hydrated with the Fox engine
compiled to WebAssembly. This page proposes how; **nothing here is
implemented**. Syntax, codes and numbers below are proposals until the owner
accepts them, and implementation starts after
[#147](https://github.com/lnavarrocarter/fox-framework/issues/147).

## Context

Fox renders complete HTML on the server ([HTTP adapters](http-adapters.md)) or
at build time ([sites](sites.md)), from typed `.fox` modules
([composition](composition.md)). Pages have no client-side behaviour: the
engine rejects `<script>`, dynamic `on*` attributes and other executable
contexts ([engine](engine.md)), and the [vision](vision.md) did not promise
hydration. The [WASM proof](wasm.md) already runs the same engine in a
browser Worker and checks byte parity with the native render.

Fox exists so that people and models read and verify code the same way. So
interactivity has to be declared in the template, typed, bounded and visible
to `fox check`, `fox inspect` and `fox mcp`, with one obvious way to write it.

## Options

| Option | How it works | Fit |
| --- | --- | --- |
| **A. Islands hydrated with WASM** | The page stays server HTML; regions marked as islands are rendered again by the Fox engine in WASM and updated after typed actions. | Chosen. One language and one engine on both sides; state, events and actions are declarations that tools can check. |
| B. Full-page hydration | The whole document is owned by a client runtime. | Rejected: ships every page's plan and data, makes static content depend on JavaScript, and widens the surface for no gain on mostly static pages. |
| C. Server fragments (htmx-style) | Attributes trigger requests whose HTML replaces parts of the page. | Rejected as the base model: every interaction is a network round trip, needs per-fragment routes, CSRF and error handling, and does not work for static sites. A later network stage may still return typed data to an island. |
| D. Shipping JavaScript components | Authors write JS (or a framework) next to the templates. | Rejected: free-form JavaScript is what Fox keeps out; it cannot be type-checked against `.fox` records or described by `fox inspect`. |

## Decision

1. An island is a **module** whose header says `Island::flow;` or
   `Island::phrasing;`. A page places it with `<fox:island>`; nothing else
   hydrates.
2. Island state is a closed set of typed `State::` fields. Events are a closed
   set of `fox:on-*` attributes and `fox:bind`. They run named `Action::`
   declarations made of four pure operations, evaluated by the engine,
   followed by a re-render of that island only.
3. The server serializes only the island's declared external Inputs (its
   props), in a versioned JSON block. State is recomputed from them.
4. Island plans are **precompiled** at build or startup. The browser gets one
   loader, one `.wasm` runtime without the compiler, and one plans file.
5. Hydration renders the island in WASM and requires the result to equal the
   server DOM. A mismatch leaves the server HTML in place, inert, with a
   stable code. Updates use a positional morph of the island subtree.
6. Network, timers, cross-island communication, helpers and dynamic URLs
   inside islands are later stages. Raw DOM access is never offered.

## 1. Island syntax

An island module uses the existing header rules. `Island::` replaces
`Fragment::` (a module has one or the other) and gives the category of its
single root element.

```text
Island::flow;
Input::label: string;
Input::start: number = 0;
State::count: number = () => inputs.start;
Action::increment = set(state.count, state.count + 1);
Action::reset = set(state.count, inputs.start);
<div class="counter">
  <p>$label: $count</p>
  <button type="button" fox:on-click="increment">Add one</button>
  <button type="button" fox:on-click="reset">Reset</button>
</div>
```

- **Inputs** keep their meaning. External Inputs are the island's props and
  its only serialized data. Computed Inputs are recalculated on every island
  render and may read `inputs` and `state`.
- **State** fields use the `Input::` declaration form with the approved type
  palette, records included. The initializer is a literal or an arrow that
  reads only `inputs`. `?` is not allowed: state is always present. State
  and Input names share one namespace, so `$count` interpolates a state field.
- The state fields form the island's closed state record. `contract()` exports
  it as a JSON Schema next to the props schema.
- The markup has exactly one root element, outside any control.

A page or layout places islands. `name` is a `Use` alias of an island module,
`props` follows the `fox:component` rules and `load` is required:

```text
Use::shell = "layout.fox";
Use::counter = "islands/counter.fox";
Use::todos = "islands/todos.fox";
Input::title: string = () => data.title;
<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <h1>$title</h1>
    <fox:island name="counter" props='{"label": "Clicks", "start": 0}' load="visible"></fox:island>
    <fox:island name="todos" props='{"title": "Shopping", "items": data.items}' load="interaction"></fox:island>
  </fox:fill>
</fox:component>
```

The document layout says where the loader goes, once, as a direct child of
`body`. It emits nothing when the page renders no island:

```text
Input::title: string;
Slot::body: flow;
<!DOCTYPE html>
<html lang="en">
  <head><meta charset="utf-8"><title>$title</title></head>
  <body>
    <main><fox:slot name="body"></fox:slot></main>
    <fox:islands></fox:islands>
  </body>
</html>
```

**Nesting rules**, all checked at compile time, skipped branches included:

- `fox:island` may appear in any non-island module, inside fills, `fox:if`
  and `fox:each` (one instance per iteration). `fox:component` cannot call an
  island module, and `fox:island` cannot call anything else.
- Islands do not nest: an island module, and every fragment it uses, cannot
  contain `fox:island`.
- An island may call ordinary fragments with `fox:component`. They are
  compiled into its plan, receive values through props, and cannot hold
  event attributes: every binding of an island is in its own file.
- Island modules declare no `Slot::` and `fox:island` takes no fills. A fill
  belongs to the caller's scope, which the client does not have.
- Island modules cannot read `data`, call helpers (native Rust helpers do not
  exist in the browser) or interpolate dynamic `href`/`src` (URL validation
  would add the `url` crate to the runtime; see measurements).
- The existing category and `nested_interactive_content` checks treat an
  island like a component.
- Bundles with island directives report `fox-composition-0.2`; bundles
  without them behave exactly as `fox-composition-0.1`.

## 2. Events

The set is closed. Each binding is an attribute on an ordinary element of the
island module:

| Attribute | Allowed on | Behaviour |
| --- | --- | --- |
| `fox:on-click` | `button type="button"` | Runs the action |
| `fox:on-submit` | `form` | Prevents the native submit, runs the action |
| `fox:on-input` | `input` (text-like types), `textarea` | Runs the action after any `fox:bind` update |
| `fox:on-change` | `input`, `select`, `textarea` | Runs the action after any `fox:bind` update |
| `fox:bind` | `input` of type text, search, email, url or tel, `textarea`, `select` (a `string` field); `input type="checkbox"` (a `boolean` field) | Writes the control's value to the field, then re-renders |

The value is an action name, optionally with arguments:
`fox:on-click="remove(locals.i)"`. Arguments are ordinary expressions,
checked against the action's parameter types and evaluated at render time. A
bound control gets its `value` (or `checked`) from the field; writing that
attribute as well is an error. Keyboard, pointer, focus and other events are
not in the first set.

**Passing the HTML rejections.** `fox:` attributes are compiler directives,
not output. The compiler parses their value with the expression parser
(`$` and free text are errors) and removes them. In their place the element
gets one engine-generated `data-fox-h="<n>"` attribute, a handler number in
render order. So the output never contains an `on*` attribute or author
text in an event context. The existing rejections are unchanged and two
are added: a static `on*` attribute inside an island is an error (it would
bypass the model and break the CSP below), and author-written `data-fox-*`
attributes are reserved everywhere, so markup cannot forge an island root.

## 3. Actions

An action is a named, typed declaration in the island header. It is a
comma-separated list of steps with four operations:

| Operation | Requires | Effect |
| --- | --- | --- |
| `set(state.f, value)` | `value` has the type of `f` | Replace the field |
| `toggle(state.f)` | `f: boolean` | Negate it |
| `append(state.f, value)` | `f: T[]`, `value: T` | Add at the end |
| `remove(state.f, index)` | `f: T[]`, `index: number` | Remove one element; a non-integer or out-of-range index fails the action |

Incrementing is `set(state.count, state.count + 1)`: the existing `+` already
does it, so there is no second way. Parameters are declared like Inputs
without defaults and read through `params`:

```text
Island::flow;
Use::item = "components/item.fox";
Input::title: string;
Input::items: string[];
State::todos: string[] = () => inputs.items;
State::draft: string = "";
Action::add = append(state.todos, state.draft), set(state.draft, "");
Action::remove(index: number) = remove(state.todos, params.index);
<section class="todos">
  <h2>$title</h2>
  <form fox:on-submit="add">
    <label>New item <input type="text" fox:bind="state.draft"></label>
    <button type="submit">Add</button>
  </form>
  <div class="items">
    <fox:each items="state.todos" as="todo" index="i">
      <p>
        <fox:component name="item" props='{"text": locals.todo}'></fox:component>
        <button type="button" fox:on-click="remove(locals.i)">Remove</button>
      </p>
    </fox:each>
  </div>
</section>
```

```text
Fragment::phrasing;
Input::text: string;
<span>$text</span>
```

`index="i"` is a proposed addition to `fox:each`: a non-shadowing `number`
local with the zero-based position.

**Semantics.** Every value in an action is evaluated against the state
*before* the action (a snapshot), then all writes apply at once, then the
island re-renders once. Two steps writing the same field, or an action
writing a field that its element also binds, is a compile-time error. Targets
are top-level state fields. The new state must satisfy the declared types and
the island's size limit. On failure (overflow, bad index, limit) the state is
unchanged and the runtime reports the code. Actions cannot read the DOM, the
event object, the clock, randomness or the network.

**Deferred**, each to its own stage and design addendum: nested targets
(`state.todos[i].done`), conditional steps (they need comparison operators
the expression grammar does not have), network calls to typed `JsonApi`
endpoints, timers, communication between islands, and pure helpers in WASM.
Raw DOM access and user JavaScript are not planned.

## 4. Server-to-client data

The server renders each instance as a normal component, adds two attributes
to its root and writes one data block right after it:

```html
<div class="counter" data-fox-island="0" data-fox-load="visible">
  <p>Clicks: 0</p>
  <button type="button" data-fox-h="0">Add one</button>
  <button type="button" data-fox-h="1">Reset</button>
</div>
<script type="application/json" data-fox-island-state="0">{"format":"fox-island-state-1","module":"islands/counter.fox","plan":"5f0c2e91a7d4b3e8","inputs":{"label":"Clicks","start":0}}</script>
```

- `format` is the versioned contract (`fox-island-state-1`). A JSON Schema for
  it goes in `docs/contracts/` with the implementation.
- `plan` is the first 16 hex digits of the SHA-256 of the island's canonical
  plan, computed by the host. The runtime compares it and never hashes.
- `inputs` holds the resolved **external** Inputs and nothing else. Computed
  Inputs and state are recalculated on the client from them.
- Instance numbers follow render order; the output is deterministic.
- The serializer escapes `<`, `>`, `&`, U+2028 and U+2029 as `\u` escapes, so
  the block cannot close its element. It is the only `<script>` Fox emits,
  and it is inert data: author templates still cannot write `<script>`.

**Limits** (proposed, enforced at render as `resource_limit` codes): 64 KiB
per block, 64 islands and 256 KiB of blocks per page. At run time the same
64 KiB bounds the island's props plus state, so appends cannot grow without
limit.

**Never serialized:** anything that is not an external Input of the island.
Islands cannot read `data`, so request data, sessions, configuration or
other users' records reach the page only if the call site passes them
explicitly in `props`, where a reviewer sees them and `fox islands` lists
them. Props are public, like the HTML around them: never pass secrets,
tokens or session identifiers.

## 5. Hydration and DOM updates

On its trigger, the loader:

1. loads the runtime and the plans file once per page;
2. reads the block, checks `format`, checks that `plan` matches the loaded
   plan, and validates `inputs` against the props schema;
3. computes the initial state and renders the island to an HTML string in
   WASM;
4. parses that string into a `<template>` and compares its root with the live
   root using `Node.isEqualNode` (deep: names, attributes, children, text);
5. if equal, attaches one delegated listener per event type the island uses
   and sets `data-fox-state="ready"` on the root.

**Mismatch.** Any failed check leaves the server HTML untouched and inert. The
root gets `data-fox-state="mismatch"` (or `"failed"` when the runtime could
not load) and the console receives one error with a stable code, the module,
the instance and the path of the first differing node. The runtime never
renders over a different DOM, so there is no silent drift. Typical causes are
a stale cached page after a deploy (caught by `plan`) and extensions that edit
the DOM (caught by the comparison).

**Updates.** On an event, the loader finds the nearest `data-fox-h` inside the
root and passes the instance, the handler number, the event type and, for a
bound control, its value (string or boolean) to the runtime. The runtime
applies the action and returns the island's new HTML. The loader applies it
with a **positional morph**: same node type and tag, patch attributes and
recurse; otherwise replace the node. Text changes in place, and form
`value`/`checked` properties are set only when they differ. Only the loader's
`data-fox-state` attribute is left alone.

Why this strategy:

- Replacing the subtree is the smallest code, but `fox:bind` re-renders on
  every keystroke. A replace would drop focus, caret and IME composition each
  time, so the first useful island would not work.
- A keyed virtual DOM in WASM would need DOM bindings (`web-sys`), one FFI
  call per node, and more code in the size-critical binary.
- The morph runs in the fixed loader, estimated under 1.5 KB gzip, and WASM
  stays a pure function from (plan, props, state, event) to HTML, the same
  function as the server. Positional matching may move transient DOM state
  (an open `details`) when a list changes. A later stage adds `key` to
  `fox:each` for keyed matching.

## 6. Runtime delivery

Three files under an **explicit base path** chosen by the host (Fox adds no
implicit prefix):

| File | Contents | Changes |
| --- | --- | --- |
| `islands.js` | The reviewed loader plus the `wasm-bindgen` glue, produced with the version pinned in `Cargo.lock` | Per Fox version |
| `islands.wasm` | Evaluator, renderer, plan validator and action interpreter; no compiler, no HTML parser | Per Fox version |
| `islands-plans.json` | `fox-island-plan-1`: the precompiled plans of every island module of the site or app, and the fragments they use | Per build |

`<fox:islands>` emits
`<script type="module" src="<base>islands.js?plans=<hash>"></script>`. The
loader finds the other two files relative to `import.meta.url`, so no inline
script is needed. `fox site build` and `preview` publish them as declared
assets from a new `islands` block in `fox.site.json`, and an `App` serves them
through the existing explicit static manifest. Both need `.wasm` served as
`application/wasm`; the site MIME table has no entry for it today.

**Plans are precompiled.** Compiling in the browser would ship the compiler
and `html5ever`: the tokenizer alone measured about 100 KB brotli. Every page
load would also compile again, and the client could not prove it uses the
same plan as the server. Precompiling costs a versioned plan format with a
JSON Schema and a bounded validator in the runtime (512 KiB at most per plans
file). It is the same trade as the existing split between compiling once and
rendering many times.

**Lazy loading.** `load` is required and has three values:

- `visible`: an `IntersectionObserver` sees the root;
- `idle`: `requestIdleCallback`, or a 2-second timeout where it does not exist;
- `interaction`: the first `pointerover`, `focusin` or `touchstart` on the
  root.

Nothing loads before the first trigger. An event that happens before
hydration finishes behaves as without JavaScript: it is not replayed.

**Size budget** (proposed, gated in CI from stage I3): `islands.wasm` at most
**120 KB gzip -9** and 400 KB uncompressed, and `islands.js` at most **8 KB
gzip -9**. Fox's static serving does not compress, so the uncompressed number
is also a real transfer size. This is an estimate, not a measurement. The
measured demo is 359 KB gzip at its smallest. The HTML parser and URL
validation, which the islands runtime leaves out together with the compiler,
measured up to 123 KB and 78 KB gzip on their own (measurements below). Stage I2 measures the real runtime, and the owner
confirms or lowers the budget before I3.

## 7. Security

**CSP.** The recommended policy for pages with islands is:

```text
default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; object-src 'none'; base-uri 'none'; require-trusted-types-for 'script'; trusted-types fox
```

There is no `unsafe-inline` and no `unsafe-eval`. `wasm-unsafe-eval` **is
required**. Measured in Chromium 159: with `script-src 'self'` alone,
`WebAssembly.compile` and `compileStreaming` fail with `CompileError` and a
`script-src` violation for `wasm-eval`. Adding `'wasm-unsafe-eval'` makes
both succeed. The generated glue contains no `eval` or `new Function`. Fox
does not set a CSP header today; the guide documents the policy and the
examples set it.

**No untrusted `innerHTML`.** The only HTML string the loader parses is the
runtime's output: the engine's escaped render of a checked plan. It goes into
a `<template>` through a Trusted Types policy named `fox`, where the browser
supports it. Measured: under `require-trusted-types-for 'script'` a plain
string assignment throws `TypeError`, while the policy works.

**Same rejections.** Islands use the same compiler and encoder. Text and
attribute escaping and the dynamic-attribute allowlist apply in WASM exactly
as on the server, plus the island rules in sections 1 and 2.

**Threat model for client state.** The user controls their browser and can
edit the data block, the WASM memory or the calls into it. So island state is
user input, never authority:

- In stages I1–I5 islands send nothing anywhere, so tampering changes only
  the tamperer's own view.
- The runtime validates props at hydration and every state change against
  the declared types and limits. This catches stale or corrupted pages; it
  does not make the client trusted.
- Injected values still pass through the encoder, so a server bug that puts
  user text in props cannot become markup.
- The loader reads only `data-fox-*` attributes, which author markup cannot
  write, and no global or named DOM properties, so dynamic `id` values cannot
  clobber it.
- When a network stage exists, the server must validate anything an island
  sends as untrusted request data (typed validation, 422), with CSRF
  protection, as for any form.

## 8. Without JavaScript

The page must stay correct as plain server HTML:

- The server renders every island in its initial state, and the
  `verify_website.py` no-JavaScript check applies unchanged.
- `fox:on-click` requires `type="button"`, so a button does nothing without
  JavaScript instead of submitting an outer form.
- A form with `fox:on-submit` still submits natively without JavaScript. Give
  it a static `action` and `method` when the server must handle that case.
- Content behind `fox:if` is absent until the state changes. Prefer native
  `details` for disclosure that must work everywhere.
- A blocked loader, a missing WASM feature or a CSP failure leaves the same
  page as no JavaScript.

## 9. Tooling

**Diagnostics.** Proposed kinds. Numbers are assigned in table order when
each code lands (after `FOX-T0098`, `FOX-K0023` and `FOX-C0037` today), with
catalogue entries and tests as usual:

| Kind | Area | Meaning |
| --- | --- | --- |
| `invalid_island_header` | T | `Island::` malformed, duplicated or combined with `Fragment::`/`Slot::` |
| `invalid_state_declaration` | T | Bad `State::` syntax, `?`, or an initializer that reads more than `inputs` |
| `state_name_conflict` | T | A state field shares a name with another field or an Input |
| `invalid_action` | T | Bad `Action::` syntax, unknown operation or parameter |
| `unknown_action` | T | An event names an action the island does not declare |
| `action_target_not_state` | T | An operation targets something other than a top-level state field |
| `action_operation_type` | T | `toggle` on a non-boolean, `append`/`remove` on a non-array, wrong value or index type |
| `action_conflicting_writes` | T | Two writes to one field in one action, including a bound field |
| `action_argument_mismatch` | T | Wrong number or types of arguments at an event |
| `unsupported_island_event` | T | A `fox:` attribute outside the closed set, or on an element it does not allow |
| `island_button_type` | T | `fox:on-click` on a button without `type="button"` |
| `invalid_bind_target` | T | `fox:bind` on a wrong element, a non-state path or a wrong field type, or with its own `value`/`checked` |
| `island_directive_outside_island` | T | `fox:on-*` or `fox:bind` in a module that is not an island |
| `static_event_handler_in_island` | T | A static `on*` attribute inside an island |
| `reserved_fox_attribute` | T | Author markup writes a `data-fox-*` attribute |
| `island_data_reference` | T | An island module, or a fragment it uses, reads `data` |
| `island_helper_call` | T | An island calls a helper |
| `island_dynamic_url` | T | An island interpolates `href` or `src` |
| `island_invocation` | T | `fox:component` on an island, `fox:island` on a non-island, fills, or a missing or invalid `load` |
| `nested_island` | T | An island reachable from inside another island |
| `island_slot` | T | An island module declares a slot |
| `island_root` | T | The island markup is not exactly one element |
| `island_runtime_missing` | T | A page can render islands, but its document has no `<fox:islands>`, or has it twice or outside `body` |
| `resource_limit.island_state_bytes`, `resource_limit.islands`, `resource_limit.island_plans` | T | Block, per-page or plans-file limit exceeded |
| `island_plan_mismatch` | T, runtime | The block's `plan` is not the loaded plan |
| `island_state_invalid` | T, runtime | The block is malformed or its props fail their schema |
| `island_hydration_mismatch` | T, runtime | The WASM render differs from the server DOM |
| `island_runtime_failed` | T, runtime | The runtime or plans could not load or validate |
| `island_action_failed` | T, runtime | An action failed; the state is unchanged |
| `invalid_islands_config` | K | The `islands` block of `fox.site.json` is invalid |
| `islands_without_config` | K | Pages render islands but the manifest has no `islands` block |
| `invalid islands base path` | C | The host's island base path is not an absolute, normalized URL path |

Runtime codes appear in the console with the same code and hint, and in the
browser tests. Collisions between the island files and pages or assets use
the existing route-collision code.

**`fox inspect`.** An additive, optional `islands` field in
`app-description-v1`, allowed within `format_version` 1. It is `null` when
the app serves no islands. It lists the base path, the plans hash and, per
island module: its id, category, plan hash, props schema (what is
serialized), state schema, actions (name, parameters, fields written) and
event bindings (element, event, action). It holds structure only, never
values.

**`fox check` and `fox mcp`.** `fox_check` reports the new codes unchanged. A
new read-only command, `fox islands [path] --json`, and a matching MCP tool,
`fox_islands` (read-only, idempotent, closed world, confined to the root),
compile the island modules of a `fox.site.json` or a `.fox` file without
building or running anything, and return the same per-module contract as
`fox inspect`. An agent then learns what an island serializes, which state
it owns and which events change what, before reading its markup.

**Scaffolds.** `fox site new` stays JavaScript-free by default.
`fox site new <dir> --with-island` adds `islands/counter.fox`, `<fox:islands>`
in the layout, the `islands` manifest block and the CSP, and the generated
`AGENTS.md` gains the island rules. `fox new` gets islands when the HTTP
renderer serves them (stage I4), and the #147 generators may add
`fox gen island` later.

## 10. Testing

- **Engine unit tests** (native): one test per new code through the public API
  (the catalogue requires it); action typing and snapshot semantics;
  deterministic instance and handler numbers; data-block escaping
  (`</script>`, `<!--`, U+2028); plan JSON round trip and validation of
  malformed plans.
- **Parity** (native and WASM): for every fixture island and action sequence,
  the runtime's HTML equals the server render with the same state, as the
  composition parity proof does today.
- **Headless browser**: a `scripts/test_islands.mjs` on the existing Chromium
  helper (`scripts/wasm_browser.mjs`), served with the CSP above. It checks
  hydration, every event and operation, focus and caret kept while typing in
  a bound input, each load mode, a tampered DOM giving
  `island_hydration_mismatch`, a stale block giving `island_plan_mismatch`,
  and zero `securitypolicyviolation` events. Once the website has an island,
  `verify_website.py --browser` keeps its no-JavaScript comparison and adds a
  JavaScript-enabled pass that waits for `data-fox-state="ready"`.
- **Size**: `scripts/islands.py size` builds the runtime with a size profile
  (`opt-level = "z"`, LTO, one codegen unit, `panic = "abort"`) and fails CI
  above the budget, printing raw and gzip sizes.

## 11. Implementation plan

Each stage is one PR, after #147 and owner approval of this ADR:

1. **I1: grammar, checks and server output** (native only). `Island::`,
   `State::`, `Action::`, `fox:island`, `fox:on-*`, `fox:bind`,
   `fox:each index`, `<fox:islands>`; server render with `data-fox-*`
   attributes and data blocks; `contract()` with props and state schemas.
   Exit: every compile-time and render code has a catalogue entry and a test;
   existing fixtures and outputs are unchanged.
2. **I2: plan format and native runtime.** A `fox-island-plan-1` JSON Schema
   in `docs/contracts/`, a runtime crate that hydrates and dispatches natively,
   and a first measurement of its WASM size. Exit: native parity for every
   fixture and action sequence; malformed plans rejected; the measured size is
   reported to the owner.
3. **I3: WASM, loader and browser proof.** `islands.js`, `islands.wasm`, the
   positional morph, the three load modes and `scripts/test_islands.mjs`
   under the strict CSP; the size gate in CI. Exit: the browser test passes
   with zero CSP violations and the sizes are within budget.
4. **I4: delivery and inspection.** The `islands` block in `fox.site.json`,
   publication and preview, `application/wasm`, serving from an `App`, the
   `islands` field in the app description and its schema, `fox islands` and
   `fox_islands`. Exit: end-to-end site build and preview tests; the golden
   description validates against the schema.
5. **I5: scaffold, website and guide.** `fox site new --with-island`, the
   scaffold `AGENTS.md`, an island on the Fox website checked by
   `verify_website.py --browser`, and this ADR turned into an experimental
   guide. Exit: website verification passes with the island, and `llms.json`
   lists the guide as experimental.

Later, each with its own design addendum: keyed lists and nested targets;
conditional steps; network actions to typed endpoints; timers;
cross-island communication; pure helpers and dynamic URLs in WASM.

## Measurements

Measured on 2026-12-27 on Linux, Rust 1.100.1, `wasm-bindgen` 0.2.130,
Chromium 159. These are single local runs, not transfer or device benchmarks.

| What | Uncompressed | gzip -9 | brotli -q 11 |
| --- | --- | --- | --- |
| `fox-wasm-demo` (`python3 scripts/wasm.py build`, repository release profile) | 1,641,361 B | 476,908 B | 370,403 B |
| Same, `opt-level = "z"`, fat LTO, 1 codegen unit, `panic = "abort"`, stripped | 1,073,502 B | 359,089 B | 292,648 B |
| `html5ever` 0.40 tokenizer alone, same size profile | 372,806 B | 122,778 B | 100,365 B |
| `url` 2.5 parse and join alone, same size profile | 210,160 B | 78,037 B | 65,440 B |
| `serde_json` value round trip alone, same size profile | 44,695 B | 20,040 B | 17,868 B |
| `wasm-bindgen` glue of the demo | 13,331 B | 3,182 B | |

`wasm-opt` was not available, so its effect is not measured. Each standalone
build includes its own copy of the standard library, so the component rows
are upper bounds of their share. The demo was 1,371,373 bytes when
[wasm.md](wasm.md) recorded it; the engine has grown since.

## Consequences

- Interactivity is limited to what the four operations and the closed event
  set express. That is the point: every behaviour is visible in the header
  and listed by tools. Anything else waits for a reviewed stage.
- Pages with islands need `wasm-unsafe-eval` in their CSP and a browser with
  WebAssembly. Without them they degrade to server HTML.
- Fox owns a small amount of hand-written JavaScript (the loader). It is
  fixed per Fox version and reviewed with the engine, not authored by
  applications.

## Open questions for the owner

1. Is the budget right: 120 KB gzip and 400 KB uncompressed for
   `islands.wasm`, 8 KB gzip for `islands.js`?
2. Should prebuilt runtime files be embedded in the `fox` binary, so that
   `fox site build` needs no WASM toolchain? If so, are they committed or
   built in release CI?
3. Events before hydration are not replayed. Should the first click be
   replayed instead?
4. Should runtime codes stay in `FOX-T` or get their own area (`FOX-R`)?
5. Is `fox islands` a separate command, or part of a future `fox site inspect`?
6. Should Fox offer an opt-in CSP header, and should `fox check` warn about
   static `on*` attributes or `javascript:` URLs on pages that use islands?
7. Conditional steps need `==`/`!=` or a guard operation. Add them in the
   expression grammar, or wait?
8. `input type="number"`: bind to `number | null`, or leave it out?
9. Fox's static serving does not compress. Should it serve precompressed
   `.br`/`.gz` files from the manifest?
10. Should `fox:each index` be available outside islands too?
