# Fox documentation

[Español](../es/index.md)

Fox is becoming a Rust framework centered on `.fox` web documents, with static
compilation and dynamic rendering planned from the first engine. The current
`2.0.0-alpha.1` implements HTTP and a Rust project CLI, **not a template engine**.

## Guides

- [Getting started: available today](getting-started.md)
- [Vision and scope](vision.md)
- [Architecture: current and proposed](architecture.md)
- [Fox language: proposed specification](fox-language.md)
- [Approved type contract](types.md)
- [Approved expressions and dependency contract](expressions.md)
- [Approved Rust helper contract](helpers.md)
- [Approved resource policy](resources.md)
- [Security model and implementation requirements](security.md)
- [Migration and compatibility](migration.md)
- [Roadmap and GitHub milestones](roadmap.md)

## Reading status

**Available** means implemented in the Rust alpha. **Approved direction** means
an owner-approved design choice, not an implemented feature. **Proposed** means
a draft detail requiring review before implementation. **Planned** means future
work with no completion claim.

The `.fox` samples are proposed syntax, shown as text rather than executable
examples. The current Rust example is [the HTTP application](../../examples/hello.rs).
Source documentation is bilingual; automatic checks verify counterpart files
and local links, not translation accuracy or implementation of proposed syntax.

Tracking: [H1 #45](https://github.com/lnavarrocarter/fox-framework/issues/45).
