# Approved expressions and dependency contract

[Guide](index.md) | [Español](../es/expressions.md) | [Inputs](fox-language.md)

Approved design, **not an implemented parser or evaluator**. The Rust alpha
cannot execute `.fox`. This contract applies to static and dynamic rendering.
HTML contexts, collection access and the concrete resource/helper API still
need review before a complete minimum engine can be implemented.

## Operators and grouping

The minimum subset includes literals, input references, registered helper
calls, `+`, `??` and grouping parentheses. No other operators or arbitrary
function calls are approved. `+` binds more tightly than `??`; both operators
associate to the left. Parentheses override grouping.

```text
Input::label: string = () => inputs.subtitle ?? "Fox" + " Framework";
Input::grouped: string = () => (inputs.subtitle ?? "Fox") + " Framework";
Input::sum: number = () => 1 + 2 + 3;
```

In the first expression, a present subtitle is kept without the suffix.
The second expression always appends the suffix after coalescing.

`+` accepts only number/number or string/string, without coercion.
Numeric results must be finite. `??` evaluates its right operand only when
the left is Missing or null; it does not recover from errors. Other operands
are evaluated left to right, including helper arguments. Grouping and execution
order are distinct: a skipped `??` branch is still statically validated.

## Minimum lexical rules

Identifiers are ASCII: start with `A-Z`, `a-z` or `_`, followed by zero or more
ASCII letters, digits or underscores. Names are case-sensitive. Each segment
of a namespaced helper follows the same rule.

Scalar literals use double-quoted JSON strings and JSON escapes, JSON number
syntax, and the lowercase keywords `true`, `false`, `null`. Numeric literals
are converted to binary64 and must be finite, accepting rounding under the
[type contract](types.md).

The minus sign in a negative numeric literal belongs to that literal, not a
general unary operator. `-1` is allowed; `-inputs.amount`, `+1`, hexadecimal,
`NaN` and `Infinity` are not. Leading-zero numbers such as `01` are invalid.
This does not settle the output formatter's exponent notation.

No comments, single-quoted strings or backtick/template strings in this
version. These expression string rules do not restrict ordinary quoted HTML
attributes; HTML is a separate document context.

Reserved-name policy, exact whitespace/document boundaries, Unicode escape
edge cases and collection literal/type grammar require final fixtures.
Approving scalar lexical rules does not approve dynamic property access,
map lookup, array indexing or a schema for the proposed `data` root.

## Computed input declarations

A computed input cannot have `?`. It must return its declared type, never
Missing. To represent absence, declare a nullable return and produce null.
Reading an omitted optional input without resolving Missing cannot satisfy
a required result type. Optional external inputs remain supported.

```text
Input::subtitle?: string;
Input::label: string = () => inputs.subtitle ?? "Fox";
Input::maybe: string | null = () => inputs.subtitle ?? null;
```

Both zero-argument arrow forms remain supported; a block contains exactly
one `return expression;`, not arbitrary statements.

## Static validation and dependencies

Inputs may refer to later declarations. Validate all references and expression
types before evaluation, including branches that short-circuiting would skip.
Unknown inputs/helpers and incompatible types fail before helper execution.

Build dependencies from every input reference in each calculation, including
references in potentially skipped branches. Reject every cycle, including
self-reference and cycles that runtime values might avoid. This is a static
rule; do not execute helpers to discover whether a cycle matters.

## Render evaluation order

Validate supplied bindings and defaults before executing any calculation.
Reject external overrides of computed inputs. On a successful render, evaluate
every computed input exactly once, even if it is not interpolated into HTML.

Dependencies must be resolved first. Among calculations currently ready for
evaluation, choose the earliest declaration in source order. Reconsider the
ready set after each calculation. This permits forward references without
making independent execution order arbitrary.

Evaluate `+` operands and helper arguments left to right; preserve `??`
short-circuiting. The first failure stops the render, so calculations after a
failure need not run. Observe the [resource policy](resources.md) throughout.
Never reuse another render's resolved inputs.

## Conformance and remaining work

[Shared design vectors](../contracts/expressions-v0.1.json) cover precedence,
associativity, lexical rejection, computed declarations, static validation,
cycles and execution order. Mock helper traces are future-harness metadata,
not shipped helpers or a public API.

These are not executable alpha tests. Concrete diagnostics/source spans,
remaining lexical boundaries, collection/data access, HTML interpolation,
finite resource values and helper API must be finalized before implementation.
