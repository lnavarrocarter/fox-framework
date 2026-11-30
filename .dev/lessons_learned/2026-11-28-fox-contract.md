# Fox language and bilingual documentation decision

The owner approved restoring the ecosystem progressively with `.fox` at the
center, bilingual guides and explicit GitHub milestones. Computed Input::
values use limited JavaScript-like pure functions plus registered Rust helpers,
not an embedded full JavaScript runtime. Both static compilation and dynamic
rendering are required from the first engine.

The documentation separates approved direction from proposed grammar and
implemented HTTP capabilities. Legacy mixed syntax is not presumed compatible.
Native helpers are trusted application code, not a sandbox boundary.

Rustdoc renders paired Markdown guides for the static site. Standard-library
Python checks counterpart/local-link structure, shared samples and generated
resources; this does not imply translation accuracy or future-language execution.

The documentation PR is stacked on the still-open Rust migration. H1 remains
in review until its documentation is accepted and merged.

## Input binding decisions

All Input declarations have explicit types. Literal defaults are overridable;
computed arrows are not. Optional `?` permits omission without a default,
producing an internal Missing state distinct from null. Null needs an explicitly
nullable type. Missing and permitted null render as empty direct text; required
absence and invalid values still fail.

Both zero-argument arrow forms are approved, evaluated once per render.
`??` resolves Missing/null without treating false, zero or empty strings as
absent. Exact type palette, helper API, HTML contexts and scheduling still need
review. Shared JSON vectors record intent but are not executable alpha tests.

## Type decisions

Approved types: string, boolean, finite binary64 number, T[], map<T> and T | null.
No general unions, any, open objects or fixed-field records. Collections are
validated recursively; direct interpolation needs explicit transformation.
Numbers accept binary64 rounding; exact IDs/amounts require strings.
Scalar output uses lowercase booleans and shortest-round-trip decimals, with
negative zero rendered as zero. Exact exponent notation remains pending.
Addition accepts only number/number or string/string and rejects non-finite
results. Tagged binary64 vectors describe non-JSON values for a future harness;
they are not a new external data format.

## Helper decisions

Explicit immutable registration at engine construction; names can be simple
or namespaced and resolve exactly. Every helper declares implementation version,
positional types and return type, without overloads, variadics or coercion.
Behavior changes require a version change and a new engine.

Native helpers are trusted synchronous pure code, not sandboxed plugins.
They cooperate with per-render budgets and input/output bounds; no forced
preemption is promised. Failures stop rendering; legitimate absence is a
nullable value, not a swallowed error. Actual Rust ABI, resource accounting,
version syntax and built-in semantics remain pending.

## Resource policy decisions

Finite engine ceilings cover source, input, output, depth and work, including
validation and helpers. Each render has independent consumption and may only
tighten engine limits. Work accounting must reflect collection size, not just
call counts. Helpers share the render budget and cooperate with checks before
calls and during long operations.

Exhaustion/cancellation stops rendering with typed, sanitized diagnostics;
no truncation or partial-success fallback. Deadlines are additional protection,
not forced native preemption. Numerical defaults, exact units/costs, compilation
accounting, checkpoint frequency and Rust API remain unapproved.

## Expressions and implementation gate

The owner chose to finish pending minimum-engine contracts before starting
implementation, rather than implement a separate typed core first.

Approved + and ?? with grouping; + has higher precedence, both associate left.
ASCII case-sensitive identifiers, JSON scalar literals/escapes and finite
binary64 numbers; no comments, single-quoted expression strings or backticks.
Computed inputs cannot use ?. Forward references are allowed, but all
references/types and every dependency cycle are checked statically, even in
skipped branches. Bindings/defaults are validated before calculations.

On successful renders, all calculations run once, dependencies first and
source order among the currently ready set. Arguments and + operands evaluate
left to right; ?? short-circuits and the first failure stops the render.
Mock traces belong to future test instrumentation, not mutable helper behavior.
Remaining contracts still gate engine implementation.
