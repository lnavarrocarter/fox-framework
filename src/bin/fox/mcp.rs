//! `fox mcp [--root <dir>]`: a Model Context Protocol server on stdio, so a
//! coding agent can check, describe and read the documentation of a Fox
//! project (docs/en/mcp.md).
//!
//! The protocol (version negotiation, JSON-RPC framing, cancellation) is
//! `rmcp`'s, the official Rust SDK. Stdout carries only protocol messages:
//! this module logs to stderr, and every process `fox_inspect` starts has
//! its stdin closed and its output captured. Every path argument is
//! resolved inside the root and refused if it leaves it. No tool writes
//! files: `fox_gen_plan` returns the plan `fox gen` would apply (its diffs
//! and contents) and never writes it; the agent applies it with
//! `fox gen ... --write` or its own edit tools.

use crate::{
    docs::{self, Lang},
    generate, inspect,
};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const USAGE: &str = "Usage: fox mcp [--root <dir>]

Runs a Model Context Protocol server on stdin/stdout for a coding agent.
The project root is <dir> (default: the current directory); every path a
tool receives must stay inside it. Logs go to stderr.

Tools: fox_check, fox_inspect (builds the project and runs its
examples/fox-describe.rs), fox_gen_plan (the dry run of fox gen),
fox_docs_search and fox_docs_read. No tool writes files. Setup for Claude
Code and other clients: docs/en/mcp.md.
";

/// The tool names, in the order `tools/list` returns them.
const TOOLS: [&str; 5] = [
    "fox_check",
    "fox_inspect",
    "fox_gen_plan",
    "fox_docs_search",
    "fox_docs_read",
];
/// The most bytes `fox_docs_read` returns as text.
const MAX_READ_BYTES: usize = 24_000;
const DEFAULT_LIMIT: u64 = 5;
const MAX_LIMIT: u64 = 20;
const MAX_QUERY_CHARS: usize = 200;
const MAX_PATH_CHARS: usize = 4096;
/// How many diagnostics the text summary of `fox_check` lists.
const SUMMARY_DIAGNOSTICS: usize = 20;
/// How long in-flight `fox_inspect` calls get to stop their processes when
/// the server shuts down.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

const INSTRUCTIONS: &str = "Fox tools for one project: the directory this server was started with (its root). Every path argument must stay inside that root. fox_check and the docs tools read nothing outside it (the guides are built into fox); fox_inspect runs cargo and project code, which can read more (see its description).
- Before using a Fox API or feature you have not checked in this session, call fox_docs_search, then fox_docs_read on the best section: the guides are the documentation of this fox version (lang \"es\" for Spanish). Every hit and read carries the guide's status, which says what kind of document it is (available, experimental, design, planned, reference or unlisted), and a notice. A non-null notice means the guide may describe things this version does not have: \"Design, not implemented in this fox version\" for an accepted design not built yet, a softer notice for a design document that may be only partly built. Do not trust a guide alone: verify the code you write from it with fox_check and the compiler (cargo build), and fox_inspect for the app as built.
- After editing .fox templates, fox.site.json or page data, call fox_check and fix every error; each diagnostic has a stable code (FOX-T0063...) and a hint.
- Before and after changing routes, middleware, plugins, health checks or configuration, call fox_inspect to see the app as built. It builds the project (writes target/) and runs the project's examples/fox-describe.rs, so it is not read-only, and it runs with this server's environment.
- To add a route, a plugin or an adapter to a project made by `fox new`, call fox_gen_plan: it returns every file to create or change, with diffs and full contents, or FOX-G diagnostics with hints. Apply the plan by running its `command` with --write in the project, then run its next_steps.
No tool writes or edits files.";

pub(crate) fn main(args: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = args;
    let mut root: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        } else if arg == "--root" {
            let Some(value) = args.next() else {
                return usage("--root requires a directory");
            };
            if root.replace(value.into()).is_some() {
                return usage("--root was given twice");
            }
        } else {
            return usage(&format!("unexpected argument {arg:?}"));
        }
    }
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let root = match root.canonicalize() {
        Ok(root) if root.is_dir() => root,
        Ok(root) => return usage(&format!("--root {} is not a directory", root.display())),
        Err(error) => return usage(&format!("cannot open --root {}: {error}", root.display())),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("fox mcp: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(serve(root));
    // Tokio reads stdin on a blocking thread that cannot be interrupted;
    // do not wait for it.
    runtime.shutdown_timeout(Duration::from_millis(200));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fox mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("fox mcp: {message}\n\n{USAGE}");
    ExitCode::from(2)
}

/// Serve until the client closes stdin or a termination signal arrives,
/// then stop every running `fox_inspect` call with what it started.
async fn serve(root: PathBuf) -> Result<(), String> {
    let server = FoxServer {
        root: Arc::new(root),
        shutdown: inspect::Cancel::default(),
        running: Arc::new(AtomicUsize::new(0)),
        inspect_lock: Arc::new(tokio::sync::Mutex::new(())),
    };
    let (shutdown, running) = (server.shutdown.clone(), server.running.clone());
    eprintln!(
        "fox mcp: fox {} serving {} on stdio",
        env!("CARGO_PKG_VERSION"),
        server.root.display()
    );
    let mut interrupts = inspect::Interrupts::listen().map_err(|error| error.to_string())?;
    let service = tokio::select! {
        service = server.serve(rmcp::transport::stdio()) => {
            service.map_err(|error| format!("the client did not initialize: {error}"))?
        }
        name = interrupts.next() => {
            eprintln!("fox mcp: stopped by {name}");
            return Ok(());
        }
    };
    let token = service.cancellation_token();
    tokio::select! {
        quit = service.waiting() => {
            if let Err(error) = quit {
                eprintln!("fox mcp: {error}");
            }
        }
        name = interrupts.next() => {
            eprintln!("fox mcp: stopped by {name}");
            token.cancel();
        }
    }
    shutdown.cancel();
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    while running.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

struct FoxServer {
    /// Canonical.
    root: Arc<PathBuf>,
    /// Set when the server shuts down: stops every `fox_inspect` run.
    shutdown: inspect::Cancel,
    /// `fox_inspect` runs on their own threads, counted here.
    running: Arc<AtomicUsize>,
    /// One `fox_inspect` at a time: two builds of a project wait on each
    /// other's cargo lock anyway, and would share the timeouts.
    inspect_lock: Arc<tokio::sync::Mutex<()>>,
}

/// A failed tool call: a stable code and a message that says what to do.
#[derive(Debug)]
struct ToolError {
    code: &'static str,
    message: String,
}

impl ToolError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn result(&self) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(format!(
            "error[{}]: {}",
            self.code, self.message
        ))])
    }
}

type ToolResult = Result<CallToolResult, ToolError>;

/// A result with `value` as structured content and `text` as its summary.
/// The first text block is `value` serialized, as the MCP specification
/// recommends for clients that read only `content`, so they get the whole
/// result too; the second is the summary.
fn structured(value: Value, text: String) -> CallToolResult {
    let mut result = CallToolResult::structured(value);
    result.content.push(ContentBlock::text(text));
    result
}

/// Parse a tool's arguments, refusing unknown fields and wrong types.
fn arguments<T: DeserializeOwned>(
    tool: &str,
    arguments: Option<JsonObject>,
) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default())).map_err(|error| {
        ToolError::new(
            "invalid_arguments",
            format!(
                "invalid arguments for {tool}: {error}. See the tool's inputSchema in tools/list."
            ),
        )
    })
}

/// A whole number argument within `1..=max`, or `default` when absent.
fn bounded(name: &str, value: Option<u64>, default: u64, max: u64) -> Result<u64, ToolError> {
    match value {
        None => Ok(default),
        Some(value) if (1..=max).contains(&value) => Ok(value),
        Some(value) => Err(ToolError::new(
            "invalid_arguments",
            format!("{name} must be between 1 and {max}, got {value}"),
        )),
    }
}

/// `path` as the server shows it: relative to the root.
fn shown(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".into(),
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

/// Resolve a path argument inside `root` (canonical): relative paths are
/// joined to it, absolute ones must name something inside it. `..` is
/// refused outright; the canonical form, with every link resolved, must
/// still be inside the root. `None`, `""` and `"."` are the root.
///
/// Returns the path as given (joined to the root, with `.` removed, links
/// not followed), which is what the tools use, so they see links as
/// `fox check` and `fox site build` do: a linked template is checked
/// through the manifest beside the link, and a linked `fox.site.json` is
/// reported as a link. The canonical form only decides confinement.
fn resolve(root: &Path, path: Option<&str>) -> Result<PathBuf, ToolError> {
    let outside = |what: String| {
        ToolError::new(
            "path_outside_root",
            format!(
                "{what}; every path must stay inside the project root {}. Pass a path relative to it, such as \"site\" or \"site/pages/index.fox\".",
                root.display()
            ),
        )
    };
    let Some(path) = path.filter(|path| !path.is_empty() && *path != ".") else {
        return Ok(root.to_path_buf());
    };
    if path.chars().count() > MAX_PATH_CHARS {
        return Err(ToolError::new(
            "invalid_arguments",
            format!("path is longer than {MAX_PATH_CHARS} characters"),
        ));
    }
    let given = Path::new(path);
    if given
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(outside(format!("path {path:?} contains `..`")));
    }
    // Without `..` (refused above), dropping `.` normalizes it lexically.
    let normal: PathBuf = given
        .components()
        .filter(|part| !matches!(part, Component::CurDir))
        .collect();
    let joined = if given.is_absolute() {
        normal
    } else {
        root.join(normal)
    };
    match joined.canonicalize() {
        // An absolute path that reaches the root through another name (a
        // link to it) is used in its canonical form.
        // Every prefix of the path as given must resolve inside the root
        // too: `a/c` may leave it through `a` and come back through `c`,
        // and what is read beside `a` would then be outside.
        Ok(real) if real.starts_with(root) && joined.starts_with(root) => {
            let mut prefix = root.to_path_buf();
            let relative = joined.strip_prefix(root).unwrap_or(Path::new(""));
            for part in relative.components() {
                prefix.push(part);
                match prefix.canonicalize() {
                    Ok(real) if real.starts_with(root) => {}
                    Ok(real) => {
                        return Err(outside(format!(
                            "path {path:?} passes through {}, a symbolic link to {}, which leaves the project root",
                            shown(root, &prefix),
                            real.display()
                        )));
                    }
                    Err(error) => {
                        return Err(ToolError::new(
                            "path_not_found",
                            format!(
                                "path {path:?} cannot be opened inside the project root {}: {error}",
                                root.display()
                            ),
                        ));
                    }
                }
            }
            Ok(joined)
        }
        Ok(real) if real.starts_with(root) => Ok(real),
        Ok(real) => Err(outside(format!(
            "path {path:?} resolves to {}, through a symbolic link that leaves the project root",
            real.display()
        ))),
        Err(_) if given.is_absolute() && !given.starts_with(root) => Err(outside(format!(
            "path {path:?} is outside the project root"
        ))),
        Err(error) => Err(ToolError::new(
            "path_not_found",
            format!(
                "path {path:?} cannot be opened inside the project root {}: {error}",
                root.display()
            ),
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckArgs {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    build_timeout_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenArgs {
    generator: generate::Kind,
    name: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    force: Option<bool>,
    #[serde(default)]
    project: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    lang: Option<Lang>,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    guide: String,
    #[serde(default)]
    lang: Option<Lang>,
    #[serde(default)]
    section: Option<String>,
}

fn object(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(object) => Arc::new(object),
        _ => unreachable!("schemas are objects"),
    }
}

const PATH_DESCRIPTION: &str = "A path relative to the project root (the server's --root); default: the root. `..`, absolute paths outside the root and symbolic links that leave it are refused.";

fn lang_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["en", "es"],
        "default": "en",
        "description": "The guide language: en (English, default) or es (Spanish)."
    })
}

/// A guide's status, as in `website/llms.json` (`unlisted` for a guide it
/// excludes).
fn status_schema() -> Value {
    json!({
        "enum": ["available", "experimental", "design", "planned", "reference", "unlisted"],
        "description": "The guide's status in the llms.txt catalog; unlisted for an internal guide the catalog leaves out."
    })
}

fn notice_schema() -> Value {
    json!({
        "enum": [docs::NOT_IMPLEMENTED, docs::DESIGN_DOCUMENT, null],
        "description": "Null, or a warning that the guide may describe things this fox version does not have: the first for a design not implemented yet, the second for a design or planned guide that may be only partly built."
    })
}

/// The `fox check --json` report (format_version 1).
fn report_schema() -> Value {
    let count = json!({"type": "integer", "minimum": 0});
    json!({
        "type": "object",
        "description": "The fox check --json report, format_version 1. A report with errors is a successful call: read summary.errors.",
        "required": ["format_version", "checks", "summary", "diagnostics"],
        "properties": {
            "format_version": {"const": 1},
            "checks": {
                "description": "The checks that ran and how many files each read, so a clean result says what it covers.",
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["name", "files"],
                    "properties": {"name": {"type": "string"}, "files": count}
                }
            },
            "summary": {
                "type": "object",
                "required": ["errors", "warnings", "infos"],
                "properties": {"errors": count, "warnings": count, "infos": count}
            },
            "diagnostics": {
                "description": "Sorted by file, position and code. file is relative to the checked path.",
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["code", "severity", "message", "hint", "file", "span", "source"],
                    "properties": {
                        "code": {"type": "string", "pattern": "^FOX-[A-Z][0-9]{4}$"},
                        "severity": {"enum": ["error", "warning", "info"]},
                        "message": {"type": "string"},
                        "hint": {"type": "string"},
                        "file": {"type": ["string", "null"]},
                        "span": {
                            "oneOf": [
                                {"type": "null"},
                                {
                                    "type": "object",
                                    "required": ["line", "column", "end_line", "end_column"],
                                    "properties": {
                                        "line": count, "column": count,
                                        "end_line": count, "end_column": count
                                    }
                                }
                            ]
                        },
                        "source": {"enum": ["template", "config", "contract", "project", "generator"]}
                    }
                }
            }
        }
    })
}

/// The part of an app description that every fox-framework version
/// prints within format_version 1. The full contract of this version
/// (docs/contracts/app-description-v1.schema.json) is stricter: it closes
/// `features` and requires fields an app built with an older beta may lack,
/// and a newer version may add fields. `fox_inspect` returns descriptions
/// of apps built with any version, so it declares and checks only this
/// core ([`description_problem`]), and leaves everything else open.
fn description_schema() -> Value {
    let text = json!({"type": "string", "minLength": 1});
    json!({
        "type": "object",
        "description": "A Fox app description, format_version 1, as `fox inspect --json` prints it. Only the core every fox-framework version prints is required; the full contract of this fox version is docs/contracts/app-description-v1.schema.json, and an app built with another version may add fields or lack some.",
        "required": ["format_version", "kind", "fox_version", "routes"],
        "properties": {
            "format_version": {"const": 1},
            "kind": {"const": "fox.app"},
            "fox_version": text,
            "features": {
                "description": "Enabled cargo features of the app's fox-framework, sorted.",
                "type": "array",
                "items": {"type": "string"}
            },
            "routes": {
                "description": "Sorted by path, then method.",
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["method", "path"],
                    "properties": {"method": text, "path": text}
                }
            },
            "middleware": {"description": "In the order they run.", "type": "array"}
        }
    })
}

/// What in `description` breaks [`description_schema`], if anything.
fn description_problem(description: &Value) -> Option<String> {
    let text = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    if !description.is_object() {
        return Some("description is not a JSON object".into());
    }
    if description["format_version"] != 1 {
        return Some("format_version is not 1".into());
    }
    if description["kind"] != "fox.app" {
        return Some("kind is not \"fox.app\"".into());
    }
    if !text(&description["fox_version"]) {
        return Some("fox_version is missing or not a non-empty string".into());
    }
    let Some(routes) = description["routes"].as_array() else {
        return Some("routes is missing or not an array".into());
    };
    for (index, route) in routes.iter().enumerate() {
        if !route.is_object() {
            return Some(format!("routes[{index}] is not an object"));
        }
        for field in ["method", "path"] {
            if !text(&route[field]) {
                return Some(format!(
                    "routes[{index}].{field} is missing or not a non-empty string"
                ));
            }
        }
    }
    if let Some(features) = description.get("features")
        && !features
            .as_array()
            .is_some_and(|features| features.iter().all(Value::is_string))
    {
        return Some("features is not an array of strings".into());
    }
    if description
        .get("middleware")
        .is_some_and(|middleware| !middleware.is_array())
    {
        return Some("middleware is not an array".into());
    }
    None
}

/// The `fox gen --json` plan contract, docs/contracts/gen-plan-v1.schema.json.
fn gen_plan_schema() -> Value {
    let mut schema: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/gen-plan-v1.schema.json"
    ))
    .expect("the plan schema is JSON");
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("$id");
    }
    schema
}

/// The tools, with their schemas and annotations, as `tools/list` shows them.
fn tools() -> Vec<Tool> {
    let section = json!({
        "type": "object",
        "required": ["heading", "anchor", "level"],
        "properties": {
            "heading": {"type": "string"},
            "anchor": {"type": "string"},
            "level": {"type": "integer", "minimum": 1, "maximum": 6}
        }
    });
    vec![
        Tool::new(
            "fox_check",
            "Check the Fox project files at a path and return every problem with a stable code (FOX-T0063...), its file, line and column, and a fix hint: the same report as `fox check --json`. It checks each fox.site.json (manifest, records, page templates, page data and bindings, an in-memory render, routes and assets); .fox files no fox.site.json references are listed as not checked (FOX-P0001), because their types are registered in Rust. Run it after editing .fox templates, fox.site.json or page data. Read-only: it never builds or runs code. Finding errors is a successful call; read summary.errors.",
            object(json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "maxLength": MAX_PATH_CHARS,
                        "description": format!("{PATH_DESCRIPTION} A directory, a fox.site.json or a .fox file.")
                    }
                },
                "additionalProperties": false
            })),
        )
        .with_title("Check a Fox project")
        .with_raw_output_schema(object(report_schema()))
        .with_annotations(
            ToolAnnotations::with_title("Check a Fox project")
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "fox_inspect",
            "Describe the Fox app as built: its routes, middleware in order, plugins, health checks, OpenAPI path, enabled features and config schema (never configuration values), the same JSON as `fox inspect --json`. NOT read-only: it builds the project with cargo (writes target/, may download dependencies) and runs the project's own examples/fox-describe.rs, which must print fox_framework::inspect::describe_json(&app) and exit without serving. That process is stopped, with everything it started, when it times out, when this call is cancelled, or 1 s after it prints the description. Only the fox-describe target is ever run. Its path must be inside the root, but cargo and the project code are not confined to it: cargo also reads a workspace Cargo.toml and .cargo/config.toml in the directories above the project (which can set a rustc wrapper or the target directory) and CARGO_HOME, and the build scripts, proc macros and fox-describe run with this server's environment and the user's permissions. Use it before and after changing routes, middleware, plugins, health checks or configuration. Calls run one at a time.",
            object(json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "maxLength": MAX_PATH_CHARS,
                        "description": format!("{PATH_DESCRIPTION} The directory with the project's Cargo.toml.")
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": inspect::MAX_TIMEOUT_SECONDS,
                        "default": inspect::DEFAULT_TIMEOUT.as_secs(),
                        "description": "How long examples/fox-describe.rs may run before it is stopped."
                    },
                    "build_timeout_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": inspect::MAX_BUILD_TIMEOUT_SECONDS,
                        "default": inspect::DEFAULT_BUILD_TIMEOUT.as_secs(),
                        "description": "How long cargo build may take before it is stopped. A first build with dependencies can take minutes."
                    }
                },
                "additionalProperties": false
            })),
        )
        .with_title("Describe a Fox app (builds and runs fox-describe)")
        .with_raw_output_schema(object(description_schema()))
        .with_annotations(
            ToolAnnotations::with_title("Describe a Fox app (builds and runs fox-describe)")
                .read_only(false)
                .destructive(false)
                .idempotent(false)
                .open_world(false),
        ),
        Tool::new(
            "fox_gen_plan",
            "Plan `fox gen route|plugin|adapter <name>` in a project made by `fox new` and return the plan, the same JSON as `fox gen ... --json` without --write: every file it would create or change, sorted by path, with a unified diff and the full new content, the `command` that applies it (run it with --write in the project), what it registers on the app, the features it enables and the next_steps to verify it. Read-only: it never writes, builds or runs anything. A refused plan (bad name, route already registered, existing module without force, missing `// fox:gen:` marker...) is a successful call with no files and FOX-G diagnostics, each with a hint; read diagnostics. A route is registered in src/lib.rs's `pub fn app` so fox_inspect lists it; a plugin follows the plugin ADR; an adapter follows the adapter contract. Every generated module has tests.",
            object(json!({
                "type": "object",
                "required": ["generator", "name"],
                "properties": {
                    "generator": {"enum": ["route", "plugin", "adapter"], "description": "What to generate."},
                    "name": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": generate::MAX_NAME_BYTES,
                        "description": "snake_case: a lowercase ASCII letter, then lowercase letters, digits and single `_`; not a Rust keyword. It names src/<routes|plugins|adapters>/<name>.rs."
                    },
                    "method": {"enum": generate::METHODS, "description": "route only: the HTTP method. Default GET."},
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": generate::MAX_PATH_BYTES,
                        "description": "route and plugin only: the route path, such as /users/:id (a plugin's takes no parameters). Default /<name with - for _>."
                    },
                    "depends_on": {
                        "type": "array",
                        "maxItems": generate::MAX_DEPENDENCIES,
                        "items": {"type": "string", "maxLength": generate::MAX_NAME_BYTES},
                        "description": "plugin only: names of plugins made by fox gen plugin and already registered, started before this one."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": generate::MAX_TIMEOUT_MS,
                        "default": generate::DEFAULT_TIMEOUT_MS,
                        "description": "adapter only: the default call and health check deadline, at most 5000 because the mounted health endpoints' total timeout (HealthConfig::default(), 5 s) caps every check."
                    },
                    "force": {"type": "boolean", "default": false, "description": "Plan replacing a generated module that already exists (action overwrite) instead of refusing with FOX-G0003."},
                    "project": {
                        "type": "string",
                        "maxLength": MAX_PATH_CHARS,
                        "description": format!("{PATH_DESCRIPTION} The directory with the project's Cargo.toml.")
                    }
                },
                "additionalProperties": false
            })),
        )
        .with_title("Plan a Fox generator (dry run, never writes)")
        .with_raw_output_schema(object(gen_plan_schema()))
        .with_annotations(
            ToolAnnotations::with_title("Plan a Fox generator (dry run, never writes)")
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "fox_docs_search",
            "Search the Fox guides embedded in this fox binary (the documentation of this exact version, offline) and return the best sections: guide name, its status and notice, section heading and anchor, a short snippet and a score. The status says what kind of document the guide is; a non-null notice means it may describe things this version does not have, so verify code written from it with fox_check and the compiler. Matching is by whole words and word prefixes, case-insensitive; sections with more query words rank first, then headings over text. Follow up with fox_docs_read {guide, section} to read one. Read-only.",
            object(json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_QUERY_CHARS,
                        "description": "Words to look for, such as \"route middleware order\" or \"health readiness\"."
                    },
                    "lang": lang_schema(),
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIMIT,
                        "default": DEFAULT_LIMIT,
                        "description": "How many sections to return."
                    }
                },
                "additionalProperties": false
            })),
        )
        .with_title("Search the Fox guides")
        .with_raw_output_schema(object(json!({
            "type": "object",
            "required": ["query", "lang", "results"],
            "properties": {
                "query": {"type": "string"},
                "lang": {"enum": ["en", "es"]},
                "results": {
                    "type": "array",
                    "maxItems": MAX_LIMIT,
                    "items": {
                        "type": "object",
                        "required": ["guide", "status", "notice", "section", "anchor", "snippet", "score", "matched_terms"],
                        "properties": {
                            "guide": {"type": "string"},
                            "status": status_schema(),
                            "notice": notice_schema(),
                            "section": {"type": "string", "description": "The section heading; empty for text before a guide's first heading."},
                            "anchor": {"type": "string"},
                            "snippet": {"type": "string"},
                            "score": {"type": "integer", "minimum": 0},
                            "matched_terms": {"type": "integer", "minimum": 1}
                        }
                    }
                }
            }
        })))
        .with_annotations(
            ToolAnnotations::with_title("Search the Fox guides")
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        Tool::new(
            "fox_docs_read",
            format!(
                "Read a Fox guide embedded in this fox binary, or one section of it with its subsections, as Markdown, with the guide's status and notice. A non-null notice (such as \"{}\") means the guide may describe things this version does not have; text then starts with a line quoting it, for a whole guide and a section alike. Verify code written from it with fox_check and the compiler. Text over {MAX_READ_BYTES} bytes is cut at a line end, with truncated: true; then read a section from the sections list. An unknown guide or section is an error that lists the valid ones. Read-only.",
                docs::NOT_IMPLEMENTED
            ),
            object(json!({
                "type": "object",
                "required": ["guide"],
                "properties": {
                    "guide": {
                        "type": "string",
                        "enum": docs::names(),
                        "description": "The guide name, as fox_docs_search returns it (such as getting-started or inspect)."
                    },
                    "lang": lang_schema(),
                    "section": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_QUERY_CHARS,
                        "description": "A section heading or anchor, as fox_docs_search returns it (case-insensitive). Default: the whole guide."
                    }
                },
                "additionalProperties": false
            })),
        )
        .with_title("Read a Fox guide")
        .with_raw_output_schema(object(json!({
            "type": "object",
            "required": ["guide", "status", "notice", "lang", "section", "text", "bytes", "truncated", "sections"],
            "properties": {
                "guide": {"type": "string"},
                "status": status_schema(),
                "notice": notice_schema(),
                "lang": {"enum": ["en", "es"]},
                "section": {"type": ["string", "null"], "description": "The heading read, or null for the whole guide."},
                "text": {"type": "string", "description": "Markdown: for a guide with a notice, a \"> notice\" line and a blank line, then at most the first bytes of the guide or section."},
                "bytes": {"type": "integer", "minimum": 0, "description": "The full size of the guide or section, in bytes."},
                "truncated": {"type": "boolean"},
                "sections": {
                    "description": "The guide's headings of levels 1 to 3, to read one with section.",
                    "type": "array",
                    "items": section
                }
            }
        })))
        .with_annotations(
            ToolAnnotations::with_title("Read a Fox guide")
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
    ]
}

/// Counts a running `fox_inspect` thread until dropped.
struct Running(Arc<AtomicUsize>);

impl Running {
    fn start(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FoxServer {
    async fn check(&self, args: CheckArgs) -> ToolResult {
        let path = resolve(&self.root, args.path.as_deref())?;
        let root = self.root.clone();
        let shown_path = shown(&root, &path);
        let checked = path.clone();
        let report = tokio::task::spawn_blocking(move || {
            fox_framework::diagnostics::check_project_within(&checked, root.as_path())
        })
        .await
        .map_err(|error| ToolError::new("internal", error.to_string()))?
        .map_err(|error| {
            ToolError::new(
                "cannot_check",
                format!(
                    "cannot check {shown_path}: {error}. Pass a directory, a fox.site.json or a .fox file."
                ),
            )
        })?;
        let mut text = format!(
            "fox check {shown_path}: {} errors, {} warnings, {} infos. Checks: {}.\n",
            report.summary.errors,
            report.summary.warnings,
            report.summary.infos,
            report
                .checks
                .iter()
                .map(|check| format!("{} ({} files)", check.name, check.files))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for diagnostic in report.diagnostics.iter().take(SUMMARY_DIAGNOSTICS) {
            let place = match (&diagnostic.file, diagnostic.span) {
                (Some(file), Some(span)) => format!(" {file}:{}:{}", span.line, span.column),
                (Some(file), None) => format!(" {file}"),
                _ => String::new(),
            };
            let severity = serde_json::to_value(diagnostic.severity)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            text += &format!(
                "{severity}[{}]{place}: {} Hint: {}\n",
                diagnostic.code, diagnostic.message, diagnostic.hint
            );
        }
        if report.diagnostics.len() > SUMMARY_DIAGNOSTICS {
            text += &format!(
                "... and {} more in the JSON above.\n",
                report.diagnostics.len() - SUMMARY_DIAGNOSTICS
            );
        }
        let value = serde_json::to_value(&report)
            .map_err(|error| ToolError::new("internal", error.to_string()))?;
        Ok(structured(value, text))
    }

    async fn inspect(&self, args: InspectArgs, context: &RequestContext<RoleServer>) -> ToolResult {
        let directory = resolve(&self.root, args.path.as_deref())?;
        let mut options = inspect::Options::new(directory);
        options.timeout = Duration::from_secs(bounded(
            "timeout_seconds",
            args.timeout_seconds,
            inspect::DEFAULT_TIMEOUT.as_secs(),
            inspect::MAX_TIMEOUT_SECONDS,
        )?);
        options.build_timeout = Duration::from_secs(bounded(
            "build_timeout_seconds",
            args.build_timeout_seconds,
            inspect::DEFAULT_BUILD_TIMEOUT.as_secs(),
            inspect::MAX_BUILD_TIMEOUT_SECONDS,
        )?);
        let cancelled = || ToolError::new("cancelled", "the call was cancelled before it ran");
        let _turn = tokio::select! {
            turn = self.inspect_lock.lock() => turn,
            _ = context.ct.cancelled() => return Err(cancelled()),
        };
        if self.shutdown.is_cancelled() {
            return Err(cancelled());
        }
        let call = inspect::Cancel::default();
        let cancels = vec![call.clone(), self.shutdown.clone()];
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        let running = Running::start(&self.running);
        // The run blocks on its own runtime, so it gets its own thread.
        std::thread::spawn(move || {
            let _running = running;
            let result = inspect::Session::cancellable(cancels)
                .map_err(|error| ToolError::new("io", error.to_string()))
                .and_then(|mut session| {
                    inspect::describe_app(&options, &mut session).map_err(inspect_error)
                });
            let _ = sender.send(result);
        });
        let result = tokio::select! {
            result = &mut receiver => result,
            _ = context.ct.cancelled() => {
                call.cancel();
                // Wait until the run has stopped its processes.
                receiver.await
            }
        };
        let description = result
            .map_err(|_| ToolError::new("internal", "the inspect run ended without a result"))??;
        if let Some(problem) = description_problem(&description) {
            return Err(ToolError::new(
                "invalid_description",
                format!(
                    "the describe target printed a Fox app description in which {problem}, so it is not what format_version 1 guarantees. Build examples/fox-describe.rs with fox_framework::inspect::describe_json(&app), and use a fox CLI from the app's fox-framework version; `fox inspect --json` in the project shows the raw output."
                ),
            ));
        }
        let text = inspect::summary(&description);
        Ok(structured(description, text))
    }

    fn gen_plan(&self, args: GenArgs) -> ToolResult {
        let only = |field: &str, given: bool, kinds: &[generate::Kind]| {
            if given && !kinds.contains(&args.generator) {
                Err(ToolError::new(
                    "invalid_arguments",
                    format!(
                        "{field} does not apply to generator {:?}; see the tool's inputSchema",
                        args.generator.word()
                    ),
                ))
            } else {
                Ok(())
            }
        };
        use generate::Kind::{Adapter, Plugin, Route};
        only("method", args.method.is_some(), &[Route])?;
        only("path", args.path.is_some(), &[Route, Plugin])?;
        only("depends_on", args.depends_on.is_some(), &[Plugin])?;
        only("timeout_ms", args.timeout_ms.is_some(), &[Adapter])?;
        if args.name.len() > generate::MAX_NAME_BYTES * 4 {
            return Err(ToolError::new(
                "invalid_arguments",
                "name is far longer than any valid name",
            ));
        }
        let directory = resolve(&self.root, args.project.as_deref())?;
        let mut request = generate::Request::new(args.generator, args.name);
        request.method = args.method;
        request.path = args.path;
        request.depends_on = args.depends_on.unwrap_or_default();
        request.timeout_ms = args.timeout_ms;
        request.force = args.force.unwrap_or(false);
        let plan = match generate::project_root(&directory) {
            Ok(root) => {
                // The agent may run the command from any directory.
                request.project = Some(root.display().to_string());
                generate::plan(&root, &request)
            }
            Err(diagnostic) => generate::Plan::refused(&request, vec![*diagnostic]),
        };
        let text = if plan.is_refused() {
            plan.to_human()
        } else {
            let files = plan
                .files
                .iter()
                .map(|file| format!("{} {}", file.action_word(), file.path))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "fox gen {} {} in {} (dry run, nothing written) would {files}. Apply it with: {} --write\nThen run: {}\n",
                plan.generator.word(),
                plan.name,
                shown(&self.root, &directory),
                plan.command.as_deref().unwrap_or_default(),
                plan.next_steps.join(" && ")
            )
        };
        let value = serde_json::to_value(&plan)
            .map_err(|error| ToolError::new("internal", error.to_string()))?;
        Ok(structured(value, text))
    }

    fn docs_search(&self, args: SearchArgs) -> ToolResult {
        let lang = args.lang.unwrap_or_default();
        let limit = bounded("limit", args.limit, DEFAULT_LIMIT, MAX_LIMIT)? as usize;
        if args.query.chars().count() > MAX_QUERY_CHARS {
            return Err(ToolError::new(
                "invalid_arguments",
                format!("query is longer than {MAX_QUERY_CHARS} characters"),
            ));
        }
        let terms = docs::terms(&args.query);
        if terms.is_empty() {
            return Err(ToolError::new(
                "invalid_arguments",
                "query has no words to search for; pass words such as \"health readiness\"",
            ));
        }
        let hits = docs::search(&terms, lang, limit);
        let mut text = if hits.is_empty() {
            format!(
                "No section of the {} guides matches {:?}. Try other or fewer words, or lang \"{}\".\n",
                lang.code(),
                args.query,
                if lang == Lang::En { "es" } else { "en" }
            )
        } else {
            format!(
                "{} sections of the {} guides match {:?} (read one with fox_docs_read):\n",
                hits.len(),
                lang.code(),
                args.query
            )
        };
        for (index, hit) in hits.iter().enumerate() {
            let status = match hit.notice {
                Some(notice) => format!("{}; {notice}", hit.status),
                None => hit.status.to_owned(),
            };
            text += &format!(
                "{}. guide {:?} [{status}], section {:?} (score {}): {}\n",
                index + 1,
                hit.guide,
                hit.section,
                hit.score,
                hit.snippet
            );
        }
        let value = json!({"query": args.query, "lang": lang.code(), "results": hits});
        Ok(structured(value, text))
    }

    fn docs_read(&self, args: ReadArgs) -> ToolResult {
        let lang = args.lang.unwrap_or_default();
        let guide = docs::guide(&args.guide).ok_or_else(|| {
            ToolError::new(
                "unknown_guide",
                format!(
                    "there is no guide {:?}. The guides are: {}.",
                    args.guide,
                    docs::names().join(", ")
                ),
            )
        })?;
        let text = guide.text(lang);
        let headings: Vec<_> = docs::sections(text)
            .into_iter()
            .filter(|section| (1..=3).contains(&section.level))
            .collect();
        let (section, start, end) = match &args.section {
            None => (None, 0, text.len()),
            Some(wanted) => {
                let (heading, start, end) = docs::find_section(text, wanted).ok_or_else(|| {
                    ToolError::new(
                        "unknown_section",
                        format!(
                            "the {} guide {:?} has no section {wanted:?}. Its sections: {}.",
                            lang.code(),
                            guide.name,
                            headings
                                .iter()
                                .map(|section| format!("{:?}", section.heading))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    )
                })?;
                (Some(heading), start, end)
            }
        };
        let full = &text[start..end];
        // The notice line starts the text, within the same byte limit.
        let notice = guide.notice_line().unwrap_or_default();
        let (body, truncated) = cut(full, MAX_READ_BYTES - notice.len());
        let body = format!("{notice}{body}");
        let mut shown_text = body.clone();
        if truncated {
            shown_text += &format!(
                "\n\n[Truncated: showed {} of {} bytes. Read a section with fox_docs_read {{\"guide\": {:?}, \"section\": \"<heading>\"}}; the headings are in sections.]\n",
                body.len() - notice.len(),
                full.len(),
                guide.name
            );
        }
        let sections: Vec<Value> = headings
            .iter()
            .map(|section| {
                json!({"heading": section.heading, "anchor": section.anchor, "level": section.level})
            })
            .collect();
        let value = json!({
            "guide": guide.name,
            "status": guide.status,
            "notice": guide.notice(),
            "lang": lang.code(),
            "section": section,
            "text": body,
            "bytes": full.len(),
            "truncated": truncated,
            "sections": sections,
        });
        Ok(structured(value, shown_text))
    }
}

/// `text` cut to at most `max` bytes at a line end (or a character
/// boundary when the first line is longer), and whether it was cut.
fn cut(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').map_or(end, |line| line + 1);
    (&text[..end], true)
}

/// An inspect failure as a tool error, with what to change in the call.
fn inspect_error(error: inspect::InspectError) -> ToolError {
    use inspect::ErrorKind;
    let next = match error.kind {
        ErrorKind::BuildTimeout => {
            " In fox_inspect, raise build_timeout_seconds, or run `cargo build` in the project once."
        }
        ErrorKind::TargetTimeout => {
            " In fox_inspect, raise timeout_seconds if the app needs longer to build its description."
        }
        ErrorKind::NoDescribeTarget | ErrorKind::OptInRequired => {
            " fox_inspect runs only a fox-describe example or binary, so add examples/fox-describe.rs; it never runs another binary."
        }
        ErrorKind::AmbiguousTarget => {
            " fox_inspect cannot choose a package: pass the package's directory as path."
        }
        _ => "",
    };
    ToolError::new(error.kind.code(), format!("{error}{next}"))
}

impl ServerHandler for FoxServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("fox", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let result = match name {
            "fox_check" => match arguments(name, request.arguments) {
                Ok(args) => self.check(args).await,
                Err(error) => Err(error),
            },
            "fox_inspect" => match arguments(name, request.arguments) {
                Ok(args) => self.inspect(args, &context).await,
                Err(error) => Err(error),
            },
            "fox_gen_plan" => {
                arguments(name, request.arguments).and_then(|args| self.gen_plan(args))
            }
            "fox_docs_search" => {
                arguments(name, request.arguments).and_then(|args| self.docs_search(args))
            }
            "fox_docs_read" => {
                arguments(name, request.arguments).and_then(|args| self.docs_read(args))
            }
            other => {
                return Err(McpError::invalid_params(
                    format!("unknown tool {other:?}; the tools are {}", TOOLS.join(", ")),
                    None,
                ));
            }
        };
        if let Err(error) = &result {
            eprintln!("fox mcp: {name}: error[{}]", error.code);
        }
        Ok(result.unwrap_or_else(|error| error.result()).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_listed_with_a_closed_input_schema() {
        let tools = tools();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names, TOOLS);
        for tool in &tools {
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
            assert_eq!(
                tool.input_schema["additionalProperties"], false,
                "{}",
                tool.name
            );
            assert!(tool.output_schema.is_some(), "{}", tool.name);
            assert!(tool.annotations.is_some(), "{}", tool.name);
        }
    }

    /// Every property in a schema is accepted by its argument struct, and
    /// anything else is refused, so schemas and parsing cannot drift.
    #[test]
    fn schemas_and_argument_parsing_agree() {
        fn accepts<T: DeserializeOwned>(tool: &Tool, sample: Value) {
            let properties = tool.input_schema["properties"].as_object().unwrap();
            let keys: Vec<_> = sample.as_object().unwrap().keys().collect();
            assert_eq!(keys, properties.keys().collect::<Vec<_>>(), "{}", tool.name);
            let Value::Object(sample) = sample else {
                unreachable!()
            };
            assert!(
                arguments::<T>(&tool.name, Some(sample.clone())).is_ok(),
                "{}",
                tool.name
            );
            let mut extra = sample;
            extra.insert("unexpected".into(), json!(1));
            let error = arguments::<T>(&tool.name, Some(extra)).err().unwrap();
            assert!(
                error.message.contains("unknown field `unexpected`"),
                "{}",
                error.message
            );
        }
        let tools = tools();
        accepts::<CheckArgs>(&tools[0], json!({"path": "site"}));
        accepts::<InspectArgs>(
            &tools[1],
            json!({"build_timeout_seconds": 60, "path": ".", "timeout_seconds": 5}),
        );
        accepts::<GenArgs>(
            &tools[2],
            json!({"depends_on": ["a"], "force": false, "generator": "plugin", "method": "GET", "name": "x", "path": "/x", "project": ".", "timeout_ms": 5}),
        );
        accepts::<SearchArgs>(
            &tools[3],
            json!({"lang": "es", "limit": 3, "query": "rutas"}),
        );
        accepts::<ReadArgs>(
            &tools[4],
            json!({"guide": "inspect", "lang": "en", "section": "Usage"}),
        );
    }

    /// `description_problem` accepts exactly what `description_schema`
    /// accepts.
    #[test]
    fn the_description_check_matches_its_schema() {
        let validator = jsonschema::validator_for(&description_schema()).unwrap();
        let core =
            json!({"format_version": 1, "kind": "fox.app", "fox_version": "2.0.0", "routes": []});
        let with = |key: &str, value: Value| {
            let mut sample = core.clone();
            sample[key] = value;
            sample
        };
        let without = |key: &str| {
            let mut sample = core.clone();
            sample.as_object_mut().unwrap().remove(key);
            sample
        };
        let representative: Value =
            serde_json::from_str(include_str!("../../../tests/inspect/representative.json"))
                .unwrap();
        for (sample, valid) in [
            (core.clone(), true),
            (representative, true),
            (with("features", json!(["server", "quantum"])), true),
            (with("future_field", json!({"x": 1})), true),
            (
                with(
                    "routes",
                    json!([{"method": "GET", "path": "/", "since": "3"}]),
                ),
                true,
            ),
            (without("routes"), false),
            (without("kind"), false),
            (without("fox_version"), false),
            (with("format_version", json!(2)), false),
            (with("kind", json!("fox.plugins")), false),
            (with("fox_version", json!("")), false),
            (with("routes", json!({})), false),
            (with("routes", json!([{"method": "GET"}])), false),
            (with("routes", json!([{"method": "GET", "path": 1}])), false),
            (with("routes", json!(["GET /"])), false),
            (with("features", json!([1])), false),
            (with("middleware", json!({})), false),
            (json!([]), false),
        ] {
            assert_eq!(validator.is_valid(&sample), valid, "schema: {sample}");
            assert_eq!(
                description_problem(&sample).is_none(),
                valid,
                "check: {sample}"
            );
        }
    }

    #[test]
    fn long_text_is_cut_at_a_line_end() {
        assert_eq!(cut("short", 10), ("short", false));
        assert_eq!(cut("one\ntwo\nthree", 9), ("one\ntwo\n", true));
        assert_eq!(cut("ééééé", 3), ("é", true));
    }
}
