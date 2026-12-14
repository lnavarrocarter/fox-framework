"""Build the experimental fixed-schema WASM demo using Rust and wasm-bindgen."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parent.parent


def build(*, env=None):
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    version = next(p["version"] for p in lock["package"] if p["name"] == "wasm-bindgen")
    installed = subprocess.run(
        ["wasm-bindgen", "--version"], check=True, capture_output=True, text=True,
        env=env,
    ).stdout.strip()
    if installed != f"wasm-bindgen {version}":
        raise ValueError(f"Expected wasm-bindgen {version}, got {installed}")
    subprocess.run(
        ["cargo", "build", "--locked", "--release", "-p", "fox-wasm-demo",
         "--target", "wasm32-unknown-unknown"],
        cwd=ROOT, check=True, env=env,
    )
    output = ROOT / "target" / "wasm-demo"
    output.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["wasm-bindgen", "--target", "web", "--out-dir", str(output / "pkg"),
         str(ROOT / "target/wasm32-unknown-unknown/release/fox_wasm_demo.wasm")],
        cwd=ROOT, check=True, env=env,
    )
    for source in (ROOT / "examples" / "wasm").iterdir():
        if source.is_file():
            shutil.copyfile(source, output / source.name)
    result = subprocess.run(
        ["cargo", "run", "--locked", "--quiet", "-p", "fox-wasm-demo", "--example", "native",
         "--", "examples/wasm/page.fox", "examples/wasm/data.json"],
        cwd=ROOT, check=True, capture_output=True, text=True, env=env,
    )
    (output / "native.json").write_text(result.stdout, encoding="utf-8")
    native = json.loads(result.stdout)
    if not native["ok"]:
        raise ValueError(f"Native reference render failed: {native['diagnostic']}")
    (output / "native.html").write_text(native["html"], encoding="utf-8")
    composition = subprocess.run(
        ["cargo", "run", "--locked", "--quiet", "-p", "fox-wasm-demo",
         "--example", "composition"],
        cwd=ROOT, check=True, capture_output=True, text=True, env=env,
    )
    (output / "native-composition.json").write_text(composition.stdout, encoding="utf-8")
    size = (output / "pkg" / "fox_wasm_demo_bg.wasm").stat().st_size
    print(f"Built {output.relative_to(ROOT)}; WASM binary: {size} bytes (uncompressed)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("build",))
    parser.parse_args()
    build()
