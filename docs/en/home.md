# A Rust framework that people and models understand the same way.

<p class="eyebrow">Fox Framework / Beta</p>

Fox helps language models and the people working with them build web
applications faster and more safely. Configuration, limits, errors and
contracts are explicit and checkable, so a model can generate Fox code and a
person — or a tool — can verify what it does.

<div class="actions">
<a class="button primary" href="getting-started.html">Start from source</a>
<a class="button" href="vision.html">Read the vision</a>
<a class="button" href="release-notes.html">Beta release notes</a>
</div>

<div class="feature-grid">
<section class="feature-card">
<h2>Explicit by default</h2>
<p>Typed configuration with validate(), no hidden environment reads, typed errors. What code depends on is written where it is used.</p>
</section>
<section class="feature-card">
<h2>Bounded and checkable</h2>
<p>Limits on size, time, concurrency, retries and render budgets. Contracts as JSON Schema and OpenAPI 3.1 that tools can verify.</p>
</section>
<section class="feature-card">
<h2>A clear AI boundary</h2>
<p>Models never run inside the template engine. Generated data is validated before rendering; agents run tools under budgets and approval.</p>
</section>
</div>

## One rule for every design decision

Every API, error, contract and page of documentation must be readable **and
verifiable** by a person and by a model. Read the [vision](vision.md) for what
that means today, including [`llms.txt`](llms.md) for models, and what is
planned in the H13 milestone: `fox inspect --json`, fixable diagnostics, an
MCP server, safe generators and a benchmark to measure the result.

## What is in the beta

A Fox-owned router and middleware on Hyper/Tokio, a typed `.fox` template
engine, static sites and HTTP rendering, health, resilience and telemetry, and
separate crates for SQL, Redis, MongoDB/DynamoDB, model providers (Anthropic,
Ollama, GitHub Models), agents, vector stores, events, socket rooms, Docker,
Helm, systemd and AWS Lambda. See the [release notes](release-notes.md).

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

## Honest status

This is a **beta**: not published on crates.io and without a production
guarantee. Install it from Git ([getting started](getting-started.md)).
Generated templates still need review and isolated preview —
**compilation is not sanitization**. Claims about speed or safety for models
will be measured before they are made.
