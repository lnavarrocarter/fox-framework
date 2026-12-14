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

The alpha buffers bodies and responses. It has no streaming, HTTP/2,
WebSocket or TLS. H2 adds template compilation/rendering as a separate module.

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
the H3/H4 integrations remain future work.

Compilation may cache immutable parsed documents in a future design. Request
contexts must never leak between renders; output caching is a separate feature.
No workspace split, trait signatures or helper ABI is finalized in H1.

See [language](fox-language.md) and [security](security.md).
