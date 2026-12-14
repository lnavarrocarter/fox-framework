# Support and H7 evidence policy

[Guide](index.md) | [Español](../es/release-readiness.md)

Fox remains `2.0.0-alpha.1`, unmerged and unpublished. H7 preparation does not
authorize a stable version, merge, package publication, deployment or store
submission. The first selected scope is the [mobile/H5/H6 contract](mobile-h5-h7.md),
not compatibility with every historical 1.x adapter.

## Supported and deferred boundaries

The pinned Rust toolchain is the build/test baseline; core-only WASM is a
separate target. Optional native `auth`, `streaming` and `ai` do not become
capabilities of a template or the browser engine. SQLite is the first identity
and data adapter; OpenAI-compatible typed data is the first model integration.
Other providers/databases, autonomous tools, cache/events/plugins, TLS/HTTP2,
native mobile widgets, stores and deployment remain outside this selected scope.

No minimum iOS/Android/browser version or performance/SLA is promised before
real evidence. Report actually tested versions, not an inferred support range.
Read [mobile acceptance](mobile-acceptance.md), [auth](auth.md),
[realtime](realtime.md), [AI](ai.md), and the [migration matrix](migration.md).
Breaking alpha changes must be documented. Published stable maintenance windows
and deprecation guarantees require a separate owner-approved release policy.

## Evidence gate

`scripts/release_gate.py` is a read-only evidence checker, not a release command.
Without required inputs it prints `pending`, exits3, and never declares success.
It requires:

- Exact source commit and independently obtained source SHA256 from the trusted
  CI provenance, not a digest copied from an untrusted browser report. On pull
  requests the mobile job checks out the PR head commit, not GitHub's synthetic
  merge commit, so its provenance matches the run's `head_sha`.
- Both physical mobile reports, matching clean artifact/source/assets, separate
  touch/keyboard/orientation attestations and reviewed original report hashes.
- Explicit owner review records for compatibility, security, support policy
  and reference applications at that same commit.
- Actual GitHub Rust/docs run metadata, required successful jobs, skipped
  deployment, and unexpired WASM/fuzz/mobile/dependency-audit/Pages artifacts.

```sh
python3 scripts/release_gate.py
python3 scripts/release_gate.py --commit "$COMMIT" --source-sha256 "$SOURCE_SHA256" \
  --artifact "$ARTIFACT" --ios-report "$IPHONE" --android-report "$ANDROID" \
  --mobile-reviews "$MOBILE_REVIEWS" --owner-review "$OWNER_REVIEW" \
  --rust-run "$RUST_RUN" --docs-run "$DOCS_RUN"
```

The first invocation intentionally exits nonzero. Owner review JSON uses
`format_version: 1`, `source_commit`, `scope: "selected-h5-h6"`,
`publication_authorized: false`, and objects named `compatibility`, `security`,
`support_policy`, `reference_apps`, each with `status: "accepted"` and an
explicit review `reference`. These are accountable human review records, not
cryptographic reviewer-identity or hardware attestation. Do not manufacture
acceptance just to make the checker pass.

Source changes invalidate the old evidence. A successful check only means the
selected evidence is complete; it still performs no publication. Code review,
negative tests, bounded fuzzing and dependency checks are useful evidence,
not a security certification or proof of complete legacy migration.
