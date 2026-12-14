import copy
import unittest

import release_gate


class ReleaseGateTests(unittest.TestCase):
    def setUp(self):
        self.commit = "a" * 40
        self.rust = {"head_sha": self.commit, "status": "completed", "conclusion": "success",
                     "path": ".github/workflows/ci.yml"}
        self.docs = dict(self.rust, path=".github/workflows/docs.yml")
        self.jobs = [{"name": name, "conclusion": "success"}
                     for name in ("validate", "dependencies", "wasm", "fuzz")]
        self.docjobs = [{"name": "build", "conclusion": "success"},
                        {"name": "deploy", "conclusion": "skipped"}]
        self.artifacts = [{"name": name, "expired": False, "size_in_bytes": 100}
                          for name in ("fox-wasm-mvp", "fox-engine-fuzz",
                                       "fox-mobile-acceptance", "fox-dependency-audit")]
        self.pages = [{"name": "github-pages", "expired": False, "size_in_bytes": 100}]

    def validate(self):
        release_gate.validate_ci(self.commit, self.rust, self.docs, self.jobs,
                                 self.docjobs, self.artifacts, self.pages)

    def test_exact_ci_and_artifact_inventory_passes(self):
        self.validate()

    def test_stale_failed_or_missing_evidence_never_passes(self):
        for container, key, value in [
            (self.rust, "head_sha", "b" * 40), (self.docs, "conclusion", "failure"),
            (self.jobs[0], "conclusion", "skipped"), (self.docjobs[1], "conclusion", "success"),
            (self.artifacts[2], "expired", True), (self.jobs[1], "conclusion", "failure"),
            (self.pages[0], "size_in_bytes", 0),
        ]:
            old = container[key]
            container[key] = value
            with self.subTest(key=key, value=value), self.assertRaises(release_gate.GateError):
                self.validate()
            container[key] = old
        self.artifacts.pop()
        with self.assertRaises(release_gate.GateError):
            self.validate()

    def test_explicit_owner_acceptance_is_not_ci_or_publication_permission(self):
        review = {"format_version": 1, "source_commit": self.commit,
                  "scope": "selected-h5-h6", "publication_authorized": False}
        for name in ("compatibility", "security", "support_policy", "reference_apps"):
            review[name] = {"status": "accepted", "reference": "review record"}
        release_gate.validate_owner_review(review, self.commit)
        for key, value in [("format_version", True), ("source_commit", "b" * 40),
                           ("publication_authorized", True),
                           ("security", {"status": "pending", "reference": "not reviewed"})]:
            invalid = copy.deepcopy(review)
            invalid[key] = value
            with self.subTest(key=key), self.assertRaises(release_gate.GateError):
                release_gate.validate_owner_review(invalid, self.commit)


if __name__ == "__main__":
    unittest.main()
