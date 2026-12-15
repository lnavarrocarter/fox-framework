# Fox reference website

The bilingual guide and public Rust API website is a Fox Site project, not
rustdoc HTML with a different wrapper. Python's standard-library helper only
prepares reviewed Markdown, typed page data, templates and CSS:

```sh
python3 scripts/docs.py check
python3 scripts/docs.py build
```

The build requires the repository's normal Rust toolchain and the already
installed `nightly-2026-11-30` toolchain. The latter acquires structured public
API metadata, including the optional Site adapter's public API, with:

```sh
cargo +nightly-2026-11-30 rustdoc --lib --locked --features site --target-dir target/api-metadata -- -Z unstable-options --output-format json
```

To inspect the frozen inputs separately:

```sh
python3 scripts/website.py prepare --metadata target/api-metadata/doc/fox_framework.json
cargo run --locked --features site --bin fox -- site build target/fox-website-source/fox.site.json
```

The publishable directory is **`target/fox-website-source/dist` only**. Never
publish its parent: that contains source Markdown, schemas, typed data and
template inputs. Every page, including `/fox_framework/index.html` and public
API item pages, is compiled and rendered by Fox. Markdown text and code become
literal typed inputs, not executable template source. API member headings carry
explicit rustdoc-compatible IDs, such as `method.compile`, `variant.String`
and `structfield.code`.

The metadata adapter accepts rustdoc JSON format 61, follows public modules and
reexports, and includes public fields, inherent methods, variants and trait
members. It does not publish the raw index, traverse private modules, or copy
third-party API documentation. External reexports and referenced types link to
their external documentation. Unsupported public metadata or type kinds fail
the preparation step rather than silently losing API entries.

All paired `docs/en/*.md` and `docs/es/*.md` guides are included recursively.
Reviewed landing-page HTML presentation is converted to equivalent Markdown
source; final HTML remains Fox-owned. Guide URLs, CSS, API navigation and
language alternatives are relative, including on nested pages, so the output
works beneath a GitHub Pages project subpath. Repository source links use the
full built Git SHA. Reading requires no JavaScript, WASM or Node service; the
browser playground remains a separate fixed demo and does not imply native
mobile support.

`scripts/llms.py` also writes `/llms.txt` and `/llms-full.txt` as public assets,
from the English guides in the order, sections and statuses of the reviewed
catalog `website/llms.json`. Every English guide is listed there or excluded
with a reason; otherwise preparation fails. Links in both files are absolute
URLs under the catalog's `base_url`. See `docs/en/llms.md`.

Repeated preparation preserves `dist` and updates only files listed, with
matching hashes, in `.fox-website-files.json`. Unknown conflicting files,
modified generated inputs, missing inventoried inputs, symlinks and escaping
paths are errors. Resolve such conflicts explicitly; do not delete broad
`target` directories. Fox's publication step owns output inventory and recovery
for failed builds.

Focused checks use a small Rust fixture compiled by the pinned nightly:

```sh
python3 -m unittest discover -s scripts -p 'test_website.py'
python3 -m unittest discover -s scripts -p 'test_docs.py'
```

Website tests also regenerate the full framework's public metadata and exercise
the documented JSON API handler's generic bounds and `Operation`'s engine-backed
fields, in addition to the isolated fixture. Run the publication proof after a
successful build:

```sh
python3 scripts/verify_website.py
python3 scripts/verify_website.py --browser
```

The proof checks every local resource and fragment beneath a simulated Pages
subpath, public API routes and member IDs against the effective public metadata
graph, source revision links, and the exact published file set. The one internal
`.fox-output.json` ownership inventory is distinguished from source inputs such
as `fox.site.json`, data JSON, Markdown and `.fox` modules.

The optional browser proof uses an already installed Chromium, Node 22+ built-in
WebSocket client, an ephemeral Python loopback server and a repository-local
isolated profile. The client disables page scripts through the browser protocol
and reads DOM content without executing JavaScript. It reads representative
English/Spanish/API pages, verifies rendered content and stylesheet loading under
the subpath, and probes source-input URLs for 404s. The same command also checks
390px mobile-emulated home pages, English/Spanish guides and a long API page:
unscaled viewport, no document-wide horizontal overflow, visible readable text,
contained code scrollers and unclipped vertical content. Layout measurements use
the browser's DOM/CSS protocol, not page JavaScript.
No package installation or Node service is required. These are desktop Chromium
and mobile-emulation smoke checks, not real Android/iOS acceptance or a full
cross-browser/accessibility audit; external websites are not crawled.
Set `CHROME_BIN` to select the installed browser, for example `google-chrome` in
CI. The client reuses `wasm_browser.mjs`'s bounded 60-second readiness check,
including an actual `Browser.getVersion` reply; the separate proof deadline
starts only after readiness succeeds.
