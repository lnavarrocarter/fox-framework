//! `fox gen route|plugin|adapter <name>`: generate a route, a plugin or an
//! adapter into a project made by `fox new` (docs/en/generators.md).
//!
//! Generation is a pure plan first: [`plan`] reads the project and returns
//! every file it would create or change, with its new content and a unified
//! diff, or the diagnostics (`FOX-G` codes) that refuse it. Nothing is
//! written unless the caller then calls [`apply`] (`--write`), which stages
//! every file beside its target and renames them into place, restoring the
//! originals if a step fails.
//!
//! Existing files are changed only at documented insertion points: the
//! `// fox:gen:modules` and `// fox:gen:register` marker lines that `fox new`
//! puts in `src/lib.rs` (and `fox gen` in `src/routes.rs`, `src/plugins.rs`
//! and `src/adapters.rs`), the single-line `fox-framework` dependency and the
//! `[dev-dependencies]` table of `Cargo.toml`. Anything else is refused with
//! the exact line to add. Every path stays inside the project root.

use fox_framework::diagnostics::Diagnostic;
use serde::Serialize;
use std::{
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

pub(crate) const USAGE: &str = "Usage:
  fox gen route <name> [--method <METHOD>] [--path <path>] [common options]
  fox gen plugin <name> [--path <path>] [--depends-on <plugin>]... [common options]
  fox gen adapter <name> [--timeout-ms <1-5000>] [common options]

Common options:
  --project <dir>  The project made by `fox new` (default: the current directory).
  --write          Apply the plan. Without it, fox gen is a dry run: it prints
                   the unified diff of every file it would create or change and
                   writes nothing.
  --force          Replace a generated module file that already exists.
  --json           Print the plan as JSON (docs/contracts/gen-plan-v1.schema.json).

<name> is snake_case: a lowercase ASCII letter, then lowercase letters, digits
and single `_`, at most 48 bytes, not a Rust keyword.
route:   --method GET|POST|PUT|PATCH|DELETE (default GET); --path (default
         /<name with - for _>), segments of A-Z a-z 0-9 . _ ~ - or :param.
plugin:  --path for the plugin's route (default /<name with - for _>);
         --depends-on names a plugin made by `fox gen plugin`, repeatable.
adapter: --timeout-ms sets the default call and health check deadline (2000),
         at most 5000: the mounted health endpoints' total timeout caps it.

Exit status: 0 planned (or written with --write), 1 refused (diagnostics with
FOX-G codes), 2 usage error. See docs/en/generators.md.
";

/// Why a step refused: one diagnostic, boxed because it is large and the
/// happy path should stay small.
pub(crate) type Refusal = Box<Diagnostic>;

/// Version of the JSON plan. It changes only when a field is removed or
/// changes meaning; new fields may appear within a version.
pub(crate) const FORMAT_VERSION: u32 = 1;
/// The longest generated name, in bytes (the plugin name limit).
pub(crate) const MAX_NAME_BYTES: usize = 48;
/// The longest route path, in bytes.
pub(crate) const MAX_PATH_BYTES: usize = 200;
/// The longest path parameter name, in bytes.
const MAX_PARAM_BYTES: usize = 32;
/// The most `--depends-on` plugins.
pub(crate) const MAX_DEPENDENCIES: usize = 16;
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 2000;
/// The longest adapter timeout: the 5 s `total_timeout` of the
/// `HealthConfig::default()` that `fox gen adapter` mounts caps every
/// health check, so a longer one would never take effect.
pub(crate) const MAX_TIMEOUT_MS: u64 = 5_000;
/// Methods `fox gen route` accepts.
pub(crate) const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
/// Source files the route scan reads at most, and their largest size.
const MAX_SCANNED_FILES: usize = 2000;
const MAX_SCANNED_BYTES: u64 = 1024 * 1024;
/// The marker lines.
pub(crate) const MODULES_MARKER: &str = "// fox:gen:modules";
pub(crate) const REGISTER_MARKER: &str = "// fox:gen:register";
/// The line the first adapter adds above the register marker, so its
/// readiness check is served; and the paths it mounts.
pub(crate) const HEALTH_LINE: &str =
    "let app = app.health_endpoints(fox_framework::health::HealthConfig::default())?;";
const HEALTH_LIVENESS: &str = "/healthz";
const HEALTH_READINESS: &str = "/readyz";
/// The dev-dependencies the generated route and plugin tests use.
const TEST_DEPENDENCIES: [(&str, &str); 2] = [("http", "\"1\""), ("http-body-util", "\"0.1\"")];

/// Rust keywords (strict, reserved and edition 2024's `gen`): a module
/// cannot be named like one.
const KEYWORDS: [&str; 52] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
    "where", "while", "abstract", "become", "box", "do", "final", "gen", "macro", "override",
    "priv", "try", "typeof", "unsized", "virtual", "yield", "union",
];

/// The modules `fox gen` lists generated code in; no generated module may
/// take one of these names.
const MODULE_LISTS: [&str; 3] = ["routes", "plugins", "adapters"];

/// Crate names a module would shadow in the generated code.
const RESERVED: [&str; 12] = [
    "std",
    "core",
    "alloc",
    "proc_macro",
    "test",
    "fox_framework",
    "serde_json",
    "tokio",
    "tracing",
    "tracing_subscriber",
    "http",
    "http_body_util",
];

/// What to generate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Route,
    Plugin,
    Adapter,
}

impl Kind {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "route" => Some(Self::Route),
            "plugin" => Some(Self::Plugin),
            "adapter" => Some(Self::Adapter),
            _ => None,
        }
    }

    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Plugin => "plugin",
            Self::Adapter => "adapter",
        }
    }

    /// The directory and module list of this kind: `routes`, `plugins` or
    /// `adapters`.
    fn module(self) -> &'static str {
        match self {
            Self::Route => "routes",
            Self::Plugin => "plugins",
            Self::Adapter => "adapters",
        }
    }

    /// The `fox-framework` features the generated code needs.
    fn features(self) -> &'static [&'static str] {
        match self {
            Self::Route => &[],
            Self::Plugin => &["plugins"],
            Self::Adapter => &["health"],
        }
    }

    /// Whether the generated tests need [`TEST_DEPENDENCIES`].
    fn needs_test_dependencies(self) -> bool {
        matches!(self, Self::Route | Self::Plugin)
    }
}

/// One generation request: the generator, the name and its options, as
/// given on the command line or to `fox_gen_plan`.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) kind: Kind,
    pub(crate) name: String,
    pub(crate) method: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) depends_on: Vec<String>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) force: bool,
    /// The project directory as the caller named it, repeated as
    /// `--project` in the plan's `command`; `None` for the current
    /// directory.
    pub(crate) project: Option<String>,
}

impl Request {
    pub(crate) fn new(kind: Kind, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
            method: None,
            path: None,
            depends_on: Vec::new(),
            timeout_ms: None,
            force: false,
            project: None,
        }
    }
}

/// What a plan does to one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    /// The file does not exist yet.
    Create,
    /// An existing file changes at an insertion point.
    Modify,
    /// An existing generated module is replaced (`--force`).
    Overwrite,
}

/// One file of a plan.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct PlannedFile {
    /// Relative to the project root, with `/` separators.
    pub(crate) path: String,
    pub(crate) action: Action,
    /// The unified diff from the current content (or `/dev/null`).
    pub(crate) diff: String,
    /// The whole new content.
    pub(crate) content: String,
    /// The content read while planning, to detect a change before writing.
    #[serde(skip)]
    original: Option<String>,
}

/// Dry run or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    DryRun,
    Write,
}

/// A generation plan, as `fox gen --json` prints it.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Plan {
    pub(crate) format_version: u32,
    /// Always `fox.gen.plan`.
    pub(crate) kind: &'static str,
    pub(crate) generator: Kind,
    pub(crate) name: String,
    pub(crate) mode: Mode,
    /// Whether the files were written.
    pub(crate) written: bool,
    /// The same request with every option explicit, without `--write`;
    /// null when refused.
    pub(crate) command: Option<String>,
    /// What the generated code adds to the app: the route (method and path),
    /// the plugin name, or the health check name; null when refused.
    pub(crate) registers: Option<Registers>,
    /// `fox-framework` features the plan enables in Cargo.toml.
    pub(crate) features: Vec<&'static str>,
    /// Every file created or changed, sorted by path. Empty when refused.
    pub(crate) files: Vec<PlannedFile>,
    /// Commands to run after writing.
    pub(crate) next_steps: Vec<String>,
    /// Why the plan was refused; empty when it was not.
    pub(crate) diagnostics: Vec<Diagnostic>,
}

/// What the generated item registers on the app.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Registers {
    /// `routes::<name>` for a route.
    pub(crate) module: String,
    /// The route's (or the plugin route's) method, or null for an adapter.
    pub(crate) method: Option<String>,
    /// The route's (or the plugin route's) path, or null for an adapter.
    pub(crate) path: Option<String>,
    /// The plugin's name (`audit-log`), or null.
    pub(crate) plugin: Option<String>,
    /// The adapter's health check name, or null.
    pub(crate) health_check: Option<String>,
}

impl Plan {
    pub(crate) fn refused(request: &Request, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            kind: "fox.gen.plan",
            generator: request.kind,
            name: request.name.clone(),
            mode: Mode::DryRun,
            written: false,
            command: None,
            registers: None,
            features: Vec::new(),
            files: Vec::new(),
            next_steps: Vec::new(),
            diagnostics,
        }
    }

    pub(crate) fn is_refused(&self) -> bool {
        !self.diagnostics.is_empty()
    }

    /// The plan as text: a summary line, then every diff.
    pub(crate) fn to_human(&self) -> String {
        let mut out = String::new();
        if self.is_refused() {
            let _ = writeln!(
                out,
                "fox gen {} {}: refused, nothing written.",
                self.generator.word(),
                self.name
            );
            for diagnostic in &self.diagnostics {
                let place = diagnostic
                    .file
                    .as_deref()
                    .map(|file| format!(" {file}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "error[{}]{place}: {}\n  hint: {}",
                    diagnostic.code, diagnostic.message, diagnostic.hint
                );
            }
            return out;
        }
        for file in &self.files {
            out.push_str(&file.diff);
        }
        let files = self
            .files
            .iter()
            .map(|file| format!("{} {}", file.action_word(), file.path))
            .collect::<Vec<_>>()
            .join(", ");
        if self.written {
            let _ = writeln!(
                out,
                "fox gen {} {}: wrote {files}.\nNext: {}",
                self.generator.word(),
                self.name,
                self.next_steps.join(" && ")
            );
        } else {
            let _ = writeln!(
                out,
                "fox gen {} {}: dry run, nothing written. Would {files}.\nApply with: {} --write",
                self.generator.word(),
                self.name,
                self.command.as_deref().unwrap_or_default()
            );
        }
        out
    }
}

impl PlannedFile {
    /// `create`, `modify` or `overwrite`.
    pub(crate) fn action_word(&self) -> &'static str {
        self.action.word()
    }
}

impl Action {
    fn word(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Modify => "modify",
            Self::Overwrite => "overwrite",
        }
    }
}

/// `fox gen ...` from the command line.
pub(crate) fn main(args: impl Iterator<Item = OsString>) -> ExitCode {
    let parsed = match parse(args) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("fox gen: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let root = match project_root(&parsed.project) {
        Ok(root) => root,
        Err(diagnostic) => {
            let plan = Plan::refused(&parsed.request, vec![*diagnostic]);
            return finish(&plan, parsed.json);
        }
    };
    let mut plan = plan(&root, &parsed.request);
    if parsed.write && !plan.is_refused() {
        plan = apply(&root, &parsed.request, plan, FileSystem::REAL);
    }
    finish(&plan, parsed.json)
}

/// Write `plan` (`--write`): the plan marked written, or, when writing
/// fails (`FOX-G0013`, `FOX-G0014`), a refused plan in write mode whose
/// only content is the diagnostic, as a refusal always is.
fn apply(root: &Path, request: &Request, mut plan: Plan, file_system: FileSystem) -> Plan {
    match write_with(root, &plan, file_system) {
        Ok(()) => {
            plan.mode = Mode::Write;
            plan.written = true;
            plan
        }
        Err(diagnostic) => {
            let mut refused = Plan::refused(request, vec![*diagnostic]);
            refused.mode = Mode::Write;
            refused
        }
    }
}

fn finish(plan: &Plan, json: bool) -> ExitCode {
    if json {
        match serde_json::to_string_pretty(plan) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("fox gen: {error}");
                return ExitCode::from(2);
            }
        }
    } else if plan.is_refused() {
        eprint!("{}", plan.to_human());
    } else {
        print!("{}", plan.to_human());
    }
    if plan.is_refused() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

struct Parsed {
    request: Request,
    project: PathBuf,
    write: bool,
    json: bool,
}

/// Parse the arguments after `gen`; `None` for `--help`.
fn parse(args: impl Iterator<Item = OsString>) -> Result<Option<Parsed>, String> {
    let mut args = args.map(|arg| {
        arg.into_string()
            .map_err(|arg| format!("argument {arg:?} is not UTF-8"))
    });
    let Some(kind) = args.next().transpose()? else {
        return Err("fox gen needs a generator: route, plugin or adapter".into());
    };
    if kind == "--help" || kind == "-h" {
        return Ok(None);
    }
    let kind = Kind::parse(&kind).ok_or_else(|| {
        format!("unknown generator {kind:?}; the generators are route, plugin and adapter")
    })?;
    let mut name = None;
    let mut parsed = Parsed {
        request: Request::new(kind, String::new()),
        project: PathBuf::from("."),
        write: false,
        json: false,
    };
    let mut project = None;
    while let Some(arg) = args.next().transpose()? {
        let mut value = |option: &str| {
            args.next()
                .transpose()?
                .ok_or_else(|| format!("{option} needs a value"))
        };
        match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--write" => parsed.write = true,
            "--force" => parsed.request.force = true,
            "--json" => parsed.json = true,
            "--dry-run" => {
                return Err(
                    "--dry-run is not an option: a dry run is the default; add --write to apply"
                        .into(),
                );
            }
            "--project" => {
                if project.replace(value("--project")?).is_some() {
                    return Err("--project was given twice".into());
                }
            }
            "--method" if kind == Kind::Route => {
                if parsed.request.method.replace(value("--method")?).is_some() {
                    return Err("--method was given twice".into());
                }
            }
            "--path" if kind != Kind::Adapter => {
                if parsed.request.path.replace(value("--path")?).is_some() {
                    return Err("--path was given twice".into());
                }
            }
            "--depends-on" if kind == Kind::Plugin => {
                let dependency = value("--depends-on")?;
                parsed.request.depends_on.push(dependency);
            }
            "--timeout-ms" if kind == Kind::Adapter => {
                let text = value("--timeout-ms")?;
                let millis = text
                    .parse::<u64>()
                    .map_err(|_| format!("--timeout-ms needs a whole number, got {text:?}"))?;
                if parsed.request.timeout_ms.replace(millis).is_some() {
                    return Err("--timeout-ms was given twice".into());
                }
            }
            option if option.starts_with('-') => {
                return Err(format!(
                    "unknown option {option:?} for fox gen {}",
                    kind.word()
                ));
            }
            _ if name.is_none() => name = Some(arg),
            _ => return Err(format!("unexpected argument {arg:?}; give one name")),
        }
    }
    parsed.request.name = name.ok_or_else(|| format!("fox gen {} needs a name", kind.word()))?;
    if let Some(project) = project {
        parsed.project = PathBuf::from(&project);
        parsed.request.project = Some(project);
    }
    Ok(Some(parsed))
}

/// The canonical project root, or `FOX-G0008` when it is not a directory.
pub(crate) fn project_root(project: &Path) -> Result<PathBuf, Refusal> {
    match project.canonicalize() {
        Ok(root) if root.is_dir() => Ok(root),
        _ => Err(Box::new(Diagnostic::new(
            "FOX-G0008",
            format!(
                "{} is not a directory with a project made by `fox new`",
                project.display()
            ),
        ))),
    }
}

// ----- Validation -----

/// Check a generated item's name: `FOX-G0001` or `FOX-G0002`.
pub(crate) fn validate_name(name: &str) -> Result<(), Refusal> {
    let shaped = name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && !name.contains("__")
        && !name.ends_with('_');
    if !shaped {
        let suggestion = suggest(name);
        let suggestion =
            if suggestion.is_empty() || suggestion == name || suggestion.len() > MAX_NAME_BYTES {
                String::new()
            } else {
                format!("; did you mean {suggestion:?}?")
            };
        return Err(Box::new(Diagnostic::new(
            "FOX-G0001",
            format!(
                "name {name:?} is not snake_case: a lowercase ASCII letter, then lowercase letters, digits and single `_`, at most {MAX_NAME_BYTES} bytes{suggestion}"
            ),
        )));
    }
    if KEYWORDS.contains(&name) {
        return Err(Box::new(Diagnostic::new(
            "FOX-G0002",
            format!("name {name:?} is a Rust keyword, so it cannot name a module"),
        )));
    }
    if MODULE_LISTS.contains(&name) {
        return Err(Box::new(Diagnostic::new(
            "FOX-G0002",
            format!(
                "name {name:?} is one of the module lists fox gen writes (routes, plugins, adapters): `{name}::{name}` fails clippy's module_inception, and `routes::plugins` reads as the wrong kind"
            ),
        )));
    }
    if RESERVED.contains(&name) {
        return Err(Box::new(Diagnostic::new(
            "FOX-G0002",
            format!(
                "name {name:?} is the name of a crate the generated code uses, so a module with that name would shadow it"
            ),
        )));
    }
    Ok(())
}

/// A snake_case form of `name`, for the error message.
fn suggest(name: &str) -> String {
    let mut out = String::new();
    for character in name.chars() {
        if character.is_ascii_uppercase() && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        match character {
            'A'..='Z' | 'a'..='z' | '0'..='9' => out.push(character.to_ascii_lowercase()),
            _ if !out.is_empty() && !out.ends_with('_') => out.push('_'),
            _ => {}
        }
    }
    let out = out.trim_matches('_').to_owned();
    out.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_')
        .to_owned()
}

/// `FOX-G0004` unless `method` is one of [`METHODS`].
pub(crate) fn validate_method(method: &str) -> Result<(), Refusal> {
    if METHODS.contains(&method) {
        return Ok(());
    }
    let upper = method.to_ascii_uppercase();
    let hint = if METHODS.contains(&upper.as_str()) {
        format!("; write it in capitals: {upper}")
    } else {
        String::new()
    };
    Err(Box::new(Diagnostic::new(
        "FOX-G0004",
        format!(
            "method {method:?} is not one of {}{hint}",
            METHODS.join(", ")
        ),
    )))
}

/// The parameter names of a valid route path, or `FOX-G0005`.
pub(crate) fn validate_path(path: &str) -> Result<Vec<String>, Refusal> {
    let invalid = |why: &str| -> Refusal {
        Box::new(Diagnostic::new(
            "FOX-G0005",
            format!("path {path:?} is not a route path fox gen accepts: {why}"),
        ))
    };
    if !path.starts_with('/') {
        return Err(invalid("it must start with `/`"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(invalid(&format!(
            "it is longer than {MAX_PATH_BYTES} bytes"
        )));
    }
    if path == "/" {
        return Ok(Vec::new());
    }
    if path.ends_with('/') {
        return Err(invalid("it must not end with `/`"));
    }
    let mut params: Vec<String> = Vec::new();
    for segment in path[1..].split('/') {
        if segment.is_empty() {
            return Err(invalid("it has an empty segment (`//`)"));
        }
        if let Some(param) = segment.strip_prefix(':') {
            let ok = param.len() <= MAX_PARAM_BYTES
                && param
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_')
                && param
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
            if !ok {
                return Err(invalid(&format!(
                    "parameter {segment:?} must be `:` and a snake_case name of at most {MAX_PARAM_BYTES} bytes"
                )));
            }
            if params.iter().any(|existing| existing == param) {
                return Err(invalid(&format!("parameter {segment:?} appears twice")));
            }
            params.push(param.to_owned());
        } else if !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
        {
            return Err(invalid(&format!(
                "segment {segment:?} may only hold A-Z, a-z, 0-9, `.`, `_`, `~` and `-`, or be a `:param`"
            )));
        }
    }
    Ok(params)
}

/// The route shape Fox's router compares: two routes conflict when the
/// method is the same and every segment is the same literal or both are
/// parameters.
fn route_shape(path: &str) -> Vec<Option<&str>> {
    path.split('/')
        .map(|segment| (!segment.starts_with(':')).then_some(segment))
        .collect()
}

fn kebab(name: &str) -> String {
    name.replace('_', "-")
}

fn camel(name: &str) -> String {
    name.split('_')
        .map(|part| {
            let mut characters = part.chars();
            characters.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + characters.as_str()
            })
        })
        .collect()
}

// ----- Planning -----

/// Plan a generation without writing anything. A refused plan has
/// diagnostics and no files.
pub(crate) fn plan(root: &Path, request: &Request) -> Plan {
    match build(root, request) {
        Ok(plan) => plan,
        Err(diagnostics) => Plan::refused(request, diagnostics),
    }
}

/// The validated options of a request.
struct Resolved {
    method: String,
    path: String,
    params: Vec<String>,
    depends_on: Vec<String>,
    timeout_ms: u64,
}

fn resolve(request: &Request) -> Result<Resolved, Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    if let Err(diagnostic) = validate_name(&request.name) {
        diagnostics.push(*diagnostic);
    }
    let method = request.method.clone().unwrap_or_else(|| "GET".into());
    if let Err(diagnostic) = validate_method(&method) {
        diagnostics.push(*diagnostic);
    }
    let path = request
        .path
        .clone()
        .unwrap_or_else(|| format!("/{}", kebab(&request.name)));
    let params = match validate_path(&path) {
        Ok(params) => params,
        Err(diagnostic) => {
            diagnostics.push(*diagnostic);
            Vec::new()
        }
    };
    if request.kind == Kind::Plugin && !params.is_empty() {
        diagnostics.push(Diagnostic::new(
            "FOX-G0005",
            format!("path {path:?} has parameters; a plugin's generated route takes none"),
        ));
    }
    let timeout_ms = request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if !(1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        diagnostics.push(Diagnostic::new(
            "FOX-G0012",
            format!(
                "--timeout-ms must be between 1 and {MAX_TIMEOUT_MS}, got {timeout_ms}: the health endpoints fox gen mounts use HealthConfig::default(), whose total_timeout of 5 s caps every health check"
            ),
        ));
    }
    if request.depends_on.len() > MAX_DEPENDENCIES {
        diagnostics.push(Diagnostic::new(
            "FOX-G0012",
            format!("--depends-on is given more than {MAX_DEPENDENCIES} times"),
        ));
    }
    let mut depends_on: Vec<String> = Vec::new();
    for dependency in &request.depends_on {
        if let Err(mut diagnostic) = validate_name(dependency) {
            diagnostic.message = format!("--depends-on: {}", diagnostic.message);
            diagnostics.push(*diagnostic);
        } else if depends_on.contains(dependency) {
            diagnostics.push(Diagnostic::new(
                "FOX-G0012",
                format!("--depends-on {dependency} is given twice"),
            ));
        } else if *dependency == request.name {
            diagnostics.push(Diagnostic::new(
                "FOX-G0007",
                format!("plugin {} cannot depend on itself", request.name),
            ));
        } else {
            depends_on.push(dependency.clone());
        }
    }
    if diagnostics.is_empty() {
        Ok(Resolved {
            method,
            path,
            params,
            depends_on,
            timeout_ms,
        })
    } else {
        Err(diagnostics)
    }
}

/// The canonical command for a request, every option explicit (the
/// project too, when one was named), each value quoted for a POSIX shell
/// when it needs it.
fn command(request: &Request, resolved: &Resolved) -> String {
    let mut command = format!("fox gen {} {}", request.kind.word(), quote(&request.name));
    match request.kind {
        Kind::Route => {
            let _ = write!(
                command,
                " --method {} --path {}",
                quote(&resolved.method),
                quote(&resolved.path)
            );
        }
        Kind::Plugin => {
            let _ = write!(command, " --path {}", quote(&resolved.path));
            for dependency in &resolved.depends_on {
                let _ = write!(command, " --depends-on {}", quote(dependency));
            }
        }
        Kind::Adapter => {
            let _ = write!(command, " --timeout-ms {}", resolved.timeout_ms);
        }
    }
    if let Some(project) = &request.project {
        let _ = write!(command, " --project {}", quote(project));
    }
    if request.force {
        command.push_str(" --force");
    }
    command
}

/// `text` as one POSIX shell word: unchanged when it has only characters
/// no shell treats specially, otherwise in single quotes.
pub(crate) fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=,@+%".contains(c);
    if !text.is_empty() && !text.starts_with('-') && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The project files a plan reads and changes, loaded and confined.
struct Project<'a> {
    root: &'a Path,
}

impl Project<'_> {
    /// The file at `relative` (`/`-separated, no `..`), checked to stay
    /// inside the root: no symbolic link on the way, none as the file.
    /// `None` when it does not exist.
    fn read(&self, relative: &str) -> Result<Option<String>, Refusal> {
        let path = self.confined(relative)?;
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Box::new(
                Diagnostic::new("FOX-G0008", format!("cannot read {relative}: {error}"))
                    .in_file(relative),
            )),
        }
    }

    fn exists(&self, relative: &str) -> Result<bool, Refusal> {
        let path = self.confined(relative)?;
        Ok(fs::symlink_metadata(path).is_ok())
    }

    /// `root/relative`, refusing any symbolic link from the root down.
    fn confined(&self, relative: &str) -> Result<PathBuf, Refusal> {
        confined(self.root, relative)
    }
}

/// `root/relative`, refusing `..`, absolute paths and any symbolic link
/// from the root down to it (`FOX-G0011`).
fn confined(root: &Path, relative: &str) -> Result<PathBuf, Refusal> {
    let outside =
        |why: String| -> Refusal { Box::new(Diagnostic::new("FOX-G0011", why).in_file(relative)) };
    let given = Path::new(relative);
    if !given
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(outside(format!(
            "{relative} is not a plain path inside the project"
        )));
    }
    let mut path = root.to_path_buf();
    for part in given.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(outside(format!(
                    "{} is a symbolic link; fox gen writes only real files and directories inside the project root {}",
                    path.strip_prefix(root).unwrap_or(&path).display(),
                    root.display()
                )));
            }
            Ok(_) => {}
            // Nothing below a missing component exists either.
            Err(_) => return Ok(root.join(given)),
        }
    }
    Ok(path)
}

fn build(root: &Path, request: &Request) -> Result<Plan, Vec<Diagnostic>> {
    let resolved = resolve(request)?;
    let project = Project { root };
    let one = |diagnostic: Refusal| vec![*diagnostic];
    let just = |diagnostic: Diagnostic| vec![diagnostic];
    let kind = request.kind;
    let name = request.name.as_str();
    let module = kind.module();

    let manifest = project.read("Cargo.toml").map_err(one)?.ok_or_else(|| {
        just(Diagnostic::new(
            "FOX-G0008",
            format!(
                "{} has no Cargo.toml; run fox gen in a project made by `fox new`, or pass --project",
                root.display()
            ),
        ))
    })?;
    let library = project.read("src/lib.rs").map_err(one)?.ok_or_else(|| {
        just(Diagnostic::new(
            "FOX-G0008",
            "the project has no src/lib.rs; fox gen adds to the `pub fn app(config: ServerConfig)` that `fox new` writes there",
        )
        .in_file("src/lib.rs"))
    })?;
    if !library.contains("pub fn app(") {
        return Err(just(
            Diagnostic::new(
                "FOX-G0008",
                "src/lib.rs has no `pub fn app(`; fox gen registers on the app built by `pub fn app(config: ServerConfig)`, as `fox new` writes it",
            )
            .in_file("src/lib.rs"),
        ));
    }

    let mut diagnostics = Vec::new();
    let mut files: Vec<PlannedFile> = Vec::new();

    // The module file.
    let module_path = format!("src/{module}/{name}.rs");
    let module_exists = project.exists(&module_path).map_err(one)?;
    if module_exists && !request.force {
        diagnostics.push(
            Diagnostic::new(
                "FOX-G0003",
                format!(
                    "{module_path} already exists, so {module}::{name} is taken; nothing was written"
                ),
            )
            .in_file(&module_path),
        );
    }
    if kind == Kind::Plugin {
        let registered = registrations(&library);
        for dependency in &resolved.depends_on {
            let line = format!("let app = plugins::{dependency}::register(app)?;");
            let exists = project
                .exists(&format!("src/plugins/{dependency}.rs"))
                .map_err(one)?;
            if !exists || !registered.contains(&line) {
                diagnostics.push(
                    Diagnostic::new(
                        "FOX-G0007",
                        format!(
                            "--depends-on {dependency}: no plugin made by `fox gen plugin {dependency}` is registered in src/lib.rs (src/plugins/{dependency}.rs and `let app = plugins::{dependency}::register(app)?;` above `{REGISTER_MARKER}`); generate it first"
                        ),
                    )
                    .in_file("src/lib.rs"),
                );
            }
        }
    }
    if kind != Kind::Adapter {
        let method = if kind == Kind::Route {
            resolved.method.as_str()
        } else {
            "GET"
        };
        let skip = module_exists.then_some(module_path.as_str());
        if let Some((file, existing)) = route_taken(root, method, &resolved.path, skip) {
            diagnostics.push(
                Diagnostic::new(
                    "FOX-G0006",
                    format!(
                        "{method} {} conflicts with {method} {existing}, already registered in {file}",
                        resolved.path
                    ),
                )
                .in_file(file),
            );
        }
    }
    let mounts_health = mounts_health(&library);
    let health_paths = [HEALTH_LIVENESS, HEALTH_READINESS];
    if kind == Kind::Adapter && !mounts_health {
        for path in health_paths {
            if let Some((file, existing)) = route_taken(root, "GET", path, None) {
                diagnostics.push(
                    Diagnostic::new(
                        "FOX-G0006",
                        format!(
                            "the adapter mounts the health endpoints, and GET {path} conflicts with GET {existing}, already registered in {file}"
                        ),
                    )
                    .in_file(file),
                );
            }
        }
    }
    if kind != Kind::Adapter && mounts_health {
        let method = if kind == Kind::Route {
            resolved.method.as_str()
        } else {
            "GET"
        };
        for path in health_paths {
            if method == "GET" && route_shape(path) == route_shape(&resolved.path) {
                diagnostics.push(
                    Diagnostic::new(
                        "FOX-G0006",
                        format!(
                            "GET {} conflicts with the health endpoint GET {path}, mounted in src/lib.rs",
                            resolved.path
                        ),
                    )
                    .in_file("src/lib.rs"),
                );
            }
        }
    }
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let module_content = match kind {
        Kind::Route => route_module(name, &resolved),
        Kind::Plugin => plugin_module(name, &resolved),
        Kind::Adapter => adapter_module(name, &resolved),
    };
    let module_original = if module_exists {
        project.read(&module_path).map_err(one)?
    } else {
        None
    };
    if module_original.as_deref() != Some(module_content.as_str()) {
        files.push(PlannedFile::new(
            &module_path,
            if module_exists {
                Action::Overwrite
            } else {
                Action::Create
            },
            module_original,
            module_content,
        ));
    }

    // The module list: src/<module>.rs.
    let list_path = format!("src/{module}.rs");
    let declaration = format!("pub mod {name};");
    match project.read(&list_path).map_err(one)? {
        Some(list) => {
            let changed = insert_module(&list, &list_path, name).map_err(one)?;
            if changed != list {
                files.push(PlannedFile::new(
                    &list_path,
                    Action::Modify,
                    Some(list),
                    changed,
                ));
            }
        }
        None => {
            if project
                .exists(&format!("src/{module}/mod.rs"))
                .map_err(one)?
            {
                return Err(just(
                    Diagnostic::new(
                        "FOX-G0009",
                        format!(
                            "src/{module}/mod.rs exists; fox gen keeps the list of {module} in src/{module}.rs. Move its content to src/{module}.rs and add the line `{MODULES_MARKER}` below its `pub mod` lines"
                        ),
                    )
                    .in_file(format!("src/{module}/mod.rs")),
                ));
            }
            let content = format!(
                "//! The {module} made by `fox gen {word}`; each module has a `register` function\n//! that `src/lib.rs` calls.\n\n{declaration}\n{MODULES_MARKER} (`fox gen {word}` adds `pub mod` lines above this line)\n",
                word = kind.word()
            );
            files.push(PlannedFile::new(&list_path, Action::Create, None, content));
        }
    }

    // src/lib.rs: the module and the registration.
    let mut changed_library = insert_module(&library, "src/lib.rs", module).map_err(one)?;
    let registration = format!("let app = {module}::{name}::register(app)?;");
    changed_library =
        insert_registration(&changed_library, "src/lib.rs", &registration).map_err(one)?;
    if kind == Kind::Adapter && !mounts_health {
        changed_library =
            insert_registration(&changed_library, "src/lib.rs", HEALTH_LINE).map_err(one)?;
    }
    if changed_library != library {
        files.push(PlannedFile::new(
            "src/lib.rs",
            Action::Modify,
            Some(library),
            changed_library,
        ));
    }

    // Cargo.toml: features and test dependencies.
    let mut changed_manifest = enable_features(&manifest, kind.features()).map_err(one)?;
    if kind.needs_test_dependencies() {
        changed_manifest =
            add_dev_dependencies(&changed_manifest, &TEST_DEPENDENCIES).map_err(one)?;
    }
    if changed_manifest != manifest {
        files.push(PlannedFile::new(
            "Cargo.toml",
            Action::Modify,
            Some(manifest),
            changed_manifest,
        ));
    }

    files.sort_by(|left, right| left.path.cmp(&right.path));
    let registers = match kind {
        Kind::Route => Registers {
            module: format!("{module}::{name}"),
            method: Some(resolved.method.clone()),
            path: Some(resolved.path.clone()),
            ..Registers::default()
        },
        Kind::Plugin => Registers {
            module: format!("{module}::{name}"),
            method: Some("GET".into()),
            path: Some(resolved.path.clone()),
            plugin: Some(kebab(name)),
            ..Registers::default()
        },
        Kind::Adapter => Registers {
            module: format!("{module}::{name}"),
            health_check: Some(name.to_owned()),
            ..Registers::default()
        },
    };
    Ok(Plan {
        format_version: FORMAT_VERSION,
        kind: "fox.gen.plan",
        generator: kind,
        name: name.to_owned(),
        mode: Mode::DryRun,
        written: false,
        command: Some(command(request, &resolved)),
        registers: Some(registers),
        features: kind.features().to_vec(),
        files,
        next_steps: [
            "cargo fmt --check",
            "cargo clippy --all-targets -- -D warnings",
            "cargo test",
            "fox inspect",
        ]
        .map(String::from)
        .to_vec(),
        diagnostics: Vec::new(),
    })
}

impl PlannedFile {
    fn new(path: &str, action: Action, original: Option<String>, content: String) -> Self {
        Self {
            path: path.to_owned(),
            action,
            diff: unified_diff(path, original.as_deref(), &content),
            content,
            original,
        }
    }
}

/// The single line of `text` that starts with `marker` (after
/// indentation): its index and indentation, or `FOX-G0009`.
fn marker_line<'a>(
    lines: &[&'a str],
    file: &str,
    marker: &str,
    expected: &str,
) -> Result<(usize, &'a str), Refusal> {
    let found: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with(marker))
        .map(|(index, _)| index)
        .collect();
    match found.as_slice() {
        [index] => {
            let line = lines[*index];
            Ok((*index, &line[..line.len() - line.trim_start().len()]))
        }
        [] => Err(Box::new(Diagnostic::new(
            "FOX-G0009",
            format!(
                "{file} has no `{marker}` line, so fox gen does not know where to add code; add the line `{marker}` {expected}"
            ),
        )
        .in_file(file))),
        _ => Err(Box::new(Diagnostic::new(
            "FOX-G0009",
            format!(
                "{file} has {} `{marker}` lines; keep exactly one, {expected}",
                found.len()
            ),
        )
        .in_file(file))),
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n')
        .map(|line| line.strip_suffix('\n').unwrap_or(line))
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// Rebuild `text` with `line` inserted at `index` (0-based line number),
/// keeping its line endings.
fn insert_line(text: &str, index: usize, line: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + line.len() + 2);
    let mut pieces = text.split_inclusive('\n');
    for _ in 0..index {
        if let Some(piece) = pieces.next() {
            out.push_str(piece);
        }
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(newline);
    }
    out.push_str(line);
    out.push_str(newline);
    for piece in pieces {
        out.push_str(piece);
    }
    out
}

/// Add `pub mod <name>;` above the modules marker of `text`, among the
/// `pub mod` lines just above it in byte order (as rustfmt sorts them), unless
/// the file already declares it.
fn insert_module(text: &str, file: &str, name: &str) -> Result<String, Refusal> {
    let lines = split_lines(text);
    let declaration = format!("pub mod {name};");
    let (marker, indent) = marker_line(
        &lines,
        file,
        MODULES_MARKER,
        "on its own line where `pub mod` declarations go (after the `use` lines)",
    )?;
    if code_lines(text)
        .iter()
        .any(|line| declared_module(line) == Some(name))
    {
        return Ok(text.to_owned());
    }
    let code = strip_comments(text);
    let code = split_lines(&code);
    let mut at = marker;
    while at > 0 {
        let Some(existing) = declared_module(code[at - 1]) else {
            break;
        };
        if existing <= name {
            break;
        }
        at -= 1;
    }
    Ok(insert_line(text, at, &format!("{indent}{declaration}")))
}

/// The module a line declares, with any visibility: `mod x;`,
/// `pub mod x;`, `pub(crate) mod x;`, or the start of an inline `mod x {`.
fn declared_module(line: &str) -> Option<&str> {
    let mut rest = line.trim();
    if let Some(after) = rest.strip_prefix("pub") {
        let after = match after.strip_prefix('(') {
            Some(inside) => inside.split_once(')')?.1,
            None => after,
        };
        if !after.starts_with(char::is_whitespace) {
            return None;
        }
        rest = after.trim_start();
    }
    let rest = rest.strip_prefix("mod ")?.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    let tail = tail.trim_start();
    (!name.is_empty() && (tail.starts_with(';') || tail.starts_with('{'))).then_some(name)
}

/// `text` with every comment blanked out as Rust lexes it: `//` to the end
/// of the line, and `/* ... */` anywhere in a line, nested. String, raw
/// string, byte string and character literals are kept, so `"/*"` in a
/// string is not a comment. Line breaks are kept, so line `n` of the result
/// is line `n` of `text`.
fn strip_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    // Blank `text[from..to]`, keeping line breaks.
    let blank = |out: &mut String, from: usize, to: usize| {
        out.extend(
            text[from..to]
                .chars()
                .map(|c| if c == '\n' || c == '\r' { c } else { ' ' }),
        );
    };
    while at < bytes.len() {
        let rest = &text[at..];
        if rest.starts_with("//") {
            let end = rest.find('\n').map_or(text.len(), |offset| at + offset);
            blank(&mut out, at, end);
            at = end;
        } else if rest.starts_with("/*") {
            let mut depth = 0usize;
            let mut cursor = at;
            while cursor < bytes.len() {
                if text[cursor..].starts_with("/*") {
                    depth += 1;
                    cursor += 2;
                } else if text[cursor..].starts_with("*/") {
                    depth -= 1;
                    cursor += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    cursor += text[cursor..].chars().next().map_or(1, char::len_utf8);
                }
            }
            blank(&mut out, at, cursor);
            at = cursor;
        } else if let Some(end) = literal_end(text, at) {
            out.push_str(&text[at..end]);
            at = end;
        } else {
            let length = rest.chars().next().map_or(1, char::len_utf8);
            out.push_str(&rest[..length]);
            at += length;
        }
    }
    out
}

/// The end of a string, raw string, byte string or character literal
/// starting at `at`, if one starts there (not a lifetime).
fn literal_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let identifier = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    if at > 0 && identifier(bytes[at - 1]) {
        // The `r` of `br"..."` or part of a name such as `for`.
        return None;
    }
    let mut cursor = at;
    if bytes.get(cursor) == Some(&b'b') || bytes.get(cursor) == Some(&b'c') {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'r') {
        let mut hashes = 0;
        cursor += 1;
        while bytes.get(cursor) == Some(&b'#') {
            hashes += 1;
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'"') {
            return None;
        }
        let close = format!("\"{}", "#".repeat(hashes));
        let end = text[cursor + 1..].find(&close)?;
        return Some(cursor + 1 + end + close.len());
    }
    match bytes.get(cursor)? {
        b'"' => {
            let mut position = cursor + 1;
            while position < bytes.len() {
                match bytes[position] {
                    b'\\' => position += 2,
                    b'"' => return Some(position + 1),
                    _ => position += 1,
                }
            }
            Some(bytes.len())
        }
        b'\'' => {
            // A character literal: 'x', '\n', '\u{..}'; else a lifetime.
            let inner = &text[cursor + 1..];
            let length = if inner.starts_with("\\u{") {
                inner.find('}')? + 1
            } else if let Some(escaped) = inner.strip_prefix('\\') {
                1 + escaped.chars().next()?.len_utf8()
            } else {
                inner.chars().next()?.len_utf8()
            };
            (inner.as_bytes().get(length) == Some(&b'\'')).then_some(cursor + 2 + length)
        }
        _ => None,
    }
}

/// The non-empty lines of `text` without comments, trimmed.
fn code_lines(text: &str) -> Vec<String> {
    strip_comments(text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The statements of `pub fn app` above the register marker of a
/// `src/lib.rs`, trimmed, without comments: where `fox gen` puts the
/// registration lines.
fn registrations(library: &str) -> Vec<String> {
    let lines = split_lines(library);
    let Some(marker) = lines
        .iter()
        .position(|line| line.trim_start().starts_with(REGISTER_MARKER))
    else {
        return Vec::new();
    };
    let start = lines[..marker]
        .iter()
        .rposition(|line| line.trim_start().starts_with("pub fn app("))
        .unwrap_or(0);
    let code = strip_comments(library);
    split_lines(&code)[start..marker]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether `src/lib.rs` already mounts the health endpoints: the line
/// `fox gen adapter` adds, or a `health_endpoints(` call outside comments.
fn mounts_health(library: &str) -> bool {
    strip_comments(library).contains("health_endpoints(")
}

/// Add `line` above the register marker of `text`, unless it is there.
fn insert_registration(text: &str, file: &str, line: &str) -> Result<String, Refusal> {
    let lines = split_lines(text);
    let (marker, indent) = marker_line(
        &lines,
        file,
        REGISTER_MARKER,
        "inside `pub fn app`, after the last `let app = ...;` statement and before `Ok(app)`",
    )?;
    if registrations(text).iter().any(|existing| existing == line) {
        return Ok(text.to_owned());
    }
    Ok(insert_line(text, marker, &format!("{indent}{line}")))
}

/// A manifest table header, as TOML reads it: the dotted key path with
/// quotes removed, and whether it is an array of tables (`[[...]]`).
#[derive(Debug, PartialEq, Eq)]
struct Header {
    keys: Vec<String>,
    array: bool,
}

/// The header on `line`, if it is one (it starts with `[`): `Ok` with its
/// keys, ignoring spaces inside the brackets, quotes around keys and a
/// trailing comment; `Err` for a header this parser does not read safely
/// (escapes in a quoted key, anything after it but a comment).
fn header(line: &str) -> Option<Result<Header, ()>> {
    let line = line.trim();
    let rest = line.strip_prefix('[')?;
    Some((|| {
        let (array, mut rest) = match rest.strip_prefix('[') {
            Some(inner) => (true, inner),
            None => (false, rest),
        };
        let mut keys = Vec::new();
        loop {
            rest = rest.trim_start();
            let (key, after) = match rest.as_bytes().first().ok_or(())? {
                b'"' | b'\'' => {
                    let end = toml_string_end(rest, 0).ok_or(())?;
                    let key = &rest[1..end - 1];
                    if key.contains('\\') {
                        return Err(());
                    }
                    (key.to_owned(), &rest[end..])
                }
                _ => {
                    let end = rest
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                        .unwrap_or(rest.len());
                    if end == 0 {
                        return Err(());
                    }
                    (rest[..end].to_owned(), &rest[end..])
                }
            };
            keys.push(key);
            rest = after.trim_start();
            if let Some(next) = rest.strip_prefix('.') {
                rest = next;
                continue;
            }
            rest = rest
                .strip_prefix(if array { "]]" } else { "]" })
                .ok_or(())?;
            break;
        }
        let rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with('#') {
            Ok(Header { keys, array })
        } else {
            Err(())
        }
    })())
}

/// The line range `[start, end)` of the table `[<keys>]` in a manifest's
/// lines, if any; `FOX-G0010` when a header cannot be read safely or a
/// table is given twice, so nothing is appended next to a table missed.
fn table(lines: &[&str], keys: &[&str]) -> Result<Option<(usize, usize)>, Refusal> {
    let unreadable = |why: String| -> Refusal {
        Box::new(
            Diagnostic::new(
                "FOX-G0010",
                format!("Cargo.toml: {why}; fox gen edits only manifests whose table headers it reads safely. Edit Cargo.toml yourself or simplify the header, and run fox gen again"),
            )
            .in_file("Cargo.toml"),
        )
    };
    let mut found = None;
    let mut seen: Vec<Vec<String>> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        match header(line) {
            None => {}
            Some(Err(())) => {
                return Err(unreadable(format!(
                    "line {} looks like a table header that fox gen cannot read: {}",
                    index + 1,
                    line.trim()
                )));
            }
            Some(Ok(parsed)) if !parsed.array => {
                if seen.contains(&parsed.keys) {
                    return Err(unreadable(format!(
                        "the table [{}] is given twice",
                        parsed.keys.join(".")
                    )));
                }
                if parsed.keys == keys {
                    found = Some(index);
                }
                seen.push(parsed.keys);
            }
            Some(Ok(_)) => {}
        }
    }
    Ok(found.map(|start| {
        let end = lines[start + 1..]
            .iter()
            .position(|line| header(line).is_some())
            .map_or(lines.len(), |offset| start + 1 + offset);
        (start, end)
    }))
}

/// Whether some header of the manifest starts with the keys `prefix` and is
/// longer, such as `[dev-dependencies.http]` for `dev-dependencies`, `http`.
fn has_subtable(lines: &[&str], prefix: &[&str]) -> bool {
    lines.iter().any(|line| {
        matches!(header(line), Some(Ok(parsed)) if parsed.keys.len() >= prefix.len()
            && parsed.keys.iter().zip(prefix).all(|(key, want)| key == want))
    })
}

/// Whether a manifest line sets the key `key` (`key = ...` or `"key" = ...`).
fn sets_key(line: &str, key: &str) -> bool {
    let line = line.trim_start();
    let rest = line
        .strip_prefix(key)
        .or_else(|| line.strip_prefix(&format!("\"{key}\"")));
    rest.is_some_and(|rest| rest.trim_start().starts_with('='))
}

/// Enable `features` on the `fox-framework` dependency of a manifest.
fn enable_features(manifest: &str, features: &[&str]) -> Result<String, Refusal> {
    if features.is_empty() {
        return Ok(manifest.to_owned());
    }
    let wanted = features
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let unsupported = |why: &str| -> Refusal {
        Box::new(Diagnostic::new(
            "FOX-G0010",
            format!(
                "Cargo.toml: {why}. fox gen edits only a one-line `fox-framework = \"<version>\"` or `fox-framework = {{ ... }}` in [dependencies]; enable the features yourself (add `features = [{wanted}]` to the fox-framework dependency) and run fox gen again"
            ),
        )
        .in_file("Cargo.toml"))
    };
    let lines = split_lines(manifest);
    if has_subtable(&lines, &["dependencies", "fox-framework"]) {
        return Err(unsupported(
            "the fox-framework dependency is a [dependencies.fox-framework] table",
        ));
    }
    let (start, end) = table(&lines, &["dependencies"])?
        .ok_or_else(|| unsupported("there is no [dependencies]"))?;
    let found: Vec<usize> = (start + 1..end)
        .filter(|&index| sets_key(lines[index], "fox-framework"))
        .collect();
    let [index] = found.as_slice() else {
        return Err(unsupported(
            "[dependencies] does not have exactly one fox-framework line",
        ));
    };
    let line = lines[*index];
    let (key, value) = line.split_once('=').expect("sets_key found `=`");
    let value = value.trim();
    let new_value = if value.starts_with(['"', '\'']) {
        // A version string, copied unchanged with any escapes.
        if toml_string_end(value, 0) != Some(value.len()) {
            return Err(unsupported(
                "the fox-framework version is not one string on the line",
            ));
        }
        format!("{{ version = {value}, features = [{wanted}] }}")
    } else if let Some(inner) = value
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        let entries = inline_entries(inner).ok_or_else(|| {
            unsupported("the fox-framework inline table has a form fox gen does not edit (a dotted key, a multi-line string, a nested value or a comment)")
        })?;
        let found: Vec<&InlineEntry> = entries
            .iter()
            .filter(|entry| entry.key == "features")
            .collect();
        match found.as_slice() {
            [] => format!("{{ {}, features = [{wanted}] }}", inner.trim()),
            [entry] => {
                let value = &inner[entry.value.clone()];
                let list = value
                    .strip_prefix('[')
                    .and_then(|rest| rest.strip_suffix(']'))
                    .ok_or_else(|| unsupported("its features are not a `[...]` list"))?;
                let mut existing: Vec<String> = Vec::new();
                for item in list.split(',') {
                    let item = item.trim();
                    if item.is_empty() {
                        continue;
                    }
                    let feature = item
                        .strip_prefix('"')
                        .and_then(|rest| rest.strip_suffix('"'))
                        .or_else(|| {
                            item.strip_prefix('\'')
                                .and_then(|rest| rest.strip_suffix('\''))
                        })
                        .filter(|feature| !feature.contains(['"', '\'', '\\']))
                        .ok_or_else(|| unsupported("its features are not plain strings"))?;
                    existing.push(feature.to_owned());
                }
                let missing: Vec<&&str> = features
                    .iter()
                    .filter(|feature| !existing.iter().any(|known| known == **feature))
                    .collect();
                if missing.is_empty() {
                    return Ok(manifest.to_owned());
                }
                existing.extend(missing.into_iter().map(|feature| (*feature).to_owned()));
                let rendered = existing
                    .iter()
                    .map(|feature| format!("\"{feature}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{{{}[{rendered}]{}}}",
                    &inner[..entry.value.start],
                    &inner[entry.value.end..]
                )
            }
            _ => return Err(unsupported("its features key is given more than once")),
        }
    } else {
        return Err(unsupported(
            "the fox-framework value is neither a version string nor an inline table on one line",
        ));
    };
    let replaced = format!("{}= {new_value}", key);
    let mut out = String::with_capacity(manifest.len() + 32);
    for (number, piece) in manifest.split_inclusive('\n').enumerate() {
        if number == *index {
            out.push_str(&replaced);
            let ending = &piece[piece.trim_end_matches(['\r', '\n']).len()..];
            out.push_str(ending);
        } else {
            out.push_str(piece);
        }
    }
    Ok(out)
}

/// The end, past the closing quote, of the one-line TOML string starting
/// at `at`: a basic string (`"..."`, with `\` escapes) or a literal one
/// (`'...'`). `None` for a multi-line string or one not closed on the line.
fn toml_string_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at)?;
    if text[at..].starts_with("\"\"\"") || text[at..].starts_with("'''") {
        return None;
    }
    let mut cursor = at + 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\n' => return None,
            b'\\' if quote == b'"' => cursor += 2,
            byte if byte == quote => return Some(cursor + 1),
            _ => cursor += 1,
        }
    }
    None
}

/// One `key = value` of a TOML inline table: the key without quotes and
/// the byte range of the value inside the table.
struct InlineEntry {
    key: String,
    value: std::ops::Range<usize>,
}

/// The entries of the inside of a one-line TOML inline table, or `None`
/// for a form not edited safely here: dotted keys, escapes in strings,
/// nested tables or arrays, or anything malformed.
fn inline_entries(inner: &str) -> Option<Vec<InlineEntry>> {
    let bytes = inner.as_bytes();
    let skip = |mut at: usize| {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        at
    };
    // The end of a quoted string starting at `at`, past its closing quote.
    let quoted = |at: usize| toml_string_end(inner, at);
    let mut entries = Vec::new();
    let mut at = skip(0);
    while at < bytes.len() {
        let (key, after_key) = match bytes[at] {
            b'"' | b'\'' => {
                let end = quoted(at)?;
                (inner[at + 1..end - 1].to_owned(), end)
            }
            _ => {
                let end = inner[at..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .map_or(inner.len(), |offset| at + offset);
                (inner[at..end].to_owned(), end)
            }
        };
        if key.is_empty() {
            return None;
        }
        at = skip(after_key);
        if bytes.get(at) != Some(&b'=') {
            // A dotted key or a missing `=`.
            return None;
        }
        let start = skip(at + 1);
        let end = match *bytes.get(start)? {
            b'"' | b'\'' => quoted(start)?,
            b'{' => return None,
            b'[' => {
                let mut cursor = start + 1;
                loop {
                    match *bytes.get(cursor)? {
                        b']' => break cursor + 1,
                        b'[' | b'{' => return None,
                        b'"' | b'\'' => cursor = quoted(cursor)?,
                        _ => cursor += 1,
                    }
                }
            }
            _ => inner[start..]
                .find([',', ' ', '\t', '#'])
                .map_or(inner.len(), |offset| start + offset),
        };
        if end == start {
            return None;
        }
        entries.push(InlineEntry {
            key,
            value: start..end,
        });
        at = skip(end);
        match bytes.get(at) {
            None => {}
            Some(b',') => at = skip(at + 1),
            Some(_) => return None,
        }
    }
    Some(entries)
}

/// Whether a manifest line declares the key `key`, as `key = ...` or as a
/// dotted key such as `key.workspace = true` (bare or quoted).
fn declares_key(line: &str, key: &str) -> bool {
    let line = line.trim_start();
    let rest = line
        .strip_prefix(key)
        .or_else(|| line.strip_prefix(&format!("\"{key}\"")));
    rest.is_some_and(|rest| {
        let rest = rest.trim_start();
        rest.starts_with('=') || rest.starts_with('.')
    })
}

/// Add the `dependencies` missing from `[dev-dependencies]`, right after its
/// header, or append the table.
fn add_dev_dependencies(manifest: &str, dependencies: &[(&str, &str)]) -> Result<String, Refusal> {
    let lines = split_lines(manifest);
    let range = table(&lines, &["dev-dependencies"])?;
    let declared = |name: &str| {
        // `name = ...`, `name.workspace = true` and the quoted forms in
        // [dev-dependencies], or a `[dev-dependencies.name]` table.
        let in_table = range.is_some_and(|(start, end)| {
            (start + 1..end).any(|index| declares_key(lines[index], name))
        });
        in_table || has_subtable(&lines, &["dev-dependencies", name])
    };
    let missing: Vec<String> = dependencies
        .iter()
        .filter(|(name, _)| !declared(name))
        .map(|(name, requirement)| format!("{name} = {requirement}"))
        .collect();
    if missing.is_empty() {
        return Ok(manifest.to_owned());
    }
    Ok(match range {
        Some((start, _)) => {
            let mut out = manifest.to_owned();
            for (offset, line) in missing.iter().enumerate() {
                out = insert_line(&out, start + 1 + offset, line);
            }
            out
        }
        None => {
            let mut out = manifest.to_owned();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("\n[dev-dependencies]\n");
            for line in missing {
                out.push_str(&line);
                out.push('\n');
            }
            out
        }
    })
}

/// A route registered with a literal method and path somewhere under
/// `src/` whose shape is the same as `method path`: its file and path.
///
/// It recognises `Method::GET, "/path"` (as in `.route(Method::GET, "/x", ...)`)
/// and the `pub const METHOD: Method = Method::GET;` plus
/// `pub const PATH: &str = "/x";` pair of generated modules. Routes built
/// any other way are checked when `app()` runs, by the generated tests.
fn route_taken(
    root: &Path,
    method: &str,
    path: &str,
    skip: Option<&str>,
) -> Option<(String, String)> {
    let shape = route_shape(path);
    let mut files = Vec::new();
    collect_sources(&root.join("src"), &mut files);
    files.sort();
    for file in files {
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if Some(relative.as_str()) == skip {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for (found_method, found_path) in literal_routes(&text) {
            if found_method == method && route_shape(&found_path) == shape {
                return Some((relative, found_path));
            }
        }
    }
    None
}

fn collect_sources(directory: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCANNED_FILES {
            return;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            collect_sources(&path, out);
        } else if kind.is_file()
            && path.extension().is_some_and(|extension| extension == "rs")
            && entry
                .metadata()
                .is_ok_and(|metadata| metadata.len() <= MAX_SCANNED_BYTES)
        {
            out.push(path);
        }
    }
}

/// The `(method, path)` pairs of `text` written as `Method::X, "path"`, and
/// the `METHOD`/`PATH` constant pair of a generated module.
fn literal_routes(text: &str) -> Vec<(String, String)> {
    let text = strip_comments(text);
    let text = text.as_str();
    let mut found = Vec::new();
    for (index, _) in text.match_indices("Method::") {
        let rest = &text[index + "Method::".len()..];
        let method: String = rest
            .chars()
            .take_while(|character| character.is_ascii_uppercase())
            .collect();
        let rest = rest[method.len()..].trim_start();
        let Some(rest) = rest.strip_prefix(',') else {
            continue;
        };
        if let Some(path) = string_literal(rest.trim_start()) {
            found.push((method, path));
        }
    }
    // `const METHOD: Method = Method::X;` and `const PATH: &str = "...";`,
    // token by token, so rustfmt may break them over lines.
    let method = constants(text, "METHOD").find_map(|value| {
        let value = tokens(value, &["Method", "::"])?;
        let method: String = value
            .chars()
            .take_while(|character| character.is_ascii_uppercase())
            .collect();
        tokens(&value[method.len()..], &[";"]).map(|_| method)
    });
    let path = constants(text, "PATH").find_map(|value| {
        let path = string_literal(value)?;
        let end = value[1..].find('"')? + 2;
        tokens(&value[end..], &[";"]).map(|_| path)
    });
    if let (Some(method), Some(path)) = (method, path) {
        found.push((method, path));
    }
    found
}

/// After each `const <name>` in `text`, the rest from its value on: what
/// follows `: <type> =`, with whitespace and line breaks anywhere.
fn constants<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices("const").filter_map(move |(at, _)| {
        if text[..at].chars().next_back().is_some_and(identifier) {
            return None;
        }
        let rest = text[at + "const".len()..].strip_prefix(char::is_whitespace)?;
        let rest = rest.trim_start().strip_prefix(name)?;
        if rest.starts_with(identifier) {
            return None;
        }
        let rest = tokens(rest, &[":"])?;
        let equals = rest.find('=')?;
        Some(rest[equals + 1..].trim_start())
    })
}

/// `text` after the tokens `expected`, each preceded by any whitespace.
fn tokens<'a>(text: &'a str, expected: &[&str]) -> Option<&'a str> {
    expected
        .iter()
        .try_fold(text, |rest, token| rest.trim_start().strip_prefix(token))
}

/// The content of a plain string literal at the start of `text`.
fn string_literal(text: &str) -> Option<String> {
    let rest = text.strip_prefix('"')?;
    let end = rest.find('"')?;
    let literal = &rest[..end];
    (!literal.contains('\\')).then(|| literal.to_owned())
}

// ----- Writing -----

/// The file operations [`apply`] may fail at, replaceable in tests.
#[derive(Clone, Copy)]
struct FileSystem {
    /// Link a staged file as a new target; must fail if the target exists.
    link: fn(&Path, &Path) -> io::Result<()>,
    /// Remove a staged file once its target is in place.
    remove_staged: fn(&Path) -> io::Result<()>,
}

impl FileSystem {
    const REAL: Self = Self {
        link: |from, to| fs::hard_link(from, to),
        remove_staged: |path| fs::remove_file(path),
    };
}

/// Apply a plan: check that nothing changed since planning, stage every
/// file in a temporary file beside its target, then move the staged files
/// into place. If any step fails, the files already replaced are restored
/// and the staged ones removed, so the project is as it was.
fn write_with(root: &Path, plan: &Plan, file_system: FileSystem) -> Result<(), Refusal> {
    let failed = |message: String| -> Refusal { Box::new(Diagnostic::new("FOX-G0014", message)) };
    // Check the project still matches the plan, and resolve every target
    // before anything is written.
    let mut targets = Vec::with_capacity(plan.files.len());
    for file in &plan.files {
        let path = confined(root, &file.path)?;
        let current = match fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(failed(format!("cannot read {}: {error}", file.path))),
        };
        if current != file.original {
            return Err(Box::new(
                Diagnostic::new(
                    "FOX-G0013",
                    format!(
                        "{} changed after fox gen planned it; nothing was written",
                        file.path
                    ),
                )
                .in_file(&file.path),
            ));
        }
        targets.push(path);
    }
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut staged: Vec<PathBuf> = Vec::new();
    if let Err(error) = stage(root, plan, &targets, &mut directories, &mut staged) {
        cleanup(&staged, &directories);
        return Err(failed(format!("{error}; nothing was written")));
    }
    // Put each file in place; on failure restore what was already written.
    let mut done: Vec<usize> = Vec::new();
    for (index, (temporary, target)) in staged.iter().zip(&targets).enumerate() {
        let file = &plan.files[index];
        let result = if file.original.is_none() {
            // Never replace a file that appeared since the check.
            create_new(temporary, target, file_system.link).and_then(|()| {
                done.push(index);
                (file_system.remove_staged)(temporary)
            })
        } else {
            fs::rename(temporary, target).map(|()| done.push(index))
        };
        if let Err(error) = result {
            let restored = restore(root, plan, &done);
            cleanup(&staged, &directories);
            return Err(failed(format!(
                "cannot write {}: {error}; {}",
                file.path,
                if restored {
                    "the files already written were restored, so nothing changed"
                } else {
                    "restoring the files already written also failed; compare the project with the plan"
                }
            )));
        }
    }
    Ok(())
}

/// Write each planned file to a new temporary file beside its target,
/// recording each one (and each directory) as soon as it exists.
fn stage(
    root: &Path,
    plan: &Plan,
    targets: &[PathBuf],
    directories: &mut Vec<PathBuf>,
    staged: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for (file, target) in plan.files.iter().zip(targets) {
        let parent = target.parent().expect("a file inside the root");
        create_directories(root, parent, directories)
            .map_err(|error| format!("cannot create the directory of {}: {error}", file.path))?;
        let temporary = parent.join(format!(
            ".{}.fox-gen-{}.tmp",
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            std::process::id()
        ));
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| format!("cannot stage {}: {error}", file.path))?;
        staged.push(temporary);
        io::Write::write_all(&mut handle, file.content.as_bytes())
            .and_then(|()| handle.sync_all())
            .map_err(|error| format!("cannot stage {}: {error}", file.path))?;
    }
    Ok(())
}

/// Remove the staged files left and the directories `write` created.
fn cleanup(staged: &[PathBuf], directories: &[PathBuf]) {
    for temporary in staged {
        let _ = fs::remove_file(temporary);
    }
    for directory in directories.iter().rev() {
        let _ = fs::remove_dir(directory);
    }
}

/// Put the staged file `temporary` at `target`, which must not exist:
/// a hard link, or where the file system has none (exFAT, CIFS, some
/// FUSE file systems), a copy into a file created with `create_new`. Both
/// fail if `target` appeared, so nothing is ever overwritten.
fn create_new(
    temporary: &Path,
    target: &Path,
    link: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match link(temporary, target) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) =>
        {
            copy_new(temporary, target)
        }
        result => result,
    }
}

fn copy_new(temporary: &Path, target: &Path) -> io::Result<()> {
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let result = fs::File::open(temporary)
        .and_then(|mut input| io::copy(&mut input, &mut output))
        .and_then(|_| output.sync_all());
    if result.is_err() {
        // The file is ours: create_new made it.
        let _ = fs::remove_file(target);
    }
    result
}

/// Put back the files of `plan` at `indexes`: remove created ones, rewrite
/// changed ones. Whether every restore worked.
fn restore(root: &Path, plan: &Plan, indexes: &[usize]) -> bool {
    let mut ok = true;
    for &index in indexes.iter().rev() {
        let file = &plan.files[index];
        let Ok(target) = confined(root, &file.path) else {
            ok = false;
            continue;
        };
        let result = match &file.original {
            None => fs::remove_file(&target),
            Some(original) => fs::write(&target, original),
        };
        ok &= result.is_ok();
    }
    ok
}

/// Create `directory` and its missing parents inside `root`, recording each
/// one created.
fn create_directories(root: &Path, directory: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    if directory == root || directory.is_dir() {
        return Ok(());
    }
    if let Some(parent) = directory.parent()
        && parent.starts_with(root)
    {
        create_directories(root, parent, created)?;
    }
    fs::create_dir(directory)?;
    created.push(directory.to_path_buf());
    Ok(())
}

// ----- Diff -----

/// A unified diff of `path` from `old` (`None`: a new file) to `new`, with
/// three lines of context, as `diff -u` and `git diff` print it.
pub(crate) fn unified_diff(path: &str, old: Option<&str>, new: &str) -> String {
    const CONTEXT: usize = 3;
    let old_text = old.unwrap_or("");
    if old == Some(new) {
        return String::new();
    }
    let old_lines: Vec<&str> = old_text.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let ops = diff_lines(&old_lines, &new_lines);
    let mut out = match old {
        None => format!("--- /dev/null\n+++ b/{path}\n"),
        Some(_) => format!("--- a/{path}\n+++ b/{path}\n"),
    };
    // Group operations into hunks around changes.
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| !matches!(op, Op::Same(..)))
        .map(|(index, _)| index)
        .collect();
    let mut index = 0;
    while index < changes.len() {
        let first = changes[index];
        let mut last = first;
        while index + 1 < changes.len() && changes[index + 1] - last <= 2 * CONTEXT + 1 {
            index += 1;
            last = changes[index];
        }
        index += 1;
        let start = first.saturating_sub(CONTEXT);
        let end = (last + CONTEXT + 1).min(ops.len());
        let (mut old_start, mut new_start) = (0, 0);
        for op in &ops[..start] {
            match op {
                Op::Same(..) => {
                    old_start += 1;
                    new_start += 1;
                }
                Op::Delete(_) => old_start += 1,
                Op::Insert(_) => new_start += 1,
            }
        }
        let (mut old_count, mut new_count) = (0, 0);
        let mut body = String::new();
        for op in &ops[start..end] {
            let (sign, line) = match op {
                Op::Same(line, _) => {
                    old_count += 1;
                    new_count += 1;
                    (' ', *line)
                }
                Op::Delete(line) => {
                    old_count += 1;
                    ('-', *line)
                }
                Op::Insert(line) => {
                    new_count += 1;
                    ('+', *line)
                }
            };
            body.push(sign);
            body.push_str(line);
            if !line.ends_with('\n') {
                body.push_str("\n\\ No newline at end of file\n");
            }
        }
        let range = |start: usize, count: usize| {
            let start = if count == 0 { start } else { start + 1 };
            if count == 1 {
                format!("{start}")
            } else {
                format!("{start},{count}")
            }
        };
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            range(old_start, old_count),
            range(new_start, new_count)
        );
        out.push_str(&body);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum Op<'a> {
    Same(&'a str, &'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// The longest common subsequence of two line lists as diff operations,
/// deletions before insertions. The common prefix and suffix are matched
/// first; a middle too large for the table is replaced whole.
fn diff_lines<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    const MAX_CELLS: usize = 4_000_000;
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    let mut ops: Vec<Op<'a>> = old[..prefix]
        .iter()
        .zip(&new[..prefix])
        .map(|(left, right)| Op::Same(left, right))
        .collect();
    let (rows, columns) = (old_middle.len(), new_middle.len());
    if rows.saturating_mul(columns) > MAX_CELLS {
        ops.extend(old_middle.iter().map(|line| Op::Delete(line)));
        ops.extend(new_middle.iter().map(|line| Op::Insert(line)));
    } else {
        // lengths[i][j]: LCS length of old_middle[i..] and new_middle[j..].
        let width = columns + 1;
        let mut lengths = vec![0u32; (rows + 1) * width];
        for i in (0..rows).rev() {
            for j in (0..columns).rev() {
                lengths[i * width + j] = if old_middle[i] == new_middle[j] {
                    lengths[(i + 1) * width + j + 1] + 1
                } else {
                    lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < rows || j < columns {
            if i < rows && j < columns && old_middle[i] == new_middle[j] {
                ops.push(Op::Same(old_middle[i], new_middle[j]));
                i += 1;
                j += 1;
            } else if j == columns
                || (i < rows && lengths[(i + 1) * width + j] >= lengths[i * width + j + 1])
            {
                ops.push(Op::Delete(old_middle[i]));
                i += 1;
            } else {
                ops.push(Op::Insert(new_middle[j]));
                j += 1;
            }
        }
    }
    ops.extend(
        old[old.len() - suffix..]
            .iter()
            .zip(&new[new.len() - suffix..])
            .map(|(left, right)| Op::Same(left, right)),
    );
    ops
}

// ----- Templates -----

/// `src/routes/<name>.rs`.
fn route_module(name: &str, resolved: &Resolved) -> String {
    let method = resolved.method.as_str();
    let path = resolved.path.as_str();
    let has_body = matches!(method, "POST" | "PUT" | "PATCH");
    let sample_uri = sample_uri(path);
    let request_name = if resolved.params.is_empty() && !has_body {
        "_request"
    } else {
        "request"
    };
    // Parameters sit under "params", so no parameter name can replace
    // "route" or "received".
    let mut fields = String::from("        \"route\": PATH,\n");
    if resolved.params.is_empty() {
        fields.push_str("        \"params\": {},\n");
    } else {
        fields.push_str("        \"params\": {\n");
        for param in &resolved.params {
            let _ = writeln!(
                fields,
                "            \"{param}\": request.param(\"{param}\"),"
            );
        }
        fields.push_str("        },\n");
    }
    let mut body = String::new();
    if has_body {
        body.push_str("    let received: serde_json::Value = request.json()?;\n");
        fields.push_str("        \"received\": received,\n");
    }
    let _ = write!(body, "    json(&json!({{\n{fields}    }}))\n");
    let mut assertions = String::from("        assert_eq!(body[\"route\"], super::PATH);\n");
    for (index, param) in resolved.params.iter().enumerate() {
        let _ = writeln!(
            assertions,
            "        assert_eq!(body[\"params\"][\"{param}\"], \"{}\");",
            index + 1
        );
    }
    let (content_type, request_body) = if has_body {
        assertions.push_str("        assert_eq!(body[\"received\"][\"sample\"], true);\n");
        (
            "            .header(\"content-type\", \"application/json\")\n",
            "Bytes::from_static(br#\"{\"sample\":true}\"#)",
        )
    } else {
        ("", "Bytes::new()")
    };
    let path_const = const_str("", "pub const PATH: &str", path);
    let uri_const = const_str("    ", "const URI: &str", &sample_uri);
    format!(
        r#"//! `{method} {path}`, generated by `fox gen route {name}`.
//!
//! [`register`] adds the route to the app; `pub fn app` in `src/lib.rs`
//! calls it, so `fox inspect` lists it. Change [`handle`] to do the route's
//! work, and keep [`METHOD`], [`PATH`] and the tests below in step.

use fox_framework::{{App, HttpError, Method, Request, Response, RouteError, json}};
use serde_json::json;

/// The route's method.
pub const METHOD: Method = Method::{method};
/// The route's path pattern; `:name` segments are path parameters.
{path_const}

/// Register the route on `app`. Fails if `app` already has a route with
/// the same method and path shape.
pub fn register(app: App) -> Result<App, RouteError> {{
    app.route(METHOD, PATH, handle)
}}

/// Answer `{method} {path}` with JSON that names the route and holds its
/// path parameters under `params`.
pub async fn handle({request_name}: Request) -> Result<Response, HttpError> {{
{body}}}

#[cfg(test)]
mod tests {{
    use fox_framework::{{Bytes, FoxFactory, ServerConfig, StatusCode}};
    use http_body_util::BodyExt;

    /// A request that matches [`super::PATH`].
{uri_const}

    /// The route alone, through the full request pipeline (middleware,
    /// limits and errors as in production), without a socket.
    #[tokio::test]
    async fn answers_with_json() -> Result<(), Box<dyn std::error::Error>> {{
        let app = super::register(FoxFactory::create(ServerConfig::default())?)?;
        let request = http::Request::builder()
            .method(super::METHOD)
            .uri(URI)
{content_type}            .body({request_body})?;
        let peer = ([127, 0, 0, 1], 0).into();
        let response = app.into_dispatcher().dispatch(request, peer).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await?.to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body)?;
{assertions}        Ok(())
    }}

    /// `app()` registers the route, so `fox inspect` lists it.
    #[test]
    fn is_registered_in_the_app() -> Result<(), Box<dyn std::error::Error>> {{
        let description = crate::app(ServerConfig::default())?.describe();
        let method = super::METHOD.as_str();
        assert!(
            description
                .routes
                .iter()
                .any(|route| route.method == method && route.path == super::PATH)
        );
        Ok(())
    }}
}}
"#
    )
}

/// `<indent><declaration> = "<value>";` as rustfmt lays it out: on one
/// line when it fits in 100 columns, else with the value on the next line
/// when that fits, else (a literal cannot be split) on one line.
fn const_str(indent: &str, declaration: &str, value: &str) -> String {
    let one_line = format!("{indent}{declaration} = \"{value}\";");
    let broken = format!("{indent}{declaration} =\n{indent}    \"{value}\";");
    let next_line = indent.len() + 4 + value.len() + 3;
    if one_line.len() <= 100 || next_line > 100 {
        one_line
    } else {
        broken
    }
}

/// A URI that matches `path`: parameters become `1`, `2`...
fn sample_uri(path: &str) -> String {
    let mut number = 0;
    path.split('/')
        .map(|segment| {
            if segment.starts_with(':') {
                number += 1;
                number.to_string()
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `src/plugins/<name>.rs`.
fn plugin_module(name: &str, resolved: &Resolved) -> String {
    let plugin = kebab(name);
    let type_name = format!("{}Plugin", camel(name));
    let path = resolved.path.as_str();
    let depends_on = if resolved.depends_on.is_empty() {
        String::new()
    } else {
        let names = resolved
            .depends_on
            .iter()
            .map(|dependency| {
                format!(
                    "            \"{}\", // src/plugins/{dependency}.rs\n",
                    kebab(dependency)
                )
            })
            .collect::<String>();
        format!(
            "\n    /// Registered and started before this plugin.\n    fn depends_on(&self) -> &'static [&'static str] {{\n        &[\n{names}        ]\n    }}\n"
        )
    };
    let path_const = const_str("", "pub const PATH: &str", path);
    format!(
        r#"//! The `{plugin}` plugin, generated by `fox gen plugin {name}`.
//!
//! It follows the plugin ADR (docs/en/plugins.md): an explicit [`Config`]
//! checked by [`Config::validate`] in the constructor; a route and a typed
//! service added in `register`, which does no I/O; async work in `start`
//! and `shutdown`. `pub fn app` in `src/lib.rs` calls [`register`], so
//! `fox inspect` lists the plugin. A plugin is ordinary code, compiled into
//! the app, with the app's rights: nothing sandboxes it.

use fox_framework::plugins::{{
    BoxFuture, Plugin, PluginError, PluginRegistrar, ShutdownContext, StartContext,
}};
use fox_framework::{{App, HttpError, Method, Request, Response, json}};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{{AtomicU64, Ordering}};
use std::time::Duration;

/// The plugin's name, unique among the app's plugins.
pub const NAME: &str = "{plugin}";
/// The method of the plugin's route.
pub const METHOD: Method = Method::GET;
/// The path of the plugin's route.
{path_const}
/// The longest [`Config::start_timeout`] accepted.
pub const MAX_START_TIMEOUT: Duration = Duration::from_secs(60);

/// What the plugin needs, built by the application. Fox never hands a
/// plugin the environment or a config map: read variables in `main`.
#[derive(Clone, Debug)]
pub struct Config {{
    /// Deadline for `start`; 1 ms to 60 s.
    pub start_timeout: Duration,
}}

impl Default for Config {{
    fn default() -> Self {{
        Self {{
            start_timeout: Duration::from_secs(5),
        }}
    }}
}}

impl Config {{
    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), PluginError> {{
        if self.start_timeout < Duration::from_millis(1) || self.start_timeout > MAX_START_TIMEOUT {{
            return Err(PluginError::new(
                "start_timeout must be between 1 ms and 60 s",
            ));
        }}
        Ok(())
    }}
}}

/// State shared with handlers (`request.service::<State>()`) and with
/// `start` (`ctx.service::<State>()`). One value per type.
#[derive(Debug, Default)]
pub struct State {{
    /// Requests answered by the plugin's route.
    pub requests: AtomicU64,
}}

/// The plugin. Build it with [`{type_name}::new`].
#[derive(Debug)]
pub struct {type_name} {{
    config: Config,
}}

impl {type_name} {{
    /// Validate `config` and build the plugin.
    pub fn new(config: Config) -> Result<Self, PluginError> {{
        config.validate()?;
        Ok(Self {{ config }})
    }}
}}

impl Plugin for {type_name} {{
    fn name(&self) -> &'static str {{
        NAME
    }}

    fn version(&self) -> &'static str {{
        env!("CARGO_PKG_VERSION")
    }}
{depends_on}
    fn start_timeout(&self) -> Duration {{
        self.config.start_timeout
    }}

    /// Build time: add the service and the route. No I/O here.
    fn register(&self, app: &mut PluginRegistrar<'_>) -> Result<(), PluginError> {{
        app.provide(Arc::new(State::default()))?
            .route(METHOD, PATH, handle)?;
        Ok(())
    }}

    /// After `bind`, before the first request: connect, warm caches or
    /// spawn tasks on `ctx.runtime()`, within `start_timeout`.
    fn start<'a>(&'a self, ctx: &'a StartContext) -> BoxFuture<'a, Result<(), PluginError>> {{
        Box::pin(async move {{
            ctx.service::<State>()?;
            Ok(())
        }})
    }}

    /// During graceful shutdown, in reverse start order: close what
    /// `start` opened, before `ctx.deadline()`.
    fn shutdown<'a>(&'a self, _ctx: &'a ShutdownContext) -> BoxFuture<'a, Result<(), PluginError>> {{
        Box::pin(async {{ Ok(()) }})
    }}
}}

/// Add the plugin to `app` with [`Config::default`].
pub fn register(app: App) -> Result<App, PluginError> {{
    register_with(app, Config::default())
}}

/// Add the plugin to `app` with `config`, for an app that builds its
/// configuration in `main`.
pub fn register_with(app: App, config: Config) -> Result<App, PluginError> {{
    let plugin = {type_name}::new(config)?;
    app.plugin(plugin)
}}

/// Answer `GET {path}` with how many requests the route has answered.
async fn handle(request: Request) -> Result<Response, HttpError> {{
    let state = request.service::<State>()?;
    let requests = state.requests.fetch_add(1, Ordering::Relaxed) + 1;
    json(&json!({{ "plugin": NAME, "requests": requests }}))
}}

#[cfg(test)]
mod tests {{
    use fox_framework::{{Bytes, ServerConfig, StatusCode}};
    use http_body_util::BodyExt;

    /// The app as `src/lib.rs` builds it starts the plugin, answers its
    /// route and shuts the plugin down.
    #[tokio::test]
    async fn starts_answers_and_stops() -> Result<(), Box<dyn std::error::Error>> {{
        let dispatcher = crate::app(ServerConfig::default())?.into_dispatcher();
        dispatcher.start().await?;
        let request = http::Request::builder()
            .method(super::METHOD)
            .uri(super::PATH)
            .body(Bytes::new())?;
        let peer = ([127, 0, 0, 1], 0).into();
        let response = dispatcher.dispatch(request, peer).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await?.to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(body["plugin"], super::NAME);
        assert_eq!(body["requests"], 1);
        dispatcher.shutdown().await?;
        Ok(())
    }}

    /// `app()` registers the plugin, so `fox inspect` lists it.
    #[test]
    fn is_registered_in_the_app() -> Result<(), Box<dyn std::error::Error>> {{
        let description = crate::app(ServerConfig::default())?.describe();
        let plugins = description.plugins.plugins;
        assert!(plugins.iter().any(|plugin| plugin.name == super::NAME));
        Ok(())
    }}

    #[test]
    fn an_out_of_range_start_timeout_is_refused() {{
        for start_timeout in [std::time::Duration::ZERO, super::MAX_START_TIMEOUT * 2] {{
            let config = super::Config {{ start_timeout }};
            assert!(config.validate().is_err());
        }}
        assert!(super::Config::default().validate().is_ok());
    }}
}}
"#
    )
}

/// `src/adapters/<name>.rs`.
fn adapter_module(name: &str, resolved: &Resolved) -> String {
    let timeout_ms = resolved.timeout_ms;
    format!(
        r#"//! The `{name}` adapter, generated by `fox gen adapter {name}`.
//!
//! It follows the adapter contract (docs/en/adapters.md): an explicit
//! [`Config`] with bounded limits and [`Config::validate`], secrets redacted
//! from `Debug`, a typed [`Error`] mapped to HTTP errors, and a readiness
//! [`Health`] check with its own timeout. It never reads the environment:
//! build the `Config` in `main` and pass it to [`register_with`].
//! `pub fn app` in `src/lib.rs` calls [`register`], so `fox inspect` lists
//! the health check.
//!
//! [`Client::ping`] is generated without I/O: it fails with
//! [`Error::NotImplemented`], so readiness fails closed until you write the
//! service's cheapest call there.

use fox_framework::health::{{CheckFuture, HealthCheck}};
use fox_framework::{{App, ConfigError, HttpError}};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// The name of the adapter's health check.
pub const HEALTH_CHECK: &str = "{name}";
/// The default [`Config::timeout`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis({timeout_ms});
/// The longest [`Config::timeout`] accepted: the `total_timeout` of the
/// `HealthConfig::default()` mounted in `src/lib.rs`, which caps every
/// health check. Raise both together.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest [`Config::endpoint`] accepted, in bytes.
pub const MAX_ENDPOINT_BYTES: usize = 2048;

/// How to reach the service, built by the application.
#[derive(Clone)]
pub struct Config {{
    /// Base URL of the service: `http://` or `https://`, at most
    /// [`MAX_ENDPOINT_BYTES`].
    pub endpoint: String,
    /// Credential for the service, if it needs one. Redacted from `Debug`.
    pub api_key: Option<String>,
    /// Deadline of each call and of the health check; 1 ms to 5 s.
    pub timeout: Duration,
}}

impl Config {{
    /// `endpoint` with the default timeout and no credential.
    pub fn new(endpoint: impl Into<String>) -> Self {{
        Self {{
            endpoint: endpoint.into(),
            api_key: None,
            timeout: DEFAULT_TIMEOUT,
        }}
    }}

    /// Check every bound documented on the fields.
    pub fn validate(&self) -> Result<(), Error> {{
        let scheme = self.endpoint.starts_with("http://") || self.endpoint.starts_with("https://");
        if !scheme || self.endpoint.len() > MAX_ENDPOINT_BYTES {{
            return Err(Error::Config(
                "endpoint must be an http:// or https:// URL of at most 2048 bytes",
            ));
        }}
        if self.timeout < Duration::from_millis(1) || self.timeout > MAX_TIMEOUT {{
            return Err(Error::Config("timeout must be between 1 ms and 5 s"));
        }}
        if self.api_key.as_deref().is_some_and(str::is_empty) {{
            return Err(Error::Config(
                "api_key must not be empty; use None for no credential",
            ));
        }}
        Ok(())
    }}
}}

impl Default for Config {{
    /// A local endpoint, for development, tests and `fox inspect`.
    fn default() -> Self {{
        Self::new("http://127.0.0.1:8080")
    }}
}}

impl fmt::Debug for Config {{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {{
        f.debug_struct("Config")
            .field("endpoint", &self.endpoint)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("timeout", &self.timeout)
            .finish()
    }}
}}

/// What can go wrong. Messages never contain the credential.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {{
    /// [`Config`] is out of range; the message names the field.
    Config(&'static str),
    /// The health check could not be registered on the app.
    Register(ConfigError),
    /// [`Client::ping`] has not been written yet.
    NotImplemented,
    /// The service did not answer within [`Config::timeout`].
    Timeout,
    /// The service answered with an error or could not be reached.
    Unavailable(String),
}}

impl fmt::Display for Error {{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {{
        match self {{
            Self::Config(message) => write!(f, "{{HEALTH_CHECK}} config: {{message}}"),
            Self::Register(error) => write!(f, "{{HEALTH_CHECK}} health check: {{error}}"),
            Self::NotImplemented => write!(f, "{{HEALTH_CHECK}}: Client::ping is not written yet"),
            Self::Timeout => write!(f, "{{HEALTH_CHECK}}: the service did not answer in time"),
            Self::Unavailable(message) => write!(f, "{{HEALTH_CHECK}}: {{message}}"),
        }}
    }}
}}

impl std::error::Error for Error {{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {{
        match self {{
            Self::Register(error) => Some(error),
            _ => None,
        }}
    }}
}}

/// A handler that returns `Err(error.into())` answers 500 for a
/// configuration problem and 503 when the service is unavailable; the
/// details are logged, not sent.
impl From<Error> for HttpError {{
    fn from(error: Error) -> Self {{
        match error {{
            Error::Config(_) | Error::Register(_) => HttpError::internal(error.to_string()),
            _ => HttpError::service_unavailable(error.to_string()),
        }}
    }}
}}

/// The client. Cheap to clone; build it once.
#[derive(Clone, Debug)]
pub struct Client {{
    config: Arc<Config>,
}}

impl Client {{
    /// Validate `config` and build the client. No I/O.
    pub fn new(config: Config) -> Result<Self, Error> {{
        config.validate()?;
        Ok(Self {{
            config: Arc::new(config),
        }})
    }}

    /// The configuration the client was built with.
    pub fn config(&self) -> &Config {{
        &self.config
    }}

    /// The service's cheapest call, within [`Config::timeout`], used by the
    /// health check. Generated without I/O: replace the body with a real
    /// request (and add the HTTP or driver crate it needs to Cargo.toml).
    pub async fn ping(&self) -> Result<(), Error> {{
        Err(Error::NotImplemented)
    }}
}}

/// Readiness check: required, with [`Config::timeout`] as its deadline.
#[derive(Debug)]
pub struct Health {{
    client: Client,
}}

impl Health {{
    /// A check that pings through `client`.
    pub fn new(client: Client) -> Self {{
        Self {{ client }}
    }}
}}

impl HealthCheck for Health {{
    fn name(&self) -> &str {{
        HEALTH_CHECK
    }}

    fn timeout(&self) -> Duration {{
        self.client.config.timeout
    }}

    fn check(&self) -> CheckFuture<'_> {{
        Box::pin(async move {{ self.client.ping().await.map_err(Into::into) }})
    }}
}}

/// Register the health check on `app` with [`Config::default`].
pub fn register(app: App) -> Result<App, Error> {{
    register_with(app, Config::default())
}}

/// Register the health check on `app` with `config`, for an app that
/// builds its configuration in `main`.
pub fn register_with(app: App, config: Config) -> Result<App, Error> {{
    let health = Health::new(Client::new(config)?);
    app.health_check(health).map_err(Error::Register)
}}

#[cfg(test)]
mod tests {{
    use super::{{Client, Config, HEALTH_CHECK, Health}};
    use fox_framework::ServerConfig;
    use fox_framework::health::HealthCheck;
    use std::time::Duration;

    #[test]
    fn the_default_config_is_valid() {{
        assert!(Config::default().validate().is_ok());
    }}

    #[test]
    fn out_of_range_config_is_refused() {{
        for config in [
            Config::new("ftp://example.com"),
            Config {{
                timeout: Duration::ZERO,
                ..Config::default()
            }},
            Config {{
                timeout: super::MAX_TIMEOUT + Duration::from_millis(1),
                ..Config::default()
            }},
            Config {{
                api_key: Some(String::new()),
                ..Config::default()
            }},
        ] {{
            assert!(config.validate().is_err(), "{{config:?}}");
        }}
    }}

    #[test]
    fn debug_never_shows_the_credential() {{
        let config = Config {{
            api_key: Some("secret-value".into()),
            ..Config::default()
        }};
        assert!(!format!("{{config:?}}").contains("secret-value"));
    }}

    #[test]
    fn the_health_check_has_its_name_and_timeout() -> Result<(), Box<dyn std::error::Error>> {{
        let health = Health::new(Client::new(Config::default())?);
        assert_eq!(health.name(), HEALTH_CHECK);
        assert_eq!(health.timeout(), super::DEFAULT_TIMEOUT);
        assert!(health.required());
        Ok(())
    }}

    /// `app()` registers the health check, so `fox inspect` lists it.
    #[test]
    fn is_registered_in_the_app() -> Result<(), Box<dyn std::error::Error>> {{
        let description = crate::app(ServerConfig::default())?.describe();
        assert!(
            description
                .health
                .checks
                .iter()
                .any(|check| check.name == HEALTH_CHECK)
        );
        Ok(())
    }}
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_snake_case_identifiers_and_not_keywords() {
        for name in [
            "users",
            "user_audit",
            "v2",
            "a1_b2",
            "route",
            "plugin",
            "adapter",
            "routes_v2",
            &"a".repeat(48),
        ] {
            assert!(validate_name(name).is_ok(), "{name}");
        }
        for (name, code, suggestion) in [
            ("", "FOX-G0001", None),
            ("Users", "FOX-G0001", Some("users")),
            ("user-audit", "FOX-G0001", Some("user_audit")),
            ("userAudit", "FOX-G0001", Some("user_audit")),
            ("1users", "FOX-G0001", Some("users")),
            ("_users", "FOX-G0001", Some("users")),
            ("users_", "FOX-G0001", Some("users")),
            ("user__audit", "FOX-G0001", None),
            ("user.audit", "FOX-G0001", Some("user_audit")),
            ("usér", "FOX-G0001", None),
            (&"a".repeat(49), "FOX-G0001", None),
            ("fn", "FOX-G0002", None),
            ("gen", "FOX-G0002", None),
            ("self", "FOX-G0002", None),
            ("async", "FOX-G0002", None),
            ("std", "FOX-G0002", None),
            ("serde_json", "FOX-G0002", None),
            ("http", "FOX-G0002", None),
            ("routes", "FOX-G0002", None),
            ("plugins", "FOX-G0002", None),
            ("adapters", "FOX-G0002", None),
        ] {
            let error = validate_name(name)
                .err()
                .unwrap_or_else(|| panic!("{name}"));
            assert_eq!(error.code, code, "{name}");
            assert_eq!(error.source, fox_framework::diagnostics::Source::Generator);
            assert!(!error.hint.is_empty());
            if let Some(suggestion) = suggestion {
                assert!(
                    error
                        .message
                        .contains(&format!("did you mean {suggestion:?}")),
                    "{}",
                    error.message
                );
            }
        }
    }

    #[test]
    fn methods_and_paths_are_validated() {
        for method in METHODS {
            assert!(validate_method(method).is_ok());
        }
        let lower = validate_method("get").unwrap_err();
        assert_eq!(lower.code, "FOX-G0004");
        assert!(lower.message.contains("write it in capitals: GET"));
        assert!(validate_method("TRACE").is_err());
        assert_eq!(validate_path("/").unwrap(), Vec::<String>::new());
        assert_eq!(
            validate_path("/users/:id/posts/:post_id").unwrap(),
            ["id", "post_id"]
        );
        assert!(validate_path("/v1.2/a-b_c~d").is_ok());
        for path in [
            "users",
            "/users/",
            "//users",
            "/users//x",
            "/users/:",
            "/users/:Id",
            "/users/:1d",
            "/a/:id/b/:id",
            "/users?x=1",
            "/users/*",
            "/us:ers",
            "/caf%C3%A9",
            &format!("/{}", "a".repeat(MAX_PATH_BYTES)),
        ] {
            assert_eq!(validate_path(path).unwrap_err().code, "FOX-G0005", "{path}");
        }
    }

    #[test]
    fn route_shapes_match_the_router() {
        assert_eq!(route_shape("/a/:id"), route_shape("/a/:name"));
        assert_ne!(route_shape("/a/:id"), route_shape("/a/b"));
        assert_ne!(route_shape("/a"), route_shape("/a/:id"));
        let text = "x.route(Method::GET, \"/hello/:name\", h)\n.route(\n    Method::POST,\n    \"/p\",\n h)\npub const METHOD: Method = Method::DELETE;\npub const PATH: &str = \"/d/:id\";\n";
        assert_eq!(
            literal_routes(text),
            [
                ("GET".to_owned(), "/hello/:name".to_owned()),
                ("POST".to_owned(), "/p".to_owned()),
                ("DELETE".to_owned(), "/d/:id".to_owned()),
            ]
        );
    }

    #[test]
    fn names_convert_to_plugin_and_type_names() {
        assert_eq!(kebab("audit_log"), "audit-log");
        assert_eq!(camel("audit_log"), "AuditLog");
        assert_eq!(camel("v2_api"), "V2Api");
        assert_eq!(sample_uri("/a/:id/b/:x"), "/a/1/b/2");
    }

    #[test]
    fn a_new_file_diff_adds_every_line() {
        assert_eq!(
            unified_diff("src/a.rs", None, "one\ntwo\n"),
            "--- /dev/null\n+++ b/src/a.rs\n@@ -0,0 +1,2 @@\n+one\n+two\n"
        );
        assert_eq!(unified_diff("a", Some("same\n"), "same\n"), "");
    }

    #[test]
    fn a_change_diff_has_context_and_separate_hunks() {
        let old: String = (1..=20).map(|n| format!("l{n}\n")).collect();
        let new = old
            .replace("l2\n", "l2\nnew\n")
            .replace("l18\n", "eighteen\n");
        assert_eq!(
            unified_diff("f", Some(&old), &new),
            "--- a/f\n+++ b/f\n@@ -1,5 +1,6 @@\n l1\n l2\n+new\n l3\n l4\n l5\n@@ -15,6 +16,6 @@\n l15\n l16\n l17\n-l18\n+eighteen\n l19\n l20\n"
        );
        // Changes with at most six unchanged lines between share a hunk.
        let near = old.replace("l5\n", "five\n").replace("l11\n", "eleven\n");
        assert_eq!(
            unified_diff("f", Some(&old), &near).matches("@@ -").count(),
            1
        );
        let none = unified_diff("f", Some("a\nb"), "a\nb\nc\n");
        assert_eq!(
            none,
            "--- a/f\n+++ b/f\n@@ -1,2 +1,3 @@\n a\n-b\n\\ No newline at end of file\n+b\n+c\n"
        );
    }

    #[test]
    fn modules_are_inserted_in_rustfmt_order_above_the_marker() {
        let text =
            "use x;\n\npub mod a10;\npub mod b;\n// fox:gen:modules (note)\n\nfn main() {}\n";
        let with = |name| insert_module(text, "f", name).unwrap();
        assert!(with("a2").contains("pub mod a10;\npub mod a2;\npub mod b;\n// fox:gen:modules"));
        assert!(with("a").contains("\npub mod a;\npub mod a10;\n"));
        assert!(with("c").contains("pub mod b;\npub mod c;\n// fox:gen"));
        assert_eq!(with("b"), text, "already declared");
        let crlf = text.replace('\n', "\r\n");
        assert!(
            insert_module(&crlf, "f", "c")
                .unwrap()
                .contains("pub mod b;\r\npub mod c;\r\n// fox:gen")
        );
        let missing = insert_module("fn main() {}\n", "src/lib.rs", "a").unwrap_err();
        assert_eq!(missing.code, "FOX-G0009");
        assert!(
            missing
                .message
                .contains("add the line `// fox:gen:modules`")
        );
        let twice = insert_module("// fox:gen:modules\n// fox:gen:modules\n", "f", "a");
        assert!(twice.unwrap_err().message.contains("has 2"));
    }

    #[test]
    fn registrations_keep_the_marker_indentation() {
        let text = "fn app() {\n    let app = x;\n    // fox:gen:register\n    Ok(app)\n}\n";
        let line = "let app = routes::a::register(app)?;";
        let changed = insert_registration(text, "src/lib.rs", line).unwrap();
        assert!(
            changed.contains("    let app = routes::a::register(app)?;\n    // fox:gen:register\n")
        );
        assert_eq!(insert_registration(&changed, "f", line).unwrap(), changed);
    }

    #[test]
    fn features_are_added_to_the_one_line_dependency() {
        let path = "[package]\nname = \"x\"\n\n[dependencies]\nfox-framework = { version = \"2.0.0\", path = \"/fox\" }\nserde_json = \"1\"\n";
        assert!(enable_features(path, &["plugins"]).unwrap().contains(
            "fox-framework = { version = \"2.0.0\", path = \"/fox\", features = [\"plugins\"] }\n"
        ));
        let plain = "[dependencies]\nfox-framework = \"2.0.0\"\n";
        assert_eq!(
            enable_features(plain, &["health"]).unwrap(),
            "[dependencies]\nfox-framework = { version = \"2.0.0\", features = [\"health\"] }\n"
        );
        let listed =
            "[dependencies]\nfox-framework = { version = \"2\", features = [\"health\"] }\n";
        assert_eq!(enable_features(listed, &["health"]).unwrap(), listed);
        assert_eq!(
            enable_features(listed, &["plugins"]).unwrap(),
            "[dependencies]\nfox-framework = { version = \"2\", features = [\"health\", \"plugins\"] }\n"
        );
        assert_eq!(enable_features(plain, &[]).unwrap(), plain);
        let defaults =
            "[dependencies]\nfox-framework = { version = \"2\", default-features = false }\n";
        assert_eq!(
            enable_features(defaults, &["health"]).unwrap(),
            "[dependencies]\nfox-framework = { version = \"2\", default-features = false, features = [\"health\"] }\n"
        );
        for unsupported in [
            "[package]\n",
            "[dependencies]\nserde = \"1\"\n",
            "[dependencies.fox-framework]\nversion = \"2\"\n",
            "[dependencies]\nfox-framework = { version = \"2\" } # pinned\n",
            "[dependencies]\nfox-framework = { version = \"2\",\n  path = \"x\" }\n",
            "[dependencies]\nfox-framework.workspace = true\n",
            // Forms of the inline table that are not edited.
            "[dependencies]\nfox-framework = { version = \"2\", features.x = [\"health\"] }\n",
            "[dependencies]\nfox-framework = { version = \"\"\"2\"\"\" }\n",
            "[dependencies]\nfox-framework = { version = \"2\" } # pinned\n",
            "[dependencies]\nfox-framework = { version = \"2\", optional = true# x }\n",
            "[dependencies]\nfox-framework = \"2\" # pinned\n",
            "[dependencies]\nfox-framework = { version = \"2\\\" }\n",
            "[dependencies]\nfox-framework = { version = \"2\", features = [\"health\", [\"x\"]] }\n",
            "[dependencies]\nfox-framework = { version = \"2\", features = \"health\" }\n",
            "[dependencies]\nfox-framework = { version = \"2\", features = [], \"features\" = [] }\n",
            "[dependencies]\nfox-framework = { version = \"2\" path = \"x\" }\n",
            "[dependencies]\nfox-framework = { version }\n",
            "[dependencies]\nfox-framework = { version = \"2\", features = [health] }\n",
        ] {
            let error = enable_features(unsupported, &["plugins"]).unwrap_err();
            assert_eq!(error.code, "FOX-G0010", "{unsupported}");
            assert!(error.message.contains("features = [\"plugins\"]"));
        }
    }

    #[test]
    fn a_quoted_features_key_is_the_features_key() {
        for (manifest, expected) in [
            (
                "[dependencies]\nfox-framework = { version = \"2\", \"features\" = [\"health\"] }\n",
                "[dependencies]\nfox-framework = { version = \"2\", \"features\" = [\"health\", \"plugins\"] }\n",
            ),
            (
                "[dependencies]\nfox-framework = { version = \"2\", 'features' = ['health'] }\n",
                "[dependencies]\nfox-framework = { version = \"2\", 'features' = [\"health\", \"plugins\"] }\n",
            ),
            (
                "[dependencies]\nfox-framework = {path=\"/a b,c\",features=[]}\n",
                "[dependencies]\nfox-framework = {path=\"/a b,c\",features=[\"plugins\"]}\n",
            ),
        ] {
            assert_eq!(
                enable_features(manifest, &["plugins"]).unwrap(),
                expected,
                "{manifest}"
            );
            assert_eq!(enable_features(expected, &["plugins"]).unwrap(), expected);
        }
    }

    /// A Windows `fox new --framework-path` writes the path with TOML
    /// escapes; values are copied unchanged, `#` inside strings included.
    #[test]
    fn escaped_strings_and_hashes_inside_strings_are_copied_unchanged() {
        let windows = "[dependencies]\nfox-framework = { version = \"2.0.0-beta.1\", path = \"\\\\\\\\?\\\\C:\\\\src\\\\fox#1\" }\n";
        assert!(windows.contains(r#"path = "\\\\?\\C:\\src\\fox#1""#));
        assert_eq!(
            enable_features(windows, &["plugins"]).unwrap(),
            "[dependencies]\nfox-framework = { version = \"2.0.0-beta.1\", path = \"\\\\\\\\?\\\\C:\\\\src\\\\fox#1\", features = [\"plugins\"] }\n"
        );
        for (manifest, expected) in [
            (
                "[dependencies]\nfox-framework = \"2\\u002E0\"\n",
                "[dependencies]\nfox-framework = { version = \"2\\u002E0\", features = [\"health\"] }\n",
            ),
            (
                "[dependencies]\nfox-framework = '2'\n",
                "[dependencies]\nfox-framework = { version = '2', features = [\"health\"] }\n",
            ),
            (
                "[dependencies]\nfox-framework = { path = 'C:\\src\\a\"b', features = [\"plugins\"] }\n",
                "[dependencies]\nfox-framework = { path = 'C:\\src\\a\"b', features = [\"plugins\", \"health\"] }\n",
            ),
            (
                "[dependencies]\nfox-framework = { path = \"a\\\"}, b\" }\n",
                "[dependencies]\nfox-framework = { path = \"a\\\"}, b\", features = [\"health\"] }\n",
            ),
        ] {
            assert_eq!(
                enable_features(manifest, &["health"]).unwrap(),
                expected,
                "{manifest}"
            );
        }
        // The whole generator on such a project.
        let root = project("windows");
        fs::write(
            root.join("Cargo.toml"),
            format!("[package]\nname = \"x\"\n\n{windows}"),
        )
        .unwrap();
        for kind in [Kind::Plugin, Kind::Adapter] {
            let planned = plan(&root, &Request::new(kind, "probe"));
            assert!(!planned.is_refused(), "{:?}", planned.diagnostics);
            let manifest = planned
                .files
                .iter()
                .find(|file| file.path == "Cargo.toml")
                .unwrap();
            assert!(
                manifest
                    .content
                    .contains(r#"path = "\\\\?\\C:\\src\\fox#1", features = ["#),
                "{}",
                manifest.content
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn comments_are_found_as_rust_lexes_them() {
        let health = "let app = app.health_endpoints(HealthConfig::default())?;";
        for (text, mounted) in [
            (format!("let a = 1; /* {health} */\n"), false),
            (format!("let a = 1; /*\n    {health}\n*/\n"), false),
            (format!("/* outer /* inner */\n{health}\n*/\n"), false),
            (format!("let a = 1; // {health}\n"), false),
            (format!("let s = \"/*\";\n{health}\n"), true),
            (format!("let s = r#\"/* \"# */\"#;\n{health}\n"), true),
            (format!("let c = '\"';\n{health}\n"), true),
            (format!("let c = '\\'';\n{health}\n"), true),
            (format!("fn f<'a>(x: &'a str) {{}} /* {health} */\n"), false),
            (format!("let s = \"\\\" /*\";\n{health}\n"), true),
            (format!("let b = b\"/*\";\n{health}\n"), true),
        ] {
            assert_eq!(mounts_health(&text), mounted, "{text}");
        }
        // Line numbers are kept.
        let text = "a /* x\ny */ b\n// c\nd\n";
        assert_eq!(
            split_lines(&strip_comments(text)),
            ["a     ", "     b", "    ", "d"]
        );
        // A registration opened in a block comment after code is not one.
        let library = format!(
            "pub fn app() {{\n    let app = x; /*\n    let app = plugins::a::register(app)?;\n    */\n    {REGISTER_MARKER}\n}}\n"
        );
        assert_eq!(registrations(&library), ["pub fn app() {", "let app = x;"]);
        assert_eq!(
            insert_registration(
                &library,
                "src/lib.rs",
                "let app = plugins::a::register(app)?;"
            )
            .unwrap()
            .matches("plugins::a::register")
            .count(),
            2
        );
    }

    #[test]
    fn generated_constants_are_found_over_several_lines() {
        let path = format!("/{}", "a".repeat(79));
        assert_eq!(path.len(), 80);
        let text = format!(
            "pub const METHOD: Method =\n    Method::GET;\npub const PATH: &str =\n    \"{path}\";\n"
        );
        assert_eq!(literal_routes(&text), [("GET".to_owned(), path.clone())]);
        let commented = format!(
            "/* pub const METHOD: Method = Method::GET;\npub const PATH: &str = \"{path}\"; */\n"
        );
        assert!(literal_routes(&commented).is_empty());
        assert!(
            literal_routes(
                "pub const PATHS: &str = \"/x\";\npub const METHOD: Method = Method::GET;\n"
            )
            .is_empty()
        );
        // Two routes with the same 80-byte path: the second is refused.
        let root = project("long-path");
        let mut first = Request::new(Kind::Route, "first");
        first.path = Some(path.clone());
        let planned = plan(&root, &first);
        let module = planned
            .files
            .iter()
            .find(|file| file.path == "src/routes/first.rs")
            .unwrap();
        assert!(
            module
                .content
                .contains(&format!("pub const PATH: &str =\n    \"{path}\";")),
            "{}",
            module.content
        );
        write(&root, &planned).unwrap();
        let mut second = Request::new(Kind::Route, "second");
        second.path = Some(path);
        let refused = plan(&root, &second);
        let codes: Vec<_> = refused
            .diagnostics
            .iter()
            .map(|d| d.code.as_str())
            .collect();
        assert_eq!(codes, ["FOX-G0006"]);
        assert_eq!(
            refused.diagnostics[0].file.as_deref(),
            Some("src/routes/first.rs")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// `routes::routes` fails clippy's module_inception; `routes::plugins`
    /// reads as the wrong kind. Every kind refuses every list name.
    #[test]
    fn module_list_names_are_refused_for_every_kind() {
        let root = project("lists");
        let before = contents(&root);
        for kind in [Kind::Route, Kind::Plugin, Kind::Adapter] {
            for name in MODULE_LISTS {
                let refused = plan(&root, &Request::new(kind, name));
                let codes: Vec<_> = refused
                    .diagnostics
                    .iter()
                    .map(|d| d.code.as_str())
                    .collect();
                assert_eq!(codes, ["FOX-G0002"], "{kind:?} {name}");
                assert!(refused.diagnostics[0].message.contains("module_inception"));
            }
        }
        let mut plugin = Request::new(Kind::Plugin, "audit");
        plugin.depends_on = vec!["plugins".into()];
        let codes: Vec<_> = plan(&root, &plugin)
            .diagnostics
            .iter()
            .map(|d| d.code.clone())
            .collect();
        assert_eq!(codes, ["FOX-G0002"]);
        assert_eq!(contents(&root), before);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn table_headers_are_read_as_toml_reads_them() {
        let keys = |line: &str| header(line).map(|parsed| parsed.map(|h| (h.keys, h.array)));
        let dev = Some(Ok((vec!["dev-dependencies".to_owned()], false)));
        for line in [
            "[dev-dependencies]",
            "  [dev-dependencies]  ",
            "[ dev-dependencies ]",
            "[dev-dependencies] # tests",
            "[dev-dependencies]# tests",
            "[\"dev-dependencies\"]",
            "[ 'dev-dependencies' ] # quoted",
        ] {
            assert_eq!(keys(line), dev, "{line}");
        }
        assert_eq!(
            keys("[ dev-dependencies . \"http\" ] # one"),
            Some(Ok((
                vec!["dev-dependencies".to_owned(), "http".to_owned()],
                false
            )))
        );
        assert_eq!(keys("[[bin]]"), Some(Ok((vec!["bin".to_owned()], true))));
        assert_eq!(keys("name = \"x\""), None);
        for line in [
            "[dev-dependencies] x",
            "[dev-dependencies",
            "[\"dev\\u002Ddependencies\"]",
            "[]",
            "[a..b]",
            "[1, 2],",
        ] {
            assert_eq!(keys(line), Some(Err(())), "{line}");
        }
    }

    #[test]
    fn commented_spaced_and_quoted_headers_are_the_same_table() {
        for header in [
            "[dev-dependencies] # tests",
            "[ dev-dependencies ]",
            "[\"dev-dependencies\"]",
        ] {
            let manifest = format!("[dependencies]\nx = \"1\"\n\n{header}\nhttp = \"1\"\n");
            assert_eq!(
                add_dev_dependencies(&manifest, &TEST_DEPENDENCIES).unwrap(),
                format!(
                    "[dependencies]\nx = \"1\"\n\n{header}\nhttp-body-util = \"0.1\"\nhttp = \"1\"\n"
                ),
                "{header}"
            );
            let declared = format!("{header}\nhttp = \"1\"\nhttp-body-util = \"0.1\"\n");
            assert_eq!(
                add_dev_dependencies(&declared, &TEST_DEPENDENCIES).unwrap(),
                declared
            );
        }
        for header in [
            "[dependencies] # runtime",
            "[ dependencies ]",
            "[\"dependencies\"]",
        ] {
            let manifest = format!("[package]\nname = \"x\"\n\n{header}\nfox-framework = \"2\"\n");
            assert_eq!(
                enable_features(&manifest, &["health"]).unwrap(),
                format!(
                    "[package]\nname = \"x\"\n\n{header}\nfox-framework = {{ version = \"2\", features = [\"health\"] }}\n"
                ),
                "{header}"
            );
        }
        // Subtables in any spelling count.
        let table = "[ \"dev-dependencies\" . http ] # pinned\nversion = \"1\"\n\n[dev-dependencies]\nhttp-body-util = \"0.1\"\n";
        assert_eq!(
            add_dev_dependencies(table, &TEST_DEPENDENCIES).unwrap(),
            table
        );
        let fox = "[ dependencies . \"fox-framework\" ]\nversion = \"2\"\n";
        assert_eq!(
            enable_features(fox, &["health"]).unwrap_err().code,
            "FOX-G0010"
        );
        // A header that cannot be read, or a table given twice: refused,
        // never appended next to it.
        for manifest in [
            "[dependencies]\nfox-framework = \"2\"\n[dev-dependencies] stray\n",
            "[dependencies]\nfox-framework = \"2\"\n[\"dev\\u002Ddependencies\"]\n",
            "[dependencies]\nfox-framework = \"2\"\n[dev-dependencies]\n[ dev-dependencies ]\n",
        ] {
            assert_eq!(
                add_dev_dependencies(manifest, &TEST_DEPENDENCIES)
                    .unwrap_err()
                    .code,
                "FOX-G0010",
                "{manifest}"
            );
            assert_eq!(
                enable_features(manifest, &["health"]).unwrap_err().code,
                "FOX-G0010",
                "{manifest}"
            );
        }
        // Through the generator: nothing planned, G0010.
        let root = project("headers");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\nfox-framework = \"2\"\n\n[dev-dependencies] x\n",
        )
        .unwrap();
        let refused = plan(&root, &Request::new(Kind::Route, "users"));
        let codes: Vec<_> = refused
            .diagnostics
            .iter()
            .map(|d| d.code.as_str())
            .collect();
        assert_eq!(codes, ["FOX-G0010"]);
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[ dependencies ] # runtime\nfox-framework = \"2\"\n\n[dev-dependencies] # tests\nhttp = \"1\"\n",
        )
        .unwrap();
        let planned = plan(&root, &Request::new(Kind::Plugin, "audit"));
        assert!(!planned.is_refused(), "{:?}", planned.diagnostics);
        let manifest = &planned
            .files
            .iter()
            .find(|file| file.path == "Cargo.toml")
            .unwrap()
            .content;
        assert_eq!(
            manifest.matches("dev-dependencies").count(),
            1,
            "{manifest}"
        );
        assert!(
            manifest
                .contains("[dev-dependencies] # tests\nhttp-body-util = \"0.1\"\nhttp = \"1\"\n"),
            "{manifest}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dev_dependencies_are_added_once() {
        let without = "[dependencies]\nx = \"1\"\n";
        let added = add_dev_dependencies(without, &TEST_DEPENDENCIES).unwrap();
        assert_eq!(
            added,
            "[dependencies]\nx = \"1\"\n\n[dev-dependencies]\nhttp = \"1\"\nhttp-body-util = \"0.1\"\n"
        );
        assert_eq!(
            add_dev_dependencies(&added, &TEST_DEPENDENCIES).unwrap(),
            added
        );
        let partial = "[dev-dependencies]\nhttp = \"1.1\"\n\n[features]\n";
        assert_eq!(
            add_dev_dependencies(partial, &TEST_DEPENDENCIES).unwrap(),
            "[dev-dependencies]\nhttp-body-util = \"0.1\"\nhttp = \"1.1\"\n\n[features]\n"
        );
    }

    #[test]
    fn dotted_keys_and_tables_count_as_declared_dev_dependencies() {
        for manifest in [
            "[dev-dependencies]\nhttp.workspace = true\nhttp-body-util = { workspace = true }\n",
            "[dev-dependencies]\n\"http\".version = \"1\"\n\"http-body-util\" = \"0.1\"\n",
            "[dev-dependencies.http]\nversion = \"1\"\n\n[dev-dependencies.\"http-body-util\"]\nversion = \"0.1\"\n",
        ] {
            assert_eq!(
                add_dev_dependencies(manifest, &TEST_DEPENDENCIES).unwrap(),
                manifest,
                "{manifest}"
            );
        }
        // A table for one, and the other missing: only the other is added,
        // in a [dev-dependencies] table.
        let table = "[dev-dependencies.http]\nversion = \"1\"\n";
        assert_eq!(
            add_dev_dependencies(table, &TEST_DEPENDENCIES).unwrap(),
            "[dev-dependencies.http]\nversion = \"1\"\n\n[dev-dependencies]\nhttp-body-util = \"0.1\"\n"
        );
        // `http-body-util` is not `http`.
        assert!(!declares_key("http-body-util = \"0.1\"", "http"));
        assert!(declares_key("  http . workspace = true", "http"));
    }

    #[test]
    fn module_declarations_with_any_visibility_are_recognised() {
        for line in [
            "mod routes;",
            "pub mod routes;",
            "pub(crate) mod routes;",
            "pub(super) mod routes;",
            "pub(in crate::x) mod routes;",
            "    pub mod routes ;",
            "mod routes {",
        ] {
            assert_eq!(declared_module(line), Some("routes"), "{line}");
        }
        for line in [
            "// pub mod routes;",
            "pubmod routes;",
            "mod ;",
            "let mod_x = 1;",
        ] {
            assert_eq!(declared_module(line), None, "{line}");
        }
        for declaration in ["mod routes;", "pub(crate) mod routes;"] {
            let text = format!("use x;\n\n{declaration}\n{MODULES_MARKER}\n");
            assert_eq!(insert_module(&text, "src/lib.rs", "routes").unwrap(), text);
        }
        // A commented-out declaration is not one.
        let commented = format!("// pub mod routes;\n{MODULES_MARKER}\n");
        assert_eq!(
            insert_module(&commented, "src/lib.rs", "routes").unwrap(),
            format!("// pub mod routes;\npub mod routes;\n{MODULES_MARKER}\n")
        );
        // Sorting looks past any visibility.
        let mixed = format!("mod b;\npub(crate) mod d;\n{MODULES_MARKER}\n");
        assert_eq!(
            insert_module(&mixed, "src/lib.rs", "c").unwrap(),
            format!("mod b;\npub mod c;\npub(crate) mod d;\n{MODULES_MARKER}\n")
        );
    }

    /// The order `cargo fmt` (rustfmt 1.11, edition and style edition
    /// 2024) gives `mod` declarations: byte order, not the version sort it
    /// uses for `use` lists. Pinned from its output for these names.
    #[test]
    fn modules_are_sorted_as_rustfmt_sorts_them() {
        const RUSTFMT: [&str; 19] = [
            "B", "_x", "a", "a1", "a10b", "a2b", "a_1", "a__b", "a_b", "ab", "b", "v02", "v10",
            "v2", "v2_1", "v2a", "x001", "x01", "x1",
        ];
        for order in [
            RUSTFMT.to_vec(),
            RUSTFMT.iter().rev().copied().collect(),
            vec![
                "v2", "v10", "a_1", "a1", "_x", "x1", "x01", "x001", "B", "b", "a", "v2a", "ab",
                "a_b", "a__b", "a2b", "a10b", "v02", "v2_1",
            ],
        ] {
            let mut text = format!("{MODULES_MARKER}\n");
            for name in order {
                text = insert_module(&text, "src/routes.rs", name).unwrap();
            }
            let expected: String = RUSTFMT
                .iter()
                .map(|name| format!("pub mod {name};\n"))
                .collect();
            assert_eq!(text, format!("{expected}{MODULES_MARKER}\n"));
        }
    }

    #[test]
    fn parameter_names_never_replace_the_route_keys() {
        let mut request = Request::new(Kind::Route, "collide");
        request.method = Some("POST".into());
        request.path = Some("/c/:route/:received/:params".into());
        let resolved = resolve(&request).unwrap();
        let module = route_module("collide", &resolved);
        assert!(
            module.contains(
                "        \"route\": PATH,\n        \"params\": {\n            \"route\": request.param(\"route\"),\n            \"received\": request.param(\"received\"),\n            \"params\": request.param(\"params\"),\n        },\n        \"received\": received,\n"
            ),
            "{module}"
        );
        assert!(module.contains("assert_eq!(body[\"params\"][\"received\"], \"2\");"));
        let plain = route_module(
            "plain",
            &resolve(&Request::new(Kind::Route, "plain")).unwrap(),
        );
        assert!(
            plain.contains("        \"route\": PATH,\n        \"params\": {},\n    }))"),
            "{plain}"
        );
    }

    #[test]
    fn a_dependency_must_be_registered_by_its_generated_line() {
        let root = project("depends");
        let audit = Request::new(Kind::Plugin, "audit_log");
        write(&root, &plan(&root, &audit)).unwrap();
        let mut metrics = Request::new(Kind::Plugin, "metrics");
        metrics.depends_on = vec!["audit_log".into()];
        assert!(!plan(&root, &metrics).is_refused());
        let library = fs::read_to_string(root.join("src/lib.rs")).unwrap();
        let line = "    let app = plugins::audit_log::register(app)?;\n";
        assert!(library.contains(line));
        let elsewhere = library.replace(line, "")
            + "\nfn unused(app: fox_framework::App) -> Result<(), Box<dyn std::error::Error>> {\n    let app = plugins::audit_log::register(app)?;\n    drop(app);\n    Ok(())\n}\n";
        for edited in [
            library.replace(
                line,
                "    // let app = plugins::audit_log::register(app)?;\n",
            ),
            library.replace(
                line,
                "    /*\n    let app = plugins::audit_log::register(app)?;\n    */\n",
            ),
            library.replace(
                line,
                "    let app = plugins::audit_log::register(app)?.x();\n",
            ),
            elsewhere,
        ] {
            fs::write(root.join("src/lib.rs"), &edited).unwrap();
            let refused = plan(&root, &metrics);
            let codes: Vec<_> = refused
                .diagnostics
                .iter()
                .map(|d| d.code.as_str())
                .collect();
            assert_eq!(codes, ["FOX-G0007"], "{edited}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adapters_mount_the_health_endpoints_once() {
        let root = project("health");
        let billing = plan(&root, &Request::new(Kind::Adapter, "billing"));
        let library = &billing
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap()
            .content;
        assert!(
            library.contains(&format!(
                "    let app = adapters::billing::register(app)?;\n    {HEALTH_LINE}\n    {REGISTER_MARKER}"
            )),
            "{library}"
        );
        write(&root, &billing).unwrap();
        write(&root, &plan(&root, &Request::new(Kind::Adapter, "search"))).unwrap();
        let library = fs::read_to_string(root.join("src/lib.rs")).unwrap();
        assert_eq!(library.matches("health_endpoints(").count(), 1, "{library}");
        assert!(library.contains(&format!(
            "    {HEALTH_LINE}\n    let app = adapters::search::register(app)?;\n"
        )));
        // Once mounted, a route cannot take a health path.
        for path in ["/healthz", "/readyz"] {
            let mut route = Request::new(Kind::Route, "probe");
            route.path = Some(path.into());
            let refused = plan(&root, &route);
            let codes: Vec<_> = refused
                .diagnostics
                .iter()
                .map(|d| d.code.as_str())
                .collect();
            assert_eq!(codes, ["FOX-G0006"], "{path}");
        }
        let mut post = Request::new(Kind::Route, "probe");
        post.method = Some("POST".into());
        post.path = Some("/readyz".into());
        assert!(!plan(&root, &post).is_refused());
        fs::remove_dir_all(&root).unwrap();

        // Mounted by hand: not added again. A route on a health path: refused.
        let root = project("health-hand");
        let library = fs::read_to_string(root.join("src/lib.rs")).unwrap().replace(
            &format!("    {REGISTER_MARKER}"),
            &format!("    let app = app.health_endpoints(HealthConfig::default())?;\n    {REGISTER_MARKER}"),
        );
        fs::write(root.join("src/lib.rs"), &library).unwrap();
        let planned = plan(&root, &Request::new(Kind::Adapter, "billing"));
        let changed = &planned
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap()
            .content;
        assert_eq!(changed.matches("health_endpoints(").count(), 1, "{changed}");
        // Not mounted, but a route takes /readyz: refused.
        let scaffold = include_str!("../../scaffold/lib.rs");
        fs::write(
            root.join("src/lib.rs"),
            scaffold.replace("\"/\"", "\"/readyz\""),
        )
        .unwrap();
        let refused = plan(&root, &Request::new(Kind::Adapter, "billing"));
        let codes: Vec<_> = refused
            .diagnostics
            .iter()
            .map(|d| d.code.as_str())
            .collect();
        assert_eq!(codes, ["FOX-G0006"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_command_names_the_project_and_is_quoted_for_a_shell() {
        assert_eq!(quote("/users/:id"), "/users/:id");
        assert_eq!(quote("../my-app"), "../my-app");
        assert_eq!(quote("my app"), "'my app'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote("$(rm -rf x)"), "'$(rm -rf x)'");
        assert_eq!(quote(""), "''");
        let root = project("command");
        let mut request = Request::new(Kind::Route, "users");
        assert_eq!(
            plan(&root, &request).command.as_deref(),
            Some("fox gen route users --method GET --path /users")
        );
        request.project = Some("projects/my app".into());
        request.force = true;
        assert_eq!(
            plan(&root, &request).command.as_deref(),
            Some(
                "fox gen route users --method GET --path /users --project 'projects/my app' --force"
            )
        );
        let parsed = parse(
            ["route", "users", "--project", "projects/my app"]
                .iter()
                .map(OsString::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.request.project.as_deref(), Some("projects/my app"));
        let shown = plan(&root, &parsed.request).to_human();
        assert!(
            shown.contains("Apply with: fox gen route users --method GET --path /users --project 'projects/my app' --write\n"),
            "{shown}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// A file system without hard links.
    fn no_links(error: io::ErrorKind) -> FileSystem {
        FileSystem {
            link: match error {
                io::ErrorKind::Unsupported => |_, _| Err(io::ErrorKind::Unsupported.into()),
                _ => |_, _| Err(io::ErrorKind::PermissionDenied.into()),
            },
            ..FileSystem::REAL
        }
    }

    #[test]
    fn without_hard_links_new_files_are_copied_without_overwriting() {
        for error in [io::ErrorKind::Unsupported, io::ErrorKind::PermissionDenied] {
            let root = project("copy");
            let planned = plan(&root, &Request::new(Kind::Route, "users"));
            write_with(&root, &planned, no_links(error)).unwrap();
            for file in &planned.files {
                assert_eq!(
                    fs::read_to_string(root.join(&file.path)).unwrap(),
                    file.content
                );
            }
            // No staged file is left.
            let left: Vec<_> = contents(&root)
                .into_iter()
                .filter(|(path, _)| path.to_string_lossy().contains(".fox-gen-"))
                .collect();
            assert!(left.is_empty(), "{left:?}");
            fs::remove_dir_all(&root).unwrap();
        }
        // A target that appears after the check is never overwritten.
        let root = project("copy-race");
        let planned = plan(&root, &Request::new(Kind::Route, "users"));
        let before = contents(&root);
        let link: fn(&Path, &Path) -> io::Result<()> = |_, target| {
            fs::write(target, "appeared\n")?;
            Err(io::ErrorKind::Unsupported.into())
        };
        let raced = FileSystem {
            link,
            ..FileSystem::REAL
        };
        let error = write_with(&root, &planned, raced).unwrap_err();
        assert_eq!(error.code, "FOX-G0014");
        let created = planned
            .files
            .iter()
            .position(|file| file.original.is_none())
            .unwrap();
        let target = root.join(&planned.files[created].path);
        assert_eq!(fs::read_to_string(&target).unwrap(), "appeared\n");
        fs::remove_file(&target).unwrap();
        let after: Vec<_> = contents(&root)
            .into_iter()
            .filter(|(path, _)| path.is_file())
            .collect();
        let before: Vec<_> = before
            .into_iter()
            .filter(|(path, _)| path.is_file())
            .collect();
        assert_eq!(after, before);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_target_written_before_a_later_failure_is_restored() {
        // The link works but the staged file cannot be removed: the target
        // already exists, so it must be undone with the rest.
        let root = project("unremovable");
        let planned = plan(&root, &Request::new(Kind::Adapter, "billing"));
        let before = contents(&root);
        let stuck = FileSystem {
            remove_staged: |_| Err(io::ErrorKind::PermissionDenied.into()),
            ..FileSystem::REAL
        };
        let error = write_with(&root, &planned, stuck).unwrap_err();
        assert_eq!(error.code, "FOX-G0014");
        assert!(error.message.contains("were restored"), "{}", error.message);
        assert_eq!(contents(&root), before);
        fs::remove_dir_all(&root).unwrap();
    }

    fn write(root: &Path, plan: &Plan) -> Result<(), Refusal> {
        write_with(root, plan, FileSystem::REAL)
    }

    /// The JSON of a plan, checked against the published schema.
    fn checked_json(plan: &Plan) -> serde_json::Value {
        let value = serde_json::to_value(plan).unwrap();
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/contracts/gen-plan-v1.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}\n{value:#}");
        value
    }

    #[test]
    fn a_failed_write_is_a_refused_plan() {
        let request = Request::new(Kind::Adapter, "billing");
        // FOX-G0013: a file changed between planning and writing.
        let root = project("failed-changed");
        let planned = plan(&root, &request);
        assert!(checked_json(&planned)["command"].is_string());
        fs::write(root.join("src/lib.rs"), "// edited meanwhile\n").unwrap();
        let changed = apply(&root, &request, planned, FileSystem::REAL);
        // FOX-G0014: writing failed after staging.
        let other = project("failed-io");
        let stuck = FileSystem {
            remove_staged: |_| Err(io::ErrorKind::PermissionDenied.into()),
            ..FileSystem::REAL
        };
        let failed = apply(&other, &request, plan(&other, &request), stuck);
        let mut diagnostics = serde_json::Value::Null;
        for (result, code) in [(changed, "FOX-G0013"), (failed, "FOX-G0014")] {
            let value = checked_json(&result);
            diagnostics = value["diagnostics"].clone();
            assert_eq!(value["diagnostics"][0]["code"], code);
            assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
            assert_eq!(value["mode"], "write");
            assert_eq!(value["written"], false);
            assert!(value["command"].is_null() && value["registers"].is_null());
            for field in ["features", "files", "next_steps"] {
                assert_eq!(value[field], serde_json::json!([]), "{field}");
            }
            assert!(result.to_human().contains(&format!("error[{code}]")));
        }
        // The schema rejects the old shape: diagnostics with a command.
        let mut mixed =
            serde_json::to_value(plan(&other, &Request::new(Kind::Route, "x"))).unwrap();
        mixed["diagnostics"] = diagnostics;
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/contracts/gen-plan-v1.schema.json"
        ))
        .unwrap();
        assert!(!jsonschema::validator_for(&schema).unwrap().is_valid(&mixed));
        // A successful write.
        let fresh = project("written");
        let written = apply(&fresh, &request, plan(&fresh, &request), FileSystem::REAL);
        let value = checked_json(&written);
        assert_eq!(value["written"], true);
        assert!(value["command"].is_string());
        for root in [root, other, fresh] {
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn adapter_timeouts_stay_within_the_health_total_timeout() {
        let mut request = Request::new(Kind::Adapter, "billing");
        request.timeout_ms = Some(MAX_TIMEOUT_MS);
        assert!(resolve(&request).is_ok());
        request.timeout_ms = Some(MAX_TIMEOUT_MS + 1);
        let errors = resolve(&request).err().unwrap();
        assert_eq!(errors[0].code, "FOX-G0012");
        assert!(errors[0].message.contains("total_timeout of 5 s"));
        // The default HealthConfig caps checks at the same 5 s (the health
        // feature is off in a default build of fox).
        #[cfg(feature = "health")]
        assert_eq!(
            fox_framework::health::HealthConfig::default().total_timeout,
            std::time::Duration::from_millis(MAX_TIMEOUT_MS)
        );
        let module = adapter_module(
            "billing",
            &resolve(&Request::new(Kind::Adapter, "billing")).unwrap(),
        );
        assert!(module.contains("pub const MAX_TIMEOUT: Duration = Duration::from_secs(5);"));
    }

    /// A minimal project made like `fox new`'s, in a fresh directory.
    fn project(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("fox-gen-unit-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"x\"\n\n[dependencies]\nfox-framework = \"2\"\n",
        )
        .unwrap();
        fs::write(
            root.join("src/lib.rs"),
            include_str!("../../scaffold/lib.rs"),
        )
        .unwrap();
        root.canonicalize().unwrap()
    }

    fn contents(root: &Path) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(directory) = stack.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.push((path.clone(), String::new()));
                    stack.push(path);
                } else {
                    out.push((path.clone(), fs::read_to_string(&path).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_file_changed_after_planning_refuses_the_write() {
        let root = project("changed");
        let plan = plan(&root, &Request::new(Kind::Route, "users"));
        assert!(!plan.is_refused(), "{:?}", plan.diagnostics);
        fs::write(root.join("src/lib.rs"), "// edited meanwhile\n").unwrap();
        let before = contents(&root);
        let error = write(&root, &plan).unwrap_err();
        assert_eq!(error.code, "FOX-G0013");
        assert_eq!(error.file.as_deref(), Some("src/lib.rs"));
        assert_eq!(contents(&root), before);
        fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_staging_leaves_the_project_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let root = project("staging");
        // src/routes exists but cannot be written, so the module cannot be
        // staged after Cargo.toml and src/lib.rs were.
        fs::create_dir(root.join("src/routes")).unwrap();
        let plan = plan(&root, &Request::new(Kind::Route, "users"));
        assert!(!plan.is_refused(), "{:?}", plan.diagnostics);
        let locked = root.join("src/routes");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(locked.join("probe"), "").is_ok() {
            // Running as root: permissions do not stop the write.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(&root).unwrap();
            return;
        }
        let before = contents(&root);
        let error = write(&root, &plan).unwrap_err();
        assert_eq!(error.code, "FOX-G0014");
        assert!(
            error.message.contains("nothing was written"),
            "{}",
            error.message
        );
        // No staged file is left behind and nothing changed.
        assert_eq!(contents(&root), before);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn restore_puts_back_what_a_partial_write_changed() {
        let root = project("restore");
        let plan = plan(&root, &Request::new(Kind::Adapter, "billing"));
        let before = contents(&root);
        write(&root, &plan).unwrap();
        assert_ne!(contents(&root), before);
        let every: Vec<usize> = (0..plan.files.len()).collect();
        assert!(restore(&root, &plan, &every));
        // Created directories are left empty; the files are as before.
        let files = |entries: Vec<(PathBuf, String)>| -> Vec<(PathBuf, String)> {
            entries
                .into_iter()
                .filter(|(path, _)| path.is_file())
                .collect()
        };
        assert_eq!(files(contents(&root)), files(before));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn options_are_parsed_strictly() {
        let parse = |args: &[&str]| parse(args.iter().map(OsString::from));
        let parsed = parse(&[
            "route", "users", "--method", "POST", "--path", "/u", "--write",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(parsed.request.method.as_deref(), Some("POST"));
        assert!(parsed.write && !parsed.json && !parsed.request.force);
        assert!(parse(&["route", "--help"]).unwrap().is_none());
        for args in [
            &[][..],
            &["view", "x"],
            &["route"],
            &["route", "a", "b"],
            &["route", "a", "--dry-run"],
            &["route", "a", "--timeout-ms", "5"],
            &["plugin", "a", "--method", "GET"],
            &["adapter", "a", "--path", "/x"],
            &["adapter", "a", "--timeout-ms", "soon"],
            &["route", "a", "--path"],
            &["route", "a", "--method", "GET", "--method", "GET"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
