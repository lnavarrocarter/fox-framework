# First experimental engine

The owner approved an engine-first implementation after reviewing AI authoring:
models run externally, preferably generating schema-constrained data against
reviewed templates. The engine exports contracts and returns safe diagnostics;
it does not invoke models, publish files or approve generated HTML.

The final decisions extended H1 with named closed nonrecursive records, explicit
data schema, collection literals/access and Missing for absent lookups. Invalid
access still fails; map order is not a semantic contract. Helpers must explicitly
order observable enumeration. Inputs reject unknown bindings and overrides.

One compiler/evaluator/render API serves build-time and request-time callers.
The HTML5 parser normalizes documents and rejects unsupported interpolation
contexts; URLs are interpreted by a dedicated URL library. This is not HTML
sanitization or containment of untrusted native helpers.

Defaults and accounting are specified in docs/en/engine.md and the paired
Spanish guide. Logical budgets are not heap/process or wall-clock guarantees.
H1 snapshots remain labelled historical, with current behavior in the engine
guide. Complete design-vector conformance and broader H2/H3/H4 work remain open.
