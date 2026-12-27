//! Browser-context compilation. Author HTML is trusted, not sanitized.
//!
//! Documents and fragments both normalize to full HTML5 documents. An indexed
//! arena avoids recursively dropping adversarial DOMs; only owned instructions
//! survive compilation.

use super::{Budget, Diagnostic, SourceSpan};
use html5ever::{
    Attribute, QualName,
    buffer_queue::BufferQueue,
    tendril::StrTendril,
    tokenizer::{TagKind, Token, TokenSink, TokenSinkResult, Tokenizer},
    tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilder, TreeSink},
};
use serde_json::Value;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};
use url::Url;

const MARKER: &str = "fox-internal-slot-";
pub(super) const CONTROL_MARKER: &str = "fox-c:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Category {
    Document,
    Flow,
    Phrasing,
}

fn phrasing_element(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "abbr"
            | "area"
            | "audio"
            | "b"
            | "bdi"
            | "bdo"
            | "br"
            | "button"
            | "cite"
            | "code"
            | "data"
            | "datalist"
            | "del"
            | "dfn"
            | "em"
            | "embed"
            | "i"
            | "img"
            | "input"
            | "ins"
            | "kbd"
            | "label"
            | "map"
            | "mark"
            | "meter"
            | "noscript"
            | "output"
            | "picture"
            | "progress"
            | "q"
            | "ruby"
            | "rp"
            | "rt"
            | "s"
            | "samp"
            | "select"
            | "slot"
            | "small"
            | "span"
            | "strong"
            | "sub"
            | "sup"
            | "textarea"
            | "time"
            | "u"
            | "var"
            | "video"
            | "wbr"
    )
}

fn phrasing_parent(tag: &str) -> bool {
    phrasing_element(tag) && !transparent_element(tag)
        || matches!(
            tag,
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "summary"
        )
}

/// Elements whose content model is that of their parent.
fn transparent_element(tag: &str) -> bool {
    matches!(tag, "a" | "audio" | "del" | "ins" | "map" | "video")
}

/// Content model that applies to a child of `parent`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    /// Directly in a fragment root, possibly through transparent elements.
    Root,
    /// Phrasing content is required.
    Phrasing,
    /// Flow content is allowed.
    Flow,
}

fn content_context(
    nodes: &[Node],
    mut parent: Option<usize>,
    fragment: bool,
    budget: &mut Budget,
) -> Result<Context, Diagnostic> {
    while let Some(index) = parent {
        budget.charge(1)?;
        let Kind::Element(name, _) = &nodes[index].kind else {
            return Ok(Context::Flow);
        };
        let tag = name.local.as_ref();
        if fragment && nodes[index].parent == Some(0) && tag == "html" {
            return Ok(Context::Root);
        }
        if phrasing_parent(tag) {
            return Ok(Context::Phrasing);
        }
        if !transparent_element(tag) {
            return Ok(Context::Flow);
        }
        parent = nodes[index].parent;
    }
    Ok(Context::Flow)
}

fn forbidden_control_parent(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "head"
            | "table"
            | "caption"
            | "colgroup"
            | "col"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "select"
            | "optgroup"
            | "option"
            | "textarea"
            | "title"
            | "script"
            | "style"
            | "svg"
            | "math"
            | "template"
    )
}

fn flow_container(tag: &str) -> bool {
    phrasing_parent(tag)
        || matches!(
            tag,
            "body"
                | "a"
                | "address"
                | "article"
                | "aside"
                | "blockquote"
                | "dd"
                | "details"
                | "dialog"
                | "div"
                | "fieldset"
                | "figcaption"
                | "figure"
                | "footer"
                | "form"
                | "header"
                | "hgroup"
                | "li"
                | "main"
                | "nav"
                | "search"
                | "section"
                | "del"
                | "ins"
                | "audio"
                | "video"
                | "map"
                | "legend"
                | "dt"
        )
        || tag.contains('-')
}

fn flow_element(tag: &str) -> bool {
    phrasing_element(tag)
        || matches!(
            tag,
            "address"
                | "article"
                | "aside"
                | "blockquote"
                | "details"
                | "dialog"
                | "div"
                | "dl"
                | "fieldset"
                | "figure"
                | "footer"
                | "form"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "header"
                | "hgroup"
                | "hr"
                | "main"
                | "menu"
                | "nav"
                | "ol"
                | "p"
                | "pre"
                | "search"
                | "section"
                | "table"
                | "ul"
        )
        || tag.contains('-')
}

pub(super) struct HtmlPlan {
    instructions: Vec<Instruction>,
    depth: usize,
    category: Category,
    contains: Nesting,
    contexts: BTreeMap<usize, Nesting>,
}

/// Elements that the HTML parser restructures when nested in themselves:
/// interactive `a`/`button` inside `a`/`button`, and `form` inside `form`.
/// Composition must not create such nesting across component/slot boundaries,
/// because the browser's DOM would then differ from the checked tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Nesting {
    interactive: bool,
    form: bool,
}

impl Nesting {
    pub(super) fn union(self, other: Self) -> Self {
        Self {
            interactive: self.interactive || other.interactive,
            form: self.form || other.form,
        }
    }

    /// Whether `content` may not be placed in a context with these ancestors.
    pub(super) fn conflicts(self, content: Self) -> bool {
        self.interactive && content.interactive || self.form && content.form
    }

    fn of(tag: &str) -> Self {
        Self {
            interactive: matches!(tag, "a" | "button"),
            form: tag == "form",
        }
    }
}

enum Instruction {
    Control {
        index: usize,
        depth: usize,
    },
    Literal(String),
    Text(Vec<Part>),
    Attribute {
        parts: Vec<Part>,
        url: Option<UrlKind>,
    },
}

enum Part {
    Literal(String),
    Slot { name: String, span: SourceSpan },
}

#[derive(Clone, Copy)]
enum UrlKind {
    /// Navigation link (`a`/`area`): relative, http(s), mailto or tel.
    Href,
    /// Embedded media or a metadata link: relative or http(s).
    Src,
    /// Resource that changes how the page itself renders (stylesheets, icons,
    /// preloads): only a relative, same-origin reference.
    SameOrigin,
}

struct Slot {
    marker: String,
    name: String,
    span: SourceSpan,
}

impl HtmlPlan {
    pub(super) fn compile(
        source: &str,
        offset: usize,
        names: &BTreeSet<String>,
        budget: &mut Budget,
    ) -> Result<Self, Diagnostic> {
        Self::compile_inner(source, offset, names, budget, None, &BTreeMap::new(), false)
    }

    pub(super) fn compile_composed(
        source: &str,
        offset: usize,
        names: &BTreeSet<String>,
        budget: &mut Budget,
        fragment: Option<Category>,
        controls: &BTreeMap<usize, (Category, Nesting)>,
    ) -> Result<Self, Diagnostic> {
        Self::compile_inner(source, offset, names, budget, fragment, controls, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_inner(
        source: &str,
        offset: usize,
        names: &BTreeSet<String>,
        budget: &mut Budget,
        fragment: Option<Category>,
        controls: &BTreeMap<usize, (Category, Nesting)>,
        composed: bool,
    ) -> Result<Self, Diagnostic> {
        let span = SourceSpan {
            start: offset,
            end: offset.saturating_add(source.len()),
        };
        if source.len() > budget.limits.source_bytes {
            return Err(Diagnostic::limit("source_bytes", Some(span)));
        }
        budget.charge(source.len())?;
        if source.contains("{{") || source.contains("}}") {
            return Err(Diagnostic::new(
                "unsupported_legacy_interpolation",
                Some(span),
            ));
        }
        if source.contains("Exec::") {
            return Err(Diagnostic::new("unsupported_legacy_directive", Some(span)));
        }
        // One lowercased copy serves the marker check and, in the parse,
        // finding where a rejected tag starts.
        let lower = source.to_ascii_lowercase();
        if lower.contains(MARKER) {
            return Err(Diagnostic::new("reserved_html_marker", Some(span)));
        }
        reject_encoded_markers(source, budget).map_err(|error| error.at(span))?;
        let (expanded, slots) = expand(source, offset, names, budget)?;
        let state = RefCell::new(ParseState {
            budget,
            error: None,
            allocated: std::mem::size_of::<Node>(),
            line: None,
            whole: span,
            source,
            lines_match: line_count(source) == line_count(&expanded),
            lower,
            offset,
            cursor: 0,
            tag_at: None,
            lost: false,
        });
        let sink = Arena {
            nodes: RefCell::new(vec![Node {
                parent: None,
                children: Vec::new(),
                kind: Kind::Document,
            }]),
            state: &state,
        };
        let builder = if fragment.is_some() {
            let context = sink.create_element(
                QualName::new(None, html5ever::ns!(html), html5ever::local_name!("div")),
                Vec::new(),
                ElementFlags::default(),
            );
            TreeBuilder::new_for_fragment(sink, context, None, Default::default())
        } else {
            TreeBuilder::new(sink, Default::default())
        };
        let tokenizer = Tokenizer::new(
            Guard {
                inner: builder,
                state: &state,
                fragment: fragment.is_some(),
                composed,
            },
            Default::default(),
        );
        let queue = BufferQueue::default();
        // Feed bounded pieces so cancellation and sink errors stop tokenization
        // without processing the remainder of an already rejected document.
        let mut start = 0;
        while start < expanded.len() {
            state.borrow_mut().check()?;
            let mut end = (start + 256).min(expanded.len());
            while !expanded.is_char_boundary(end) {
                end -= 1;
            }
            queue.push_back(StrTendril::from_slice(&expanded[start..end]));
            // Script and encoding hints (`<meta charset>`) only pause the
            // tokenizer; templates are always UTF-8, so keep feeding.
            while !matches!(tokenizer.feed(&queue), html5ever::TokenizerResult::Done) {}
            state.borrow_mut().check()?;
            start = end;
        }
        tokenizer.end();
        state.borrow_mut().check()?;
        let nodes = tokenizer.sink.inner.sink.nodes.borrow();
        let mut instructions = Vec::new();
        let mut seen = vec![0usize; slots.len()];
        let mut controls_seen = BTreeSet::new();
        let mut plan_depth = 0;
        let mut category = Category::Phrasing;
        let mut contains = Nesting::default();
        let mut contexts = BTreeMap::new();
        let mut traversal = vec![(0, 0, false)];
        while let Some((index, depth, closing)) = traversal.pop() {
            let mut state = state.borrow_mut();
            state.budget.depth(depth)?;
            plan_depth = plan_depth.max(depth);
            let node = &nodes[index];
            let synthetic = fragment.is_some()
                && node.parent == Some(0)
                && matches!(&node.kind, Kind::Element(name, _) if &*name.local == "html");
            if closing {
                if let Kind::Element(name, _) = &node.kind
                    && !synthetic
                {
                    instructions.push(Instruction::Literal(format!("</{}>", name.local)));
                }
                continue;
            }
            match &node.kind {
                Kind::Document => {}
                Kind::Doctype => {
                    instructions.push(Instruction::Literal("<!DOCTYPE html>".into()));
                }
                Kind::Comment(text) => {
                    state.budget.charge(text.len())?;
                    if composed && text.starts_with(CONTROL_MARKER) {
                        let control =
                            usize::from_str_radix(text[CONTROL_MARKER.len()..].trim_end(), 16)
                                .ok()
                                .filter(|index| controls.contains_key(index))
                                .ok_or_else(|| {
                                    Diagnostic::new("invalid_control_marker", Some(span))
                                })?;
                        if !controls_seen.insert(control) {
                            return Err(Diagnostic::new("invalid_control_context", Some(span)));
                        }
                        let (child_category, child_contains) = controls[&control];
                        let mut ancestors = Nesting::default();
                        if node
                            .parent
                            .is_none_or(|parent| !matches!(nodes[parent].kind, Kind::Element(_, _)))
                        {
                            return Err(Diagnostic::new("invalid_control_context", Some(span)));
                        }
                        let mut ancestor = node.parent;
                        let mut phrasing_context = fragment == Some(Category::Phrasing);
                        while let Some(index) = ancestor {
                            state.budget.charge(1)?;
                            if let Kind::Element(name, _) = &nodes[index].kind {
                                let tag = name.local.as_ref();
                                ancestors = ancestors.union(Nesting::of(tag));
                                let root = nodes[index].parent == Some(0) && fragment.is_some();
                                if Some(index) == node.parent && !root && !flow_container(tag) {
                                    return Err(Diagnostic::new(
                                        "invalid_control_context",
                                        Some(span),
                                    ));
                                }
                                if !root && !(tag == "html" && Some(index) != node.parent) {
                                    if forbidden_control_parent(tag)
                                        || name.ns != html5ever::ns!(html)
                                    {
                                        return Err(Diagnostic::new(
                                            "invalid_control_context",
                                            Some(span),
                                        ));
                                    }
                                    phrasing_context |= phrasing_parent(tag);
                                }
                            }
                            ancestor = nodes[index].parent;
                        }
                        if child_category == Category::Document {
                            if fragment != Some(Category::Document)
                                || node
                                    .parent
                                    .is_none_or(|parent| nodes[parent].parent != Some(0))
                            {
                                return Err(Diagnostic::new(
                                    "document_component_context",
                                    Some(span),
                                ));
                            }
                        } else if phrasing_context && child_category != Category::Phrasing {
                            return Err(Diagnostic::new("fragment_category_mismatch", Some(span)));
                        }
                        if child_category != Category::Phrasing {
                            category = Category::Flow;
                        }
                        if ancestors.conflicts(child_contains) {
                            return Err(Diagnostic::new("nested_interactive_content", Some(span)));
                        }
                        contexts.insert(control, ancestors);
                        contains = contains.union(child_contains);
                        instructions.push(Instruction::Control {
                            index: control,
                            depth,
                        });
                    } else {
                        instructions.push(Instruction::Literal(format!("<!--{text}-->")));
                    }
                }
                Kind::Text(text) => {
                    instructions.push(Instruction::Text(parts(
                        text,
                        &slots,
                        &mut seen,
                        state.budget,
                    )?));
                }
                Kind::Element(name, attrs) => {
                    if synthetic {
                        for child in node.children.iter().rev() {
                            traversal.push((*child, depth + 1, false));
                        }
                        continue;
                    }
                    // Transparent elements (a, del, ins, map, audio, video) take
                    // the content model of their parent, so the context is that
                    // of the nearest non-transparent ancestor.
                    let tag = name.local.as_ref();
                    // Browsers disagree on other content inside `<select>`
                    // (customizable select keeps it, older parsers drop it),
                    // so the rendered tree would differ by browser.
                    if let Some(Kind::Element(parent, _)) = node.parent.map(|p| &nodes[p].kind)
                        && !select_child_allowed(parent.local.as_ref(), tag)
                    {
                        return Err(Diagnostic::new("unsupported_html_element", Some(span)));
                    }
                    contains = contains.union(Nesting::of(tag));
                    let context =
                        content_context(&nodes, node.parent, fragment.is_some(), state.budget)?;
                    let phrasing_required = match context {
                        Context::Root => fragment == Some(Category::Phrasing),
                        Context::Phrasing => fragment.is_some(),
                        Context::Flow => false,
                    };
                    if phrasing_required && !phrasing_element(tag) {
                        return Err(Diagnostic::new("fragment_category_mismatch", Some(span)));
                    }
                    if context == Context::Root && !phrasing_element(tag) {
                        category = Category::Flow;
                        if !flow_element(tag) {
                            return Err(Diagnostic::new("fragment_category_mismatch", Some(span)));
                        }
                    }
                    instructions.push(Instruction::Literal(format!("<{}", name.local)));
                    for attr in attrs {
                        let attr_name = attr.name.local.as_ref();
                        let dynamic = attr.value.contains(MARKER);
                        if dynamic
                            && (!attr.name.ns.is_empty()
                                || !dynamic_attribute_context(
                                    name.local.as_ref(),
                                    attrs,
                                    attr_name,
                                    composed,
                                ))
                        {
                            return Err(Diagnostic::new(
                                "unsupported_interpolation_context",
                                Some(span),
                            ));
                        }
                        instructions.push(Instruction::Literal(format!(" {attr_name}=\"")));
                        instructions.push(Instruction::Attribute {
                            parts: parts(&attr.value, &slots, &mut seen, state.budget)?,
                            url: if dynamic {
                                url_kind(name.local.as_ref(), attrs, attr_name)
                            } else {
                                None
                            },
                        });
                        instructions.push(Instruction::Literal("\"".into()));
                    }
                    instructions.push(Instruction::Literal(">".into()));
                    if matches!(name.local.as_ref(), "pre" | "textarea" | "listing") {
                        // The HTML parser strips one initial newline in these
                        // elements. Supply that newline rather than losing data.
                        instructions.push(Instruction::Literal("\n".into()));
                    }
                    if !void_element(name.local.as_ref()) {
                        traversal.push((index, depth, true));
                    }
                }
            }
            for child in node.children.iter().rev() {
                traversal.push((*child, depth + 1, false));
            }
        }
        if controls_seen.len() != controls.len() {
            return Err(Diagnostic::new("invalid_control_context", Some(span)));
        }
        if let Some((index, _)) = seen.iter().enumerate().find(|(_, count)| **count != 1) {
            return Err(Diagnostic::new(
                "unsupported_interpolation_context",
                Some(slots[index].span),
            ));
        }
        Ok(Self {
            instructions,
            depth: plan_depth,
            category,
            contains,
            contexts,
        })
    }

    pub(super) fn category(&self) -> Category {
        self.category
    }

    /// `a`/`button`/`form` anywhere in this plan, including nested controls.
    pub(super) fn contains(&self) -> Nesting {
        self.contains
    }

    /// Interactive/form ancestors of a control marker within this plan.
    pub(super) fn context(&self, control: usize) -> Nesting {
        self.contexts.get(&control).copied().unwrap_or_default()
    }

    pub(super) fn wrap_document(&mut self) {
        self.instructions
            .insert(0, Instruction::Literal("<html><head></head><body>".into()));
        self.instructions
            .push(Instruction::Literal("</body></html>".into()));
        self.depth += 2;
        self.category = Category::Document;
    }

    pub(super) fn render(
        &self,
        values: &BTreeMap<String, Option<Value>>,
        budget: &mut Budget,
    ) -> Result<String, Diagnostic> {
        let mut out = String::new();
        self.render_into(values, budget, &mut out, &mut |_, _, _, _| {
            Err(Diagnostic::new("invalid_control_context", None))
        })?;
        Ok(out)
    }

    pub(super) fn render_into<E: From<Diagnostic>>(
        &self,
        values: &BTreeMap<String, Option<Value>>,
        budget: &mut Budget,
        out: &mut String,
        control: &mut impl FnMut(usize, usize, &mut Budget, &mut String) -> Result<(), E>,
    ) -> Result<(), E> {
        budget.depth(self.depth)?;
        for instruction in &self.instructions {
            budget.charge(1)?;
            match instruction {
                Instruction::Control { index, depth } => control(*index, *depth, budget, out)?,
                Instruction::Literal(text) => budget.write(out, text)?,
                Instruction::Text(parts) => {
                    render_parts(parts, values, budget, out, false)?;
                }
                Instruction::Attribute { parts, url } => {
                    if let Some(kind) = url {
                        let mut value = String::new();
                        for part in parts {
                            let text = part_value(part, values, budget)?;
                            grow(budget, value.len(), text.len())?;
                            value.push_str(&text);
                        }
                        let span = parts.iter().find_map(|part| match part {
                            Part::Slot { span, .. } => Some(*span),
                            _ => None,
                        });
                        validate_url(&value, *kind, budget).map_err(|error| match span {
                            Some(span) => error.at(span),
                            None => error,
                        })?;
                        escape(&value, true, budget, out)?;
                    } else {
                        render_parts(parts, values, budget, out, true)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn expand(
    source: &str,
    offset: usize,
    names: &BTreeSet<String>,
    budget: &mut Budget,
) -> Result<(String, Vec<Slot>), Diagnostic> {
    let mut expanded = String::new();
    let mut slots = Vec::new();
    let mut index = 0;
    while index < source.len() {
        budget.charge(1)?;
        let begin = index;
        if source.as_bytes()[index] != b'$' {
            index += source[index..]
                .chars()
                .next()
                .expect("nonempty source")
                .len_utf8();
            budget.compile_allocation(expanded.len(), index - begin, 0)?;
            expanded.push_str(&source[begin..index]);
            continue;
        }
        index += 1;
        if source.as_bytes().get(index) == Some(&b'$') {
            index += 1;
            budget.compile_allocation(expanded.len(), 1, 0)?;
            expanded.push('$');
            continue;
        }
        let name_start = index;
        if source
            .as_bytes()
            .get(index)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        {
            index += 1;
            while source
                .as_bytes()
                .get(index)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            {
                index += 1;
            }
        }
        if index == name_start {
            budget.compile_allocation(expanded.len(), 1, 0)?;
            expanded.push('$');
            continue;
        }
        let name = &source[name_start..index];
        let span = SourceSpan {
            start: offset.saturating_add(begin),
            end: offset.saturating_add(index),
        };
        if !names.contains(name) {
            return Err(Diagnostic::new("unknown_interpolation", Some(span)));
        }
        let marker = format!("{MARKER}{}-end", slots.len());
        compile_grow(budget, expanded.len(), marker.len())?;
        expanded.push_str(&marker);
        slots.push(Slot {
            marker,
            name: name.into(),
            span,
        });
    }
    Ok((expanded, slots))
}

fn parts(
    text: &str,
    slots: &[Slot],
    seen: &mut [usize],
    budget: &mut Budget,
) -> Result<Vec<Part>, Diagnostic> {
    budget.compile_allocation(0, text.len(), text.len())?;
    let mut result = Vec::new();
    let mut remainder = text;
    while let Some(start) = remainder.find(MARKER) {
        budget.charge(start + MARKER.len())?;
        if start > 0 {
            result.push(Part::Literal(remainder[..start].into()));
        }
        let after = &remainder[start + MARKER.len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let slot_index = after[..digits].parse::<usize>().ok();
        let slot = slot_index
            .and_then(|index| slots.get(index).map(|slot| (index, slot)))
            .filter(|(_, slot)| remainder[start..].starts_with(&slot.marker))
            .ok_or_else(|| Diagnostic::new("reserved_html_marker", None))?;
        seen[slot.0] += 1;
        result.push(Part::Slot {
            name: slot.1.name.clone(),
            span: slot.1.span,
        });
        remainder = &remainder[start + slot.1.marker.len()..];
    }
    if !remainder.is_empty() {
        result.push(Part::Literal(remainder.into()));
    }
    Ok(result)
}

/// Compile-time copy of source text, bounded by the compile ceiling.
fn compile_grow(budget: &mut Budget, current: usize, additional: usize) -> Result<(), Diagnostic> {
    budget.compile_allocation(current, additional, additional)
}

/// Render-time growth of a value assembled from data, bounded by `input_bytes`.
fn grow(budget: &mut Budget, current: usize, additional: usize) -> Result<(), Diagnostic> {
    if additional > budget.limits.input_bytes.saturating_sub(current) {
        return Err(Diagnostic::limit("input_bytes", None));
    }
    budget.allocation(additional)
}

// Entity references must not forge a surviving slot to replace one discarded
// by browser error recovery. Use the HTML tokenizer for entity decoding too.
fn reject_encoded_markers(source: &str, budget: &mut Budget) -> Result<(), Diagnostic> {
    if !source.contains('&') {
        return Ok(());
    }
    struct CollisionGuard<'a> {
        state: RefCell<(&'a mut Budget, String, Option<Diagnostic>)>,
    }
    impl TokenSink for CollisionGuard<'_> {
        type Handle = ();

        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            let mut state = self.state.borrow_mut();
            let (budget, tail, error) = &mut *state;
            if error.is_some() {
                return TokenSinkResult::Continue;
            }
            if let Err(failure) = budget.charge(1) {
                *error = Some(failure);
                return TokenSinkResult::Continue;
            }
            fn check(text: &str, budget: &mut Budget) -> Result<(), Diagnostic> {
                budget.charge(text.len())?;
                if text.to_ascii_lowercase().contains(MARKER) {
                    return Err(Diagnostic::new("reserved_html_marker", None));
                }
                Ok(())
            }
            let result = match token {
                Token::CharacterTokens(text) => {
                    // Character references can split adjacent text tokens.
                    if let Err(failure) = compile_grow(budget, tail.len(), text.len()) {
                        *error = Some(failure);
                        return TokenSinkResult::Continue;
                    }
                    tail.push_str(&text);
                    let result = check(tail, budget);
                    let mut start = tail.len().saturating_sub(MARKER.len() - 1);
                    while !tail.is_char_boundary(start) {
                        start += 1;
                    }
                    tail.drain(..start);
                    result
                }
                Token::TagToken(tag) => {
                    tail.clear();
                    tag.attrs
                        .iter()
                        .try_for_each(|attr| check(&attr.value, budget))
                }
                Token::ParseError(_) => Ok(()),
                _ => {
                    tail.clear();
                    Ok(())
                }
            };
            if let Err(failure) = result {
                *error = Some(failure);
            }
            TokenSinkResult::Continue
        }
    }
    let tokenizer = Tokenizer::new(
        CollisionGuard {
            state: RefCell::new((budget, String::new(), None)),
        },
        Default::default(),
    );
    let queue = BufferQueue::default();
    queue.push_back(StrTendril::from_slice(source));
    while !matches!(tokenizer.feed(&queue), html5ever::TokenizerResult::Done) {}
    tokenizer.end();
    match tokenizer.sink.state.into_inner().2 {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn part_value(
    part: &Part,
    values: &BTreeMap<String, Option<Value>>,
    budget: &mut Budget,
) -> Result<String, Diagnostic> {
    let (value, span) = match part {
        Part::Literal(text) => {
            budget.allocation(text.len())?;
            return Ok(text.clone());
        }
        Part::Slot { name, span } => (values.get(name).and_then(Option::as_ref), *span),
    };
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => {
            budget
                .allocation(text.len())
                .map_err(|error| error.at(span))?;
            return Ok(text.clone());
        }
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(number)) => {
            let number = number
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| Diagnostic::new("invalid_number", Some(span)))?;
            if number == 0.0 {
                "0".into()
            } else {
                let mut text = serde_json::to_string(&number)
                    .map_err(|_| Diagnostic::new("invalid_number", Some(span)))?;
                if let Some(index) = text.find(".0")
                    && (index + 2 == text.len() || text.as_bytes().get(index + 2) == Some(&b'e'))
                {
                    text.replace_range(index..index + 2, "");
                }
                text
            }
        }
        Some(Value::Array(_) | Value::Object(_)) => {
            return Err(Diagnostic::new("non_scalar_interpolation", Some(span)));
        }
    };
    budget
        .allocation(text.len())
        .map_err(|error| error.at(span))?;
    Ok(text)
}

fn render_parts(
    parts: &[Part],
    values: &BTreeMap<String, Option<Value>>,
    budget: &mut Budget,
    out: &mut String,
    attribute: bool,
) -> Result<(), Diagnostic> {
    for part in parts {
        budget.charge(1)?;
        let text = part_value(part, values, budget)?;
        escape(&text, attribute, budget, out).map_err(|error| match part {
            Part::Slot { span, .. } => error.at(*span),
            _ => error,
        })?;
    }
    Ok(())
}

fn escape(
    text: &str,
    attribute: bool,
    budget: &mut Budget,
    out: &mut String,
) -> Result<(), Diagnostic> {
    budget.charge(text.len())?;
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let replacement = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if attribute => "&quot;",
            '\'' if attribute => "&#39;",
            // Browsers replace NUL in HTML source; do not emit one dynamically.
            '\0' => "\u{fffd}",
            _ => continue,
        };
        budget.write(out, &text[start..index])?;
        budget.write(out, replacement)?;
        start = index + ch.len_utf8();
    }
    budget.write(out, &text[start..])
}

fn validate_url(value: &str, kind: UrlKind, budget: &mut Budget) -> Result<(), Diagnostic> {
    budget.charge(value.len())?;
    if value.chars().any(char::is_control) {
        return Err(Diagnostic::new("invalid_dynamic_url", None));
    }
    let base = Url::parse("https://fox.invalid/").expect("fixed URL");
    let parsed = Url::options()
        .base_url(Some(&base))
        .parse(value)
        .map_err(|_| Diagnostic::new("invalid_dynamic_url", None))?;
    if !matches!(parsed.scheme(), "http" | "https")
        && !(matches!(kind, UrlKind::Href) && matches!(parsed.scheme(), "mailto" | "tel"))
    {
        return Err(Diagnostic::new("invalid_dynamic_url", None));
    }
    // A relative reference resolves against the placeholder base; anything
    // naming its own scheme or host (including `//host`) is cross-origin.
    if matches!(kind, UrlKind::SameOrigin) && parsed.host_str() != base.host_str() {
        return Err(Diagnostic::new("invalid_dynamic_url", None));
    }
    Ok(())
}

fn dynamic_attribute(name: &str) -> bool {
    matches!(
        name,
        "id" | "class"
            | "title"
            | "alt"
            | "role"
            | "placeholder"
            | "value"
            | "aria-label"
            | "aria-description"
            | "href"
            | "src"
    )
}

/// Which dynamic URL policy applies to `name` on `tag`, or `None` when a
/// dynamic URL is not allowed there at all. `<base>`, `<embed>`, `<object>`,
/// `<script>`, `<form>` and other URL-bearing elements never take dynamic URLs.
fn url_kind(tag: &str, attrs: &[Attribute], name: &str) -> Option<UrlKind> {
    match (tag, name) {
        ("a" | "area", "href") => Some(UrlKind::Href),
        ("img" | "source" | "audio" | "video" | "track", "src") => Some(UrlKind::Src),
        ("link", "href") => link_url_kind(attrs),
        _ => None,
    }
}

/// `<link>` takes a dynamic href only with a static, reviewed `rel`.
fn link_url_kind(attrs: &[Attribute]) -> Option<UrlKind> {
    let rel = attrs
        .iter()
        .find(|attr| attr.name.ns.is_empty() && &*attr.name.local == "rel")?;
    if rel.value.contains(MARKER) {
        return None;
    }
    let mut kind = None;
    for token in rel.value.split_ascii_whitespace() {
        let token = token.to_ascii_lowercase();
        kind = match token.as_str() {
            "alternate" | "canonical" | "prev" | "next" | "author" | "license" => {
                kind.or(Some(UrlKind::Src))
            }
            "stylesheet" | "icon" | "apple-touch-icon" | "preload" | "modulepreload"
            | "manifest" => Some(UrlKind::SameOrigin),
            _ => return None,
        };
    }
    kind
}

fn dynamic_attribute_context(tag: &str, attrs: &[Attribute], name: &str, composed: bool) -> bool {
    (matches!(name, "href" | "src") && url_kind(tag, attrs, name).is_some())
        || (!matches!(name, "href" | "src") && dynamic_attribute(name))
        || composed
            && match (tag, name) {
                ("html" | "a", "lang") | ("a" | "link", "hreflang") => true,
                ("meta", "content") => {
                    attrs.iter().any(|attr| {
                        attr.name.ns.is_empty()
                            && &*attr.name.local == "name"
                            && attr.value.eq_ignore_ascii_case("description")
                    }) && !attrs
                        .iter()
                        .any(|attr| matches!(attr.name.local.as_ref(), "http-equiv" | "charset"))
                }
                _ => false,
            }
}

fn void_element(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Elements every supported browser keeps in a `<select>`: options, groups
/// and separators. Anything else is parsed differently by customizable-select
/// browsers and older ones, so templates may not rely on it.
fn select_child_allowed(parent: &str, child: &str) -> bool {
    match parent {
        "select" => matches!(child, "option" | "optgroup" | "hr"),
        "optgroup" => child == "option",
        "option" => false,
        _ => true,
    }
}

fn banned_element(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "style"
            | "svg"
            | "math"
            | "noscript"
            | "iframe"
            | "xmp"
            | "noembed"
            | "noframes"
            | "plaintext"
            | "template"
    )
}

struct ParseState<'a> {
    budget: &'a mut Budget,
    error: Option<Diagnostic>,
    allocated: usize,
    /// Tokenizer line (0-based) of the current token: a failure is
    /// attributed to it (see [`ParseState::span`]), else to the whole body.
    line: Option<usize>,
    whole: SourceSpan,
    /// The HTML source; a line's span is computed from it only when a
    /// failure is reported, so a parse allocates nothing per line.
    source: &'a str,
    /// Whether the tokenized text has the same lines as the source, so
    /// tokenizer line numbers are source lines.
    lines_match: bool,
    /// ASCII-lowercased HTML source and its absolute offset, to find where
    /// the current tag starts when a failure is reported.
    lower: String,
    offset: usize,
    /// Position in `lower` just past the last tag or comment matched; tokens
    /// arrive in source order, so each search starts here and never looks
    /// inside an earlier tag's attributes or an earlier comment.
    cursor: usize,
    /// Where the current tag token starts in `lower`, if it is a tag.
    tag_at: Option<usize>,
    /// Set once a token could not be found in the source (html5ever
    /// rewrote it, such as a NUL in a tag name): later tokens are not looked
    /// up and fall back to line spans, so the whole parse scans the source
    /// at most once instead of once per token.
    lost: bool,
}

/// Markup tokens other than tags that the cursor follows.
#[derive(Clone, Copy, PartialEq)]
enum Markup {
    Comment,
    Doctype,
}

/// Index just past the first construct at or after `from` in lowercased
/// HTML that the tokenizer emits as `kind`, skipping text `<` that starts
/// nothing. Comments are `<!--` to `-->` (or `--!>`), the abrupt `<!-->` and
/// `<!--->`, and bogus comments (`<?`, `<!` that is not a doctype, and `</`
/// followed by neither a letter nor `>`) to the next `>`. A doctype is
/// `<!doctype` to the next `>`. `None` when no such construct follows.
fn markup_end(text: &str, from: usize, kind: Markup) -> Option<usize> {
    let bytes = text.as_bytes();
    let to_close = |at: usize| text[at..].find('>').map_or(text.len(), |i| at + i + 1);
    let mut at = from;
    while let Some(found) = text.get(at..)?.find('<') {
        let start = at + found;
        let rest = &text[start..];
        let next = bytes.get(start + 1).copied();
        let end = if rest.starts_with("<!doctype") {
            (kind == Markup::Doctype).then(|| to_close(start))
        } else if kind == Markup::Doctype {
            None
        } else if let Some(body) = rest.strip_prefix("<!--") {
            Some(if body.starts_with('>') {
                start + 5
            } else if body.starts_with("->") {
                start + 6
            } else {
                let body_start = start + 4;
                let close = [("-->", 3), ("--!>", 4)]
                    .into_iter()
                    .filter_map(|(end, len)| text[body_start..].find(end).map(|i| i + len))
                    .min();
                close.map_or(text.len(), |close| body_start + close)
            })
        } else if matches!(next, Some(b'!' | b'?'))
            || (next == Some(b'/')
                && bytes
                    .get(start + 2)
                    .is_some_and(|b| !b.is_ascii_alphabetic() && *b != b'>'))
        {
            Some(to_close(start))
        } else {
            None
        };
        if let Some(end) = end {
            return Some(end);
        }
        at = start + 1;
    }
    None
}

/// Index just past the `>` that closes the tag whose name ends at `from`,
/// skipping quoted attribute values.
fn tag_end(text: &[u8], from: usize) -> usize {
    let (mut quote, mut after_equals) = (None, false);
    for (index, byte) in text.iter().enumerate().skip(from) {
        match quote {
            Some(open) if *byte == open => quote = None,
            Some(_) => {}
            None if *byte == b'>' => return index + 1,
            None if after_equals && matches!(byte, b'"' | b'\'') => {
                quote = Some(*byte);
                after_equals = false;
            }
            None if *byte == b'=' => after_equals = true,
            None if !byte.is_ascii_whitespace() => after_equals = false,
            None => {}
        }
    }
    text.len()
}

/// Whether a line ends at `index`: LF, CRLF (at its LF) or a lone CR, as in
/// the HTML tokenizer's newline normalization.
fn line_break(bytes: &[u8], index: usize) -> bool {
    match bytes[index] {
        b'\n' => true,
        b'\r' => bytes.get(index + 1) != Some(&b'\n'),
        _ => false,
    }
}

/// Number of lines in `text`, without allocating.
fn line_count(text: &str) -> usize {
    let bytes = text.as_bytes();
    1 + (0..bytes.len()).filter(|i| line_break(bytes, *i)).count()
}

/// Absolute span of line `index` (0-based) of `source`, without its line
/// break, or `None` past the last line. Scans the source once, so it is
/// only called when a failure is reported.
fn line_span(source: &str, offset: usize, index: usize) -> Option<SourceSpan> {
    let bytes = source.as_bytes();
    let mut start = 0;
    let mut seen = 0;
    for at in 0..bytes.len() {
        if line_break(bytes, at) {
            if seen == index {
                break;
            }
            seen += 1;
            start = at + 1;
        }
    }
    if seen != index {
        return None;
    }
    let line = source[start..].split(['\r', '\n']).next().unwrap_or("");
    Some(SourceSpan {
        start: offset + start,
        end: offset + start + line.len(),
    })
}

impl ParseState<'_> {
    /// Attribute later failures to tokenizer line `line` (1-based), where
    /// the current token ends.
    fn focus(&mut self, line: u64) {
        self.line = usize::try_from(line).ok().and_then(|l| l.checked_sub(1));
    }

    /// Span attributed to a failure now: the current token's source line
    /// when known, otherwise the whole HTML body.
    fn span(&self) -> SourceSpan {
        self.line
            .filter(|_| self.lines_match)
            .and_then(|index| line_span(self.source, self.offset, index))
            .unwrap_or(self.whole)
    }

    /// Follow `token` in the source: html5ever reports only the line where a
    /// token ends, so find where a tag starts by searching forward from the
    /// end of the previous tag or comment. The cursor only moves forward, so
    /// the whole parse searches the source once; after a token is not
    /// found, later ones are not looked up.
    fn advance(&mut self, token: &Token) {
        self.tag_at = None;
        if self.lost {
            return;
        }
        let Some(rest) = self.lower.get(self.cursor..) else {
            return;
        };
        match token {
            Token::TagToken(tag) => {
                let closing = if tag.kind == TagKind::EndTag { "/" } else { "" };
                let needle = format!("<{closing}{}", &*tag.name);
                let mut from = 0;
                while let Some(found) = rest[from..].find(&needle) {
                    let at = self.cursor + from + found;
                    let next = self.lower.as_bytes().get(at + needle.len());
                    if next.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/')) {
                        self.tag_at = Some(at);
                        self.cursor = tag_end(self.lower.as_bytes(), at + needle.len());
                        return;
                    }
                    from += found + needle.len();
                }
                self.lost = true;
            }
            Token::CommentToken(_) => match markup_end(&self.lower, self.cursor, Markup::Comment) {
                Some(end) => self.cursor = end,
                None => self.lost = true,
            },
            Token::DoctypeToken(_) => match markup_end(&self.lower, self.cursor, Markup::Doctype) {
                Some(end) => self.cursor = end,
                None => self.lost = true,
            },
            _ => {}
        }
    }

    /// From where the current tag starts to the end of that line.
    fn tag_start(&self) -> Option<SourceSpan> {
        let at = self.tag_at?;
        let line = self.lower[at..]
            .find(['\n', '\r'])
            .unwrap_or(self.lower.len() - at);
        Some(SourceSpan {
            start: self.offset + at,
            end: self.offset + at + line,
        })
    }

    fn charge(&mut self, units: usize) -> bool {
        if self.error.is_some() {
            return false;
        }
        if let Err(error) = self.budget.charge(units) {
            self.error = Some(error.at(self.span()));
            return false;
        }
        true
    }

    fn reject(&mut self, code: &'static str) {
        if self.error.is_none() {
            let span = self.tag_start().unwrap_or_else(|| self.span());
            self.error = Some(Diagnostic::new(code, Some(span)));
        }
    }

    /// Reserve DOM arena memory (`bytes`), charging `work` for copied payload.
    fn allocate(&mut self, bytes: usize, work: usize) -> bool {
        if self.error.is_some() {
            return false;
        }
        if let Err(error) = self.budget.compile_allocation(self.allocated, bytes, work) {
            self.error = Some(error.at(self.span()));
            return false;
        }
        self.allocated += bytes;
        true
    }

    fn check(&mut self) -> Result<(), Diagnostic> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        self.budget
            .checkpoint()
            .map_err(|error| error.at(self.span()))
    }
}

struct Guard<'a, 'b> {
    inner: TreeBuilder<Handle, Arena<'a, 'b>>,
    state: &'a RefCell<ParseState<'b>>,
    fragment: bool,
    composed: bool,
}

impl TokenSink for Guard<'_, '_> {
    type Handle = Handle;

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<Handle> {
        {
            let mut state = self.state.borrow_mut();
            state.focus(line);
            state.advance(&token);
            if !state.charge(1) {
                return TokenSinkResult::Continue;
            }
            match &token {
                Token::TagToken(tag) => {
                    if self.fragment && matches!(tag.name.as_ref(), "html" | "head" | "body") {
                        state.reject("fragment_document_wrapper");
                    }
                    if self.composed && tag.name.starts_with("fox:") {
                        state.reject("invalid_control_context");
                    }
                    if !state.charge(tag.name.len() + tag.attrs.len()) {
                        return TokenSinkResult::Continue;
                    }
                    if matches!(tag.name.as_ref(), "action" | "loading") {
                        state.reject("unsupported_legacy_directive");
                    }
                    if banned_element(&tag.name) {
                        state.reject("unsupported_html_element");
                    }
                    if tag.name.contains(MARKER) {
                        state.reject("unsupported_interpolation_context");
                    }
                    for attr in &tag.attrs {
                        if !state.charge(attr.name.local.len() + attr.value.len()) {
                            return TokenSinkResult::Continue;
                        }
                        let name: &str = &attr.name.local;
                        if name.contains(MARKER)
                            || (attr.value.contains(MARKER)
                                && (name.starts_with("on")
                                    || name == "srcdoc"
                                    || !dynamic_attribute_context(
                                        tag.name.as_ref(),
                                        &tag.attrs,
                                        name,
                                        self.composed,
                                    )))
                        {
                            state.reject("unsupported_interpolation_context");
                        }
                    }
                }
                Token::DoctypeToken(_) if self.fragment => {
                    state.reject("fragment_document_wrapper");
                }
                Token::CommentToken(text) if text.contains(MARKER) => {
                    state.reject("unsupported_interpolation_context");
                }
                Token::DoctypeToken(doctype)
                    if [&doctype.name, &doctype.public_id, &doctype.system_id]
                        .iter()
                        .any(|value| {
                            value.as_ref().is_some_and(|value| value.contains(MARKER))
                        }) =>
                {
                    state.reject("unsupported_interpolation_context");
                }
                _ => {}
            }
            if state.error.is_some() {
                return TokenSinkResult::Continue;
            }
        }
        self.inner.process_token(token, line)
    }

    fn end(&self) {
        self.inner.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.inner
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

#[derive(Clone)]
struct Handle {
    index: usize,
    name: QualName,
}

struct Node {
    parent: Option<usize>,
    children: Vec<usize>,
    kind: Kind,
}

enum Kind {
    Document,
    Doctype,
    Element(QualName, Vec<Attribute>),
    Text(String),
    Comment(String),
}

struct Arena<'a, 'b> {
    nodes: RefCell<Vec<Node>>,
    state: &'a RefCell<ParseState<'b>>,
}

impl Arena<'_, '_> {
    fn document_handle() -> Handle {
        Handle {
            index: 0,
            name: QualName::new(None, html5ever::ns!(html), html5ever::local_name!("html")),
        }
    }

    fn create(&self, kind: Kind, bytes: usize, name: Option<QualName>) -> Handle {
        let mut state = self.state.borrow_mut();
        if !state.charge(1) {
            return Self::document_handle();
        }
        if !state.allocate(std::mem::size_of::<Node>().saturating_add(bytes), bytes) {
            return Self::document_handle();
        }
        let mut nodes = self.nodes.borrow_mut();
        let index = nodes.len();
        nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind,
        });
        Handle {
            index,
            name: name.unwrap_or_else(|| Self::document_handle().name),
        }
    }

    fn insert(&self, parent: usize, before: Option<usize>, child: NodeOrText<Handle>) {
        let mut state = self.state.borrow_mut();
        if !state.charge(1) {
            return;
        }
        let mut nodes = self.nodes.borrow_mut();
        let moving = match &child {
            NodeOrText::AppendNode(handle) => Some(handle.index),
            NodeOrText::AppendText(_) => None,
        };
        let mut ancestor = Some(parent);
        let mut depth = 0;
        while let Some(index) = ancestor {
            if moving == Some(index) {
                state.reject("invalid_html_tree");
                return;
            }
            depth += 1;
            if let Err(error) = state.budget.depth(depth) {
                state.error = Some(error.at(state.span()));
                return;
            }
            ancestor = nodes[index].parent;
        }
        let mut position = if let Some(before) = before {
            if !state.charge(nodes[parent].children.len()) {
                return;
            }
            nodes[parent]
                .children
                .iter()
                .position(|index| *index == before)
                .unwrap_or(nodes[parent].children.len())
        } else {
            nodes[parent].children.len()
        };
        let index = match child {
            NodeOrText::AppendNode(handle) => handle.index,
            NodeOrText::AppendText(text) => {
                if !state.allocate(text.len(), text.len()) {
                    return;
                }
                if position > 0 {
                    let previous = nodes[parent].children[position - 1];
                    if let Kind::Text(existing) = &mut nodes[previous].kind {
                        existing.push_str(&text);
                        return;
                    }
                }
                if !state.allocate(std::mem::size_of::<Node>(), 0) {
                    return;
                }
                let index = nodes.len();
                nodes.push(Node {
                    parent: None,
                    children: Vec::new(),
                    kind: Kind::Text(text.to_string()),
                });
                index
            }
        };
        // Tree-builder handles normally refer to detached nodes. Adoption
        // agency moves are detached here, rather than forming shared subtrees.
        if let Some(old_parent) = nodes[index].parent {
            if !state.charge(nodes[old_parent].children.len()) {
                return;
            }
            nodes[old_parent].children.retain(|child| *child != index);
            if old_parent == parent {
                if !state.charge(nodes[parent].children.len()) {
                    return;
                }
                position = before
                    .and_then(|before| {
                        nodes[parent]
                            .children
                            .iter()
                            .position(|child| *child == before)
                    })
                    .unwrap_or(nodes[parent].children.len());
            }
        }
        if index == 0 || index == parent {
            state.reject("invalid_html_tree");
            return;
        }
        nodes[index].parent = Some(parent);
        let position = position.min(nodes[parent].children.len());
        if !state.allocate(std::mem::size_of::<usize>(), 0)
            || !state.charge(nodes[parent].children.len() - position)
        {
            return;
        }
        nodes[parent].children.insert(position, index);
    }
}

impl TreeSink for Arena<'_, '_> {
    type Handle = Handle;
    type Output = Self;
    type ElemName<'a>
        = &'a QualName
    where
        Self: 'a;

    fn finish(self) -> Self {
        self
    }

    fn parse_error(&self, _message: Cow<'static, str>) {
        self.state.borrow_mut().charge(1);
    }

    fn get_document(&self) -> Handle {
        Self::document_handle()
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> &'a QualName {
        &target.name
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, _: ElementFlags) -> Handle {
        let bytes = attrs
            .iter()
            .map(|attr| {
                std::mem::size_of::<Attribute>()
                    .saturating_add(attr.name.local.len())
                    .saturating_add(attr.value.len())
            })
            .fold(name.local.len(), usize::saturating_add);
        self.create(Kind::Element(name.clone(), attrs), bytes, Some(name))
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        let bytes = text.len();
        self.create(Kind::Comment(text.to_string()), bytes, None)
    }

    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> Handle {
        self.create_comment(data)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.insert(parent.index, None, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        previous: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let parent = self.nodes.borrow()[element.index].parent;
        if let Some(parent) = parent {
            self.insert(parent, Some(element.index), child);
        } else {
            self.insert(previous.index, None, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {
        let child = self.create(Kind::Doctype, 0, None);
        self.insert(0, None, NodeOrText::AppendNode(child));
    }

    fn get_template_contents(&self, _: &Handle) -> Handle {
        // Guard rejects every template token before the tree builder sees it.
        Self::document_handle()
    }

    fn same_node(&self, left: &Handle, right: &Handle) -> bool {
        left.index == right.index
    }

    fn set_quirks_mode(&self, _: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        let parent = self.nodes.borrow()[sibling.index].parent;
        if let Some(parent) = parent {
            self.insert(parent, Some(sibling.index), child);
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        let mut state = self.state.borrow_mut();
        if !state.charge(attrs.len()) {
            return;
        }
        let mut nodes = self.nodes.borrow_mut();
        if let Kind::Element(_, existing) = &mut nodes[target.index].kind {
            for attr in attrs {
                if !state.charge(existing.len()) {
                    return;
                }
                if !existing.iter().any(|old| old.name == attr.name) {
                    let payload = attr.name.local.len().saturating_add(attr.value.len());
                    if !state.allocate(
                        std::mem::size_of::<Attribute>().saturating_add(payload),
                        payload,
                    ) {
                        return;
                    }
                    existing.push(attr);
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        let mut nodes = self.nodes.borrow_mut();
        if let Some(parent) = nodes[target.index].parent.take() {
            if !self.state.borrow_mut().charge(nodes[parent].children.len()) {
                return;
            }
            nodes[parent]
                .children
                .retain(|child| *child != target.index);
        }
    }

    fn reparent_children(&self, node: &Handle, parent: &Handle) {
        let children = std::mem::take(&mut self.nodes.borrow_mut()[node.index].children);
        for index in children {
            self.nodes.borrow_mut()[index].parent = None;
            let name = match &self.nodes.borrow()[index].kind {
                Kind::Element(name, _) => name.clone(),
                _ => Self::document_handle().name,
            };
            self.insert(
                parent.index,
                None,
                NodeOrText::AppendNode(Handle { index, name }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::{Cancellation, Limits};
    use serde_json::json;

    fn budget() -> Budget {
        Budget::new(Limits::default(), Cancellation::default())
    }

    /// A tag html5ever rewrites (a NUL in its name becomes U+FFFD) is not in
    /// the source: the lookup stops there instead of rescanning the rest of
    /// the body for every later tag, so a full-size body of them compiles in
    /// linear time, and later rejections still get a line span.
    #[test]
    fn unfindable_tags_keep_the_tag_scan_linear() {
        let unit = "<x\0></x\0>\n";
        let body = unit.repeat(256 * 1024 / unit.len() - 1);
        let started = std::time::Instant::now();
        let mut budget = budget();
        let result = HtmlPlan::compile(&body, 0, &BTreeSet::new(), &mut budget);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "{} bytes took {elapsed:?}: {:?}",
            body.len(),
            result.err()
        );
        let source = "<x\0></x\0>\n<p>a</p>\n<iframe></iframe>";
        let error = compile(source).err().unwrap();
        assert_eq!(error.code, "unsupported_html_element");
        let span = error.span.unwrap();
        // `compile` places the body at offset 10.
        assert_eq!(&source[span.start - 10..span.end - 10], "<iframe></iframe>");
    }

    /// Line spans are computed on demand with the tokenizer's line breaks
    /// (LF, CRLF, lone CR), at the body's absolute offset.
    #[test]
    fn line_spans_are_computed_on_demand() {
        let source = "ab\ncd\r\nef\rgh";
        assert_eq!(line_count(source), 4);
        assert_eq!(line_count(""), 1);
        let text = |index| line_span(source, 10, index).map(|s| &source[s.start - 10..s.end - 10]);
        assert_eq!(
            [text(0), text(1), text(2), text(3), text(4)],
            [Some("ab"), Some("cd"), Some("ef"), Some("gh"), None]
        );
        assert_eq!(line_span(source, 10, 1).unwrap().start, 13);
        assert_eq!(
            line_span("a\n", 0, 1).map(|s| (s.start, s.end)),
            Some((2, 2))
        );
    }

    fn compile(source: &str) -> Result<HtmlPlan, Diagnostic> {
        HtmlPlan::compile(
            source,
            10,
            &BTreeSet::from(["x".into(), "y".into()]),
            &mut budget(),
        )
    }

    fn render(source: &str, x: Option<Value>, y: Option<Value>) -> Result<String, Diagnostic> {
        compile(source)?.render(
            &BTreeMap::from([("x".into(), x), ("y".into(), y)]),
            &mut budget(),
        )
    }

    #[test]
    fn content_after_meta_charset_is_kept() {
        // html5ever pauses on encoding hints; the parser must keep going.
        let output = render(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>$x</title></head><body><p>$y</p></body></html>",
            Some(json!("T")),
            Some(json!("after")),
        )
        .unwrap();
        assert!(output.contains("<title>T</title>"), "{output}");
        assert!(output.contains("<p>after</p>"), "{output}");
        let output = render(
            "<!DOCTYPE html><html><head><meta http-equiv=\"content-type\" content=\"text/html; charset=utf-8\"></head><body><p>$x</p></body></html>",
            Some(json!("kept")),
            None,
        );
        assert!(output.is_err() || output.unwrap().contains("<p>kept</p>"));
    }

    #[test]
    fn html_plan_is_send_and_sync() {
        fn assert_traits<T: Send + Sync>() {}
        assert_traits::<HtmlPlan>();
    }

    #[test]
    fn escapes_decoded_html_and_values_without_reinterpreting_dollars() {
        let output = render(
            r#"<p title="$x">A&amp;B $$x $x</p>"#,
            Some(json!(r#"<>&"'"#)),
            None,
        )
        .unwrap();
        assert_eq!(
            output,
            "<html><head></head><body><p title=\"&lt;&gt;&amp;&quot;&#39;\">A&amp;B $x &lt;&gt;&amp;\"'</p></body></html>"
        );
        assert!(render("<p>$unknown</p>", None, None).is_err());
        assert!(compile("<p>{{ x }}</p>").is_err());
    }

    #[test]
    fn normalizes_html5_tables_and_preserves_rcdata() {
        let output = render(
            "<table><tr><td>$x</table><textarea>$y</textarea>",
            Some(json!("cell")),
            Some(json!("\n</textarea><script>alert(1)</script>")),
        )
        .unwrap();
        assert!(output.contains("<tbody><tr><td>cell</td></tr></tbody>"));
        assert!(output.contains(
            "<textarea>\n\n&lt;/textarea&gt;&lt;script&gt;alert(1)&lt;/script&gt;</textarea>"
        ));
    }

    #[test]
    fn rejects_lost_moved_and_unsupported_slots() {
        for source in [
            "<$x>hello</$x>",
            "<p $x='yes'>hello</p>",
            "<!-- $x -->",
            "<!DOCTYPE $x>",
            "<p onclick='$x'>",
            "<p style='$x'>",
            "<p srcdoc='$x'>",
            "<p data-value='$x'>",
            "<img srcset='$x'>",
            "<p title='first' title='$x'>",
            "<select><img title='$x'></select>",
            "<p title='$x",
            "<b title='$x'><p></b>text",
        ] {
            assert!(compile(source).is_err(), "accepted {source}");
        }
        for source in [
            "<select><img title='$x'></select>&#102;ox-internal-slot-0-end",
            "<select><img title='$x'></select><p title='&#102;ox-internal-slot-0-end'>",
        ] {
            assert_eq!(compile(source).err().unwrap().code, "reserved_html_marker");
        }
    }

    #[test]
    fn select_keeps_only_markup_every_browser_parses_alike() {
        for source in [
            "<select><img></select>",
            "<select><div>x</div></select>",
            "<select><option><b>x</b></option></select>",
            "<select><optgroup label='g'><span>x</span></optgroup></select>",
        ] {
            assert_eq!(
                compile(source).err().unwrap().code,
                "unsupported_html_element",
                "{source}"
            );
        }
        assert!(
            compile("<select><option>a</option><hr><optgroup label='g'><option>$x</option></optgroup></select>")
                .is_ok()
        );
    }

    #[test]
    fn rejects_executable_foreign_and_rawtext_contexts_even_without_slots() {
        for source in [
            "<script>alert(1)</script>",
            "<style>p{color:red}</style>",
            "<svg><title>Hi</title></svg>",
            "<math><mtext>Hi</mtext></math>",
            "<select><svg></svg></select>",
            "<noscript><p title='$x'></noscript>",
            "<iframe>$x</iframe>",
            "<xmp>$x</xmp>",
            "<noembed>$x</noembed>",
            "<noframes>$x</noframes>",
            "<plaintext>$x",
            "<template>$x</template>",
        ] {
            assert!(compile(source).is_err(), "accepted {source}");
        }
        assert!(compile("<action>legacy</action>").is_err());
        assert!(compile("<loading>legacy</loading>").is_err());
        assert!(compile("<p loading='$x'>").is_err());
        assert!(compile("<p>Exec::legacy()</p>").is_err());
    }

    #[test]
    fn preserves_benign_static_attributes_without_whitelisting_dynamic_ones() {
        let output = render(
            "<form action='/submit'><img loading='lazy'></form>",
            None,
            None,
        )
        .unwrap();
        assert!(output.contains("<form action=\"/submit\"><img loading=\"lazy\"></form>"));
        assert!(compile("<form action='$x'>").is_err());
        assert!(compile("<img loading='$x'>").is_err());
    }

    #[test]
    fn first_child_text_nodes_consume_arena_node_allocation() {
        let mut budget = budget();
        let node_bytes = std::mem::size_of::<Node>();
        // Document + text payload + one child handle would fit without the
        // missing text-node charge, but document + text node must not fit.
        // The arena is bounded by the compile ceiling, not by input_bytes.
        let allocated = budget.compile_bytes() - 1 - std::mem::size_of::<usize>();
        let state = RefCell::new(ParseState {
            budget: &mut budget,
            error: None,
            allocated,
            line: None,
            whole: SourceSpan { start: 0, end: 1 },
            source: "",
            lines_match: true,
            lower: String::new(),
            offset: 0,
            cursor: 0,
            tag_at: None,
            lost: false,
        });
        let arena = Arena {
            nodes: RefCell::new(vec![Node {
                parent: None,
                children: Vec::new(),
                kind: Kind::Document,
            }]),
            state: &state,
        };
        arena.insert(0, None, NodeOrText::AppendText(StrTendril::from_slice("a")));
        assert_eq!(
            state.borrow().error.as_ref().unwrap().resource,
            Some("source_bytes")
        );
        assert_eq!(arena.nodes.borrow().len(), 1);
        let _ = node_bytes;
    }

    #[test]
    fn dynamic_urls_are_limited_to_reviewed_elements() {
        // Navigation and media keep dynamic URLs (#92).
        for source in [
            "<a href='$x'>a</a>",
            "<img src='$x' alt=''>",
            "<video src='$x'></video>",
            "<link rel='alternate' href='$x'>",
        ] {
            assert!(
                render(source, Some(json!("https://example.com/x")), None).is_ok(),
                "{source}"
            );
        }
        // Elements that rebase the document, load code or plugins never do.
        for source in [
            "<base href='$x'>",
            "<link href='$x'>",
            "<link rel='$y' href='$x'>",
            "<link rel='dns-prefetch' href='$x'>",
            "<embed src='$x'>",
            "<object data='$x'></object>",
            "<input type='image' src='$x'>",
            "<div href='$x'></div>",
            "<form action='$x'></form>",
        ] {
            assert_eq!(
                compile(source).err().map(|error| error.code),
                Some("unsupported_interpolation_context"),
                "{source}"
            );
        }
        // Stylesheets and icons only accept same-origin relative references.
        let stylesheet = "<link rel='stylesheet' href='$x'>";
        assert!(render(stylesheet, Some(json!("../site.css")), None).is_ok());
        assert!(render(stylesheet, Some(json!("/assets/site.css")), None).is_ok());
        for value in [
            "https://attacker.example/x.css",
            "//attacker.example/x.css",
            "http://fox.invalid.attacker.example/x.css",
        ] {
            assert_eq!(
                render(stylesheet, Some(json!(value)), None)
                    .err()
                    .map(|error| error.code),
                Some("invalid_dynamic_url"),
                "{value}"
            );
        }
    }

    #[test]
    fn validates_whole_entity_decoded_urls() {
        for (source, x, y) in [
            ("<a href='$x'>link</a>", "javascript:alert(1)", ""),
            ("<a href='$x:$y'>link</a>", "javascript", "alert(1)"),
            ("<a href='java$x'>link</a>", "script:alert(1)", ""),
            ("<a href='jav&#97;script:$x'>link</a>", "alert(1)", ""),
            ("<a href='$x'>link</a>", " \tjavaScript:alert(1)", ""),
            ("<img src='$x'>", "data:image/svg+xml,test", ""),
            ("<img src='$x'>", "mailto:test@example.com", ""),
            ("<a href='$x'>link</a>", "/ok\nbad", ""),
            ("<a href='$x'>link</a>", "https://[bad", ""),
        ] {
            let error = render(source, Some(json!(x)), Some(json!(y))).unwrap_err();
            assert_eq!(error.code, "invalid_dynamic_url", "{source}");
            assert!(error.span.is_some());
        }
        for value in [
            "/path?q=one&next=two",
            "../relative",
            "#section",
            "//example.com/path",
            "https://example.com/",
            "http://example.com/",
            "mailto:test@example.com",
            "tel:+123",
            "",
        ] {
            let output = render("<a href='$x'>link</a>", Some(json!(value)), None).unwrap();
            assert!(output.contains("<a href="));
        }
        assert!(
            render(
                "<link rel='stylesheet' href='$x'>",
                Some(json!("/styles/main.css")),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn renders_scalars_and_rejects_collections_with_source_spans() {
        assert!(
            render("<p>$x/$y</p>", Some(Value::Null), None)
                .unwrap()
                .contains("<p>/</p>")
        );
        for (value, expected) in [
            (json!(false), "false"),
            (json!(true), "true"),
            (json!(-0.0), "0"),
            (json!(42.0), "42"),
            (json!(1.0e30), "1e+30"),
            (json!(9007199254740993_u64), "9007199254740992"),
        ] {
            let output = render("<p>$x</p>", Some(value), None).unwrap();
            assert!(output.contains(&format!("<p>{expected}</p>")), "{output}");
        }
        for value in [json!([1, 2]), json!({"key": "value"})] {
            let error = render("<p>$x</p>", Some(value), None).unwrap_err();
            assert_eq!(error.code, "non_scalar_interpolation");
            assert_eq!(error.span, Some(SourceSpan { start: 13, end: 15 }));
        }
    }

    #[test]
    fn source_dom_work_output_and_cancellation_are_bounded() {
        // Text compilation must remain linear, not charge cumulative string
        // length for each appended byte.
        assert!(compile(&format!("<p>{}</p>", "a".repeat(10_000))).is_ok());
        let source = "<div>".repeat(100_000);
        assert_eq!(
            compile(&source).err().unwrap().resource,
            Some("source_bytes")
        );
        let source = "<div>".repeat(100);
        assert_eq!(compile(&source).err().unwrap().resource, Some("depth"));
        // Compiler memory is derived from source_bytes: a tiny data limit must
        // not block compiling a larger template (#92).
        let mut small = budget();
        small.limits.input_bytes = 8;
        let list = format!("<ul>{}</ul>", "<li>x</li>".repeat(100));
        assert!(HtmlPlan::compile(&list, 0, &BTreeSet::new(), &mut small).is_ok());
        let mut small = budget();
        small.limits.source_bytes = 4;
        assert_eq!(
            HtmlPlan::compile("<p>hello</p>", 0, &BTreeSet::new(), &mut small)
                .err()
                .unwrap()
                .resource,
            Some("source_bytes")
        );
        let mut small = budget();
        small.limits.output_bytes = 8;
        assert_eq!(
            compile("<p>hello</p>")
                .unwrap()
                .render(&BTreeMap::new(), &mut small)
                .unwrap_err()
                .resource,
            Some("output_bytes")
        );
        let cancellation = Cancellation::default();
        let mut cancelled = Budget::new(Limits::default(), cancellation.clone());
        cancellation.cancel();
        assert_eq!(
            HtmlPlan::compile("<p>hello</p>", 0, &BTreeSet::new(), &mut cancelled)
                .err()
                .unwrap()
                .code,
            "cancelled"
        );
    }
}
