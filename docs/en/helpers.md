# Approved Rust helper contract

[Guide](index.md) | [Español](../es/helpers.md) | [Types](types.md)

**Historical H1 design snapshot.** Pending API/resource notes below record
the original review. The [engine guide](engine.md) describes the implemented
H2 registry and concrete API. Example helpers below are not shipped built-ins.

## Registration and identity

Application code explicitly registers helpers when constructing the engine.
The registry is immutable during compilation and renders. No automatic
discovery, replacement, late registration or overload dispatch occurs.
Changing registrations requires constructing a new engine.

Each registration declares a name, implementation version and typed signature.
Changing behavior, including behavior-affecting configuration, requires a new
version and a new engine. The same name cannot be registered twice, even with
different versions. A version identifies behavior; it is not a call argument.
The application is responsible for accurate version metadata: native code
identity and purity are not automatically proved by a version label.

Both simple and namespaced names are allowed:

```text
helpers.upper(inputs.title)
helpers.text.upper(inputs.title)
```

They resolve exactly to registered names `upper` and `text.upper`, respectively.
Namespaces are name segments, not host objects or JavaScript property lookups.
No dynamic name construction or lookup through render data is approved.
The full lexical identifier grammar remains pending.

## Signatures and values

Helpers have positional arguments and a declared return type, using the
[approved type palette](types.md). No overloads, variadic arguments, implicit
argument conversion or omitted arguments. A zero-argument helper is allowed.
Validate arity, every argument and the result, including nested collection
values and finite numbers. Unknown names and signature mismatches are errors,
not calls to a fallback implementation.

Illustrative signature, not registration syntax:

```text
text.echo @ version 1: (string) -> string
text.optional @ version 1: () -> string | null
```

Missing is not an argument or return type. Even a nullable argument does not
implicitly accept Missing; resolve it explicitly, for example with `?? null`.
A valid absence may be returned as null only when the return type is nullable.
The result remains subject to ordinary interpolation rules; a string helper
cannot bypass HTML encoding or return privileged raw HTML.

## Execution and purity

Helpers are synchronous, pure, bounded trusted Rust application code.
Given the same arguments and implementation version, they must produce the
same value or typed failure. No I/O, time, randomness, mutable globals, async
work or hidden per-request state. Do not mutate arguments, the registry or
render context; construct new results within budget. Prepare external data
outside evaluation. The concrete ownership/borrowing API remains pending.

Registration is **not sandboxing**. Rust native code can violate a declared
contract; the engine cannot prove that it never touches I/O or blocks. Do not
register untrusted plugins under this model. Third-party isolation needs a
separate design.

## Cooperative limits

Every helper must cooperate with a per-render execution budget, enforce
approved input/output limits and return an error on exhaustion. Checks must
precede work and allocations that could exceed the limit, rather than rely
only on validating the final result. The engine also validates values at the
call boundary.

The [approved resource policy](resources.md) defines engine ceilings,
independent render budgets, size-aware work accounting and cooperative
cancellation checks before calls and during long operations. Numerical units,
defaults, exact costs/checkpoint spacing and the concrete Rust context API
remain pending. A normal timeout cannot
force safe interruption of a synchronous native function that blocks or
ignores its budget. No forced preemption, memory isolation or hard wall-clock
guarantee is promised.

## Errors and evaluation

A helper failure stops the render with a typed diagnostic and source call-site
information. It is never converted to null, empty text or a fallback success.
`??` handles Missing/null values, not failures. In a short-circuited `??`, the
unselected helper call is not executed, though names and signatures must still
be valid.

HTTP integration must sanitize client-visible errors; paths, argument data and
native implementation details are not automatically safe to expose. Exact
error types and diagnostic formatting remain pending.

The [expression contract](expressions.md) defines calculation scheduling and
left-to-right argument evaluation, preserving `??` short-circuiting.
Memoization, registry fingerprints and cross-engine caching are not approved.
Never reuse another render's resolved inputs or request-specific state.

## Conformance and remaining work

[Shared helper cases](../contracts/helpers-v0.1.json) cover identity, signatures,
arguments/results, nullable values, failures, short-circuiting and exhausted
budgets. The H2 harness runs 19 engine cases; the immutable-registry case is a
separate compile-fail doctest. Mock metadata selects test-only Rust closures,
not shipped helpers or an external input format.
See [current evidence and limits](engine.md#executable-shared-contracts).

Remaining: resource values/exact accounting, concrete Rust ABI/context, version
metadata format, identifier
grammar, diagnostics and the set/semantics of built-ins. The same contract
applies to static compilation and dynamic rendering.
