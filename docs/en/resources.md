# Approved resource policy

[Guide](index.md) | [Español](../es/resources.md) | [Helpers](helpers.md)

**Historical H1 design snapshot.** Pending numbers/API statements below record
the original policy review, not the current H2 implementation. Current defaults,
accounting and cooperative-control limitations are in the [engine guide](engine.md).
The policy applies to static and dynamic rendering.

## Engine ceilings and render isolation

Construct the engine with finite limits for source size, input data, output,
depth and work. These cover parsing/validation as well as evaluation and helper
work; preparation is not an unlimited phase outside the policy.

Each render has its own budget and consumption state. Render options may
request tighter limits, never exceed the engine ceilings. A request to increase
a ceiling is a configuration error, not silently clamped or accepted.
Consumption by one render must not consume or replenish another render's
budget. A shared immutable engine does not imply shared mutable render counters.

The policy does not yet specify numerical defaults, units for sizes/depth,
zero-limit semantics, configuration syntax or how compilation accounting
relates to reusable compiled documents. Such reuse must not bypass source,
validation or execution limits. Per-render budgets alone do not bound aggregate
process usage or concurrent renders.

## Work accounting

Work uses documented units, not only helper-call counts or elapsed time.
Traversing a collection must charge work according to its size; one helper
call is not permission for unlimited processing. Parsing, recursive type
validation, expression evaluation and helper input/output handling must be
covered by bounded accounting.

Helpers cooperate with the same render budget; entering a helper does not
create a fresh allowance. Check before work and allocations that could exceed
limits, including intermediate values, not only the final output.

The exact cost table, accounting boundaries and checkpoint spacing require
review and fixtures before implementation. This policy does not claim exact
CPU, heap or resident-memory accounting. Native helpers remain trusted
application code, not sandboxed plugins.

## Cancellation and deadlines

Check cancellation before each helper invocation and at checkpoints during
long operations. Observed cancellation stops rendering with a typed error;
do not continue invoking helpers or generating successful output.

A wall-clock deadline is an additional protection, not a substitute for work
accounting or a mechanism to forcibly interrupt synchronous Rust code.
Cancellation is cooperative: a helper that blocks or ignores checkpoints
cannot be safely preempted by an ordinary async timeout. No hard interruption
latency or real-time guarantee is promised.

Cancellation/deadline handles, clock ownership, propagation and exact
checkpoint frequency remain pending. An engine execution control does not
grant templates/helpers access to time or other host capabilities.

## Failure and diagnostics

Exhaustion stops the render with a typed diagnostic identifying the limiting
resource and source location when available. Diagnostics must not expose
arguments, secrets or native internals. Exact error identifiers and precedence
between simultaneous failures remain pending.

Do not truncate HTML, substitute null/empty text, or return partial output as
success. `??` does not recover from exhaustion or cancellation. The integration
must preserve this failure contract; HTTP mapping and atomic file publication
need their own design. This does not promise rollback of arbitrary external
side effects or approve streaming partial output.

## Conformance and remaining work

[Shared vectors](../contracts/resources-v0.1.json) now specify concrete source,
limits and cooperative mock workloads for 13 engine scenarios, preserving their
original IDs and invariants. They test ceilings, render-state independence,
accounting, cancellation and failure, not native-code isolation.
See [current evidence and limits](engine.md#executable-shared-contracts).

Before H2 implementation, review finite values, units, cost rules, compilation
accounting, cancellation mechanics, checkpoint spacing and diagnostic formats.
Validate engine behavior and trusted-helper cooperation in both modes; JSON
validation alone does not demonstrate enforcement or isolation.
