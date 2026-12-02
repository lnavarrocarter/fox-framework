# Bounded engine fuzzing

[Guide](index.md) | [Español](../es/fuzzing.md)

[Issue #68](https://github.com/lnavarrocarter/fox-framework/issues/68) adds
coverage-guided libFuzzer targets after the directed
[schema/boundary tests](engine.md). This is a short native smoke campaign,
not exhaustive conformance, a security certification or a performance benchmark.

## Targets and invariants

The unpublished [fuzz workspace](../../fuzz/Cargo.toml) depends on the real
engine with `default-features = false`. Its separate lockfile and nightly
toolchain do not change the main workspace's stable toolchain, production
dependencies or publishable package.

| Target | Mutated input | Executed behavior |
| --- | --- | --- |
| `compile` | Up to 16 KiB of UTF-8 `.fox`; invalid UTF-8 is filtered | Real parse/type/HTML compilation, then rendering when compilation succeeds |
| `render` | Up to 16 KiB of JSON with `data`, `bindings` and unsigned `mode` | A fixed reviewed template's real validation, calculations, helper, URL/HTML rendering and per-render controls |

Render JSON that cannot be decoded or lacks the harness envelope is filtered.
Valid envelopes may contain invalid engine values: those reach the real
validator and should produce diagnostics, not be silently replaced.
`mode % 6` selects normal limits, tighter logical input/output/work/depth,
or a pre-cancelled render. The only helper is a pure, typed, cooperative
test-only string echo; there is no HTTP/model/host-capability adapter.

Assertions check no panic/sanitizer failure, diagnostic spans within the
original UTF-8 source, bounded output, identical results for repeated renders,
and unchanged baseline results after failures or tighter controls on the same
plan. The render target also requires the valid baseline to succeed. They do
not implement a second evaluator or claim that arbitrary author HTML is safe.

## Reproduce on Linux x86_64

From the repository root, with the normal Rust prerequisites:

```sh
cargo install cargo-fuzz --version 0.13.2 --locked
(cd fuzz && rustup show)
python3 scripts/fuzz.py replay
python3 scripts/fuzz.py smoke
```

`fuzz/rust-toolchain.toml` pins nightly, rustfmt, Clippy and rust-src.
The [runner](../../scripts/fuzz.py) checks the CLI version, builds both targets
with AddressSanitizer and the standard library instrumented, and rejects
unexpected changes to either committed lockfile.

`replay` executes the six reviewed source seeds and eleven render envelopes
without mutation: **replay alone is not fuzzing**. `smoke` first replays those
seeds, then runs coverage-guided mutations with the
[dictionary](../../fuzz/fox.dict).

Per target, the campaign stops at 100,000 executions or approximately 20
seconds, whichever comes first. libFuzzer also receives a 5-second per-input
timeout and 1,024 MiB RSS threshold. The runner has separate process deadlines
and limits build jobs to two. These are test-process controls, not hard
production memory quotas, a native-code sandbox or real-time guarantees.
The test engine ceilings are source 16 KiB, logical input 64 KiB, output 32 KiB,
depth 32 and 200,000 work units.

## Evidence and failures

Generated logs, metadata, accumulated mutation corpus and failure artifacts
are kept under `target/fuzz-results`; the reviewed corpus stays unchanged.
Metadata records the source revision, dirty state, toolchain and campaign
settings. Re-running continues from the accumulated local mutation corpus.
CI starts from a fresh checkout and uploads `fox-engine-fuzz` even on failure.
Execution counts include filtered inputs and are **not counts of successful
compilations/renders**, distinct semantic cases or coverage percentages.

When a crash occurs, preserve its log and input, replay the artifact against
the same target/toolchain, minimize with `cargo fuzz tmin`, then add a focused
regression to the stable suite and corpus. Do not catch panics, weaken
invariants or discard failing inputs merely to obtain a green campaign.
For example, the built `compile` binary accepts a saved input file:

```sh
target/fuzz/x86_64-unknown-linux-gnu/release/compile target/fuzz-results/compile/artifacts/crash-REPLACE
```

The first local smoke completed without crashes or invariant failures.
That observation is bounded to its corpus, configuration and duration.
Long campaigns, other platforms/sanitizers, general helper ecosystems and
mobile/browser fuzzing remain outside this slice. No release/deployment or
complete H2 claim follows from a passing smoke.
