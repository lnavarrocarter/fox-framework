# Executable engine contracts

Tracking: https://github.com/lnavarrocarter/fox-framework/issues/60
Parent #51; stacked on implementation PR #59. No merge or release.

Run shared Input/type/helper/expression cases through the real compiler,
evaluation and HTML plans. Turn qualitative resource scenarios into concrete
sources, limits and cooperating mock workloads. Preserve case IDs and semantic
expectations. Normalize historical diagnostic categories explicitly rather
than accepting arbitrary failures.

Observe resolved values/Missing states through the same private render pipeline,
without adding a public test-only API or evaluating a second implementation.
Parser grouping is checked against the actual AST. Immutable registry is a
compile-fail doctest. NaN/infinities cannot be supplied through serde_json::Value:
classify their boundary checks separately, not as engine executions.

Fail on unknown fixture shapes/behaviors, verify traces/resources/locations
where specified and include fixtures in the distributable source package.
Fix demonstrated deviations from approved rules. No new syntax/features.

Validation: fmt, strict Clippy, targeted/full tests, doctests, Python docs
checks, warning-free API/bilingual build, distributable tests and remote CI.

## Delivered evidence

The five fixture files retain all 109 IDs and every original expected
key/value; the source-limit scenario additionally asserts zero helper calls.
Classification: 104 real-engine cases, one actual parser AST case, one
separately executed compile-fail registry proof, and three explicitly
JSON-unrepresentable non-finite cases (not runtime conformance).

The harness demonstrated that `1e400` produced `invalid_number` instead of
`non_finite_number`. The lexer now validates JSON numeric grammar before
binary64 conversion. Focused regressions cover malformed grammar versus
signed overflow, large exponents, finite underflow, signed zero, maximum
finite and minimum positive subnormal values.

Local validation passed: formatting, strict all-target Clippy, 42 Rust tests,
two doctests, five Python documentation tests, 26 bilingual guide pages plus
warning-free rustdoc, the marketing example, package verification and all six
harness/regression tests inside the extracted crate. Workflows also exercise
the packaged harness and accept the stacked PR base `feat/h2-template-engine`.

No separate static/site or HTTP adapter was added or certified. Broader
language/HTML cases, fuzzing, independent security review and H2 completion
remain separate work.
