# Fox language contract: draft 0.1

[Guide](index.md) | [Español](../es/fox-language.md)

## Status and approvals

**Proposed specification, not executable in `2.0.0-alpha.1`.**
Issue [#47](https://github.com/lnavarrocarter/fox-framework/issues/47) tracks review.

Approved: `Input::` values and pure computed values; JavaScript-like function
syntax rather than full JavaScript; registered Rust helpers; static compilation
and dynamic rendering from the first engine.

The exact grammar, context names, error policy, interpolation compatibility and
composition syntax below are proposals. Approval of the direction does not
approve every syntax detail. H2 must freeze a reviewed version and conformance
fixtures before implementing it.

## Proposed document and bindings

Declarations precede the HTML document. `Input::name;` requires an explicitly
supplied named value. An assignment defines a value from a literal or expression.
`data` is the explicit render data object; `inputs` refers to declared inputs.
No environment, request, filesystem or browser globals are implicitly available.

Proposed samples:

```text
Input::title;
Input::greeting = "Hello";
Input::heading = () => { return inputs.greeting + " " + data.site.name; };

<section>
    <h1>$title</h1>
    <p>$heading</p>
</section>
```

```text
Input::title = () => { return helpers.upper(data.site.title); };
<h1>$title</h1>
```

`helpers.upper` is illustrative: it is not an existing built-in. A helper must
be explicitly registered, named and documented before the engine accepts it.
The proposal resolves input dependencies before rendering and rejects cycles,
duplicate declarations, missing bindings and unknown references.

## Proposed function subset

Initial functions are zero-argument arrows with one `return expression;`.
Expressions may use approved literals, explicit data/input references and
registered helper calls. Typed `+` is proposed for two strings or two numbers,
without JavaScript coercion. Numeric precision and formatting remain review
items, not inherited JavaScript semantics.

No assignments inside functions, closures over host state, `eval`, `Function`,
imports, arbitrary calls, loops, recursion, `async`, exceptions, time, randomness
or network/filesystem access are part of this subset. Pure helpers must also
observe these boundaries and resource budgets. General JavaScript is not a
fallback for unsupported expressions.

Grammar sketch, incomplete until review:

```text
declaration := "Input::" identifier (";" | "=" value ";")
value       := expression | "() => { return" expression "; }"
expression  := literal | reference | helper_call | expression "+" expression
reference   := ("data" | "inputs") "." identifier ("." identifier)*
helper_call := "helpers." identifier "(" [expression ("," expression)*] ")"
```

Operator precedence, escapes, numeric literals, identifiers, member lookup and
error locations must be finalized in fixtures. The sketch is not a parser spec
claiming those details are already complete.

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

Proposed data types are JSON-like null, boolean, number, string, array and object.
No implicit object/array stringification is proposed. Required null handling,
optional inputs and formatting rules must be resolved explicitly before H2.
Return typed diagnostics, never partial success-shaped output; HTTP error
mapping belongs to the application integration.

## H2 conformance gate

Review fixtures for declarations, values/functions, helper resolution, types,
cycles, missing values, malformed syntax, source locations, contextual escaping
and forbidden constructs. Include static/dynamic equivalence and resource-limit
cases. Only then implement and advertise the accepted subset.
