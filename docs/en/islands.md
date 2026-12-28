# ADR: interactive islands hydrated with WASM

[Guide](index.md) | [Español](../es/islands.md)

**Status:** accepted by the owner on 2026-12-27
([#166](https://github.com/lnavarrocarter/fox-framework/issues/166), milestone H14,
reviewed in [#167](https://github.com/lnavarrocarter/fox-framework/pull/167)),
with the answers recorded in [Owner decisions](#owner-decisions).
**Nothing here is implemented.** Stage I1 starts after
[#147](https://github.com/lnavarrocarter/fox-framework/issues/147); each stage
becomes its own issue. Diagnostic numbers are assigned when each code lands.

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
5. Hydration renders the island in WASM and requires the result to match the
   server DOM structurally. A mismatch leaves the server HTML in place, inert, with a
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
  reads only **external** Inputs. Computed Inputs may read `state`, so a state
  initializer that read one could form a cycle; that is an error. `?` is not
  allowed: state is always present. State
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
- A bundle that uses any new directive of this ADR (`Island::`, `State::`,
  `Action::`, `fox:island`, `fox:on-*`, `fox:bind`, `<fox:islands>` or
  `fox:each index`) reports `fox-composition-0.2`. Bundles that use no new
  directive behave exactly as `fox-composition-0.1`.

## 2. Events

The set is closed. Each binding is an attribute on an ordinary element of the
island module:

| Attribute | Allowed on | Behaviour |
| --- | --- | --- |
| `fox:on-click` | `button type="button"` | Runs the action |
| `fox:on-submit` | `form` | Prevents the native submit, runs the action |
| `fox:on-input` | `input` (text-like types), `textarea` | Runs the action after any `fox:bind` update |
| `fox:on-change` | `input`, `select`, `textarea` | Runs the action after any `fox:bind` update |
| `fox:bind` | `input` of type text, search, email, url or tel, `textarea`, `select` (a `string` field); `input type="checkbox"` (a `boolean` field); `input type="number"` (a `number \| null` field: an empty or invalid entry is `null`) | Writes the control's value to the field, then re-renders |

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
bypass the model and break the CSP below), and some author-written
`data-fox-*` attributes are reserved. Inside an island module, and the
fragments it uses, every `data-fox-*` attribute is reserved. In other modules
of a bundle that uses islands, every attribute the engine emits or the
loader reads is reserved: `data-fox-island`, `data-fox-load`,
`data-fox-island-state`, `data-fox-h`, `data-fox-state`, `data-fox-wasm` and
`data-fox-plans`. So markup cannot forge an island root or a runtime URL. Everywhere else,
author `data-fox-*` attributes stay allowed; an existing
`<div data-fox-theme="dark">` is unaffected, and bundles that use no new
directive behave exactly as `fox-composition-0.1`.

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

`index="i"` is a new attribute of `fox:each`, in every bundle and not only in
islands: a non-shadowing `number` local with the zero-based position. Like
any new directive, using it makes the bundle `fox-composition-0.2`.

**Semantics.** Every value in an action is evaluated against the state
*before* the action (a snapshot), then all writes apply at once, then the
island re-renders once. A **conflict** is two writes to the same field within
one action, and is a compile-time error. A binding is not an action write: an
action may write a field that a control binds, as `add` clears `state.draft`.
When one event both updates a binding and runs an action, the bound value is
applied first and the action's writes after it, in the same re-render. Targets
are top-level state fields. The new state must satisfy the declared types and
the island's size limit. On failure (overflow, bad index, limit) the state is
unchanged and the runtime reports the code. Actions cannot read the DOM, the
event object, the clock, randomness or the network.

**Deferred**, each to its own stage and design addendum: nested targets
(`state.todos[i].done`), conditional steps (they need comparison operators;
v1 has no conditional actions and no `==`/`!=`), network calls to typed `JsonApi`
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
<script type="application/json" data-fox-island-state="0">{"format":"fox-island-state-1","module":"islands/counter.fox","plan":"5f0c2e91a7d4b3e8","load":"visible","inputs":{"label":"Clicks","start":0}}</script>
```

- `format` is the versioned contract (`fox-island-state-1`). A JSON Schema for
  it goes in `docs/contracts/` with the implementation.
- `plan` is the first 16 hex digits of the SHA-256 of the island's canonical
  plan, computed by the host. The runtime compares it and never hashes.
- `inputs` holds the resolved **external** Inputs and nothing else. Computed
  Inputs and state are recalculated on the client from them.
- Instance numbers follow render order; the output is deterministic.
- **Engine root attributes** are a fixed, named set: `data-fox-island` (the
  instance number) and `data-fox-load` (copied from `load`, which the block
  also carries). One shared engine function writes them, on the server and in
  the runtime, so the runtime render of a root carries exactly the attributes
  the server wrote. The loader adds only `data-fox-state`.
- The serializer escapes `<`, `>`, `&`, U+2028 and U+2029 as `\u` escapes, so
  the block cannot close its element. It is inert data, and with the loader
  tag of `<fox:islands>` the only `<script>` Fox emits; author templates
  still cannot write `<script>`.

**Limits** (enforced at render as `resource_limit` codes): 64 KiB of props
per block, 64 islands and 256 KiB of blocks per page. State has its own limit
of 64 KiB. The server computes each island's initial state when it renders the
island (it renders it anyway) and fails there with
`resource_limit.island_state_bytes`, so every island the server renders can
also hydrate. At run time the same state limit bounds every state change: an
action that would exceed it fails with `island_action_failed`, so appends
cannot grow without limit.

**Never serialized:** anything that is not an external Input of the island.
Islands cannot read `data`, so request data, sessions, configuration or
other users' records reach the page only if the call site passes them
explicitly in `props`, where a reviewer sees them and `fox inspect` lists
them. Props are public, like the HTML around them: never pass secrets,
tokens or session identifiers.

## 5. Hydration and DOM updates

On its trigger, the loader:

1. loads the runtime and the plans file once per page;
2. reads the block, checks `format`, checks that `plan` matches the loaded
   plan, and validates `inputs` against the props schema;
3. computes the initial state and renders the island to an HTML string in
   WASM, with the same engine root attributes as the server;
4. parses that string into a `<template>` and runs the **structural
   comparison** below against the live root;
5. **reads live control values**: for every control with `fox:bind`, in
   document order, it reads the live `value`, `checked` or selected option
   property and applies it to the state as that binding would. With
   `load="interaction"` (or a slow load), text typed before hydration
   becomes state, and is never lost or reset. A value that does not fit the
   field follows the binding's rules (a number field gets `null`);
6. if the state changed in step 5, renders again and morphs the root, which
   leaves the typed values in place because properties are set only when
   they differ;
7. attaches one delegated listener per event type the island uses and sets
   `data-fox-state="ready"` on the root.

No `fox:on-*` action runs during these steps: only bindings read live
values, and other events before hydration are not replayed.

**Structural comparison.** The loader walks the render and the live root in
order and requires the same element names, the same text and comments, and,
on each element, every attribute the render emits with the same value.
Attributes the render does not emit are ignored, so extension attributes
such as Grammarly's `data-gramm*` do not block hydration. A fixed list of
user-mutable attributes is live state, not a mismatch: `open` on `details`
and `dialog`. Form values compare as their HTML attributes, which typing
does not change; live form state is step 5's job. An extra or missing node
is a mismatch.

**Mismatch.** Any failed check leaves the server HTML untouched and inert. The
root gets `data-fox-state="mismatch"` (or `"failed"` when the runtime could
not load) and the console receives one error with a stable code, the module,
the instance and the path of the first differing node. The runtime never
renders over a different DOM, so there is no silent drift. Typical causes are
a stale cached page after a deploy (caught by `plan`) and extensions that
insert nodes into the island (caught by the comparison).

**Updates.** On an event, the loader finds the nearest `data-fox-h` inside the
root and passes the instance, the handler number, the event type and, for a
bound control, its value (string or boolean) to the runtime. The runtime
applies the action and returns the island's new HTML. The loader keeps the
previous render and applies a **positional morph** of the difference between
the two renders to the live DOM: same node type and tag, patch the attributes
that changed between renders and recurse; otherwise replace the node. Text
changes in place, and form `value`/`checked` properties are set only when
they differ. Attributes the render never emitted (foreign ones), the
user-mutable list unless the render itself changes them, the engine root
attributes `data-fox-island` and `data-fox-load`, and the loader's
`data-fox-state` are never touched.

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
implicit prefix). Each name carries `<hash>`, the first 16 hex digits of the
SHA-256 of that file's bytes, so a name never points at other contents:

| File | Contents | Changes |
| --- | --- | --- |
| `islands.<hash>.js` | The reviewed loader plus the `wasm-bindgen` glue, produced with the version pinned in `Cargo.lock` | Per Fox version |
| `islands.<hash>.wasm` | Evaluator, renderer, plan validator and action interpreter; no compiler, no HTML parser | Per Fox version |
| `islands-plans.<hash>.json` | `fox-island-plan-1`: the precompiled plans of every island module of the site or app, and the fragments they use | Per build |

The loader and the runtime are built in release CI and embedded in the `fox`
binary; they are not committed. `fox site build` and an `App` copy them from
the binary, so neither needs a WASM toolchain. Every published file also gets
precompressed `.br` and `.gz` copies produced at build time, and Fox serves
the one the request's `Accept-Encoding` allows, with `Content-Encoding` and
`Vary: Accept-Encoding`. The recommended header for the three files is
`Cache-Control: public, max-age=31536000, immutable`; an `App` sends it.

`<fox:islands>` emits the exact URLs, so nothing is derived or guessed:

```html
<script type="module" src="/fox/islands.4be1c09d2f7a6e53.js" data-fox-wasm="/fox/islands.91c3e7a0b5d2f468.wasm" data-fox-plans="/fox/islands-plans.0d8f6a2c4e1b7395.json"></script>
```

The loader reads the two URLs only from its own `<script>` element: the
`type="module"` script whose resolved `src` equals the loader's
`import.meta.url`. (`document.currentScript` is `null` in module scripts.) It
never queries the document for `data-fox-plans`, so a forged attribute
elsewhere is ignored. The runtime exports its Fox version; if it is not
the loader's, hydration stops with `island_runtime_version_mismatch`. A page
cached from an earlier build keeps naming that build's files, so hosts should
keep them available as long as such pages may be served; otherwise the load
fails with `island_runtime_failed` and the page stays server HTML.
`fox site build` and `preview` publish the files as declared assets from a
new `islands` block in `fox.site.json`, and an `App` serves them through the
existing explicit static manifest. Both need `.wasm` served as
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

Nothing loads before the first trigger. In v1 an event that happens before
hydration finishes is not replayed: it behaves as without JavaScript. Values
typed into bound controls are the exception: hydration reads them (section 5).

**Size budget.** There is no fixed number yet. Stage I3 starts by measuring a
real runtime-only build (no compiler, no `html5ever`, no `url`); the budget is
then fixed from that measurement and enforced as a CI gate on the `.wasm` and
the loader, raw and compressed. *Estimate, not a measurement:* about
**160 KB gzip** for the runtime `.wasm`. It is the measured size-optimized demo
(359 KB gzip) minus the standalone `html5ever` tokenizer (123 KB) and `url`
(78 KB); those standalone builds are upper bounds, so the estimate is rough
(measurements below).

## 7. Security

**CSP.** The recommended policy for pages with islands is:

```text
default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; media-src 'self'; object-src 'none'; base-uri 'none'; require-trusted-types-for 'script'; trusted-types fox
```

There is no `unsafe-inline` and no `unsafe-eval`. `wasm-unsafe-eval` **is
required**. Measured in Chromium 159: with `script-src 'self'` alone,
`WebAssembly.compile` and `compileStreaming` fail with `CompileError` and a
`script-src` violation for `wasm-eval`. Adding `'wasm-unsafe-eval'` makes
both succeed. The generated glue contains no `eval` or `new Function`. Fox
does not set a CSP header today.

Every directive is explicit, because the engine accepts static author markup
that this policy blocks. `style-src 'self'` blocks static inline `style`
attributes: move those rules to a stylesheet. `img-src`, `style-src`,
`font-src`, `media-src` and `connect-src` allow only the page's own origin:
for a cross-origin asset, such as an image CDN, add that origin to the
matching directive.

Stage I4 adds an **opt-in CSP header helper**. It takes explicit allow-lists
of origins per directive (`img`, `style`, `font`, `media`, `connect`), starts
from the policy above, and refuses wildcards and `unsafe-*` keywords
(`invalid content security policy`). The application turns it on in its
code. A site turns it on in the `islands` block of `fox.site.json`, with the
same allow-lists, and `fox site preview` sends the header only when the site
opts in. For sites that opt in, `fox check` warns about static `style`
attributes and URLs to origins missing from the allow-lists. An app's
allow-lists live in its code, which `fox check` does not build, so for apps
`fox inspect` reports the helper's policy in the `islands` field instead.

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
- The loader reads only the engine's reserved `data-fox-*` attributes, which
  author markup in a bundle with islands cannot write. It takes the runtime
  and plans URLs only from its own `<script>` element, matched by
  `import.meta.url`, and reads no global or named DOM properties, so neither a
  forged attribute nor a dynamic `id` can redirect or clobber it.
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

**Diagnostics.** Accepted kinds. Numbers are assigned in table order when
each code lands (after `FOX-T0098`, `FOX-K0023` and `FOX-C0037` today, and
from `FOX-R0001` in the new area), with catalogue entries and tests as usual:

| Kind | Area | Meaning |
| --- | --- | --- |
| `invalid_island_header` | T | `Island::` malformed, duplicated or combined with `Fragment::`/`Slot::` |
| `invalid_state_declaration` | T | Bad `State::` syntax, `?`, or an initializer that reads anything but external Inputs (a computed Input included) |
| `state_name_conflict` | T | A state field shares a name with another field or an Input |
| `invalid_action` | T | Bad `Action::` syntax, unknown operation or parameter |
| `unknown_action` | T | An event names an action the island does not declare |
| `action_target_not_state` | T | An operation targets something other than a top-level state field |
| `action_operation_type` | T | `toggle` on a non-boolean, `append`/`remove` on a non-array, wrong value or index type |
| `action_conflicting_writes` | T | Two writes to the same field within one action (a binding is not an action write) |
| `action_argument_mismatch` | T | Wrong number or types of arguments at an event |
| `unsupported_island_event` | T | A `fox:` attribute outside the closed set, or on an element it does not allow |
| `island_button_type` | T | `fox:on-click` on a button without `type="button"` |
| `invalid_bind_target` | T | `fox:bind` on a wrong element, a non-state path or a wrong field type, or with its own `value`/`checked` |
| `island_directive_outside_island` | T | `fox:on-*` or `fox:bind` in a module that is not an island |
| `static_event_handler_in_island` | T | A static `on*` attribute inside an island |
| `reserved_fox_attribute` | T | An island module writes a `data-fox-*` attribute, or another module of a bundle with islands writes one of the engine's names |
| `island_data_reference` | T | An island module, or a fragment it uses, reads `data` |
| `island_helper_call` | T | An island calls a helper |
| `island_dynamic_url` | T | An island interpolates `href` or `src` |
| `island_invocation` | T | `fox:component` on an island, `fox:island` on a non-island, fills, or a missing or invalid `load` |
| `nested_island` | T | An island reachable from inside another island |
| `island_slot` | T | An island module declares a slot |
| `island_root` | T | The island markup is not exactly one element |
| `island_runtime_missing` | T | A page can render islands, but its document has no `<fox:islands>`, or has it twice or outside `body` |
| `resource_limit.island_props_bytes`, `resource_limit.island_state_bytes`, `resource_limit.islands`, `resource_limit.island_plans` | T | Props per block, initial state, per-page or plans-file limit exceeded at server render |
| `island_plan_mismatch` | R | The block's `plan` is not the loaded plan |
| `island_state_invalid` | R | The block is malformed or its props fail their schema |
| `island_hydration_mismatch` | R | The live DOM differs from the WASM render in names, text or emitted attributes |
| `island_runtime_version_mismatch` | R | The loader and the runtime come from different Fox versions |
| `island_runtime_failed` | R | The runtime or plans could not load or validate |
| `island_action_failed` | R | An action failed; the state is unchanged |
| `invalid_islands_config` | K | The `islands` block of `fox.site.json` is invalid |
| `islands_without_config` | K | Pages render islands but the manifest has no `islands` block |
| `inline_handler_with_islands` | T, warning | `fox check`: a page that renders islands also has a static `on*` attribute, which the CSP blocks |
| `javascript_url_with_islands` | T, warning | `fox check`: a page that renders islands also has a static `javascript:` URL, which the CSP blocks |
| `inline_style_with_csp` | T, warning | A page with islands, on a site that opts into the CSP helper, has a static `style` attribute, which `style-src 'self'` blocks |
| `cross_origin_url_with_csp` | T, warning | A page with islands, on a site that opts into the CSP helper, has a static URL to an origin missing from the matching allow-list |
| `invalid islands base path` | C | The host's island base path is not an absolute, normalized URL path |
| `invalid content security policy` | C | The opt-in CSP helper was given an invalid or unsafe directive |

`FOX-R` is a new area for errors raised in the browser by the loader and the
runtime. The catalogue (`src/diagnostics/catalogue.rs`), the
`diagnostic-codes.tsv` lock and the area table in [Diagnostics](diagnostics.md)
gain it when stages I2 and I3 land. Runtime codes appear in the console with
the same code and hint, and in the browser tests. Collisions between the island files and pages or assets use
the existing route-collision code.

**`fox inspect`.** For an app, an additive, optional `islands` field in
`app-description-v1`, allowed within `format_version` 1. It is `null` when
the app serves no islands. It lists the file URLs and, per island module:
its id, category, plan hash, props schema (what is serialized), state schema,
actions (name, parameters, fields written) and event bindings (element,
event, action). It holds structure only, never values.

A static site is not an app, so `fox inspect <path>/fox.site.json` prints a
separate **site description**: `kind` `"fox.site"`, `format_version` 1,
validated by its own `docs/contracts/site-description-v1.schema.json`. The
schema is written in stage I4; its required fields are `format_version`,
`kind`, `fox_version`, `pages` (each with `route` and `template`), `assets`
(each with `route`) and `islands` (the same shape as the app field, or
`null`). It compiles the site's modules without building or running Rust
code, and never includes page data.

**`fox check` and `fox mcp`.** `fox_check` reports the new codes unchanged,
warnings included. There is no separate islands command or tool: islands are
part of `fox inspect`, so there is one way. The MCP tool `fox_inspect`
returns either description and selects the schema by `kind`: `fox.app`
against `app-description-v1`, `fox.site` against `site-description-v1`; any
other kind is `invalid_description`. An agent then learns what an island
serializes, which state it owns and which events change what, before
reading its markup.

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
  a bound input, text typed before hydration kept as state, each load mode,
  foreign attributes and an opened `details` before hydration still giving
  `ready`, an inserted node giving `island_hydration_mismatch`, a forged
  `data-fox-plans` elsewhere in the page being ignored, a stale block giving `island_plan_mismatch`,
  and zero `securitypolicyviolation` events. Once the website has an island,
  `verify_website.py --browser` keeps its no-JavaScript comparison and adds a
  JavaScript-enabled pass that waits for `data-fox-state="ready"`.
- **Size**: `scripts/islands.py size` builds the runtime with a size profile
  (`opt-level = "z"`, LTO, one codegen unit, `panic = "abort"`) and prints
  raw, gzip and brotli sizes. Once I3 fixes the budget it fails CI above it.

## 11. Implementation plan

Each stage is one PR, after #147:

1. **I1: grammar, checks and server output** (native only). `Island::`,
   `State::`, `Action::`, `fox:island`, `fox:on-*`, `fox:bind`,
   `fox:each index`, `<fox:islands>`; server render with `data-fox-*`
   attributes and data blocks; `contract()` with props and state schemas.
   Exit: every compile-time and render code has a catalogue entry and a test;
   existing fixtures and outputs are unchanged.
2. **I2: plan format and native runtime.** A `fox-island-plan-1` JSON Schema
   in `docs/contracts/`, and a runtime crate that hydrates and dispatches
   natively; the `FOX-R` area enters the catalogue and the TSV lock. Exit:
   native parity for every fixture and action sequence; malformed plans
   rejected with `FOX-R` codes.
3. **I3: WASM, loader and browser proof.** It starts by measuring a real
   runtime-only build and fixing the size budget from it. Then the loader and
   runtime files, the positional morph, the three load modes,
   `scripts/test_islands.mjs` under the strict CSP, the browser-side `FOX-R`
   codes and the size gate in CI. Exit: the browser test passes with zero CSP
   violations, including text typed into a bound input of a
   `load="interaction"` island before hydration, which must survive as state
   and in the field, and foreign attributes injected before hydration, which
   must still reach `ready`; the CI gate enforces the fixed budget.
4. **I4: delivery and inspection.** The `islands` block in `fox.site.json`,
   publication and preview, `application/wasm`, precompressed `.br`/`.gz`
   files, the runtime embedded in `fox` from release CI, serving from an
   `App`, the opt-in CSP helper, the `fox check` warnings, and the `islands`
   field in the app description, and the site description with
   `site-description-v1`. Exit: end-to-end site build and preview tests; golden
   app and site descriptions validate against their schemas.
5. **I5: scaffold, website and guide.** `fox site new --with-island`, the
   scaffold `AGENTS.md`, an island on the Fox website checked by
   `verify_website.py --browser`, and this ADR turned into an experimental
   guide. Exit: website verification passes with the island, and `llms.json`
   lists the guide as experimental.

Later, each with its own design addendum: keyed lists and nested targets;
conditional actions with comparison operators (`==`/`!=`); network actions to typed endpoints; timers;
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
are upper bounds of their share.

## Consequences

- Interactivity is limited to the four operations and the closed event set,
  so every behaviour is visible in the header and listed by tools.
- Pages with islands need `wasm-unsafe-eval` in their CSP and a browser with
  WebAssembly. Without them they degrade to server HTML.
- Hydration tolerates foreign attributes and user-mutable state, but not
  foreign nodes: an extension that inserts elements into an island leaves it
  inert, with a code, rather than morphing around unknown content.
- Fox owns one small hand-written loader, fixed per Fox version; applications
  write no JavaScript.

## Owner decisions

The owner's answers of 2026-12-27, applied in the sections above:

1. **Size budget:** none fixed yet; the proposed 120 KB was optimistic (about
   160 KB gzip is estimated). I3 measures a runtime-only build, fixes the
   budget from it and enforces it in CI.
2. **Prebuilt runtime:** embedded in `fox`, built in release CI, not committed.
3. **Events before hydration:** not replayed in v1.
4. **Diagnostic area:** a new `FOX-R` area for browser and runtime errors,
   added to the catalogue and the TSV lock in I2 and I3.
5. **Inspection:** no `fox islands` command or `fox_islands` tool; islands are
   part of `fox inspect` and `fox_inspect`.
6. **CSP:** an opt-in CSP header helper, and `fox check` warnings for inline
   handlers or `javascript:` URLs on pages with islands.
7. **Conditional actions:** none in v1, and no `==`/`!=`; a later stage.
8. **Number inputs:** `input type="number"` binds to `number | null`.
9. **Compression:** precompressed `.br` and `.gz`, produced at build time.
10. **`fox:each index`:** available everywhere, not only in islands.
