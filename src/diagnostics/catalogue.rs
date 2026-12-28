//! The diagnostic code table: the single source of truth for codes, the
//! generated catalogue in `docs/{en,es}/diagnostics.md` and the mapping from
//! engine kinds and configuration messages to codes.
//!
//! Rules, enforced by tests:
//! - codes in one area are numbered 0001, 0002… in table order, without gaps;
//! - a code is never deleted or renumbered: one that is no longer emitted
//!   becomes [`Status::Reserved`] and keeps its number;
//! - a `(source, kind)` pair maps to exactly one code;
//! - every code has a title, an explanation and a hint.

use super::{Severity, Source};

/// Whether a code can still be emitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Emitted by this version of Fox.
    Active,
    /// No longer emitted. The number stays taken and is never reused.
    Reserved,
}

/// One catalogue entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeInfo {
    /// Stable code, such as `FOX-T0066`.
    pub code: &'static str,
    /// Area of the code.
    pub source: Source,
    /// What the code maps from: the engine's `Diagnostic::code` (with
    /// `resource_limit.<resource>` for limits), the exact `ConfigError`
    /// message, or a checker-defined identifier.
    pub kind: &'static str,
    /// Default severity.
    pub severity: Severity,
    /// Whether it is still emitted.
    pub status: Status,
    /// Short statement of the problem.
    pub title: &'static str,
    /// Why it is a problem and when Fox reports it.
    pub explanation: &'static str,
    /// What to change to fix it.
    pub hint: &'static str,
}

const fn entry(
    code: &'static str,
    source: Source,
    kind: &'static str,
    severity: Severity,
    text: [&'static str; 3],
) -> CodeInfo {
    CodeInfo {
        code,
        source,
        kind,
        severity,
        status: Status::Active,
        title: text[0],
        explanation: text[1],
        hint: text[2],
    }
}

/// Mark an entry that is no longer emitted. It keeps its place and number
/// forever: wrap the existing entry, never delete it.
const fn reserved(mut info: CodeInfo) -> CodeInfo {
    info.status = Status::Reserved;
    info
}

const fn t(code: &'static str, kind: &'static str, text: [&'static str; 3]) -> CodeInfo {
    entry(code, Source::Template, kind, Severity::Error, text)
}

const fn c(code: &'static str, kind: &'static str, text: [&'static str; 3]) -> CodeInfo {
    entry(code, Source::Config, kind, Severity::Error, text)
}

const fn k(code: &'static str, kind: &'static str, text: [&'static str; 3]) -> CodeInfo {
    entry(code, Source::Contract, kind, Severity::Error, text)
}

/// Every code, in numbering order.
pub fn catalogue() -> &'static [CodeInfo] {
    CATALOGUE
}

/// Find a code's entry.
pub fn lookup(code: &str) -> Option<&'static CodeInfo> {
    CATALOGUE.iter().find(|info| info.code == code)
}

/// Find the entry a `(source, kind)` pair maps to.
pub(crate) fn by_kind(source: Source, kind: &str) -> Option<&'static CodeInfo> {
    CATALOGUE
        .iter()
        .find(|info| info.source == source && info.kind == kind)
}

/// The fallback entry of an area, used when a kind has no code yet.
pub(crate) fn unclassified(source: Source) -> &'static CodeInfo {
    by_kind(source, "unclassified").expect("every mapped area has a fallback")
}

/// The catalogue as Markdown tables, one per area, as embedded in the guides.
pub fn catalogue_markdown() -> String {
    let mut out = String::new();
    for (source, heading) in [
        (Source::Template, "Templates (`FOX-T`)"),
        (Source::Config, "Configuration (`FOX-C`)"),
        (Source::Contract, "Contract files (`FOX-K`)"),
        (Source::Project, "Project checker (`FOX-P`)"),
        (Source::Generator, "Generators (`FOX-G`)"),
    ] {
        out.push_str(&format!(
            "### {heading}\n\n| Code | Maps from | Severity | Title | Explanation | Fix |\n| --- | --- | --- | --- | --- | --- |\n"
        ));
        for info in CATALOGUE.iter().filter(|info| info.source == source) {
            let severity = match info.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            };
            let title = match info.status {
                Status::Active => info.title.to_owned(),
                Status::Reserved => format!("(reserved) {}", info.title),
            };
            out.push_str(&format!(
                "| `{}` | `{}` | {} | {} | {} | {} |\n",
                info.code,
                info.kind.replace('|', "\\|"),
                severity,
                cell(&title),
                cell(info.explanation),
                cell(info.hint)
            ));
        }
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

static CATALOGUE: &[CodeInfo] = &[
    // Templates: registration and engine setup.
    t(
        "FOX-T0001",
        "unclassified",
        [
            "Unclassified template failure",
            "The engine reported a kind that has no code in this catalogue. This is a gap in Fox, not in your project.",
            "Read the message for the engine kind and report it at https://github.com/lnavarrocarter/fox-framework/issues so it gets a code.",
        ],
    ),
    t(
        "FOX-T0002",
        "invalid_record_registration",
        [
            "Invalid or duplicate record name",
            "`EngineBuilder::record` (or a `records` entry in `fox.site.json`) used a name that is not an ASCII identifier or was already registered.",
            "Use a unique name of ASCII letters, digits and `_` that does not start with a digit, such as `Page` or `Card`.",
        ],
    ),
    t(
        "FOX-T0003",
        "invalid_helper_registration",
        [
            "Invalid or duplicate helper registration",
            "A helper name must be dot-separated ASCII identifiers, its version must not be empty, and a name can be registered only once, even across versions.",
            "Give the helper a unique name such as `text.upper` and a non-empty version such as `\"1\"`.",
        ],
    ),
    t(
        "FOX-T0004",
        "unknown_data_type",
        [
            "Data type is not a registered record",
            "The engine's `data` root names a record (the `EngineBuilder::new` argument or `data_type` in `fox.site.json`) that was never registered.",
            "Register a record with exactly that name, or change the data type to an existing record.",
        ],
    ),
    t(
        "FOX-T0005",
        "invalid_record_field",
        [
            "Invalid or duplicate record field",
            "A record field name is not an ASCII identifier or appears twice in the same record.",
            "Rename the field to a unique identifier of ASCII letters, digits and `_`.",
        ],
    ),
    t(
        "FOX-T0006",
        "recursive_record",
        [
            "Record refers to itself",
            "A record type contains itself directly or through other records. Fox types are finite trees, so recursive records are rejected.",
            "Break the cycle: use a separate record for the nested level, or an array of a non-recursive record.",
        ],
    ),
    t(
        "FOX-T0007",
        "unknown_type",
        [
            "Unknown type name",
            "A field, helper or declaration uses a named type that is not a registered record.",
            "Register the record, or use a built-in type: `string`, `number`, `boolean`, `T[]`, `map<T>` or `T | null`.",
        ],
    ),
    t(
        "FOX-T0008",
        "invalid_depth_limit",
        [
            "Invalid depth limit",
            "`Limits::depth` must be between 1 and 128.",
            "Set `depth` to a value from 1 to 128, or keep `Limits::default()`.",
        ],
    ),
    // Templates: declarations and expressions.
    t(
        "FOX-T0009",
        "syntax_error",
        [
            "Syntax error",
            "The declaration or expression does not follow the `.fox` grammar, for example a missing `;`, `=>` or closing parenthesis.",
            "Compare the declaration with `Input::name: type = () => expression;` and close every string, parenthesis and brace.",
        ],
    ),
    t(
        "FOX-T0010",
        "invalid_identifier",
        [
            "Invalid identifier",
            "Identifiers are case-sensitive ASCII: letters, digits and `_`, not starting with a digit. Accented letters and other Unicode are rejected.",
            "Rename it with ASCII letters, digits and `_`, for example `titulo` instead of `título`.",
        ],
    ),
    t(
        "FOX-T0011",
        "invalid_type",
        [
            "Invalid type syntax",
            "A type annotation could not be parsed.",
            "Write a type as `string`, `number`, `boolean`, a record name, `T[]`, `map<T>` or `T | null`.",
        ],
    ),
    t(
        "FOX-T0012",
        "invalid_string",
        [
            "Invalid string literal",
            "A string literal is not closed or uses an escape JSON does not allow. Expression strings use JSON rules: double quotes only.",
            "Close the string with `\"` and use JSON escapes such as `\\n`, `\\\"` and `\\u00e9`.",
        ],
    ),
    t(
        "FOX-T0013",
        "invalid_number",
        [
            "Invalid number",
            "A number literal or value is not a finite JSON number, for example `01`, `1.` or `+1`.",
            "Write numbers as JSON does: no leading zeros, no leading `+`, digits after a decimal point.",
        ],
    ),
    t(
        "FOX-T0014",
        "non_finite_number",
        [
            "Number is not finite",
            "A literal or a computed `+` overflowed to infinity. Fox numbers are finite binary64 values.",
            "Use smaller numbers, or check the operands before adding them.",
        ],
    ),
    t(
        "FOX-T0015",
        "invalid_literal",
        [
            "Unsupported literal",
            "Internal guard: a literal that is not a string, number, boolean or null reached type analysis. The parser does not produce one today.",
            "Use a scalar literal here, or move the value into typed data.",
        ],
    ),
    t(
        "FOX-T0016",
        "duplicate_input",
        [
            "Input declared twice",
            "Two `Input::` declarations in the same module use the same name.",
            "Rename or delete one of the declarations.",
        ],
    ),
    t(
        "FOX-T0017",
        "nonliteral_default",
        [
            "Default value is not a literal",
            "An `Input::` default after `=` must be a literal. Calculations need the arrow form.",
            "Write `= \"value\"` for a default, or `= () => expression` for a computed input.",
        ],
    ),
    t(
        "FOX-T0018",
        "optional_computed_input",
        [
            "Computed input marked optional",
            "A computed input (`= () => ...`) always has a value, so `?` is not allowed on it.",
            "Remove the `?`. If the result can be absent, declare the type as `T | null` and use `??`.",
        ],
    ),
    t(
        "FOX-T0019",
        "expected_map_key",
        [
            "Object key must be a string",
            "Keys in an object literal (for example component `props`) must be JSON string literals.",
            "Quote the key: `{\"name\": value}`.",
        ],
    ),
    t(
        "FOX-T0020",
        "duplicate_map_key",
        [
            "Object key repeated",
            "The same key appears twice in one object literal.",
            "Remove the duplicate key.",
        ],
    ),
    // Templates: names and types.
    t(
        "FOX-T0021",
        "unknown_input",
        [
            "Unknown input",
            "`inputs.name` refers to an input that is not declared in this module. Names are case-sensitive.",
            "Declare it with `Input::name: type;` or fix the spelling.",
        ],
    ),
    t(
        "FOX-T0022",
        "unknown_local",
        [
            "Unknown local",
            "`locals.name` refers to a name that no enclosing `<fox:each as=\"name\">` binds. Components do not see their caller's locals.",
            "Use the name from the enclosing `fox:each`, or pass the value to the component through `props`.",
        ],
    ),
    t(
        "FOX-T0023",
        "unknown_helper",
        [
            "Unknown helper",
            "`helpers.name(...)` calls a helper that is not registered on the engine. Fox has no built-in helpers.",
            "Register it with `EngineBuilder::helper`, or fix the name.",
        ],
    ),
    t(
        "FOX-T0024",
        "unknown_record_field",
        [
            "Unknown record field",
            "An expression reads a field the record does not declare, or data has a key the record does not declare. Records are closed.",
            "Fix the field name, or add the field to the record type.",
        ],
    ),
    t(
        "FOX-T0025",
        "expected_input_member",
        [
            "`inputs` used without a member",
            "`inputs` is a namespace, not a value.",
            "Read one input: `inputs.name`.",
        ],
    ),
    t(
        "FOX-T0026",
        "expected_local_member",
        [
            "`locals` used without a member",
            "`locals` is a namespace, not a value.",
            "Read one local: `locals.name`.",
        ],
    ),
    t(
        "FOX-T0027",
        "arity_mismatch",
        [
            "Wrong number of helper arguments",
            "A helper call passes a different number of arguments than the helper's registered parameters.",
            "Pass exactly the parameters the helper declares.",
        ],
    ),
    t(
        "FOX-T0028",
        "argument_type_mismatch",
        [
            "Helper argument has the wrong type",
            "An argument's static type does not fit the helper parameter type. A value that may be missing does not fit a required parameter.",
            "Pass a value of the parameter type; use `?? fallback` for optional values.",
        ],
    ),
    t(
        "FOX-T0029",
        "addition_type_mismatch",
        [
            "`+` operands do not match",
            "`+` adds two numbers or joins two strings. It never converts between types.",
            "Make both sides strings or both numbers; format numbers with a registered helper.",
        ],
    ),
    t(
        "FOX-T0030",
        "result_type_mismatch",
        [
            "Value does not fit the declared type",
            "An input's default, computed result or component prop does not fit the declared type, including a possibly missing value for a non-optional type.",
            "Change the expression or the declared type; use `?? fallback` or `T | null` for values that may be absent.",
        ],
    ),
    t(
        "FOX-T0031",
        "invalid_access_type",
        [
            "Member or index access on the wrong type",
            "`.field` needs a record and `[index]` needs an array or a map; the value here is another type.",
            "Check the declared type of the value you read from.",
        ],
    ),
    t(
        "FOX-T0032",
        "expected_array",
        [
            "Value is not an array",
            "`<fox:each items=\"...\">` needs an array; this value is not one, or may be null or missing.",
            "Point `items` at a required array (`T[]`), not an optional or nullable one.",
        ],
    ),
    t(
        "FOX-T0033",
        "dependency_cycle",
        [
            "Computed inputs depend on each other",
            "Computed inputs form a cycle, even through a branch that would not run.",
            "Make one of the inputs a literal default or external binding to break the cycle.",
        ],
    ),
    // Templates: modules and composition.
    t(
        "FOX-T0034",
        "invalid_module_id",
        [
            "Invalid module ID",
            "Module IDs are relative virtual paths ending in `.fox`, without `..`, `.` segments, escapes or absolute paths.",
            "Use an ID like `components/card.fox`.",
        ],
    ),
    t(
        "FOX-T0035",
        "unknown_module",
        [
            "Unknown module",
            "A `Use::` import or the entry names a module that is not in the bundle's sources.",
            "Add the module to the sources (or to `templates` in `fox.site.json`), or fix the path.",
        ],
    ),
    t(
        "FOX-T0036",
        "module_cycle",
        [
            "Modules import each other",
            "`Use::` imports form a cycle, even if a component is never rendered.",
            "Remove one of the imports so the module graph is a tree.",
        ],
    ),
    t(
        "FOX-T0037",
        "entry_requires_document",
        [
            "Entry module is a fragment",
            "The module a bundle starts from must be a complete document, not a `Fragment::`.",
            "Use a document module as the page template, and import fragments from it.",
        ],
    ),
    t(
        "FOX-T0038",
        "invalid_import",
        [
            "Invalid `Use::` import",
            "An import must be `Use::alias = \"path.fox\";` with an identifier alias and a plain string path, imported once.",
            "Write `Use::card = \"card.fox\";` without escapes in the path.",
        ],
    ),
    t(
        "FOX-T0039",
        "duplicate_fragment",
        [
            "`Fragment::` declared twice",
            "A module declares its fragment category once.",
            "Keep one `Fragment::flow;` or `Fragment::phrasing;`.",
        ],
    ),
    t(
        "FOX-T0040",
        "invalid_fragment_category",
        [
            "Unknown fragment category",
            "A fragment is `flow` (block content) or `phrasing` (inline content).",
            "Write `Fragment::flow;` or `Fragment::phrasing;`.",
        ],
    ),
    t(
        "FOX-T0041",
        "invalid_slot",
        [
            "Invalid `Slot::` declaration",
            "A slot is declared as `Slot::name: flow;`, `Slot::name: phrasing;` or optional with `Slot::name?: flow;`.",
            "Use an identifier name and a `flow` or `phrasing` category.",
        ],
    ),
    t(
        "FOX-T0042",
        "unknown_control",
        [
            "Unknown `fox:` element",
            "The only control elements are `fox:component`, `fox:fill`, `fox:slot`, `fox:each` and `fox:if`.",
            "Use one of those, or remove the `fox:` prefix for plain HTML.",
        ],
    ),
    t(
        "FOX-T0043",
        "invalid_control_syntax",
        [
            "Malformed `fox:` element",
            "A control element's tag is not well formed: attributes must be quoted and the tag must end with `>`. Self-closing controls are not allowed.",
            "Write the control as `<fox:if test=\"...\">...</fox:if>` with quoted attributes and an explicit closing tag.",
        ],
    ),
    t(
        "FOX-T0044",
        "duplicate_control_attribute",
        [
            "Control attribute repeated",
            "An attribute appears twice on a `fox:` element.",
            "Remove the duplicate attribute.",
        ],
    ),
    t(
        "FOX-T0045",
        "invalid_control_attributes",
        [
            "Wrong attributes on a `fox:` element",
            "Each control takes exactly its attributes: `component` `name` and `props`, `fill` and `slot` `name`, `each` `items` and `as`, `if` `test`.",
            "Add the missing attributes and remove any others.",
        ],
    ),
    t(
        "FOX-T0046",
        "mismatched_control",
        [
            "Closing tag does not match",
            "A `</fox:...>` closes a different control than the one that is open.",
            "Close controls in reverse order of opening.",
        ],
    ),
    t(
        "FOX-T0047",
        "unclosed_control",
        [
            "Control element never closed",
            "A `<fox:...>` element has no matching closing tag.",
            "Add the closing tag, such as `</fox:each>`.",
        ],
    ),
    t(
        "FOX-T0048",
        "unexpected_control_close",
        [
            "Closing tag without an opening tag",
            "A `</fox:...>` appears where no control is open.",
            "Remove it, or add the matching opening tag.",
        ],
    ),
    t(
        "FOX-T0049",
        "unknown_component",
        [
            "Unknown component",
            "`<fox:component name=\"...\">` names an alias that no `Use::` import in this module defines.",
            "Import it first: `Use::card = \"card.fox\";`, then use `name=\"card\"`.",
        ],
    ),
    t(
        "FOX-T0050",
        "props_not_object",
        [
            "`props` is not an object literal",
            "A component's `props` must be an object literal such as `{\"title\": data.title}`.",
            "Write `props='{\"name\": expression}'`, or `props='{}'` for none.",
        ],
    ),
    t(
        "FOX-T0051",
        "unknown_binding",
        [
            "Value for an undeclared input",
            "Render bindings or component props set an input the module does not declare.",
            "Remove the key, or declare the input in the target module.",
        ],
    ),
    t(
        "FOX-T0052",
        "computed_override",
        [
            "Value for a computed input",
            "Computed inputs (`= () => ...`) cannot be overridden by bindings or props.",
            "Remove the key, or make the input a literal default if callers should set it.",
        ],
    ),
    t(
        "FOX-T0053",
        "missing_required",
        [
            "Required input has no value",
            "An input without `?` or a default got no binding or prop. This also applies to nullable types.",
            "Pass a value for it, give it a default, or mark it optional with `?`.",
        ],
    ),
    t(
        "FOX-T0054",
        "content_outside_fill",
        [
            "Content outside `fox:fill`",
            "Inside `<fox:component>`, only `<fox:fill>` elements and whitespace are allowed.",
            "Wrap the content in `<fox:fill name=\"slot\">...</fox:fill>`.",
        ],
    ),
    t(
        "FOX-T0055",
        "fill_outside_component",
        [
            "`fox:fill` outside a component",
            "`<fox:fill>` is only valid as a direct child of `<fox:component>`.",
            "Move it inside the component it fills.",
        ],
    ),
    t(
        "FOX-T0056",
        "unknown_fill",
        [
            "Fill for a slot the component does not declare",
            "`<fox:fill name=\"...\">` names a slot the component has no `Slot::` for.",
            "Fix the slot name, or declare the slot in the component.",
        ],
    ),
    t(
        "FOX-T0057",
        "duplicate_fill",
        [
            "Slot filled twice",
            "Two `<fox:fill>` elements in one component use the same slot name.",
            "Merge them into one fill.",
        ],
    ),
    t(
        "FOX-T0058",
        "missing_required_fill",
        [
            "Required slot not filled",
            "A component's required slot (declared without `?`) has no `<fox:fill>`, or the entry module itself declares a required slot.",
            "Add `<fox:fill name=\"slot\">`, or declare the slot optional with `Slot::name?: flow;`.",
        ],
    ),
    t(
        "FOX-T0059",
        "unknown_slot",
        [
            "Unknown slot",
            "`<fox:slot name=\"...\">` names a slot this module does not declare.",
            "Declare it with `Slot::name: flow;`, or fix the name.",
        ],
    ),
    t(
        "FOX-T0060",
        "slot_has_content",
        [
            "`fox:slot` has content",
            "A slot insertion point must be empty; callers provide its content with `fox:fill`.",
            "Remove the content between `<fox:slot>` and `</fox:slot>`.",
        ],
    ),
    t(
        "FOX-T0061",
        "multiple_slot_insertions",
        [
            "Slot inserted more than once",
            "Each slot can appear once in its module, even across `fox:if` branches.",
            "Keep a single `<fox:slot>` for each slot name.",
        ],
    ),
    t(
        "FOX-T0062",
        "shadowed_local",
        [
            "Local name already in use",
            "`<fox:each as=\"...\">` reuses a name an enclosing `fox:each` already binds, or uses `locals`.",
            "Choose a different `as` name.",
        ],
    ),
    // Templates: HTML.
    t(
        "FOX-T0063",
        "unknown_interpolation",
        [
            "Interpolation names an undeclared input",
            "`$name` in HTML must name an `Input::` declared in the same module. Components do not see their caller's inputs.",
            "Declare `Input::name: type ...;` in this module, pass it as a prop, or fix the spelling.",
        ],
    ),
    t(
        "FOX-T0064",
        "unsupported_legacy_interpolation",
        [
            "Legacy `{{ }}` interpolation",
            "Fox 2 does not support `{{name}}` interpolation; it is rejected rather than silently output.",
            "Use `$name` with a declared input.",
        ],
    ),
    t(
        "FOX-T0065",
        "unsupported_legacy_directive",
        [
            "Legacy Fox 1 directive",
            "`Exec::`, `<action>` and `<loading>` from Fox 1 are not executable in Fox 2 and are rejected.",
            "Compute values in Rust or with computed inputs and registered helpers.",
        ],
    ),
    t(
        "FOX-T0066",
        "unsupported_html_element",
        [
            "Unsupported HTML element",
            "Elements that run code, load plugins, rebase the document or would be restructured by the browser (such as `script`, `iframe`, `base`, or a `div` inside `select`) are rejected.",
            "Remove the element; serve scripts as static assets and keep `select` children to `option` and `optgroup`.",
        ],
    ),
    t(
        "FOX-T0067",
        "unsupported_interpolation_context",
        [
            "Interpolation in an unsafe position",
            "`$name` is allowed in text and in ordinary quoted attribute values, not in tag or attribute names, event handlers, `srcdoc`, comments, `script`/`style` or other attributes Fox cannot encode safely.",
            "Move the value into element text or a supported quoted attribute.",
        ],
    ),
    t(
        "FOX-T0068",
        "reserved_html_marker",
        [
            "Reserved internal marker in source",
            "The source contains text that Fox reserves for its own control markers (`fox-internal-…`), possibly written with character references.",
            "Remove or rename that text.",
        ],
    ),
    t(
        "FOX-T0069",
        "fragment_document_wrapper",
        [
            "Fragment contains document tags",
            "A `Fragment::` module cannot contain `<!DOCTYPE>`, `<html>`, `<head>` or `<body>`.",
            "Remove the wrapper tags, or make the module a document by removing `Fragment::`.",
        ],
    ),
    t(
        "FOX-T0070",
        "fragment_category_mismatch",
        [
            "Block content in an inline position",
            "A `flow` fragment or slot is used where only phrasing (inline) content is allowed, for example inside `<p>`.",
            "Declare the component `Fragment::phrasing;` with inline content only, or move it to a block container.",
        ],
    ),
    t(
        "FOX-T0071",
        "document_component_context",
        [
            "Document component in the wrong place",
            "A component that is a whole document can only be the direct child of the entry document's root.",
            "Make the component a `Fragment::`, or render it as its own page.",
        ],
    ),
    t(
        "FOX-T0072",
        "nested_interactive_content",
        [
            "Interactive content nested in interactive content",
            "A link, button or form would end up inside another link, button or form, which browsers restructure.",
            "Move the inner element outside the outer one.",
        ],
    ),
    t(
        "FOX-T0073",
        "invalid_control_context",
        [
            "`fox:` element in an unsupported parent",
            "Control elements must sit in ordinary flow containers, not in tables, `select`, foreign content such as SVG, or elements the parser restructures.",
            "Wrap the control in a container such as `div`, `section` or `li`.",
        ],
    ),
    t(
        "FOX-T0074",
        "invalid_control_marker",
        [
            "Internal control marker out of place",
            "Internal guard: a control's internal marker was lost or moved by HTML parsing. More specific errors are reported first today.",
            "Close every HTML element properly around the `fox:` element.",
        ],
    ),
    t(
        "FOX-T0075",
        "invalid_html_tree",
        [
            "HTML that the parser would restructure",
            "Internal guard: building the HTML tree would have created a cycle or reparented the document. The HTML parser does not produce such trees today.",
            "Fix the nesting so that every element is closed inside its parent.",
        ],
    ),
    // Templates: data, bindings and rendering.
    t(
        "FOX-T0076",
        "bindings_not_object",
        [
            "Bindings are not a JSON object",
            "Render bindings must be a JSON object keyed by input name.",
            "Pass `{}` or an object such as `{\"title\": \"Fox\"}`.",
        ],
    ),
    t(
        "FOX-T0077",
        "type_mismatch",
        [
            "Value has the wrong type",
            "A data or binding value does not match its declared type.",
            "Change the value to the declared type, or change the type.",
        ],
    ),
    t(
        "FOX-T0078",
        "missing_record_field",
        [
            "Required record field missing in data",
            "Data for a record omits a field that is not optional.",
            "Add the field to the data, or declare it optional.",
        ],
    ),
    t(
        "FOX-T0079",
        "unresolved_input",
        [
            "Input read before it has a value",
            "Render-time guard: an expression read an input that was not resolved. Static analysis orders computed inputs so this does not happen today.",
            "Check the dependency order of computed inputs, and report it if it persists.",
        ],
    ),
    t(
        "FOX-T0080",
        "missing_result",
        [
            "Expression produced no value",
            "Render-time guard: a computed input or prop evaluated to missing where a value is required. Static analysis reports `FOX-T0030` first.",
            "Add `?? fallback` to the expression.",
        ],
    ),
    t(
        "FOX-T0081",
        "missing_access",
        [
            "Member read on a missing value",
            "Render-time guard: `.field` or `[index]` was applied to a missing value. Static analysis reports `FOX-T0031` first.",
            "Add `?? fallback` before reading members of optional values.",
        ],
    ),
    t(
        "FOX-T0082",
        "missing_index",
        [
            "Index is missing",
            "Render-time guard: an index expression evaluated to missing. Static analysis reports `FOX-T0031` first.",
            "Make the index a required value, or provide a fallback.",
        ],
    ),
    t(
        "FOX-T0083",
        "invalid_access",
        [
            "Member read on a non-record value",
            "Render-time guard: `.field` was applied to a value that is not an object. Static analysis rejects such access first.",
            "Check that the data matches the declared record type.",
        ],
    ),
    t(
        "FOX-T0084",
        "invalid_index",
        [
            "Invalid array index",
            "An array index must be a non-negative integer that fits the platform.",
            "Use an index such as `[0]`; use `?? fallback` for indexes that may be out of range.",
        ],
    ),
    t(
        "FOX-T0085",
        "missing_collection_value",
        [
            "Missing value inside an array or object literal",
            "Render-time guard: an element of a collection literal evaluated to missing. Static analysis reports `FOX-T0030` first.",
            "Add `?? fallback` to that element.",
        ],
    ),
    t(
        "FOX-T0086",
        "missing_argument",
        [
            "Helper argument is missing",
            "Render-time guard: a helper argument evaluated to missing. Static analysis reports `FOX-T0028` first.",
            "Add `?? fallback` to the argument.",
        ],
    ),
    t(
        "FOX-T0087",
        "helper_failure",
        [
            "Helper failed",
            "A registered helper returned an error. Its details are not exposed in the diagnostic.",
            "Check the helper's inputs and its own logs or tests.",
        ],
    ),
    t(
        "FOX-T0088",
        "helper_return_type_mismatch",
        [
            "Helper returned the wrong type",
            "A helper's result does not match its registered return type.",
            "Fix the helper so it returns its declared type, or correct the declaration.",
        ],
    ),
    t(
        "FOX-T0089",
        "non_scalar_interpolation",
        [
            "Array or object interpolated",
            "`$name` outputs strings, numbers, booleans and null only; arrays and maps must be iterated or formatted.",
            "Use `<fox:each>` for arrays, or a helper that formats the collection as a string.",
        ],
    ),
    t(
        "FOX-T0090",
        "invalid_dynamic_url",
        [
            "Unsafe or invalid URL value",
            "A value interpolated into a URL attribute (`href`, `src`, `action`…) at render time is not a valid URL, contains control characters, or uses a scheme other than http(s) (`href` also allows `mailto:` and `tel:`); some attributes also require a same-origin URL.",
            "Use relative or http(s) URLs in data; validate user-supplied URLs before rendering.",
        ],
    ),
    t(
        "FOX-T0091",
        "increased_render_limit",
        [
            "Render limit above the engine limit",
            "`RenderOptions::limits` can only lower the engine's limits for one render.",
            "Use limits no greater than the engine's, or raise them on the `EngineBuilder`.",
        ],
    ),
    t(
        "FOX-T0092",
        "cancelled",
        [
            "Render or compile cancelled",
            "The host cancelled the operation through `Cancellation`.",
            "Nothing to fix in the template; retry if the cancellation was unintended.",
        ],
    ),
    // Templates: resource limits.
    t(
        "FOX-T0093",
        "resource_limit.source_bytes",
        [
            "Template source too large",
            "The template or bundle source exceeds `Limits::source_bytes`.",
            "Split the template into components, or raise `source_bytes` on the engine.",
        ],
    ),
    t(
        "FOX-T0094",
        "resource_limit.input_bytes",
        [
            "Data value too large",
            "Data, bindings or a value built at render time exceed `Limits::input_bytes`.",
            "Send less data, or raise `input_bytes` on the engine.",
        ],
    ),
    t(
        "FOX-T0095",
        "resource_limit.output_bytes",
        [
            "Rendered HTML too large",
            "The output exceeds `Limits::output_bytes`.",
            "Render less content (paginate), or raise `output_bytes`.",
        ],
    ),
    t(
        "FOX-T0096",
        "resource_limit.work",
        [
            "Work budget exhausted",
            "Compiling or rendering used more than `Limits::work` units.",
            "Reduce iteration or template size, or raise `work`.",
        ],
    ),
    t(
        "FOX-T0097",
        "resource_limit.depth",
        [
            "Nesting too deep",
            "Expressions, data, types or components nest deeper than `Limits::depth`.",
            "Flatten the structure, or raise `depth` (at most 128).",
        ],
    ),
    t(
        "FOX-T0098",
        "resource_limit.modules",
        [
            "Too many modules",
            "A bundle has more than 128 modules.",
            "Split the site into smaller bundles.",
        ],
    ),
    // Configuration.
    c(
        "FOX-C0001",
        "unclassified",
        [
            "Unclassified configuration error",
            "A configuration error has no code in this catalogue. This is a gap in Fox, not in your project.",
            "Read the message and report it at https://github.com/lnavarrocarter/fox-framework/issues so it gets a code.",
        ],
    ),
    c(
        "FOX-C0002",
        "max_body_bytes must be between 1 and isize::MAX",
        [
            "Invalid `max_body_bytes`",
            "`ServerConfig::max_body_bytes` is zero or larger than the platform can address.",
            "Set `max_body_bytes` to a positive size, such as `1024 * 1024`.",
        ],
    ),
    c(
        "FOX-C0003",
        "request, write and shutdown timeouts must be positive",
        [
            "Zero server timeout",
            "`request_timeout`, `write_timeout` and `shutdown_timeout` in `ServerConfig` must all be greater than zero.",
            "Use positive durations, such as `Duration::from_secs(30)`.",
        ],
    ),
    c(
        "FOX-C0004",
        "timeouts exceed the supported clock range",
        [
            "Server timeout too large",
            "A `ServerConfig` timeout cannot be added to the current time without overflowing the monotonic clock.",
            "Use realistic timeouts (seconds or minutes), not `Duration::MAX`.",
        ],
    ),
    c(
        "FOX-C0005",
        "max_connections is outside the supported range",
        [
            "Invalid `max_connections`",
            "`ServerConfig::max_connections` must be between 1 and Tokio's semaphore maximum.",
            "Set `max_connections` to a positive number such as `1024`.",
        ],
    ),
    c(
        "FOX-C0006",
        "health endpoint paths must be valid routes that do not conflict with existing routes",
        [
            "Health endpoint path conflicts or is invalid",
            "`HealthConfig::liveness_path` or `readiness_path` is not a valid route, or is already registered.",
            "Use unused absolute paths such as `/health` and `/ready`.",
        ],
    ),
    c(
        "FOX-C0007",
        "health endpoint paths must differ",
        [
            "Liveness and readiness paths are equal",
            "`HealthConfig` needs two different paths.",
            "Give `liveness_path` and `readiness_path` different values.",
        ],
    ),
    c(
        "FOX-C0008",
        "health cache_ttl must be at most 60 seconds",
        [
            "Health `cache_ttl` too long",
            "Readiness results may be cached for at most 60 seconds.",
            "Set `cache_ttl` to 60 seconds or less.",
        ],
    ),
    c(
        "FOX-C0009",
        "health total_timeout must be between 1 ns and 60 seconds",
        [
            "Invalid health `total_timeout`",
            "The total readiness deadline must be positive and at most 60 seconds.",
            "Set `total_timeout` between 1 ns and 60 seconds, for example 5 seconds.",
        ],
    ),
    c(
        "FOX-C0010",
        "health shutdown_grace must be at most 300 seconds",
        [
            "Health `shutdown_grace` too long",
            "The draining grace period is capped at 300 seconds.",
            "Set `shutdown_grace` to 300 seconds or less.",
        ],
    ),
    c(
        "FOX-C0011",
        "health check names must be 1-64 bytes of lowercase letters, digits, '-', '_' or '.'",
        [
            "Invalid health check name",
            "Health check names appear in readiness output and must be short lowercase identifiers.",
            "Rename the check, for example `database` or `cache.redis`.",
        ],
    ),
    c(
        "FOX-C0012",
        "health check timeouts must be positive",
        [
            "Zero health check timeout",
            "Each health check needs a positive timeout.",
            "Return a positive `Duration` from the check's `timeout()`.",
        ],
    ),
    c(
        "FOX-C0013",
        "at most 64 health checks may be registered",
        [
            "Too many health checks",
            "An app can register at most 64 health checks.",
            "Combine related checks into one.",
        ],
    ),
    c(
        "FOX-C0014",
        "health check names must be unique",
        [
            "Health check registered twice",
            "Two health checks share a name.",
            "Give each check a unique name.",
        ],
    ),
    c(
        "FOX-C0015",
        "health endpoints are already mounted",
        [
            "Health endpoints mounted twice",
            "`App::health_endpoints` can be called once per app.",
            "Call `health_endpoints` once, with the final `HealthConfig`.",
        ],
    ),
    c(
        "FOX-C0016",
        "observation event capacity must not exceed 4096",
        [
            "Observation capacity too large",
            "`Observability::new` keeps at most 4096 recent events.",
            "Use a capacity from 0 to 4096.",
        ],
    ),
    c(
        "FOX-C0017",
        "render concurrency is outside the supported range",
        [
            "Invalid render concurrency",
            "`HttpRenderer::new` needs a concurrency between 1 and Tokio's semaphore maximum.",
            "Use a positive concurrency such as the number of CPU cores.",
        ],
    ),
    c(
        "FOX-C0018",
        "invalid finite stream limits",
        [
            "Invalid stream limits",
            "`StreamLimits` must be finite and consistent: queue 1–256, item 1 byte–1 MiB, total at least one item, positive counts and lifetime.",
            "Start from `StreamLimits::default()` and change one field at a time.",
        ],
    ),
    c(
        "FOX-C0019",
        "invalid WebSocket origin",
        [
            "WebSocket origin is not a URL",
            "An entry in `WebSocketOrigins::new` cannot be parsed as a URL.",
            "Write origins as `https://example.com`.",
        ],
    ),
    c(
        "FOX-C0020",
        "invalid or duplicate WebSocket origin",
        [
            "WebSocket origin not canonical or repeated",
            "Origins must be canonical http(s) origins with no path or trailing slash, unique, at most 64 and 2048 bytes each.",
            "Use the exact origin form, such as `https://example.com`, once.",
        ],
    ),
    c(
        "FOX-C0021",
        "invalid finite room limits",
        [
            "Invalid room limits",
            "`RoomsConfig` counts, queue capacity and message size must be within their documented bounds.",
            "Start from `RoomsConfig::default()` and keep every limit positive and within bounds.",
        ],
    ),
    c(
        "FOX-C0022",
        "CORS origins and methods must not be empty",
        [
            "Empty CORS allowlist",
            "`CorsConfig` needs at least one origin and one method.",
            "List the exact origins and methods the browser client uses.",
        ],
    ),
    c(
        "FOX-C0023",
        "CORS requires canonical HTTP(S) origins",
        [
            "CORS origin not canonical",
            "CORS origins must be exact http(s) origins: no wildcard, path, credentials or trailing slash.",
            "Use origins such as `https://app.example.com`.",
        ],
    ),
    c(
        "FOX-C0024",
        "invalid CORS origin header",
        [
            "CORS origin is not a valid header value",
            "A canonical origin could not be encoded as a header value. This is a defensive check.",
            "Use an ASCII origin.",
        ],
    ),
    c(
        "FOX-C0025",
        "CORS wildcard methods are not supported",
        [
            "CORS wildcard method",
            "Fox requires explicit CORS methods; `*` is rejected.",
            "List the methods, such as `GET` and `POST`.",
        ],
    ),
    c(
        "FOX-C0026",
        "invalid CORS method list",
        [
            "CORS methods cannot be encoded",
            "The method list could not be encoded as a header value. This is a defensive check.",
            "Use standard method names.",
        ],
    ),
    c(
        "FOX-C0027",
        "invalid CORS header name",
        [
            "Invalid CORS header name",
            "An allowed header is not a valid HTTP header name.",
            "Use header names such as `content-type`.",
        ],
    ),
    c(
        "FOX-C0028",
        "CORS wildcard headers are not supported",
        [
            "CORS wildcard header",
            "Fox requires explicit CORS headers; `*` is rejected.",
            "List the request headers the client sends.",
        ],
    ),
    c(
        "FOX-C0029",
        "invalid CORS header list",
        [
            "CORS headers cannot be encoded",
            "The header list could not be encoded as a header value. This is a defensive check.",
            "Use standard header names.",
        ],
    ),
    c(
        "FOX-C0030",
        "rate limits must be finite and positive",
        [
            "Invalid rate limit",
            "`RateLimitConfig` capacity, `max_keys` and `refill_per_second` must be positive and finite.",
            "Use positive values, such as capacity 60 and refill 1.0 per second.",
        ],
    ),
    c(
        "FOX-C0031",
        "rate limit duration is out of range",
        [
            "Rate limit refill too slow",
            "The time to refill one token, or the whole bucket, does not fit a `Duration`.",
            "Raise `refill_per_second` or lower `capacity`.",
        ],
    ),
    c(
        "FOX-C0032",
        "rate limit duration is out of clock range",
        [
            "Rate limit refill time out of range",
            "The refill time is zero or too large for the monotonic clock.",
            "Choose a `refill_per_second` that gives refill times between a nanosecond and years.",
        ],
    ),
    c(
        "FOX-C0033",
        "invalid or forbidden static publication path",
        [
            "Invalid static asset path",
            "Static paths use ASCII letters, digits, `-`, `_`, `.`, `~` and `/`, and must not expose hidden, source, configuration or credential files.",
            "Publish only public files, at paths such as `/site.css`.",
        ],
    ),
    c(
        "FOX-C0034",
        "static publication paths collide",
        [
            "Static asset paths collide",
            "Two static assets have the same path, ignoring ASCII case.",
            "Give each asset a distinct path.",
        ],
    ),
    c(
        "FOX-C0035",
        "invalid static MIME type",
        [
            "Invalid static MIME type",
            "A static asset's content type is not a valid MIME type.",
            "Use a type such as `text/css; charset=utf-8`.",
        ],
    ),
    c(
        "FOX-C0036",
        "invalid static MIME header",
        [
            "Static MIME type cannot be encoded",
            "A validated content type could not be encoded as a header value. This is a defensive check.",
            "Use an ASCII MIME type.",
        ],
    ),
    c(
        "FOX-C0037",
        "invalid static publication path",
        [
            "Published asset path is not absolute",
            "A path from a site publication does not start with `/`. This is a defensive check.",
            "Publish routes that start with `/`.",
        ],
    ),
    // Contract files.
    k(
        "FOX-K0001",
        "unclassified",
        [
            "Site rejected",
            "`fox.site.json` or a file it names was rejected for a reason without a more specific code, such as an I/O error.",
            "Read the message; it names the problem. Report missing codes at https://github.com/lnavarrocarter/fox-framework/issues.",
        ],
    ),
    k(
        "FOX-K0002",
        "json_syntax",
        [
            "File is not valid JSON",
            "A JSON file (the site manifest, page data or bindings) could not be parsed.",
            "Fix the JSON at the reported position: check commas, quotes and brackets. Comments are not allowed.",
        ],
    ),
    k(
        "FOX-K0003",
        "manifest_schema",
        [
            "Manifest does not match the `fox.site.json` schema",
            "The manifest has an unknown field, a missing required field or a value of the wrong type. Unknown fields are rejected so that typos are not ignored.",
            "Compare with the manifest that `fox site new` creates: `format_version`, `data_type`, `records`, `templates`, `pages`, `assets` and `output`.",
        ],
    ),
    k(
        "FOX-K0004",
        "invalid site version or resource limits",
        [
            "Unsupported manifest version or limits",
            "`format_version` must be 1, and `limits` must be positive and no larger than Fox's ceilings.",
            "Set `\"format_version\": 1` and remove `limits` to use the defaults.",
        ],
    ),
    k(
        "FOX-K0005",
        "output must be one non-hidden project directory",
        [
            "Invalid output directory",
            "`output` must be one directory name inside the project, not hidden and not nested.",
            "Use a name such as `\"output\": \"dist\"`.",
        ],
    ),
    k(
        "FOX-K0006",
        "invalid project-relative path",
        [
            "Invalid project path",
            "Paths in the manifest are relative ASCII paths inside the project, with `/` separators and no `..`, `.`, `\\`, `:` or empty segments.",
            "Write paths such as `templates/page.fox`.",
        ],
    ),
    k(
        "FOX-K0007",
        "invalid publication route",
        [
            "Invalid publication route",
            "Routes start with `/` and use ASCII without `%`, `?`, `#`, `\\`, `:` or `*`.",
            "Use routes such as `/` or `/about/`.",
        ],
    ),
    k(
        "FOX-K0008",
        "publication route/output collision",
        [
            "Two routes write the same output",
            "Two pages or assets map to the same output file, ignoring case, or one is inside the other's path.",
            "Give each page and asset a distinct route.",
        ],
    ),
    k(
        "FOX-K0009",
        "source, configuration or secret is not a public asset",
        [
            "Private file published as an asset",
            "Assets cannot be hidden files, `.fox`/`.rs`/`.toml`/`.lock`/key files, the manifest, or names containing `secret` or `credential`.",
            "Publish only public files such as CSS, images and fonts.",
        ],
    ),
    k(
        "FOX-K0010",
        "invalid publication file count",
        [
            "No pages or too many files",
            "A site publishes at least one page or asset and at most `limits.files`.",
            "Add a page, or raise `limits.files`.",
        ],
    ),
    k(
        "FOX-K0011",
        "unreadable_file",
        [
            "Referenced file cannot be read",
            "The manifest names a file that does not exist or cannot be read.",
            "Create the file, or fix the path relative to the directory of `fox.site.json`.",
        ],
    ),
    k(
        "FOX-K0012",
        "input is not a regular file",
        [
            "Referenced path is not a regular file",
            "Manifest paths must name regular files; directories, devices and symlinks are rejected.",
            "Point the path at a regular file.",
        ],
    ),
    k(
        "FOX-K0013",
        "source must be UTF-8",
        [
            "Template is not UTF-8",
            "Templates and Markdown sources must be valid UTF-8.",
            "Save the file as UTF-8.",
        ],
    ),
    k(
        "FOX-K0014",
        "site input byte limit exceeded",
        [
            "Site inputs too large",
            "All files the manifest reads together exceed `limits.input_bytes`.",
            "Reduce the inputs, or raise `limits.input_bytes`.",
        ],
    ),
    k(
        "FOX-K0015",
        "site input file limit exceeded",
        [
            "Too many input files",
            "The manifest reads more than `limits.files` files.",
            "Reduce the number of files, or raise `limits.files`.",
        ],
    ),
    k(
        "FOX-K0016",
        "site output byte limit exceeded",
        [
            "Site output too large",
            "Generated pages and assets together exceed `limits.output_bytes`.",
            "Publish less, or raise `limits.output_bytes`.",
        ],
    ),
    k(
        "FOX-K0017",
        "page module shadows a common module",
        [
            "Page module reuses a shared module ID",
            "A page's `modules` entry has the same ID as an entry in `templates`.",
            "Rename the page module ID.",
        ],
    ),
    k(
        "FOX-K0018",
        "Markdown source byte limit exceeded",
        [
            "Markdown file too large",
            "A Markdown module is larger than Fox converts.",
            "Split the Markdown into several modules.",
        ],
    ),
    k(
        "FOX-K0019",
        "generated Markdown source byte limit exceeded",
        [
            "Converted Markdown too large",
            "The template generated from a Markdown module is too large.",
            "Split the Markdown into several modules.",
        ],
    ),
    k(
        "FOX-K0020",
        "duplicate explicit Markdown heading ID",
        [
            "Markdown heading ID repeated",
            "Two headings in one Markdown module use the same explicit `{#id}`.",
            "Give each heading a unique ID.",
        ],
    ),
    k(
        "FOX-K0021",
        "Markdown output must be UTF-8",
        [
            "Converted Markdown is not UTF-8",
            "The HTML generated from Markdown was not UTF-8. This is a defensive check.",
            "Save the Markdown as UTF-8.",
        ],
    ),
    k(
        "FOX-K0022",
        "invalid manifest path",
        [
            "Invalid manifest path",
            "The manifest path has no UTF-8 file name.",
            "Pass the path of a `fox.site.json` file.",
        ],
    ),
    entry(
        "FOX-K0023",
        Source::Contract,
        "rules_not_checked",
        Severity::Info,
        [
            "Publication totals not checked",
            "The total input bytes and total output bytes limits need every file read and every page rendered, so `fox check` checks them only once the manifest has no other errors.",
            "Fix the errors above and run `fox check` again.",
        ],
    ),
    // Project checker.
    entry(
        "FOX-P0001",
        Source::Project,
        "template_not_checked",
        Severity::Info,
        [
            "Template not checked",
            "This `.fox` file is not referenced by any `fox.site.json`. Its data type and helpers are registered in Rust, which `fox check` cannot see yet, so it was not compiled.",
            "Compile it in a Rust test with the same `EngineBuilder` your app uses, or list it in a `fox.site.json`.",
        ],
    ),
    entry(
        "FOX-P0002",
        Source::Project,
        "site_feature_missing",
        Severity::Error,
        [
            "Site manifest not checked",
            "This `fox` (or library) build has no `site` feature, so `fox.site.json` and its templates were not checked. An unchecked manifest is an error, never a pass.",
            "Install the CLI with the `site` feature, `cargo install --path . --locked --features site` from a Fox checkout, then run `fox check` again.",
        ],
    ),
    entry(
        "FOX-P0003",
        Source::Project,
        "unreadable_path",
        Severity::Error,
        [
            "Project path cannot be read",
            "`fox check` could not read a directory, or an entry whose kind it could not tell, anywhere in the project. Nothing under it was checked, so the run is an error, never a pass, even outside every site found.",
            "Check the path's permissions, or remove the broken entry.",
        ],
    ),
    entry(
        "FOX-P0004",
        Source::Project,
        "walk_limit",
        Severity::Error,
        [
            "Project too large to check completely",
            "`fox check` stops after 10,000 entries or 32 directory levels; files beyond that were not checked, so the run is an error, never a pass.",
            "Run `fox check` on a subdirectory.",
        ],
    ),
    entry(
        "FOX-P0005",
        Source::Project,
        "manifest_link_not_followed",
        Severity::Error,
        [
            "Linked site manifest not checked",
            "A `fox.site.json` in the project is a symbolic link. `fox site build` opens manifests without following links and refuses it, so `fox check` does not check it through the link either.",
            "Replace the link with the manifest file, or run `fox check` on the directory that holds the real manifest.",
        ],
    ),
    entry(
        "FOX-P0006",
        Source::Project,
        "link_not_followed",
        Severity::Warning,
        [
            "Linked file not followed",
            "A symbolic link to a file in the project is broken, points outside the project directory, or points into a directory `fox check` skips (hidden, `target`, `node_modules`), so `fox check` did not follow it.",
            "Point the link inside the project, remove it, or run `fox check` on its target.",
        ],
    ),
    entry(
        "FOX-P0007",
        Source::Project,
        "directory_link_not_followed",
        Severity::Error,
        [
            "Linked directory not checked",
            "A symbolic link to a directory points outside the project directory, or into a directory `fox check` skips (hidden, `target`, `node_modules`) and straight at a directory holding a `fox.site.json`, so nothing behind it was checked; an unchecked directory is an error, never a pass. Any other link into a skipped directory is skipped silently, like the directory itself.",
            "Run `fox check` on the link's target, or replace the link with the directory.",
        ],
    ),
    entry(
        "FOX-P0008",
        Source::Project,
        "non_utf8_name",
        Severity::Error,
        [
            "Path name is not UTF-8",
            "A directory name anywhere in the project, or a file name inside a site or named like a `.fox` file or `fox.site.json`, is not valid UTF-8. Manifests name files in UTF-8, so nothing under that name can be checked or built.",
            "Rename the file or directory with a UTF-8 name.",
        ],
    ),
    entry(
        "FOX-P0009",
        Source::Project,
        "template_not_compiled",
        Severity::Error,
        [
            "Template not compiled",
            "The `.fox` file passed to `fox check` is referenced by its `fox.site.json`, but other errors reported with it (in the manifest's schema, records or data) stopped the check before the template was compiled.",
            "Fix the errors reported with it, then run `fox check` on the template again.",
        ],
    ),
    reserved(entry(
        "FOX-P0010",
        Source::Project,
        "unreadable_path_outside_sites",
        Severity::Warning,
        [
            "Path outside every site cannot be read",
            "No longer emitted. It was a warning for an unreadable path outside every site found; such a path is a directory (or of unknown kind) that may hold a site, so it is now `FOX-P0003`, an error.",
            "Check the path's permissions if it holds a site, or run `fox check` on the site's directory.",
        ],
    )),
    entry(
        "FOX-P0011",
        Source::Project,
        "non_utf8_name_outside_sites",
        Severity::Warning,
        [
            "Name outside every site is not UTF-8",
            "A file name outside every site `fox check` found is not valid UTF-8. It is not named like a `.fox` file or a `fox.site.json`, so no site uses it. A directory with such a name is `FOX-P0008`, an error, because nothing under it was checked.",
            "Rename it with a UTF-8 name if a site should use it.",
        ],
    ),
    // Generators (`fox gen`).
    entry(
        "FOX-G0001",
        Source::Generator,
        "invalid_name",
        Severity::Error,
        [
            "Name is not a snake_case identifier",
            "`fox gen` names a module, its functions and (for plugins) the plugin after `<name>`, so it must be a lowercase ASCII letter followed by lowercase letters, digits and single `_`, at most 48 bytes, without a trailing `_`.",
            "Use a snake_case name such as `users` or `audit_log`; the message suggests one when it can.",
        ],
    ),
    entry(
        "FOX-G0002",
        Source::Generator,
        "reserved_name",
        Severity::Error,
        [
            "Name is a Rust keyword or a used crate",
            "A module named like a keyword (`fn`, `gen`, `self`...) does not compile, one named like a crate the generated code uses (`std`, `http`, `serde_json`...) would shadow it, and one named like a module list of fox gen (`routes`, `plugins`, `adapters`) fails clippy's module_inception or reads as the wrong kind.",
            "Choose another name, for example with a suffix: `type_api` instead of `type`.",
        ],
    ),
    entry(
        "FOX-G0003",
        Source::Generator,
        "file_exists",
        Severity::Error,
        [
            "Generated module already exists",
            "The file `fox gen` would create, `src/<routes|plugins|adapters>/<name>.rs`, is already there. `fox gen` never overwrites a file unless asked.",
            "Choose another name, or pass `--force` to regenerate the module (its registration lines are not duplicated).",
        ],
    ),
    entry(
        "FOX-G0004",
        Source::Generator,
        "invalid_method",
        Severity::Error,
        [
            "Method is not supported by fox gen route",
            "`fox gen route --method` takes GET, POST, PUT, PATCH or DELETE, in capitals. Fox answers `HEAD` like `GET`.",
            "Pass one of GET, POST, PUT, PATCH or DELETE, such as `--method POST`.",
        ],
    ),
    entry(
        "FOX-G0005",
        Source::Generator,
        "invalid_path",
        Severity::Error,
        [
            "Route path is not accepted",
            "A generated route path starts with `/`, has no empty segment or trailing `/`, is at most 200 bytes, and has segments of `A-Z a-z 0-9 . _ ~ -` or `:param` with a snake_case parameter name used once. A plugin's generated route takes no parameters.",
            "Write the path like `/users/:id` or `/v1/orders`.",
        ],
    ),
    entry(
        "FOX-G0006",
        Source::Generator,
        "route_taken",
        Severity::Error,
        [
            "Route is already registered",
            "The same method and path shape (literal segments equal, `:param` segments in the same places) is already registered in `src/` with a literal `Method::X, \"/path\"` or a generated module's `METHOD` and `PATH`. Fox's router would refuse the second one.",
            "Choose another path or method, or change the existing route first; `fox inspect` lists every route.",
        ],
    ),
    entry(
        "FOX-G0007",
        Source::Generator,
        "unknown_dependency",
        Severity::Error,
        [
            "Plugin dependency is not a generated plugin",
            "`fox gen plugin --depends-on <name>` must name a plugin made by `fox gen plugin` and already registered in `src/lib.rs`: Fox needs a plugin's dependencies registered, and starts them, before it. A plugin cannot depend on itself.",
            "Generate the dependency first (`fox gen plugin <name> --write`), then the plugin that depends on it.",
        ],
    ),
    entry(
        "FOX-G0008",
        Source::Generator,
        "not_a_fox_project",
        Severity::Error,
        [
            "Not a project made by fox new",
            "`fox gen` works on the layout `fox new` creates: `Cargo.toml`, and `src/lib.rs` with `pub fn app(config: ServerConfig)`.",
            "Run `fox gen` in the project directory or pass `--project <dir>`; create a project with `fox new <dir>`.",
        ],
    ),
    entry(
        "FOX-G0009",
        Source::Generator,
        "insertion_point_missing",
        Severity::Error,
        [
            "Insertion marker missing or repeated",
            "`fox gen` changes existing files only at marker lines: `// fox:gen:modules` where `pub mod` lines go and `// fox:gen:register` inside `pub fn app` before `Ok(app)`, each exactly once. Projects made before the markers existed, or edited, lack them.",
            "Add the marker line the message names, exactly once, at the place it describes, then run `fox gen` again.",
        ],
    ),
    entry(
        "FOX-G0010",
        Source::Generator,
        "unsupported_manifest",
        Severity::Error,
        [
            "Cargo.toml dependency cannot be edited",
            "`fox gen` enables `fox-framework` features only on a one-line `fox-framework = \"<version>\"` or `fox-framework = { ... }` entry in `[dependencies]`; a `[dependencies.fox-framework]` table, a multi-line entry, a comment or `workspace = true` is left alone.",
            "Add the features the message names to the fox-framework dependency yourself, then run `fox gen` again.",
        ],
    ),
    entry(
        "FOX-G0011",
        Source::Generator,
        "path_outside_project",
        Severity::Error,
        [
            "Path leaves the project",
            "Every file `fox gen` reads or writes is a plain path inside the project root, reached without symbolic links, so a link cannot redirect a write outside the project.",
            "Replace the symbolic link with a real directory or file, or run `fox gen` where the files really are.",
        ],
    ),
    entry(
        "FOX-G0012",
        Source::Generator,
        "invalid_option",
        Severity::Error,
        [
            "Option value is out of range",
            "An option value is outside its documented range or repeated: `--timeout-ms` is 1 to 60000, and each `--depends-on` is given once, at most 16 times.",
            "Pass a value within the range `fox gen <generator> --help` shows.",
        ],
    ),
    entry(
        "FOX-G0013",
        Source::Generator,
        "project_changed",
        Severity::Error,
        [
            "Project changed after planning",
            "A file `fox gen --write` planned to create or change was created or modified before it was written, so the plan no longer applies. Nothing was written.",
            "Run `fox gen` again to plan against the current files.",
        ],
    ),
    entry(
        "FOX-G0014",
        Source::Generator,
        "write_failed",
        Severity::Error,
        [
            "Writing the plan failed",
            "Creating a directory, staging a file or renaming it into place failed. `fox gen` stages every file first and restores the files it already replaced, so the project is left as it was unless the message says restoring failed too.",
            "Fix the cause in the message (permissions, disk space), then run `fox gen --write` again.",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn codes_are_well_formed_numbered_in_order_and_documented() {
        let mut next = std::collections::BTreeMap::new();
        let mut kinds = BTreeSet::new();
        for info in CATALOGUE {
            let number = next.entry(info.source).or_insert(1);
            let expected = format!("FOX-{}{:04}", info.source.letter(), number);
            assert_eq!(
                info.code, expected,
                "codes are sequential per area; never renumber"
            );
            *number += 1;
            assert!(
                kinds.insert((info.source, info.kind)),
                "{} repeats a kind",
                info.code
            );
            for text in [info.kind, info.title, info.explanation, info.hint] {
                assert!(!text.trim().is_empty(), "{} has an empty field", info.code);
            }
            assert!(
                !info.title.ends_with('.'),
                "{}: titles are not sentences",
                info.code
            );
            assert!(
                info.hint.ends_with('.'),
                "{}: hints are sentences",
                info.code
            );
        }
        for source in [Source::Template, Source::Config, Source::Contract] {
            assert_eq!(unclassified(source).severity, Severity::Error);
        }
    }
}
