"""Explicit, read-only server for a verified Fox mobile acceptance artifact."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path, PurePosixPath

MIME = {".html": "text/html; charset=utf-8", ".js": "text/javascript",
        ".css": "text/css", ".json": "application/json", ".wasm": "application/wasm",
        ".fox": "text/plain; charset=utf-8", ".txt": "text/plain; charset=utf-8"}


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def load_verified(root):
    """Verify before listening; retain immutable bytes, never resolve request paths."""
    root = Path(root)
    if any(path.is_symlink() for path in (root, root / "manifest.json", root / "serve.py")):
        raise ValueError("Symlinks are not artifact files")
    raw = (root / "manifest.json").read_bytes()
    manifest = json.loads(raw)
    identity = {k: v for k, v in manifest.items() if k != "artifactId"}
    if manifest["schemaVersion"] != 1 or digest(canonical(identity)) != manifest["artifactId"]:
        raise ValueError("Invalid manifest identity")
    public = {"/manifest.json": raw}
    for name, metadata in manifest["assets"].items():
        path = PurePosixPath(name)
        if (path.is_absolute() or ".." in path.parts or str(path) != name
                or "\\" in name or "?" in name or "#" in name or "%" in name
                or path.suffix not in MIME or name in {"manifest.json", "serve.py"}):
            raise ValueError("Invalid public asset name")
        file = root
        for part in path.parts:
            file = file / part
            if file.is_symlink():
                raise ValueError("Symlinks are not artifact files")
        data = file.read_bytes()
        if len(data) != metadata["bytes"] or digest(data) != metadata["sha256"]:
            raise ValueError(f"Asset integrity failure: {name}")
        public["/" + name] = data
    if digest((root / "serve.py").read_bytes()) != manifest["serverSha256"]:
        raise ValueError("Server integrity failure")
    return public


def handler(public):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            name = "/index.html" if self.path == "/" else self.path
            data = public.get(name)
            if data is None:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", MIME.get(PurePosixPath(name).suffix, "text/plain"))
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("Content-Security-Policy",
                             "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; "
                             "worker-src 'self'; frame-src 'self'; style-src 'self'; "
                             "connect-src 'self'; img-src 'none'; object-src 'none'; "
                             "base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
            self.end_headers()
            self.wfile.write(data)

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument("--bind", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8000)
    parser.add_argument("--verify-only", action="store_true")
    args = parser.parse_args()
    public = load_verified(args.directory)
    if args.verify_only:
        print("PASS: manifest identity, server and all public asset hashes")
        return
    with ThreadingHTTPServer((args.bind, args.port), handler(public)) as server:
        print(f"Verified public artifact only; port {server.server_port}. Ctrl-C to stop.", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
