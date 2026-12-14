use fox_framework::template::{
    BundleDiagnostic, Cancellation, CompiledBundle, Engine, EngineBuilder, Field, Helper, Limits,
    Record, RenderOptions, Type,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

fn engine() -> Arc<Engine> {
    builder().build().map(Arc::new).unwrap()
}

fn builder() -> EngineBuilder {
    EngineBuilder::new("Page")
        .record(
            "Card",
            Record::new([("heading", Field::required(Type::String))]).unwrap(),
        )
        .unwrap()
        .record(
            "Page",
            Record::new([
                ("title", Field::required(Type::String)),
                (
                    "cards",
                    Field::required(Type::Array(Box::new(Type::Named("Card".into())))),
                ),
                ("show", Field::required(Type::Boolean)),
                ("url", Field::required(Type::String)),
                (
                    "maybe",
                    Field::optional(Type::Nullable(Box::new(Type::Array(Box::new(
                        Type::String,
                    ))))),
                ),
            ])
            .unwrap(),
        )
        .unwrap()
}

fn data() -> Value {
    json!({"title":"<Fox>", "cards":[{"heading":"First"},{"heading":"Second"}], "show":true, "url":"/safe"})
}

fn sources(items: &[(&str, &str)]) -> BTreeMap<String, String> {
    items
        .iter()
        .map(|(name, source)| ((*name).into(), (*source).into()))
        .collect()
}

fn compile(items: &[(&str, &str)]) -> Result<CompiledBundle, BundleDiagnostic> {
    engine().compile_bundle("page.fox", &sources(items))
}

fn error(items: &[(&str, &str)], code: &str) -> BundleDiagnostic {
    let error = match compile(items) {
        Ok(_) => panic!("expected {code}"),
        Err(error) => error,
    };
    assert_eq!(error.diagnostic.code, code, "{error}");
    error
}

#[test]
fn layout_slots_loops_and_typed_props_share_one_document_and_lexical_scopes() {
    let bundle = compile(&[
        ("page.fox", r#"
Use::shell = "layout.fox";
Input::title: string = () => data.title;
Use::card = "card.fox";
<!-- reviewed entry -->
<fox:component name="shell" props='{"title": "callee"}'>
<fox:fill name="body"><section><p>$title</p>
<fox:each items="data.cards" as="card"><fox:component name="card" props='{"card": locals.card}'></fox:component></fox:each>
</section></fox:fill></fox:component><!-- end entry -->"#),
        ("layout.fox", r#"Input::title: string;
Slot::body: flow;
<!DOCTYPE html><html><head><title>$title</title></head><body><main><fox:slot name="body"></fox:slot></main></body></html>"#),
        ("card.fox", r#"Fragment::flow; Input::card: Card; Input::heading: string = () => inputs.card.heading;
<article><h2>$heading</h2></article>"#),
    ]).unwrap();
    let output = bundle.render(&data(), &json!({})).unwrap();
    assert_eq!(output.matches("<html>").count(), 1, "{output}");
    assert_eq!(output.matches("<body>").count(), 1, "{output}");
    assert!(output.contains("<title>callee</title>"), "{output}");
    assert!(output.contains("<p>&lt;Fox&gt;</p>"), "{output}");
    assert!(output.find("<h2>First</h2>").unwrap() < output.find("<h2>Second</h2>").unwrap());
    assert!(!output.contains("fox-c:"));
    let contract = bundle.contract();
    assert_eq!(contract["language"], "fox-composition-0.1");
    assert_eq!(
        contract["modules"]["layout.fox"]["slots"]["body"]["optional"],
        false
    );
}

#[test]
fn empty_and_optional_slots_defaults_and_empty_arrays_are_distinct() {
    let bundle = compile(&[
        (
            "page.fox",
            r#"Use::child = "child.fox";
<fox:component name="child" props='{}'><fox:fill name="body"></fox:fill></fox:component>
<fox:each items="data.cards" as="card"><b>item</b></fox:each>"#,
        ),
        (
            "child.fox",
            r#"Fragment::flow; Slot::body: flow; Slot::aside?: phrasing;
Input::label: string = "default";
<p>$label<fox:slot name="aside"></fox:slot></p><fox:slot name="body"></fox:slot>"#,
        ),
    ])
    .unwrap();
    let mut empty = data();
    empty["cards"] = json!([]);
    let html = bundle.render(&empty, &json!({})).unwrap();
    assert!(html.contains("<p>default</p>"), "{html}");
    assert!(!html.contains("<b>"));
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<fox:component name="child" props='{}'></fox:component>"#,
            ),
            (
                "child.fox",
                r#"Fragment::flow;Slot::body: flow;<fox:slot name="body"></fox:slot>"#,
            ),
        ],
        "missing_required_fill",
    );
}

#[test]
fn props_are_closed_typed_external_inputs_even_in_skipped_branches() {
    let child = r#"Fragment::flow;Input::text: string;Input::computed: string = () => inputs.text;<p>$computed</p>"#;
    for (props, code) in [
        (r#"{"text":1}"#, "result_type_mismatch"),
        (r#"{"text":"x","extra":"secret"}"#, "unknown_binding"),
        (r#"{"text":"x","computed":"override"}"#, "computed_override"),
        ("{}", "missing_required"),
        ("data", "props_not_object"),
        (r#"{["text"]:"x"}"#, "expected_map_key"),
    ] {
        let source = format!(
            r#"Use::child = "child.fox";<fox:if test="false"><fox:component name="child" props='{props}'></fox:component></fox:if>"#
        );
        error(&[("page.fox", &source), ("child.fox", child)], code);
    }
}

#[test]
fn parent_inputs_and_locals_never_leak_into_children() {
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";Input::secret: string = "private";<fox:component name="child" props='{}'></fox:component>"#,
            ),
            ("child.fox", "Fragment::flow;<p>$secret</p>"),
        ],
        "unknown_interpolation",
    );
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<fox:each items="data.cards" as="card"><fox:component name="child" props='{}'></fox:component></fox:each>"#,
            ),
            (
                "child.fox",
                r#"Fragment::flow;Input::text: string = () => locals.card.heading;<p>$text</p>"#,
            ),
        ],
        "unknown_local",
    );
    error(
        &[(
            "page.fox",
            r#"<fox:each items="data.cards" as="card"><fox:each items="data.cards" as="card"></fox:each></fox:each>"#,
        )],
        "shadowed_local",
    );
    error(
        &[(
            "page.fox",
            r#"<fox:each items="data.cards" as="card"></fox:each><fox:if test="locals.card.heading"></fox:if>"#,
        )],
        "unknown_local",
    );
}

#[test]
fn missing_nullable_arrays_require_coalesce_and_if_is_strict_boolean() {
    error(
        &[(
            "page.fox",
            r#"<fox:each items="data.maybe" as="item"></fox:each>"#,
        )],
        "expected_array",
    );
    error(
        &[(
            "page.fox",
            r#"<fox:if test="data.title"><p>no truthiness</p></fox:if>"#,
        )],
        "result_type_mismatch",
    );
    let bundle = compile(&[(
        "page.fox",
        r#"<fox:each items="data.maybe ?? []" as="item"><span>item</span></fox:each>"#,
    )])
    .unwrap();
    for value in [
        None,
        Some(Value::Null),
        Some(json!([])),
        Some(json!(["a", "b"])),
    ] {
        let mut data = data();
        if let Some(value) = value {
            data["maybe"] = value;
        }
        let html = bundle.render(&data, &json!({})).unwrap();
        assert_eq!(
            html.matches("<span>").count(),
            data.get("maybe")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        );
    }
}

#[test]
fn skipped_branches_do_not_invoke_helpers_but_are_statically_checked() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "count",
                "1",
                vec![],
                Type::String,
                move |_, budget| {
                    budget.charge(1)?;
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!("yes"))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let bundle = engine.compile_bundle("page.fox", &sources(&[
        ("page.fox", r#"Use::child = "child.fox";<fox:if test="data.show"><fox:component name="child" props='{}'></fox:component></fox:if>"#),
        ("child.fox", r#"Fragment::flow;Input::text: string = () => helpers.count();<p>$text</p>"#),
    ])).unwrap();
    let mut data = data();
    data["show"] = json!(false);
    bundle.render(&data, &json!({})).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    data["show"] = json!(true);
    bundle.render(&data, &json!({})).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    error(
        &[(
            "page.fox",
            r#"<fox:if test="false"><fox:component name="missing" props='{}'></fox:component></fox:if>"#,
        )],
        "unknown_component",
    );
}

#[test]
fn registry_ids_imports_and_all_reachable_cycles_are_checked() {
    for id in [
        "../page.fox",
        "/page.fox",
        "A.fox",
        "a//b.fox",
        "a\\b.fox",
        "a/%2e.fox",
    ] {
        let error = match engine().compile_bundle(id, &sources(&[(id, "<p>text</p>")])) {
            Ok(_) => panic!("invalid id accepted"),
            Err(error) => error,
        };
        assert_eq!(error.diagnostic.code, "invalid_module_id");
        assert_eq!(error.module, None);
    }
    error(
        &[(
            "page.fox",
            r#"Use::missing = "missing.fox";<p>unused alias</p>"#,
        )],
        "unknown_module",
    );
    error(
        &[
            ("page.fox", r#"Use::a = "a.fox";<p>unused cycle</p>"#),
            ("a.fox", r#"Use::b = "b.fox";Fragment::flow;<p>a</p>"#),
            ("b.fox", r#"Use::a = "a.fox";Fragment::flow;<p>b</p>"#),
        ],
        "module_cycle",
    );
    error(
        &[(
            "page.fox",
            r#"Use::child = "child\u002efox";<p>escaped key</p>"#,
        )],
        "invalid_import",
    );
    let mut many = BTreeMap::new();
    for i in 0..129 {
        many.insert(format!("m{i}.fox"), String::new());
    }
    assert_eq!(
        engine()
            .compile_bundle("m0.fox", &many)
            .err()
            .unwrap()
            .diagnostic
            .resource,
        Some("modules")
    );
}

#[test]
fn fills_are_named_unique_and_statically_single_use() {
    let child = r#"Fragment::flow;Slot::body: flow;<fox:slot name="body"></fox:slot>"#;
    for (contents, code) in [
        ("text", "content_outside_fill"),
        (r#"<fox:fill name="unknown"></fox:fill>"#, "unknown_fill"),
        (
            r#"<fox:fill name="body"></fox:fill><fox:fill name="body"></fox:fill>"#,
            "duplicate_fill",
        ),
    ] {
        let page = format!(
            r#"Use::child = "child.fox";<fox:component name="child" props='{{}}'>{contents}</fox:component>"#
        );
        error(&[("page.fox", &page), ("child.fox", child)], code);
    }
    error(
        &[(
            "page.fox",
            r#"Slot::body?: flow;<fox:slot name="body"></fox:slot><fox:if test="false"><fox:slot name="body"></fox:slot></fox:if>"#,
        )],
        "multiple_slot_insertions",
    );
    let loop_slot = compile(&[("page.fox",
        r#"Slot::body?: flow;<fox:each items="data.cards" as="card"><fox:slot name="body"></fox:slot></fox:each>"#
    )]).unwrap();
    assert_eq!(
        loop_slot
            .render(&data(), &json!({}))
            .unwrap_err()
            .diagnostic
            .code,
        "multiple_slot_insertions"
    );
    let mut one = data();
    one["cards"] = json!([{"heading":"one"}]);
    assert!(loop_slot.render(&one, &json!({})).is_ok());
}

#[test]
fn controls_and_fragments_obey_browser_context_and_category() {
    let component = r#"<fox:component name="child" props='{}'></fox:component>"#;
    for wrapper in [
        "<table>CONTROL</table>",
        "<table><tr><td>CONTROL</td></tr></table>",
        "<select>CONTROL</select>",
        "<textarea>CONTROL</textarea>",
        "<title>CONTROL</title>",
        "<ul>CONTROL</ul>",
        "<dl>CONTROL</dl>",
        "<!-- CONTROL -->",
        "<p title=\"CONTROL\">text</p>",
    ] {
        let source = format!(
            r#"Use::child = "child.fox";{}"#,
            wrapper.replace("CONTROL", component)
        );
        let result = compile(&[
            ("page.fox", &source),
            ("child.fox", "Fragment::phrasing;<span>child</span>"),
        ]);
        assert!(result.is_err(), "{wrapper}");
    }
    error(
        &[
            (
                "page.fox",
                &format!(r#"Use::child = "child.fox";<p>{component}</p>"#),
            ),
            ("child.fox", "Fragment::flow;<article>child</article>"),
        ],
        "fragment_category_mismatch",
    );
    let bundle = compile(&[
        (
            "page.fox",
            &format!(r#"Use::child = "child.fox";<p><fox:if test="true">{component}</fox:if></p>"#),
        ),
        ("child.fox", "Fragment::phrasing;<em>child</em>"),
    ])
    .unwrap();
    assert!(
        bundle
            .render(&data(), &json!({}))
            .unwrap()
            .contains("<p><em>child</em></p>")
    );
    for source in [
        "Fragment::flow;<html><body>x</body></html>",
        "Fragment::flow;<!DOCTYPE html><p>x</p>",
    ] {
        error(
            &[
                ("page.fox", r#"Use::child = "child.fox";<p>entry</p>"#),
                ("child.fox", source),
            ],
            "fragment_document_wrapper",
        );
    }
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<main><fox:component name="child" props='{}'></fox:component></main>"#,
            ),
            ("child.fox", "<p>document child</p>"),
        ],
        "document_component_context",
    );
}

#[test]
fn escaping_urls_and_original_utf8_spans_survive_control_lowering() {
    let bundle = compile(&[
        ("page.fox", r#"Use::child = "child.fox";<p>é</p><fox:component name="child" props='{"url":data.url,"text":data.title}'></fox:component>"#),
        ("child.fox", r#"Fragment::phrasing;Input::url: string;Input::text: string;<a href="$url">$text</a>"#),
    ]).unwrap();
    let html = bundle.render(&data(), &json!({})).unwrap();
    assert!(html.contains(r#"<a href="/safe">&lt;Fox&gt;</a>"#));
    let mut bad = data();
    bad["url"] = json!("javascript:private");
    let diagnostic = bundle.render(&bad, &json!({})).unwrap_err();
    assert_eq!(diagnostic.module.as_deref(), Some("child.fox"));
    assert_eq!(diagnostic.diagnostic.code, "invalid_dynamic_url");
    assert!(
        !serde_json::to_string(&diagnostic)
            .unwrap()
            .contains("private")
    );
    let span = diagnostic.diagnostic.span.unwrap();
    assert!(span.start < span.end);
    assert!(bundle.render(&data(), &json!({})).is_ok());
    let source = r#"Input::text: string = "ok";<p>é</p><fox:if test="true"><b>yes</b></fox:if><p>$unknown</p>"#;
    let error = error(&[("page.fox", source)], "unknown_interpolation");
    assert_eq!(
        error.diagnostic.span.unwrap().start,
        source.find("$unknown").unwrap()
    );
}

#[test]
fn cancellation_output_and_work_limits_aggregate_and_recover() {
    let bundle = compile(&[
        ("page.fox", r#"Use::child = "child.fox";<fox:each items="data.cards" as="card"><fox:component name="child" props='{"card":locals.card}'></fox:component></fox:each>"#),
        ("child.fox", r#"Fragment::flow;Input::card: Card;Input::text: string = () => inputs.card.heading;<p>$text</p>"#),
    ]).unwrap();
    let mut many = data();
    many["cards"] = json!(
        (0..40)
            .map(|_| json!({"heading":"0123456789"}))
            .collect::<Vec<_>>()
    );
    for (limits, resource) in [
        (
            Limits {
                output_bytes: 200,
                ..Limits::default()
            },
            "output_bytes",
        ),
        (
            Limits {
                work: 4000,
                ..Limits::default()
            },
            "work",
        ),
    ] {
        let error = bundle
            .render_with(
                &many,
                &json!({}),
                RenderOptions {
                    limits: Some(limits),
                    ..RenderOptions::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.diagnostic.resource, Some(resource), "{error}");
    }
    let cancellation = Cancellation::default();
    cancellation.cancel();
    let error = bundle
        .render_with(
            &data(),
            &json!({}),
            RenderOptions {
                cancellation,
                ..RenderOptions::default()
            },
        )
        .unwrap_err();
    assert_eq!(error.diagnostic.code, "cancelled");
    assert!(bundle.render(&data(), &json!({})).is_ok());
}

#[test]
fn reachable_unique_sources_count_including_unused_aliases() {
    let registry = sources(&[
        (
            "page.fox",
            r#"Use::a = "a.fox";Use::b = "a.fox";<p>entry</p>"#,
        ),
        ("a.fox", "Fragment::flow;<p>unused</p>"),
        ("unreachable.fox", &"x".repeat(2000)),
    ]);
    let bytes = registry["page.fox"].len() + registry["a.fox"].len();
    let engine = Arc::new(
        builder()
            .limits(Limits {
                source_bytes: bytes,
                ..Limits::default()
            })
            .build()
            .unwrap(),
    );
    let bundle = engine.compile_bundle("page.fox", &registry).unwrap();
    assert!(bundle.render(&data(), &json!({})).is_ok());
    let limits = Limits {
        source_bytes: bytes - 1,
        ..Limits::default()
    };
    assert_eq!(
        bundle
            .render_with(
                &data(),
                &json!({}),
                RenderOptions {
                    limits: Some(limits),
                    ..RenderOptions::default()
                }
            )
            .unwrap_err()
            .diagnostic
            .resource,
        Some("source_bytes")
    );
}

#[test]
fn type_parsing_and_pure_root_validation_reuse_existing_rules() {
    assert_eq!(
        Type::parse("(string | null)[]").unwrap(),
        Type::Array(Box::new(Type::Nullable(Box::new(Type::String))))
    );
    assert!(Type::parse("string trailing").is_err());
    assert!(Type::parse(&format!("{}string{}", "(".repeat(200), ")".repeat(200))).is_err());
    engine().validate_data(&data()).unwrap();
    let mut bad = data();
    bad["show"] = json!("not boolean");
    assert_eq!(
        engine().validate_data(&bad).unwrap_err().code,
        "type_mismatch"
    );
}

#[test]
fn module_html_loop_and_expression_depth_is_aggregate_not_per_child() {
    let mut registry = BTreeMap::new();
    for index in 0..7 {
        let header = if index == 0 { "" } else { "Fragment::flow;" };
        let source = if index == 6 {
            format!("{header}<span>leaf</span>")
        } else {
            format!(
                r#"Use::child = "m{}.fox";{header}<section><fox:if test="true"><fox:component name="child" props='{{}}'></fox:component></fox:if></section>"#,
                index + 1
            )
        };
        registry.insert(format!("m{index}.fox"), source);
    }
    let bundle = engine().compile_bundle("m0.fox", &registry).unwrap();
    let tight = RenderOptions {
        limits: Some(Limits {
            depth: 12,
            ..Limits::default()
        }),
        ..RenderOptions::default()
    };
    assert_eq!(
        bundle
            .render_with(&data(), &json!({}), tight)
            .unwrap_err()
            .diagnostic
            .resource,
        Some("depth")
    );
    assert!(
        bundle
            .render(&data(), &json!({}))
            .unwrap()
            .contains("<span>leaf</span>")
    );
}

#[test]
fn a_cooperating_child_helper_cancels_the_shared_budget_without_poisoning_reuse() {
    let cancellation = Cancellation::default();
    let cancel_helper = cancellation.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let helper_calls = calls.clone();
    let engine = Arc::new(
        builder()
            .helper(Helper::new(
                "cancel",
                "1",
                vec![],
                Type::String,
                move |_, budget| {
                    budget.charge(1)?;
                    if helper_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        cancel_helper.cancel();
                    }

                    Ok(json!("complete"))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    );
    let bundle = engine.compile_bundle("page.fox", &sources(&[
        ("page.fox", r#"Use::child = "child.fox";<p>before</p><fox:component name="child" props='{}'></fox:component><p>after</p>"#),
        ("child.fox", r#"Fragment::flow;Input::text: string = () => helpers.cancel();<p>$text</p>"#),
    ])).unwrap();
    let error = bundle
        .render_with(
            &data(),
            &json!({}),
            RenderOptions {
                cancellation,
                ..RenderOptions::default()
            },
        )
        .unwrap_err();
    assert_eq!(error.diagnostic.code, "cancelled");
    assert_eq!(error.module.as_deref(), Some("child.fox"));
    assert!(
        bundle
            .render(&data(), &json!({}))
            .unwrap()
            .contains("<p>complete</p>")
    );
}

#[test]
fn fills_capture_loop_locals_and_slot_state_is_per_component_instance() {
    let bundle = compile(&[
        ("page.fox", r#"Use::shell = "shell.fox";Use::text = "text.fox";Input::title: string = "caller";
<fox:each items="data.cards" as="card"><fox:component name="shell" props='{"title":"callee"}'><fox:fill name="body">
<fox:component name="text" props='{"text":locals.card.heading + inputs.title}'></fox:component>
</fox:fill></fox:component></fox:each>"#),
        ("shell.fox", r#"Fragment::flow;Input::title: string;Slot::body: phrasing;<article><h2>$title</h2><p><fox:slot name="body"></fox:slot></p></article>"#),
        ("text.fox", r#"Fragment::phrasing;Input::text: string;<em>$text</em>"#),
    ]).unwrap();
    let html = bundle.render(&data(), &json!({})).unwrap();
    assert_eq!(html.matches("<h2>callee</h2>").count(), 2);
    assert!(html.contains("<em>Firstcaller</em>"));
    assert!(html.contains("<em>Secondcaller</em>"));
    assert!(bundle.render(&data(), &json!({})).is_ok());
}

#[test]
fn malformed_controls_and_author_marker_collisions_fail_without_panicking() {
    for source in [
        "<fox:if",
        "<fox:if test=",
        "<fox:if test='true'",
        "<fox:if test='true'/>",
        "<fox:if test='true'></fox:each>",
        "</fox:if>",
        "<fox:unknown></fox:unknown>",
        "<fox:if test='true' test='false'></fox:if>",
        "<fox:if test='true' extra='x'></fox:if>",
        "<!--fox-c:0-->",
        "<p title='fox-c:0'>text</p>",
        "<FOX:IF test='true'></FOX:IF>",
        "<fox:fill name='body'></fox:fill>",
    ] {
        assert!(compile(&[("page.fox", source)]).is_err(), "{source}");
    }
}

#[test]
fn shared_bundles_keep_concurrent_data_slots_and_cancellation_isolated() {
    let bundle = Arc::new(compile(&[
        ("page.fox", r#"Use::shell = "shell.fox";Input::title: string = () => data.title;
<fox:component name="shell" props='{}'><fox:fill name="body"><p>$title</p></fox:fill></fox:component>"#),
        ("shell.fox", r#"Slot::body: flow;<main><fox:slot name="body"></fox:slot></main>"#),
    ]).unwrap());
    let handles: Vec<_> = (0..4)
        .map(|index| {
            let bundle = bundle.clone();
            std::thread::spawn(move || {
                let mut data = data();
                data["title"] = json!(format!("page-{index}"));
                let cancellation = Cancellation::default();
                cancellation.cancel();
                assert_eq!(
                    bundle
                        .render_with(
                            &data,
                            &json!({}),
                            RenderOptions {
                                cancellation,
                                ..RenderOptions::default()
                            }
                        )
                        .unwrap_err()
                        .diagnostic
                        .code,
                    "cancelled"
                );
                let html = bundle.render(&data, &json!({})).unwrap();
                assert!(html.contains(&format!("<p>page-{index}</p>")));
                assert_eq!(html.matches("<html>").count(), 1);
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn bundle_language_and_description_attributes_are_narrow_and_escaped() {
    let source = r#"Input::text: string = () => data.title;
<!DOCTYPE html><html lang="$text"><head><meta name="description" content="$text"><link rel="alternate" href="/es/" hreflang="$text"></head>
<body><a lang="$text" hreflang="$text">link</a></body></html>"#;
    let bundle = compile(&[("page.fox", source)]).unwrap();
    let mut data = data();
    data["title"] = json!("en\" onload=\"private");
    let html = bundle.render(&data, &json!({})).unwrap();
    assert!(html.contains(r#"lang="en&quot; onload=&quot;private""#));
    assert!(html.contains(r#"content="en&quot; onload=&quot;private""#));
    assert!(!html.contains(r#"" onload=""#));
    assert!(
        engine().compile(source).is_err(),
        "single-source attribute policy must not change"
    );
    for markup in [
        r#"<meta http-equiv="refresh" content="$text">"#,
        r#"<meta name="description" http-equiv="refresh" content="$text">"#,
        r#"<meta name="description" charset="utf-8" content="$text">"#,
        r#"<div content="$text"></div>"#,
        r#"<span lang="$text"></span>"#,
        r#"<link lang="$text">"#,
        r#"<html hreflang="$text"></html>"#,
    ] {
        let source = format!(r#"Input::text: string = "safe";{markup}"#);
        error(
            &[("page.fox", &source)],
            "unsupported_interpolation_context",
        );
    }
}

#[test]
fn standalone_data_schema_matches_the_registered_validation_root() {
    let engine = engine();
    let schema = engine.data_schema();
    jsonschema::meta::validate(&schema).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut invalid = data();
    invalid["cards"] = json!([{"heading":"good","unknown":"private"}]);
    let mut nullable = data();
    nullable["maybe"] = Value::Null;
    for data in [data(), invalid, nullable, json!({}), json!({"title":3})] {
        assert_eq!(
            validator.is_valid(&data),
            engine.validate_data(&data).is_ok()
        );
    }
}

#[test]
fn transparent_elements_inherit_the_phrasing_requirement() {
    // <a><div> is flow content even though <a> itself is phrasing (#92).
    error(
        &[
            ("page.fox", r#"Use::child = "child.fox";<p>x</p>"#),
            (
                "child.fox",
                r#"Fragment::phrasing;<a href="/x"><div>card</div></a>"#,
            ),
        ],
        "fragment_category_mismatch",
    );
    let child = r#"Fragment::flow;<a href="/x"><div>card</div></a>"#;
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<p>Intro <fox:component name="child" props='{}'></fox:component></p>"#,
            ),
            ("child.fox", child),
        ],
        "fragment_category_mismatch",
    );
    // The same flow fragment is fine in a flow container.
    let bundle = compile(&[
        (
            "page.fox",
            r#"Use::child = "child.fox";<main><fox:component name="child" props='{}'></fox:component></main>"#,
        ),
        ("child.fox", child),
    ])
    .unwrap();
    assert!(
        bundle
            .render(&data(), &json!({}))
            .unwrap()
            .contains(r#"<a href="/x"><div>card</div></a>"#)
    );
    // Phrasing inside a transparent element inside <p> is still accepted.
    compile(&[
        (
            "page.fox",
            r#"Use::child = "child.fox";<p><fox:component name="child" props='{}'></fox:component></p>"#,
        ),
        (
            "child.fox",
            r#"Fragment::phrasing;<a href="/x"><em>ok</em></a>"#,
        ),
    ])
    .unwrap();
}

#[test]
fn composition_never_nests_links_buttons_or_forms_across_boundaries() {
    // A slot inside a link (directly or through a control) cannot receive a
    // fill that contains a link or button; the browser would close the outer
    // anchor and the DOM would differ from the checked tree (#92).
    let linked = r#"Fragment::phrasing; Slot::label: phrasing;
<a href="/"><fox:slot name="label"></fox:slot></a>"#;
    let through_if = r#"Fragment::phrasing; Slot::label: phrasing;
<a href="/"><fox:if test="true"><fox:slot name="label"></fox:slot></fox:if></a>"#;
    let page = |fill: &str| {
        format!(
            r#"Use::link = "link.fox";<main><fox:component name="link" props='{{}}'><fox:fill name="label">{fill}</fox:fill></fox:component></main>"#
        )
    };
    for layout in [linked, through_if] {
        for fill in [r#"<a href="/x">x</a>"#, "<button>x</button>"] {
            error(
                &[("page.fox", &page(fill)), ("link.fox", layout)],
                "nested_interactive_content",
            );
        }
        compile(&[("page.fox", &page("<em>ok</em>")), ("link.fox", layout)]).unwrap();
    }
    // A component whose markup contains a link cannot sit inside a link.
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<main><a href="/"><fox:component name="child" props='{}'></fox:component></a></main>"#,
            ),
            ("child.fox", r#"Fragment::phrasing;<a href="/x">x</a>"#),
        ],
        "nested_interactive_content",
    );
    // Forms never nest, including through a component and a loop.
    error(
        &[
            (
                "page.fox",
                r#"Use::child = "child.fox";<main><form action="/a"><fox:each items="data.cards" as="card"><fox:component name="child" props='{}'></fox:component></fox:each></form></main>"#,
            ),
            (
                "child.fox",
                r#"Fragment::flow;<form action="/b"><p>x</p></form>"#,
            ),
        ],
        "nested_interactive_content",
    );
    // A slot passed through another component keeps the outer context.
    error(
        &[
            (
                "page.fox",
                r#"Use::outer = "outer.fox";<main><fox:component name="outer" props='{}'><fox:fill name="inner"><a href="/x">x</a></fox:fill></fox:component></main>"#,
            ),
            (
                "outer.fox",
                r#"Fragment::phrasing; Slot::inner: phrasing; Use::link = "link.fox";
<fox:component name="link" props='{}'><fox:fill name="label"><fox:slot name="inner"></fox:slot></fox:fill></fox:component>"#,
            ),
            ("link.fox", linked),
        ],
        "nested_interactive_content",
    );
    // Links and forms side by side are fine.
    compile(&[
        (
            "page.fox",
            r#"Use::child = "child.fox";<main><form action="/a"><p>x</p></form><fox:component name="child" props='{}'></fox:component></main>"#,
        ),
        ("child.fox", r#"Fragment::flow;<form action="/b"><a href="/x">x</a></form>"#),
    ])
    .unwrap();
}
