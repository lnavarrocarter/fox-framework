//! Explicit virtual modules and compiler-owned lexical composition.

use super::{
    Budget, Cancellation, CompiledTemplate, Diagnostic, Engine, InputValues, RenderOptions,
    SourceSpan, Type,
    analyze::{self, Shape},
    eval,
    html::{self, Category, HtmlPlan, Nesting},
    schema,
    syntax::{self, Declaration, Expr, Kind},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    sync::Arc,
};

/// Language identifier for explicit typed module composition.
pub const COMPOSITION_LANGUAGE: &str = "fox-composition-0.1";

/// A sanitized engine diagnostic attributed to a validated virtual module ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BundleDiagnostic {
    /// Registry key, never a filesystem path or render value.
    pub module: Option<String>,
    /// The existing stable engine diagnostic.
    pub diagnostic: Diagnostic,
}

impl From<Diagnostic> for BundleDiagnostic {
    fn from(diagnostic: Diagnostic) -> Self {
        Self {
            module: None,
            diagnostic,
        }
    }
}

impl BundleDiagnostic {
    /// Stable catalogue code of the underlying engine diagnostic.
    pub fn fox_code(&self) -> &'static str {
        self.diagnostic.fox_code()
    }

    fn at(mut self, module: &str, span: SourceSpan) -> Self {
        if self.module.is_none() {
            self.module = Some(module.to_owned());
            self.diagnostic = self.diagnostic.at(span);
        }
        self
    }
}

impl fmt::Display for BundleDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(module) = &self.module {
            write!(f, "{module}: ")?;
        }
        self.diagnostic.fmt(f)
    }
}

impl Error for BundleDiagnostic {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.diagnostic)
    }
}

#[derive(Clone)]
struct Slot {
    category: Category,
    optional: bool,
    /// Interactive/form ancestors around this slot in its module, so a fill
    /// cannot nest `a`/`button`/`form` that the browser would restructure.
    context: Nesting,
}

struct Header {
    declarations: Vec<Declaration>,
    imports: BTreeMap<String, String>,
    slots: BTreeMap<String, Slot>,
    category: Category,
    offset: usize,
}

struct Module {
    template: CompiledTemplate,
    controls: Vec<Control>,
    slots: BTreeMap<String, Slot>,
    category: Category,
    span: SourceSpan,
}

struct Body {
    html: HtmlPlan,
    controls: Vec<Control>,
    span: SourceSpan,
    /// Interactive/form ancestors of each slot inserted in this body, relative
    /// to the body's root, including slots inside nested controls and fills.
    slots: BTreeMap<String, Nesting>,
}

struct Control {
    kind: ControlKind,
    span: SourceSpan,
}

enum ControlKind {
    Component {
        module: String,
        props: Expr,
        fills: BTreeMap<String, Body>,
    },
    Slot(String),
    Each {
        items: Expr,
        alias: String,
        body: Body,
    },
    If {
        test: Expr,
        body: Body,
    },
}

/// An immutable, statically checked bundle, independent of host I/O.
pub struct CompiledBundle {
    engine: Arc<Engine>,
    entry: String,
    modules: BTreeMap<String, Module>,
    source_bytes: usize,
    compiled_depth: usize,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.is_ascii()
        && id.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
                })
        })
}

pub(super) fn compile(
    engine: &Arc<Engine>,
    entry: &str,
    sources: &BTreeMap<String, String>,
) -> Result<CompiledBundle, BundleDiagnostic> {
    let mut compiler = compiler(engine, entry, sources)?;
    compiler.visit(entry, 0)?;
    let root = &compiler.modules[entry];
    if root.category != Category::Document {
        return Err(
            BundleDiagnostic::from(Diagnostic::new("entry_requires_document", None))
                .at(entry, root.span),
        );
    }
    if root.slots.values().any(|slot| !slot.optional) {
        return Err(
            BundleDiagnostic::from(Diagnostic::new("missing_required_fill", None))
                .at(entry, root.span),
        );
    }
    Ok(CompiledBundle {
        engine: engine.clone(),
        entry: entry.to_owned(),
        modules: compiler.modules,
        source_bytes: compiler.source_bytes,
        compiled_depth: compiler.budget.max_depth,
    })
}

/// Compile module `id` and its imports as they would compile inside any
/// bundle, without requiring `id` to be a document entry. Used to check
/// modules no page reaches.
pub(super) fn check_module(
    engine: &Arc<Engine>,
    id: &str,
    sources: &BTreeMap<String, String>,
) -> Result<(), BundleDiagnostic> {
    compiler(engine, id, sources)?.visit(id, 0)
}

/// Ids module `source` imports, if its header parses.
pub(super) fn imports(engine: &Engine, source: &str) -> Option<Vec<String>> {
    let mut budget = Budget::new(engine.limits.clone(), Cancellation::default());
    let header = header(source, &mut budget).ok()?;
    Some(header.imports.into_values().collect())
}

fn compiler<'a>(
    engine: &'a Arc<Engine>,
    entry: &str,
    sources: &'a BTreeMap<String, String>,
) -> Result<Compiler<'a>, BundleDiagnostic> {
    if sources.len() > 128 {
        return Err(Diagnostic::limit("modules", None).into());
    }
    let mut budget = Budget::new(engine.limits.clone(), Cancellation::default());
    budget.charge(entry.len())?;
    if !valid_id(entry) {
        return Err(Diagnostic::new("invalid_module_id", None).into());
    }
    for id in sources.keys() {
        budget.charge(id.len() + 1)?;
        if !valid_id(id) {
            return Err(Diagnostic::new("invalid_module_id", None).into());
        }
    }
    Ok(Compiler {
        engine,
        sources,
        modules: BTreeMap::new(),
        active: BTreeSet::new(),
        budget,
        source_bytes: 0,
    })
}

struct Compiler<'a> {
    engine: &'a Arc<Engine>,
    sources: &'a BTreeMap<String, String>,
    modules: BTreeMap<String, Module>,
    active: BTreeSet<String>,
    budget: Budget,
    source_bytes: usize,
}

impl Compiler<'_> {
    fn visit(&mut self, id: &str, depth: usize) -> Result<(), BundleDiagnostic> {
        let source = self
            .sources
            .get(id)
            .ok_or_else(|| BundleDiagnostic::from(Diagnostic::new("unknown_module", None)))?;
        let span = SourceSpan {
            start: 0,
            end: source.len(),
        };
        let result = self.visit_source(id, source, depth);
        result.map_err(|error| error.at(id, span))
    }

    fn visit_source(
        &mut self,
        id: &str,
        source: &str,
        depth: usize,
    ) -> Result<(), BundleDiagnostic> {
        self.budget.depth(depth)?;
        if self.active.contains(id) {
            return Err(Diagnostic::new("module_cycle", None).into());
        }
        if self.modules.contains_key(id) {
            return Ok(());
        }
        self.source_bytes = self
            .source_bytes
            .checked_add(source.len())
            .ok_or_else(|| Diagnostic::limit("source_bytes", None))?;
        if self.source_bytes > self.engine.limits.source_bytes {
            return Err(Diagnostic::limit("source_bytes", None).into());
        }
        self.budget.charge(source.len())?;
        if source.to_ascii_lowercase().contains(html::CONTROL_MARKER) {
            return Err(Diagnostic::new("reserved_html_marker", None).into());
        }
        let header = header(source, &mut self.budget)?;
        self.active.insert(id.to_owned());
        for target in header.imports.values() {
            self.visit(target, depth + 1)?;
        }
        let order = analyze::analyze(self.engine, &header.declarations, &mut self.budget)?;
        let mut builder = BodyCompiler {
            engine: self.engine,
            source,
            header: &header,
            modules: &self.modules,
            budget: &mut self.budget,
            slots_seen: BTreeSet::new(),
        };
        let body = builder.body(
            header.offset,
            source.len(),
            &BTreeMap::new(),
            if header.category == Category::Document {
                None
            } else {
                Some(header.category)
            },
            0,
        )?;
        let mut slots = header.slots;
        for (name, context) in &body.slots {
            if let Some(slot) = slots.get_mut(name) {
                slot.context = slot.context.union(*context);
            }
        }
        self.modules.insert(
            id.to_owned(),
            Module {
                template: CompiledTemplate {
                    engine: self.engine.clone(),
                    declarations: header.declarations,
                    order,
                    html: body.html,
                    source_bytes: source.len(),
                    compiled_depth: 0,
                },
                controls: body.controls,
                slots,
                category: header.category,
                span: SourceSpan {
                    start: header.offset,
                    end: source.len(),
                },
            },
        );
        self.active.remove(id);
        Ok(())
    }
}

fn failure(code: &'static str, start: usize, end: usize) -> Diagnostic {
    Diagnostic::new(code, Some(SourceSpan { start, end }))
}

fn whitespace(source: &str, mut pos: usize) -> usize {
    while source
        .as_bytes()
        .get(pos)
        .is_some_and(u8::is_ascii_whitespace)
    {
        pos += 1;
    }
    pos
}

fn trivia(mut source: &str) -> bool {
    loop {
        source = source.trim_matches([' ', '\t', '\r', '\n']);
        if source.is_empty() {
            return true;
        }
        let Some(comment) = source.strip_prefix("<!--") else {
            return false;
        };
        let Some(end) = comment.find("-->") else {
            return false;
        };
        source = &comment[end + 3..];
    }
}

fn header(source: &str, budget: &mut Budget) -> Result<Header, Diagnostic> {
    let mut header = Header {
        declarations: Vec::new(),
        imports: BTreeMap::new(),
        slots: BTreeMap::new(),
        category: Category::Document,
        offset: 0,
    };
    let mut pos = 0;
    let mut names = BTreeSet::new();
    let mut fragment_seen = false;
    loop {
        let start = whitespace(source, pos);
        budget.charge(start - pos + 1)?;
        if source[start..].starts_with("Input::") {
            let (mut declarations, length) = syntax::parse(&source[start..], budget)
                .map_err(|error| shift_error(error, start))?;
            for declaration in &mut declarations {
                if !names.insert(declaration.name.clone()) {
                    return Err(failure("duplicate_input", start, start + length));
                }
                declaration.span.start += start;
                declaration.span.end += start;
                if let Some(init) = &mut declaration.init {
                    init.shift(start);
                }
            }
            header.declarations.extend(declarations);
            pos = start + length;
            continue;
        }
        let directive = ["Use::", "Fragment::", "Slot::"]
            .into_iter()
            .find(|directive| source[start..].starts_with(directive));
        let Some(directive) = directive else {
            header.offset = pos;
            break;
        };
        let end = source[start..]
            .find(';')
            .map(|i| start + i)
            .ok_or_else(|| failure("syntax_error", start, source.len()))?;
        budget.charge(end - start + 1)?;
        let content = source[start + directive.len()..end].trim();
        match directive {
            "Use::" => {
                let (alias, target) = content
                    .split_once('=')
                    .ok_or_else(|| failure("invalid_import", start, end + 1))?;
                let alias = alias.trim();
                if target.contains('\\') {
                    return Err(failure("invalid_import", start, end + 1));
                }
                let target: String = serde_json::from_str(target.trim())
                    .map_err(|_| failure("invalid_import", start, end + 1))?;
                if !schema::identifier(alias)
                    || !valid_id(&target)
                    || target.contains('\\')
                    || header.imports.insert(alias.to_owned(), target).is_some()
                {
                    return Err(failure("invalid_import", start, end + 1));
                }
            }
            "Fragment::" => {
                if fragment_seen {
                    return Err(failure("duplicate_fragment", start, end + 1));
                }
                fragment_seen = true;
                header.category = category(content, start, end)?;
            }
            _ => {
                let (name, ty) = content
                    .split_once(':')
                    .ok_or_else(|| failure("invalid_slot", start, end + 1))?;
                let name = name.trim();
                let optional = name.ends_with('?');
                let name = name.strip_suffix('?').unwrap_or(name);
                let slot = Slot {
                    category: category(ty.trim(), start, end)?,
                    optional,
                    context: Nesting::default(),
                };
                if !schema::identifier(name) || header.slots.insert(name.to_owned(), slot).is_some()
                {
                    return Err(failure("invalid_slot", start, end + 1));
                }
            }
        }
        pos = end + 1;
    }
    Ok(header)
}

fn category(value: &str, start: usize, end: usize) -> Result<Category, Diagnostic> {
    match value {
        "flow" => Ok(Category::Flow),
        "phrasing" => Ok(Category::Phrasing),
        _ => Err(failure("invalid_fragment_category", start, end)),
    }
}

fn shift_error(mut error: Diagnostic, offset: usize) -> Diagnostic {
    if let Some(span) = &mut error.span {
        span.start += offset;
        span.end += offset;
    }
    error
}

struct Tag {
    name: String,
    attrs: BTreeMap<String, (String, SourceSpan)>,
    start: usize,
    end: usize,
    closing: bool,
}

fn next_tag(source: &str, start: usize, end: usize) -> Option<usize> {
    ["<fox:", "</fox:"]
        .into_iter()
        .filter_map(|needle| source[start..end].find(needle).map(|pos| start + pos))
        .min()
}

fn tag(source: &str, start: usize, limit: usize, budget: &mut Budget) -> Result<Tag, Diagnostic> {
    let closing = source[start..].starts_with("</");
    let name_start = start + if closing { 6 } else { 5 };
    let mut pos = name_start;
    while pos < limit && source.as_bytes()[pos].is_ascii_lowercase() {
        pos += 1;
    }
    let name = &source[name_start..pos];
    if !matches!(name, "component" | "fill" | "slot" | "each" | "if") {
        return Err(failure("unknown_control", start, pos));
    }
    let mut attrs = BTreeMap::new();
    loop {
        let before = pos;
        pos = whitespace(source, pos).min(limit);
        budget.charge(pos - before + 1)?;
        if source.as_bytes().get(pos) == Some(&b'>') {
            pos += 1;
            break;
        }
        if closing || pos == before {
            return Err(failure("invalid_control_syntax", start, pos));
        }
        let key_start = pos;
        while pos < limit && source.as_bytes()[pos].is_ascii_lowercase() {
            pos += 1;
        }
        let key = &source[key_start..pos];
        if key.is_empty() {
            return Err(failure("invalid_control_syntax", start, pos));
        }
        pos = whitespace(source, pos);
        if source.as_bytes().get(pos) != Some(&b'=') {
            return Err(failure("invalid_control_syntax", start, pos));
        }
        pos = whitespace(source, pos + 1);
        let quote = *source
            .as_bytes()
            .get(pos)
            .filter(|b| matches!(b, b'\'' | b'"'))
            .ok_or_else(|| failure("invalid_control_syntax", start, pos))?;
        let value_start = pos + 1;
        pos = source[value_start..limit]
            .find(char::from(quote))
            .map(|i| value_start + i)
            .ok_or_else(|| failure("invalid_control_syntax", start, limit))?;
        budget.charge(pos - key_start + 1)?;
        let value = source[value_start..pos].to_owned();
        if attrs
            .insert(
                key.to_owned(),
                (
                    value,
                    SourceSpan {
                        start: value_start,
                        end: pos,
                    },
                ),
            )
            .is_some()
        {
            return Err(failure("duplicate_control_attribute", key_start, pos));
        }
        pos += 1;
    }
    Ok(Tag {
        name: name.to_owned(),
        attrs,
        start,
        end: pos,
        closing,
    })
}

fn block(source: &str, open: &Tag, end: usize, budget: &mut Budget) -> Result<Tag, Diagnostic> {
    let mut stack = vec![open.name.clone()];
    let mut pos = open.end;
    while let Some(start) = next_tag(source, pos, end) {
        budget.charge(start - pos + 1)?;
        let next = tag(source, start, end, budget)?;
        if next.closing {
            if stack.pop().as_deref() != Some(&next.name) {
                return Err(failure("mismatched_control", next.start, next.end));
            }
            if stack.is_empty() {
                return Ok(next);
            }
        } else {
            budget.depth(stack.len() + 1)?;
            stack.push(next.name.clone());
        }
        pos = next.end;
    }
    Err(failure("unclosed_control", open.start, open.end))
}

impl Tag {
    fn attributes(&self, expected: &[&str]) -> Result<(), Diagnostic> {
        if self.attrs.len() != expected.len()
            || expected.iter().any(|key| !self.attrs.contains_key(*key))
        {
            return Err(failure("invalid_control_attributes", self.start, self.end));
        }
        Ok(())
    }

    fn name_value(&self, key: &str) -> Result<String, Diagnostic> {
        let (name, span) = &self.attrs[key];
        if !schema::identifier(name) {
            return Err(Diagnostic::new("invalid_identifier", Some(*span)));
        }
        Ok(name.clone())
    }

    fn expression(&self, key: &str, budget: &mut Budget) -> Result<Expr, Diagnostic> {
        let (source, span) = &self.attrs[key];
        let mut expr =
            syntax::expression(source, budget).map_err(|error| shift_error(error, span.start))?;
        expr.shift(span.start);
        Ok(expr)
    }
}

struct BodyCompiler<'a> {
    engine: &'a Engine,
    source: &'a str,
    header: &'a Header,
    modules: &'a BTreeMap<String, Module>,
    budget: &'a mut Budget,
    slots_seen: BTreeSet<String>,
}

impl BodyCompiler<'_> {
    fn body(
        &mut self,
        start: usize,
        end: usize,
        locals: &BTreeMap<String, Shape>,
        mut fragment: Option<Category>,
        depth: usize,
    ) -> Result<Body, Diagnostic> {
        self.budget.depth(depth)?;
        self.budget.compile_allocation(0, end - start, 0)?;
        let mut processed = String::new();
        let mut controls = Vec::new();
        let mut categories = BTreeMap::new();
        let mut pos = start;
        while let Some(begin) = next_tag(self.source, pos, end) {
            self.budget.charge(begin - pos + 1)?;
            processed.push_str(&self.source[pos..begin]);
            let open = tag(self.source, begin, end, self.budget)?;
            if open.closing {
                return Err(failure("unexpected_control_close", begin, open.end));
            }
            let close = block(self.source, &open, end, self.budget)?;
            let (kind, category, contains) = self.control(&open, &close, locals, depth + 1)?;
            let index = controls.len();
            let marker = format!("<!--{}{index:x}", html::CONTROL_MARKER);
            let length = close.end - begin;
            let padding = length
                .checked_sub(marker.len() + 3)
                .ok_or_else(|| failure("invalid_control_syntax", begin, close.end))?;
            self.budget.charge(length)?;
            processed.push_str(&marker);
            processed.extend(std::iter::repeat_n(' ', padding));
            processed.push_str("-->");
            if category == Category::Document
                && fragment.is_none()
                && trivia(&self.source[start..begin])
                && trivia(&self.source[close.end..end])
            {
                fragment = Some(Category::Document);
            }
            controls.push(Control {
                kind,
                span: SourceSpan {
                    start: begin,
                    end: close.end,
                },
            });
            categories.insert(index, (category, contains));
            pos = close.end;
        }
        self.budget.charge(end - pos)?;
        processed.push_str(&self.source[pos..end]);
        let names = self
            .header
            .declarations
            .iter()
            .map(|d| d.name.clone())
            .collect();
        let body_document = fragment.is_none() && {
            self.budget.charge(processed.len())?;
            let lower = processed.to_ascii_lowercase();
            ![
                "<html",
                "<head",
                "<body",
                "<!doctype",
                "<title",
                "<meta",
                "<link",
                "<base",
            ]
            .iter()
            .any(|tag| lower.contains(tag))
        };
        if body_document {
            fragment = Some(Category::Flow);
        }
        let mut html = HtmlPlan::compile_composed(
            &processed,
            start,
            &names,
            self.budget,
            fragment,
            &categories,
        )?;
        if body_document {
            html.wrap_document();
        }
        let mut slots = BTreeMap::new();
        let place = |slots: &mut BTreeMap<String, Nesting>, name: &str, context: Nesting| {
            let entry = slots.entry(name.to_owned()).or_default();
            *entry = entry.union(context);
        };
        for (index, control) in controls.iter().enumerate() {
            self.budget.charge(1)?;
            let context = html.context(index);
            match &control.kind {
                ControlKind::Slot(name) => place(&mut slots, name, context),
                ControlKind::If { body, .. } | ControlKind::Each { body, .. } => {
                    for (name, inner) in &body.slots {
                        place(&mut slots, name, inner.union(context));
                    }
                }
                ControlKind::Component { module, fills, .. } => {
                    let module = &self.modules[module];
                    for (fill, body) in fills {
                        let around = module.slots[fill].context.union(context);
                        for (name, inner) in &body.slots {
                            place(&mut slots, name, inner.union(around));
                        }
                    }
                }
            }
        }
        Ok(Body {
            html,
            controls,
            span: SourceSpan { start, end },
            slots,
        })
    }

    fn control(
        &mut self,
        open: &Tag,
        close: &Tag,
        locals: &BTreeMap<String, Shape>,
        depth: usize,
    ) -> Result<(ControlKind, Category, Nesting), Diagnostic> {
        match open.name.as_str() {
            "component" => {
                open.attributes(&["name", "props"])?;
                let alias = open.name_value("name")?;
                let target = self
                    .header
                    .imports
                    .get(&alias)
                    .ok_or_else(|| failure("unknown_component", open.start, open.end))?
                    .clone();
                let module = &self.modules[&target];
                let props = open.expression("props", self.budget)?;
                let Kind::Object(items) = &props.kind else {
                    return Err(Diagnostic::new("props_not_object", Some(props.span)));
                };
                for (name, expr) in items {
                    let declaration = module
                        .template
                        .declarations
                        .iter()
                        .find(|d| d.name == *name)
                        .ok_or_else(|| Diagnostic::new("unknown_binding", Some(expr.span)))?;
                    if declaration.computed {
                        return Err(Diagnostic::new("computed_override", Some(expr.span)));
                    }
                    analyze::check_expression(
                        self.engine,
                        &self.header.declarations,
                        locals,
                        expr,
                        &declaration.ty,
                        self.budget,
                    )?;
                }
                for declaration in &module.template.declarations {
                    if !declaration.computed
                        && !declaration.optional
                        && declaration.init.is_none()
                        && !items.iter().any(|(name, _)| *name == declaration.name)
                    {
                        return Err(Diagnostic::new("missing_required", Some(props.span)));
                    }
                }
                let mut fills = BTreeMap::new();
                let mut pos = open.end;
                while whitespace(self.source, pos) < close.start {
                    let start = whitespace(self.source, pos);
                    if !self.source[start..].starts_with("<fox:fill") {
                        return Err(failure("content_outside_fill", start, close.start));
                    }
                    let fill = tag(self.source, start, close.start, self.budget)?;
                    if fill.name != "fill" || fill.closing {
                        return Err(failure("content_outside_fill", start, fill.end));
                    }
                    fill.attributes(&["name"])?;
                    let name = fill.name_value("name")?;
                    let slot = module
                        .slots
                        .get(&name)
                        .ok_or_else(|| failure("unknown_fill", start, fill.end))?;
                    if fills.contains_key(&name) {
                        return Err(failure("duplicate_fill", start, fill.end));
                    }
                    let fill_close = block(self.source, &fill, close.start, self.budget)?;
                    let body = self.body(
                        fill.end,
                        fill_close.start,
                        locals,
                        Some(slot.category),
                        depth,
                    )?;
                    if slot.context.conflicts(body.html.contains()) {
                        return Err(failure(
                            "nested_interactive_content",
                            fill.end,
                            fill_close.start,
                        ));
                    }
                    fills.insert(name, body);
                    pos = fill_close.end;
                }
                for (name, slot) in &module.slots {
                    if !slot.optional && !fills.contains_key(name) {
                        return Err(failure("missing_required_fill", open.start, open.end));
                    }
                }
                // Fills end up inside the component's output, so the component
                // contains whatever its own markup and its fills contain.
                let contains = fills
                    .values()
                    .fold(module.template.html.contains(), |all, fill| {
                        all.union(fill.html.contains())
                    });
                Ok((
                    ControlKind::Component {
                        module: target,
                        props,
                        fills,
                    },
                    module.category,
                    contains,
                ))
            }
            "slot" => {
                open.attributes(&["name"])?;
                let name = open.name_value("name")?;
                let slot = self
                    .header
                    .slots
                    .get(&name)
                    .ok_or_else(|| failure("unknown_slot", open.start, open.end))?;
                if !self.source[open.end..close.start].trim().is_empty() {
                    return Err(failure("slot_has_content", open.end, close.start));
                }
                if !self.slots_seen.insert(name.clone()) {
                    return Err(failure("multiple_slot_insertions", open.start, open.end));
                }
                // The fill is checked against this slot's context at use sites.
                Ok((ControlKind::Slot(name), slot.category, Nesting::default()))
            }
            "if" => {
                open.attributes(&["test"])?;
                let test = open.expression("test", self.budget)?;
                analyze::check_expression(
                    self.engine,
                    &self.header.declarations,
                    locals,
                    &test,
                    &Type::Boolean,
                    self.budget,
                )?;
                let body = self.body(open.end, close.start, locals, Some(Category::Flow), depth)?;
                let category = body.html.category();
                let contains = body.html.contains();
                Ok((ControlKind::If { test, body }, category, contains))
            }
            "each" => {
                open.attributes(&["items", "as"])?;
                let alias = open.name_value("as")?;
                if locals.contains_key(&alias) || alias == "locals" {
                    return Err(failure("shadowed_local", open.start, open.end));
                }
                let items = open.expression("items", self.budget)?;
                let element = analyze::array_element(
                    self.engine,
                    &self.header.declarations,
                    locals,
                    &items,
                    self.budget,
                )?;
                let mut nested_locals = BTreeMap::new();
                for (name, shape) in locals {
                    self.budget.charge(name.len() + 1)?;
                    nested_locals.insert(name.clone(), analyze::clone_shape(shape, self.budget)?);
                }
                nested_locals.insert(alias.clone(), element);
                let body = self.body(
                    open.end,
                    close.start,
                    &nested_locals,
                    Some(Category::Flow),
                    depth,
                )?;
                let category = body.html.category();
                let contains = body.html.contains();
                Ok((ControlKind::Each { items, alias, body }, category, contains))
            }
            _ => Err(failure("fill_outside_component", open.start, open.end)),
        }
    }
}

struct Scope<'a> {
    module: &'a str,
    inputs: &'a InputValues,
    locals: &'a BTreeMap<String, Value>,
    fills: &'a BTreeMap<String, Fill<'a>>,
    used_slots: &'a RefCell<BTreeSet<String>>,
}

struct Fill<'a> {
    body: &'a Body,
    scope: &'a Scope<'a>,
}

impl CompiledBundle {
    /// Render one complete document with explicit entry bindings.
    pub fn render(&self, data: &Value, bindings: &Value) -> Result<String, BundleDiagnostic> {
        self.render_with(data, bindings, RenderOptions::default())
    }

    /// Render using one shared budget and cancellation token for the entire tree.
    pub fn render_with(
        &self,
        data: &Value,
        bindings: &Value,
        options: RenderOptions,
    ) -> Result<String, BundleDiagnostic> {
        let root = &self.modules[&self.entry];
        self.render_inner(data, bindings, options)
            .map_err(|e| e.at(&self.entry, root.span))
    }

    fn render_inner(
        &self,
        data: &Value,
        bindings: &Value,
        options: RenderOptions,
    ) -> Result<String, BundleDiagnostic> {
        let limits = options.limits.unwrap_or_else(|| self.engine.limits.clone());
        limits.validate()?;
        if !limits.within(&self.engine.limits) {
            return Err(Diagnostic::new("increased_render_limit", None).into());
        }
        if self.source_bytes > limits.source_bytes {
            return Err(Diagnostic::limit("source_bytes", None).into());
        }
        if self.compiled_depth > limits.depth {
            return Err(Diagnostic::limit("depth", None).into());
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
        let mut output = String::new();
        self.render_module(
            &self.entry,
            bindings,
            &BTreeMap::new(),
            data,
            &mut budget,
            &mut output,
        )?;
        Ok(output)
    }

    fn render_module(
        &self,
        id: &str,
        bindings: &Value,
        fills: &BTreeMap<String, Fill<'_>>,
        data: &Value,
        budget: &mut Budget,
        output: &mut String,
    ) -> Result<(), BundleDiagnostic> {
        let module = &self.modules[id];
        let result = (|| {
            budget.depth(1)?;
            let inputs = module.template.resolve_inputs(data, bindings, budget)?;
            let scope = Scope {
                module: id,
                inputs: &inputs,
                locals: &BTreeMap::new(),
                fills,
                used_slots: &RefCell::new(BTreeSet::new()),
            };
            self.render_plan(
                &module.template.html,
                &module.controls,
                &scope,
                data,
                budget,
                output,
            )
        })();
        result.map_err(|e: BundleDiagnostic| e.at(id, module.span))
    }

    fn render_plan(
        &self,
        html: &HtmlPlan,
        controls: &[Control],
        scope: &Scope<'_>,
        data: &Value,
        budget: &mut Budget,
        output: &mut String,
    ) -> Result<(), BundleDiagnostic> {
        html.render_into(
            scope.inputs,
            budget,
            output,
            &mut |index, depth, budget, output| {
                let control = &controls[index];
                self.render_control(control, scope, data, depth, budget, output)
                    .map_err(|e| e.at(scope.module, control.span))
            },
        )
        .map_err(|e: BundleDiagnostic| e.at(scope.module, self.modules[scope.module].span))
    }

    fn render_body(
        &self,
        body: &Body,
        scope: &Scope<'_>,
        data: &Value,
        budget: &mut Budget,
        output: &mut String,
    ) -> Result<(), BundleDiagnostic> {
        self.render_plan(&body.html, &body.controls, scope, data, budget, output)
            .map_err(|e| e.at(scope.module, body.span))
    }

    fn render_control(
        &self,
        control: &Control,
        scope: &Scope<'_>,
        data: &Value,
        depth: usize,
        budget: &mut Budget,
        output: &mut String,
    ) -> Result<(), BundleDiagnostic> {
        budget.nested(depth + 1, |budget| match &control.kind {
            ControlKind::Component {
                module,
                props,
                fills,
            } => {
                let props = eval::evaluate_locals(
                    props,
                    &self.engine,
                    data,
                    scope.inputs,
                    scope.locals,
                    budget,
                )?
                .ok_or_else(|| Diagnostic::new("missing_result", Some(props.span)))?;
                let mut captures = BTreeMap::new();
                for (name, body) in fills {
                    budget.charge(name.len() + 1)?;
                    captures.insert(name.clone(), Fill { body, scope });
                }
                self.render_module(module, &props, &captures, data, budget, output)
            }
            ControlKind::Slot(name) => {
                budget.charge(name.len() + 1)?;
                if !scope.used_slots.borrow_mut().insert(name.clone()) {
                    return Err(
                        Diagnostic::new("multiple_slot_insertions", Some(control.span)).into(),
                    );
                }
                if let Some(fill) = scope.fills.get(name) {
                    self.render_body(fill.body, fill.scope, data, budget, output)?;
                }
                Ok(())
            }
            ControlKind::If { test, body } => {
                let value = eval::evaluate_locals(
                    test,
                    &self.engine,
                    data,
                    scope.inputs,
                    scope.locals,
                    budget,
                )?;
                if value == Some(Value::Bool(true)) {
                    self.render_body(body, scope, data, budget, output)?;
                }
                Ok(())
            }
            ControlKind::Each { items, alias, body } => {
                let value = eval::evaluate_locals(
                    items,
                    &self.engine,
                    data,
                    scope.inputs,
                    scope.locals,
                    budget,
                )?
                .ok_or_else(|| Diagnostic::new("expected_array", Some(items.span)))?;
                let values = value
                    .as_array()
                    .ok_or_else(|| Diagnostic::new("expected_array", Some(items.span)))?;
                for value in values {
                    budget.charge(1)?;
                    let mut locals = BTreeMap::new();
                    for (name, value) in scope.locals {
                        budget.charge(name.len() + 1)?;
                        locals.insert(name.clone(), eval::clone_value(value, budget)?);
                    }
                    budget.charge(alias.len())?;
                    locals.insert(alias.clone(), eval::clone_value(value, budget)?);
                    let child = Scope {
                        module: scope.module,
                        inputs: scope.inputs,
                        locals: &locals,
                        fills: scope.fills,
                        used_slots: scope.used_slots,
                    };
                    self.render_body(body, &child, data, budget, output)?;
                }
                Ok(())
            }
        })
    }

    /// Ids of the modules this bundle compiled: the entry and its imports.
    #[cfg_attr(not(feature = "site"), allow(dead_code))]
    pub(crate) fn module_ids(&self) -> impl Iterator<Item = &str> {
        self.modules.keys().map(String::as_str)
    }

    /// Export entry data/bindings plus explicit module and slot interfaces.
    pub fn contract(&self) -> Value {
        let mut contract = self.modules[&self.entry].template.contract();
        contract["language"] = json!(COMPOSITION_LANGUAGE);
        contract["entry"] = json!(self.entry);
        contract["modules"] = self.modules.iter().map(|(id, module)| {
            let slots: BTreeMap<_, _> = module.slots.iter().map(|(name, slot)| (
                name, json!({"category": category_name(slot.category), "optional": slot.optional})
            )).collect();
            (id.clone(), json!({
                "category": category_name(module.category), "slots": slots,
                "bindings": module.template.contract()["contentSchema"]["properties"]["bindings"],
            }))
        }).collect::<serde_json::Map<_, _>>().into();
        contract
    }
}

fn category_name(category: Category) -> &'static str {
    match category {
        Category::Document => "document",
        Category::Flow => "flow",
        Category::Phrasing => "phrasing",
    }
}
