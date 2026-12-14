# H1/H2 stack consolidation review

[Guide](index.md) | [Español](../es/stack-review.md)

## Scope and decision

Functional and contract review for
[#70](https://github.com/lnavarrocarter/fox-framework/issues/70), before H3
composition. The reviewed implementation is the accumulated tree at
`210b82e84e26dac71c25aaa5d00e4cb430b5e5be`, not the historical default branch.
Consolidation changes documentation, CI branch coverage and offline CLI test
resolution, not engine capabilities or generated application behavior.

The owner approved shared-engine composition for static/HTTP/WASM adapters and
**preparing and reviewing PRs without merging**. That does not approve a grammar,
publication, a release, legacy parity or real-device compatibility. Detailed
H3/H4 contracts require their own review; they are not implemented by #70.

One offline-test reproducibility defect was confirmed and fixed below; no new
production-code regression was confirmed in the examined paths.
This is not exhaustive proof, an independent
security audit, a mobile acceptance test or approval to mark H2 complete.

## Pinned stack

| PR | Reviewed head | Base |
| --- | --- | --- |
| #44 | `252597cff73fb64c9eb799a0f9c1f8c98f8dfc46` | `main` |
| #57 | `51b738351f8459a8e3dde0b668f2757301762c74` | #44 |
| #59 | `ed03be1c07b5133febadb970df9bcbfbfec292ab` | #57 |
| #61 | `fe9a7eaf1f8b830077a3e215d700c3ccc2da76da` | #59 |
| #64 | `7b83dc913ecf69df68c0e76ff0ae20e5355cea5e` | #61 |
| #66 | `1ef736afb9e6480ce431863d3eac2718a79b2f8a` | #64 |
| #67 | `3f7c24f4343c7d8fa072b87e179f28d84b0ac3c9` | #66 |
| #69 | `210b82e84e26dac71c25aaa5d00e4cb430b5e5be` | #67 |

`main` was inspected at `fd888a62bd762a986094cfb9b9ca9a216034a3c0`.
Its TypeScript tree, including `package.json`, `packages`, `tsfox` and `website`,
remains in Git history. Replacement in #44 is deliberate, not source/API
compatibility. Preserved history is not a maintained TypeScript distribution.

## Contract and implementation trace

| Area | Evidence and conclusion |
| --- | --- |
| Default HTTP/CLI | `src/app.rs:41`, `:85`, `:114`; `src/router.rs:123`; `src/bin/fox.rs:27`. Independent apps, exact routes, method handling, literal precedence and no automatic `/api` prefix remain explicit. `fox new` creates a Rust HTTP app without overwriting an existing directory. |
| Lifecycle and boundaries | `src/server.rs:36`, `src/request.rs:39`, `:44`, `tests/http.rs`. Header and body/handler deadlines are separate; body/connections/drain are bounded. Peer identity is the TCP peer, not forwarding headers. JSON decoding requires a JSON media type; it is not application-level validation. |
| Types and inputs | `src/template/schema.rs:81`, `:110`, `src/template/mod.rs:158`, `:281`. Closed nonrecursive records, optional versus nullable, finite binary64 and independent render budgets match the implemented contract. Bindings/defaults are validated before native helper calls. |
| Expressions and helpers | `src/template/analyze.rs`, `src/template/eval.rs`. Static checks include skipped branches, dependency cycles and helper signatures. Runtime coalescing short-circuits; helper failures are sanitized. Trusted helpers remain responsible for purity/cooperation, with no panic or native-effect isolation. |
| HTML | `src/template/html.rs`. HTML5 planning, contextual encoding and assembled dynamic URL checks remain shared. Unsupported contexts fail rather than offering raw HTML interpolation. Author HTML is trusted, not sanitized. |
| Export and fixtures | `src/template/mod.rs:377`, `src/template/conformance.rs`, `tests/template.rs:569`. Exported draft-2020-12 structure is checked independently. URL policy, indices, arithmetic, Missing and budgets are engine semantics, not promises made by JSON Schema. |
| Portability and package | `Cargo.toml`, `src/lib.rs`, `Dockerfile`, CI. HTTP/CLI remain behind default `server`; the core does not acquire filesystem/network/model access. The crate includes its conformance fixtures. Docker copies both workspace crates and declared test targets before building. |
| Browser adapter | `crates/fox-wasm-demo`, `examples/wasm`, `scripts/test_wasm.mjs`. Actual `.fox`/WASM rendering, native equality, isolated preview, stale-response rejection, Worker termination/recreation and bounded profile cleanup are exercised. The schema is fixed and unpublished, not a generic site runtime. |

The 109 historical vectors are still classified as **104 engine executions,
one parser-AST check, one compile-fail registry proof and three JSON-unrepresentable
values**. Reexecuting tests with other features or from the package is not
additional unique coverage. [Boundary tests](engine.md) exercise schema/runtime
coherence and failure recovery without weakening the original vectors.

## Expected gaps, not completed features

The [language draft](fox-language.md) is historical. The [engine guide](engine.md)
identifies what actually works; composition, slots, iteration and a real site
builder are absent at this reviewed head. They need a separately reviewed
shared-engine contract, not an adapter that concatenates unvalidated HTML.

The Python/rustdoc website is a content/design prototype, not approved for
publication and not a Fox-rendered site. A 390px Chromium viewport is not
Android/iOS/Safari/WebView/native-app acceptance. The
[bounded fuzz smoke](fuzzing.md) is not exhaustive coverage or certification.
Logical JSON/output budgets are not heap or WASM linear-memory limits.
Cooperative cancellation is not forced interruption of arbitrary native code.

H4 still needs renderer integration, typed validation, confined static files,
CORS, bounded rate limiting, OpenAPI and observability. Existing middleware
does not supply these automatically. Transport/parser/body/deadline errors
can occur outside the application middleware pipeline.

## Verification gate

The first consolidation CI run,
[#46933766933](https://github.com/lnavarrocarter/fox-framework/actions/runs/46933766933),
failed at `tests/cli.rs:64` on head
`2299c01364c094b0ca8df93da73238e51409a628`. A new scaffold had no lockfile;
`cargo check --offline` tried fresh dependency resolution, but the cached
`pin-project-lite 0.2.18` had been yanked. The workspace itself still correctly
builds that previously locked version.

Refreshing only registry metadata reproduced the CI failure locally without
changing `Cargo.lock`:

```sh
cargo update --dry-run --package pin-project-lite
cargo test --locked --test cli
```

The existing integration test now seeds **only its temporary generated project**
with the workspace lock before offline checking. Cargo still checks the actual
generated manifest and application; no dependency substitution, online retry,
ignored failure or generator behavior change. This validates compilation with
the dependency graph actually cached/validated by the workspace, not a clean
online resolution against a mutable registry. Root and fuzz locks stay unchanged.
The same test failed before this change and passes afterward with refreshed
metadata. Real newly generated applications still resolve their own dependencies
on their first normal Cargo build.

Run the existing CI suite on the consolidation PR head: formatting, Clippy,
workspace/core-only tests, doctests, authoring example, packaged/extracted
conformance, Docker, WASM/Chromium, fuzz replay/smoke and bilingual docs.
Both workflows now recognize the #69 base and consolidation branch so stacked
PRs cannot silently miss those jobs.

Exact-head run IDs, counts, artifacts and any failures belong in #70 and the
consolidation PR after execution. This report does not turn an earlier green
run into evidence for a newer head. Local Docker access was denied by the
shared host; the existing CI Docker build must supply that evidence.

## Integration order and remaining decisions

If separately authorized later, integrate bottom-up in the table order,
followed by the consolidation PR. Recheck each head/base, required checks and
diff after every integration; no merge strategy or history rewrite is
authorized here. Changes to a reviewed head invalidate its exact-head evidence.

H3 implementation follows #70 plus approval of composition/site semantics.
H4 adapters can proceed alongside H3 after their own contract and #70; both
consume the same engine, not parallel template languages. Their acceptance
must include a real reference website and end-to-end web/API examples.

H5/H6 ecosystem parity and H7 release remain separate work. The website,
crate, mobile support and migration are not declared ready for publication.
