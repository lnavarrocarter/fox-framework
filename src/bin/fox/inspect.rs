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
const BUILD_TIMEOUT: Duration = Duration::from_secs(600);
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
    if !mentions_opt_in(directory)? {
        return Err(format!(
            "no Rust source under {} calls maybe_describe, so the app cannot describe itself\n{OPT_IN_HINT}",
            directory.display()
        )
        .into());
    }
    let executable = build(&manifest, directory, &options.cargo_args)?;
    let output = run_bounded(
        Command::new(&executable)
            .arg(DESCRIBE_FLAG)
            .current_dir(directory),
        options.timeout,
    )?;
    let Some(output) = output else {
        return Err(format!(
            "{} did not print a description within {} s and was stopped; it probably started serving instead\n{OPT_IN_HINT}",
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
    // The description is the last line of stdout, so log lines printed
    // before `maybe_describe` do not break it.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let description: Value = match serde_json::from_str(line) {
        Ok(value @ Value::Object(_)) => value,
        _ => {
            return Err(format!(
                "{} {DESCRIBE_FLAG} exited without printing a Fox app description\n{OPT_IN_HINT}",
                executable.display()
            )
            .into());
        }
    };
    match description.get("format_version").and_then(Value::as_u64) {
        Some(FORMAT_VERSION) => Ok(description),
        Some(version) => Err(format!(
            "the app's description has format_version {version}, but this fox reads {FORMAT_VERSION}; use the fox CLI from the app's fox-framework version"
        )
        .into()),
        None => Err(format!(
            "{} {DESCRIBE_FLAG} printed JSON without a format_version\n{OPT_IN_HINT}",
            executable.display()
        )
        .into()),
    }
}

/// Whether any `.rs` file in the project (outside `target/` and hidden
/// directories) mentions `maybe_describe`. A fast, documented pre-check, so
/// an app that has not opted in is never started as a server.
fn mentions_opt_in(directory: &Path) -> Result<bool, Box<dyn Error>> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if name != "target" && !name.to_string_lossy().starts_with('.') {
                    pending.push(entry.path());
                }
            } else if kind.is_file()
                && Path::new(&name).extension() == Some(OsStr::new("rs"))
                && fs::read_to_string(entry.path())
                    .is_ok_and(|source| source.contains("maybe_describe"))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Build the project's binary with cargo and return its path.
fn build(
    manifest: &Path,
    directory: &Path,
    cargo_args: &[OsString],
) -> Result<PathBuf, Box<dyn Error>> {
    // `CARGO` is how cargo tells subprocesses which cargo runs them; outside
    // cargo, the `cargo` on PATH is used.
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = run_bounded(
        Command::new(cargo)
            .args([
                "build",
                "--message-format=json-render-diagnostics",
                "--manifest-path",
            ])
            .arg(manifest)
            .args(cargo_args)
            .current_dir(directory),
        BUILD_TIMEOUT,
    )?
    .ok_or("cargo build did not finish within 600 s")?;
    if !output.status.success() {
        return Err(format!("cargo build failed:\n{}", tail(&output.stderr)).into());
    }
    let mut executables = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_bin = message["reason"] == "compiler-artifact"
            && message["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"));
        if let (true, Some(path)) = (is_bin, message["executable"].as_str()) {
            let name = message["target"]["name"].as_str().unwrap_or("?").to_owned();
            if !executables.iter().any(|(_, existing)| existing == path) {
                executables.push((name, path.to_owned()));
            }
        }
    }
    match executables.as_slice() {
        [(_, path)] => Ok(PathBuf::from(path)),
        [] => Err("cargo build produced no binary; pass the binary with `-- --bin <name>`".into()),
        many => Err(format!(
            "the project has several binaries ({}); choose one with `-- --bin <name>`",
            many.iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into()),
    }
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run `command` to completion, or kill it after `timeout` and return `None`.
fn run_bounded(command: &mut Command, timeout: Duration) -> Result<Option<Output>, Box<dyn Error>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {:?}: {error}", command.get_program()))?;
    let reader = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let stdout = reader(Box::new(child.stdout.take().expect("stdout is piped")));
    let stderr = reader(Box::new(child.stderr.take().expect("stderr is piped")));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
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
}
