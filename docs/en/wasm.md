# WebAssembly web/mobile MVP

[Guide](index.md) | [Español](../es/wasm.md)

This experimental proof executes the **real Rust Fox engine in a browser
Worker**, loading a real `.fox` file and explicit JSON. It is not server-side
rendering disguised as a browser demo. It is also not a native Android/iOS
application, native-widget renderer, stable SDK or approval to publish Fox.
Tracking: [#65](https://github.com/lnavarrocarter/fox-framework/issues/65).

## Architecture

The root crate's `server` feature is on by default, preserving the existing
HTTP API and CLI. Disable default features to use the template core without
Hyper/Tokio/server modules. The core compiles for `wasm32-unknown-unknown`.

The unpublished [demo adapter](../../crates/fox-wasm-demo/src/lib.rs) uses
wasm-bindgen and a fixed closed `Page` schema: required string `title`,
`description`, `url`, and string-array `features`. It registers no helpers.
This is deliberately not a new general schema/plugin registration API.

The [Worker](../../examples/wasm/worker.js) loads WASM and
[page.fox](../../examples/wasm/page.fox), compiles once per Worker and reuses
the plan across independent renders. The browser edits data, not template
source. The engine exports its contract and returns complete HTML or a typed
diagnostic. No model provider, filesystem or rendering API is called.

The [host](../../examples/wasm/app.js) displays output in a sandboxed iframe
without script permissions. Reviewed templates remain necessary: **compilation
is not sanitization**, and iframe sandboxing is not a network-denial policy.
Templates, schemas and browser data are visible to the client; do not embed secrets.

## Build and run

Requirements: the pinned Rust toolchain and Python 3.11+, from the reviewed
stacked implementation checkout:

```sh
rustup target add wasm32-unknown-unknown
```

Install the exact binding CLI version selected by `Cargo.lock`:

```sh
version=$(python3 -c 'import tomllib; print(next(p["version"] for p in tomllib.load(open("Cargo.lock", "rb"))["package"] if p["name"] == "wasm-bindgen"))')
cargo install wasm-bindgen-cli --version "$version" --locked
python3 scripts/wasm.py build
python3 -m http.server 8000 --bind 127.0.0.1 --directory target/wasm-demo
```

Visit `http://127.0.0.1:8000/`. Stop with Ctrl-C. Opening `index.html` directly
as `file://` does not provide the module/Worker loading environment.
The server serves static files only. This is not a `fox preview` CLI.
WASM/JavaScript run in the browser; Node is not a production dependency.

The builder creates WASM bindings, copies the static demo and generates
`native.json`/`native.html` by running the same adapter natively. It reports
the actual uncompressed WASM byte size. The first local build was 1,371,373
bytes; this is one build measurement, not a transfer-size or mobile performance
guarantee. No memory/latency benchmark or minimum device support is claimed.

## Validation and controls

For automated browser proof, install Chromium and Node 22+ for the test runner:

```sh
cargo test --workspace --all-targets --locked
cargo test -p fox-framework --no-default-features --lib --test template --locked
cargo check --lib --locked --no-default-features --target wasm32-unknown-unknown
node scripts/test_wasm.mjs
```

Use `CHROME_BIN` if the executable is not named `chromium`.
The runner owns and cleans up its temporary browser/server/profile.
It checks native/WASM HTML byte parity, real template/WASM loading, exported
contract, escaping, Missing fallback, typed errors, raw JSON size limits,
recovery and Worker cancellation/recreation. The proof server only reads static
files and verifies that no backend POST is requested. Screenshots are saved
under `target/wasm-demo`.

Core work/value/output/depth limits still apply. The adapter additionally
rejects raw JSON over 1 MiB **before decoding**. These are logical limits,
not a hard cap on WASM linear memory or the host's buffers.

The host can terminate and recreate its Worker. It also requests termination
after a 15-second deadline when its event loop runs. This is separate from
Rust's cooperative cancellation flag, not proof that a same-thread JavaScript
message can interrupt synchronous WASM or a real-time guarantee.

## Mobile acceptance still pending

Chromium desktop and a 390px mobile-emulated viewport are tested. The latter
checks the host layout and a byte-identical native-reference output page,
including UTF-8 text. It is **not** an Android/iOS device test.

The owner selected **Safari on a real iPhone and Chrome on a real Android**,
not native apps or WebViews. Use the downloadable public-fixture
[physical acceptance artifact and bilingual run procedure](mobile-acceptance.md).
Automatic results and operator physical/touch/keyboard declarations are separate;
both device reports require owner review. Desktop smoke cannot complete H7.
No native bindings, app packaging, offline cache or OS capabilities exist yet.
The bilingual guide/API website is now Fox-rendered using the shared engine,
with Python/rustdoc build tooling; see [sites](sites.md). Neither that migration
nor this MVP authorizes publication.
