# Architecture

[Guide](index.md) | [Español](../es/architecture.md)

## Available HTTP architecture

```text
TcpListener -> Hyper HTTP/1.1 -> body/deadline limits -> Fox router
            -> async middleware -> handler -> complete HTTP response
```

`FoxFactory` creates independent owned `App` instances. `App::bind` returns an
actually bound `Server`, which accepts and drains connections. Closures capture
application state; there is no global singleton. `Next` is a one-use middleware
continuation. See [current source](../../src/lib.rs).

The default alpha buffers bodies and responses. Optional native `streaming`
adds SSE and WebSockets while preserving the public buffered Response type.
HTTP/2 and TLS remain outside the server. H2 template compilation/rendering is
a separate portable module.

## Experimental engine architecture

```text
.fox source -> parser -> document/expression AST -> semantic checks
            -> bounded pure evaluation + registered helpers
            -> context-aware renderer -> HTML
```

The parser must separate declarations from HTML, attach source locations and
identify interpolation contexts. Semantic checks must detect missing inputs,
unsupported syntax, undefined helpers and cycles before producing output.
Neither regex substitution nor a JavaScript runtime defines the new language.

The same evaluator/renderer must serve two modes from H2:

| Mode | Context source | Result |
| --- | --- | --- |
| Static | Explicit build data | HTML for an H3 site generator |
| Dynamic | Explicit per-render data | HTML for H4 HTTP integration |

Context acquisition, authentication and database queries belong to application
code outside pure template evaluation. Registered helpers receive explicit
values and must obey their reviewed capability/resource contract.

## Responsibility boundaries

H2 owns parsing, evaluation, rendering and diagnostics. H3 owns site discovery,
assets, routes, output confinement and CLI build/preview. H4 owns HTTP renderer
integration and web/API controls. The [engine module](engine.md) now implements the first H2 vertical slice;
the H3/H4 integrations are implemented on unmerged branches.

Compilation may cache immutable parsed documents in a future design. Request
contexts must never leak between renders; output caching is a separate feature.
No workspace split, trait signatures or helper ABI is finalized in H1.

## Selected H5/H6 adapter decisions

The [owner-selected contract](mobile-h5-h7.md) keeps `auth`, `streaming` and `ai`
native and opt-in. The pure engine and core-only WASM acquire none of their
database, network or identity capabilities.

The [first auth adapter](auth.md) uses local Argon2id users, hashed opaque
server sessions, transactional SQLite roles/ownership, exact Origin and CSRF.
The reference content editor renders trusted Fox templates; credentials and
permission acquisition stay outside evaluation.

[Realtime](realtime.md) uses a private single-use transport extension, bounded
channels and protocol-library WebSockets. The server tracks upgraded callbacks
in the same shutdown task set, not unowned background connections.
Ordinary body-transforming middleware must recognize streaming responses.

The [AI client](ai.md) obtains untrusted JSON from an explicit compatible endpoint
and model, then applies the engine's existing data schema/validator. It does not
run model-generated templates, scripts or tools. Neither HTTP clients nor model
selection become engine globals.

These are reduced new adapters, not compatibility ports of every 1.x package.
Physical mobile reports and the H7 review remain separate acceptance gates.

See [language](fox-language.md) and [security](security.md).
