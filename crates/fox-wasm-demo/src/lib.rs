//! Fixed-schema proof adapter, not a stable general-purpose browser API.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use fox_framework::template::{
    BundleDiagnostic, Cancellation, CompiledBundle, CompiledTemplate, Diagnostic, Engine,
    EngineBuilder, Field, Limits, Record, RenderOptions, Type,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use wasm_bindgen::prelude::*;

/// A reviewed demo template compiled once and rendered with independent data.
#[wasm_bindgen]
pub struct DemoRenderer {
    template: CompiledTemplate,
}

#[wasm_bindgen]
impl DemoRenderer {
    /// Compile with a fixed `Page` schema and no native helper capabilities.
    ///
    /// Errors cross the binding as a sanitized JSON diagnostic string.
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str) -> Result<DemoRenderer, String> {
        Self::compile(source).map_err(|error| {
            serde_json::to_string(&error).expect("engine diagnostics are JSON serializable")
        })
    }

    /// Return the engine's generation contract as JSON.
    pub fn contract(&self) -> String {
        self.template.contract().to_string()
    }

    /// Return `{ok, html}` or `{ok, diagnostic}`, never partial-success HTML.
    ///
    /// Bound raw JSON bytes before parsing, in addition to engine value limits.
    pub fn render(&self, data_json: &str) -> String {
        let result = if data_json.len() > Limits::default().input_bytes {
            Err(Diagnostic {
                code: "resource_limit",
                resource: Some("input_bytes"),
                span: None,
            })
        } else {
            serde_json::from_str::<Value>(data_json)
                .map_err(|_| Diagnostic::new("invalid_json", None))
                .and_then(|data| self.template.render(&data, &json!({})))
        };
        match result {
            Ok(html) => json!({"ok": true, "html": html}).to_string(),
            Err(diagnostic) => json!({"ok": false, "diagnostic": diagnostic}).to_string(),
        }
    }
}

impl DemoRenderer {
    fn compile(source: &str) -> Result<Self, Diagnostic> {
        let engine = demo_engine()?;
        Ok(Self {
            template: engine.compile(source)?,
        })
    }
}

fn demo_engine() -> Result<Arc<Engine>, Diagnostic> {
    let page = Record::new([
        ("title", Field::required(Type::String)),
        ("description", Field::required(Type::String)),
        ("url", Field::required(Type::String)),
        (
            "features",
            Field::required(Type::Array(Box::new(Type::String))),
        ),
    ])?;
    Ok(Arc::new(
        EngineBuilder::new("Page").record("Page", page)?.build()?,
    ))
}

/// Fixed-schema composition proof; not a stable generic browser API.
#[wasm_bindgen]
pub struct BundleDemoRenderer {
    bundle: CompiledBundle,
}

#[wasm_bindgen]
impl BundleDemoRenderer {
    /// Compile explicit virtual sources with the same fixed `Page` demo schema.
    #[wasm_bindgen(constructor)]
    pub fn new(entry: &str, sources_json: &str) -> Result<BundleDemoRenderer, String> {
        Self::compile(entry, sources_json).map_err(|error| {
            serde_json::to_string(&error).expect("engine diagnostics are JSON serializable")
        })
    }

    /// Return the composition generation contract as JSON.
    pub fn contract(&self) -> String {
        self.bundle.contract().to_string()
    }

    /// Render explicit data and entry bindings, returning complete HTML or a diagnostic.
    pub fn render(&self, data_json: &str, bindings_json: &str) -> String {
        let result = if data_json.len().saturating_add(bindings_json.len())
            > Limits::default().input_bytes
        {
            Err(Diagnostic {
                code: "resource_limit",
                resource: Some("input_bytes"),
                span: None,
            })
        } else {
            serde_json::from_str::<Value>(data_json)
                .and_then(|data| {
                    serde_json::from_str::<Value>(bindings_json).map(|bindings| (data, bindings))
                })
                .map_err(|_| Diagnostic::new("invalid_json", None))
        };
        let result = result
            .map_err(BundleDiagnostic::from)
            .and_then(|(data, bindings)| self.bundle.render(&data, &bindings));
        outcome(result).to_string()
    }
}

impl BundleDemoRenderer {
    fn compile(entry: &str, sources_json: &str) -> Result<Self, BundleDiagnostic> {
        if sources_json.len() > Limits::default().source_bytes {
            return Err(Diagnostic {
                code: "resource_limit",
                resource: Some("source_bytes"),
                span: None,
            }
            .into());
        }
        let sources: BTreeMap<String, String> = serde_json::from_str(sources_json)
            .map_err(|_| Diagnostic::new("invalid_json", None))?;
        Ok(Self {
            bundle: demo_engine()?.compile_bundle(entry, &sources)?,
        })
    }
}

fn outcome(result: Result<String, BundleDiagnostic>) -> Value {
    match result {
        Ok(html) => json!({"ok":true, "html":html}),
        Err(diagnostic) => json!({"ok":false, "diagnostic":diagnostic}),
    }
}

/// Execute identical fixtures natively and in real WASM, including failure recovery.
#[wasm_bindgen]
pub fn composition_proof() -> String {
    let sources = json!({
        "page.fox": r#"Use::shell = "layout.fox"; Input::title: string = () => data.title;
Use::item = "item.fox";
<fox:component name="shell" props='{"title":"layout"}'><fox:fill name="body">
<h1>$title</h1><fox:if test="true"><fox:each items="data.features" as="feature"><fox:component name="item" props='{"text":locals.feature, "url":data.url}'></fox:component></fox:each></fox:if>
</fox:fill></fox:component>"#,
        "layout.fox": r#"Input::title: string; Input::language: string = "en"; Input::description: string = () => data.description;
Slot::body: flow; Slot::optional?: phrasing;
<!DOCTYPE html><html lang="$language"><head><title>$title</title><meta name="description" content="$description"><link rel="alternate" href="/es/" hreflang="$language"></head><body><main><fox:slot name="body"></fox:slot></main><p><fox:slot name="optional"></fox:slot></p></body></html>"#,
        "item.fox": r#"Fragment::phrasing; Input::text: string; Input::url: string;
<a href="$url">$text</a>"#,
    }).to_string();
    let renderer =
        BundleDemoRenderer::new("page.fox", &sources).expect("reviewed proof sources compile");
    let data = json!({"title":"<Fox é>", "description":"proof", "url":"/safe", "features":["first", "<second>"]});
    let mut cases = Vec::new();
    cases.push(json!({"case":"ordered-slots-scopes", "result":outcome(renderer.bundle.render(&data, &json!({})))}));
    let mut empty = data.clone();
    empty["features"] = json!([]);
    cases.push(
        json!({"case":"empty-array", "result":outcome(renderer.bundle.render(&empty, &json!({})))}),
    );
    let mut wrong = data.clone();
    wrong["title"] = json!(7);
    cases.push(
        json!({"case":"type-error", "result":outcome(renderer.bundle.render(&wrong, &json!({})))}),
    );
    let mut unsafe_url = data.clone();
    unsafe_url["url"] = json!("javascript:private");
    cases.push(json!({"case":"child-url-error", "result":outcome(renderer.bundle.render(&unsafe_url, &json!({})))}));
    cases.push(json!({"case":"invalid-json", "result":serde_json::from_str::<Value>(&renderer.render("{", "{}")).unwrap()}));
    for (name, limits) in [
        (
            "aggregate-output",
            Limits {
                output_bytes: 50,
                ..Limits::default()
            },
        ),
        (
            "aggregate-work",
            Limits {
                work: 400,
                ..Limits::default()
            },
        ),
    ] {
        cases.push(json!({"case":name, "result":outcome(renderer.bundle.render_with(&data, &json!({}), RenderOptions { limits: Some(limits), ..RenderOptions::default() }))}));
    }
    let cancellation = Cancellation::default();
    cancellation.cancel();
    cases.push(json!({"case":"cancelled", "result":outcome(renderer.bundle.render_with(&data, &json!({}), RenderOptions { cancellation, ..RenderOptions::default() }))}));
    cases.push(
        json!({"case":"recovery", "result":outcome(renderer.bundle.render(&data, &json!({})))}),
    );
    for (name, sources) in [
        (
            "unused-cycle",
            json!({"page.fox":r#"Use::child = "child.fox";<p>entry</p>"#, "child.fox":r#"Use::parent = "page.fox";Fragment::flow;<p>unused</p>"#}),
        ),
        (
            "skipped-type-error",
            json!({"page.fox":r#"Use::child = "child.fox";<fox:if test="false"><fox:component name="child" props='{"text":3}'></fox:component></fox:if>"#, "child.fox":r#"Fragment::flow;Input::text: string;<p>$text</p>"#}),
        ),
    ] {
        let diagnostic = BundleDemoRenderer::new("page.fox", &sources.to_string())
            .err()
            .expect("invalid proof rejected");
        cases.push(json!({"case":name, "compileDiagnostic":serde_json::from_str::<Value>(&diagnostic).unwrap()}));
    }
    json!({"language":renderer.bundle.contract()["language"], "cases":cases}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_composition_fixtures_cover_success_errors_and_recovery() {
        let proof: Value = serde_json::from_str(&composition_proof()).unwrap();
        let cases: BTreeMap<_, _> = proof["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| (case["case"].as_str().unwrap(), case))
            .collect();
        let html = cases["ordered-slots-scopes"]["result"]["html"]
            .as_str()
            .unwrap();
        assert_eq!(html.matches("<html ").count(), 1);
        assert!(html.contains("<title>layout</title>"));
        assert!(html.contains(r#"<html lang="en">"#));
        assert!(html.contains(r#"<meta name="description" content="proof">"#));
        assert!(html.contains("<h1>&lt;Fox é&gt;</h1>"));
        assert!(html.find(">first</a>").unwrap() < html.find(">&lt;second&gt;</a>").unwrap());
        assert_eq!(
            cases["recovery"]["result"],
            cases["ordered-slots-scopes"]["result"]
        );
        for (case, code) in [
            ("type-error", "type_mismatch"),
            ("child-url-error", "invalid_dynamic_url"),
            ("invalid-json", "invalid_json"),
            ("aggregate-output", "resource_limit"),
            ("aggregate-work", "resource_limit"),
            ("cancelled", "cancelled"),
        ] {
            let result = &cases[case]["result"];
            assert_eq!(result["ok"], false, "{case}");
            assert_eq!(result["diagnostic"]["diagnostic"]["code"], code, "{case}");
            assert!(result.get("html").is_none());
        }
        assert_eq!(
            cases["child-url-error"]["result"]["diagnostic"]["module"],
            "item.fox"
        );
        assert!(!proof.to_string().contains("private"));
    }

    fn renderer() -> DemoRenderer {
        DemoRenderer::new("Input::title: string = () => data.title;<h1>$title</h1>").unwrap()
    }

    #[test]
    fn errors_are_explicit_and_do_not_poison_a_reused_template() {
        let renderer = renderer();
        for (input, code) in [
            ("{", "invalid_json"),
            (
                r#"{"title":1,"description":"","url":"/","features":[]}"#,
                "type_mismatch",
            ),
            (
                r#"{"title":"Fox","description":"","url":"/","features":[],"secret":true}"#,
                "unknown_record_field",
            ),
        ] {
            let result: Value = serde_json::from_str(&renderer.render(input)).unwrap();
            assert_eq!(result["ok"], false, "{result}");
            assert_eq!(result["diagnostic"]["code"], code, "{result}");
            assert!(result.get("html").is_none());
            assert!(!result.to_string().contains("secret"));
        }
        let result: Value = serde_json::from_str(
            &renderer.render(r#"{"title":"<Fox>","description":"","url":"/","features":[]}"#),
        )
        .unwrap();
        assert_eq!(result["ok"], true);
        assert!(
            result["html"]
                .as_str()
                .unwrap()
                .contains("<h1>&lt;Fox&gt;</h1>")
        );
    }

    #[test]
    fn json_size_is_checked_before_decoding() {
        let result: Value = serde_json::from_str(
            &renderer().render(&" ".repeat(Limits::default().input_bytes + 1)),
        )
        .unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["diagnostic"]["code"], "resource_limit");
        assert_eq!(result["diagnostic"]["resource"], "input_bytes");
        assert!(result.get("html").is_none());
    }
}
