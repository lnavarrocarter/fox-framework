# Real Fox sites

[Guide](index.md) | [Español](../es/sites.md)

Implemented on the unmerged H3/H4 branch, not published to crates.io. The site
host uses the [shared composition engine](composition.md); it is not a second
template language. The `site` feature is explicit and includes `server`.
Core-only/WASM builds do not acquire filesystem dependencies.

## Scaffold, build and preview

```sh
cargo run --locked --features site --bin fox -- site new ../my-site
cargo run --locked --features site --bin fox -- site build ../my-site/fox.site.json
cargo run --locked --features site --bin fox -- site preview ../my-site/fox.site.json
```

Open `http://127.0.0.1:4173/`; stop with Ctrl-C. Preview accepts
`--addr 127.0.0.1:0` for an assigned port and refuses non-loopback binds.
It renders a frozen in-memory publication, not arbitrary request-time files.
The root `/index.html` gains a preview `/` alias when no explicit `/` exists.
Preview applies the same route rules as build, so every route build accepts is
also served by preview.
`fox new` still creates the original HTTP application.

The generated site contains a document, a typed fragment, JSON data and CSS.
Build writes `dist/index.html` and the explicit stylesheet; there is no runtime
JavaScript requirement. Creation refuses existing directories.

## Explicit manifest

```json
{
  "format_version": 1,
  "data_type": "Page",
  "records": {"Page": {"title": {"type": "string"}}},
  "templates": {"page.fox": "templates/page.fox"},
  "pages": [{
    "route": "/en/index.html",
    "template": "page.fox",
    "data": "data/page.json",
    "modules": {"content.fox": {"markdown": "guides/page.md"}}
  }],
  "assets": [{"route": "/site.css", "source": "assets/site.css"}],
  "output": "dist"
}
```

Record fields use the existing Fox type grammar; `optional: true` distinguishes
absence from null. Optional page `bindings` names a JSON file; omission means
`{}`. A module is a `.fox` source filename or the explicit Markdown descriptor.
Page-local modules cannot shadow common module IDs. Unknown keys fail.

Paths are project-relative ASCII, at most 4,096 bytes and 64 segments of at most
255 bytes. Reject absolute/dot/parent/empty segments, backslashes, symlinks and
special files. The host opens an anchored directory capability and no-follow
file handles, including intermediate directories. Captured bytes are immutable
during rendering; this is not a transactional snapshot of concurrently edited
source files or isolation from the trusted owner of the host filesystem.

Publication URLs are valid absolute ASCII URL paths, with no percent escapes,
query, fragment, `:` or `*`. `/` maps to `index.html`, `/en/` to
`en/index.html`. An HTML page or asset whose last segment has no extension,
such as `/about`, writes `about/index.html`, so static hosts serve it as HTML
instead of an extensionless download; other files keep their exact path.
Duplicates, ancestor-file conflicts and ASCII case-fold collisions fail before
publication. `output` is one non-hidden directory directly under the project.

Default `limits`: 1,024 distinct input/public files, 32 MiB raw inputs including
the manifest, and 64 MiB combined HTML/assets. `files` must be 1..=16,384;
positive byte limits must be below `isize::MAX`. The manifest itself has a
32 MiB bootstrap ceiling. Each engine compilation/render still has its own
source/data/output/work/depth ceilings. These are logical limits, not RAM caps.
Lowered limits must also accommodate the previous owned output during checking.

## Ownership and failures

Build freezes all configured inputs before evaluation, renders every page
before publication, then stages output. A SHA-256 `.fox-output.json` inventory
inside the output directory detects accidental changes; it is internal host
metadata, not a public asset or an authentication mechanism.
The immutable HTTP manifest never serves it.

Replacement refuses existing unowned directories, modified files, symlinks and
unknown entries. A project advisory lock rejects concurrent Fox writers.
A bounded journal recovers process interruption before/after either directory
rename, including a first build. Unknown/modified recovery directories are
preserved and reported, not deleted. A malformed journal requires inspection.
Staging-write failures clean up the staging directory created by that build.

This is staging with rollback/recovery, **not a power-loss-atomic directory
exchange**: filesystem readers can observe a gap between renames.
The preview serves its immutable snapshot, independently of that gap.
No watch/rebuild, hot reload or incremental cache is implemented.

Only generated HTML and explicitly declared assets enter the public manifest.
Source/configuration/hidden/credential-like names are rejected; this is not a
secret scanner for arbitrary files an author explicitly designates as public.
Configure an external filesystem server to deny internal dotfiles too.

## Documentation and API through Fox

```sh
rustup toolchain install nightly-2026-11-30 --profile minimal
python3 scripts/docs.py build
cargo run --locked --features site --bin fox -- site preview target/fox-website-source/fox.site.json
```

The Python standard-library helper prepares trusted Markdown and structured
public API metadata; the Rust site compiler renders the landing, ES/EN guides
and API HTML through Fox. Final output is `target/fox-website-source/dist`.
It does not copy rustdoc HTML or publish private/raw compiler metadata.
The isolated pinned nightly is for metadata extraction, not the stable runtime.

Markdown text and code become typed literal Inputs, preserving `$name`,
`{{legacy}}` and `.fox` examples without raw-HTML render values. Generated
source is bounded; explicit heading IDs preserve API anchors. Markdown itself
is trusted author source, not a sanitizer for unreviewed external content.

Builds/Chromium responsive checks do not authorize deployment or substitute for
real Android/iOS acceptance. Review, merge, stable release and publication
remain separate owner-controlled gates.
