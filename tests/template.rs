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

fn boundary_engine() -> Arc<Engine> {
    let card = Type::Named("Card".into());
    Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([
                    ("card", Field::required(card.clone())),
                    (
                        "cards",
                        Field::required(Type::Array(Box::new(card.clone()))),
                    ),
                    (
                        "lookup",
                        Field::required(Type::Map(Box::new(Type::Nullable(Box::new(
                            card.clone(),
                        ))))),
                    ),
                    ("active", Field::required(Type::Boolean)),
                    ("score", Field::required(Type::Number)),
                    ("optionalCard", Field::optional(card.clone())),
                    (
                        "nullableCard",
                        Field::required(Type::Nullable(Box::new(card))),
                    ),
                ])
                .unwrap(),
            )
            .unwrap()
            .record(
                "Card",
                Record::new([
                    ("heading", Field::required(Type::String)),
                    (
                        "note",
                        Field::optional(Type::Nullable(Box::new(Type::String))),
                    ),
                    ("labels", Field::required(Type::Map(Box::new(Type::String)))),
                    (
                        "values",
                        Field::required(Type::Array(Box::new(Type::Nullable(Box::new(
                            Type::Number,
                        ))))),
                    ),
                ])
                .unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    )
}

fn card(heading: &str) -> Value {
    json!({"heading":heading,"labels":{},"values":[]})
}

fn boundary_data() -> Value {
    json!({
        "card":card("Card"),"cards":[],"lookup":{},
        "active":false,"score":0,"nullableCard":null
    })
}

#[test]
fn exported_schema_matches_nested_data_and_binding_validation() {
    let template = boundary_engine()
        .compile(
            r#"
Input::card: Card;
Input::cards: Card[];
Input::lookup: map<Card | null>;
Input::active: boolean;
Input::score: number;
Input::optionalCard?: Card;
Input::nullableCard: Card | null;
Input::defaulted: Card = {"heading":"Default","labels":{},"values":[]};
Input::label: string = () => inputs.card.heading + "|" + inputs.defaulted.heading;
<p>$label</p>
"#,
        )
        .unwrap();
    let schema = &template.contract()["contentSchema"];
    jsonschema::meta::validate(schema).unwrap();
    let validator = jsonschema::validator_for(schema).unwrap();
    let base = json!({"data":boundary_data(),"bindings":boundary_data()});
    let check = |content: &Value, code: Option<&str>| {
        assert_eq!(validator.is_valid(content), code.is_none(), "{content}");
        let result = template.render(&content["data"], &content["bindings"]);
        match code {
            Some(code) => assert_eq!(result.unwrap_err().code, code, "{content}"),
            None => assert!(result.unwrap().contains("<p>Card|Default</p>")),
        }
    };
    check(&base, None);
    for root in ["data", "bindings"] {
        for (field, value) in [
            ("optionalCard", card("Optional")),
            ("nullableCard", card("Present")),
            ("card/note", json!(null)),
            ("card/note", json!("Note")),
            ("card/labels", json!({"":"Empty key","hello":"Hi"})),
            ("card/values", json!([null, -0.0, 1.5, 1e308])),
            ("cards", json!([card("Array")])),
            ("lookup", json!({"missing":null,"present":card("Map")})),
            ("score", json!(9_007_199_254_740_993_u64)),
        ] {
            let mut content = base.clone();
            let (parent, key) = field.rsplit_once('/').unwrap_or(("", field));
            let path = if parent.is_empty() {
                format!("/{root}")
            } else {
                format!("/{root}/{parent}")
            };
            content.pointer_mut(&path).unwrap()[key] = value;
            check(&content, None);
        }
        for (field, value, code) in [
            ("card", json!(null), "type_mismatch"),
            ("card/heading", json!(1), "type_mismatch"),
            ("card/note", json!(false), "type_mismatch"),
            ("card/labels", json!({"hello":1}), "type_mismatch"),
            ("card/values", json!([null, "1"]), "type_mismatch"),
            ("card/extra", json!("unknown"), "unknown_record_field"),
            ("cards", json!([null]), "type_mismatch"),
            (
                "cards",
                json!([{"heading":"Nested","labels":{},"values":[],"extra":1}]),
                "unknown_record_field",
            ),
            ("lookup", json!({"bad":false}), "type_mismatch"),
            (
                "lookup",
                json!({"bad":{"heading":"Nested","values":[]}}),
                "missing_record_field",
            ),
            ("active", json!(0), "type_mismatch"),
            ("score", json!("0"), "type_mismatch"),
            ("optionalCard", json!(null), "type_mismatch"),
            ("nullableCard", json!([]), "type_mismatch"),
            (
                "extra",
                json!("unknown"),
                if root == "data" {
                    "unknown_record_field"
                } else {
                    "unknown_binding"
                },
            ),
        ] {
            let mut content = base.clone();
            let (parent, key) = field.rsplit_once('/').unwrap_or(("", field));
            let path = if parent.is_empty() {
                format!("/{root}")
            } else {
                format!("/{root}/{parent}")
            };
            content.pointer_mut(&path).unwrap()[key] = value;
            check(&content, Some(code));
        }
        let mut content = base.clone();
        content[root]
            .as_object_mut()
            .unwrap()
            .remove("nullableCard");
        check(
            &content,
            Some(if root == "data" {
                "missing_record_field"
            } else {
                "missing_required"
            }),
        );
        let mut content = base.clone();
        content[root]["card"]
            .as_object_mut()
            .unwrap()
            .remove("heading");
        check(&content, Some("missing_record_field"));
        for value in [json!(null), json!([])] {
            let mut content = base.clone();
            content[root] = value;
            check(
                &content,
                Some(if root == "data" {
                    "type_mismatch"
                } else {
                    "bindings_not_object"
                }),
            );
        }
    }
    let mut content = base.clone();
    content["bindings"]["label"] = json!("Override");
    check(&content, Some("computed_override"));
    let mut content = base;
    content["bindings"]["defaulted"] = card("Override");
    assert!(validator.is_valid(&content));
    assert!(
        template
            .render(&content["data"], &content["bindings"])
            .unwrap()
            .contains("<p>Card|Override</p>")
    );
    content["bindings"]["defaulted"] = json!(null);
    check(&content, Some("type_mismatch"));
}

#[test]
fn collection_access_resolves_missing_only_after_valid_indexing() {
    let engine = boundary_engine();
    let template = engine
        .compile(
            r#"
Input::key: string;
Input::index: number;
Input::mapped: Card = () => data.lookup[inputs.key] ?? data.card;
Input::selected: Card = () => data.cards[inputs.index] ?? inputs.mapped;
Input::title: string = () => inputs.selected.heading;
<p>$title</p>
"#,
        )
        .unwrap();
    let validator = jsonschema::validator_for(&template.contract()["contentSchema"]).unwrap();
    let mut data = boundary_data();
    data["cards"] = json!([card("Array")]);
    data["lookup"] = json!({"hit":card("Map"),"null":null,"":card("Empty key")});
    for (key, index, expected) in [
        ("hit", 0.0, "Array"),
        ("hit", -0.0, "Array"),
        ("hit", 1.0, "Map"),
        ("missing", 1.0, "Card"),
        ("null", 1.0, "Card"),
        ("", 1e308, "Empty key"),
    ] {
        let bindings = json!({"key":key,"index":index});
        assert!(validator.is_valid(&json!({"data":data,"bindings":bindings})));
        assert!(
            template
                .render(&data, &bindings)
                .unwrap()
                .contains(&format!("<p>{expected}</p>"))
        );
    }
    for index in [-1.0, 0.5] {
        let bindings = json!({"key":"hit","index":index});
        assert!(validator.is_valid(&json!({"data":data,"bindings":bindings})));
        let error = template.render(&data, &bindings).unwrap_err();
        assert_eq!(error.code, "invalid_index");
        assert!(error.span.is_some());
    }
    data["cards"] = json!([]);
    assert!(
        template
            .render(&data, &json!({"key":"hit","index":0}))
            .unwrap()
            .contains("<p>Map</p>")
    );
    for expression in [
        "data.optionalCard.heading",
        "data.nullableCard.heading",
        "data.cards[0].heading",
        "data.lookup[\"hit\"].heading",
        "data.cards[\"0\"]",
        "data.lookup[0]",
    ] {
        let error = engine
            .compile(&format!(
                "Input::title: string = () => {expression} ?? \"fallback\";<p>$title</p>"
            ))
            .err()
            .unwrap();
        assert_eq!(error.code, "invalid_access_type", "{expression}");
        assert!(error.span.is_some());
    }
}

#[test]
fn dynamic_html_checks_assembled_urls_and_contexts_on_every_render() {
    let source = r#"Input::head: string;Input::tail: string;Input::label: string;
<a href="$head$tail" title="$label">$label</a><img src="$head$tail" alt="$label">"#;
    let template = engine().compile(source).unwrap();
    let validator = jsonschema::validator_for(&template.contract()["contentSchema"]).unwrap();
    let valid = json!({"head":"/docs/","tail":"fox?a=1&b=2","label":"\u{e9}\"'\0<& $head"});
    let expected = template.render(&data(), &valid).unwrap();
    assert!(expected.contains("href=\"/docs/fox?a=1&amp;b=2\""));
    assert!(expected.contains("src=\"/docs/fox?a=1&amp;b=2\""));
    assert!(expected.contains("title=\"\u{e9}&quot;&#39;\u{fffd}&lt;&amp; $head\""));
    assert!(expected.contains(">\u{e9}\"'\u{fffd}&lt;&amp; $head</a>"));
    for (head, tail, slot) in [
        (
            "java",
            "script:private-content",
            source.find("$head").unwrap(),
        ),
        ("https://", "[bad", source.find("$head").unwrap()),
        ("/docs/", "\nprivate-content", source.find("$head").unwrap()),
        (
            "mailto:",
            "user@example.com",
            source.rfind("$head").unwrap(),
        ),
    ] {
        let mut bindings = valid.clone();
        bindings["head"] = json!(head);
        bindings["tail"] = json!(tail);
        assert!(validator.is_valid(&json!({"data":data(),"bindings":bindings})));
        let error = template.render(&data(), &bindings).unwrap_err();
        assert_eq!(error.code, "invalid_dynamic_url");
        let span = error.span.unwrap();
        assert_eq!((span.start, span.end), (slot, slot + "$head".len()));
        assert!(!format!("{error:?}").contains("private-content"));
        assert_eq!(template.render(&data(), &valid).unwrap(), expected);
    }
}

#[test]
fn schema_valid_numbers_still_obey_finite_expression_results() {
    let template = engine().compile(
        "Input::value: number;Input::twice: number = () => inputs.value + inputs.value;<p>$twice</p>",
    ).unwrap();
    let validator = jsonschema::validator_for(&template.contract()["contentSchema"]).unwrap();
    let bindings = json!({"value":1e308});
    assert!(validator.is_valid(&json!({"data":data(),"bindings":bindings})));
    let error = template.render(&data(), &bindings).unwrap_err();
    assert_eq!(error.code, "non_finite_number");
    assert!(error.span.is_some());
    assert!(
        template
            .render(&data(), &json!({"value":2}))
            .unwrap()
            .contains("<p>4</p>")
    );
}

#[test]
fn reused_plan_enforces_exact_utf8_input_and_encoded_output_limits() {
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([("text", Field::required(Type::String))]).unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    );
    let source = "Input::value: string;<p>$value</p>";
    let template = engine.compile(source).unwrap();
    let data = json!({"text":""});
    let bindings = json!({"value":"\u{e9}&"});
    let validator = jsonschema::validator_for(&template.contract()["contentSchema"]).unwrap();
    assert!(validator.is_valid(&json!({"data":data,"bindings":bindings})));
    let expected = template.render(&data, &bindings).unwrap();
    assert!(expected.contains("<p>\u{e9}&amp;</p>"));
    // Logical bytes: data = 4-byte key + 1 entry; bindings = 5-byte key + 3 UTF-8 bytes + 1 entry.
    let exact = Limits {
        input_bytes: 14,
        output_bytes: expected.len(),
        source_bytes: source.len(),
        ..Limits::default()
    };
    assert_eq!(
        template
            .render_with(
                &data,
                &bindings,
                RenderOptions {
                    limits: Some(exact.clone()),
                    ..Default::default()
                }
            )
            .unwrap(),
        expected
    );
    for (limits, resource) in [
        (
            Limits {
                input_bytes: 13,
                ..exact.clone()
            },
            "input_bytes",
        ),
        (
            Limits {
                output_bytes: expected.len() - 1,
                ..exact.clone()
            },
            "output_bytes",
        ),
        (
            Limits {
                source_bytes: source.len() - 1,
                ..exact.clone()
            },
            "source_bytes",
        ),
    ] {
        let error = template
            .render_with(
                &data,
                &bindings,
                RenderOptions {
                    limits: Some(limits),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code, "resource_limit");
        assert_eq!(error.resource, Some(resource));
        assert_eq!(template.render(&data, &bindings).unwrap(), expected);
    }
}

#[test]
fn data_references_charge_only_the_selected_value() {
    // A large data root read through several small accesses must not be cloned
    // or charged once per reference (issue #92).
    let engine = engine();
    let template = engine
        .compile(
            r#"
Input::a: string = () => data.title;
Input::b: string = () => data.url;
Input::c: string = () => data.tags[0] ?? "none";
Input::d: string = () => data.labels["hello"] ?? "none";
<p>$a $b $c $d</p>"#,
        )
        .unwrap();
    let mut big = data();
    big["tags"] = Value::Array(
        std::iter::once(Value::String("Fast".into()))
            .chain((0..1500).map(|i| Value::String(format!("{i:0>180}"))))
            .collect(),
    );
    // About 300 KB of data: each whole-root copy would cost more than 300K work.
    let html = template.render(&big, &json!({})).unwrap();
    assert!(html.contains("Fox &amp; Rust"));
    assert!(html.contains("Fast"));
    // Computed bases are still accessible.
    let computed = engine
        .compile(r#"Input::x: string = () => ["a", "b"][1] ?? "z"; <p>$x</p>"#)
        .unwrap();
    assert!(
        computed
            .render(&data(), &json!({}))
            .unwrap()
            .contains(">b<")
    );
}

#[test]
fn value_depth_is_independent_of_expression_nesting() {
    // Data at the depth ceiling stays renderable when read through nested
    // expressions: expression depth must not be added to value depth (#92).
    let mut deep_type = Type::String;
    let mut deep_value = Value::String("leaf".into());
    for _ in 0..63 {
        deep_type = Type::Array(Box::new(deep_type));
        deep_value = Value::Array(vec![deep_value]);
    }
    let engine = Arc::new(
        EngineBuilder::new("Deep")
            .record(
                "Deep",
                Record::new([
                    ("a", Field::required(Type::String)),
                    ("deep", Field::required(deep_type)),
                ])
                .unwrap(),
            )
            .unwrap()
            .build()
            .unwrap(),
    );
    let brackets = "[]".repeat(63);
    let template = engine
        .compile(&format!(
            "Input::a: string = () => data.a;\nInput::d: string{brackets} = () => data.deep ?? [];\n<p>$a</p>"
        ))
        .unwrap();
    let html = template
        .render(&json!({"a": "ok", "deep": deep_value}), &json!({}))
        .unwrap();
    assert!(html.contains("ok"));
}

#[test]
fn collection_types_are_covariant_but_not_contravariant() {
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "list.count",
                "1",
                vec![Type::parse("(string | null)[]").unwrap()],
                Type::Number,
                |args, _| Ok(json!(args[0].as_array().unwrap().len())),
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    // string[] and map<string> fit their nullable-element counterparts (#92).
    let template = engine
        .compile(
            r#"
Input::tags: (string | null)[] = () => data.tags;
Input::labels: map<string | null> = () => data.labels;
Input::count: number = () => helpers.list.count(data.tags);
<p>$count</p>"#,
        )
        .unwrap();
    assert!(
        template
            .render(&data(), &json!({}))
            .unwrap()
            .contains(">1<")
    );
    // The reverse direction stays rejected.
    let error = engine
        .compile(
            r#"
Input::loose: (string | null)[] = [null];
Input::strict: string[] = () => inputs.loose;
<p></p>"#,
        )
        .err()
        .expect("nullable elements must not fit string[]");
    assert_eq!(error.code, "result_type_mismatch");
}

#[test]
fn compile_memory_is_bounded_by_source_not_by_data_limits() {
    // About 170 KB of markup (34k DOM nodes, several MiB of arena) is within
    // the default source_bytes and must compile with default limits: arena
    // memory no longer counts against input_bytes (#92). Dense markup costs
    // roughly 5-6 work units per source byte, so `work` stays the bound.
    let source = format!("<ul>{}</ul>", "<li>x</li>".repeat(17_000));
    assert!(source.len() < Limits::default().source_bytes);
    let template = engine().compile(&source).unwrap();
    assert!(template.render(&data(), &json!({})).is_ok());
    // A small data limit must not stop a larger template from compiling.
    let strict = Arc::new(
        builder()
            .limits(Limits {
                input_bytes: 1024,
                ..Limits::default()
            })
            .build()
            .unwrap(),
    );
    let source = format!("<ul>{}</ul>", "<li>x</li>".repeat(1_000));
    assert!(strict.compile(&source).is_ok());
}
