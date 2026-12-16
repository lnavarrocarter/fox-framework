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
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Must match `fox_framework::inspect::DESCRIBE_FLAG`.
const DESCRIBE_FLAG: &str = fox_framework::inspect::DESCRIBE_FLAG;
const FORMAT_VERSION: u64 = 1;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const BUILD_TIMEOUT: Duration = Duration::from_secs(600);
const METADATA_TIMEOUT: Duration = Duration::from_secs(120);
/// How long output is still collected after the process has ended.
const READ_GRACE: Duration = Duration::from_secs(5);
const MAX_TIMEOUT_SECONDS: u64 = 3600;
const OPT_IN_HINT: &str = "hint: call `if fox_framework::inspect::maybe_describe(&app)? { return Ok(()); }` in main after building the app and before `app.bind()`; see https://lnavarrocarter.github.io/fox-framework/en/inspect.html";

pub(crate) const USAGE: &str =
    "fox inspect [<directory>] [--json] [--timeout <seconds>] [-- <cargo build arguments>]";

struct Options {
    directory: PathBuf,
    json: bool,
    timeout: Duration,
    cargo_args: Vec<OsString>,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Options, Box<dyn Error>> {
    let mut options = Options {
        directory: PathBuf::from("."),
        json: false,
        timeout: DEFAULT_TIMEOUT,
        cargo_args: Vec::new(),
    };
    let mut directory = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            options.cargo_args = args.by_ref().collect();
        } else if arg == "--json" {
            options.json = true;
        } else if arg == "--timeout" {
            let seconds = args
                .next()
                .and_then(|value| value.to_str()?.parse::<u64>().ok())
                .filter(|seconds| (1..=MAX_TIMEOUT_SECONDS).contains(seconds))
                .ok_or("--timeout requires a number of seconds between 1 and 3600")?;
            options.timeout = Duration::from_secs(seconds);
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
    if !target.calls_opt_in() {
        return Err(format!(
            "the binary `{}` ({}) never calls maybe_describe, so it cannot describe itself; nothing was built or run\n{OPT_IN_HINT}",
            target.name,
            target.bin_src.display()
        )
        .into());
    }
    let executable = build(&manifest, directory, &options.cargo_args, &target.name)?;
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
        return Err(format!(
            "{} {DESCRIBE_FLAG} exited without printing a Fox app description\n{OPT_IN_HINT}",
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
    bin_src: PathBuf,
    /// The package's library crate, which `main` may call into.
    lib_src: Option<PathBuf>,
}

impl Target {
    /// Whether the binary's crate, or its package's library crate, calls
    /// `maybe_describe` (or `maybe_describe_with`) outside comments and
    /// strings, in a file reachable through `mod` declarations.
    fn calls_opt_in(&self) -> bool {
        std::iter::once(&self.bin_src)
            .chain(&self.lib_src)
            .flat_map(|root| module_files(root))
            .any(|file| {
                fs::read_to_string(file).is_ok_and(|source| has_opt_in_call(&strip(&source, false)))
            })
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

/// Whether code (without comments and strings) calls `maybe_describe(` or
/// `maybe_describe_with(`, rather than only naming or defining it.
fn has_opt_in_call(code: &str) -> bool {
    code.match_indices("maybe_describe").any(|(index, word)| {
        let before = &code[..index];
        if before.chars().next_back().is_some_and(is_ident) {
            return false;
        }
        let words: Vec<_> = before.split_whitespace().rev().take(1).collect();
        if words.first().is_some_and(|word| *word == "fn") {
            return false;
        }
        let rest = &code[index + word.len()..];
        let rest = rest.strip_prefix("_with").unwrap_or(rest);
        rest.trim_start().starts_with('(')
    })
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
            let line = line.trim();
            if line.starts_with("#[path") {
                path_attribute = line.split('"').nth(1).map(|path| parent.join(path));
                continue;
            }
            if line.starts_with("#[") || line.is_empty() {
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
    bin: &str,
) -> Result<PathBuf, Box<dyn Error>> {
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
    if cargo_option(cargo_args, &["--bin"]).is_none() {
        command.args(["--bin", bin]);
    }
    let output = run_bounded(&mut command, BUILD_TIMEOUT)?
        .ok_or("cargo build did not finish within 600 s")?;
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
}

/// Stop `child` and, on Unix, every process in its process group, such as a
/// server or a `sleep` it spawned that still holds its output pipes.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        // `std` cannot signal a process group without `unsafe`, which this
        // crate forbids, so ask the system's `kill`.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Termination requests to `fox inspect` itself, through tokio (already a
/// dependency): SIGINT and SIGTERM on Unix, Ctrl-C elsewhere.
struct Interrupts {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Interrupts {
    fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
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
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {:?}: {error}", command.get_program()))?;
    let (sender, receiver) = mpsc::channel();
    let pipes: [(bool, Box<dyn Read + Send>); 2] = [
        (
            true,
            Box::new(child.stdout.take().expect("stdout is piped")),
        ),
        (
            false,
            Box::new(child.stderr.take().expect("stderr is piped")),
        ),
    ];
    for (is_stdout, mut pipe) in pipes {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sender.send((is_stdout, bytes));
        });
    }
    drop(sender);
    let deadline = Instant::now() + timeout;
    let waited: Result<Option<ExitStatus>, String> = runtime.block_on(async {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(Some(status)),
                Ok(None) if Instant::now() >= deadline => return Ok(None),
                Ok(None) => {}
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
    stop(&mut child);
    let _ = child.wait();
    let status = waited?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let grace = Instant::now() + READ_GRACE;
    for _ in 0..2 {
        let remaining = grace.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(remaining) {
            Ok((true, bytes)) => stdout = bytes,
            Ok((false, bytes)) => stderr = bytes,
            Err(_) => break,
        }
    }
    Ok(status.map(|status| Output {
        status,
        stdout,
        stderr,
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
        for bad in [
            &["--yaml"][..],
            &["a", "b"],
            &["--timeout"],
            &["--timeout", "0"],
            &["--timeout", "x"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_real_calls_count_as_opting_in() {
        let calls = |source: &str| has_opt_in_call(&strip(source, false));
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
        ] {
            assert!(!calls(source), "{source}");
        }
        // Comments are removed; line breaks and code are kept.
        assert_eq!(strip("a // b\nc /* d */ e", true), "a \nc     e");
        assert_eq!(strip(r#"x("//") 'a' '"'"#, false).trim_end(), "x(    )");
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
            "mod a;\npub(crate) mod nested;\n#[path = \"../other/x.rs\"]\nmod renamed;\n// mod skipped;\nfn main() {}\n",
        );
        // A non-root file's modules live in a directory named after it.
        write("src/bin/a.rs", "mod b;\n");
        write("src/bin/a/b.rs", "");
        write("src/bin/nested/mod.rs", "mod deep;\n");
        write("src/bin/nested/deep.rs", "");
        write("src/other/x.rs", "");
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
                "src/bin/a.rs",
                "src/bin/a/b.rs",
                "src/bin/app.rs",
                "src/bin/nested/deep.rs",
                "src/bin/nested/mod.rs",
            ]
        );
    }
}
