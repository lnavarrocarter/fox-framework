# Physical mobile acceptance artifact (#81)

[Guide](index.md) | [Español](../es/mobile-acceptance.md)

Scope: **Safari on a real iPhone and Chrome on a real Android**, using the
shared Rust engine in a module Worker. Not native apps, WebViews, device
emulation, certification, publication or deployment. The owner has both phones.
See the [acceptance contract](mobile-h5-h7.md). H7 remains **pending** until
the owner reviews matching evidence from both physical devices.

## Produce the download

From the reviewed checkout, with the pinned Rust toolchain, WASM target,
Python 3.11+ and the exact `wasm-bindgen-cli` version from `Cargo.lock`
([setup](wasm.md)):

```sh
python3 scripts/mobile.py build
python3 -m unittest discover -s scripts -p test_mobile.py -v
CHROME_BIN=/usr/bin/chromium node scripts/mobile_smoke.mjs
```

The deliverables are `target/fox-mobile-acceptance.zip` and
`target/fox-mobile-acceptance.zip.sha256`. Transfer/download those files to the
owner's computer using the existing trusted file-transfer mechanism; this
command does **not** publish, listen or deploy. No server is left running by
the smoke test. Node 22+ is for automation only, not the phone or artifact server.

The default build has `sourceProvenance.sourceState: "unverified"` and no commit:
it is **smoke-only and rejected by the acceptance validator**, even if every
automatic check passes. The builder never runs Git or infers cleanliness.
After the parent independently verifies a clean commit, obtain its source
fingerprint with `python3 scripts/mobile.py source`. The parent supplies a JSON
provenance file (outside tracked sources, for example under `target/`):

```json
{
  "schemaVersion": 1,
  "sourceState": "clean",
  "sourceCommit": "FULL_40_CHARACTER_LOWERCASE_COMMIT",
  "sourceSha256": "SHA256_FROM_CLEAN_REVIEWED_SOURCE_SNAPSHOT"
}
```

Then run `python3 scripts/mobile.py build --provenance target/mobile-source.json`.
The hash must match the current build inputs and remain unchanged during the
build. This is an **external parent attestation**, not a claim that the builder
has independently checked Git. Never label a dirty snapshot clean.

The ZIP contains only reviewed public runtime assets, generated native reference
fixtures, manifest hashes, `RUN.txt` (English/Spanish) and a standalone Python
server. It excludes the checkout, Cargo configuration, database, credentials,
source files other than necessary public JavaScript/template assets, and browser
profiles/reports. No external CDN, provider or framework dependency is added.

The builder runs the real native adapter for Unicode/escaping/empty features,
invalid JSON, wrong types, rejected URLs and a raw-input limit. It builds the
real WASM, exports the native contract through an existing-API example, and
includes the native composition proof (contracts, typed errors, shared limits,
cooperative cancellation and recovery). A source change during the build aborts;
rerun from a stable checkout.

The manifest records schema version, source-file SHA-256s and aggregate source
hash, compiler/binding versions, each public asset's byte size/SHA-256 and server
hash. `artifactId` is SHA-256 of canonical manifest JSON without that field.
Local checkout/toolchain-home paths are remapped out of compiled assets and
checked for leaks. ZIP paths/order/metadata are fixed; identical inputs/tools
produce the same ZIP (repeat-build checked locally, not cross-platform certified).
Checksums bind evidence, **not authenticity**: distribute the ZIP checksum through
a trusted channel and compare it with the owner's reviewed copy.

## Run only on the owner's equipment

Check the ZIP before extraction:

```sh
sha256sum -c fox-mobile-acceptance.zip.sha256
unzip fox-mobile-acceptance.zip
cd fox-mobile-acceptance
python3 serve.py --verify-only
```

The owner may first use `python3 serve.py` and open
`http://127.0.0.1:8000/` for desktop harness checks. For the actual phones,
**on the owner's computer only**, explicitly enable their trusted LAN:

```sh
python3 serve.py --bind 0.0.0.0 --port 8000
```

Open `http://OWNER_COMPUTER_LAN_ADDRESS:8000/` in iPhone Safari and Android
Chrome, on the same trusted local network. Restrict any firewall exception to
that network; do not enable router forwarding or a public tunnel. Stop with
Ctrl-C. No listener/LAN/public deployment is required or authorized in the
development environment. `file://` cannot run the module Worker.

The server verifies the manifest, itself and **all** public bytes before binding,
serves only that in-memory allowlist, and has no listing, upload, API or
checkout-relative fallback. It does not log requests/IPs. Use it for this
bounded local test, not as a production or untrusted-network server.

Ordinary LAN HTTP often has no `crypto.subtle`. The harness still runs and
records `unavailable-no-subtlecrypto`, not fabricated verification. Where
available it hashes separately fetched asset bytes against the fetched manifest;
this is not independent authenticity, proof against a malicious server, or proof
that every executed fetch was identical. The immutable verified Python server
provides the local served-byte check. Do not equate transport integrity with
physical-device evidence.

## Run and return two reports

On **each phone**:

1. Tap **Run automatic checks**. Confirm every check passes. These exercise
   real Rust WASM Worker startup, exact native HTML/contract parity,
   Unicode/escaping, invalid input/errors, limits and recovery, native
   composition parity, host terminate/recreate, and current viewport shell fit.
   Host termination is not a same-thread message interrupting synchronous WASM.
2. With touch, focus the public text field and open the software keyboard.
   Type exactly `Fox é 🦊`; tap **Render**; confirm the preview heading.
   Arbitrary/private text is never rendered or included in the report.
3. Check portrait **and** landscape. Controls and preview must be readable,
   scrollable and operable without horizontal overflow or trapped focus.
   Automatic shell measurements do not certify rendered output or interaction.
4. Explicitly select the physical phone/browser. Enter numeric OS/browser
   versions only, and check the separate physical-device, touch, software-keyboard and
   orientation declarations only if actually performed successfully.
5. Download the JSON report using the phone's download/share controls. Keep the
   two files separate; return both with the ZIP checksum. If Safari presents
   JSON instead of saving it, use its share/save-to-files control.

Re-running resets operator selections and requires repeating manual checks.
Do not substitute desktop automation for an operator declaration. A report
does not prove the declaration is true; the owner must review it separately.

## Evidence and gate

Report schema v1 includes artifact/source/expected asset hashes, bounded named
pass/fail checks and generic failure codes, total elapsed milliseconds, asset
verification capability/result, and a **separate** operator declaration. It
does not record raw UA, IPs, hardware identifiers, device names, arbitrary text,
HTML, browsing content, credentials, or raw exception/console details. Numeric
versions are optional; invalid version text becomes `null`. No report is uploaded.

`acceptanceGate` always remains `pending-owner-review`; no UA, viewport or green
test can make it pass. `target/mobile-desktop-smoke.json` is explicitly desktop
harness evidence, not a physical-device report. The smoke reuses the shared CDP
readiness helper, runs desktop/portrait/landscape shell checks plus native-parity
output layout, failed-start recovery, and missing SubtleCrypto without claiming
a real LAN or phone test.

The owner must compare both reports' artifact/source/asset identities with the
reviewed archive, inspect every automated result and each physical/manual
declaration, and record review separately. Missing, stale, failed or unreviewed
evidence keeps H7 pending. Neither memory profiling, minimum hardware support,
all Safari/Chrome versions nor app-store readiness is established by this test.

## Reusable parent gate validator

Use `scripts/mobile_report.py`, not a second implementation of these rules.
API (with `scripts` on Python's module search path):

```python
validate_reports(
    artifact_dir, {"ios-safari": ios_path, "android-chrome": android_path},
    review_file, expected_commit=clean_commit,
    expected_source_sha256=clean_source_hash,
)
```

It returns bounded reviewed-evidence metadata including both original report
file SHA-256s and the review file SHA-256; failure raises `MobileReportError`
with a generic diagnostic code. It establishes reviewed mobile evidence, not
the whole H7 gate or independent hardware truth.

Report v1 uses `sourceCommit`, `sourceState`, `artifactId`, `sourceSha256`,
`expectedAssetHashes`, `automatedStatus` and `checks` (`name`/`status`).
Required check names are exported as `mobile_report.REQUIRED_CHECKS`.
`operatorAttestation` has `declaredDevice` (`iphone-safari` or `android-chrome`),
separate booleans `physicalDevice`, `touchInteraction`, `softwareKeyboard`,
`portraitLandscape`, `publicTextRendered`, and nullable numeric strings
`osVersion`/`browserVersion`. The gate requires every boolean to be exactly true;
report downloads do not check them automatically. Other bounded fields are
`issue: 81`, `elapsedMs`, `hardwareAttestation: "not-inferred"`,
`browserAssetVerification` and `acceptanceGate: "pending-owner-review"`.

The **separate owner review file** has this v1 shape:

```json
{
  "schemaVersion": 1,
  "artifactId": "REVIEWED_ARTIFACT_ID",
  "sourceCommit": "FULL_40_CHARACTER_LOWERCASE_COMMIT",
  "reviewedReports": {
    "ios-safari": {"sha256": "ORIGINAL_IPHONE_REPORT_FILE_SHA256", "reviewed": true},
    "android-chrome": {"sha256": "ORIGINAL_ANDROID_REPORT_FILE_SHA256", "reviewed": true}
  }
}
```

These are hashes of the **original downloaded bytes**, not reserialized JSON.
Do not generate positive review declarations automatically from passing checks.

```sh
python3 scripts/mobile_report.py \
  --artifact target/mobile-acceptance \
  --expected-commit "$CLEAN_COMMIT" \
  --expected-source-sha256 "$CLEAN_SOURCE_SHA256" \
  --ios-report "$IPHONE_REPORT" --android-report "$ANDROID_REPORT" \
  --reviews "$OWNER_REVIEW"
```

CLI output is JSON (`accepted`, schema version, identities/reviewed hashes or a
generic diagnostic); exit 0 accepts the evidence, exit 1 rejects it. The expected
commit/hash must come from the parent's independently checked clean snapshot,
not be copied from untrusted reports. The validator rejects unverified/dirty or
stale provenance, mismatched source/commit/assets, missing/failed checks,
wrong platforms, absent physical/touch/software-keyboard/orientation/public-text
attestations, extra private metadata and missing or hash-mismatched owner review.
Unavailable browser SubtleCrypto is allowed and remains explicitly unavailable;
it is never transformed into successful browser verification.
