# First Fox engine vertical slice

Tracking: https://github.com/lnavarrocarter/fox-framework/issues/58
Parent: #51. Branch is stacked on H1 PR #57; no automatic merge/release.

The owner approved implementation after closing the operational choices:
named closed records for data and inputs, arrays/maps/literals/access; absent
lookup yields Missing, invalid access fails; maps have no specified iteration
order. Helpers must define ordering explicitly for observable enumeration.

Normalized HTML5 output, `$name` interpolation, `$$` literal dollar, no legacy
`{{...}}` alias. Reject dynamic unsupported contexts and full script/style,
SVG/MathML elements. CSS assets may be linked. Dynamic href/src allow relative,
fragment/http/https; mailto/tel only href; reject controls and other schemes.

Defaults: 256 KiB source, 1 MiB logical data/value, 2 MiB output, depth 64,
1,000,000 work units. Count processed nodes/tokens and traversed/copied bytes.
Depth has an implementation ceiling of 128 to protect native recursion.
Cooperative cancellation; per-render limits can only tighten engine limits.
No wall-clock preemption, aggregate-memory/process isolation or native sandbox.

Number output uses serde_json binary64 formatting, removing unnecessary `.0`
and normalizing negative zero. JSON escapes reject lone surrogates. ASCII
whitespace, declarations before HTML, no trailing commas/duplicate literal
keys, reserved identifiers. No layouts/loops/components or runtime model calls.

Specialized HTML5 parsing, DOM and URL crates are justified dependencies:
browser context detection and URL interpretation must not use ad-hoc regexes.
No external HTTP application framework is introduced.

Acceptance requires compilation/rendering proof, schema export for authoring
agents, safe structured diagnostics, focused tests and existing repo checks.
Contracts and examples are experimental; no claim that all design vectors or
all H2 roadmap work are complete.

## Local evidence

Formatting and strict Clippy pass. All 36 Rust tests, one doctest and five
documentation-tool tests pass; 22 Rust cases cover the new engine/backend.
The marketing executable's JSON Schema and both HTML outputs were checked.
All 26 bilingual pages/API docs build with warnings denied. The distributable
crate was packaged and compiled successfully. Remote CI/Docker evidence is
recorded on the stacked implementation PR; no local Docker claim is made.
