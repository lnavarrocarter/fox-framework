#!/usr/bin/env python3
"""Check selected H7 evidence without merging, changing versions, or publishing."""

import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

from mobile_report import MobileReportError, validate_reports


class GateError(ValueError):
    """Missing, stale, failed, or invalid release-readiness evidence."""


def require(condition, message):
    if not condition:
        raise GateError(message)


def validate_ci(commit, rust, docs, rust_jobs, docs_jobs, rust_artifacts, docs_artifacts):
    """Validate actual GitHub API records, not a local success boolean."""
    for run, workflow in [(rust, "ci.yml"), (docs, "docs.yml")]:
        require(run.get("head_sha") == commit, f"{workflow}: stale source commit")
        require(run.get("status") == "completed" and run.get("conclusion") == "success",
                f"{workflow}: run not successfully completed")
        require(run.get("path") == f".github/workflows/{workflow}",
                f"{workflow}: unexpected workflow")
    for name in ("validate", "dependencies", "wasm", "fuzz"):
        matching = [job for job in rust_jobs if job.get("name") == name]
        require(len(matching) == 1 and matching[0].get("conclusion") == "success",
                f"Rust job {name}: missing or failed")
    for name, conclusion in (("build", "success"), ("deploy", "skipped")):
        matching = [job for job in docs_jobs if job.get("name") == name]
        require(len(matching) == 1 and matching[0].get("conclusion") == conclusion,
                f"documentation job {name}: expected {conclusion}")
    for artifacts, names in [
        (rust_artifacts, ("fox-wasm-mvp", "fox-engine-fuzz", "fox-mobile-acceptance",
                          "fox-dependency-audit")),
        (docs_artifacts, ("github-pages",)),
    ]:
        for name in names:
            matching = [item for item in artifacts if item.get("name") == name]
            require(len(matching) == 1 and matching[0].get("expired") is False
                    and type(matching[0].get("size_in_bytes")) is int
                    and matching[0]["size_in_bytes"] > 0, f"artifact {name}: missing or expired")


def validate_owner_review(review, commit):
    """Require explicit human review records; do not infer acceptance from green CI."""
    require(type(review) is dict and type(review.get("format_version")) is int
            and review["format_version"] == 1, "invalid owner review format")
    require(review.get("source_commit") == commit, "owner review: stale source commit")
    require(review.get("scope") == "selected-h5-h6", "owner review: unexpected release scope")
    for name in ("compatibility", "security", "support_policy", "reference_apps"):
        record = review.get(name)
        require(type(record) is dict and record.get("status") == "accepted"
                and type(record.get("reference")) is str
                and 1 <= len(record["reference"]) <= 2048,
                f"owner review {name}: missing acceptance/reference")
    require(review.get("publication_authorized") is False,
            "this gate never authorizes publication")


def read_record(path):
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 1024 * 1024,
            "review record must be a regular file up to 1 MiB")
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (UnicodeError, json.JSONDecodeError) as error:
        raise GateError("invalid review JSON") from error


def github(repo, endpoint):
    try:
        process = subprocess.run(
            ["gh", "api", f"repos/{repo}/{endpoint}"], capture_output=True,
            text=True, timeout=60, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise GateError("cannot retrieve GitHub evidence") from error
    require(process.returncode == 0, "cannot retrieve GitHub evidence")
    require(len(process.stdout) <= 2 * 1024 * 1024, "GitHub evidence exceeds limit")
    try:
        record = json.loads(process.stdout)
    except json.JSONDecodeError as error:
        raise GateError("invalid GitHub evidence") from error
    require(type(record) is dict, "invalid GitHub evidence envelope")
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default="lnavarrocarter/fox-framework")
    parser.add_argument("--commit")
    parser.add_argument("--source-sha256")
    parser.add_argument("--artifact")
    parser.add_argument("--ios-report")
    parser.add_argument("--android-report")
    parser.add_argument("--mobile-reviews")
    parser.add_argument("--owner-review")
    parser.add_argument("--rust-run", type=int)
    parser.add_argument("--docs-run", type=int)
    args = parser.parse_args()
    required = ("commit", "source_sha256", "artifact", "ios_report", "android_report",
                "mobile_reviews", "owner_review", "rust_run", "docs_run")
    missing = [name for name in required if getattr(args, name) is None]
    if missing:
        print(json.dumps({"status": "pending", "missing": missing, "publication": False}))
        return 3
    try:
        require(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo),
                "invalid repository")
        require(all(part not in (".", "..") for part in args.repo.split("/")),
                "invalid repository")
        require(re.fullmatch(r"[0-9a-f]{40}", args.commit), "invalid source commit")
        require(re.fullmatch(r"[0-9a-f]{64}", args.source_sha256), "invalid source hash")
        require(args.rust_run > 0 and args.docs_run > 0, "invalid CI run identifiers")
        validate_owner_review(read_record(args.owner_review), args.commit)
        mobile = validate_reports(
            Path(args.artifact),
            {"ios-safari": Path(args.ios_report), "android-chrome": Path(args.android_report)},
            Path(args.mobile_reviews), expected_commit=args.commit,
            expected_source_sha256=args.source_sha256,
        )
        runs = [github(args.repo, f"actions/runs/{identifier}")
                for identifier in (args.rust_run, args.docs_run)]
        jobs = [github(args.repo, f"actions/runs/{identifier}/jobs?filter=latest&per_page=100")
                for identifier in (args.rust_run, args.docs_run)]
        artifacts = [github(args.repo, f"actions/runs/{identifier}/artifacts?per_page=100")
                     for identifier in (args.rust_run, args.docs_run)]
        for records, key in [(jobs, "jobs"), (artifacts, "artifacts")]:
            require(all(type(item.get("total_count")) is int
                        and 0 <= item["total_count"] <= 100
                        and type(item.get(key)) is list
                        and all(type(record) is dict for record in item[key])
                        for item in records),
                    "invalid or oversized bounded CI evidence inventory")
        validate_ci(args.commit, *runs, jobs[0]["jobs"], jobs[1]["jobs"],
                    artifacts[0]["artifacts"], artifacts[1]["artifacts"])
    except (GateError, MobileReportError, OSError) as error:
        print(json.dumps({"status": "not_ready", "reason": str(error), "publication": False}))
        return 1
    print(json.dumps({"status": "evidence_complete", "source_commit": args.commit,
                      "mobile": mobile, "publication": False}, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
