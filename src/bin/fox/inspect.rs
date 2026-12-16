//! `fox inspect`: build the application in a project directory, run its
//! binary with `--fox-describe`, and print the description it returns.
//!
//! The app opts in by calling `fox_framework::inspect::maybe_describe(&app)`
//! in `main` before binding; see docs/en/inspect.md.

use serde_json::Value;
use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Must match `fox_framework::inspect::DESCRIBE_FLAG`.
const DESCRIBE_FLAG: &str = fox_framework::inspect::DESCRIBE_FLAG;
const FORMAT_VERSION: u64 = 1;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_BUILD_TIMEOUT_SECONDS: u64 = 86_400;
const METADATA_TIMEOUT: Duration = Duration::from_secs(120);
/// How long output is still collected after the process has ended.
const READ_GRACE: Duration = Duration::from_secs(5);
const MAX_TIMEOUT_SECONDS: u64 = 3600;
const OPT_IN_HINT: &str = "hint: call `if fox_framework::inspect::maybe_describe(&app)? { return Ok(()); }` in main after building the app and before `app.bind()`; see https://lnavarrocarter.github.io/fox-framework/en/inspect.html";

pub(crate) const USAGE: &str = "fox inspect [<directory>] [--json] [--timeout <seconds>] [--build-timeout <seconds>] [--assume-opt-in] [-- <cargo build arguments>]";

struct Options {
    directory: PathBuf,
    json: bool,
    timeout: Duration,
    build_timeout: Duration,
    /// Skip the static opt-in check (for wrappers or calls in other crates).
    assume_opt_in: bool,
    cargo_args: Vec<OsString>,
}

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
    let description = describe(&options)?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&description)?);
    } else {
        print!("{}", summary(&description));
    }
    Ok(())
}

fn describe(options: &Options) -> Result<Value, Box<dyn Error>> {
    let missing = || {
        format!(
            "{} has no Cargo.toml; run fox inspect in a Fox project or pass its directory",
            options.directory.display()
        )
    };
    // Absolute, because cargo and the app run with it as working directory.
    let directory = &options.directory.canonicalize().map_err(|_| missing())?;
    let manifest = directory.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(missing().into());
    }
    let target = select_target(&manifest, directory, &options.cargo_args)?;
    if !options.assume_opt_in && !target.calls_opt_in() {
        return Err(format!(
            "the binary `{}` ({}) never calls maybe_describe, so it cannot describe itself; nothing was built or run\n{OPT_IN_HINT}\n\
             If it does opt in through a wrapper or another crate, pass --assume-opt-in to skip this check. \
             Risk: the binary then runs (and may start serving) until it prints a description or --timeout passes; \
             then it is stopped with every process it started.",
            target.name,
            target.bin_src.display()
        )
        .into());
    }
    let executable = build(
        &manifest,
        directory,
        &options.cargo_args,
        &target,
        options.build_timeout,
    )?;
    let output = run_bounded(
        Command::new(&executable)
            .arg(DESCRIBE_FLAG)
            .current_dir(directory),
        options.timeout,
    )?;
    let Some(output) = output else {
        return Err(format!(
            "{} did not print a description within {} s and was stopped, with every process it started; it probably started serving instead\n{OPT_IN_HINT}",
            executable.display(),
            options.timeout.as_secs()
        )
        .into());
    };
    if !output.status.success() {
        return Err(format!(
            "{} {DESCRIBE_FLAG} failed ({}):\n{}\n{OPT_IN_HINT}",
            executable.display(),
            output.status,
            tail(&output.stderr)
        )
        .into());
    }
    // The description is the last stdout line holding a JSON object with a
    // `format_version`, so log lines printed before or after it are skipped.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let description =
        stdout
            .lines()
            .rev()
            .find_map(|line| match serde_json::from_str::<Value>(line.trim()) {
                Ok(value @ Value::Object(_)) if value.get("format_version").is_some() => {
                    Some(value)
                }
                _ => None,
            });
    let Some(description) = description else {
        let cut = if output.cut_short {
            "; its output was cut short: a process it started outside its process group (such as a setsid daemon) kept stdout open, so only what was read within 5 s of its exit was checked"
        } else {
            ""
        };
        return Err(format!(
            "{} {DESCRIBE_FLAG} exited without printing a Fox app description{cut}\n{OPT_IN_HINT}",
            executable.display()
        )
        .into());
    };
    match description["format_version"].as_u64() {
        Some(FORMAT_VERSION) => Ok(description),
        _ => Err(format!(
            "the app's description has format_version {}, but this fox reads {FORMAT_VERSION}; use the fox CLI from the app's fox-framework version",
            description["format_version"]
        )
        .into()),
    }
}

/// The value of a cargo option such as `--bin name` or `--bin=name`.
fn cargo_option(args: &[OsString], names: &[&str]) -> Option<String> {
    let mut args = args.iter().map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        for name in names {
            if arg == *name {
                return args.next().map(|value| value.into_owned());
            }
            if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// The binary `fox inspect` will run, and the sources of its crate.
struct Target {
    name: String,
    /// The package that owns the binary; passed as `-p` unless the user
    /// chose one, because `--bin` alone only searches a virtual
    /// workspace's `default-members`.
    package: String,
    bin_src: PathBuf,
    /// The package's library crate, which `main` may call into.
    lib_src: Option<PathBuf>,
}

impl Target {
    /// Whether the binary's crate, or its package's library crate, calls
    /// `maybe_describe` (or `maybe_describe_with`, or an alias imported with
    /// `use ... maybe_describe as name`) outside comments and strings, in a
    /// file reachable through `mod` declarations.
    fn calls_opt_in(&self) -> bool {
        let code: Vec<String> = std::iter::once(&self.bin_src)
            .chain(&self.lib_src)
            .flat_map(|root| module_files(root))
            .filter_map(|file| fs::read_to_string(file).ok())
            .map(|source| strip(&source, false))
            .collect();
        let mut names = vec![
            "maybe_describe".to_owned(),
            "maybe_describe_with".to_owned(),
        ];
        for code in &code {
            names.extend(aliases(code));
        }
        code.iter().any(|code| has_call(code, &names))
    }
}

/// Resolve the binary that `cargo build` will produce for these arguments,
/// with `cargo metadata` (no dependency resolution, no build).
fn select_target(
    manifest: &Path,
    directory: &Path,
    cargo_args: &[OsString],
) -> Result<Target, Box<dyn Error>> {
    let output = run_bounded(
        Command::new(cargo())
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
    )?
    .ok_or("cargo metadata did not finish within 120 s")?;
    if !output.status.success() {
        return Err(format!("cargo metadata failed:\n{}", tail(&output.stderr)).into());
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let packages = list(&metadata["packages"]);
    let package = cargo_option(cargo_args, &["-p", "--package"]);
    let own = |candidate: &&Value| {
        candidate["manifest_path"]
            .as_str()
            .and_then(|path| Path::new(path).canonicalize().ok())
            .is_some_and(|path| path == manifest)
    };
    // `-p` names the package; otherwise the package at `manifest`, or every
    // member of a virtual workspace.
    let candidates: Vec<&Value> = match &package {
        Some(name) => packages
            .iter()
            .filter(|p| p["name"] == name.as_str())
            .collect(),
        None if packages.iter().any(|p| own(&p)) => packages.iter().filter(own).collect(),
        None => packages.iter().collect(),
    };
    let has_kind = |target: &Value, kinds: &[&str]| {
        list(&target["kind"])
            .iter()
            .any(|kind| kinds.iter().any(|wanted| kind == wanted))
    };
    let wanted = cargo_option(cargo_args, &["--bin"]);
    let mut bins = Vec::new();
    for package in &candidates {
        for target in list(&package["targets"]) {
            let name = target["name"].as_str().unwrap_or_default();
            if has_kind(target, &["bin"]) && wanted.as_deref().is_none_or(|wanted| wanted == name) {
                bins.push((package, target));
            }
        }
    }
    let (package, bin) = match bins.as_slice() {
        [one] => *one,
        [] => {
            return Err(match wanted {
                Some(name) => format!("the project has no binary named `{name}`"),
                None => "the project has no binary target".into(),
            }
            .into());
        }
        many => {
            return Err(format!(
                "the project has several binaries ({}); choose one with `-- --bin <name>`",
                many.iter()
                    .map(|(_, target)| target["name"].as_str().unwrap_or("?"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into());
        }
    };
    let src = |target: &Value| target["src_path"].as_str().map(PathBuf::from);
    Ok(Target {
        name: bin["name"].as_str().unwrap_or_default().to_owned(),
        package: package["name"].as_str().unwrap_or_default().to_owned(),
        bin_src: src(bin).ok_or("cargo metadata gave no src_path for the binary")?,
        lib_src: list(&package["targets"])
            .iter()
            .find(|target| has_kind(target, &["lib", "rlib", "dylib"]))
            .and_then(src),
    })
}

/// `source` without comments; string and character literals are blanked
/// too unless `keep_strings`. Line breaks are kept.
fn strip(source: &str, keep_strings: bool) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let blank = |out: &mut String, c: char| out.push(if c == '\n' { '\n' } else { ' ' });
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    blank(&mut out, chars[i]);
                    i += 1;
                }
            }
        } else if c == '"' || (c == 'r' && matches!(next, Some('"' | '#'))) {
            // Plain or raw string: find where it ends.
            let raw = c == 'r';
            let mut start = i + 1;
            let mut hashes = 0;
            if raw {
                while chars.get(start) == Some(&'#') {
                    hashes += 1;
                    start += 1;
                }
                if chars.get(start) != Some(&'"') {
                    out.push(c);
                    i += 1;
                    continue;
                }
                start += 1;
            }
            let mut end = start;
            while end < chars.len() {
                if !raw && chars[end] == '\\' {
                    end += 2;
                    continue;
                }
                if chars[end] == '"'
                    && (0..hashes).all(|offset| chars.get(end + 1 + offset) == Some(&'#'))
                {
                    break;
                }
                end += 1;
            }
            let end = (end + 1 + hashes).min(chars.len());
            for &c in &chars[i..end] {
                if keep_strings {
                    out.push(c);
                } else {
                    blank(&mut out, c);
                }
            }
            i = end;
        } else if c == '\'' && (chars.get(i + 2) == Some(&'\'') || next == Some('\\')) {
            // A character literal, not a lifetime.
            let mut end = i + 2;
            while end < chars.len() && chars[end] != '\'' {
                end += 1;
            }
            for &c in &chars[i..(end + 1).min(chars.len())] {
                blank(&mut out, c);
            }
            i = end + 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Occurrences of the whole identifier `name` in `code`, as byte offsets.
fn identifier_at<'a>(code: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    code.match_indices(name).filter_map(move |(index, _)| {
        let before = code[..index].chars().next_back();
        let after = code[index + name.len()..].chars().next();
        (!before.is_some_and(is_ident) && !after.is_some_and(is_ident)).then_some(index)
    })
}

/// Names that `use ... maybe_describe as name` or
/// `use ... maybe_describe_with as name` give the opt-in functions.
fn aliases(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for original in ["maybe_describe", "maybe_describe_with"] {
        for index in identifier_at(code, original) {
            let rest = code[index + original.len()..].trim_start();
            let Some(rest) = rest.strip_prefix("as") else {
                continue;
            };
            if !rest.starts_with(char::is_whitespace) {
                continue;
            }
            let alias: String = rest
                .trim_start()
                .chars()
                .take_while(|c| is_ident(*c))
                .collect();
            if !alias.is_empty() && alias != "_" {
                found.push(alias);
            }
        }
    }
    found
}

/// Whether code (without comments and strings) calls one of `names`, as in
/// `name(`, rather than only naming or defining it.
fn has_call(code: &str, names: &[String]) -> bool {
    names.iter().any(|name| {
        identifier_at(code, name).any(|index| {
            let defines = code[..index]
                .split_whitespace()
                .next_back()
                .is_some_and(|word| word == "fn");
            !defines && code[index + name.len()..].trim_start().starts_with('(')
        })
    })
}

/// Split leading attributes such as `#[path = "x.rs"]` or `#[cfg(test)]` off
/// a line: returns the `path` attribute's value, if any, and the rest.
fn leading_attributes(mut line: &str) -> (Option<String>, &str) {
    let mut path = None;
    while let Some(attribute) = line.strip_prefix("#[") {
        let mut depth = 1;
        let end = attribute.char_indices().find_map(|(index, c)| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(index)
        });
        let Some(end) = end else {
            return (path, "");
        };
        let body = attribute[..end].trim();
        if let Some(value) = body.strip_prefix("path")
            && value.trim_start().starts_with('=')
        {
            path = value.split('"').nth(1).map(str::to_owned);
        }
        line = attribute[end + 1..].trim_start();
    }
    (path, line)
}

/// `root` and every file reachable from it through `mod name;` declarations,
/// honouring `#[path = "..."]`. Inline `mod name { ... }` blocks are not
/// followed into their own subdirectory.
fn module_files(root: &Path) -> Vec<PathBuf> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut pending = vec![(root.to_path_buf(), true)];
    while let Some((file, owns_directory)) = pending.pop() {
        if seen.contains(&file) {
            continue;
        }
        let Ok(source) = fs::read_to_string(&file) else {
            continue;
        };
        seen.push(file.clone());
        let parent = file.parent().unwrap_or(Path::new(".")).to_path_buf();
        let directory = if owns_directory || file.file_name() == Some(OsStr::new("mod.rs")) {
            parent.clone()
        } else {
            parent.join(file.file_stem().unwrap_or_default())
        };
        let mut path_attribute = None;
        for line in strip(&source, true).lines() {
            // Attributes may share the line with the `mod` they annotate, or
            // stand on lines of their own before it.
            let (path, line) = leading_attributes(line.trim());
            if let Some(path) = path {
                path_attribute = Some(parent.join(path));
            }
            if line.is_empty() {
                continue;
            }
            let tokens: Vec<_> = line.split_whitespace().collect();
            let declared = tokens
                .iter()
                .position(|token| *token == "mod")
                .and_then(|at| {
                    let name = tokens.get(at + 1)?;
                    let name = match name.strip_suffix(';') {
                        Some(name) => name,
                        None if tokens.get(at + 2) == Some(&";") => name,
                        None => return None,
                    };
                    (!name.is_empty() && name.chars().all(is_ident)).then_some(name)
                });
            if let Some(name) = declared {
                match path_attribute.take() {
                    Some(path) => pending.push((path, true)),
                    None => {
                        pending.push((directory.join(format!("{name}.rs")), false));
                        pending.push((directory.join(name).join("mod.rs"), true));
                    }
                }
            }
            path_attribute = None;
        }
    }
    seen
}

/// `CARGO` is how cargo tells subprocesses which cargo runs them; outside
/// cargo, the `cargo` on PATH is used.
fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

/// Build the selected binary with cargo and return its path.
fn build(
    manifest: &Path,
    directory: &Path,
    cargo_args: &[OsString],
    target: &Target,
    timeout: Duration,
) -> Result<PathBuf, Box<dyn Error>> {
    let bin = target.name.as_str();
    let mut command = Command::new(cargo());
    command
        .args([
            "build",
            "--message-format=json-render-diagnostics",
            "--manifest-path",
        ])
        .arg(manifest)
        .args(cargo_args)
        .current_dir(directory);
    if cargo_option(cargo_args, &["-p", "--package"]).is_none() {
        command.args(["-p", &target.package]);
    }
    if cargo_option(cargo_args, &["--bin"]).is_none() {
        command.args(["--bin", bin]);
    }
    let output = run_bounded(&mut command, timeout)?.ok_or_else(|| {
        format!(
            "cargo build did not finish within {} s and was stopped; raise the limit with --build-timeout <seconds>",
            timeout.as_secs()
        )
    })?;
    if !output.status.success() {
        return Err(format!("cargo build failed:\n{}", tail(&output.stderr)).into());
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == bin
                && list(&message["target"]["kind"])
                    .iter()
                    .any(|kind| kind == "bin")
        })
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("cargo build did not report the `{bin}` executable").into())
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// A process outside the group (such as a `setsid` daemon) still held
    /// stdout or stderr open after `READ_GRACE`; only what was read by then
    /// is here.
    cut_short: bool,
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

    /// Whether `child` has exited, without reaping it.
    pub(super) fn exited(child: &mut Child) -> std::io::Result<bool> {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        Ok(waitid(WaitId::Pid(Pid::from_child(child)), options)?.is_some())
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

    pub(super) fn exited(child: &mut Child) -> std::io::Result<bool> {
        Ok(child.try_wait()?.is_some())
    }

    pub(super) fn stop(child: &mut Child) -> Option<String> {
        let _ = child.kill();
        Some(
            "process groups are not supported here; processes the app started may still run".into(),
        )
    }
}

/// Termination requests to `fox inspect` itself, through tokio (already a
/// dependency): SIGINT, SIGTERM, SIGHUP and SIGQUIT on Unix, Ctrl-C
/// elsewhere. SIGKILL cannot be caught: the app would survive it, and
/// `PR_SET_PDEATHSIG` needs `unsafe` (`Command::pre_exec`), which this crate
/// forbids.
struct Interrupts {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    /// The terminal closed.
    #[cfg(unix)]
    hangup: tokio::signal::unix::Signal,
    #[cfg(unix)]
    quit: tokio::signal::unix::Signal,
}

impl Interrupts {
    fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
                hangup: signal(SignalKind::hangup())?,
                quit: signal(SignalKind::quit())?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    /// Resolves with the signal's name when one arrives.
    async fn next(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.interrupt.recv() => "SIGINT",
                _ = self.terminate.recv() => "SIGTERM",
                _ = self.hangup.recv() => "SIGHUP",
                _ = self.quit.recv() => "SIGQUIT",
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            "Ctrl-C"
        }
    }
}

/// Run `command` to completion, or stop it after `timeout` and return
/// `None`. On Unix it runs in its own process group, and whatever it leaves
/// running is stopped when it ends, when it times out, or when `fox inspect`
/// receives SIGINT or SIGTERM (then an error is returned). Output is
/// collected for at most `READ_GRACE` after that, so an escaped process
/// holding a pipe open cannot hang `fox inspect`.
fn run_bounded(command: &mut Command, timeout: Duration) -> Result<Option<Output>, Box<dyn Error>> {
    // Listen before spawning, so no signal is missed. Being in its own
    // process group, the child does not get the terminal's Ctrl-C itself.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut interrupts = runtime.block_on(async { Interrupts::listen() })?;
    group::isolate(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {:?}: {error}", command.get_program()))?;
    let stdout = collect(child.stdout.take().expect("stdout is piped"));
    let stderr = collect(child.stderr.take().expect("stderr is piped"));
    let deadline = Instant::now() + timeout;
    // `Ok(true)`: exited (not reaped yet); `Ok(false)`: timed out.
    let waited: Result<bool, String> = runtime.block_on(async {
        loop {
            match group::exited(&mut child) {
                Ok(true) => return Ok(true),
                Ok(false) if Instant::now() >= deadline => return Ok(false),
                Ok(false) => {}
                Err(error) => return Err(error.to_string()),
            }
            tokio::select! {
                name = interrupts.next() => return Err(format!(
                    "interrupted by {name}; stopped {:?} and every process it started",
                    command.get_program()
                )),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    });
    // Stop the group while the leader is unreaped, then reap it.
    if let Some(warning) = group::stop(&mut child) {
        eprintln!("fox: warning: {warning}");
    }
    let status = child.wait()?;
    let status = waited?.then_some(status);
    let grace = Instant::now() + READ_GRACE;
    let finished = || {
        [&stdout, &stderr]
            .iter()
            .all(|pipe| pipe.lock().expect("pipe buffer poisoned").done)
    };
    while !finished() && Instant::now() < grace {
        thread::sleep(Duration::from_millis(10));
    }
    let cut_short = !finished();
    let take = |pipe: &std::sync::Mutex<Pipe>| {
        std::mem::take(&mut pipe.lock().expect("pipe buffer poisoned").bytes)
    };
    let (stdout, stderr) = (take(&stdout), take(&stderr));
    Ok(status.map(|status| Output {
        status,
        stdout,
        stderr,
        cut_short,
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
fn summary(description: &Value) -> String {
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
    }

    #[test]
    fn only_real_calls_count_as_opting_in() {
        let calls = |source: &str| {
            let code = strip(source, false);
            let mut names = vec![
                "maybe_describe".to_owned(),
                "maybe_describe_with".to_owned(),
            ];
            names.extend(aliases(&code));
            has_call(&code, &names)
        };
        assert!(calls("if fox_framework::inspect::maybe_describe(&app)? {"));
        assert!(calls(
            "if inspect::maybe_describe_with (args, &app, &mut out)? {"
        ));
        assert!(calls("if maybe_describe(\n&app)? {"));
        for source in [
            "// if maybe_describe(&app)? {",
            "/* maybe_describe(&app) /* nested */ maybe_describe(&app) */",
            r#"let hint = "maybe_describe(&app)";"#,
            r##"let hint = r#"maybe_describe(&app)"#;"##,
            "fn maybe_describe(app: &App) -> bool { false }",
            "use fox_framework::inspect::maybe_describe;",
            "my_maybe_describe(&app);",
            "use fox_framework::inspect::maybe_describe as describe;\nlet x = describe;",
        ] {
            assert!(!calls(source), "{source}");
        }
        // An alias imported with `use ... as` counts when it is called.
        assert!(calls(
            "use fox_framework::inspect::maybe_describe as describe;\nif describe(&app)? {}"
        ));
        assert!(calls(
            "use fox_framework::inspect::{self, maybe_describe_with as with};\nwith(a, &app, &mut o)?;"
        ));
        assert!(!calls("use x::maybe_describe as _;\n_(&app);"));
        // Comments are removed; line breaks and code are kept.
        assert_eq!(strip("a // b\nc /* d */ e", true), "a \nc     e");
        assert_eq!(strip(r#"x("//") 'a' '"'"#, false).trim_end(), "x(    )");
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
        while !group::exited(&mut child).unwrap() {
            assert!(Instant::now() < deadline, "`true` did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let state = stat.rsplit(')').next().unwrap().trim_start();
        assert!(state.starts_with('Z'), "{stat}");
        assert_eq!(group::stop(&mut child), None);
        assert!(child.wait().unwrap().success());
        assert!(!Path::new(&format!("/proc/{}", child.id())).exists());
    }

    #[test]
    fn module_files_follow_mod_declarations_only() {
        let root = std::env::temp_dir().join(format!("fox-inspect-modules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/bin/nested")).unwrap();
        fs::create_dir_all(root.join("src/bin/a")).unwrap();
        fs::create_dir_all(root.join("src/other")).unwrap();
        let write = |path: &str, text: &str| fs::write(root.join(path), text).unwrap();
        write(
            "src/bin/app.rs",
            "mod a;\npub(crate) mod nested;\n#[path = \"../other/x.rs\"]\nmod renamed;\n// mod skipped;\n\
             #[path = \"../other/y.rs\"] mod inline_path;\n#[cfg(test)] #[allow(dead_code)] mod tested;\nfn main() {}\n",
        );
        // A non-root file's modules live in a directory named after it.
        write("src/bin/a.rs", "mod b;\n");
        write("src/bin/a/b.rs", "");
        write("src/bin/nested/mod.rs", "mod deep;\n");
        write("src/bin/nested/deep.rs", "");
        write("src/other/x.rs", "");
        write("src/other/y.rs", "");
        write("src/bin/tested.rs", "");
        write("src/bin/sibling.rs", "fn main() {}");
        let mut found: Vec<_> = module_files(&root.join("src/bin/app.rs"))
            .into_iter()
            .map(|path| {
                path.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found,
            [
                "src/bin/../other/x.rs",
                "src/bin/../other/y.rs",
                "src/bin/a.rs",
                "src/bin/a/b.rs",
                "src/bin/app.rs",
                "src/bin/nested/deep.rs",
                "src/bin/nested/mod.rs",
                "src/bin/tested.rs",
            ]
        );
    }
}
