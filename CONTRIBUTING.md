# Contributing

Fox 2 is a Rust beta. Read `docs/migration.md` before proposing a port
of a retired 1.x feature. Acceptance criteria live in `.dev/tasks/` and GitHub
issues; old task-completion percentages are not evidence for this version.

Coding agents (and people who want the short version) start with
[AGENTS.md](AGENTS.md): setup, verify commands, conventions and safety rules.

Use the toolchain pinned in `rust-toolchain.toml`. No Node.js or npm is required.
Run the validation commands in the README before opening a PR. Integration tests
bind loopback port zero and the CLI test compiles a generated project offline
using dependencies already fetched by Cargo.

Keep routing and middleware Fox-owned. Do not introduce an HTTP application
framework, unsafe code, unsupported adapters, implicit route prefixes or global
singleton state. Use typed errors, document public APIs, and add focused tests
for new behavior. New dependencies require a ticket explaining their purpose.

Server instances bind before serving. Respect body/concurrency limits, preserve
HEAD and method semantics, and await graceful shutdown. A security-related
feature needs its own design and tests; do not implement homegrown cryptography.

Keep `docs/en/` and `docs/es/` paired and distinguish available capabilities,
approved direction and proposed details. New `.fox` examples are draft text,
not runnable examples until a conforming engine exists.

Run `python3 scripts/docs.py check` and
`python3 -m unittest discover -s scripts -p 'test_*.py'`. Build the bilingual
site with `RUSTDOCFLAGS="-D warnings" python3 scripts/docs.py build`, then open
`target/doc/index.html`. Python uses only the standard library. These checks
do not certify semantic translation equivalence or future engine behavior.

Rustdoc remains the API reference and is compiled in PR CI. Do not report
unmeasured throughput, coverage percentages or production readiness.
