use fox_framework::template::{
    Cancellation, Diagnostic, Engine, EngineBuilder, Field, Helper, Limits, Record, RenderOptions,
    Type,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn builder() -> EngineBuilder {
    EngineBuilder::new("Page")
        .record(
            "Page",
            Record::new([
                ("title", Field::required(Type::String)),
                ("url", Field::required(Type::String)),
                ("tags", Field::required(Type::Array(Box::new(Type::String)))),
                ("labels", Field::required(Type::Map(Box::new(Type::String)))),
                ("subtitle", Field::optional(Type::String)),
            ])
            .unwrap(),
        )
        .unwrap()
}

fn data() -> Value {
    json!({"title":"Fox & Rust", "url":"/start?q=fox&lang=en", "tags":["Fast"], "labels":{"hello":"Hi"}})
}

fn engine() -> Arc<Engine> {
    Arc::new(builder().build().unwrap())
}

fn failure(source: &str) -> Diagnostic {
    engine()
        .compile(source)
        .err()
        .expect("expected compile failure")
}

#[test]
fn marketing_page_uses_one_pipeline_for_human_and_generated_content() {
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "text.upper",
                "1",
                vec![Type::String],
                Type::String,
                |args, budget| {
                    let text = args[0].as_str().unwrap();
                    budget.allocation(text.len())?;
                    Ok(Value::String(text.to_ascii_uppercase()))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine
        .compile(
            r#"
Input::heading: string = () => helpers.text.upper(data.title);
Input::url: string = () => data.url;
Input::feature: string = () => data.tags[0] ?? "Coming soon";
Input::subtitle: string = () => data.subtitle ?? "Built with Fox";
<main><h1>$heading</h1><p>$subtitle</p><p>$feature</p><a href="$url">Start</a></main>
"#,
        )
        .unwrap();
    let human = template.render(&data(), &json!({})).unwrap();
    let generated: Value = serde_json::from_str(
        r#"{"title":"Web by AI","url":"https://example.com","tags":[],"labels":{}}"#,
    )
    .unwrap();
    let generated_html = template.render(&generated, &json!({})).unwrap();
    assert!(human.contains("FOX &amp; RUST"));
    assert!(human.contains("href=\"/start?q=fox&amp;lang=en\""));
    assert!(generated_html.contains("WEB BY AI"));
    assert!(generated_html.contains("Coming soon"));
    assert_eq!(human, template.render(&data(), &json!({})).unwrap());
    assert!(!generated_html.contains("FOX &amp; RUST"));
    fn send_sync<T: Send + Sync>(_: &T) {}
    send_sync(&template);
}

#[test]
fn inputs_distinguish_omission_null_defaults_and_overrides() {
    let template = engine()
        .compile(
            r#"
Input::required: string;
Input::optional?: string;
Input::nullable: string | null;
Input::defaulted: string = "Default";
Input::computed: string = () => { return inputs.optional ?? inputs.defaulted; };
<p>$required|$optional|$nullable|$defaulted|$computed|$$</p>
"#,
        )
        .unwrap();
    let bindings = json!({"required":"", "nullable":null, "defaulted":"Override"});
    let html = template.render(&data(), &bindings).unwrap();
    assert!(html.contains("|||Override|Override|$"));
    for (bindings, code) in [
        (json!({"required":"x"}), "missing_required"),
        (
            json!({"required":"x","nullable":null,"optional":null}),
            "type_mismatch",
        ),
        (
            json!({"required":"x","nullable":null,"computed":"bad"}),
            "computed_override",
        ),
        (
            json!({"required":"x","nullable":null,"unknown":"bad"}),
            "unknown_binding",
        ),
    ] {
        assert_eq!(template.render(&data(), &bindings).unwrap_err().code, code);
    }
}

#[test]
fn literals_indexing_and_precedence_preserve_missing_semantics() {
    let template = engine()
        .compile(
            r#"
Input::items: (string | null)[] = [null, "two"];
Input::labels: map<string> = {"a": "A"};
Input::one: string = () => inputs.items[0] ?? "empty";
Input::absent: string = () => inputs.labels["missing"] ?? "fallback" + "!";
Input::grouped: string = () => (data.subtitle ?? "Fox") + "!";
Input::total: number = () => 10000000000000000 + -10000000000000000 + 1;
<p>$one|$absent|$grouped|$total</p>
"#,
        )
        .unwrap();
    assert!(
        template
            .render(&data(), &json!({}))
            .unwrap()
            .contains("empty|fallback!|Fox!|1")
    );
    let out_of_bounds = engine()
        .compile("Input::value: string = () => data.tags[100] ?? \"none\";<p>$value</p>")
        .unwrap();
    assert!(
        out_of_bounds
            .render(&data(), &json!({}))
            .unwrap()
            .contains("none")
    );
    let invalid = engine()
        .compile("Input::value: string = () => data.tags[-1] ?? \"none\";<p>$value</p>")
        .unwrap();
    assert_eq!(
        invalid.render(&data(), &json!({})).unwrap_err().code,
        "invalid_index"
    );
}

#[test]
fn static_validation_checks_skipped_branches_and_cycles() {
    for source in [
        r#"Input::a: string = () => "ok" ?? inputs.unknown;<p>$a</p>"#,
        r#"Input::a: string = () => "ok" ?? (1 + true);<p>$a</p>"#,
        r#"Input::a: string = () => "ok" ?? helpers.unknown();<p>$a</p>"#,
        r#"Input::a?: string = () => "bad";<p>$a</p>"#,
        r#"Input::a: string = () => data.unknown;<p>$a</p>"#,
        r#"Input::a: string = () => data.subtitle;<p>$a</p>"#,
    ] {
        assert!(failure(source).span.is_some(), "{source}");
    }
    let cyclic =
        r#"Input::a: string = () => "ok" ?? inputs.b; Input::b: string = () => inputs.a;<p>$a</p>"#;
    assert_eq!(failure(cyclic).code, "dependency_cycle");
}

#[test]
fn calculations_follow_ready_source_order_once_even_when_unused() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let trace = calls.clone();
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "trace",
                "1",
                vec![Type::String],
                Type::String,
                move |args, budget| {
                    budget.charge(1)?;
                    trace
                        .lock()
                        .unwrap()
                        .push(args[0].as_str().unwrap().to_owned());
                    Ok(args[0].clone())
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine
        .compile(
            r#"
Input::a: string = () => helpers.trace(inputs.c);
Input::b: string = () => helpers.trace("B");
Input::c: string = () => helpers.trace("C");
Input::d: string = () => helpers.trace("D");
<p>$a</p>"#,
        )
        .unwrap();
    template.render(&data(), &json!({})).unwrap();
    assert_eq!(*calls.lock().unwrap(), ["B", "C", "C", "D"]);
}

#[test]
fn invalid_bindings_fail_before_helpers_and_helper_errors_are_sanitized() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "fail",
                "1",
                vec![],
                Type::Nullable(Box::new(Type::String)),
                move |_, _| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Err(Diagnostic::new("private_host_failure", None))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine.compile(r#"Input::value: string = () => helpers.fail() ?? "fallback"; Input::required: string;<p>$value</p>"#).unwrap();
    assert_eq!(
        template.render(&data(), &json!({})).unwrap_err().code,
        "missing_required"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let error = template
        .render(&data(), &json!({"required":"secret-content"}))
        .unwrap_err();
    assert_eq!(error.code, "helper_failure");
    assert!(!format!("{error:?}").contains("secret-content"));
    assert!(!format!("{error:?}").contains("private_host_failure"));
}

#[test]
fn helper_return_types_and_numeric_overflow_are_checked() {
    let engine = Arc::new(
        builder()
            .helper(Helper::new("bad", "1", vec![], Type::String, |_, _| {
                Ok(json!(1))
            }))
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine
        .compile("Input::value: string = () => helpers.bad();<p>$value</p>")
        .unwrap();
    assert_eq!(
        template.render(&data(), &json!({})).unwrap_err().code,
        "helper_return_type_mismatch"
    );
    let template = engine
        .compile("Input::value: number = () => 1e308 + 1e308;<p>$value</p>")
        .unwrap();
    assert_eq!(
        template.render(&data(), &json!({})).unwrap_err().code,
        "non_finite_number"
    );
}

#[test]
fn helpers_observe_binary64_numbers_not_exact_json_integer_storage() {
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "rounded",
                "1",
                vec![Type::Number],
                Type::Boolean,
                |args, _| Ok(json!(args[0] == json!(9_007_199_254_740_992.0))),
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine.compile("Input::amount: number;Input::check: boolean = () => helpers.rounded(inputs.amount);<p>$check</p>").unwrap();
    assert!(
        template
            .render(&data(), &json!({"amount":9_007_199_254_740_993_u64}))
            .unwrap()
            .contains("<p>true</p>")
    );
}

#[test]
fn schemas_validate_nested_data_and_export_generation_contracts() {
    let template = engine().compile("Input::required: string;Input::optional?: string;Input::computed: string = () => data.title;<p>$computed</p>").unwrap();
    let contract = template.contract();
    assert_eq!(
        contract["contentSchema"]["properties"]["bindings"]["required"],
        json!(["required"])
    );
    assert!(
        contract["contentSchema"]["properties"]["bindings"]["properties"]
            .get("computed")
            .is_none()
    );
    let mut invalid = data();
    invalid["tags"] = json!(["ok", 4]);
    assert_eq!(
        template
            .render(&invalid, &json!({"required":"ok"}))
            .unwrap_err()
            .code,
        "type_mismatch"
    );
    invalid = data();
    invalid["extra"] = json!("private");
    assert_eq!(
        template
            .render(&invalid, &json!({"required":"ok"}))
            .unwrap_err()
            .code,
        "unknown_record_field"
    );
    let recursive = EngineBuilder::new("Node")
        .record(
            "Node",
            Record::new([("next", Field::optional(Type::Named("Node".into())))]).unwrap(),
        )
        .unwrap()
        .build();
    assert_eq!(recursive.err().unwrap().code, "recursive_record");
}

#[test]
fn output_work_cancellation_and_ceiling_failures_are_explicit() {
    let engine = engine();
    let template = engine
        .compile("Input::title: string = () => data.title;<p>$title</p>")
        .unwrap();
    let small = Limits {
        output_bytes: 4,
        ..Limits::default()
    };
    let error = template
        .render_with(
            &data(),
            &json!({}),
            RenderOptions {
                limits: Some(small),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(error.resource, Some("output_bytes"));
    let work = Limits {
        work: 1,
        ..Limits::default()
    };
    assert_eq!(
        template
            .render_with(
                &data(),
                &json!({}),
                RenderOptions {
                    limits: Some(work),
                    ..Default::default()
                }
            )
            .unwrap_err()
            .resource,
        Some("work")
    );
    let larger = Limits {
        output_bytes: Limits::default().output_bytes + 1,
        ..Limits::default()
    };
    assert_eq!(
        template
            .render_with(
                &data(),
                &json!({}),
                RenderOptions {
                    limits: Some(larger),
                    ..Default::default()
                }
            )
            .unwrap_err()
            .code,
        "increased_render_limit"
    );
    let cancellation = Cancellation::default();
    cancellation.cancel();
    assert_eq!(
        template
            .render_with(
                &data(),
                &json!({}),
                RenderOptions {
                    cancellation,
                    ..Default::default()
                }
            )
            .unwrap_err()
            .code,
        "cancelled"
    );
    assert!(template.render(&data(), &json!({})).is_ok());
    for (limits, resource) in [
        (
            Limits {
                source_bytes: 0,
                ..Limits::default()
            },
            "source_bytes",
        ),
        (
            Limits {
                depth: 1,
                ..Limits::default()
            },
            "depth",
        ),
    ] {
        assert_eq!(
            template
                .render_with(
                    &data(),
                    &json!({}),
                    RenderOptions {
                        limits: Some(limits),
                        ..Default::default()
                    }
                )
                .unwrap_err()
                .resource,
            Some(resource)
        );
    }
    let source = "x".repeat(Limits::default().source_bytes + 1);
    assert_eq!(
        engine.compile(&source).err().unwrap().resource,
        Some("source_bytes")
    );
}

#[test]
fn grammar_rejects_unsupported_literals_without_panicking() {
    for source in [
        r#"Input::a: number = 01;<p>$a</p>"#,
        r#"Input::a: string = 'bad';<p>$a</p>"#,
        r#"Input::a: string = "\uD800";<p>$a</p>"#,
        r#"Input::a: string[] = ["a",];<p>$a</p>"#,
        r#"Input::a: map<string> = {"x":"a", "x":"b"};<p>$a</p>"#,
        r#"Input::a: string = /* comment */ "bad";<p>$a</p>"#,
    ] {
        assert!(engine().compile(source).is_err(), "{source}");
    }
    let source = format!(
        "Input::a: number = () => {}1{};<p>$a</p>",
        "(".repeat(200),
        ")".repeat(200)
    );
    assert_eq!(
        engine().compile(&source).err().unwrap().resource,
        Some("depth")
    );
}

#[test]
fn named_records_can_flow_through_inputs_and_literal_defaults() {
    let engine = Arc::new(
        builder()
            .record(
                "Card",
                Record::new([
                    ("heading", Field::required(Type::String)),
                    (
                        "note",
                        Field::optional(Type::Nullable(Box::new(Type::String))),
                    ),
                ])
                .unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    );
    let template = engine.compile(r#"Input::card: Card = {"heading":"Hello"};Input::title: string = () => inputs.card.heading;Input::note: string = () => inputs.card.note ?? "none";<h1>$title</h1><p>$note</p>"#).unwrap();
    let html = template.render(&data(), &json!({})).unwrap();
    assert!(html.contains("<h1>Hello</h1>"));
    assert!(html.contains("<p>none</p>"));
}
