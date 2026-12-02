"""Focused integrity and serving regressions; no persistent listener."""

import http.client
import json
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import unittest
from http.server import ThreadingHTTPServer

from mobile_server import canonical, digest, handler, load_verified
from mobile_report import MobileReportError, PLATFORMS, REQUIRED_CHECKS, validate_reports
from website import rewrite_guide_links

ROOT = Path(__file__).resolve().parent.parent


class MobileArtifactTests(unittest.TestCase):
    def setUp(self):
        self.root = ROOT / "target/mobile-test-work"
        self.root.mkdir(parents=True, exist_ok=False)
        (self.root / "index.html").write_bytes(b"public fixture")
        (self.root / "serve.py").write_bytes(b"server fixture")
        self.manifest = {
            "schemaVersion": 1, "serverSha256": digest(b"server fixture"),
            "assets": {"index.html": {"bytes": 14, "sha256": digest(b"public fixture")}},
        }
        self.write_manifest()

    def tearDown(self):
        shutil.rmtree(self.root)

    def write_manifest(self):
        self.manifest.pop("artifactId", None)
        self.manifest["artifactId"] = digest(canonical(self.manifest))
        (self.root / "manifest.json").write_bytes(canonical(self.manifest))

    def test_mobile_guide_links_rewrite_to_published_html(self):
        for language in ("en", "es"):
            for name in ("wasm", "mobile-acceptance"):
                with self.subTest(language=language, guide=name):
                    source = ROOT / "docs" / language / (name + ".md")
                    rewritten = rewrite_guide_links(
                        ROOT, source, f"/{language}/{name}.html",
                        source.read_text(encoding="utf-8"), "a" * 40,
                    )
                    self.assertNotRegex(rewritten, r"\]\([^)\s]*\.md(?:[?#][^)]*)?\)")
                    if name == "wasm":
                        self.assertIn("](mobile-acceptance.html)", rewritten)

    def evidence(self):
        self.commit = "a" * 40
        source_files = {"src/public-fixture.rs": "b" * 64}
        self.source_hash = digest(canonical(source_files))
        self.manifest.update({
            "reportSchemaVersion": 1, "sourceFiles": source_files,
            "sourceSha256": self.source_hash,
            "sourceProvenance": {"schemaVersion": 1, "sourceState": "clean",
                                 "sourceCommit": self.commit, "sourceSha256": self.source_hash},
        })
        self.write_manifest()
        self.reports = {}
        self.report_data = {}
        for platform, device in PLATFORMS.items():
            # Synthetic unit fixtures, never physical-device evidence.
            self.report_data[platform] = {
                "schemaVersion": 1, "issue": 81, "artifactId": self.manifest["artifactId"],
                "sourceCommit": self.commit, "sourceState": "clean",
                "sourceSha256": self.source_hash,
                "acceptanceGate": "pending-owner-review", "hardwareAttestation": "not-inferred",
                "expectedAssetHashes": {"index.html": self.manifest["assets"]["index.html"]["sha256"]},
                "checks": [{"name": name, "status": "pass"} for name in sorted(REQUIRED_CHECKS)],
                "automatedStatus": "pass", "elapsedMs": 1234,
                "browserAssetVerification": "unavailable-no-subtlecrypto",
                "operatorAttestation": {
                    "declaredDevice": device, "physicalDevice": True, "touchInteraction": True,
                    "softwareKeyboard": True, "portraitLandscape": True, "publicTextRendered": True,
                    "osVersion": "18.1", "browserVersion": "130.0",
                },
            }
            self.reports[platform] = self.root / (platform + ".json")
        self.review_file = self.root / "review.json"
        self.write_evidence()

    def write_evidence(self):
        entries = {}
        for platform, report in self.report_data.items():
            raw = canonical(report)
            self.reports[platform].write_bytes(raw)
            entries[platform] = {"sha256": digest(raw), "reviewed": True}
        self.review_file.write_bytes(canonical({
            "schemaVersion": 1, "artifactId": self.manifest["artifactId"],
            "sourceCommit": self.commit, "reviewedReports": entries,
        }))

    def validate(self, **overrides):
        arguments = {"expected_commit": self.commit, "expected_source_sha256": self.source_hash}
        arguments.update(overrides)
        return validate_reports(self.root, self.reports, self.review_file, **arguments)

    def test_reviewed_evidence_requires_exact_source_and_original_file_hashes(self):
        self.evidence()
        result = self.validate()
        self.assertTrue(result["accepted"])
        self.assertEqual(result["reviewedReportSha256"]["ios-safari"],
                         digest(self.reports["ios-safari"].read_bytes()))
        command = [
            sys.executable, str(ROOT / "scripts/mobile_report.py"),
            "--artifact", str(self.root), "--expected-commit", self.commit,
            "--expected-source-sha256", self.source_hash,
            "--ios-report", str(self.reports["ios-safari"]),
            "--android-report", str(self.reports["android-chrome"]),
            "--reviews", str(self.review_file),
        ]
        cli = subprocess.run(command, check=True, capture_output=True, text=True)
        self.assertEqual(json.loads(cli.stdout), result)
        with self.assertRaisesRegex(MobileReportError, "stale_commit"):
            self.validate(expected_commit="c" * 40)
        with self.assertRaisesRegex(MobileReportError, "stale_source"):
            self.validate(expected_source_sha256="d" * 64)
        self.reports["ios-safari"].write_bytes(self.reports["ios-safari"].read_bytes() + b"\n")
        with self.assertRaisesRegex(MobileReportError, "report_not_reviewed"):
            self.validate()
        cli = subprocess.run(command, check=False, capture_output=True, text=True)
        self.assertEqual(cli.returncode, 1)
        self.assertEqual(json.loads(cli.stdout)["diagnostic"], "report_not_reviewed")
        self.assertEqual(cli.stderr, "")

    def test_unverified_source_and_desktop_declarations_cannot_pass(self):
        for state in ("unverified", "dirty"):
            self.evidence()
            self.manifest["sourceProvenance"]["sourceState"] = state
            self.write_manifest()
            with self.assertRaisesRegex(MobileReportError, "source_not_clean"):
                self.validate()
        for key in ("physicalDevice", "touchInteraction", "softwareKeyboard",
                    "portraitLandscape", "publicTextRendered"):
            with self.subTest(key=key):
                self.evidence()
                self.report_data["ios-safari"]["operatorAttestation"][key] = False
                self.write_evidence()
                with self.assertRaisesRegex(MobileReportError, "physical_manual_attestation_required"):
                    self.validate()

    def test_wrong_platform_incomplete_checks_stale_assets_and_private_metadata_rejected(self):
        mutations = [
            (lambda r: r["operatorAttestation"].update(declaredDevice="android-chrome"), "wrong_physical_platform"),
            (lambda r: r["checks"].pop(), "incomplete_checks"),
            (lambda r: r.update(expectedAssetHashes={}), "stale_report_assets"),
            (lambda r: r.update(sourceCommit="e" * 40), "stale_report"),
            (lambda r: r.update(userAgent="must not be accepted"), "invalid_report_fields"),
            (lambda r: r.update(browserAssetVerification=[]), "invalid_asset_verification"),
        ]
        for mutation, code in mutations:
            with self.subTest(code=code):
                self.evidence()
                mutation(self.report_data["ios-safari"])
                self.write_evidence()
                with self.assertRaisesRegex(MobileReportError, code):
                    self.validate()

    def test_tampering_and_manifest_mutation_fail_closed(self):
        (self.root / "index.html").write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "integrity"):
            load_verified(self.root)
        (self.root / "index.html").write_bytes(b"public fixture")
        self.manifest["scope"] = "modified without updating identity"
        (self.root / "manifest.json").write_text(json.dumps(self.manifest))
        with self.assertRaisesRegex(ValueError, "identity"):
            load_verified(self.root)

    def test_manifest_cannot_advertise_traversal_or_symlink(self):
        self.manifest["assets"]["../secret.json"] = self.manifest["assets"]["index.html"]
        self.write_manifest()
        with self.assertRaisesRegex(ValueError, "name"):
            load_verified(self.root)
        del self.manifest["assets"]["../secret.json"]
        self.write_manifest()
        (self.root / "index.html").unlink()
        (self.root / "index.html").symlink_to("serve.py")
        with self.assertRaisesRegex(ValueError, "Symlinks"):
            load_verified(self.root)

    def test_only_verified_allowlisted_bytes_are_served(self):
        public = load_verified(self.root)
        (self.root / "index.html").write_bytes(b"changed after verification")
        (self.root / "private.json").write_bytes(b"must not be served")
        with ThreadingHTTPServer(("127.0.0.1", 0), handler(public)) as server:
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            try:
                connection = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=2)
                for path in ("/", "/index.html", "/manifest.json"):
                    connection.request("GET", path)
                    response = connection.getresponse()
                    self.assertEqual(response.status, 200)
                    if path != "/manifest.json":
                        self.assertEqual(response.read(), b"public fixture")
                    else:
                        response.read()
                for path in ("/serve.py", "/private.json", "/pkg/", "/../Cargo.toml",
                             "/%2e%2e/Cargo.toml", "/index.html?secret=value"):
                    connection.request("GET", path)
                    response = connection.getresponse()
                    self.assertEqual(response.status, 404, path)
                    response.read()
                connection.request("POST", "/")
                response = connection.getresponse()
                self.assertEqual(response.status, 501)
                response.read()
                connection.close()
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
