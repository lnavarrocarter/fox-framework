use super::Diagnostic;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Cooperative cancellation shared with the host application.
#[derive(Clone, Debug, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    /// Ask the engine and cooperating helpers to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Compiler working memory allowed per source byte. A node costs well under
/// this per byte of source that produces it, so valid templates within
/// `source_bytes` always compile while memory stays proportional to source.
const COMPILE_BYTES_PER_SOURCE_BYTE: usize = 256;
/// Fixed compiler allowance for nodes the HTML parser implies (html, head, body).
const COMPILE_BASE_BYTES: usize = 64 * 1024;

/// Finite per-operation ceilings. Render overrides may only tighten them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum UTF-8 template source bytes.
    pub source_bytes: usize,
    /// Maximum logical bytes in data, bindings and individual helper values.
    pub input_bytes: usize,
    /// Maximum encoded HTML output bytes.
    pub output_bytes: usize,
    /// Maximum nested syntax, values and schemas (implementation ceiling: 128).
    pub depth: usize,
    /// Work units for processed nodes/tokens and traversed/copied bytes.
    pub work: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            source_bytes: 256 * 1024,
            input_bytes: 1024 * 1024,
            output_bytes: 2 * 1024 * 1024,
            depth: 64,
            work: 1_000_000,
        }
    }
}

impl Limits {
    pub(super) fn validate(&self) -> Result<(), Diagnostic> {
        if self.depth == 0 || self.depth > 128 {
            return Err(Diagnostic::new("invalid_depth_limit", None));
        }
        Ok(())
    }

    pub(super) fn within(&self, ceiling: &Self) -> bool {
        self.source_bytes <= ceiling.source_bytes
            && self.input_bytes <= ceiling.input_bytes
            && self.output_bytes <= ceiling.output_bytes
            && self.depth <= ceiling.depth
            && self.work <= ceiling.work
    }
}

/// Per-operation work budget, also supplied to trusted synchronous helpers.
///
/// Helpers must charge before additional processing/allocation. This is not a
/// native-code sandbox or a forced interruption mechanism.
pub struct Budget {
    pub(super) limits: Limits,
    pub(super) max_depth: usize,
    remaining: usize,
    cancellation: Cancellation,
    base_depth: usize,
}

impl Budget {
    pub(super) fn new(limits: Limits, cancellation: Cancellation) -> Self {
        let remaining = limits.work;
        Self {
            limits,
            max_depth: 0,
            remaining,
            cancellation,
            base_depth: 0,
        }
    }

    /// Check host cancellation without consuming work.
    pub fn checkpoint(&self) -> Result<(), Diagnostic> {
        if self.cancellation.0.load(Ordering::Relaxed) {
            return Err(Diagnostic::new("cancelled", None));
        }
        Ok(())
    }

    /// Charge work before executing it, also checking cancellation.
    pub fn charge(&mut self, units: usize) -> Result<(), Diagnostic> {
        self.checkpoint()?;
        self.remaining = self
            .remaining
            .checked_sub(units)
            .ok_or_else(|| Diagnostic::limit("work", None))?;
        Ok(())
    }

    /// Check a proposed individual value allocation before constructing it.
    pub fn allocation(&mut self, bytes: usize) -> Result<(), Diagnostic> {
        if bytes > self.limits.input_bytes {
            return Err(Diagnostic::limit("input_bytes", None));
        }
        self.charge(bytes)
    }

    /// Compiler working memory (expanded source, DOM arena, attributes) allowed
    /// for one compiled plan. It is derived from `source_bytes`, not from
    /// `input_bytes`, which only bounds render data, bindings and helper values.
    pub(super) fn compile_bytes(&self) -> usize {
        self.limits
            .source_bytes
            .saturating_mul(COMPILE_BYTES_PER_SOURCE_BYTE)
            .saturating_add(COMPILE_BASE_BYTES)
    }

    /// Check compiler working memory before allocating it. `work` is charged
    /// separately for bytes that are actually copied or scanned; structural
    /// overhead (arena nodes, child handles) is bounded by the ceiling only.
    pub(super) fn compile_allocation(
        &mut self,
        current: usize,
        additional: usize,
        work: usize,
    ) -> Result<(), Diagnostic> {
        if additional > self.compile_bytes().saturating_sub(current) {
            return Err(Diagnostic::limit("source_bytes", None));
        }
        self.charge(work)
    }

    pub(super) fn depth(&mut self, depth: usize) -> Result<(), Diagnostic> {
        let depth = depth.saturating_add(self.base_depth);
        self.charge(1)?;
        if depth > self.limits.depth {
            return Err(Diagnostic::limit("depth", None));
        }
        self.max_depth = self.max_depth.max(depth);
        Ok(())
    }

    /// Check the depth of a runtime value. Values are always measured from
    /// their own root: the syntax/markup nesting of the expression or element
    /// that reaches them does not count towards their depth.
    pub(super) fn value_depth(&mut self, depth: usize) -> Result<(), Diagnostic> {
        self.charge(1)?;
        if depth > self.limits.depth {
            return Err(Diagnostic::limit("depth", None));
        }
        self.max_depth = self.max_depth.max(depth);
        Ok(())
    }

    pub(super) fn nested<T, E: From<Diagnostic>>(
        &mut self,
        additional: usize,
        work: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<T, E> {
        self.depth(additional).map_err(E::from)?;
        let previous = self.base_depth;
        self.base_depth = previous.saturating_add(additional);
        let result = work(self);
        self.base_depth = previous;
        result
    }

    pub(super) fn write(&mut self, out: &mut String, text: &str) -> Result<(), Diagnostic> {
        if text.len() > self.limits.output_bytes.saturating_sub(out.len()) {
            return Err(Diagnostic::limit("output_bytes", None));
        }
        self.charge(text.len())?;
        out.push_str(text);
        Ok(())
    }
}

/// A byte range in the original UTF-8 `.fox` source, with an exclusive end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SourceSpan {
    /// Inclusive UTF-8 byte offset.
    pub start: usize,
    /// Exclusive UTF-8 byte offset.
    pub end: usize,
}

impl From<SourceSpan> for std::ops::Range<usize> {
    fn from(span: SourceSpan) -> Self {
        span.start..span.end
    }
}
