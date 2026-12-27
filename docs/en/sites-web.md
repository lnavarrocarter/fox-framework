# Approved H3/H4 contract

[Guide](index.md) | [Español](../es/sites-web.md)

## Status and boundaries

**Owner-approved contract; the implementation is merged.**
See [composition](composition.md), [sites](sites.md), [HTTP](http-adapters.md)
and [web controls](web-controls.md) for executable APIs and limitations.
The owner approved this proposal with one change: the API reference must also
be rendered with Fox, with no passthrough rustdoc-page exception.
Composition belongs in the shared engine, identical across static/HTTP/WASM adapters.
[#70](https://github.com/lnavarrocarter/fox-framework/issues/70) and its
[consolidation report](stack-review.md) are a prerequisite, not this implementation.
No merge, release or public deployment is authorized.

The evaluator remains pure. Hosts provide reviewed module sources, registered
schemas/helpers and explicit data. Filesystem discovery, Markdown conversion,
HTTP, proxies, secrets and model invocation are not template capabilities.
No general JavaScript, runtime imports, recursive components, raw HTML values,
implicit network/data lookup, hydration or client-side state system is added.
Hydration and client-side state are now designed separately as
[islands](islands.md) for H14 ([#166](https://github.com/lnavarrocarter/fox-framework/issues/166)),
not yet delivered; this contract does not change.

## H3-A: typed composition

Add a bundle compilation API alongside the existing single-source API.
Existing `Engine::compile`, Input syntax and default HTTP/CLI behavior remain
unchanged. Only bundle compilation interprets the proposed directives.
Export a separate composition-language identifier and module/slot interfaces;
do not label new grammar as existing `fox-0.1` behavior.

A bundle is an immutable, explicit map of virtual module IDs to UTF-8 sources,
with one entry ID. IDs are lowercase ASCII relative names such as
`components/card.fox`, with no empty, dot, parent, absolute or backslash segments.
They are registry keys, not instructions to read files. `Use` names a literal
registered ID; no implicit imports, directory scans or runtime module selection.
Unknown imports and every import cycle fail before rendering, even in unused
branches. A bundle has at most 128 modules; source bytes count all unique
reachable module sources against the engine ceiling.

Approved complete example: `pages/home.fox` calls a document layout and passes
typed records to a fragment. The host registers closed `Page` and `Card` records;
`Page` contains `title: string` and `cards: Card[]`; `Card` contains
`heading: string`. These `text` fences retain the approved normative example;
bundle compilation now implements this grammar.

```text
Use::shell = "layouts/base.fox";
Use::card = "components/card.fox";
Input::title: string = () => data.title;

<fox:component name="shell" props='{"title": inputs.title}'>
  <fox:fill name="body">
    <section>
      <fox:each items="data.cards" as="card">
        <fox:component name="card" props='{"card": locals.card}'></fox:component>
      </fox:each>
    </section>
  </fox:fill>
</fox:component>
```

```text
Input::title: string;
Slot::body: flow;
<!DOCTYPE html>
<html lang="en">
  <head><meta charset="utf-8"><title>$title</title></head>
  <body><main><fox:slot name="body"></fox:slot></main></body>
</html>
```

```text
Fragment::flow;
Input::card: Card;
Input::heading: string = () => inputs.card.heading;
<article><h2>$heading</h2></article>
```

`Use`, `Fragment`, `Slot` and Inputs precede markup. `Fragment::flow` or
`Fragment::phrasing` declares a fragment category. An entry/document layout
produces exactly one HTML5 document; fragments never acquire extra html/head/body
wrappers. A document layout may only be called as the entry's sole root component.
Static category/context checks reject invalid nesting rather than stripping
wrappers or concatenating independently rendered HTML strings.

Component `props` is an object expression using the existing expression grammar.
It binds only the target's external Inputs: unknown/computed keys, wrong types
and omitted required Inputs fail; literal defaults and optional/null rules remain.
`data` is the render's explicit immutable root, shared by modules using the same
engine schema. Parent Inputs are not implicitly visible in the child.
Every invoked component evaluates its calculations once in the existing order.

Slots hold compiler-owned nodes, never JSON strings or helper-returned HTML.
`Slot::body: flow` requires a matching `fox:fill`; `Slot::body?: flow` permits
absence and emits nothing. Empty explicit fills are valid. Duplicate/unknown
fills, category mismatches and supplying content outside named fills fail.
Fills retain the caller's lexical scope; the callee cannot inject its Inputs
into them. A slot may be rendered once per component instance; multiple insertion
sites are rejected in this first contract.

`fox:each` accepts an array expression, preserves its order and binds one
non-shadowing `locals` alias in its body. It does not iterate maps. Nullable or
optional arrays must be coalesced explicitly; empty arrays produce no children.
Locals are lexical and never become globals or external Inputs. Existing `$name`
interpolation still names Inputs; pass a local through typed component props
instead of introducing an unreviewed interpolation language.

`<fox:if test="expression">...</fox:if>` accepts only a boolean; no truthiness,
else syntax or error recovery is implied. A false branch does not invoke its
components/helpers, but its references, types and import cycles are checked
statically. The first composition contract allows these constructs only in
normal flow/phrasing content, not attributes, comments, RCDATA, tables, select
or already unsupported executable/foreign contexts. Existing ordinary HTML5
table normalization in single-source templates is preserved.

All components, fills, iterations and expressions share one render budget and
cancellation token. No per-component budget reset; charge before iteration,
copying, evaluation and output. Depth includes component calls, loop nesting,
expressions and resulting HTML. Emit complete HTML or a typed failure, never
partial output. New bundle diagnostics identify the virtual module and UTF-8
span, without exposing host paths or render values; keep the existing diagnostic
API compatible by wrapping it for the new bundle API.

## H3-B: explicit site, build and preview

Approved commands, now available with the explicit `site` feature:

```text
fox site new <directory>
fox site build <project>/fox.site.json
fox site preview <project>/fox.site.json
```

`fox new` continues creating the existing HTTP app. Site support is an explicit
host feature; core-only/WASM builds do not gain filesystem or server dependencies.
Project creation never overwrites an existing directory.

`fox.site.json` has a checked `format_version`, one `data_type`, closed `records`,
an explicit `templates` list, `pages`, `assets` and `output`. Record field
descriptors contain `type` using the already approved Fox type grammar and an
optional boolean `optional`; unknown configuration keys fail. The adapter maps
these to existing `Type`/`Field`/`Record` APIs, not a second validation language.
Each page explicitly names `route`, `template`, a JSON `data` file and optional
JSON `bindings` file. Omitted bindings mean an empty object, not inferred data.
Assets explicitly map source files to publication URLs; no copy-everything mode.

Routes are absolute ASCII URL paths with no query, fragment, percent escapes,
backslashes or dot/empty interior segments. `/` maps to `index.html`, `/es/` to
`es/index.html`, and `/es/engine.html` to `es/engine.html`. Diagnose duplicate
routes, route/asset/output collisions and ASCII case-fold collisions before
writing. Never silently change existing website routes or language links.

Read only confined regular files under an opened project-directory capability;
reject symlinks/special files and escapes, including concurrent path replacement.
Freeze bounded sources/data/assets before evaluation. No canonicalize-then-open
confinement claim without handling its race. Default host ceilings: 1,024 files,
32 MiB total input snapshot and 64 MiB total publication output, in addition to
engine per-entry/per-render ceilings. Configuration can select other finite
host ceilings; limits must be validated before reads/writes.

Build into an owned staging directory, validate the entire manifest and replace
only a previously owned output whose inventory is unchanged. Unknown/modified
files or arbitrary existing output cause an explicit error, not recursive
deletion. Failure preserves the previous successful output; crash recovery
must be specified/tested before replacement is enabled.

Publish only generated HTML and explicitly listed public assets. Never publish
templates, configuration, build data, environment files or credentials. Preview
serves an immutable publication manifest on loopback by default, not the project
directory; no directory listing, arbitrary path lookup or public bind by default.
Preview rebuild/watch, hot reload and incremental caching are not required here.

## H3-C: real reference website

Move the landing and ES/EN guides to the Fox site pipeline, preserving content,
navigation, examples and current routes. Static output must remain readable
without JavaScript/WASM. WASM remains an opt-in playground/parity demonstration,
not the reader's dependency.

Markdown is trusted project documentation. A build-time host converter may
produce reviewed-source-equivalent fragment modules that still pass through
the shared compiler; it must escape literal `$`, reject unsupported source
constructs explicitly and never turn external JSON into trusted HTML.
Generate the public Rust API reference from structured compiler metadata and
render its pages through Fox as well; do not copy rustdoc HTML as a shortcut.
Preserve public-item routes/anchors and distinguish generated API content from
hand-authored guides. Do not publish private items or the raw build metadata.
No Node service is required for build/production.
Responsive checks are not a substitute for pending real-mobile acceptance.

## H4: complete web/API scope

All additions are explicit server-adapter APIs; existing plain routes and
middleware retain their behavior. Specification/tests precede each block.

| Block | Approved contract and acceptance |
| --- | --- |
| Rendering | Compile immutable bundles at startup; request/data acquisition stays in an explicit host provider. Render off the async executor with a bounded concurrency permit held until work finishes. Dropping/timing out a request cancels cooperating work; saturation returns 503, not an unbounded queue. Native noncooperating helpers are still not forcibly interruptible. Return complete UTF-8 HTML or a sanitized error, never partial HTML/private diagnostics. |
| Typed validation | Reuse registered closed types and the engine's pure validation path, not fake template renders or a second schema evaluator. New validated endpoints distinguish malformed JSON (400), unsupported media type (415) and structural/type violations (422); old `Request::json` keeps its existing 400 behavior. No coercion; expose stable codes without submitted values. Additional business rules remain explicit host validation, not inferred from schema. |
| Static files | Serve only immutable explicit public manifests, also usable for build/preview. Correct MIME, GET/HEAD, 404/405 and no directory listing; reject traversal, encoded separators, sources/secrets and symlink escapes. No request-time filesystem path concatenation. Range requests, compression and a CDN are not promised. |
| CORS | Opt-in exact origin/method/header allowlists, validated at startup. No wildcard credentials or automatic origin reflection; reject opaque `null` origins in this version. Allowed responses/preflights merge appropriate `Vary` fields. Disallowed origin/preflight returns 403; requests without Origin continue normally. CORS is not authentication/CSRF protection. No CORS headers when disabled. |
| Rate limiting | Opt-in per-process token bucket keyed by actual peer IP; ignore forwarding headers. Positive finite capacity/refill and bounded key storage (default 4,096 keys). At capacity, refuse new keys with 503 rather than silently bypassing/evicting active quotas. Quota exhaustion returns 429 with `Retry-After`. Clock/key handling is deterministic in tests. Distributed quotas/trusted proxies/auth identities require separate policy. |
| OpenAPI | Generate deterministic OpenAPI 3.1 only from explicitly documented API registrations, using the same closed type definitions as validation. Unique operation IDs, correct path parameters, linked schemas and declared responses; reject conflicts/unsupported metadata at startup. Raw routes are not silently advertised as documented. Publish `/openapi.json` only if mounted explicitly. Validate the example document independently and compare documented cases with actual HTTP outcomes. |
| Observability | Bounded aggregate counters and structured completion events for normal/error/timeout/body-limit requests, including failures outside application middleware. New events use method, matched route pattern, status, duration and a server-generated request ID, not body/query/auth/forwarded IDs. Unmatched paths share a finite label; no user-controlled metric cardinality. Existing explicit handler-error logging remains documented separately. External exporters/telemetry backends are not installed implicitly. |

Pipeline ordering must be explicit and tested: observability around all
transport outcomes, then opted-in rate limiting, CORS, validation and handler.
Preflights and rejected application requests count toward opted-in quotas.
Body/header/deadline limits remain transport controls, not falsely attributed
to middleware. Existing security headers are not TLS, auth, CORS or CSRF.

## Verification and completion gates

Add shared composition fixtures for module cycles, props/slots/scopes, Missing/null,
ordered/empty iteration, skipped branches, contextual HTML/URLs, aggregate budgets,
cancellation and source attribution. The same fixture bundles/data must match in
native and WASM execution, including errors and recovery after failures.

H3 needs a reproducible real site, CLI scaffold/build/preview end-to-end tests,
negative confinement/publication tests and preservation of the bilingual content.
H4 needs end-to-end SSR/API/static examples covering every row above, concurrent
request isolation, cancellation recovery and declared control defaults.
Keep existing conformance, extracted package, Docker, browser, fuzz and docs CI.
No milestone closes merely because its contract, PR or prototype exists.

Approval checkpoint passed for the grammar, site/output ownership policy and
H4 defaults, with the explicit requirement that API pages also use Fox.
Implement bounded PRs in engine-first order, with H3/H4 adapters in parallel
only after their actual prerequisites. Nothing in this proposal authorizes merging.
