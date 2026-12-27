//! `fox inspect`: build the project's describe target, run it, and print
//! the app description it prints.
//!
//! The safe default is a dedicated target named `fox-describe` (an example,
//! preferred, or a binary) that builds the app with the same function as
//! `main` and prints `fox_framework::inspect::describe_json`, without
//! serving. Another binary is run only when the user names it with
//! `--bin <name>` and accepts the risk with `--assume-opt-in`, or names an
//! example with `--example <name>`. See docs/en/inspect.md.

use serde_json::Value;
use std::{
    error::Error,
    ffi::OsString,
    fmt,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const FORMAT_VERSION: u64 = 1;
/// The `kind` of an app description (`AppDescription::KIND`).
const DESCRIPTION_KIND: &str = "fox.app";
/// The describe target `fox inspect` looks for.
const DESCRIBE_TARGET: &str = "fox-describe";
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(600);
pub(crate) const MAX_BUILD_TIMEOUT_SECONDS: u64 = 86_400;
const METADATA_TIMEOUT: Duration = Duration::from_secs(120);
/// How often a run is checked for a process stopped by terminal input.
const STOPPED_CHECK: Duration = Duration::from_millis(200);
/// How long output is still collected after the process has ended.
const READ_GRACE: Duration = Duration::from_secs(5);
pub(crate) const MAX_TIMEOUT_SECONDS: u64 = 3600;
const GUIDE: &str = "https://lnavarrocarter.github.io/fox-framework/en/inspect.html";
const RISK: &str = "Risk: that binary runs, and may start serving, until it prints a description or --timeout passes; if it is still running 1 s after printing one, or at the timeout, it is stopped with every process it started.";
/// How long a describe target may keep running after printing a complete
/// description line before it is stopped, so a target that exits on its own
/// right after printing is not killed (and what it started is left alone).
const DESCRIBED_GRACE: Duration = Duration::from_secs(1);

/// Cargo options `fox inspect` passes itself, refused after `--`.
const OWN_CARGO_OPTIONS: [&str; 2] = ["--manifest-path", "--message-format"];

pub(crate) const USAGE: &str = "fox inspect [<directory>] [--json] [--timeout <seconds>] [--build-timeout <seconds>] [--assume-opt-in] [-- <cargo build arguments>]";

/// What to describe and how long each step may take. `fox inspect` parses
/// it from its arguments; `fox mcp` builds it with [`Options::new`].
pub(crate) struct Options {
    directory: PathBuf,
    json: bool,
    pub(crate) timeout: Duration,
    pub(crate) build_timeout: Duration,
    /// Accept running the binary named with `-- --bin <name>`.
    assume_opt_in: bool,
    cargo_args: Vec<OsString>,
}

impl Options {
    /// Describe the project in `directory` through its `fox-describe`
    /// target, with the default timeouts and no extra cargo arguments.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            json: false,
            timeout: DEFAULT_TIMEOUT,
            build_timeout: DEFAULT_BUILD_TIMEOUT,
            assume_opt_in: false,
            cargo_args: Vec::new(),
        }
    }
}

/// What kind of failure an [`InspectError`] is, so a caller (such as the
/// `fox_inspect` MCP tool) can act on it without parsing the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// Invalid options or cargo arguments.
    Usage,
    /// The directory has no `Cargo.toml`.
    NotAProject,
    /// No `fox-describe` example or binary: nothing safe to run.
    NoDescribeTarget,
    /// A binary was named without `--assume-opt-in`.
    OptInRequired,
    /// Several packages have the target; one must be chosen.
    AmbiguousTarget,
    /// `cargo metadata` failed, timed out or printed something unreadable.
    Metadata,
    /// `cargo build` failed or did not report the executable.
    BuildFailed,
    /// `cargo build` did not finish within the build timeout.
    BuildTimeout,
    /// The describe target did not print a description within the timeout.
    TargetTimeout,
    /// The describe target failed before printing a description.
    TargetFailed,
    /// The describe target exited without printing a valid description.
    NoDescription,
    /// The description's `format_version` is not the one this fox reads.
    UnsupportedFormat,
    /// A signal or a cancel request stopped the run.
    Interrupted,
    /// A process stopped waiting for terminal input.
    TerminalInput,
    /// A process could not be started or waited for.
    Io,
}

impl ErrorKind {
    /// A stable, machine-readable name for the kind.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::NotAProject => "not_a_project",
            Self::NoDescribeTarget => "no_describe_target",
            Self::OptInRequired => "opt_in_required",
            Self::AmbiguousTarget => "ambiguous_target",
            Self::Metadata => "cargo_metadata_failed",
            Self::BuildFailed => "build_failed",
            Self::BuildTimeout => "build_timeout",
            Self::TargetTimeout => "describe_timeout",
            Self::TargetFailed => "describe_failed",
            Self::NoDescription => "no_description",
            Self::UnsupportedFormat => "unsupported_format_version",
            Self::Interrupted => "interrupted",
            Self::TerminalInput => "terminal_input",
            Self::Io => "io",
        }
    }
}

/// Why the app could not be described: a kind and the message `fox inspect`
/// prints, which says what to do next.
#[derive(Debug)]
pub(crate) struct InspectError {
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub(crate) kind: ErrorKind,
    message: String,
}

impl InspectError {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for InspectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for InspectError {}

/// The value of `--name <seconds>`, within `1..=max`.
fn seconds(name: &str, value: Option<OsString>, max: u64) -> Result<Duration, Box<dyn Error>> {
    value
        .and_then(|value| value.to_str()?.parse::<u64>().ok())
        .filter(|seconds| (1..=max).contains(seconds))
        .map(Duration::from_secs)
        .ok_or_else(|| format!("{name} requires a number of seconds between 1 and {max}").into())
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Options, Box<dyn Error>> {
    let mut options = Options {
        directory: PathBuf::from("."),
        json: false,
        timeout: DEFAULT_TIMEOUT,
        build_timeout: DEFAULT_BUILD_TIMEOUT,
        assume_opt_in: false,
        cargo_args: Vec::new(),
    };
    let mut directory = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            options.cargo_args = args.by_ref().collect();
            if let Some(arg) = options.cargo_args.iter().find_map(|arg| {
                let arg = arg.to_string_lossy();
                OWN_CARGO_OPTIONS
                    .iter()
                    .any(|own| arg == *own || arg.starts_with(&format!("{own}=")))
                    .then_some(arg)
            }) {
                return Err(format!(
                    "fox inspect sets cargo's --manifest-path and --message-format itself, so {arg:?} cannot follow --; pass the project's directory instead: fox inspect <directory>\nusage: {USAGE}"
                )
                .into());
            }
        } else if arg == "--json" {
            options.json = true;
        } else if arg == "--assume-opt-in" {
            options.assume_opt_in = true;
        } else if arg == "--timeout" {
            options.timeout = seconds("--timeout", args.next(), MAX_TIMEOUT_SECONDS)?;
        } else if arg == "--build-timeout" {
            options.build_timeout =
                seconds("--build-timeout", args.next(), MAX_BUILD_TIMEOUT_SECONDS)?;
        } else if arg.to_string_lossy().starts_with('-') {
            return Err(format!("unknown inspect option {arg:?}\nusage: {USAGE}").into());
        } else if directory.replace(PathBuf::from(arg)).is_some() {
            return Err(format!("inspect takes one directory\nusage: {USAGE}").into());
        }
    }
    if let Some(directory) = directory {
        options.directory = directory;
    }
    Ok(options)
}

pub(crate) fn command(args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn Error>> {
    let options = parse(args)?;
    // One runtime and one set of signal listeners for every process this
    // command runs, so a signal between two runs is never lost.
    let mut session = Session::new()?;
    let description = describe_app(&options, &mut session)?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&description)?);
    } else {
        print!("{}", summary(&description));
    }
    Ok(())
}

/// Build the project's describe target, run it and return the app
/// description it printed, or why it could not. Nothing is printed to
/// stdout: `fox inspect` prints the result, `fox mcp` returns it. Every
/// process runs with stdin closed and its stdout and stderr captured.
pub(crate) fn describe_app(
    options: &Options,
    session: &mut Session,
) -> Result<Value, InspectError> {
    let description = describe(options, session)?;
    // Every run has ended; a signal received since the last one (while its
    // output was parsed, for example) still stops the command.
    if let Some(name) = session.pending() {
        return Err(InspectError::new(
            ErrorKind::Interrupted,
            format!("interrupted by {name}; the description was not printed"),
        ));
    }
    Ok(description)
}

fn describe(options: &Options, session: &mut Session) -> Result<Value, InspectError> {
    let missing = || {
        InspectError::new(
            ErrorKind::NotAProject,
            format!(
                "{} has no Cargo.toml; run fox inspect in a Fox project or pass its directory",
                options.directory.display()
            ),
        )
    };
    // Absolute, because cargo and the app run with it as working directory.
    let directory = &canonical_plain(&options.directory).map_err(|_| missing())?;
    let manifest = directory.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(missing());
    }
    let target = choose_target(&manifest, directory, options, session)?;
    let executable = build(
        &manifest,
        directory,
        &options.cargo_args,
        &target,
        options.build_timeout,
        session,
    )?;
    let output = run_bounded(
        session,
        Command::new(&executable).current_dir(directory),
        options.timeout,
        Scope::Target,
    )?;
    let what = format!("the {} `{}`", target.kind, target.name);
    let Some(output) = output else {
        return Err(InspectError::new(
            ErrorKind::TargetTimeout,
            format!(
                "{what} did not print a description within {} s and was stopped, with every process it started; a describe target must print the description and exit without serving. See {GUIDE}",
                options.timeout.as_secs()
            ),
        ));
    };
    // A target stopped after describing itself was killed on purpose.
    if !output.status.success() && !output.described {
        return Err(InspectError::new(
            ErrorKind::TargetFailed,
            format!(
                "{what} failed ({}):\n{}",
                output.status,
                tail(&output.stderr)
            ),
        ));
    }
    let Some(description) = description_in(&String::from_utf8_lossy(&output.stdout)) else {
        let cut = if output.cut_short {
            "; its output was cut short: a process it started outside its process group (such as a setsid daemon) kept stdout open, so only what was read within 5 s of its exit was checked"
        } else {
            ""
        };
        return Err(InspectError::new(
            ErrorKind::NoDescription,
            format!(
                "{what} exited without printing a Fox app description{cut}; it should print fox_framework::inspect::describe_json(&app). See {GUIDE}"
            ),
        ));
    };
    match description["format_version"].as_u64() {
        Some(FORMAT_VERSION) if description["routes"].is_array() => Ok(description),
        Some(FORMAT_VERSION) => Err(InspectError::new(
            ErrorKind::NoDescription,
            format!(
                "{what} printed a Fox app description without `routes`; it should print fox_framework::inspect::describe_json(&app). See {GUIDE}"
            ),
        )),
        _ => Err(InspectError::new(
            ErrorKind::UnsupportedFormat,
            format!(
                "the app's description has format_version {}, but this fox reads {FORMAT_VERSION}; use the fox CLI from the app's fox-framework version",
                description["format_version"]
            ),
        )),
    }
}

/// The app description in a describe target's stdout: the last line that is
/// a JSON object with `"kind": "fox.app"`, a `format_version` and a
/// `fox_version`. Log lines before or after it are skipped, and so is other
/// Fox JSON with a `format_version`, such as a logged plugin snapshot.
fn description_in(stdout: &str) -> Option<Value> {
    stdout.lines().rev().find_map(|line| {
        let value: Value = serde_json::from_str(line.trim()).ok()?;
        (value["kind"] == DESCRIPTION_KIND
            && value.get("format_version").is_some()
            && value["fox_version"].is_string())
        .then_some(value)
    })
}

/// `path` without Windows' verbatim prefix (`\\?\C:\...` becomes
/// `C:\...`, `\\?\UNC\server\share\...` becomes `\\server\share\...`), as
/// `canonicalize` returns it on Windows. Cargo, rustc, build scripts and
/// relative `include_str!` or `#[path]` can break on a verbatim path, so it
/// is never passed to them. The prefix stays when the plain form would name
/// another file or exceed `MAX_PATH`: a component that ends in `.` or a
/// space, or that is a reserved device name (`CON`, `NUL`, `COM1`...).
fn non_verbatim(path: &str) -> Option<String> {
    let plain = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        let rest = path.strip_prefix(r"\\?\")?;
        let drive = rest.as_bytes();
        if !(drive.len() >= 3 && drive[0].is_ascii_alphabetic() && &drive[1..3] == b":\\") {
            return None;
        }
        rest.to_owned()
    };
    let reserved = |component: &str| {
        let stem = component
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
    };
    let safe = plain.len() < 260
        && plain.split('\\').skip(1).all(|component| {
            !component.ends_with(['.', ' ']) && !reserved(component) && !component.contains('/')
        });
    safe.then_some(plain)
}

/// `path` canonicalized, without Windows' verbatim prefix when that is safe
/// (see [`non_verbatim`]), so it can be passed to cargo or used as a working
/// directory.
fn canonical_plain(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    if cfg!(windows)
        && let Some(plain) = canonical.to_str().and_then(non_verbatim)
    {
        return Ok(PathBuf::from(plain));
    }
    Ok(canonical)
}

/// Every value of a cargo option, in the forms cargo accepts: `--bin x`,
/// `--bin=x`, and for short options also `-px` and `-p=x`.
fn cargo_values(args: &[OsString], long: &str, short: Option<&str>) -> Vec<String> {
    let mut values = Vec::new();
    let mut args = args.iter().map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        let separate = arg == long || short.is_some_and(|short| arg == short);
        if separate {
            if let Some(value) = args.next() {
                values.push(value.into_owned());
            }
        } else if let Some(value) = arg.strip_prefix(&format!("{long}=")) {
            values.push(value.to_owned());
        } else if let Some(value) = short.and_then(|short| arg.strip_prefix(short))
            && !value.is_empty()
        {
            values.push(value.strip_prefix('=').unwrap_or(value).to_owned());
        }
    }
    values
}

/// The package name in a cargo package spec: `name`, `name@1.2.3`,
/// `name:1.2.3`, or a package id URL such as `path+file:///w/name#0.1.0` or
/// `https://host/repo#name@1.2.3`.
fn package_name(spec: &str) -> &str {
    let (url, fragment) = match spec.split_once('#') {
        Some((url, fragment)) => (Some(url), fragment),
        None if spec.contains("://") => (Some(spec), ""),
        None => (None, spec),
    };
    let name = fragment.split(['@', ':']).next().unwrap_or_default();
    match url {
        Some(url) if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) => url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default(),
        _ => name,
    }
}

/// Whether `name` matches a cargo package glob: `*` (any run), `?` (any one
/// character) and `[...]` (one of a set or range; `[!...]` negates). A
/// pattern without them must equal the name.
fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    /// The end of the `[...]` class starting at `start`, and whether `c` is
    /// in it; `None` when it is not closed (then `[` is literal).
    fn class(pattern: &[char], start: usize, c: char) -> Option<(usize, bool)> {
        let mut i = start + 1;
        let negated = matches!(pattern.get(i), Some('!' | '^'));
        if negated {
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        while i < pattern.len() && (first || pattern[i] != ']') {
            first = false;
            if pattern.get(i + 1) == Some(&'-') && pattern.get(i + 2).is_some_and(|&end| end != ']')
            {
                matched |= (pattern[i]..=pattern[i + 2]).contains(&c);
                i += 3;
            } else {
                matched |= pattern[i] == c;
                i += 1;
            }
        }
        (i < pattern.len()).then_some((i + 1, matched != negated))
    }
    fn at(pattern: &[char], p: usize, name: &[char], n: usize) -> bool {
        match pattern.get(p) {
            None => n == name.len(),
            Some('*') => (n..=name.len()).any(|n| at(pattern, p + 1, name, n)),
            Some('?') => n < name.len() && at(pattern, p + 1, name, n + 1),
            Some('[') if n < name.len() => match class(pattern, p, name[n]) {
                Some((next, true)) => at(pattern, next, name, n + 1),
                Some((_, false)) => false,
                None => name[n] == '[' && at(pattern, p + 1, name, n + 1),
            },
            Some(&c) => name.get(n) == Some(&c) && at(pattern, p + 1, name, n + 1),
        }
    }
    at(&pattern, 0, &name, 0)
}

/// What `fox inspect` builds and runs.
struct Target {
    /// `example` or `bin`.
    kind: &'static str,
    name: String,
    /// Cargo arguments `fox inspect` adds to the user's to select it.
    added: Vec<String>,
}

/// The `fox-describe` example file to add, for the error that asks for it.
fn describe_example(library: Option<&str>) -> String {
    let library = library.unwrap_or("my_app");
    format!(
        "fn main() -> Result<(), Box<dyn std::error::Error>> {{\n    let app = {library}::app(fox_framework::ServerConfig::default())?;\n    println!(\"{{}}\", fox_framework::inspect::describe_json(&app));\n    Ok(())\n}}"
    )
}

/// Choose the target: the user's `--example`, the user's `--bin` with
/// `--assume-opt-in`, or the selected package's `fox-describe` target.
/// Packages are read with `cargo metadata` (no dependency resolution, no
/// build), so that without the user's `-p` the package that owns the target
/// is named: `--example`/`--bin` alone only search a virtual workspace's
/// default-members.
fn choose_target(
    manifest: &Path,
    directory: &Path,
    options: &Options,
    session: &mut Session,
) -> Result<Target, InspectError> {
    use ErrorKind::{AmbiguousTarget, Metadata, NoDescribeTarget, OptInRequired, Usage};
    let args = &options.cargo_args;
    let bins = cargo_values(args, "--bin", None);
    let examples = cargo_values(args, "--example", None);
    // The target the user named, if any.
    let explicit: Option<(&'static str, &str)> = match (bins.as_slice(), examples.as_slice()) {
        ([], [example]) => Some(("example", example)),
        ([bin], []) if options.assume_opt_in => Some(("bin", bin)),
        ([bin], []) => {
            return Err(InspectError::new(
                OptInRequired,
                format!(
                    "fox inspect runs `--bin {bin}` only with --assume-opt-in, because it may serve instead of describing; nothing was built or run.\n{RISK}\nThe safe default is an examples/{DESCRIBE_TARGET}.rs target."
                ),
            ));
        }
        ([], []) => None,
        _ => {
            return Err(InspectError::new(
                Usage,
                "pass at most one --bin or --example after --",
            ));
        }
    };
    if options.assume_opt_in && explicit.is_none() {
        return Err(InspectError::new(
            Usage,
            "--assume-opt-in needs the binary to run: pass `-- --bin <name>`",
        ));
    }
    let output = run_bounded(
        session,
        cargo_command()
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--manifest-path",
            ])
            .arg(manifest)
            .current_dir(directory),
        METADATA_TIMEOUT,
        Scope::Cargo,
    )?
    .ok_or_else(|| InspectError::new(Metadata, "cargo metadata did not finish within 120 s and was stopped; if it waits for input such as git credentials, run `cargo metadata` once in this directory, then retry"))?;
    if !output.status.success() {
        return Err(InspectError::new(
            Metadata,
            format!("cargo metadata failed:\n{}", tail(&output.stderr)),
        ));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        InspectError::new(
            Metadata,
            format!("cargo metadata printed invalid JSON: {error}"),
        )
    })?;
    let packages = list(&metadata["packages"]);
    let specs = cargo_values(args, "--package", Some("-p"));
    // Both sides canonicalized the same way, so a symlinked Cargo.toml
    // still matches.
    let canonical = |path: &Path| path.canonicalize().ok();
    let own_manifest = canonical(manifest);
    let own = |package: &&Value| {
        package["manifest_path"]
            .as_str()
            .and_then(|path| canonical(Path::new(path)))
            .is_some_and(|path| Some(path) == own_manifest)
    };
    // The user's `-p`; otherwise the package at `manifest`, or every member
    // of a virtual workspace.
    let candidates: Vec<&Value> = if !specs.is_empty() {
        let names: Vec<_> = specs.iter().map(|spec| package_name(spec)).collect();
        let selected: Vec<_> = packages
            .iter()
            .filter(|package| {
                let package = package["name"].as_str().unwrap_or_default();
                names.iter().any(|name| glob_match(name, package))
            })
            .collect();
        if selected.is_empty() {
            return Err(InspectError::new(
                Usage,
                format!(
                    "-p {} matched no package of this project; its packages: {}",
                    specs.join(" -p "),
                    packages
                        .iter()
                        .filter_map(|package| package["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        selected
    } else if packages.iter().any(|package| own(&package)) {
        packages.iter().filter(own).collect()
    } else {
        packages.iter().collect()
    };
    let has_kind = |target: &Value, kind: &str| list(&target["kind"]).iter().any(|k| k == kind);
    // `-p` for a package, by its package id (a pkgid spec such as
    // `path+file:///w/core#0.1.0`): a bare name is ambiguous, and refused
    // by cargo, when a dependency has the same name as a member.
    let select = |package: &Value| {
        let spec = package["id"]
            .as_str()
            .or_else(|| package["name"].as_str())
            .unwrap_or_default();
        vec!["-p".to_owned(), spec.to_owned()]
    };
    if let Some((kind, name)) = explicit {
        let target = |added| Target {
            kind,
            name: name.to_owned(),
            added,
        };
        if !specs.is_empty() {
            return Ok(target(Vec::new()));
        }
        let owners: Vec<&Value> = candidates
            .iter()
            .copied()
            .filter(|package| {
                list(&package["targets"])
                    .iter()
                    .any(|target| target["name"] == name && has_kind(target, kind))
            })
            .collect();
        return match owners.as_slice() {
            [package] => Ok(target(select(package))),
            // No package has it: cargo reports the missing target.
            [] => Ok(target(Vec::new())),
            many => Err(InspectError::new(
                AmbiguousTarget,
                format!(
                    "several packages have a `{name}` {kind} ({}); choose one with `-- -p <package>`",
                    many.iter()
                        .map(|package| package["name"].as_str().unwrap_or("?"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
        };
    }
    let mut found = Vec::new();
    for package in &candidates {
        let targets = list(&package["targets"]);
        let describe = |kind| {
            targets
                .iter()
                .any(|target| target["name"] == DESCRIBE_TARGET && has_kind(target, kind))
        };
        // Examples are preferred: they are never installed or deployed.
        if let Some(kind) = ["example", "bin"].into_iter().find(|kind| describe(kind)) {
            found.push((*package, kind));
        }
    }
    match found.as_slice() {
        [(package, kind)] => {
            let mut added = Vec::new();
            // `--example`/`--bin` alone only search a virtual workspace's
            // default-members, so name the package unless the user did.
            if specs.is_empty() {
                added.extend(select(package));
            }
            added.extend([format!("--{kind}"), DESCRIBE_TARGET.to_owned()]);
            Ok(Target {
                kind,
                name: DESCRIBE_TARGET.to_owned(),
                added,
            })
        }
        [] => {
            let library = candidates.iter().find_map(|package| {
                list(&package["targets"])
                    .iter()
                    .find(|target| has_kind(target, "lib"))
                    .and_then(|target| target["name"].as_str())
            });
            let name = library.unwrap_or("my_app");
            Err(InspectError::new(
                NoDescribeTarget,
                format!(
                    "no `{DESCRIBE_TARGET}` example or binary in {}, so fox inspect has nothing safe to run; nothing was built or run.\n\
                 hint: add examples/{DESCRIBE_TARGET}.rs, which builds the app with the same function as main and prints its description without serving:\n\n{}\n\n\
                 `{name}::app` is a `pub fn app(config: ServerConfig) -> Result<App, Box<dyn std::error::Error>>` in src/lib.rs that main.rs also calls; projects created by `fox new` have both. See {GUIDE}\n\
                 To describe through a binary that prints the description when run, pass `--assume-opt-in -- --bin <name>`. {RISK}",
                    match candidates.as_slice() {
                        [package] =>
                            format!("package `{}`", package["name"].as_str().unwrap_or("?")),
                        _ => "the workspace".into(),
                    },
                    describe_example(library),
                ),
            ))
        }
        many => Err(InspectError::new(
            AmbiguousTarget,
            format!(
                "several packages have a `{DESCRIBE_TARGET}` target ({}); choose one with `-- -p <package>`",
                many.iter()
                    .map(|(package, _)| package["name"].as_str().unwrap_or("?"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

/// A cargo command. `CARGO` is how cargo tells subprocesses which cargo
/// runs them; outside cargo, the `cargo` on PATH is used. Git is told not
/// to prompt on the terminal (unless the user set `GIT_TERMINAL_PROMPT`),
/// because cargo runs in a background process group, where a prompt would
/// stop the build.
fn cargo_command() -> Command {
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    if std::env::var_os("GIT_TERMINAL_PROMPT").is_none() {
        command.env("GIT_TERMINAL_PROMPT", "0");
    }
    command
}

/// Build the target with cargo, passing the user's arguments unchanged, and
/// return the executable's path.
fn build(
    manifest: &Path,
    directory: &Path,
    cargo_args: &[OsString],
    target: &Target,
    timeout: Duration,
    session: &mut Session,
) -> Result<PathBuf, InspectError> {
    let mut command = cargo_command();
    command
        .args([
            "build",
            "--message-format=json-render-diagnostics",
            "--manifest-path",
        ])
        .arg(manifest)
        .args(cargo_args)
        .args(&target.added)
        .current_dir(directory);
    let output = run_bounded(session, &mut command, timeout, Scope::Cargo)?.ok_or_else(|| {
        InspectError::new(
            ErrorKind::BuildTimeout,
            format!(
                "cargo build did not finish within {} s and was stopped; raise the limit with --build-timeout <seconds>, or, if it waits for input such as git credentials, run `cargo build` once in this directory, then retry",
                timeout.as_secs()
            ),
        )
    })?;
    if !output.status.success() {
        return Err(InspectError::new(
            ErrorKind::BuildFailed,
            format!("cargo build failed:\n{}", tail(&output.stderr)),
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == target.name.as_str()
                && list(&message["target"]["kind"])
                    .iter()
                    .any(|kind| kind == target.kind)
        })
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| {
            InspectError::new(
                ErrorKind::BuildFailed,
                format!(
                    "cargo build did not report the {} `{}` executable",
                    target.kind, target.name
                ),
            )
        })
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// A process outside the group (such as a `setsid` daemon) still held
    /// stdout or stderr open after `READ_GRACE`; only what was read by then
    /// is here.
    cut_short: bool,
    /// The describe target printed a description and was still running
    /// `DESCRIBED_GRACE` later, so it was stopped; `status` is that stop.
    described: bool,
}

/// How a run ended, before its group is stopped.
enum Waited {
    /// It exited (not reaped yet); `true` when with status 0.
    Exited(bool),
    TimedOut,
    /// The describe target printed a description and kept running.
    Described,
}

/// Whether the complete lines read into `pipe` since `scanned` hold an app
/// description. Moves `scanned` past them; a partial last line is left for
/// the next call.
fn printed_description(pipe: &std::sync::Mutex<Pipe>, scanned: &mut usize) -> bool {
    let pipe = pipe.lock().expect("pipe buffer poisoned");
    let new = &pipe.bytes[*scanned..];
    let Some(end) = new.iter().rposition(|&byte| byte == b'\n') else {
        return false;
    };
    let complete = String::from_utf8_lossy(&new[..=end]);
    *scanned += end + 1;
    description_in(&complete).is_some()
}

/// Bytes read from a pipe so far, and whether it reached end of file.
#[derive(Default)]
struct Pipe {
    bytes: Vec<u8>,
    done: bool,
}

/// Read `source` into a shared buffer as data arrives, so a caller that
/// stops waiting still has everything read until then.
fn collect(mut source: impl Read + Send + 'static) -> std::sync::Arc<std::sync::Mutex<Pipe>> {
    let pipe = std::sync::Arc::new(std::sync::Mutex::new(Pipe::default()));
    let shared = pipe.clone();
    thread::spawn(move || {
        let mut chunk = [0; 8192];
        loop {
            match source.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => shared
                    .lock()
                    .expect("pipe buffer poisoned")
                    .bytes
                    .extend_from_slice(&chunk[..read]),
            }
        }
        shared.lock().expect("pipe buffer poisoned").done = true;
    });
    pipe
}

/// Process-group control. The child runs in its own process group so that
/// everything it starts can be stopped together. The group is signalled only
/// while its leader is unreaped (alive, or exited but not yet waited for), so
/// its id cannot have been reused by an unrelated group.
#[cfg(all(unix, not(any(target_os = "openbsd", target_os = "redox"))))]
mod group {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
    use std::process::{Child, Command};

    pub(super) fn isolate(command: &mut Command) {
        std::os::unix::process::CommandExt::process_group(command, 0);
    }

    /// Whether `child` has exited, without reaping it: `Some(true)` when it
    /// exited with status 0, `Some(false)` when it failed or was killed.
    pub(super) fn exited(child: &mut Child) -> std::io::Result<Option<bool>> {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let status = waitid(WaitId::Pid(Pid::from_child(child)), options)?;
        #[cfg(not(target_os = "netbsd"))]
        let success = |status: rustix::process::WaitIdStatus| status.exit_status() == Some(0);
        // NetBSD's siginfo has no exit status here: a normal exit counts.
        #[cfg(target_os = "netbsd")]
        let success = |status: rustix::process::WaitIdStatus| status.exited();
        Ok(status.map(success))
    }

    /// The processes of process group `pgid`, with their state letter
    /// (`T` stopped, `Z` zombie...), from `/proc`.
    #[cfg(target_os = "linux")]
    fn members(pgid: u32) -> impl Iterator<Item = char> {
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries.filter_map(move |entry| {
            entry.file_name().to_str()?.parse::<u32>().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // After the command name: state, parent id, process group id.
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            let state = fields.next()?.chars().next()?;
            let group = fields.nth(1)?.parse::<u32>().ok()?;
            (group == pgid).then_some(state)
        })
    }

    /// Whether the group is stopped, as a background process is when it
    /// reads from or writes to the terminal: its leader (everywhere) or any
    /// member (on Linux).
    pub(super) fn stopped(child: &mut Child) -> bool {
        let options = WaitIdOptions::STOPPED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let leader = matches!(
            waitid(WaitId::Pid(Pid::from_child(child)), options),
            Ok(Some(_))
        );
        #[cfg(target_os = "linux")]
        return leader || members(child.id()).any(|state| state == 'T');
        #[cfg(not(target_os = "linux"))]
        leader
    }

    /// Whether the group has a member that is not a zombie. While the
    /// leader is unreaped the group id stays valid, so it is never empty;
    /// "only zombies left" means everything in it has exited. Without
    /// `/proc` that cannot be seen, so it is assumed to be busy.
    fn busy(child: &mut Child) -> bool {
        #[cfg(target_os = "linux")]
        return members(child.id()).any(|state| state != 'Z' && state != 'X');
        #[cfg(not(target_os = "linux"))]
        {
            let _ = child;
            true
        }
    }

    /// SIGTERM the whole group (and SIGCONT it, so stopped members act on
    /// it), wait up to `TERMINATE_GRACE` until only zombies are left, then
    /// SIGKILL the group (see `stop`). On Linux the wait ends as soon as
    /// every member has exited; elsewhere it lasts the whole grace period.
    /// A signal to `fox inspect` during the grace period ends it at once:
    /// the group is killed and the signal's name returned. Call it before
    /// the child is reaped. Returns a warning if the group could not be
    /// signalled.
    pub(super) fn terminate(
        child: &mut Child,
        runtime: &tokio::runtime::Runtime,
        interrupts: &mut super::Interrupts,
    ) -> (Option<String>, Option<&'static str>) {
        /// How long the group has after SIGTERM before it is killed.
        const TERMINATE_GRACE: std::time::Duration = std::time::Duration::from_secs(3);
        let group = Pid::from_child(child);
        let mut interrupted = None;
        if kill_process_group(group, Signal::TERM).is_ok() {
            let _ = kill_process_group(group, Signal::CONT);
            let deadline = std::time::Instant::now() + TERMINATE_GRACE;
            interrupted = runtime.block_on(async {
                while busy(child) && std::time::Instant::now() < deadline {
                    tokio::select! {
                        name = interrupts.next() => return Some(name),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                    }
                }
                None
            });
        }
        (stop(child), interrupted)
    }

    /// SIGKILL the whole group, then the child itself. Call it before the
    /// child is reaped. Returns a warning if the group could not be signalled.
    pub(super) fn stop(child: &mut Child) -> Option<String> {
        let warning = match kill_process_group(Pid::from_child(child), Signal::KILL) {
            Ok(()) | Err(Errno::SRCH) => None,
            Err(error) => Some(format!(
                "could not stop process group {} ({error}); stopped only its leader, so processes it started may still run",
                child.id()
            )),
        };
        let _ = child.kill();
        warning
    }
}

/// Without process groups: only the child itself is stopped.
#[cfg(not(all(unix, not(any(target_os = "openbsd", target_os = "redox")))))]
mod group {
    use std::process::{Child, Command};

    pub(super) fn isolate(_: &mut Command) {}

    pub(super) fn exited(child: &mut Child) -> std::io::Result<Option<bool>> {
        Ok(child.try_wait()?.map(|status| status.success()))
    }

    /// Without job control, nothing stops for terminal input.
    pub(super) fn stopped(_: &mut Child) -> bool {
        false
    }

    /// Without signals to ask with: kill `child` (Windows has no SIGTERM).
    pub(super) fn terminate(
        child: &mut Child,
        _: &tokio::runtime::Runtime,
        _: &mut super::Interrupts,
    ) -> (Option<String>, Option<&'static str>) {
        (stop(child), None)
    }

    pub(super) fn stop(child: &mut Child) -> Option<String> {
        let _ = child.kill();
        Some(
            "process groups are not supported here; processes the app started may still run".into(),
        )
    }
}

/// Termination requests to `fox inspect` itself, through tokio (already a
/// dependency): SIGINT, SIGTERM, SIGHUP and SIGQUIT on Unix, Ctrl-C on
/// Windows. Each listener is created once, so a request between two runs is
/// kept for the next one. SIGKILL cannot be caught: the app would survive
/// it, and `PR_SET_PDEATHSIG` needs `unsafe` (`Command::pre_exec`), which
/// this crate forbids.
///
/// A signal `fox inspect` inherited as ignored (`nohup`, or SIGINT and
/// SIGQUIT for a shell's background job) stays ignored: no listener is
/// installed for it. On Linux that is read from `/proc/self/status`; other
/// Unix systems have no safe way to query it, so there every listener is
/// installed.
pub(crate) struct Interrupts {
    /// Cancel requests from `fox mcp` (see [`Cancel`]).
    cancels: Vec<Cancel>,
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    /// The terminal closed.
    #[cfg(unix)]
    hangup: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    quit: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
}

/// A request to stop a run from outside the process: `fox mcp` sets it when
/// the client cancels a `fox_inspect` call or the server shuts down. A run
/// that sees it stops its process group as it does for a signal.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);

#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
impl Cancel {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The name a cancel request is reported with, as a signal's would be.
const CANCELLED: &str = "a cancel request";

/// Resolves once any of `cancels` is set; never when there are none.
async fn cancelled(cancels: &[Cancel]) {
    if cancels.is_empty() {
        return std::future::pending().await;
    }
    while !cancels.iter().any(|cancel| cancel.0.load(Ordering::SeqCst)) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether signal number `signal` is ignored, from a `/proc/<pid>/status`
/// text: its `SigIgn` line is a hexadecimal mask with bit `signal - 1` set
/// for each ignored signal.
#[cfg(unix)]
fn ignored_in(status: &str, signal: i32) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| (1..=64).contains(&signal) && mask & (1 << (signal - 1)) != 0)
}

impl Interrupts {
    /// Listen for the termination signals (see [`Interrupts`]). Call it
    /// inside a tokio runtime.
    pub(crate) fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            #[cfg(target_os = "linux")]
            let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            #[cfg(not(target_os = "linux"))]
            let status = String::new();
            let listen = |kind: SignalKind| {
                if ignored_in(&status, kind.as_raw_value()) {
                    Ok(None)
                } else {
                    signal(kind).map(Some)
                }
            };
            Ok(Self {
                cancels: Vec::new(),
                interrupt: listen(SignalKind::interrupt())?,
                terminate: listen(SignalKind::terminate())?,
                hangup: listen(SignalKind::hangup())?,
                quit: listen(SignalKind::quit())?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                cancels: Vec::new(),
                ctrl_c: Some(tokio::signal::windows::ctrl_c()?),
            })
        }
        #[cfg(not(any(unix, windows)))]
        Ok(Self {
            cancels: Vec::new(),
        })
    }

    /// No signal listeners, only `cancels`: for runs inside `fox mcp`,
    /// which listens for signals itself and sets a [`Cancel`] instead.
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    fn cancel_only(cancels: Vec<Cancel>) -> Self {
        Self {
            cancels,
            #[cfg(unix)]
            interrupt: None,
            #[cfg(unix)]
            terminate: None,
            #[cfg(unix)]
            hangup: None,
            #[cfg(unix)]
            quit: None,
            #[cfg(windows)]
            ctrl_c: None,
        }
    }

    /// Resolves with the signal's name when one arrives, or with
    /// [`CANCELLED`] when a cancel request is set.
    pub(crate) async fn next(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            /// Never resolves for a signal that has no listener.
            async fn arrived(signal: &mut Option<tokio::signal::unix::Signal>) {
                match signal {
                    Some(signal) => {
                        signal.recv().await;
                    }
                    None => std::future::pending().await,
                }
            }
            tokio::select! {
                _ = arrived(&mut self.interrupt) => "SIGINT",
                _ = arrived(&mut self.terminate) => "SIGTERM",
                _ = arrived(&mut self.hangup) => "SIGHUP",
                _ = arrived(&mut self.quit) => "SIGQUIT",
                _ = cancelled(&self.cancels) => CANCELLED,
            }
        }
        #[cfg(windows)]
        {
            let ctrl_c = async {
                match &mut self.ctrl_c {
                    Some(ctrl_c) => {
                        ctrl_c.recv().await;
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = ctrl_c => "Ctrl-C",
                _ = cancelled(&self.cancels) => CANCELLED,
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            cancelled(&self.cancels).await;
            CANCELLED
        }
    }
}

/// The runtime and signal listeners shared by every process one
/// `fox inspect` command runs. Created once, before the first process, so a
/// signal that arrives between two runs is still seen by the next one.
pub(crate) struct Session {
    runtime: tokio::runtime::Runtime,
    interrupts: Interrupts,
}

impl Session {
    /// A session that listens for the termination signals, for the CLI.
    fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let interrupts = runtime.block_on(async { Interrupts::listen() })?;
        Ok(Self {
            runtime,
            interrupts,
        })
    }

    /// A session for one `fox_inspect` call of `fox mcp`: it installs no
    /// signal listeners and stops its runs when any of `cancels` is set.
    /// Create and use it outside any tokio runtime (on its own thread).
    #[cfg_attr(not(feature = "mcp"), allow(dead_code))]
    pub(crate) fn cancellable(cancels: Vec<Cancel>) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            interrupts: Interrupts::cancel_only(cancels),
        })
    }

    /// The name of a signal received since the listeners last reported one,
    /// if any. It waits one short tick, so the runtime sees a signal that
    /// has arrived but not been read yet.
    fn pending(&mut self) -> Option<&'static str> {
        let Self {
            runtime,
            interrupts,
        } = self;
        runtime.block_on(async {
            tokio::select! {
                biased;
                name = interrupts.next() => Some(name),
                _ = tokio::time::sleep(Duration::from_millis(20)) => None,
            }
        })
    }
}

/// The error for a signal received during a run: the run's group was
/// stopped.
fn interrupted(name: &str, program: &std::ffi::OsStr) -> InspectError {
    InspectError::new(
        ErrorKind::Interrupted,
        format!("interrupted by {name}; stopped {program:?} and every process it started"),
    )
}

/// When `run_bounded` stops a run's process group. Either way the command
/// runs in its own process group (on Unix), so everything it started can
/// be stopped with it.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    /// Cargo. Its group is stopped only on timeout or interrupt: SIGTERM,
    /// then SIGKILL after a grace period. Cargo itself does not stop rustc
    /// or build scripts when it gets SIGTERM, so the whole group gets it.
    /// After any exit nothing is stopped, so helpers a build leaves (an
    /// sccache server) keep running; on timeout or interrupt they are
    /// stopped too (sccache starts again on demand).
    Cargo,
    /// The describe target. Its group is killed on timeout, interrupt, a
    /// failed exit, or `DESCRIBED_GRACE` after it printed a description
    /// while it is still running (it may serve after describing itself).
    /// A timeout after a description only ends that grace early: the
    /// description is still used. After a successful exit what it started
    /// is left alone.
    Target,
}

/// Run `command` to completion, or stop it after `timeout` and return
/// `None`. It is stopped, with an error, when `fox inspect` receives
/// SIGINT, SIGTERM, SIGHUP or SIGQUIT, including one received before this
/// run started. It runs in its own process group, stopped as `scope` says
/// while its leader is unreaped, so the group id cannot belong to another
/// group yet. Output is collected for at most `READ_GRACE` after the
/// command ends, so an escaped process holding a pipe open cannot hang
/// `fox inspect`.
fn run_bounded(
    session: &mut Session,
    command: &mut Command,
    timeout: Duration,
    scope: Scope,
) -> Result<Option<Output>, InspectError> {
    let Session {
        runtime,
        interrupts,
    } = session;
    // In its own process group, the child does not get the terminal's
    // Ctrl-C itself; `fox inspect` stops the group instead.
    group::isolate(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            InspectError::new(
                ErrorKind::Io,
                format!("cannot run {:?}: {error}", command.get_program()),
            )
        })?;
    let stdout = collect(child.stdout.take().expect("stdout is piped"));
    let stderr = collect(child.stderr.take().expect("stderr is piped"));
    let deadline = Instant::now() + timeout;
    // In a background process group, reading from or writing to the
    // terminal stops a process instead of prompting; say so at once.
    let stopped = || {
        InspectError::new(
            ErrorKind::TerminalInput,
            match scope {
                Scope::Cargo => "the build stopped waiting for terminal input (e.g. git credentials); run `cargo build` once in this directory, then retry".to_owned(),
                Scope::Target => format!(
                    "{:?} stopped waiting for terminal input; a describe target must not read from the terminal",
                    command.get_program()
                ),
            },
        )
    };
    let mut checked = Instant::now();
    let mut scanned = 0;
    let mut described_at: Option<Instant> = None;
    let waited: Result<Waited, InspectError> = runtime.block_on(async {
        loop {
            match group::exited(&mut child) {
                Ok(Some(success)) => return Ok(Waited::Exited(success)),
                Ok(None) => {}
                Err(error) => return Err(InspectError::new(ErrorKind::Io, error.to_string())),
            }
            // Read stdout before looking at the deadline: a description
            // printed shortly before it still counts.
            let timed_out = Instant::now() >= deadline;
            if scope == Scope::Target
                && described_at.is_none()
                && printed_description(&stdout, &mut scanned)
            {
                described_at = Some(Instant::now());
            }
            // Once a description is seen, the timeout only ends its grace
            // period early; it never discards the description.
            if described_at.is_some_and(|at| timed_out || at.elapsed() >= DESCRIBED_GRACE) {
                return Ok(Waited::Described);
            }
            if timed_out {
                return Ok(Waited::TimedOut);
            }
            if checked.elapsed() >= STOPPED_CHECK {
                checked = Instant::now();
                if group::stopped(&mut child) {
                    return Err(stopped());
                }
            }
            tokio::select! {
                name = interrupts.next() => return Err(interrupted(name, command.get_program())),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    });
    let (warning, signal) = match (scope, &waited) {
        // A successful exit, or cargo exiting by itself: nothing to stop.
        (_, Ok(Waited::Exited(true))) | (Scope::Cargo, Ok(Waited::Exited(_))) => (None, None),
        // Cargo timed out, stopped for input or was interrupted: SIGTERM the
        // group, then SIGKILL it once it is done, the grace period ends or
        // `fox inspect` gets a signal.
        (Scope::Cargo, _) => group::terminate(&mut child, runtime, interrupts),
        // The describe target timed out, stopped for input, was
        // interrupted, failed, or described itself and kept running.
        (Scope::Target, _) => (group::stop(&mut child), None),
    };
    if let Some(warning) = warning {
        eprintln!("fox: warning: {warning}");
    }
    let mut waited = match signal {
        Some(name) if waited.is_ok() => Err(interrupted(name, command.get_program())),
        _ => waited,
    };
    // Read what is left of the output while the leader is still unreaped,
    // so a signal during this grace period can stop the group too.
    let grace = Instant::now() + READ_GRACE;
    let finished = || {
        [&stdout, &stderr]
            .iter()
            .all(|pipe| pipe.lock().expect("pipe buffer poisoned").done)
    };
    let signal = runtime.block_on(async {
        while !finished() && Instant::now() < grace {
            tokio::select! {
                name = interrupts.next() => return Some(name),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        None
    });
    if let Some(name) = signal {
        if let Some(warning) = group::stop(&mut child) {
            eprintln!("fox: warning: {warning}");
        }
        if waited.is_ok() {
            waited = Err(interrupted(name, command.get_program()));
        }
    }
    let cut_short = !finished();
    let status = child
        .wait()
        .map_err(|error| InspectError::new(ErrorKind::Io, error.to_string()))?;
    let (status, described) = match waited? {
        Waited::TimedOut => (None, false),
        Waited::Exited(_) => (Some(status), false),
        Waited::Described => (Some(status), true),
    };
    let take = |pipe: &std::sync::Mutex<Pipe>| {
        std::mem::take(&mut pipe.lock().expect("pipe buffer poisoned").bytes)
    };
    let (stdout, stderr) = (take(&stdout), take(&stderr));
    Ok(status.map(|status| Output {
        status,
        stdout,
        stderr,
        cut_short,
        described,
    }))
}

/// The last lines of a process's stderr, for error messages.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

fn names<'a>(values: impl IntoIterator<Item = &'a Value>, key: &str) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|value| value[key].as_str().map(str::to_owned))
        .collect()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// A short, human-readable summary of a description.
pub(crate) fn summary(description: &Value) -> String {
    let mut out = format!(
        "Fox app (fox-framework {}, description format {})\n",
        description["fox_version"].as_str().unwrap_or("?"),
        description["format_version"]
    );
    let features = names_plain(list(&description["features"]));
    out += &format!("Features: {}\n", features.join(", "));
    let routes = list(&description["routes"]);
    out += &format!("Routes ({}):\n", routes.len());
    for route in routes {
        let mut notes = Vec::new();
        if let Some(name) = route["name"].as_str() {
            notes.push(name.to_owned());
        }
        if route["openapi"] == true {
            notes.push("openapi".into());
        }
        if let Some(plugin) = route["plugin"].as_str() {
            notes.push(format!("plugin {plugin}"));
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join(", "))
        };
        out += &format!(
            "  {:<7} {}{notes}\n",
            route["method"].as_str().unwrap_or("?"),
            route["path"].as_str().unwrap_or("?")
        );
    }
    let middleware = list(&description["middleware"]);
    out += &format!("Middleware ({}, in order):\n", middleware.len());
    for (index, name) in names(middleware, "name").iter().enumerate() {
        out += &format!("  {}. {name}\n", index + 1);
    }
    let plugins = list(&description["plugins"]["plugins"]);
    let plugins: Vec<_> = plugins
        .iter()
        .map(|plugin| {
            format!(
                "{} {}",
                plugin["name"].as_str().unwrap_or("?"),
                plugin["version"].as_str().unwrap_or("?")
            )
        })
        .collect();
    out += &format!("Plugins ({}): {}\n", plugins.len(), or_none(&plugins));
    let health = &description["health"];
    let checks: Vec<_> = list(&health["checks"])
        .iter()
        .map(|check| {
            format!(
                "{} ({}, {} ms)",
                check["name"].as_str().unwrap_or("?"),
                if check["required"] == true {
                    "required"
                } else {
                    "optional"
                },
                check["timeout_ms"]
            )
        })
        .collect();
    out += &format!("Health checks ({}): {}\n", checks.len(), or_none(&checks));
    let endpoints = &health["endpoints"];
    if endpoints.is_object() {
        out += &format!(
            "Health endpoints: {} (liveness), {} (readiness)\n",
            endpoints["liveness_path"].as_str().unwrap_or("?"),
            endpoints["readiness_path"].as_str().unwrap_or("?")
        );
    } else {
        out += "Health endpoints: none\n";
    }
    out += &format!(
        "OpenAPI: {}\n",
        description["openapi"]["path"].as_str().unwrap_or("none")
    );
    out += &format!(
        "Telemetry: {} hook, observability {}\n",
        if description["telemetry"]["custom_hook"] == true {
            "custom"
        } else {
            "default"
        },
        if description["telemetry"]["observability"] == true {
            "on"
        } else {
            "off"
        }
    );
    let config: Vec<_> = list(&description["config"])
        .iter()
        .map(|schema| {
            format!(
                "{} ({} fields)",
                schema["name"].as_str().unwrap_or("?"),
                list(&schema["fields"]).len()
            )
        })
        .collect();
    out += &format!(
        "Config schema: {} (defaults and limits in --json)\n",
        or_none(&config)
    );
    out
}

fn names_plain(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect()
}

fn or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_parse_and_reject_unknown_flags() {
        let parsed = |args: &[&str]| parse(args.iter().map(OsString::from));
        let options = parsed(&["app", "--json", "--timeout", "5", "--", "--offline"]).unwrap();
        assert_eq!(options.directory, PathBuf::from("app"));
        assert!(options.json);
        assert_eq!(options.timeout, Duration::from_secs(5));
        assert_eq!(options.cargo_args, [OsString::from("--offline")]);
        assert_eq!(parsed(&[]).unwrap().directory, PathBuf::from("."));
        assert!(!parsed(&[]).unwrap().assume_opt_in);
        assert_eq!(parsed(&[]).unwrap().build_timeout, DEFAULT_BUILD_TIMEOUT);
        let options = parsed(&["--assume-opt-in", "--build-timeout", "1800"]).unwrap();
        assert!(options.assume_opt_in);
        assert_eq!(options.build_timeout, Duration::from_secs(1800));
        for bad in [
            &["--yaml"][..],
            &["a", "b"],
            &["--timeout"],
            &["--timeout", "0"],
            &["--timeout", "x"],
            &["--build-timeout"],
            &["--build-timeout", "0"],
            &["--build-timeout", "86401"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
        // Options fox inspect passes to cargo itself cannot follow `--`.
        for own in [
            &["--", "--manifest-path", "x/Cargo.toml"][..],
            &["--", "--offline", "--manifest-path=x/Cargo.toml"],
            &["--", "--message-format", "short"],
            &["--", "--message-format=json"],
        ] {
            let error = parsed(own).err().expect("refused").to_string();
            assert!(error.contains("fox inspect <directory>"), "{error}");
        }
    }

    #[test]
    fn cargo_options_and_package_specs_parse_in_every_form() {
        let args: Vec<OsString> = [
            "--offline",
            "-p",
            "one",
            "-ptwo",
            "-p=three",
            "--package",
            "four@1.0.0",
            "--package=five",
            "--example=ex",
            "--bin",
            "b",
            "--features",
            "x",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            cargo_values(&args, "--package", Some("-p")),
            ["one", "two", "three", "four@1.0.0", "five"]
        );
        assert_eq!(cargo_values(&args, "--example", None), ["ex"]);
        assert_eq!(cargo_values(&args, "--bin", None), ["b"]);
        assert!(cargo_values(&args, "--lib", None).is_empty());
        for (spec, name) in [
            ("server", "server"),
            ("server@0.1.0", "server"),
            ("server:0.1.0", "server"),
            ("path+file:///work/server#0.1.0", "server"),
            ("path+file:///work/dir#server@0.1.0", "server"),
            ("https://github.com/o/r#server@1.2.3", "server"),
            ("https://github.com/o/server", "server"),
        ] {
            assert_eq!(package_name(spec), name, "{spec}");
        }
    }

    #[test]
    fn package_globs_match_like_cargo() {
        for (pattern, name, matches) in [
            ("server", "server", true),
            ("server", "servers", false),
            ("svc-*", "svc-api", true),
            ("svc-*", "svc-", true),
            ("svc-*", "api", false),
            ("*-api", "svc-api", true),
            ("svc-?", "svc-a", true),
            ("svc-?", "svc-ab", false),
            ("svc-[ab]", "svc-b", true),
            ("svc-[ab]", "svc-c", false),
            ("svc-[a-c]x", "svc-bx", true),
            ("svc-[!a-c]", "svc-d", true),
            ("svc-[!a-c]", "svc-a", false),
            ("a[", "a[", true),
            ("*", "anything", true),
        ] {
            assert_eq!(glob_match(pattern, name), matches, "{pattern} {name}");
        }
    }

    #[test]
    fn the_hint_is_a_five_line_describe_example() {
        let example = describe_example(Some("hello_fox"));
        assert_eq!(example.lines().count(), 5);
        assert!(example.contains("hello_fox::app(fox_framework::ServerConfig::default())?"));
        assert!(example.contains("fox_framework::inspect::describe_json(&app)"));
        assert!(
            include_str!("../../scaffold/fox-describe.rs").contains(
                &example
                    .replace("hello_fox", "__CRATE__")
                    .lines()
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        );
    }

    #[test]
    fn only_an_app_description_is_recognized() {
        let description =
            r#"{"format_version":1,"kind":"fox.app","fox_version":"2.0.0","routes":[]}"#;
        let snapshot = r#"{"format_version":1,"plugins":[]}"#;
        // A plugin snapshot logged after the description is skipped.
        let stdout = format!("INFO start\n{description}\n{snapshot}\nINFO done\n");
        assert_eq!(
            description_in(&stdout),
            Some(serde_json::from_str(description).unwrap())
        );
        assert_eq!(description_in(&format!("{snapshot}\n")), None);
        // Each marker is needed.
        for other in [
            r#"{"format_version":1,"fox_version":"2.0.0","routes":[]}"#,
            r#"{"format_version":1,"kind":"fox.plugins","fox_version":"2.0.0"}"#,
            r#"{"kind":"fox.app","fox_version":"2.0.0","routes":[]}"#,
            r#"{"format_version":1,"kind":"fox.app","routes":[]}"#,
            r#"["fox.app"]"#,
        ] {
            assert_eq!(description_in(other), None, "{other}");
        }
    }

    #[test]
    fn a_description_counts_only_once_its_line_is_complete() {
        let pipe = std::sync::Mutex::new(Pipe::default());
        let mut scanned = 0;
        let push = |bytes: &str| {
            pipe.lock()
                .unwrap()
                .bytes
                .extend_from_slice(bytes.as_bytes())
        };
        push("INFO start\n{\"format_version\":1,\"kind\":\"fox.app\",");
        assert!(!printed_description(&pipe, &mut scanned));
        assert_eq!(scanned, "INFO start\n".len());
        push("\"fox_version\":\"2.0.0\",\"routes\":[]}");
        assert!(!printed_description(&pipe, &mut scanned));
        push("\n");
        assert!(printed_description(&pipe, &mut scanned));
        // A plugin snapshot is not a description.
        push("{\"format_version\":1,\"plugins\":[]}\n");
        assert!(!printed_description(&pipe, &mut scanned));
    }

    #[test]
    fn verbatim_windows_paths_become_plain_only_when_safe() {
        let plain = |path: &str| non_verbatim(path);
        assert_eq!(plain(r"\\?\C:\work\app").as_deref(), Some(r"C:\work\app"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\app").as_deref(),
            Some(r"\\server\share\app")
        );
        // Not verbatim, or not a drive or UNC path: left alone.
        assert_eq!(plain(r"C:\work\app"), None);
        assert_eq!(plain("/home/app"), None);
        assert_eq!(plain(r"\\?\Volume{1234}\app"), None);
        assert_eq!(plain(r"\\.\C:\app"), None);
        // The plain form would name another file, or be too long.
        assert_eq!(plain(r"\\?\C:\work\app."), None);
        assert_eq!(plain(r"\\?\C:\work\app \x"), None);
        assert_eq!(plain(r"\\?\C:\work\nul.txt"), None);
        assert_eq!(plain(r"\\?\C:\work\COM1"), None);
        assert_eq!(plain(r"\\?\C:\a/b"), None);
        assert_eq!(plain(&format!(r"\\?\C:\{}", "a".repeat(300))), None);
        assert_eq!(
            plain(r"\\?\C:\work\COM0\console").as_deref(),
            Some(r"C:\work\COM0\console")
        );
        // On Windows canonicalize gives a verbatim path; it is made plain.
        #[cfg(windows)]
        assert!(
            !canonical_plain(Path::new("."))
                .unwrap()
                .to_string_lossy()
                .starts_with(r"\\?\")
        );
        // Elsewhere there is no verbatim form, so it is kept as is.
        #[cfg(not(windows))]
        assert_eq!(
            canonical_plain(Path::new(".")).unwrap(),
            Path::new(".").canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn ignored_signals_are_read_from_the_sigign_mask() {
        // SIGHUP (1) and SIGQUIT (3) ignored.
        let status = "Name:\tfox\nSigBlk:\t0000000000000002\nSigIgn:\t0000000000000005\n";
        assert!(ignored_in(status, 1));
        assert!(!ignored_in(status, 2));
        assert!(ignored_in(status, 3));
        assert!(!ignored_in(status, 15));
        assert!(!ignored_in("", 1));
        assert!(!ignored_in(status, 0));
    }

    /// A signal that arrives before a run starts (for example between the
    /// build and the run) stops that run instead of being lost.
    /// Signals go to the whole test process, so the tests that send them
    /// run one at a time.
    #[cfg(unix)]
    static SIGNALS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Send `signal` (such as `-HUP`) to this test process.
    #[cfg(unix)]
    fn signal_self(signal: &str) {
        let sent = Command::new("kill")
            .args([signal, &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_between_runs_is_not_lost() {
        let _serial = SIGNALS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut session = Session::new().unwrap();
        signal_self("-HUP");
        let started = Instant::now();
        let error = run_bounded(
            &mut session,
            Command::new("sleep").arg("30"),
            Duration::from_secs(60),
            Scope::Cargo,
        )
        .err()
        .expect("the run was interrupted");
        assert!(
            error.to_string().contains("interrupted by SIGHUP"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// The describe target exits 0 but a process it started keeps stdout
    /// open: a signal while `fox inspect` waits out `READ_GRACE` for the
    /// rest of its output stops the run instead of being ignored.
    #[cfg(unix)]
    #[test]
    fn a_signal_during_the_read_grace_stops_the_run() {
        let _serial = SIGNALS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut session = Session::new().unwrap();
        let sender = thread::spawn(|| {
            thread::sleep(Duration::from_millis(1500));
            signal_self("-INT");
        });
        let started = Instant::now();
        let result = run_bounded(
            &mut session,
            Command::new("sh").args(["-c", "sleep 20 & echo started"]),
            Duration::from_secs(60),
            Scope::Target,
        );
        sender.join().unwrap();
        let error = result.err().expect("the run was interrupted");
        assert!(
            error.to_string().contains("interrupted by SIGINT"),
            "{error}"
        );
        assert!(started.elapsed() < READ_GRACE, "{:?}", started.elapsed());
    }

    /// Cargo that ignores SIGTERM gets `TERMINATE_GRACE` after a timeout; a
    /// signal during it kills the group at once and fails as interrupted,
    /// instead of reporting the timeout after the full grace period.
    #[cfg(unix)]
    #[test]
    fn a_signal_during_the_terminate_grace_stops_the_run() {
        let _serial = SIGNALS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut session = Session::new().unwrap();
        let sender = thread::spawn(|| {
            thread::sleep(Duration::from_millis(1500));
            signal_self("-TERM");
        });
        let started = Instant::now();
        let result = run_bounded(
            &mut session,
            Command::new("sh").args(["-c", "trap '' TERM; sleep 20"]),
            Duration::from_secs(1),
            Scope::Cargo,
        );
        sender.join().unwrap();
        let error = result.err().expect("the run was interrupted");
        assert!(
            error.to_string().contains("interrupted by SIGTERM"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(3500),
            "{:?}",
            started.elapsed()
        );
    }

    /// A signal after the last run is still seen before the result is
    /// printed.
    #[cfg(unix)]
    #[test]
    fn a_signal_after_the_last_run_is_pending() {
        let _serial = SIGNALS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut session = Session::new().unwrap();
        assert_eq!(session.pending(), None);
        signal_self("-QUIT");
        assert_eq!(session.pending(), Some("SIGQUIT"));
        assert_eq!(session.pending(), None);
    }

    /// The group is signalled before its leader is reaped: `exited` leaves
    /// the exited child a zombie (so its process group id stays reserved),
    /// and only `wait` after `stop` reaps it.
    #[cfg(target_os = "linux")]
    #[test]
    fn exit_is_detected_without_reaping_the_group_leader() {
        let mut command = Command::new("true");
        group::isolate(&mut command);
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while group::exited(&mut child).unwrap().is_none() {
            assert!(Instant::now() < deadline, "`true` did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let state = stat.rsplit(')').next().unwrap().trim_start();
        assert!(state.starts_with('Z'), "{stat}");
        assert_eq!(group::stop(&mut child), None);
        assert!(child.wait().unwrap().success());
        assert!(!Path::new(&format!("/proc/{}", child.id())).exists());
    }
}
