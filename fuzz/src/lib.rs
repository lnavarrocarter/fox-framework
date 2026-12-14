use fox_framework::template::{
    CompiledTemplate, Diagnostic, Engine, EngineBuilder, Field, Helper, Limits, Record,
    RenderOptions, Type,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub const MAX_INPUT: usize = 16 * 1024;

pub const SOURCE: &str = r#"
Input::index: number = 0;
Input::key: string = "fallback";
Input::suffix?: string;
Input::picked: string = () => data.items[inputs.index] ?? data.labels[inputs.key] ?? data.note ?? data.title;
Input::value: string = () => helpers.echo(inputs.picked + (inputs.suffix ?? ""));
Input::link: string = () => data.url;
Input::total: number = () => data.score + data.score;
<a href="$link" title="$value">$value</a><p>$total</p>
"#;

pub fn limits() -> Limits {
    Limits {
        source_bytes: MAX_INPUT,
        input_bytes: 64 * 1024,
        output_bytes: 32 * 1024,
        depth: 32,
        work: 200_000,
    }
}

pub fn engine() -> Arc<Engine> {
    Arc::new(
        EngineBuilder::new("Page")
            .limits(limits())
            .record(
                "Page",
                Record::new([
                    ("title", Field::required(Type::String)),
                    ("url", Field::required(Type::String)),
                    ("score", Field::required(Type::Number)),
                    (
                        "items",
                        Field::required(Type::Array(Box::new(Type::Nullable(Box::new(
                            Type::String,
                        ))))),
                    ),
                    (
                        "labels",
                        Field::required(Type::Map(Box::new(Type::Nullable(Box::new(
                            Type::String,
                        ))))),
                    ),
                    (
                        "note",
                        Field::optional(Type::Nullable(Box::new(Type::String))),
                    ),
                    ("card", Field::optional(Type::Named("Card".into()))),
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
                ])
                .unwrap(),
            )
            .unwrap()
            .helper(Helper::new(
                "echo",
                "1",
                vec![Type::String],
                Type::String,
                |args, budget| {
                    let text = args[0].as_str().unwrap();
                    budget.allocation(text.len())?;
                    Ok(Value::String(text.to_owned()))
                },
            ))
            .unwrap()
            .build()
            .unwrap(),
    )
}

pub fn data() -> Value {
    json!({
        "title":"Fox","url":"/docs?a=1&b=2","score":2,
        "items":["First",null],"labels":{"fallback":"Map","empty":null}
    })
}

pub fn check_diagnostic(error: &Diagnostic, source: &str) {
    if let Some(span) = error.span {
        assert!(span.start <= span.end);
        assert!(span.end <= source.len());
        assert!(source.is_char_boundary(span.start));
        assert!(source.is_char_boundary(span.end));
    }
}

pub fn exercise(
    template: &CompiledTemplate,
    source: &str,
    data: &Value,
    bindings: &Value,
    options: RenderOptions,
) {
    let baseline = template.render(&self::data(), &json!({}));
    let max_output = options
        .limits
        .as_ref()
        .map_or(limits().output_bytes, |l| l.output_bytes);
    let first = template.render_with(data, bindings, options.clone());
    match &first {
        Ok(html) => assert!(html.len() <= max_output),
        Err(error) => check_diagnostic(error, source),
    }
    assert_eq!(first, template.render_with(data, bindings, options));
    assert_eq!(baseline, template.render(&self::data(), &json!({})));
}
