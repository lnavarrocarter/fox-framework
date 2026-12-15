# Press kit

[Guide](index.md) | [Español](../es/press-kit.md)

Copy and assets to present Fox. Everything here must stay true to the
[release notes](release-notes.md): Fox 2.0.0-beta.1 is a **beta**, installed
from Git, **not published on crates.io**, with no production guarantee and no
measured performance or productivity claims yet.

**Status:** proposal pending owner approval (logo, wording, repository
description and topics).

## Tagline

> Fox: a Rust framework that people and models understand the same way.

Alternatives:

- Build faster with models. Verify everything.
- Explicit, bounded, checkable — for people and LLMs.

## One-liner

Fox is a Rust web framework designed so that language models can build
applications faster and more safely, with code, contracts and errors that
people and machines read the same way.

## Short description (~50 words)

Fox is a Rust web framework built for people and language models. Typed,
validated configuration, explicit limits, typed errors and machine-readable
contracts (JSON Schema, OpenAPI 3.1) let a model generate Fox code and a person
— or a tool — verify it. Version 2.0.0-beta.1 is available from Git.

## Long description (~150 words)

Fox started as a framework to help people automate work and write code
faster. Its new direction is to help language models build software faster
and more safely, with an understanding shared by humans and machines.

The rule behind every design decision: each API, error, contract and page of
documentation must be readable and verifiable by a person and by a model. In
practice that means typed configuration with `validate()` and no hidden
environment reads, explicit limits on time, size and concurrency, typed
errors, JSON Schema contracts for `.fox` templates and OpenAPI 3.1 for HTTP
APIs. Models never run inside the template engine; generated data is
validated before it is rendered.

The 2.0.0-beta.1 release ships a Fox-owned router on Hyper/Tokio, a typed
template engine, health, resilience and telemetry, and separate crates for
SQL, Redis, document stores, model providers, agents, vector stores, events
and deployment. Next: machine-readable docs, `fox inspect`, an MCP server and
a benchmark that measures the result.

## Key messages

1. **One rule:** readable and verifiable by a person and by a model.
2. **Explicit beats clever:** configuration, limits and dependencies are
   written where they are used, and checked.
3. **Contracts, not guesses:** JSON Schema, OpenAPI 3.1, typed errors and
   structured health reports.
4. **A clear AI boundary:** models produce data; Fox validates it before
   rendering, and agents act only under budgets and approval.
5. **Honest status:** beta, open source, measured claims only.

## Beta announcement

### GitHub (release / discussion)

**Fox 2.0.0-beta.1: a Rust framework for people and models**

Fox 2.0 is a rewrite in Rust with a new goal: help language models build
software faster and more safely, with code that people and machines
understand the same way. The beta brings a Fox-owned router on Hyper/Tokio,
a typed `.fox` template engine, health/resilience/telemetry, and crates for
PostgreSQL/MySQL, Redis, MongoDB/DynamoDB, Anthropic/Ollama/GitHub Models,
agents, vector stores, events, socket rooms, Docker, Helm, systemd and AWS
Lambda.

It is a beta: install from Git, not crates.io; no production guarantee.
Release notes: https://lnavarrocarter.github.io/fox-framework/en/release-notes.html
Feedback welcome in issues.

### LinkedIn

We just released the beta of **Fox 2.0**, a Rust web framework rebuilt around
one idea: code should be as easy for a language model to generate as it is for
a person — or a tool — to verify.

Every API, error and contract in Fox is explicit and checkable: typed
configuration with validation, explicit limits, typed errors, JSON Schema and
OpenAPI contracts. Models never run inside the template engine; generated
data is validated before rendering.

The beta includes the core framework plus integrations for SQL, Redis,
document stores, model providers, agents, vectors, events and deployment.
Next up: machine-readable docs, `fox inspect`, an MCP server for coding
agents, and a benchmark to measure whether it really makes models faster and
safer.

Beta, open source, installed from Git:
https://github.com/lnavarrocarter/fox-framework

### X (post)

Fox 2.0.0-beta.1 is out: a Rust web framework built so LLMs can write code
that people and tools can verify. Explicit config, bounded behaviour, typed
errors, JSON Schema + OpenAPI contracts. Beta, from Git.
https://github.com/lnavarrocarter/fox-framework

## Repository description and topics (proposed)

- **Description:** Rust web framework for people and LLMs: explicit, bounded
  and verifiable code, contracts and errors.
- **Topics:** `rust`, `web-framework`, `llm`, `ai-agents`, `code-generation`,
  `templates`, `openapi`, `json-schema`, `hyper`, `tokio`, `mcp`.

## Logo and brand

The mark is a geometric fox head on an orange tile; the wordmark adds
"Fox Framework". Colors: dark green `#1b2b23`, orange `#f1ad79`, cream
`#fdf3e7`, secondary green `#4c6a5a`.

| Asset | File |
|---|---|
| Mark (SVG) | [`website/assets/fox-mark.svg`](../../website/assets/fox-mark.svg) |
| Wordmark (SVG) | [`website/assets/fox-logo.svg`](../../website/assets/fox-logo.svg) |
| Favicon (SVG) | [`website/assets/favicon.svg`](../../website/assets/favicon.svg) |
| Favicon 32 px (PNG) | [`website/assets/favicon-32.png`](../../website/assets/favicon-32.png) |

Keep clear space around the mark equal to a quarter of its width, do not
recolor the fox or stretch the tile, and use the wordmark on light
backgrounds.
