use fox_framework::{
    FoxFactory, Method, ServerConfig,
    api::{JsonApi, Operation},
    json,
    observe::Observability,
    render::HttpRenderer,
    template::{EngineBuilder, Field, Record, Type},
};
use serde_json::{Value, json as value};
use std::{collections::BTreeMap, error::Error, sync::Arc};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([("title", Field::required(Type::String))])?,
            )?
            .build()?,
    );
    let api = JsonApi::new().route(
        Operation::new(
            "echo-page",
            Method::POST,
            "/pages/:id",
            Some(engine.clone()),
            engine.clone(),
        ),
        |_request, data| async move { Ok(data) },
    )?;
    let document = api.document("Fox example", "1");
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 2 && args[0] == "--check-openapi" {
        let schema: Value = serde_json::from_slice(&std::fs::read(&args[1])?)?;
        jsonschema::validator_for(&schema)?
            .validate(&document)
            .map_err(|error| error.to_string())?;
        println!("OpenAPI document independently validated");
        return Ok(());
    }
    if !args.is_empty() {
        return Err("usage: cargo run --example web_api [-- --check-openapi <schema.json>]".into());
    }
    let bundle = engine.compile_bundle("page.fox",&BTreeMap::from([("page.fox".into(),
        "Input::title: string = () => data.title;\n<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>$title</title></head><body><h1>$title</h1></body></html>".into())]))?;
    let renderer = HttpRenderer::new(Arc::new(bundle), 4)?;
    let observer = Observability::new(128)?;
    let app = api
        .mount(FoxFactory::create(ServerConfig::default())?.observability(observer))?
        .route(Method::GET, "/openapi.json", move |_| {
            let document = document.clone();
            async move { json(&document) }
        })?
        .route(Method::GET, "/", move |_| {
            let renderer = renderer.clone();
            async move {
                let host_data = value!({"title":"Fox web/API example"});
                renderer.render(host_data, value!({})).await
            }
        })?;
    let server = app.bind().await?;
    println!("Fox web/API example: http://{}", server.local_addr()?);
    let mut signal_error = None;
    server
        .serve_until(async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                signal_error = Some(error);
            }
        })
        .await?;
    if let Some(error) = signal_error {
        return Err(error.into());
    }
    Ok(())
}
