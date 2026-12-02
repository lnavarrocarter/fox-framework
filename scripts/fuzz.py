"""Replay reviewed seeds or run bounded coverage-guided engine fuzzing on Linux x86_64."""

import argparse
from collections import deque
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "target" / "fuzz-results"
TRIPLE = "x86_64-unknown-linux-gnu"
FUZZ_VERSION = "cargo-fuzz 0.13.2"


def logged(command, name, timeout):
    path = OUTPUT / f"{name}.log"
    print(f"Running {name}; log: {path.relative_to(ROOT)}", flush=True)
    with path.open("w", encoding="utf-8") as log:
        log.write("$ " + shlex.join(command) + "\n")
        log.flush()
        try:
            subprocess.run(
                command, cwd=ROOT, check=True, stdout=log, stderr=subprocess.STDOUT,
                timeout=timeout, env={**os.environ, "CARGO_BUILD_JOBS": "2"},
            )
        finally:
            log.flush()
            with path.open(encoding="utf-8", errors="replace") as result:
                print("".join(deque(result, maxlen=16)), flush=True)


def run(command):
    OUTPUT.mkdir(parents=True, exist_ok=True)
    toolchain = tomllib.loads(
        (ROOT / "fuzz" / "rust-toolchain.toml").read_text(encoding="utf-8")
    )["toolchain"]["channel"]
    installed = subprocess.run(
        ["cargo", "fuzz", "--version"], cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout.strip()
    if installed != FUZZ_VERSION:
        raise ValueError(f"Expected {FUZZ_VERSION}, got {installed}")
    locks = {path: path.read_bytes() for path in (ROOT / "Cargo.lock", ROOT / "fuzz/Cargo.lock")}
    metadata = {
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        "dirty": bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT)),
        "toolchain": toolchain, "cargoFuzz": installed,
        "target": TRIPLE, "sanitizer": "address", "buildStd": True,
        "command": command, "seed": 20261202,
        "maxRunsPerTarget": 100000, "maxSecondsPerTarget": 20,
        "maxInputBytes": 16384, "timeoutSecondsPerInput": 5, "rssLimitMiB": 1024,
    }
    (OUTPUT / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")
    logged(
        ["cargo", f"+{toolchain}", "fuzz", "build", "--build-std", "--target", TRIPLE,
         "--target-dir", str(ROOT / "target/fuzz")],
        "build", 600,
    )
    for path, before in locks.items():
        if path.read_bytes() != before:
            raise ValueError(f"Fuzz build changed {path.relative_to(ROOT)}; regenerate explicitly")
    for target in ("compile", "render"):
        directory = OUTPUT / target
        corpus = directory / "corpus"
        artifacts = directory / "artifacts"
        corpus.mkdir(parents=True, exist_ok=True)
        artifacts.mkdir(parents=True, exist_ok=True)
        seeds = sorted((ROOT / "fuzz/corpus" / target).iterdir())
        if not seeds:
            raise ValueError(f"No reviewed seeds for {target}")
        for seed in seeds:
            shutil.copyfile(seed, corpus / seed.name)
        binary = ROOT / "target/fuzz" / TRIPLE / "release" / target
        common = [
            "-max_len=16384", "-timeout=5", "-rss_limit_mb=1024", "-seed=20261202",
            f"-artifact_prefix={artifacts}/",
        ]
        logged(
            [str(binary), *(str(seed) for seed in seeds), *common],
            f"{target}-replay", 60,
        )
        if command == "smoke":
            logged(
                [str(binary), str(corpus), *common, "-runs=100000", "-max_total_time=20",
                 f"-dict={ROOT / 'fuzz/fox.dict'}"],
                f"{target}-smoke", 60,
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("smoke", "replay"))
    run(parser.parse_args().command)
