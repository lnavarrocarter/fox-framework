use fox_framework::template::{EngineBuilder, Field, Helper, Record, Type};
use serde_json::{Value, json};
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let page = Record::new([
        ("title", Field::required(Type::String)),
        ("description", Field::required(Type::String)),
        ("url", Field::required(Type::String)),
        (
            "features",
            Field::required(Type::Array(Box::new(Type::String))),
        ),
    ])?;
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record("Page", page)?
            .helper(Helper::new(
                "text.upper",
                "1",
                vec![Type::String],
                Type::String,
                |args, budget| {
                    let text = args[0].as_str().expect("engine validated argument");
                    budget.allocation(text.len())?;
                    Ok(Value::String(text.to_ascii_uppercase()))
                },
            ))?
            .build()?,
    );
    let document = engine.compile(r#"
Input::title: string = () => helpers.text.upper(data.title);
Input::description: string = () => data.description;
Input::url: string = () => data.url;
Input::feature: string = () => data.features[0] ?? "More coming soon";
<!doctype html>
<html lang="en"><head><title>$title</title><link rel="stylesheet" href="/site.css"></head>
<body><main><h1>$title</h1><p>$description</p><p>$feature</p><a href="$url">Get started</a></main></body></html>
"#)?;
    let human = json!({
        "title":"Fox framework", "description":"Typed web documents in Rust.",
        "url":"/docs", "features":["Static and dynamic use the same renderer."]
    });
    // A provider runs outside the engine. Its structured output is validated.
    let generated: Value = serde_json::from_str(
        r#"{
        "title":"A small studio", "description":"Web experiences for independent teams.",
        "url":"https://example.com/contact", "features":[]
    }"#,
    )?;
    println!(
        "CONTRACT\n{}",
        serde_json::to_string_pretty(&document.contract())?
    );
    println!("HUMAN\n{}", document.render(&human, &json!({}))?);
    println!(
        "GENERATED CONTENT\n{}",
        document.render(&generated, &json!({}))?
    );
    Ok(())
}
