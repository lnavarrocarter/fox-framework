# Machine-readable docs: llms.txt and AGENTS.md

[Guide](index.md) | [Español](../es/llms.md)

**Status:** available. Tracked in
[#143](https://github.com/lnavarrocarter/fox-framework/issues/143).

Fox publishes its guides in two plain-text files for language models, and
keeps an `AGENTS.md` for coding agents in the repository and in every project
that `fox new` creates. They are how a model learns Fox, so they are generated
from the same guides people read and checked in CI.

## The files

| File | Where | For |
| --- | --- | --- |
| `llms.txt` | <https://lnavarrocarter.github.io/fox-framework/llms.txt> | An index: a summary, then every guide with a one-line description and a status |
| `llms-full.txt` | <https://lnavarrocarter.github.io/fox-framework/llms-full.txt> | The full text of the same guides, in the same order, except link-only ones |
| `AGENTS.md` | [repository root](../../AGENTS.md) | Agents that change Fox itself: setup, verify commands, conventions, safety rules |
| `AGENTS.md` | root of a `fox new` project | Agents that build an application with Fox |

Both text files follow the [llms.txt convention](https://llmstxt.org/): an H1,
a blockquote summary, notes, then sections of links. The last section,
**Optional**, holds design records and background that an agent can skip when
its context is short. Every page of the website links to both files in its
footer.

## Statuses

Every guide carries one status, so a model does not take a plan for a feature:

- **available:** implemented in the beta and tested in CI.
- **experimental:** implemented, but the API or language may still change.
- **design:** an approved or accepted direction, not an implementation claim.
- **planned:** not implemented.
- **reference:** background, policy or history.

In `llms-full.txt` each guide starts with its source URL, section and status.

## Point an agent at them

- **Chat or a model with a browsing tool:** give it the `llms.txt` URL and ask
  it to read the guides it needs, or paste `llms-full.txt` into the context.
- **Coding agent in a Fox project:** many coding agents read `AGENTS.md` on
  their own; for one that reads another file, such as Claude Code's
  `CLAUDE.md`, make that file point at `AGENTS.md`. The generated file links
  to both text files. Keep it and add your project's rules to it.
- **Coding agent working on Fox:** it reads the repository's `AGENTS.md`,
  which lists the exact commands that must pass before a change is done.

## How they are generated

`python3 scripts/docs.py build` generates both files from the English guides
in `docs/en/`; nothing is copied by hand. The reviewed catalog
[`website/llms.json`](../../website/llms.json) gives the order, sections,
descriptions and statuses. Every English guide must be listed there or
excluded with a reason, so the build fails when a new guide has not been
classified. A listed guide with `"full": false` appears in `llms.txt` as a
link marked "not in llms-full.txt", but its text is left out of
`llms-full.txt`. The flag means "a design this fox version does not
implement", so it is only allowed on a `design` guide, such as the
[islands ADR](islands.md): an agent does not need it to write Fox code
today, and `fox mcp` gives every hit and read of it the notice "Design, not
implemented in this fox version" (other design guides get a softer notice;
see [the MCP server](mcp.md#guide-status)). Internal pages are excluded: the press kit, release-readiness
policy, mobile acceptance procedures and historical reviews. The landing page
and the guide index are excluded because `llms.txt` replaces them.

Links become absolute URLs on the published website. Repository links point at
the commit that was built, and the same inputs always give the same bytes.

`python3 scripts/verify_website.py` checks that:

- both files are published at the site root, and every page links to them;
- every link in `llms.txt`, and every website link in `llms-full.txt`,
  reaches a published page (and its anchor);
- `llms.txt` stays under 16 KiB and `llms-full.txt` under its **400 KiB
  budget**, about 100,000 tokens, so it fits in one model context. Raise the
  budget in `scripts/llms.py` and here together, deliberately.

## Limits

The files describe the guides, not the API in full: the
[API reference](https://lnavarrocarter.github.io/fox-framework/fox_framework/index.html)
covers the `fox-framework` crate, and each adapter crate documents itself in
its rustdoc. Only English guides are included; the Spanish guides have the
same names under `/es/`. A model that reads these files can still be wrong;
the tests and checks listed in `AGENTS.md` are what verify a change.
