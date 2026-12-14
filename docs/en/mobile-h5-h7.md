# Mobile acceptance and H5-H7 contract

[Guide](index.md) | [Español](../es/mobile-h5-h7.md)

## Owner-selected scope

The owner selected Safari on a real iPhone and Chrome on a real Android phone,
using the shared Fox engine, not native applications. Both devices are
available to the owner. Prepare a downloadable test artifact and instructions;
do not open a LAN listener here, merge, publish, or deploy.

H5 uses a content editor as its first real application: local users, roles,
server-side sessions, and SQLite. H6 initially includes SSE, WebSockets, and
configurable OpenAI-compatible generation of typed data, including a local
provider and an explicitly selected model. Other historical integrations remain
separate work. These are approved directions, not implementation claims.

## Real-device evidence

[#81](https://github.com/lnavarrocarter/fox-framework/issues/81) delivers public
fixtures, native expected results, the actual Rust WASM Worker, a browser test
page, and a versioned report tied to source and asset hashes.

Check startup, native/WASM parity, contracts, escaped Unicode data, invalid
inputs, recovery, cancellation/recreation, responsive layout, and manual
touch/keyboard interaction. Record bounded diagnostic information, not user
content, credentials, device identifiers, or a full browsing fingerprint.
Automated results and the operator's physical-device attestation are separate.
Desktop Chromium, mobile viewport emulation, and desktop WebKit do not complete
physical iOS/Android acceptance. A browser report is not hardware attestation.

The owner runs the artifact on their equipment and returns both reports.
H7 must remain pending when either report is missing, failed, stale, or not
reviewed. A green build alone cannot make this gate pass.

## H5: identity, permissions, and persistence

[#82](https://github.com/lnavarrocarter/fox-framework/issues/82) introduces an
optional native adapter. The pure engine and core-only WASM must not gain
database, HTTP-client, password, or operating-system dependencies.

Use maintained Argon2id and cryptographic randomness, parameterized SQLite
queries, transactions, explicit schema versioning, finite busy/work/concurrency
limits, and off-thread blocking work. Hold capacity until native work actually
ends, including cancellation. Store session-token hashes rather than bearer
tokens; expire and revoke sessions and reject disabled users/currently revoked
permissions. Errors and logs must not expose passwords, tokens, hashes, SQL,
database paths, or private content.

Use secure HttpOnly host-only cookies, explicit SameSite policy, exact configured
Origin and CSRF checks on mutations. Trust no forwarding header implicitly.
Any insecure development mode must be explicit and loopback-only, with different
cookie naming from the secure mode. No automatic administrator or credentials
embedded in source.

[#83](https://github.com/lnavarrocarter/fox-framework/issues/83) exercises the
adapter in a real Fox-rendered editor. Owner manages users and publication;
editors create/update their own drafts; readers see published content only.
Check permissions inside transactional persistence operations, not only in UI
or middleware. Test cross-user isolation, login/logout/expiry/revocation,
CSRF/Origin rejection, restart persistence, and concurrent updates.
Bootstrap the first owner explicitly; do not auto-publish content.

## H6: realtime and typed generation

[#84](https://github.com/lnavarrocarter/fox-framework/issues/84) adds opt-in SSE
and WebSockets. Preserve the existing buffered Response API and default HTTP
behavior. Bound queues, event/frame/message sizes, total work, concurrency,
and lifetime. Propagate disconnect/shutdown cancellation without detached
upgraded connections. Validate WebSocket handshakes and exact explicit Origin
policy; use a maintained protocol implementation. Test real wire behavior,
backpressure, rejection, and shutdown. A response future finishing is not proof
that a stream was delivered.

[#85](https://github.com/lnavarrocarter/fox-framework/issues/85) adds an optional
HTTP adapter with explicit endpoint and model, bounded prompts/schema/upstream
bytes/time/concurrency, sanitized errors and secret handling, no automatic
redirects/retries, and explicit local-only HTTP development configuration.
Test a local mock provider; do not require credentials or call a real provider.

Model output is untrusted JSON data. Reuse `Engine::data_schema` and
`Engine::validate_data` before rendering trusted registered Fox components.
Do not automatically run generated `.fox`, scripts, tools, or autonomous agent
loops. Provider output does not become trusted template source merely because
its JSON parses. Partial streamed content must not bypass final validation.

## H7: readiness, not publication

[#86](https://github.com/lnavarrocarter/fox-framework/issues/86) tracks explicit
compatibility/deferred behavior, security review of new boundaries, distributable
packages, documentation, reference applications, support policy, and evidence
for the exact source/assets under review. Missing evidence is a failure or
pending gate, never a success-shaped default.

No stable version bump, merge, release, store submission, or deployment is
authorized. New implementation PRs remain stacked on the unmerged H3/H4 work.
Unported historical adapters remain documented as unported.
