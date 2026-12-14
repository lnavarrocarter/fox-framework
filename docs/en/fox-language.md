# Fox language contract: draft 0.1

[Guide](index.md) | [Español](../es/fox-language.md)

## Status and approvals

**Historical H1 draft.** Pending proposals below record that design review.
Later owner approvals and the implemented H2 subset are documented in the
[engine guide](engine.md); this draft is not the current implementation reference.
Issue [#47](https://github.com/lnavarrocarter/fox-framework/issues/47) tracks review.

Approved: `Input::` values and pure computed values; JavaScript-like function
syntax rather than full JavaScript; registered Rust helpers; static compilation
and dynamic rendering from the first engine.

Input bindings, [types](types.md) and [expressions/dependencies](expressions.md)
are approved design decisions. Full document/type grammar,
concrete helper APIs/resource values, HTML contexts and composition still require
review. Neither approval nor the conformance data means an engine exists.
H2 must freeze a reviewed version before implementation.

## Approved Input binding contract

Every Input declares a type, including computed values. External input
declarations distinguish required values, optional values and nullable types:

```text
Input::title: string;
Input::subtitle?: string;
Input::description: string | null;
Input::greeting: string = "Hello";
Input::heading: string = () => inputs.title;
Input::label: string = () => { return inputs.subtitle ?? "Fox"; };
```

| Declaration | Without an external binding | With an external binding |
| --- | --- | --- |
| Required, no default | Error, even for a nullable type | Validate the declared type |
| Optional `?`, no default | Internal Missing state | Validate the declared type |
| Literal default | Use the declared default | Use the supplied, type-valid value |
| Computed arrow | Evaluate the calculation once per render | Reject attempts to override the calculation |

Literal defaults are overridable; arrows are non-overridable calculations.
A non-function expression initializer is not yet approved. All defaults and
function results must satisfy the declared type. Invalid supplied values are
errors, not a reason to fall back to a default.

Presence is tested by whether a binding exists, not its truthiness: `false`,
`0` and `""` do not trigger defaults. Null does not trigger a literal default
either and is accepted only by an explicitly nullable type. `T | null` does not
make an input optional. Only `?` or a literal default permits omission.

Resolve external values in this order: supplied value, literal default,
optional Missing, then missing-required error. A default still takes precedence
over Missing when a declaration also has `?`. Computed declarations instead
reject external overrides and compute their typed result.

Missing is an internal state derived from an omitted optional binding, not null
and not a special value that an external JSON caller can supply. Ordinary
operators cannot silently coerce Missing or null into another type.

Direct supported interpolation of Missing or permitted null produces empty
text by explicit language rule. It does not turn an absent required input,
invalid value or unknown variable into a successful empty result. HTML context
restrictions still apply, even when the resulting text is empty.

## Approved computed values and coalescing

Functions take no arguments and support both forms:

```text
Input::short: string = () => inputs.title;
Input::block: string = () => { return inputs.title; };
Input::label: string = () => inputs.subtitle ?? "Fox";
```

Computed inputs cannot have `?`; nullable results must explicitly use `T | null`.
On a successful render, all calculations run once, including unused ones:
dependencies first, then source order among ready calculations. Validate
bindings/defaults before calculations; stop at the first failure. Never reuse
another render's resolved inputs. See [evaluation rules](expressions.md).

`left ?? right` evaluates the right side only if the left side is Missing or
null. It preserves `false`, `0` and `""`. Retained non-null/non-Missing left
values and the right result must satisfy the declared result type; discarded
Missing/null states do not contribute to that type. Coalescing does not hide
an unknown reference or invalid external value.
`+` binds more tightly than `??`; both associate to the left. Grouping
parentheses are supported. Approved numeric rules are in the [type contract](types.md).

## Proposed document integration

Declarations precede the HTML document. `inputs` refers to declared inputs;
`data` is a proposed explicit render data object. Their full schema and member
access rules remain to be defined. No environment, request, filesystem or
browser globals are implicitly available.

Illustrative document using the binding rules:

```text
Input::title: string = "Fox";
Input::subtitle?: string;
Input::heading: string = () => inputs.subtitle ?? inputs.title;

<section>
    <h1>$title</h1>
    <p>$heading</p>
</section>
```

```text
Input::title: string = () => { return helpers.upper(data.site.title); };
<h1>$title</h1>
```

`helpers.upper` is illustrative: it is not an existing built-in. A helper must
be explicitly registered, named and documented before the engine accepts it.
Registration, typed signatures, namespaced calls, versioning and cooperative
execution follow the [approved helper contract](helpers.md).
The approved dependency contract permits forward references, validates all
references/types before evaluation, and rejects cycles even through skipped
branches. Duplicate declarations, missing required bindings and unknown
references are errors.

## Function subset and remaining grammar

The block form contains one `return expression;`; the short form contains one
expression. Approved expressions include scalar literals, input references,
registered helper calls, `+`, `??` and parentheses; the `data` root/member
schema remains proposed. Typed `+` is approved for two strings
or two numbers, without coercion and with finite numeric results. Binary64
precision and scalar formatting follow the [type contract](types.md);
exact exponent notation remains a review item.

No assignments inside functions, closures over host state, `eval`, `Function`,
imports, arbitrary calls, loops, recursion, `async`, exceptions, time, randomness
or network/filesystem access are part of this subset. Pure helpers must also
observe these boundaries and resource budgets. General JavaScript is not a
fallback for unsupported expressions.

Grammar sketch, incomplete until review:

```text
declaration := "Input::" identifier ["?"] ":" type ["=" initializer] ";"
initializer := literal | "() =>" expression | "() => { return" expression "; }"
expression  := coalescing
coalescing  := addition ("??" addition)*
addition    := primary ("+" primary)*
primary     := literal | reference | helper_call | "(" expression ")"
reference   := ("data" | "inputs") "." identifier ("." identifier)*
helper_call := "helpers." identifier ("." identifier)* "(" [expression ("," expression)*] ")"
```

This sketch must additionally reject `?` on a computed initializer. Identifiers
are case-sensitive ASCII; scalar literals use JSON strings/escapes, finite JSON
numbers and `true`/`false`/`null`, without comments, single-quoted expression
strings or backticks. See [lexical rules and cases](expressions.md).
The `data`/nested-member production remains proposed, not approved by the
expression rules. Reserved names, document/whitespace boundaries, Unicode escape
edge cases, collection literals, full type grammar and diagnostic locations
still need fixtures. The sketch does not claim a complete parser specification.

## Proposed rendering rules

`$name` is the primary interpolation form. `{{name}}` is a proposed migration
alias for declared inputs, not a second independent evaluator. Nested legacy
`{{user.name}}`, escaping a literal `$`, and the alias deprecation policy remain
review items. Unknown syntax must not silently become an empty string.

HTML `<section>` is proposed as ordinary preserved HTML, not a command to discard
surrounding content. Layouts, components, conditionals and iteration need separate
reviewed syntax. Legacy `<action>`, `Exec::` bodies and `<loading>` are not
automatically executable or migrated. Explicitly reject unsupported legacy
directives; never silently drop them.

Text and supported quoted-attribute interpolation require context-aware output
encoding. URL attributes need scheme validation. Interpolation in script/style,
event-handler attributes and other unsupported contexts must fail rather than
use generic HTML escaping. Raw HTML bypass is not approved for the first subset.
See the [security model](security.md).

## Static and dynamic semantics

Given identical source, explicit data and helper versions, both modes must
produce equivalent HTML. Build/request context acquisition happens outside
evaluation. Dynamic rendering does not imply executing template JavaScript in
the browser or server.

Approved types are `string`, `boolean`, finite binary64 `number`, `T[]`,
`map<T>` and `T | null`; no open object, fixed-field records or general unions.
Collection access and exact formatter notation still need review. Direct
array/map interpolation fails; see the [type contract](types.md).
The approved Missing/null-to-empty rule is a direct-interpolation rule only;
expression typing and encoding for each supported HTML context remain distinct.
Return typed diagnostics, never partial success-shaped output; HTTP error
mapping belongs to the application integration.

## Input conformance data

[Shared Input cases](../contracts/inputs-v0.1.json) capture required/default/
optional/nullable binding rules, both arrow forms, override rejection and `??`.
The experimental H2 harness now executes these 22 cases against the real engine;
see [conformance evidence and scope](engine.md#executable-shared-contracts).
Their error categories describe intent, not finalized Rust error identifiers.
HTML encoding, helpers, numeric/collection types and full grammar are outside
this initial set. JSON validation does not demonstrate engine conformance.

## H2 conformance gate

Review fixtures for declarations, values/functions, helper resolution, types,
cycles, missing values, malformed syntax, source locations, contextual escaping
and forbidden constructs. Include static/dynamic equivalence and resource-limit
cases. Only then implement and advertise the accepted subset.
