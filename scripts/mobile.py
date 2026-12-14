"""Build a reproducible public-fixture-only physical mobile acceptance ZIP."""

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import zipfile

import wasm
from mobile_server import canonical, digest, load_verified
from mobile_report import read_json, validate_provenance

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "target/mobile-acceptance"
ARCHIVE = ROOT / "target/fox-mobile-acceptance.zip"
STATIC = ("index.html", "mobile.js", "mobile.css", "mobile-worker.js", "RUN.txt")
DEMO = ("worker.js", "page.fox", "preview.css",
        "pkg/fox_wasm_demo.js", "pkg/fox_wasm_demo_bg.wasm")


def source_hashes():
    sources = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
               "scripts/wasm.py", "scripts/mobile.py", "scripts/mobile_server.py",
               "scripts/mobile_smoke.mjs", "scripts/test_mobile.py",
               "scripts/mobile_report.py",
               "docs/en/mobile-acceptance.md", "docs/es/mobile-acceptance.md",
               "docs/en/wasm.md", "docs/es/wasm.md"}
    for pattern in ("src/**/*.rs", "crates/fox-wasm-demo/**/*.rs",
                    "crates/fox-wasm-demo/Cargo.toml"):
        sources.update(str(p.relative_to(ROOT)) for p in ROOT.glob(pattern))
    for name in STATIC:
        sources.add("examples/wasm/mobile/" + name)
    sources.update("examples/wasm/" + name for name in DEMO if not name.startswith("pkg/"))
    return {name: digest((ROOT / name).read_bytes()) for name in sorted(sources)}


def build(provenance_file=None):
    source_files = source_hashes()
    source_sha256 = digest(canonical(source_files))
    provenance = {"schemaVersion": 1, "sourceState": "unverified",
                  "sourceCommit": None, "sourceSha256": source_sha256}
    if provenance_file:
        provenance = validate_provenance(read_json(provenance_file, 4096)[0], source_sha256)
    ARCHIVE.unlink(missing_ok=True)
    ARCHIVE.with_suffix(".zip.sha256").unlink(missing_ok=True)
    environment = os.environ.copy()
    encoded = environment.get("CARGO_ENCODED_RUSTFLAGS")
    flags = encoded.split("\x1f") if encoded else shlex.split(environment.get("RUSTFLAGS", ""))
    private_prefixes = {
        str(ROOT): "/fox",
        str(Path(environment.get("CARGO_HOME", "~/.cargo")).expanduser().resolve()): "/cargo",
        str(Path(environment.get("RUSTUP_HOME", "~/.rustup")).expanduser().resolve()): "/rustup",
    }
    flags.extend(f"--remap-path-prefix={source}={public}" for source, public in private_prefixes.items())
    environment["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    wasm.build(env=environment)
    if OUTPUT.is_symlink():
        raise ValueError("Output must not be a symlink")
    if OUTPUT.exists():
        shutil.rmtree(OUTPUT)
    OUTPUT.mkdir(parents=True)
    for name in STATIC:
        shutil.copyfile(ROOT / "examples/wasm/mobile" / name, OUTPUT / name)
    for name in DEMO:
        (OUTPUT / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "target/wasm-demo" / name, OUTPUT / name)
    base = {"title": "Fox público <&> 🦊 日本語 café",
            "description": "Public fixture / dato público",
            "features": ["Primero — teclado y tacto"], "url": "/"}
    escaped = {**base, "title": '<img src=x onerror="alert(1)"> & é 🦊', "features": []}
    cases = [("unicode", json.dumps(base, ensure_ascii=False)),
             ("escaped-empty", json.dumps(escaped, ensure_ascii=False)),
             ("invalid-json", "{"),
             ("wrong-type", json.dumps({**base, "title": 42})),
             ("unsafe-url", json.dumps({**base, "url": "javascript:alert(1)"})),
             ("raw-limit", " " * 1048577)]
    input_file = OUTPUT / "native-input.json"
    fixtures = []
    try:
        for name, content in cases:
            input_file.write_text(content, encoding="utf-8")
            result = subprocess.run(
                ["cargo", "run", "--locked", "--quiet", "-p", "fox-wasm-demo",
                 "--example", "native", "--", "examples/wasm/page.fox", str(input_file)],
                cwd=ROOT, check=True, capture_output=True, text=True, env=environment,
            )
            expected = json.loads(result.stdout)
            code = {"invalid-json": "invalid_json", "wrong-type": "type_mismatch",
                    "unsafe-url": "invalid_dynamic_url", "raw-limit": "resource_limit"}.get(name)
            if code:
                if expected.get("ok") is not False or expected.get("diagnostic", {}).get("code") != code:
                    raise ValueError(f"Native fixture diagnostic mismatch: {name}")
            elif expected.get("ok") is not True:
                raise ValueError(f"Native fixture failed: {name}")
            fixtures.append({"name": name, "input": None if name == "raw-limit" else content,
                             "expected": expected})
    finally:
        input_file.unlink(missing_ok=True)
    (OUTPUT / "fixtures.json").write_bytes(canonical(fixtures))
    contract = subprocess.run(
        ["cargo", "run", "--locked", "--quiet", "-p", "fox-wasm-demo",
         "--example", "mobile_contract", "--", "examples/wasm/page.fox"],
        cwd=ROOT, check=True, capture_output=True, text=True, env=environment,
    )
    (OUTPUT / "native-contract.json").write_bytes(canonical(json.loads(contract.stdout)))
    (OUTPUT / "output.html").write_text(fixtures[0]["expected"]["html"], encoding="utf-8")
    shutil.copyfile(ROOT / "target/wasm-demo/native-composition.json",
                    OUTPUT / "native-composition.json")
    shutil.copyfile(ROOT / "scripts/mobile_server.py", OUTPUT / "serve.py")
    for path in OUTPUT.rglob("*"):
        if path.is_file() and any(prefix.encode() in path.read_bytes() for prefix in private_prefixes):
            raise ValueError(f"Local build path leaked into artifact: {path.name}")
    if source_hashes() != source_files:
        raise ValueError("Source changed during build; rerun against a stable checkout")
    tools = {}
    for tool in ("rustc", "cargo", "wasm-bindgen"):
        tools[tool] = subprocess.run(
            [tool, "--version"], check=True, capture_output=True, text=True,
        ).stdout.strip()
    manifest = {
        "schemaVersion": 1, "reportSchemaVersion": 1,
        "scope": "public-fixtures-shared-rust-wasm-worker",
        "buildTools": tools,
        "pathRemapping": "checkout-and-cargo-rustup-homes",
        "sourceFiles": source_files, "sourceSha256": source_sha256,
        "sourceProvenance": provenance,
        "serverSha256": digest((OUTPUT / "serve.py").read_bytes()),
        "assets": {
            str(p.relative_to(OUTPUT)): {"bytes": p.stat().st_size, "sha256": digest(p.read_bytes())}
            for p in sorted(OUTPUT.rglob("*")) if p.is_file() and p.name != "serve.py"
        },
    }
    manifest["artifactId"] = digest(canonical(manifest))
    (OUTPUT / "manifest.json").write_bytes(canonical(manifest))
    load_verified(OUTPUT)
    archive = ARCHIVE
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as bundle:
        for p in sorted(OUTPUT.rglob("*")):
            if p.is_file():
                info = zipfile.ZipInfo("fox-mobile-acceptance/" + str(p.relative_to(OUTPUT)),
                                       date_time=(2020, 1, 1, 0, 0, 0))
                info.external_attr = 0o100644 << 16
                info.compress_type = zipfile.ZIP_DEFLATED
                bundle.writestr(info, p.read_bytes(), compresslevel=9)
    checksum = digest(archive.read_bytes())
    archive.with_suffix(".zip.sha256").write_text(f"{checksum}  {archive.name}\n", encoding="ascii")
    print(f"Artifact {manifest['artifactId']}\n{archive.relative_to(ROOT)}\nSHA-256 {checksum}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["build", "source"])
    parser.add_argument("--provenance", type=Path,
                        help="External clean-commit attestation; omitted builds are smoke-only")
    args = parser.parse_args()
    if args.command == "source":
        print(json.dumps({"sourceSha256": digest(canonical(source_hashes()))}, sort_keys=True))
    else:
        build(args.provenance)
