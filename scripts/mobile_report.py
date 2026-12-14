"""Validate reviewed physical-phone reports against a clean-source artifact."""

import argparse
import json
from pathlib import Path
import re

from mobile_server import canonical, digest, load_verified

PLATFORMS = {"ios-safari": "iphone-safari", "android-chrome": "android-chrome"}
REQUIRED_CHECKS = frozenset({
    "asset-integrity-capability", "native-parity-unicode", "native-parity-escaped-empty",
    "native-parity-invalid-json", "native-parity-wrong-type", "native-parity-unsafe-url",
    "native-parity-raw-limit", "recovery",
    "native-contract-composition-errors-limits-cancellation", "host-cancel-recreate",
    "current-viewport-shell",
})
VERIFICATION = frozenset({
    "verified-against-loaded-manifest-not-authenticity", "unavailable-no-subtlecrypto",
})


class MobileReportError(ValueError):
    """A bounded diagnostic code, never report content or a filesystem path."""


def require(condition, code):
    if not condition:
        raise MobileReportError(code)


def sha256(value):
    return isinstance(value, str) and re.fullmatch(r"[a-f0-9]{64}", value) is not None


def commit(value):
    return isinstance(value, str) and re.fullmatch(r"[a-f0-9]{40}", value) is not None


def version_one(value):
    return type(value) is int and value == 1


def read_json(path, limit=65536):
    def object_pairs(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, "duplicate_evidence_key")
            result[key] = value
        return result

    try:
        with Path(path).open("rb") as file:
            data = file.read(limit + 1)
        require(len(data) <= limit, "evidence_too_large")
        value = json.loads(data, object_pairs_hook=object_pairs,
                           parse_constant=lambda _: require(False, "invalid_evidence"))
        require(isinstance(value, dict), "invalid_evidence")
        return value, digest(data)
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        raise MobileReportError("evidence_unreadable") from None


def validate_provenance(value, source_sha256):
    """Check caller-supplied clean Git provenance; this function never runs Git."""
    require(isinstance(value, dict) and version_one(value.get("schemaVersion")), "invalid_provenance")
    require(value.get("sourceState") == "clean", "source_not_clean")
    require(commit(value.get("sourceCommit")), "invalid_source_commit")
    require(value.get("sourceSha256") == source_sha256, "stale_source")
    return {key: value[key] for key in ("schemaVersion", "sourceState", "sourceCommit", "sourceSha256")}


def validate_reports(artifact_dir, reports, review_file, *, expected_commit, expected_source_sha256):
    """Return bounded reviewed evidence, or raise MobileReportError.

    reports maps exactly ios-safari/android-chrome to original downloaded files.
    expected_commit/source hash must come from the parent's independently checked
    clean commit, not from these reports. review_file records owner-reviewed
    SHA-256s separately. No function here can establish hardware authenticity.
    """
    require(commit(expected_commit) and sha256(expected_source_sha256), "invalid_expected_source")
    try:
        public = load_verified(artifact_dir)
        manifest = json.loads(public["/manifest.json"])
        require(version_one(manifest.get("reportSchemaVersion")), "invalid_artifact_schema")
        source_hash = digest(canonical(manifest["sourceFiles"]))
        require(source_hash == manifest.get("sourceSha256") == expected_source_sha256, "stale_source")
        provenance = validate_provenance(manifest.get("sourceProvenance"), source_hash)
        require(provenance["sourceCommit"] == expected_commit, "stale_commit")
    except MobileReportError:
        raise
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise MobileReportError("artifact_integrity_failed") from None
    require(isinstance(reports, dict) and set(reports) == set(PLATFORMS), "both_platforms_required")
    review, review_sha256 = read_json(review_file, 8192)
    require(version_one(review.get("schemaVersion"))
            and review.get("artifactId") == manifest["artifactId"]
            and review.get("sourceCommit") == expected_commit, "stale_review")
    entries = review.get("reviewedReports")
    require(isinstance(entries, dict) and set(entries) == set(PLATFORMS), "both_reviews_required")
    hashes = {}
    for platform, device in PLATFORMS.items():
        report, file_hash = read_json(reports[platform])
        hashes[platform] = file_hash
        entry = entries[platform]
        require(isinstance(entry, dict) and entry.get("reviewed") is True
                and entry.get("sha256") == file_hash, "report_not_reviewed")
        require(set(report) == {
            "schemaVersion", "issue", "acceptanceGate", "hardwareAttestation", "checks",
            "browserAssetVerification", "artifactId", "sourceSha256", "sourceCommit",
            "sourceState", "expectedAssetHashes", "automatedStatus", "elapsedMs", "operatorAttestation",
        }, "invalid_report_fields")
        require(version_one(report.get("schemaVersion")) and report.get("issue") == 81,
                "invalid_report_schema")
        require(report.get("artifactId") == manifest["artifactId"]
                and report.get("sourceSha256") == source_hash
                and report.get("sourceCommit") == expected_commit
                and report.get("sourceState") == "clean", "stale_report")
        expected_assets = {key: value["sha256"] for key, value in manifest["assets"].items()}
        require(report.get("expectedAssetHashes") == expected_assets, "stale_report_assets")
        require(report.get("acceptanceGate") == "pending-owner-review"
                and report.get("hardwareAttestation") == "not-inferred", "invalid_report_boundary")
        require(report.get("automatedStatus") == "pass", "automatic_checks_failed")
        checks = report.get("checks")
        require(isinstance(checks, list) and len(checks) == len(REQUIRED_CHECKS), "incomplete_checks")
        require(all(isinstance(check, dict) and set(check) == {"name", "status"}
                    and check.get("status") == "pass"
                    and isinstance(check.get("name"), str) for check in checks), "automatic_checks_failed")
        require({check["name"] for check in checks} == REQUIRED_CHECKS, "incomplete_checks")
        verification = report.get("browserAssetVerification")
        require(isinstance(verification, str) and verification in VERIFICATION,
                "invalid_asset_verification")
        elapsed = report.get("elapsedMs")
        require(type(elapsed) is int and 0 <= elapsed <= 300000, "invalid_elapsed_time")
        operator = report.get("operatorAttestation")
        require(isinstance(operator, dict) and operator.get("declaredDevice") == device,
                "wrong_physical_platform")
        require(set(operator) == {
            "declaredDevice", "physicalDevice", "touchInteraction", "softwareKeyboard",
            "portraitLandscape", "publicTextRendered", "osVersion", "browserVersion",
        }, "invalid_operator_fields")
        require(all(operator.get(key) is True for key in (
            "physicalDevice", "touchInteraction", "softwareKeyboard",
            "portraitLandscape", "publicTextRendered",
        )), "physical_manual_attestation_required")
        for key in ("osVersion", "browserVersion"):
            version = operator.get(key)
            require(version is None or (
                isinstance(version, str) and re.fullmatch(r"[0-9]{1,4}(?:\.[0-9]{1,4}){0,3}", version)
            ), "invalid_version")
    require(len(set(hashes.values())) == 2, "distinct_reports_required")
    return {
        "schemaVersion": 1, "accepted": True, "scope": "reviewed-mobile-evidence-only",
        "artifactId": manifest["artifactId"], "sourceCommit": expected_commit,
        "sourceSha256": source_hash, "reviewedReportSha256": hashes,
        "reviewFileSha256": review_sha256,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifact", type=Path, required=True)
    parser.add_argument("--expected-commit", required=True)
    parser.add_argument("--expected-source-sha256", required=True)
    parser.add_argument("--ios-report", type=Path, required=True)
    parser.add_argument("--android-report", type=Path, required=True)
    parser.add_argument("--reviews", type=Path, required=True)
    args = parser.parse_args()
    try:
        result = validate_reports(
            args.artifact, {"ios-safari": args.ios_report, "android-chrome": args.android_report},
            args.reviews, expected_commit=args.expected_commit,
            expected_source_sha256=args.expected_source_sha256,
        )
    except MobileReportError as error:
        print(json.dumps({"schemaVersion": 1, "accepted": False, "diagnostic": str(error)}))
        raise SystemExit(1) from None
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
