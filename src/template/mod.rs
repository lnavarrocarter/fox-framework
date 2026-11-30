//! Typed, bounded `.fox` compilation and deterministic HTML rendering.
//!
//! Model invocation and data acquisition belong outside this engine. Templates
//! are trusted, reviewed application source; compilation is not sanitization.

mod analyze;
mod budget;
#[cfg(test)]
mod conformance;
mod eval;
mod html;
mod schema;
mod syntax;

pub use budget::{Budget, Cancellation, Limits, SourceSpan};
pub use schema::{Field, Record, Type};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, error::Error, fmt, sync::Arc};

type Span = SourceSpan;
type InputValues = BTreeMap<String, Option<Value>>;

/// A sanitized machine-readable engine failure, without render values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Stable category for authoring tools; no raw host error text.
    pub code: &'static str,
    /// UTF-8 source location when available.
    pub span: Option<SourceSpan>,
    /// Name of the exhausted resource, if this is a limit failure.
    pub resource: Option<&'static str>,
}

impl Diagnostic {
    /// Create a typed failure without including application data.
    pub fn new(code: &'static str, span: Option<SourceSpan>) -> Self {
        Self {
            code,
            span,
            resource: None,
        }
    }

    pub(super) fn limit(resource: &'static str, span: Option<Span>) -> Self {
        Self {
            code: "resource_limit",
            span,
            resource: Some(resource),
        }
    }

    pub(super) fn at(mut self, span: Span) -> Self {
        if self.span.is_none() {
            self.span = Some(span);
        }
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        if let Some(resource) = self.resource {
            write!(f, " ({resource})")?;
        }
        if let Some(span) = self.span {
            write!(f, " at {}..{}", span.start, span.end)?;
        }
        Ok(())
    }
}

impl Error for Diagnostic {}

type HelperFn = dyn Fn(&[Value], &mut Budget) -> Result<Value, Diagnostic> + Send + Sync;

/// A versioned, explicitly typed trusted native helper.
pub struct Helper {
    name: String,
    version: String,
    parameters: Vec<Type>,
    returns: Type,
    function: Arc<HelperFn>,
}

impl Helper {
    /// Register behavior and its signature; no overloads or implicit conversions.
    ///
    /// The function must be pure and cooperate with the supplied budget before
    /// additional work/allocations. Do not rely on JSON map iteration order.
    pub fn new(
        name: impl Into<String>,
        version: impl Into<String>,
        parameters: Vec<Type>,
        returns: Type,
        function: impl Fn(&[Value], &mut Budget) -> Result<Value, Diagnostic> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            parameters,
            returns,
            function: Arc::new(function),
        }
    }
}

/// Configuration consumed to construct an immutable engine.
pub struct EngineBuilder {
    data_type: String,
    records: BTreeMap<String, Record>,
    helpers: BTreeMap<String, Helper>,
    limits: Limits,
}

impl EngineBuilder {
    /// Start with the name of the closed record used for the `data` root.
    pub fn new(data_type: impl Into<String>) -> Self {
        Self {
            data_type: data_type.into(),
            records: BTreeMap::new(),
            helpers: BTreeMap::new(),
            limits: Limits::default(),
        }
    }

    /// Set finite engine ceilings.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Add a named record, rejecting duplicate/reserved names.
    pub fn record(mut self, name: impl Into<String>, record: Record) -> Result<Self, Diagnostic> {
        let name = name.into();
        if !schema::identifier(&name) || self.records.contains_key(&name) {
            return Err(Diagnostic::new("invalid_record_registration", None));
        }
        self.records.insert(name, record);
        Ok(self)
    }

    /// Add one helper. A name cannot be registered twice, even across versions.
    pub fn helper(mut self, helper: Helper) -> Result<Self, Diagnostic> {
        if helper.name.is_empty()
            || !helper.name.split('.').all(schema::identifier)
            || helper.version.is_empty()
            || self.helpers.contains_key(&helper.name)
        {
            return Err(Diagnostic::new("invalid_helper_registration", None));
        }
        self.helpers.insert(helper.name.clone(), helper);
        Ok(self)
    }

    /// Validate schemas/signatures and freeze this registry.
    pub fn build(self) -> Result<Engine, Diagnostic> {
        self.limits.validate()?;
        let mut budget = Budget::new(self.limits.clone(), Cancellation::default());
        for name in self.records.keys() {
            schema::check_types(
                &Type::Named(name.clone()),
                &self.records,
                &mut Default::default(),
                &mut budget,
                0,
            )?;
        }
        if !self.records.contains_key(&self.data_type) {
            return Err(Diagnostic::new("unknown_data_type", None));
        }
        for helper in self.helpers.values() {
            for ty in helper
                .parameters
                .iter()
                .chain(std::iter::once(&helper.returns))
            {
                schema::check_types(ty, &self.records, &mut Default::default(), &mut budget, 0)?;
            }
        }
        Ok(Engine {
            data_type: self.data_type,
            records: self.records,
            helpers: self.helpers,
            limits: self.limits,
        })
    }
}

/// Immutable schemas, helper registry and resource ceilings.
///
/// Registration is a builder operation, not a mutable-engine operation:
///
/// ```compile_fail
/// use fox_framework::template::{Engine, Helper};
/// fn register_after_construction(engine: &mut Engine, helper: Helper) {
///     engine.helper(helper);
/// }
/// ```
pub struct Engine {
    data_type: String,
    records: BTreeMap<String, Record>,
    helpers: BTreeMap<String, Helper>,
    limits: Limits,
}

impl Engine {
    /// Compile and statically validate a complete `.fox` source document.
    pub fn compile(self: &Arc<Self>, source: &str) -> Result<CompiledTemplate, Diagnostic> {
        self.compile_with(source, Cancellation::default())
    }

    /// Compile with cooperative host cancellation.
    pub fn compile_with(
        self: &Arc<Self>,
        source: &str,
        cancellation: Cancellation,
    ) -> Result<CompiledTemplate, Diagnostic> {
        let mut budget = Budget::new(self.limits.clone(), cancellation);
        if source.len() > self.limits.source_bytes {
            return Err(Diagnostic::limit("source_bytes", None));
        }
        budget.charge(source.len())?;
        let (declarations, offset) = syntax::parse(source, &mut budget)?;
        let order = analyze::analyze(self, &declarations, &mut budget)?;
        let names = declarations.iter().map(|d| d.name.clone()).collect();
        let html = html::HtmlPlan::compile(&source[offset..], offset, &names, &mut budget)?;
        Ok(CompiledTemplate {
            engine: self.clone(),
            declarations,
            order,
            html,
            source_bytes: source.len(),
            compiled_depth: budget.max_depth,
        })
    }
}

/// Per-render controls; all state is independent of every other render.
#[derive(Clone, Debug, Default)]
pub struct RenderOptions {
    /// Optional ceilings, each no greater than the engine's ceiling.
    pub limits: Option<Limits>,
    /// Host-controlled cooperative cancellation.
    pub cancellation: Cancellation,
}

/// Immutable validated document, reusable with different render data.
pub struct CompiledTemplate {
    engine: Arc<Engine>,
    declarations: Vec<syntax::Declaration>,
    order: Vec<usize>,
    html: html::HtmlPlan,
    source_bytes: usize,
    compiled_depth: usize,
}

impl CompiledTemplate {
    /// Render a complete bounded HTML string. Errors never return partial HTML.
    ///
    /// Static builds and dynamic applications use this same pure API. The
    /// bindings argument must be a JSON object; computed/unknown keys fail.
    pub fn render(&self, data: &Value, bindings: &Value) -> Result<String, Diagnostic> {
        self.render_with(data, bindings, RenderOptions::default())
    }

    /// Render with independent cancellation and optionally tighter ceilings.
    pub fn render_with(
        &self,
        data: &Value,
        bindings: &Value,
        options: RenderOptions,
    ) -> Result<String, Diagnostic> {
        self.render_resolved(data, bindings, options)
            .map(|(html, _)| html)
    }

    fn render_resolved(
        &self,
        data: &Value,
        bindings: &Value,
        options: RenderOptions,
    ) -> Result<(String, InputValues), Diagnostic> {
        let limits = options.limits.unwrap_or_else(|| self.engine.limits.clone());
        limits.validate()?;
        if !limits.within(&self.engine.limits) {
            return Err(Diagnostic::new("increased_render_limit", None));
        }
        if self.source_bytes > limits.source_bytes {
            return Err(Diagnostic::limit("source_bytes", None));
        }
        if self.compiled_depth > limits.depth {
            return Err(Diagnostic::limit("depth", None));
        }
        let mut budget = Budget::new(limits, options.cancellation);
        let mut size = 0;
        schema::measure(data, &mut budget, 0, &mut size)?;
        schema::measure(bindings, &mut budget, 0, &mut size)?;
        schema::validate(
            data,
            &Type::Named(self.engine.data_type.clone()),
            &self.engine.records,
            &mut budget,
            0,
        )?;
        let bindings = bindings
            .as_object()
            .ok_or_else(|| Diagnostic::new("bindings_not_object", None))?;
        let declarations: BTreeMap<_, _> = self
            .declarations
            .iter()
            .map(|d| (d.name.as_str(), d))
            .collect();
        for name in bindings.keys() {
            let declaration = declarations
                .get(name.as_str())
                .ok_or_else(|| Diagnostic::new("unknown_binding", None))?;
            if declaration.computed {
                return Err(Diagnostic::new("computed_override", Some(declaration.span)));
            }
        }
        let mut values = BTreeMap::new();
        // Validate every external binding and literal default before native code.
        for declaration in self.declarations.iter().filter(|d| !d.computed) {
            let default = declaration
                .init
                .as_ref()
                .map(|init| eval::evaluate(init, &self.engine, data, &values, &mut budget))
                .transpose()?
                .flatten();
            if let Some(value) = &default {
                schema::validate(value, &declaration.ty, &self.engine.records, &mut budget, 0)
                    .map_err(|e| e.at(declaration.span))?;
            }
            let value = if let Some(value) = bindings.get(&declaration.name) {
                schema::validate(value, &declaration.ty, &self.engine.records, &mut budget, 0)
                    .map_err(|e| e.at(declaration.span))?;
                Some(eval::clone_value(value, &mut budget)?)
            } else if default.is_some() {
                default
            } else if declaration.optional {
                None
            } else {
                return Err(Diagnostic::new("missing_required", Some(declaration.span)));
            };
            values.insert(declaration.name.clone(), value);
        }
        for &index in &self.order {
            let declaration = &self.declarations[index];
            let value = eval::evaluate(
                declaration.init.as_ref().expect("computed initializer"),
                &self.engine,
                data,
                &values,
                &mut budget,
            )?
            .ok_or_else(|| Diagnostic::new("missing_result", Some(declaration.span)))?;
            schema::validate(
                &value,
                &declaration.ty,
                &self.engine.records,
                &mut budget,
                0,
            )
            .map_err(|e| e.at(declaration.span))?;
            values.insert(declaration.name.clone(), Some(value));
        }
        let html = self.html.render(&values, &mut budget)?;
        Ok((html, values))
    }

    /// Export a JSON Schema and helper metadata for content-generation agents.
    ///
    /// This describes accepted data, not semantic truth, template safety or
    /// permission to invoke models or publish files.
    pub fn contract(&self) -> Value {
        use serde_json::json;
        let definitions: BTreeMap<_, _> = self
            .engine
            .records
            .iter()
            .map(|(name, record)| (name, schema::json_record(record)))
            .collect();
        let properties: BTreeMap<_, _> = self
            .declarations
            .iter()
            .filter(|d| !d.computed)
            .map(|d| (&d.name, schema::json_type(&d.ty)))
            .collect();
        let required: Vec<_> = self
            .declarations
            .iter()
            .filter(|d| !d.computed && !d.optional && d.init.is_none())
            .map(|d| &d.name)
            .collect();
        let helpers: Vec<_> = self
            .engine
            .helpers
            .values()
            .map(|h| {
                json!({
                    "name": h.name, "version": h.version,
                    "parameters": h.parameters.iter().map(schema::json_type).collect::<Vec<_>>(),
                    "returns": schema::json_type(&h.returns)
                })
            })
            .collect();
        json!({
            "language": "fox-0.1",
            "numberModel": "finite-binary64",
            "mapOrder": "unspecified",
            "limits": {
                "sourceBytes":self.engine.limits.source_bytes,
                "inputBytes":self.engine.limits.input_bytes,
                "outputBytes":self.engine.limits.output_bytes,
                "depth":self.engine.limits.depth,
                "work":self.engine.limits.work
            },
            "contentSchema": {
                "$schema":"https://json-schema.org/draft/2020-12/schema",
                "$defs": definitions,
                "type":"object", "additionalProperties":false,
                "required":["data","bindings"],
                "properties":{
                    "data":schema::json_type(&Type::Named(self.engine.data_type.clone())),
                    "bindings":{"type":"object", "additionalProperties":false, "properties":properties,"required":required}
                }
            },
            "helpers":helpers
        })
    }
}
