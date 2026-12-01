//! Fixed-schema proof adapter, not a stable general-purpose browser API.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use fox_framework::template::{
    CompiledTemplate, Diagnostic, EngineBuilder, Field, Limits, Record, Type,
};
use serde_json::{Value, json};
use std::sync::Arc;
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
        let page = Record::new([
            ("title", Field::required(Type::String)),
            ("description", Field::required(Type::String)),
            ("url", Field::required(Type::String)),
            (
                "features",
                Field::required(Type::Array(Box::new(Type::String))),
            ),
        ])?;
        let engine = Arc::new(EngineBuilder::new("Page").record("Page", page)?.build()?);
        Ok(Self {
            template: engine.compile(source)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
