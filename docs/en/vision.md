# Vision and scope

[Guide](index.md) | [Español](../es/vision.md)

## Fox is for people and models

Fox started as a framework to help people automate work and write code
faster. Its direction now is to help **language models build software faster
and more safely, with an understanding shared by humans and machines**: a
person and a model should read the same code, contracts, errors and docs and
reach the same conclusion about what the application does.

That is not a feature list. It is the rule used to decide every design
question.

## The design rule

> Every API, configuration, error, contract and page of documentation must be
> readable **and verifiable** by a person and by a model.

Readable means explicit and local: what a piece of code depends on, what it
accepts and what it can do is written where it is used, not inferred from
conventions, global state or the environment. Verifiable means a tool can
check it — the compiler, a schema, a test, a validator — so neither the person
nor the model has to trust a guess.

When a choice makes Fox shorter to write but harder to check, Fox picks the
checkable one.

## What already follows the rule

These exist in the Rust beta (see the [release notes](release-notes.md)):

- **Explicit, validated configuration.** Every adapter takes a typed config
  with `validate()` and never reads the environment by itself
  ([adapter contract](adapters.md)). A model generating configuration gets a
  precise error instead of a silent default.
- **Bounded behaviour.** Request size, time, concurrency, render budgets,
  retries and queues have explicit limits ([resources](resources.md),
  [resilience](resilience.md)). Generated code cannot accidentally become
  unbounded.
- **Typed errors.** Failures are enums and typed values, not strings to parse
  ([engine diagnostics](engine.md), [models](models.md)).
- **Machine-readable contracts.** `.fox` templates export JSON Schema content
  contracts ([engine](engine.md)); HTTP APIs export OpenAPI 3.1
  ([HTTP adapters](http-adapters.md)); health is a structured report
  ([health](health.md)).
- **A clear AI boundary.** Models never run inside the template engine.
  Generated data is validated against a schema before it is rendered
  ([AI data](ai.md)); agents run tools only through validated arguments,
  budgets and an approval hook ([agents](agents.md)).
- **Bilingual, checked documentation.** Every guide exists in Spanish and
  English, and CI checks pairs and local links.
- **Docs for models.** `llms.txt` and `llms-full.txt` are generated from
  these guides, with a status for each, and `AGENTS.md` tells coding agents
  how to build and verify Fox and `fox new` projects
  ([machine-readable docs](llms.md), [#143](https://github.com/lnavarrocarter/fox-framework/issues/143)).

## What is planned (H13: AI + human)

Tracked in the [H13 milestone](https://github.com/lnavarrocarter/fox-framework/milestone/13).
Items marked **experimental** are implemented and have a guide; the rest is
not implemented yet:

- [#144](https://github.com/lnavarrocarter/fox-framework/issues/144):
  `fox inspect --json`, the application described as data (routes,
  middleware, plugins, configuration schema, health, OpenAPI).
  **Experimental**: [Inspect](inspect.md).
- [#145](https://github.com/lnavarrocarter/fox-framework/issues/145):
  diagnostics built for fixing — stable error codes, spans and hints, and
  `fox check --json`. **Experimental**: [Diagnostics](diagnostics.md).
- [#146](https://github.com/lnavarrocarter/fox-framework/issues/146):
  `fox mcp`, an MCP server that gives coding agents inspect, check,
  generator plans and documentation search. **Experimental**: [MCP](mcp.md).
- [#147](https://github.com/lnavarrocarter/fox-framework/issues/147):
  safe generators (`fox gen route|plugin|adapter`) whose output compiles and
  ships with tests. **Experimental**: [Generators](generators.md).
- [#148](https://github.com/lnavarrocarter/fox-framework/issues/148):
  a benchmark of real tasks solved by models with Fox, to measure "faster and
  safer" instead of claiming it.

The planned plugin system ([#137](https://github.com/lnavarrocarter/fox-framework/issues/137)) follows the same rule: plugins are explicit,
ordered and inspectable.

## Approved technical choices

- A Fox-owned router and middleware on Hyper/Tokio, without Axum or Actix.
- `.fox` documents with typed `Input::` declarations, pure computed values
  and registered Rust helpers; no JavaScript evaluator or arbitrary host code
  inside templates.
- Static compilation and dynamic rendering share one engine and one set of
  limits.
- One crate per integration behind a common adapter contract.
- Spanish and English documentation; code and public identifiers in English.

## Boundaries

Fox does not promise a frontend framework, plugin sandboxing, historical
`.fox` compatibility or production readiness. Browser interactivity is
designed, not delivered: [islands](islands.md) hydrated with the Fox engine
in WASM were accepted for H14
([#166](https://github.com/lnavarrocarter/fox-framework/issues/166)) and are
not implemented yet. Until they ship, Fox pages have no hydration or client-side
state. The beta
is not published on crates.io. Claims about speed, safety or model
productivity need measured evidence first (#148); until then they are goals,
not results.

See the [roadmap](roadmap.md), [language](fox-language.md),
[security](security.md) and [press kit](press-kit.md).
