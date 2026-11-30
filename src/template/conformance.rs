use super::*;
use serde_json::json;
use std::{collections::BTreeSet, sync::Mutex};

const INPUTS: &str = include_str!("../../docs/contracts/inputs-v0.1.json");
const TYPES: &str = include_str!("../../docs/contracts/types-v0.1.json");
const HELPERS: &str = include_str!("../../docs/contracts/helpers-v0.1.json");
const EXPRESSIONS: &str = include_str!("../../docs/contracts/expressions-v0.1.json");
const RESOURCES: &str = include_str!("../../docs/contracts/resources-v0.1.json");

#[derive(Default, Debug)]
struct Trace {
    calls: Vec<String>,
    arguments: Vec<String>,
    processed: usize,
    allocations: usize,
}

#[derive(Debug)]
struct Outcome {
    html: String,
    values: InputValues,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing string {key}: {value}"))
}

fn fields(value: &Value, allowed: &[&str]) {
    for key in value.as_object().expect("fixture object").keys() {
        assert!(
            allowed.contains(&key.as_str()),
            "unknown fixture field {key}: {value}"
        );
    }
}

fn expected_fields(value: &Value) {
    fields(
        value,
        &[
            "kind",
            "category",
            "values",
            "missing",
            "value",
            "direct_text",
            "direct_interpolation_error",
            "helper_call_count",
            "helper_argument_trace",
            "computed_order",
            "ast",
            "resource",
            "invariant",
            "html_contains",
            "processed_items",
            "allocations_reached",
            "helper_calls",
            "source_span",
            "redacted",
        ],
    );
}

fn cases(source: &str) -> Vec<Value> {
    let suite: Value = serde_json::from_str(source).expect("valid shared fixture JSON");
    fields(
        &suite,
        &["format_version", "status", "scope", "modes", "cases"],
    );
    let mut ids = BTreeSet::new();
    let cases = suite["cases"].as_array().expect("fixture cases");
    for case in cases {
        fields(
            case,
            &[
                "id",
                "source",
                "bindings",
                "expected",
                "type",
                "input",
                "operation",
                "left",
                "right",
                "verification",
                "registry",
                "call",
                "expression",
                "attempt",
                "budget",
                "scenario",
                "engine_limits",
                "runs",
            ],
        );
        expected_fields(&case["expected"]);
        if let Some(runs) = case.get("runs") {
            for run in runs.as_array().unwrap() {
                fields(run, &["limits", "cancelled", "expected"]);
                expected_fields(&run["expected"]);
            }
        }
        assert!(ids.insert(text(case, "id")), "duplicate fixture id");
    }
    assert_eq!(suite["modes"], json!(["static", "dynamic"]));
    cases.clone()
}

fn ty(source: &str) -> Type {
    let source = format!("Input::__value: {source};");
    let mut budget = Budget::new(Limits::default(), Cancellation::default());
    syntax::parse(&source, &mut budget)
        .expect("valid fixture signature")
        .0
        .remove(0)
        .ty
}

fn limits(value: Option<&Value>) -> Limits {
    let mut limits = Limits::default();
    if let Some(value) = value {
        for (name, value) in value.as_object().expect("limit object") {
            let number = usize::try_from(value.as_u64().expect("unsigned limit")).unwrap();
            match name.as_str() {
                "source_bytes" => limits.source_bytes = number,
                "input_bytes" => limits.input_bytes = number,
                "output_bytes" => limits.output_bytes = number,
                "depth" => limits.depth = number,
                "work" => limits.work = number,
                _ => panic!("unknown fixture limit {name}"),
            }
        }
    }
    limits
}

fn build(
    case: &Value,
    trace: &Arc<Mutex<Trace>>,
    cancellation: &Cancellation,
) -> Result<Arc<Engine>, Diagnostic> {
    let mut builder = EngineBuilder::new("Data")
        .limits(limits(case.get("engine_limits")))
        .record(
            "Data",
            Record::new(std::iter::empty::<(String, Field)>()).unwrap(),
        )?;
    if let Some(registry) = case.get("registry") {
        for helper in registry.as_array().expect("registry array") {
            fields(
                helper,
                &["name", "version", "parameters", "returns", "behavior"],
            );
            let name = text(helper, "name").to_owned();
            let parameters = helper["parameters"]
                .as_array()
                .expect("parameter types")
                .iter()
                .map(|value| ty(value.as_str().unwrap()))
                .collect();
            let returns = ty(text(helper, "returns"));
            let behavior = helper.get("behavior").cloned();
            let trace = trace.clone();
            let cancellation = cancellation.clone();
            let called_name = name.clone();
            builder = builder.helper(Helper::new(
                name,
                text(helper, "version"),
                parameters,
                returns,
                move |args, budget| {
                    trace.lock().unwrap().calls.push(called_name.clone());
                    let behavior = behavior
                        .as_ref()
                        .expect("registration-only helper must not run");
                    if let Some(name) = behavior.as_str() {
                        match name {
                            "identity" => eval::clone_value(&args[0], budget),
                            "identity_with_harness_trace" => {
                                trace
                                    .lock()
                                    .unwrap()
                                    .arguments
                                    .push(args[0].as_str().unwrap().to_owned());
                                eval::clone_value(&args[0], budget)
                            }
                            "typed_failure" => Err(Diagnostic::new("private_mock_failure", None)),
                            "concatenate_arguments" => {
                                let size = args.iter().map(|v| v.as_str().unwrap().len()).sum();
                                budget.allocation(size)?;
                                Ok(Value::String(
                                    args.iter().map(|v| v.as_str().unwrap()).collect(),
                                ))
                            }
                            _ => panic!("unknown mock behavior {name}"),
                        }
                    } else {
                        let behavior = behavior.as_object().expect("behavior object");
                        assert_eq!(behavior.len(), 1, "one explicit mock behavior");
                        let (name, value) = behavior.iter().next().unwrap();
                        match name.as_str() {
                            "constant" => eval::clone_value(value, budget),
                            "work" => {
                                budget.charge(usize::try_from(value.as_u64().unwrap()).unwrap())?;
                                Ok(json!("done"))
                            }
                            "allocation" => {
                                budget.allocation(
                                    usize::try_from(value.as_u64().unwrap()).unwrap(),
                                )?;
                                trace.lock().unwrap().allocations += 1;
                                Ok(json!("done"))
                            }
                            "per_item_work" => {
                                let units = usize::try_from(value.as_u64().unwrap()).unwrap();
                                for _ in args[0].as_array().unwrap() {
                                    budget.charge(units)?;
                                    trace.lock().unwrap().processed += 1;
                                }
                                Ok(json!("done"))
                            }
                            "cancel_after_units" => {
                                for _ in 0..value.as_u64().unwrap() {
                                    budget.charge(1)?;
                                    trace.lock().unwrap().processed += 1;
                                }
                                cancellation.cancel();
                                budget.checkpoint()?;
                                panic!("cancelled checkpoint must not succeed")
                            }
                            _ => panic!("unknown mock behavior {name}"),
                        }
                    }
                },
            ))?;
        }
    }
    builder.build().map(Arc::new)
}

fn render(
    template: &CompiledTemplate,
    bindings: &Value,
    options: RenderOptions,
) -> Result<Outcome, Diagnostic> {
    template
        .render_resolved(&json!({}), bindings, options)
        .map(|(html, values)| Outcome { html, values })
}

fn value_eq(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| value_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|b| value_eq(value, b)))
        }
        _ => actual == expected,
    }
}

fn error_category(category: &str, error: &Diagnostic) -> bool {
    match category {
        "type_mismatch" => matches!(
            error.code,
            "type_mismatch"
                | "result_type_mismatch"
                | "argument_type_mismatch"
                | "addition_type_mismatch"
        ),
        "incompatible_result_type" => error.code == "result_type_mismatch",
        "return_type_mismatch" => error.code == "helper_return_type_mismatch",
        "duplicate_helper" => error.code == "invalid_helper_registration",
        "missing_argument_value" => error.code == "argument_type_mismatch",
        "non_finite_result" => error.code == "non_finite_number",
        "invalid_syntax" => matches!(error.code, "syntax_error" | "invalid_number"),
        "budget_exhausted" => error.code == "resource_limit" && error.resource == Some("work"),
        "resource_limit_exceeded" => error.code == "resource_limit",
        "invalid_resource_configuration" => error.code == "increased_render_limit",
        "render_cancelled" => error.code == "cancelled",
        "collection_requires_transform" => error.code == "non_scalar_interpolation",
        other => error.code == other,
    }
}

fn check_error(id: &str, expected: &Value, error: &Diagnostic, source: &str) {
    assert!(
        error_category(text(expected, "category"), error),
        "{id}: expected {expected}, got {error:?}"
    );
    if let Some(resource) = expected.get("resource") {
        let resource = match resource.as_str().unwrap() {
            "source" => "source_bytes",
            "output" => "output_bytes",
            name => name,
        };
        assert_eq!(error.resource, Some(resource), "{id}: resource");
    }
    if expected.get("source_span") == Some(&Value::Bool(true)) {
        let span = error
            .span
            .unwrap_or_else(|| panic!("{id}: missing source span"));
        let located = source
            .get(std::ops::Range::from(span))
            .unwrap_or_else(|| panic!("{id}: invalid UTF-8 span"));
        assert!(
            located.contains("helpers."),
            "{id}: expected call-site span, got {located}"
        );
    }
    if let Some(secrets) = expected.get("redacted") {
        let diagnostic = format!(
            "{error} {error:?} {}",
            serde_json::to_string(error).unwrap()
        );
        for secret in secrets.as_array().unwrap() {
            assert!(
                !diagnostic.contains(secret.as_str().unwrap()),
                "{id}: leaked diagnostic"
            );
        }
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn check(
    id: &str,
    expected: &Value,
    result: Result<Outcome, Diagnostic>,
    trace: &Trace,
    source: &str,
    result_name: Option<&str>,
) {
    match (text(expected, "kind"), result) {
        ("error", Err(error)) => check_error(id, expected, &error, source),
        ("bindings" | "value" | "accepted" | "success", Ok(outcome)) => {
            if let Some(values) = expected.get("values") {
                for (name, value) in values.as_object().unwrap() {
                    assert!(
                        outcome
                            .values
                            .get(name)
                            .and_then(Option::as_ref)
                            .is_some_and(|actual| value_eq(actual, value)),
                        "{id}: expected {name}={value}, got {:?}",
                        outcome.values
                    );
                }
            }
            if let Some(missing) = expected.get("missing") {
                let expected_missing: BTreeSet<_> = missing
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                let actual: BTreeSet<_> = outcome
                    .values
                    .iter()
                    .filter(|(_, v)| v.is_none())
                    .map(|(name, _)| name.as_str())
                    .collect();
                assert_eq!(
                    actual, expected_missing,
                    "{id}: Missing is distinct from null"
                );
                if let Some(values) = expected.get("values") {
                    assert_eq!(
                        outcome.values.len(),
                        values.as_object().unwrap().len() + expected_missing.len(),
                        "{id}: all resolved inputs"
                    );
                }
            }
            if let Some(value) = expected.get("value") {
                let name = result_name.expect("result input name");
                assert!(
                    outcome
                        .values
                        .get(name)
                        .and_then(Option::as_ref)
                        .is_some_and(|actual| value_eq(actual, value)),
                    "{id}: expected {value}, got {:?}",
                    outcome.values
                );
            }
            if let Some(direct) = expected.get("direct_text") {
                if let Some(fields) = direct.as_object() {
                    for (name, value) in fields {
                        let fragment = format!(
                            "<p data-conformance=\"{name}\">{}</p>",
                            escaped(value.as_str().unwrap())
                        );
                        assert!(
                            outcome.html.contains(&fragment),
                            "{id}: expected {fragment}, got {}",
                            outcome.html
                        );
                    }
                } else {
                    let fragment = format!("<p>{}</p>", escaped(direct.as_str().unwrap()));
                    assert!(
                        outcome.html.contains(&fragment),
                        "{id}: expected {fragment}, got {}",
                        outcome.html
                    );
                }
            }
            if let Some(fragment) = expected.get("html_contains") {
                assert!(
                    outcome.html.contains(fragment.as_str().unwrap()),
                    "{id}: {}",
                    outcome.html
                );
            }
        }
        (_, result) => panic!("{id}: expected {expected}, got {result:?}"),
    }
    if let Some(count) = expected.get("helper_call_count") {
        assert_eq!(
            trace.calls.len() as u64,
            count.as_u64().unwrap(),
            "{id}: calls"
        );
    }
    for (field, actual) in [
        ("helper_argument_trace", &trace.arguments),
        ("helper_calls", &trace.calls),
    ] {
        if let Some(values) = expected.get(field) {
            assert_eq!(json!(actual), *values, "{id}: {field}");
        }
    }
    for (field, actual) in [
        ("processed_items", trace.processed),
        ("allocations_reached", trace.allocations),
    ] {
        if let Some(count) = expected.get(field) {
            assert_eq!(actual as u64, count.as_u64().unwrap(), "{id}: {field}");
        }
    }
}

fn source_case(case: &Value) {
    let id = text(case, "id");
    let expected = &case["expected"];
    let mut source = text(case, "source").to_owned();
    if let Some(fields) = expected.get("direct_text").and_then(Value::as_object) {
        for name in fields.keys() {
            source.push_str(&format!("<p data-conformance=\"{name}\">${name}</p>"));
        }
    }
    let trace = Arc::new(Mutex::new(Trace::default()));
    let result = build(case, &trace, &Cancellation::default()).and_then(|engine| {
        let template = engine.compile(&source)?;
        if let Some(order) = expected.get("computed_order") {
            let actual: Vec<_> = template
                .order
                .iter()
                .map(|&i| &template.declarations[i].name)
                .collect();
            assert_eq!(json!(actual), *order, "{id}: dependency schedule");
        }
        render(
            &template,
            case.get("bindings").unwrap_or(&json!({})),
            RenderOptions::default(),
        )
    });
    check(id, expected, result, &trace.lock().unwrap(), &source, None);
}

#[test]
fn shared_input_contracts() {
    let cases = cases(INPUTS);
    for case in &cases {
        source_case(case);
    }
    eprintln!("Inputs: {} engine cases", cases.len());
}

fn binary64(input: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(text(input, "hex"), 16).unwrap())
}

fn input_value(input: &Value) -> Value {
    fields(input, &["kind", "value", "hex"]);
    match text(input, "kind") {
        "json" => input["value"].clone(),
        "binary64_bits" => Value::Number(
            serde_json::Number::from_f64(binary64(input))
                .expect("finite representable fixture value"),
        ),
        other => panic!("unknown input representation {other}"),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "string",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        other => panic!("unsupported inferred fixture type {other}"),
    }
}

#[test]
fn shared_type_contracts() {
    let mut executed = 0;
    let mut unrepresentable = 0;
    for case in cases(TYPES) {
        let id = text(&case, "id");
        if let Some(verification) = case.get("verification") {
            assert_eq!(
                verification, "json_unrepresentable",
                "{id}: unknown verification"
            );
            assert_eq!(case["input"]["kind"], "binary64_bits");
            assert!(
                !binary64(&case["input"]).is_finite(),
                "{id}: cannot exclude a finite engine value"
            );
            assert_eq!(case["expected"]["category"], "non_finite");
            unrepresentable += 1;
            eprintln!(
                "{id}: not an engine execution (JSON value API cannot represent this non-finite value)"
            );
            continue;
        }
        executed += 1;
        let expected = &case["expected"];
        let (declaration, bindings, original) = if case.get("operation").is_some() {
            assert_eq!(case["operation"], "add");
            let left = input_value(&case["left"]);
            let right = input_value(&case["right"]);
            let declaration = format!(
                "Input::__value: {} = () => {left} + {right};",
                type_name(&left)
            );
            (declaration, json!({}), None)
        } else {
            let value = input_value(&case["input"]);
            (
                format!("Input::__value: {};", text(&case, "type")),
                json!({"__value":value}),
                Some(value),
            )
        };
        let trace = Arc::new(Mutex::new(Trace::default()));
        let source = if expected.get("direct_text").is_some() {
            format!("{declaration}<p>$__value</p>")
        } else {
            declaration.clone()
        };
        let engine = build(&case, &trace, &Cancellation::default()).unwrap();
        let result = engine
            .compile(&source)
            .and_then(|template| render(&template, &bindings, RenderOptions::default()));
        if expected["kind"] == "accepted"
            && let Some(original) = original
        {
            let outcome = result
                .as_ref()
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            assert!(
                value_eq(outcome.values["__value"].as_ref().unwrap(), &original),
                "{id}: typed input changed"
            );
        }
        check(
            id,
            expected,
            result,
            &trace.lock().unwrap(),
            &source,
            Some("__value"),
        );
        if let Some(category) = expected.get("direct_interpolation_error") {
            let source = format!("{declaration}<p>$__value</p>");
            let error = engine
                .compile(&source)
                .and_then(|template| template.render(&json!({}), &bindings))
                .unwrap_err();
            assert!(
                error_category(category.as_str().unwrap(), &error),
                "{id}: {error}"
            );
        }
    }
    eprintln!(
        "Types: {executed} engine cases; {unrepresentable} explicit JSON-unrepresentable cases, not counted as executions"
    );
}

fn argument(value: &Value) -> String {
    if value == &json!({"harness_state":"Missing"}) {
        "inputs.__missing".into()
    } else {
        value.to_string()
    }
}

#[test]
fn shared_helper_contracts() {
    let mut executed = 0;
    let mut compile_fail = 0;
    for case in cases(HELPERS) {
        let id = text(&case, "id");
        if let Some(verification) = case.get("verification") {
            assert_eq!(
                verification, "compile_fail_doctest",
                "{id}: unknown verification"
            );
            assert_eq!(case["attempt"], "register_after_engine_construction");
            assert_eq!(case["expected"]["category"], "registry_immutable");
            compile_fail += 1;
            eprintln!("{id}: verified separately by the compile-fail doctest on Engine");
            continue;
        }
        executed += 1;
        let expression = if let Some(expression) = case.get("expression") {
            expression.as_str().unwrap().to_owned()
        } else if let Some(call) = case.get("call") {
            let arguments: Vec<_> = call["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .map(argument)
                .collect();
            format!("helpers.{}({})", text(call, "name"), arguments.join(","))
        } else {
            String::new()
        };
        let returns = case["registry"]
            .as_array()
            .unwrap()
            .first()
            .map(|h| text(h, "returns"))
            .unwrap_or("string");
        let source = if expression.is_empty() {
            String::new()
        } else {
            format!("Input::__missing?: string;Input::__result: {returns} = () => {expression};")
        };
        let trace = Arc::new(Mutex::new(Trace::default()));
        let result = build(&case, &trace, &Cancellation::default()).and_then(|engine| {
            let template = engine.compile(&source)?;
            let options = if let Some(budget) = case.get("budget") {
                assert_eq!(budget, &json!({"harness_state":"exhausted"}));
                RenderOptions {
                    limits: Some(Limits {
                        work: 0,
                        ..Default::default()
                    }),
                    ..Default::default()
                }
            } else {
                RenderOptions::default()
            };
            render(&template, &json!({}), options)
        });
        check(
            id,
            &case["expected"],
            result,
            &trace.lock().unwrap(),
            &source,
            Some("__result"),
        );
    }
    eprintln!("Helpers: {executed} engine cases; {compile_fail} separate compile-fail API proof");
}

fn ast(expr: &syntax::Expr) -> Value {
    match &expr.kind {
        syntax::Kind::Literal(value) => value.clone(),
        syntax::Kind::Coalesce(left, right) => {
            json!({"operator":"??","left":ast(left),"right":ast(right)})
        }
        other => panic!("unexpected grouping AST {other:?}"),
    }
}

#[test]
fn shared_expression_contracts() {
    let mut engine_cases = 0;
    let mut parser_cases = 0;
    for case in cases(EXPRESSIONS) {
        if let Some(verification) = case.get("verification") {
            assert_eq!(verification, "parser_ast");
            let source = format!(
                "Input::__result: string = () => {};",
                text(&case, "expression")
            );
            let mut budget = Budget::new(Limits::default(), Cancellation::default());
            let (declarations, _) = syntax::parse(&source, &mut budget).unwrap();
            assert_eq!(
                ast(declarations[0].init.as_ref().unwrap()),
                case["expected"]["ast"],
                "{}",
                text(&case, "id")
            );
            parser_cases += 1;
        } else {
            source_case(&case);
            engine_cases += 1;
        }
    }
    eprintln!("Expressions: {engine_cases} engine cases; {parser_cases} parser AST case");
}

#[test]
fn shared_resource_contracts() {
    let cases = cases(RESOURCES);
    for case in &cases {
        let id = text(case, "id");
        let source = text(case, "source");
        let trace = Arc::new(Mutex::new(Trace::default()));
        let cancellation = Cancellation::default();
        let compiled = build(case, &trace, &cancellation).and_then(|engine| engine.compile(source));
        if let Some(runs) = case.get("runs") {
            let template =
                compiled.unwrap_or_else(|error| panic!("{id}: unexpected compile failure {error}"));
            let runs = runs.as_array().unwrap();
            assert!(!runs.is_empty(), "{id}: concrete resource runs required");
            for run in runs {
                *trace.lock().unwrap() = Trace::default();
                if run.get("cancelled") == Some(&Value::Bool(true)) {
                    cancellation.cancel();
                }
                let result = render(
                    &template,
                    case.get("bindings").unwrap_or(&json!({})),
                    RenderOptions {
                        limits: run.get("limits").map(|value| limits(Some(value))),
                        cancellation: cancellation.clone(),
                    },
                );
                if case["expected"]["kind"] == "error"
                    && let Err(error) = &result
                {
                    check_error(id, &case["expected"], error, source);
                }
                check(
                    id,
                    &run["expected"],
                    result,
                    &trace.lock().unwrap(),
                    source,
                    None,
                );
            }
        } else {
            let result = compiled
                .and_then(|template| render(&template, &json!({}), RenderOptions::default()));
            check(
                id,
                &case["expected"],
                result,
                &trace.lock().unwrap(),
                source,
                None,
            );
        }
    }
    eprintln!(
        "Resources: {} concrete engine scenarios (including reuse after exhaustion)",
        cases.len()
    );
}

#[test]
fn numeric_grammar_is_checked_before_binary64_range() {
    let trace = Arc::new(Mutex::new(Trace::default()));
    let engine = build(&json!({}), &trace, &Cancellation::default()).unwrap();
    for literal in [
        "01", "-01", "1.", "1e", "1e+", "1e-", "-.1", "-", "+1", "0x1", "01e400", "1.e400",
    ] {
        let source = format!("Input::n: number = {literal};");
        let error = engine.compile(&source).err().expect("invalid JSON number");
        assert!(
            error_category("invalid_syntax", &error),
            "{literal}: {error}"
        );
    }
    for literal in ["1e400", "-1e400", "1e99999999999999999999"] {
        let source = format!("Input::n: number = {literal};");
        let error = engine.compile(&source).err().expect("non-finite literal");
        assert_eq!(error.code, "non_finite_number", "{literal}");
        let span = error.span.expect("numeric source span");
        assert_eq!(&source[std::ops::Range::from(span)], literal);
    }
    for (literal, expected) in [
        ("-0", -0.0),
        ("1e-400", 0.0),
        ("-1e-400", -0.0),
        ("1.7976931348623157e308", f64::MAX),
        ("5e-324", f64::from_bits(1)),
    ] {
        let source = format!("Input::n: number = {literal};");
        let template = engine.compile(&source).unwrap();
        let outcome = render(&template, &json!({}), RenderOptions::default()).unwrap();
        assert_eq!(
            outcome.values["n"]
                .as_ref()
                .unwrap()
                .as_f64()
                .unwrap()
                .to_bits(),
            expected.to_bits(),
            "{literal}"
        );
    }
}
