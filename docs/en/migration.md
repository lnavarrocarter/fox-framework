# Migration and compatibility

[Guide](index.md) | [Español](../es/migration.md)

## Current replacement

`2.0.0-alpha.1` is a reduced Rust replacement, not a feature-parity port or Node
binding. Existing npm releases remain unchanged. The complete 1.x tree is
preserved at `fd888a62bd762a986094cfb9b9ca9a216034a3c0`.

PR [#44](https://github.com/lnavarrocarter/fox-framework/pull/44) introduces the
Rust replacement and remains a prerequisite while unmerged. Documentation
does not merge it, publish a crate or close historical npm updates.

## Capability matrix

| Capability | Available in alpha | Future direction |
| --- | --- | --- |
| Independent factory, configuration, HTTP/1.1 router | Yes | H4 hardening/integration |
| Async middleware, typed JSON/errors, HTTP limits/drain | Yes | H4 web/API controls |
| Rust HTTP-project CLI | Yes | H3 `.fox` site build/preview |
| `.fox` parser, functions/helpers, HTML rendering | Experimental H2 branch | [Implemented subset](engine.md), no complete H2 claim |
| Exported schema / render coherence | Directed H2 tests with independent draft 2020-12 validation | [Structural boundaries and semantic exclusions](engine.md) |
| Engine fuzzing | [Bounded native smoke](fuzzing.md), isolated nightly tooling | Longer campaigns and broader targets pending; no certification |
| Layouts, components, assets and site generation | No | H2 reviewed composition; H3 site workflow |
| HTTP validation, CORS, rate limiting, OpenAPI | No dedicated features | H4 |
| Logging | Optional tracing middleware | H4 broader observability |
| Authentication/authorization, database adapters | No | H5, selected progressively |
| Streaming/WebSockets, agents/AI, cache/events/plugins | No | H6, separate contracts |
| TLS and HTTP/2 | No | Not promised by these milestones |
| Next.js/Nextra website | Removed | Bilingual static docs and rustdoc |

The former eight DB and six auth adapters, model/vector/telemetry/serverless
packages, cache, events and plugin/resilience integrations remain
unported. A roadmap item is not implementation evidence.

## HTTP application migration

Use the public `FoxFactory`, owned `App`, `ServerConfig` and `Server`. Bind
before announcing readiness; use `local_addr` for an ephemeral port. No
singleton, early callback or automatic `/api` prefix exists. Exact paths,
case and trailing slashes matter. Await `serve_until` to drain connections.

Default limits are 1 MiB request bodies, 30-second header and separate
body/handler deadlines, 1,024 concurrent accepted connections and a 10-second
drain. Cooperative async handlers are required; blocking code is not preempted.
Errors from internal handlers are sanitized. Optional headers are not an
authentication, CSRF or TLS system.

See the [available quick start](getting-started.md).

## Historical `.fox` migration boundary

The historical renderer substituted `{{name}}` and `{{object.member}}`.
Separate helpers handled `Input::`, `$name`, sections and legacy actions;
the historical sample mixed those forms. This is not evidence that a single
complete language was integrated.

Do not assume old `.fox` files are compatible. The H2 engine rejects the
legacy interpolation alias and executable directives; classify each sample
as supported, explicitly transformed or rejected.
No JavaScript `Exec::` body is automatically translated or executed.
`Input::` computed values use the approved restricted-function direction;
see the current [implemented subset](engine.md), not only the H1 draft.

Static and dynamic rendering must share that contract from the first engine.
HTTP integration and full site commands arrive through H4/H3 respectively.

## Release and maintenance

The alpha is not published to crates.io; use local CLI dependencies. Historical
npm Dependabot PRs become obsolete when the replacement merges, not when this
documentation is written. Keep unrelated GitHub Projects unchanged unless
explicitly authorized. No throughput, coverage or production-readiness claim
is made. H7 defines the first stable release gate without full ecosystem parity.
