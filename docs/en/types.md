# Approved type contract

[Guide](index.md) | [Español](../es/types.md) | [Input contract](fox-language.md)

**Historical H1 design snapshot.** The rules and pending notes below describe
the original review, before named records and collection access were approved.
For the implemented H2 palette and API, use the [engine guide](engine.md).
The shared JSON vectors now have a harness, not an exhaustive conformance suite.

## Type palette

| Type | Accepted values |
| --- | --- |
| `string` | Strings, without implicit conversion from other types |
| `boolean` | Exactly true or false, not numeric/string truthiness |
| `number` | Finite IEEE 754 binary64 floating-point values |
| `T[]` | Arrays with every element validated against T |
| `map<T>` | Maps with string keys and every value validated against T |
| `T | null` | T or an explicitly supplied null |

No `int`, `float`, `any`, open `object`, fixed-field records or general unions
such as `string | number` are included. `null` here is a nullable alternative,
not a standalone declared type. Missing is an internal optional-binding state,
not a type or an external value. `?` never implicitly adds nullability.

```text
Input::title: string;
Input::visible: boolean = true;
Input::price: number;
Input::tags: string[];
Input::labels: map<string>;
Input::notes: (string | null)[];
Input::optionalList: string[] | null;
Input::nullableValues: map<string | null>;
```

`T[] | null` makes the array itself nullable. `(T | null)[]` permits null
elements in a required array. Nested arrays/maps are checked recursively;
empty collections satisfy their declared element type. Whether literal
collection initializers are allowed remains a grammar decision.

Array indexing, map lookup, literal syntax, key ordering and collection helpers
are not approved by choosing these types. Fixed-field schemas remain postponed.

## Numeric model

`number` uses finite 64-bit floating-point precision, similar to JavaScript's
numeric model, **not JavaScript coercion or runtime semantics**. Decimal inputs
may round to the binary64 representation. Integer identity beyond 2^53-1 is
not guaranteed. Use strings for exact IDs, monetary amounts and other values
whose precision must be preserved until a separate exact-number contract exists.

Reject NaN, positive/negative infinity, and operations producing non-finite
results. Overflow is an error, not infinity. Finite underflow/rounding follow
binary64 precision; do not promise exact decimal arithmetic.

## Approved addition

`number + number` performs binary64 numeric addition with a finite-result
check. `string + string` concatenates strings. All other operand combinations,
including boolean, null and Missing, fail without coercion.
Both external values and function results are type-checked; a default or `??`
does not hide invalid data.

The [expression contract](expressions.md) fixes `+` above `??`, both
left-associative, with parentheses for grouping. Other arithmetic operators
remain outside the approved subset.

## Direct scalar interpolation

Strings are emitted through the reviewed HTML context encoder, not as raw HTML.
Booleans use lowercase `true`/`false`. Numbers use the shortest decimal
representation that round-trips to the same binary64 value, without locale,
currency or grouping. Negative zero is rendered as `0`.

The exact choice of fixed versus exponent notation, exponent normalization
and tie rules must be finalized with fixtures before H2; no particular
JavaScript formatter is promised. Simple settled examples are `0`, `1`, `1.5`,
`-2.5` and `false`.

Direct array/map interpolation fails; explicitly transform a collection to a
supported scalar through a reviewed function/helper. Null and optional Missing
produce empty text under the [Input contract](fox-language.md), without
bypassing restrictions on unsupported HTML interpolation contexts.

## Review and conformance

[Shared type cases](../contracts/types-v0.1.json) now exercise the real engine
for 25 representable cases. Three tagged NaN/infinity cases cannot cross the
JSON-value API and are explicitly excluded from engine execution, not counted
as successful runtime rejection. Tags are not an accepted `.fox` input format.
See [current evidence and limits](engine.md#executable-shared-contracts).

Pending contracts: remaining grammar/number notation, collection access,
concrete helper API/resource accounting and contextual HTML rendering.
The same accepted types must apply to static and dynamic rendering.
