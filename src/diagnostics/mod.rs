//! Stable diagnostic codes and the versioned JSON diagnostic format.
//!
//! Every failure Fox can explain has a stable code such as `FOX-T0066`, with a
//! title, an explanation and a fix hint in one [`catalogue()`]. Codes
//! are never reused: a code that is no longer emitted stays in the catalogue
//! with [`Status::Reserved`].
//!
//! | Prefix | Area | Comes from |
//! | --- | --- | --- |
//! | `FOX-T` | [`Source::Template`] | the `.fox` compiler, data validation and rendering ([`crate::template`]) |
//! | `FOX-C` | [`Source::Config`] | core configuration validation (`ConfigError`) |
//! | `FOX-K` | [`Source::Contract`] | project contract files: `fox.site.json`, page data and bindings |
//! | `FOX-P` | [`Source::Project`] | `fox check` itself: what it could or could not check |
//! | `FOX-G` | [`Source::Generator`] | `fox gen`: names, options and projects a generator refuses |
//!
//! [`Diagnostic`] is the JSON shape `fox check --json` prints, inside a
//! [`Report`] that carries [`FORMAT_VERSION`]. Template diagnostics carry
//! line/column spans computed from the source text:
//!
//! ```
//! use fox_framework::diagnostics::Diagnostic;
//! use fox_framework::template::{EngineBuilder, Field, Record, Type};
//! use std::sync::Arc;
//!
//! let engine = EngineBuilder::new("Page")
//!     .record("Page", Record::new([("title", Field::required(Type::String))])?)?
//!     .build()?;
//! let source = "Input::title: string = () => data.title;\n<p>$titel</p>";
//! let error = Arc::new(engine).compile(source).err().expect("typo is rejected");
//! assert_eq!(error.fox_code(), "FOX-T0063");
//!
//! let diagnostic = Diagnostic::from_template(&error, Some(source), Some("page.fox"));
//! let span = diagnostic.span.expect("compile errors have a span");
//! assert_eq!((span.line, span.column), (2, 4));
//! assert!(diagnostic.hint.contains("Input::"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub(crate) mod catalogue;
mod project;

pub use catalogue::{CodeInfo, Status, catalogue, catalogue_markdown, lookup};
pub use project::{Check, Project, check_project, check_project_with, check_project_within};

use serde::{Deserialize, Serialize};

/// Version of the JSON diagnostic format. It changes only when a field is
/// removed or its meaning changes; adding a field keeps the version.
pub const FORMAT_VERSION: u32 = 1;

/// How serious a diagnostic is. Only errors make `fox check` exit with 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The project is wrong and will fail to compile, build or start.
    Error,
    /// Probably wrong, or a check that could not run.
    Warning,
    /// Context, for example a file that was not checked.
    Info,
}

/// The subsystem a diagnostic comes from; also the area of its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// `.fox` compilation, data validation and rendering (`FOX-T`).
    Template,
    /// Core configuration validation (`FOX-C`).
    Config,
    /// Project contract files such as `fox.site.json` (`FOX-K`).
    Contract,
    /// The project checker itself (`FOX-P`).
    Project,
    /// The `fox gen` generators (`FOX-G`).
    Generator,
}

impl Source {
    /// The letter after `FOX-` in this area's codes.
    pub const fn letter(self) -> char {
        match self {
            Self::Template => 'T',
            Self::Config => 'C',
            Self::Contract => 'K',
            Self::Project => 'P',
            Self::Generator => 'G',
        }
    }
}

/// A source range, 1-based. Columns count Unicode scalar values (`char`s),
/// and the end is exclusive: it points just after the last character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// First line, starting at 1.
    pub line: usize,
    /// First column, starting at 1.
    pub column: usize,
    /// Line of the exclusive end.
    pub end_line: usize,
    /// Column of the exclusive end.
    pub end_column: usize,
}

impl Span {
    /// Convert a UTF-8 byte range of `source` to lines and columns.
    ///
    /// Offsets past the end are clamped, and offsets inside a character move
    /// back to its start, so any range produces a valid span.
    pub fn from_bytes(source: &str, start: usize, end: usize) -> Self {
        let (line, column) = position(source, start);
        let (end_line, end_column) = position(source, end.max(start));
        Self {
            line,
            column,
            end_line,
            end_column,
        }
    }

    /// A span covering one position, as reported by JSON parsers.
    pub fn point(line: usize, column: usize) -> Self {
        let (line, column) = (line.max(1), column.max(1));
        Self {
            line,
            column,
            end_line: line,
            end_column: column + 1,
        }
    }
}

fn position(source: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    // A line ends at LF, CRLF or a lone CR, as editors and HTML parsers count.
    let bytes = source.as_bytes();
    let (mut line, mut line_start) = (1, 0);
    for (index, byte) in bytes[..offset].iter().enumerate() {
        if *byte == b'\n' || (*byte == b'\r' && bytes.get(index + 1) != Some(&b'\n')) {
            line += 1;
            line_start = index + 1;
        }
    }
    (line, source[line_start..offset].chars().count() + 1)
}

/// One diagnostic in the versioned JSON format.
///
/// `code`, `hint` and `source` come from the [`catalogue()`]; `message` says what
/// happened in this case. `file` is relative to the checked project when the
/// diagnostic comes from `fox check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Stable code such as `FOX-T0066`.
    pub code: String,
    /// How serious it is.
    pub severity: Severity,
    /// What is wrong, in this case. Never includes render data or secrets.
    pub message: String,
    /// How to fix it.
    pub hint: String,
    /// The file it is about, if any.
    pub file: Option<String>,
    /// Where in `file`, if known.
    pub span: Option<Span>,
    /// The subsystem it comes from.
    pub source: Source,
}

impl Diagnostic {
    /// Build a diagnostic for a catalogue code, with the code's own severity,
    /// source and hint.
    ///
    /// # Panics
    ///
    /// If `code` is not in the catalogue; codes are compile-time constants.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        let info = lookup(code).unwrap_or_else(|| panic!("{code} is not in the catalogue"));
        Self {
            code: info.code.into(),
            severity: info.severity,
            message: message.into(),
            hint: info.hint.into(),
            file: None,
            span: None,
            source: info.source,
        }
    }

    /// Set the file this diagnostic is about.
    pub fn in_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Set its span.
    pub fn at(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    /// Convert an engine diagnostic. With the source text, the byte span
    /// becomes a line/column [`Span`] and a short single-line excerpt is
    /// quoted in the message.
    pub fn from_template(
        error: &crate::template::Diagnostic,
        source: Option<&str>,
        file: Option<&str>,
    ) -> Self {
        let info = error.catalogue_entry();
        let mut message = info.title.to_owned();
        if info.kind == "unclassified" {
            // The fallback's hint asks for the engine kind: name it.
            message.push_str(&format!(" (engine kind `{}`)", error.code));
        }
        if let Some(resource) = error.resource {
            message.push_str(&format!(" (resource `{resource}`)"));
        }
        let mut span = None;
        if let (Some(source), Some(range)) = (source, error.span) {
            span = Some(Span::from_bytes(source, range.start, range.end));
            if let Some(excerpt) = source.get(range.start..range.end)
                && !excerpt.is_empty()
                && excerpt.chars().count() <= 80
                && !excerpt.contains('\n')
            {
                message.push_str(&format!(": `{excerpt}`"));
            }
        }
        let mut diagnostic = Self::new(info.code, message);
        diagnostic.file = file.map(Into::into);
        diagnostic.span = span;
        diagnostic
    }

    /// Convert a core configuration error.
    #[cfg(feature = "server")]
    pub fn from_config(error: &crate::ConfigError) -> Self {
        Self::new(error.fox_code(), error.to_string())
    }
}

/// Number of diagnostics of each severity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Errors; any error makes `fox check` exit with 1.
    pub errors: usize,
    /// Warnings.
    pub warnings: usize,
    /// Informational notes.
    pub infos: usize,
}

/// One check that ran, and how many files it looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// Stable check name, such as `templates` or `site-manifests`.
    pub name: String,
    /// Files this check read.
    pub files: usize,
}

/// The `fox check --json` document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// [`FORMAT_VERSION`].
    pub format_version: u32,
    /// Checks that ran, so a reader knows what a clean result covers.
    pub checks: Vec<CheckRun>,
    /// Totals by severity.
    pub summary: Summary,
    /// Every diagnostic, sorted by file, position and code.
    pub diagnostics: Vec<Diagnostic>,
}

impl Report {
    /// Build a report, sorting and de-duplicating the diagnostics.
    pub fn new(checks: Vec<CheckRun>, mut diagnostics: Vec<Diagnostic>) -> Self {
        diagnostics.sort_by(|a, b| {
            let key = |d: &Diagnostic| {
                (
                    d.file.clone(),
                    d.span.map(|s| (s.line, s.column, s.end_line, s.end_column)),
                    d.code.clone(),
                    d.message.clone(),
                )
            };
            key(a).cmp(&key(b))
        });
        diagnostics.dedup();
        let mut summary = Summary::default();
        for diagnostic in &diagnostics {
            match diagnostic.severity {
                Severity::Error => summary.errors += 1,
                Severity::Warning => summary.warnings += 1,
                Severity::Info => summary.infos += 1,
            }
        }
        Self {
            format_version: FORMAT_VERSION,
            checks,
            summary,
            diagnostics,
        }
    }

    /// Whether any diagnostic is an error.
    pub fn has_errors(&self) -> bool {
        self.summary.errors > 0
    }

    /// Human-readable text: one block per diagnostic, then a summary line.
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        for d in &self.diagnostics {
            let severity = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            };
            out.push_str(&format!("{severity}[{}]: {}\n", d.code, d.message));
            if let Some(file) = &d.file {
                match d.span {
                    Some(span) => {
                        out.push_str(&format!("  --> {file}:{}:{}\n", span.line, span.column))
                    }
                    None => out.push_str(&format!("  --> {file}\n")),
                }
            }
            out.push_str(&format!("  hint: {}\n\n", d.hint));
        }
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|c| format!("{} ({} files)", c.name, c.files))
            .collect();
        out.push_str(&format!(
            "fox check: {} errors, {} warnings, {} info; checked {}\n",
            self.summary.errors,
            self.summary.warnings,
            self.summary.infos,
            checks.join(", ")
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_count_lines_and_characters() {
        let source = "ab\ncñd\nef";
        assert_eq!(
            Span::from_bytes(source, 3, 7),
            Span {
                line: 2,
                column: 1,
                end_line: 2,
                end_column: 4
            }
        );
        // Inside a multi-byte character and past the end are clamped.
        assert_eq!(Span::from_bytes(source, 5, 99).column, 2);
        assert_eq!(Span::from_bytes(source, 5, 99).end_line, 3);
        assert_eq!(Span::from_bytes(source, 5, 99).end_column, 3);
        assert_eq!(Span::point(0, 0), Span::point(1, 1));
        // CRLF is one break and a lone CR is a break.
        let span = Span::from_bytes("a\r\nb\rc", 5, 6);
        assert_eq!((span.line, span.column), (3, 1));
    }

    /// A kind without a catalogue entry is `FOX-T0001`, whose hint asks for
    /// the engine kind: the message names it.
    #[test]
    fn an_unclassified_kind_names_the_engine_kind() {
        let error = crate::template::Diagnostic::new("kind_from_the_future", None);
        let diagnostic = Diagnostic::from_template(&error, None, None);
        assert_eq!(diagnostic.code, "FOX-T0001");
        assert_eq!(
            diagnostic.message,
            "Unclassified template failure (engine kind `kind_from_the_future`)"
        );
        let known = crate::template::Diagnostic::new("unknown_data_type", None);
        let known = Diagnostic::from_template(&known, None, None);
        assert_ne!(known.code, "FOX-T0001");
        assert!(!known.message.contains("engine kind"), "{}", known.message);
    }
}
