# Web documents, with a Rust core.

<p class="eyebrow">Fox Framework / Experimental</p>

Build around typed `.fox` templates, explicit data and a shared renderer.
Keep AI content generation outside the engine, where the application can
review and validate it.

<div class="actions">
<a class="button primary" href="getting-started.html">Start from source</a>
<a class="button" href="examples.html">Explore examples</a>
</div>

<div class="feature-grid">
<section class="feature-card">
<h2>Typed by design</h2>
<p>Named records, explicit inputs, versioned Rust helpers and structured diagnostics.</p>
</section>
<section class="feature-card">
<h2>One render primitive</h2>
<p>Compile once and render explicit data. Site builds reuse the shared engine, layouts and components.</p>
</section>
<section class="feature-card">
<h2>A clear AI boundary</h2>
<p>Export a JSON Schema content contract. Models do not run inside the template engine.</p>
</section>
</div>

## Small templates. Explicit capabilities.

From the runnable marketing example, with its `Page` schema and
`text.upper` helper registered in Rust:

```text
Input::title: string = () => helpers.text.upper(data.title);
Input::description: string = () => data.description;
<h1>$title</h1>
<p>$description</p>
```

See the [complete example and commands](examples.md), or read
[the engine pipeline and limits](engine.md).
The [WebAssembly MVP](wasm.md) separately demonstrates real `.fox` rendering
inside a browser Worker. Mobile-device acceptance is still pending.

## What you can try today

The Rust beta on `main` contains an HTTP server/project CLI, an experimental
typed template engine, HTML5 normalization and cooperative resource limits,
plus the integration crates in the [release notes](release-notes.md).
Start with the [setup guide](getting-started.md).
The engine has [executable shared contracts](engine.md#executable-shared-contracts),
not a complete language/HTML conformance or security certification.

The shared H3 branch also provides experimental Site build/preview commands
and typed layout/component composition.
There is **no published Rust release**, production-readiness guarantee
or model-provider integration.
Generated templates require review and isolated preview:
**compilation is not sanitization**.

## Learn, inspect, contribute

- [Guides and current implementation status](index.md)
- [Runnable examples and their boundaries](examples.md)
- [Roadmap and open milestones](roadmap.md)
- [Source and open pull requests](https://github.com/lnavarrocarter/fox-framework/pulls)

This website's bilingual guides and public API reference are compiled and
rendered by Fox. Python prepares frozen Markdown and typed data inputs;
structured rustdoc JSON supplies API metadata, not public HTML.
Reading the website requires no JavaScript or WebAssembly.
