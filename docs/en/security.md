# Security model

[Guide](index.md) | [Español](../es/security.md)

## Status

This is a design model and implementation checklist, **not an audit,
certification or claim that the engine is secure**. The first
[experimental implementation](engine.md) is not a native-code sandbox or HTML
sanitizer. Track requirements in
[#48](https://github.com/lnavarrocarter/fox-framework/issues/48).

Current HTTP controls include buffered-body/concurrency limits, read, handler
and write deadlines (clients that stop reading release their connection),
bounded drain, sanitized internal HTTP errors and optional response headers.
These do not provide authentication, CSRF, CORS, TLS or safe template evaluation.
Parsing/body/deadline failures happen outside application middleware.

## Trust boundaries

| Boundary | Assumption and obligation |
| --- | --- |
| Project templates | Trusted author-controlled source; arbitrary uploaded templates are not supported |
| Render data | Potentially untrusted, validated and contextually encoded |
| Registered helpers | Trusted Rust application code, not a sandboxed plugin |
| Browser assets | Explicitly authored client code, independent of Rust evaluation |
| Files and output | Restricted to approved project roots and publication lists |
| Dynamic requests | Isolated context per render; no cross-user state or output reuse without a separate cache design |

Author-supplied HTML can contain scripts; the evaluator does not make malicious
template authors safe. A native helper that violates its contract is not
automatically contained merely because it was registered.

## Required engine controls

- Parse a restricted grammar; reject unsupported host execution and unknown calls.
- Encode output by HTML context. Validate URL schemes, including after decoding;
  reject unsupported script/style/event contexts rather than broadly escape.
- Dynamic URLs only where reviewed: `href` on `a`/`area`, `src` on
  `img`/`source`/`audio`/`video`/`track`, and `href` on `link` with a static
  `rel`. Stylesheet/icon/preload/manifest links accept only same-origin
  relative references. `base`, `embed`, `object`, `script`, form actions and
  any other element never take a dynamic URL.
- No unreviewed raw-HTML escape hatch or interpolation of secrets by default.
- Bound source/input/output sizes, expression/dependency depth, evaluator steps
  and helper work; detect cycles and stop before partial output.
- Isolate explicit contexts; external I/O and secret acquisition stay outside
  pure evaluation. Treat clocks, randomness and mutable globals as capabilities,
  not implicitly available conveniences.
- Report typed source diagnostics. Dynamic client errors must not disclose
  paths, data or helper internals.

The [approved resource policy](resources.md) requires finite engine ceilings,
independent render budgets, size-aware work accounting and cooperative
cancellation checks. Numerical values, exact accounting and checkpoint spacing
must be reviewed and tested in H2. Native blocking helper code cannot be safely preempted by an
ordinary async timeout; disallow it under the pure-helper contract and design
additional isolation separately if third-party execution becomes a requirement.

## Static publication and dynamic serving

Confine includes and outputs, considering traversal, symlinks, case collisions
and concurrent changes. Never overwrite arbitrary directories. Publish only
explicit assets, not `.fox` sources, environment files, credentials or build data.
Review CSP and asset policy for the actual site; static output can still contain
XSS or unsafe navigation.

Dynamic integration needs input validation, trusted-proxy policy, appropriate
TLS termination and application authentication/authorization. Rate limiting,
CSRF, session handling, cache isolation and content-security policy need their
own contracts; do not infer them from `security_headers`.

## Verification gate

H2/H3/H4 need negative fixtures for dangerous interpolation contexts, helper
capability violations, cycles, resource exhaustion, path escape and secret
publication. Add parser/evaluator fuzzing and independent security review before
relevant stable-release claims. No such review or conformance suite is claimed
complete by this documentation PR.
