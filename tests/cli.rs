use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "fox-rust-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn generated_project_compiles_and_existing_directories_are_not_overwritten() {
    let temp = Temp::new();
    let project = temp.0.join("hello-fox");
    let project = project.to_str().unwrap();
    let framework = env!("CARGO_MANIFEST_DIR");
    let result = cli(&["new", project, "--framework-path", framework]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // The app is built in src/lib.rs, served by src/main.rs and described,
    // without serving, by examples/fox-describe.rs.
    let read = |path: &str| fs::read_to_string(Path::new(project).join(path)).unwrap();
    let main = read("src/main.rs");
    let library = read("src/lib.rs");
    assert!(library.contains("pub fn app(config: ServerConfig)"));
    // The insertion points of `fox gen`, once each.
    for marker in ["\n// fox:gen:modules ", "\n    // fox:gen:register "] {
        assert_eq!(library.matches(marker).count(), 1, "{marker}");
    }
    let manifest = read("Cargo.toml");
    assert!(
        manifest.ends_with("\n[dev-dependencies]\nhttp = \"1\"\nhttp-body-util = \"0.1\"\n"),
        "{manifest}"
    );
    assert!(main.contains("hello_fox::app(config)?.bind()"));
    let describe = read("examples/fox-describe.rs");
    assert!(describe.contains("hello_fox::app(fox_framework::ServerConfig::default())?"));
    assert!(describe.contains("fox_framework::inspect::describe_json(&app)"));
    assert!(!describe.contains("bind"));
    // Coding agents get build/test commands, layout, conventions and docs.
    let agents = fs::read_to_string(Path::new(project).join("AGENTS.md")).unwrap();
    assert_eq!(agents, include_str!("../src/scaffold/AGENTS.md"));
    for expected in [
        "cargo test",
        "src/main.rs",
        "FOX_ADDR",
        "/llms.txt",
        "/llms-full.txt",
        "fox inspect",
        "fox gen route",
        "// fox:gen:register",
        "fox_gen_plan",
    ] {
        assert!(agents.contains(expected), "AGENTS.md lacks {expected}");
    }
    let again = cli(&["new", project, "--framework-path", framework]);
    assert!(!again.status.success());
    assert_eq!(
        fs::read_to_string(Path::new(project).join("src/main.rs")).unwrap(),
        main
    );
    // Offline validation must reuse the cached workspace resolution, including
    // locked versions subsequently yanked from the registry.
    fs::copy(
        Path::new(framework).join("Cargo.lock"),
        Path::new(project).join("Cargo.lock"),
    )
    .unwrap();
    // Build and run its tests, as the generated AGENTS.md tells agents to.
    let check = Command::new(env!("CARGO"))
        .args(["test", "--offline", "--manifest-path"])
        .arg(Path::new(project).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(Path::new(framework).join("target/scaffold-check"))
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn invalid_arguments_fail_without_creating_a_project() {
    let temp = Temp::new();
    let invalid = temp.0.join("bad.name");
    assert!(!cli(&["new", invalid.to_str().unwrap()]).status.success());
    assert!(!invalid.exists());
    for args in [
        &["unknown"][..],
        &["new"],
        &["new", "fn"],
        &["--help", "extra"],
        &["new", "valid", "--framework-path"],
    ] {
        assert!(!cli(args).status.success());
    }
    // A project whose crate name is one of its own dependencies would not
    // compile, so it is refused before anything is written.
    for (name, crate_name) in [
        ("serde-json", "serde_json"),
        ("tokio", "tokio"),
        ("fox_framework", "fox_framework"),
        ("tracing-subscriber", "tracing_subscriber"),
        ("std", "std"),
        ("core", "core"),
        ("alloc", "alloc"),
        ("test", "test"),
        ("proc-macro", "proc_macro"),
        ("http-body-util", "http_body_util"),
    ] {
        let project = temp.0.join(name);
        let output = cli(&["new", project.to_str().unwrap()]);
        assert!(!output.status.success(), "{name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(&format!("would be the crate `{crate_name}`"))
                && stderr.contains("choose another name"),
            "{stderr}"
        );
        assert!(!project.exists(), "{name}");
    }
    assert!(cli(&["--help"]).status.success());
    assert!(
        String::from_utf8(cli(&["--version"]).stdout)
            .unwrap()
            .contains(env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn inspect_describes_a_generated_project_as_schema_valid_json() {
    let temp = Temp::new();
    let project = temp.0.join("inspect-fox");
    let framework = env!("CARGO_MANIFEST_DIR");
    let created = cli(&[
        "new",
        project.to_str().unwrap(),
        "--framework-path",
        framework,
    ]);
    assert!(created.status.success());
    fs::copy(
        Path::new(framework).join("Cargo.lock"),
        project.join("Cargo.lock"),
    )
    .unwrap();
    let target = Path::new(framework).join("target/scaffold-check");
    let inspect = |json: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fox"));
        command.arg("inspect").arg(&project);
        if json {
            command.arg("--json");
        }
        // Offline, reusing the scaffold build, with the cargo running this test.
        let output = command
            .args(["--timeout", "120", "--", "--offline", "--target-dir"])
            .arg(&target)
            .env("CARGO", env!("CARGO"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let description: serde_json::Value = serde_json::from_str(&inspect(true)).unwrap();
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../docs/contracts/app-description-v1.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(&description)
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(description["format_version"], 1);
    let routes: Vec<_> = description["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| {
            format!(
                "{} {}",
                route["method"].as_str().unwrap(),
                route["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(routes, ["GET /", "GET /health", "GET /hello/:name"]);
    assert_eq!(
        description["middleware"][1]["name"],
        "fox_framework::middleware::security_headers"
    );
    assert_eq!(description["features"], serde_json::json!(["server"]));
    let summary = inspect(false);
    assert!(summary.contains("Routes (3):"), "{summary}");
    assert!(summary.contains("GET     /hello/:name"), "{summary}");
    assert!(summary.contains("OpenAPI: none"), "{summary}");
}

/// A crate in `temp` without dependencies, so it builds offline in seconds.
fn plain_crate(temp: &Temp, name: &str, files: &[(&str, &str)]) {
    fs::write(
        temp.0.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .unwrap();
    for (path, text) in files {
        let path = temp.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn inspect_crate(temp: &Temp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("inspect")
        .arg(&temp.0)
        .args(args)
        .env("CARGO", env!("CARGO"))
        .output()
        .unwrap()
}

/// A server `main` that records that it started: describing must never run it.
const SERVER_MAIN: &str = r#"fn main() {
    std::fs::write("server-started", "").unwrap();
}
"#;

/// Prints a minimal description between log lines, followed by a JSON log
/// line and a logged plugin snapshot, which also has a `format_version`.
const DESCRIBER: &str = r#"fn main() {
    println!("INFO starting");
    println!("{{\"format_version\":1,\"kind\":\"fox.app\",\"fox_version\":\"0.0.0\",\"routes\":[]}}");
    println!("INFO description printed");
    println!("{{\"level\":\"info\",\"message\":\"done\"}}");
    println!("{{\"format_version\":1,\"plugins\":[]}}");
}
"#;

#[test]
fn inspect_without_a_describe_target_fails_before_building_with_the_file_to_add() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "plain",
        &[("src/lib.rs", ""), ("src/main.rs", SERVER_MAIN)],
    );
    let output = inspect_crate(&temp, &["--json", "--", "--offline"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    for expected in [
        "no `fox-describe` example or binary in package `plain`",
        "examples/fox-describe.rs",
        "fn main() -> Result<(), Box<dyn std::error::Error>> {\n    let app = plain::app(fox_framework::ServerConfig::default())?;\n    println!(\"{}\", fox_framework::inspect::describe_json(&app));\n    Ok(())\n}",
        "--assume-opt-in -- --bin <name>",
        "Risk:",
    ] {
        assert!(stderr.contains(expected), "{expected}\n{stderr}");
    }
    // Nothing was built or run.
    assert!(!temp.0.join("target").exists());
    assert!(!temp.0.join("server-started").exists());
    let missing = cli(&["inspect", temp.0.join("nowhere").to_str().unwrap()]);
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("has no Cargo.toml")
    );
    assert!(!cli(&["inspect", "--yaml"]).status.success());
}

#[test]
fn inspect_runs_another_binary_only_with_assume_opt_in() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "app",
        &[
            ("src/main.rs", SERVER_MAIN),
            ("src/bin/describer.rs", DESCRIBER),
        ],
    );
    let refused = inspect_crate(&temp, &["--json", "--", "--offline", "--bin", "describer"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("--assume-opt-in"), "{stderr}");
    assert!(stderr.contains("Risk:"), "{stderr}");
    assert!(!temp.0.join("target").exists());
    let flag_alone = inspect_crate(&temp, &["--assume-opt-in", "--", "--offline"]);
    let stderr = String::from_utf8(flag_alone.stderr).unwrap();
    assert!(stderr.contains("-- --bin <name>"), "{stderr}");
    let assumed = inspect_crate(
        &temp,
        &[
            "--json",
            "--assume-opt-in",
            "--",
            "--offline",
            "--bin",
            "describer",
        ],
    );
    assert!(
        assumed.status.success(),
        "{}",
        String::from_utf8_lossy(&assumed.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&assumed.stdout).unwrap();
    assert_eq!(
        description,
        serde_json::json!({"format_version": 1, "kind": "fox.app", "fox_version": "0.0.0", "routes": []})
    );
    assert!(!temp.0.join("server-started").exists());
}

#[test]
fn inspect_prefers_the_fox_describe_example_and_skips_log_lines() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "app",
        &[
            ("src/main.rs", SERVER_MAIN),
            // A `fox-describe` binary that must lose to the example.
            ("src/bin/fox-describe.rs", "fn main() { panic!(\"bin\") }\n"),
            ("examples/fox-describe.rs", DESCRIBER),
        ],
    );
    let output = inspect_crate(&temp, &["--json", "--", "--offline"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // The description, not the plugin snapshot printed after it.
    assert_eq!(
        description,
        serde_json::json!({"format_version": 1, "kind": "fox.app", "fox_version": "0.0.0", "routes": []})
    );
    assert!(!temp.0.join("server-started").exists());
    // `--example <name>` names another example explicitly.
    fs::write(temp.0.join("examples/other.rs"), DESCRIBER).unwrap();
    let other = inspect_crate(&temp, &["--json", "--", "--offline", "--example", "other"]);
    assert!(
        other.status.success(),
        "{}",
        String::from_utf8_lossy(&other.stderr)
    );
}

#[test]
fn inspect_finds_the_describe_target_outside_default_members() {
    let temp = Temp::new();
    // A virtual workspace whose default-members leave out the package with
    // the describe target: `--example fox-describe` alone would not find it.
    fs::write(
        temp.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"core\", \"server\"]\ndefault-members = [\"core\"]\n",
    )
    .unwrap();
    let package = |name: &str, files: &[(&str, &str)]| {
        let directory = temp.0.join(name);
        for (path, text) in files {
            let path = directory.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::write(
            directory.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
    };
    package("core", &[("src/lib.rs", "pub fn answer() -> u32 { 42 }\n")]);
    package(
        "server",
        &[
            ("src/main.rs", SERVER_MAIN),
            ("examples/fox-describe.rs", DESCRIBER),
        ],
    );
    // No -p: the package is found; and every -p spelling cargo accepts.
    for args in [
        &["--offline"][..],
        &["--offline", "-pserver"],
        &["--offline", "-p", "server@0.1.0"],
        &["--offline", "--package=server"],
        &["--offline", "-p", "serv*"],
        &["--offline", "-p", "s?rver"],
    ] {
        let mut all = vec!["--json", "--"];
        all.extend(args);
        let output = inspect_crate(&temp, &all);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(description["format_version"], 1);
    }
    let none = inspect_crate(&temp, &["--", "--offline", "-p", "svc-*"]);
    let stderr = String::from_utf8(none.stderr).unwrap();
    assert!(
        stderr.contains("-p svc-* matched no package of this project; its packages: core, server"),
        "{stderr}"
    );
    let core = inspect_crate(&temp, &["--", "--offline", "-p", "core"]);
    let stderr = String::from_utf8(core.stderr).unwrap();
    assert!(
        stderr.contains("no `fox-describe` example or binary in package `core`"),
        "{stderr}"
    );
}

#[test]
fn inspect_finds_an_explicit_example_or_bin_outside_default_members() {
    let temp = Temp::new();
    // A virtual workspace whose default-members leave out `server`, which
    // owns the named targets: `--example other` alone would not find it.
    fs::write(
        temp.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"core\", \"server\"]\ndefault-members = [\"core\"]\n",
    )
    .unwrap();
    let package = |name: &str, files: &[(&str, &str)]| {
        let directory = temp.0.join(name);
        for (path, text) in files {
            let path = directory.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::write(
            directory.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
    };
    package(
        "core",
        &[
            ("src/lib.rs", "pub fn answer() -> u32 { 42 }\n"),
            ("examples/shared.rs", DESCRIBER),
        ],
    );
    package(
        "server",
        &[
            ("src/main.rs", SERVER_MAIN),
            ("src/bin/describer.rs", DESCRIBER),
            ("examples/other.rs", DESCRIBER),
            ("examples/shared.rs", DESCRIBER),
        ],
    );
    for args in [
        &["--json", "--", "--offline", "--example", "other"][..],
        &[
            "--json",
            "--",
            "--offline",
            "-p",
            "server",
            "--example",
            "other",
        ],
        &[
            "--json",
            "--assume-opt-in",
            "--",
            "--offline",
            "--bin",
            "describer",
        ],
    ] {
        let output = inspect_crate(&temp, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(description["format_version"], 1);
    }
    assert!(!temp.0.join("server/server-started").exists());
    // Two packages own `shared`: fox inspect asks which one.
    let both = inspect_crate(&temp, &["--", "--offline", "--example", "shared"]);
    let stderr = String::from_utf8(both.stderr).unwrap();
    assert!(
        stderr.contains(
            "several packages have a `shared` example (core, server); choose one with `-- -p <package>`"
        ),
        "{stderr}"
    );
    let chosen = inspect_crate(
        &temp,
        &[
            "--json",
            "--",
            "--offline",
            "-p",
            "core",
            "--example",
            "shared",
        ],
    );
    assert!(
        chosen.status.success(),
        "{}",
        String::from_utf8_lossy(&chosen.stderr)
    );
}

#[test]
fn inspect_describes_a_member_whose_name_a_dependency_shares() {
    let temp = Temp::new();
    // The member `config` and the path dependency `config` (outside the
    // workspace) are both in the graph; fox inspect selects the member by
    // its package id, so the name alone never has to tell them apart.
    fs::write(
        temp.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"app\", \"config\"]\nexclude = [\"vendor\"]\n",
    )
    .unwrap();
    // `(directory, name@version, dependencies, files)`; the two `config`
    // packages need different versions, or the lockfile cannot tell them
    // apart.
    let package = |directory: &str, id: &str, dependencies: &str, files: &[(&str, &str)]| {
        let (name, version) = id.split_once('@').unwrap();
        let directory = temp.0.join(directory);
        for (path, text) in files {
            let path = directory.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::write(
            directory.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n\n[dependencies]\n{dependencies}"),
        )
        .unwrap();
    };
    package(
        "vendor/config",
        "config@0.2.0",
        "",
        &[("src/lib.rs", "pub fn value() -> u32 { 1 }\n")],
    );
    package(
        "app",
        "app@0.1.0",
        "config = { path = \"../vendor/config\" }\n",
        &[("src/main.rs", SERVER_MAIN)],
    );
    package(
        "config",
        "config@0.1.0",
        "",
        &[
            ("src/lib.rs", "pub fn value() -> u32 { 2 }\n"),
            ("examples/fox-describe.rs", DESCRIBER),
            ("examples/other.rs", DESCRIBER),
        ],
    );
    for args in [
        &["--json", "--", "--offline"][..],
        &["--json", "--", "--offline", "--example", "other"],
    ] {
        let output = inspect_crate(&temp, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(description["kind"], "fox.app");
    }
}

/// A crate whose `fox-describe` example serves instead of describing: it
/// starts `sleep 300` inheriting stdout, records both process ids, then
/// blocks. Built already.
#[cfg(target_os = "linux")]
fn hanging_crate() -> Temp {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "hangs",
        &[
            ("src/main.rs", SERVER_MAIN),
            (
                "examples/fox-describe.rs",
                r#"// Never describes: starts a child that inherits stdout, then blocks.
fn main() {
    let child = std::process::Command::new("sleep").arg("300").spawn().unwrap();
    std::fs::write("grandchild.pid", child.id().to_string()).unwrap();
    std::fs::write("app.pid", std::process::id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}
"#,
            ),
        ],
    );
    // Build first, so later timings measure only the run.
    let build = Command::new(env!("CARGO"))
        .args([
            "build",
            "--offline",
            "--example",
            "fox-describe",
            "--manifest-path",
        ])
        .arg(temp.0.join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(build.status.success());
    temp
}

/// Assert that the app and its `sleep` stopped: gone, or a zombie waiting
/// to be reaped by its new parent.
#[cfg(target_os = "linux")]
fn assert_app_stopped(temp: &Temp) {
    for file in ["app.pid", "grandchild.pid"] {
        let pid = fs::read_to_string(temp.0.join(file)).unwrap();
        let stat = Path::new("/proc").join(pid.trim()).join("stat");
        let running = || {
            fs::read_to_string(&stat).is_ok_and(|stat| {
                !stat
                    .rsplit(')')
                    .next()
                    .unwrap_or_default()
                    .trim_start()
                    .starts_with('Z')
            })
        };
        let stopped = (0..100).any(|_| {
            let running = running();
            if running {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            !running
        });
        assert!(stopped, "{file} {pid} is still running");
    }
}

/// An opt-in binary that prints its description and then serves (here:
/// starts a child and blocks) is stopped, with what it started, soon after
/// the description, which is printed with exit 0 instead of a timeout.
#[cfg(target_os = "linux")]
#[test]
fn inspect_stops_an_opt_in_binary_once_it_describes_itself() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "serves",
        &[(
            "src/main.rs",
            r#"fn main() {
    println!("{{\"format_version\":1,\"kind\":\"fox.app\",\"fox_version\":\"0.0.0\",\"routes\":[]}}");
    let child = std::process::Command::new("sleep").arg("300").spawn().unwrap();
    std::fs::write("grandchild.pid", child.id().to_string()).unwrap();
    std::fs::write("app.pid", std::process::id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}
"#,
        )],
    );
    let build = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--bin", "serves", "--manifest-path"])
        .arg(temp.0.join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(build.status.success());
    let started = std::time::Instant::now();
    let output = inspect_crate(
        &temp,
        &[
            "--json",
            "--timeout",
            "60",
            "--assume-opt-in",
            "--",
            "--offline",
            "--bin",
            "serves",
        ],
    );
    let elapsed = started.elapsed();
    let _reap = Reap(fs::read_to_string(temp.0.join("grandchild.pid")).ok());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(description["kind"], "fox.app");
    assert!(elapsed < std::time::Duration::from_secs(20), "{elapsed:?}");
    assert_app_stopped(&temp);
}

/// A description printed less than `DESCRIBED_GRACE` before `--timeout`
/// still counts: the timeout ends the grace early, and the description is
/// used instead of "did not print a description".
#[cfg(target_os = "linux")]
#[test]
fn inspect_uses_a_description_printed_just_before_the_timeout() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "late",
        &[(
            "src/main.rs",
            r#"fn main() {
    std::thread::sleep(std::time::Duration::from_millis(500));
    println!("{{\"format_version\":1,\"kind\":\"fox.app\",\"fox_version\":\"0.0.0\",\"routes\":[]}}");
    let child = std::process::Command::new("sleep").arg("300").spawn().unwrap();
    std::fs::write("grandchild.pid", child.id().to_string()).unwrap();
    std::fs::write("app.pid", std::process::id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}
"#,
        )],
    );
    let build = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--bin", "late", "--manifest-path"])
        .arg(temp.0.join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(build.status.success());
    let output = inspect_crate(
        &temp,
        &[
            "--json",
            "--timeout",
            "1",
            "--assume-opt-in",
            "--",
            "--offline",
            "--bin",
            "late",
        ],
    );
    let _reap = Reap(fs::read_to_string(temp.0.join("grandchild.pid")).ok());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(description["kind"], "fox.app");
    assert_app_stopped(&temp);
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_timeout_stops_the_app_and_everything_it_started() {
    let temp = hanging_crate();
    let started = std::time::Instant::now();
    let output = inspect_crate(&temp, &["--json", "--timeout", "2", "--", "--offline"]);
    let elapsed = started.elapsed();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("within 2 s and was stopped"), "{stderr}");
    assert!(elapsed < std::time::Duration::from_secs(30), "{elapsed:?}");
    assert_app_stopped(&temp);
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_stopped_by_a_signal_stops_the_app_and_everything_it_started() {
    let temp = hanging_crate();
    for signal in ["INT", "TERM", "HUP", "QUIT"] {
        for file in ["app.pid", "grandchild.pid"] {
            let _ = fs::remove_file(temp.0.join(file));
        }
        let mut inspect = Command::new(env!("CARGO_BIN_EXE_fox"))
            .arg("inspect")
            .arg(&temp.0)
            .args(["--json", "--timeout", "120", "--", "--offline"])
            .env("CARGO", env!("CARGO"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Wait until the app runs and has started its child.
        let ready = (0..600).any(|_| {
            let ready = temp.0.join("app.pid").exists();
            if !ready {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            ready
        });
        assert!(ready, "the app did not start");
        let sent = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(inspect.id().to_string())
            .status()
            .unwrap();
        assert!(sent.success());
        let started = std::time::Instant::now();
        let exited = (0..200).any(|_| {
            let exited = inspect.try_wait().unwrap().is_some();
            if !exited {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            exited
        });
        assert!(exited, "fox inspect ignored SIG{signal}");
        let output = inspect.wait_with_output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(&format!("interrupted by SIG{signal}")),
            "{stderr}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_app_stopped(&temp);
    }
}

/// Kills a leftover process by id when dropped.
#[cfg(target_os = "linux")]
struct Reap(Option<String>);

#[cfg(target_os = "linux")]
impl Drop for Reap {
    fn drop(&mut self) {
        if let Some(pid) = &self.0 {
            let _ = Command::new("kill").args(["-KILL", pid.trim()]).status();
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_keeps_output_read_before_a_daemon_holding_stdout() {
    let temp = Temp::new();
    // Each example leaves a `setsid` daemon (outside the process group) that
    // inherits stdout and never closes it, then exits.
    let daemon = r#"
fn daemon(name: &str) {
    let child = std::process::Command::new("setsid")
        .args(["sleep", "300"])
        .spawn()
        .unwrap();
    std::fs::write(name, child.id().to_string()).unwrap();
}
"#;
    let described = format!(
        r#"{daemon}
fn main() {{
    println!("{{{{\"format_version\":1,\"kind\":\"fox.app\",\"fox_version\":\"0.0.0\",\"routes\":[]}}}}");
    daemon("described.pid");
}}
"#
    );
    let silent = format!(
        r#"{daemon}
fn main() {{
    println!("INFO no description here");
    daemon("silent.pid");
}}
"#
    );
    plain_crate(
        &temp,
        "daemons",
        &[
            ("src/main.rs", SERVER_MAIN),
            ("examples/described.rs", &described),
            ("examples/silent.rs", &silent),
        ],
    );
    let output = inspect_crate(
        &temp,
        &["--json", "--", "--offline", "--example", "described"],
    );
    let _reap = Reap(fs::read_to_string(temp.0.join("described.pid")).ok());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(description["format_version"], 1);
    let output = inspect_crate(&temp, &["--json", "--", "--offline", "--example", "silent"]);
    let _reap = Reap(fs::read_to_string(temp.0.join("silent.pid")).ok());
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("output was cut short"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_keeps_an_inherited_ignored_sighup_ignored() {
    let temp = Temp::new();
    plain_crate(
        &temp,
        "slow",
        &[
            ("src/main.rs", SERVER_MAIN),
            (
                "examples/fox-describe.rs",
                r#"// Describes after a pause, leaving time for a SIGHUP.
fn main() {
    std::fs::write("app.pid", std::process::id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    println!("{{\"format_version\":1,\"kind\":\"fox.app\",\"fox_version\":\"0.0.0\",\"routes\":[]}}");
}
"#,
            ),
        ],
    );
    // As under `nohup`: SIGHUP is ignored when fox inspect starts.
    let inspect = Command::new("sh")
        .arg("-c")
        .arg("trap '' HUP; exec \"$0\" inspect \"$1\" --json -- --offline")
        .arg(env!("CARGO_BIN_EXE_fox"))
        .arg(&temp.0)
        .env("CARGO", env!("CARGO"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let ready = (0..600).any(|_| {
        let ready = temp.0.join("app.pid").exists();
        if !ready {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        ready
    });
    assert!(ready, "the describe target did not start");
    let sent = Command::new("kill")
        .args(["-HUP", &inspect.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let output = inspect.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(description["format_version"], 1);
}

#[cfg(target_os = "linux")]
#[test]
fn inspect_leaves_helpers_the_build_started_running() {
    let temp = Temp::new();
    // A build script that leaves a helper running, as an sccache server
    // does: same session and process group, stdio detached.
    plain_crate(
        &temp,
        "helped",
        &[
            ("src/main.rs", SERVER_MAIN),
            ("examples/fox-describe.rs", DESCRIBER),
            (
                "build.rs",
                r#"use std::process::{Command, Stdio};
fn main() {
    let helper = Command::new("sleep")
        .arg("300")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let directory = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    std::fs::write(format!("{directory}/helper.pid"), helper.id().to_string()).unwrap();
}
"#,
            ),
        ],
    );
    let output = inspect_crate(&temp, &["--json", "--", "--offline"]);
    let pid = fs::read_to_string(temp.0.join("helper.pid")).ok();
    let _reap = Reap(pid.clone());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pid = pid.expect("the build script ran");
    let stat = fs::read_to_string(Path::new("/proc").join(pid.trim()).join("stat"))
        .expect("the build helper was stopped");
    let state = stat.rsplit(')').next().unwrap().trim_start();
    assert!(
        !state.starts_with('Z'),
        "the build helper was stopped: {stat}"
    );
}

/// On a build timeout cargo's whole process group gets SIGTERM (cargo does
/// not pass it on to rustc or build scripts), then SIGKILL after 3 s.
#[cfg(target_os = "linux")]
#[test]
fn inspect_stops_cargo_and_everything_it_started_on_a_build_timeout() {
    let temp = Temp::new();
    plain_crate(&temp, "slow", &[("src/main.rs", SERVER_MAIN)]);
    // A stand-in for cargo that starts a child (as cargo starts rustc and
    // build scripts), then runs until stopped. It records SIGTERM, and
    // either exits on it or, when told to, ignores it.
    let cargo = temp.0.join("fake-cargo.sh");
    fs::write(
        &cargo,
        r#"#!/bin/sh
# fox inspect reads the packages first: list none, so it adds no `-p`.
[ "$1" = metadata ] && { echo '{"packages":[]}'; exit 0; }
sleep 300 &
echo $! > "$FAKE_CARGO_DIR/grandchild.pid"
echo $$ > "$FAKE_CARGO_DIR/app.pid"
if [ -n "$FAKE_CARGO_IGNORE_TERM" ]; then
    trap 'echo term > "$FAKE_CARGO_DIR/cargo.log"' TERM
    while :; do sleep 0.1; done
fi
trap 'echo term > "$FAKE_CARGO_DIR/cargo.log"; exit 143' TERM
while :; do sleep 0.1; done
"#,
    )
    .unwrap();
    let chmod = Command::new("chmod")
        .arg("+x")
        .arg(&cargo)
        .status()
        .unwrap();
    assert!(chmod.success());
    for ignore_term in [false, true] {
        for file in ["app.pid", "grandchild.pid", "cargo.log"] {
            let _ = fs::remove_file(temp.0.join(file));
        }
        let started = std::time::Instant::now();
        let mut command = Command::new(env!("CARGO_BIN_EXE_fox"));
        command
            .arg("inspect")
            .arg(&temp.0)
            .args(["--build-timeout", "1", "--", "--example", "any"])
            .env("CARGO", &cargo)
            .env("FAKE_CARGO_DIR", &temp.0);
        if ignore_term {
            command.env("FAKE_CARGO_IGNORE_TERM", "1");
        }
        let output = command.output().unwrap();
        let _reap = Reap(fs::read_to_string(temp.0.join("grandchild.pid")).ok());
        let elapsed = started.elapsed();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("cargo build did not finish within 1 s"),
            "{stderr}"
        );
        assert_eq!(
            fs::read_to_string(temp.0.join("cargo.log")).unwrap().trim(),
            "term"
        );
        // The stand-in and its child are both gone.
        assert_app_stopped(&temp);
        if ignore_term {
            // Killed once the 3 s grace period ran out.
            assert!(elapsed >= std::time::Duration::from_secs(4), "{elapsed:?}");
        } else {
            // It exited on SIGTERM, before the grace period ran out.
            assert!(elapsed < std::time::Duration::from_secs(4), "{elapsed:?}");
        }
    }
}

/// A member whose Cargo.toml is a symlink is still recognised as the
/// package in the directory.
#[cfg(unix)]
#[test]
fn inspect_finds_the_package_of_a_symlinked_manifest() {
    let temp = Temp::new();
    fs::write(
        temp.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"core\", \"server\"]\n",
    )
    .unwrap();
    // Both members have a describe target: only the directory's package
    // must be chosen.
    for name in ["core", "server"] {
        let directory = temp.0.join(name);
        fs::create_dir_all(directory.join("src")).unwrap();
        fs::create_dir_all(directory.join("examples")).unwrap();
        fs::write(directory.join("src/main.rs"), SERVER_MAIN).unwrap();
        fs::write(directory.join("examples/fox-describe.rs"), DESCRIBER).unwrap();
        let manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
        if name == "server" {
            fs::create_dir_all(temp.0.join("manifests")).unwrap();
            fs::write(temp.0.join("manifests/server.toml"), manifest).unwrap();
            std::os::unix::fs::symlink(
                temp.0.join("manifests/server.toml"),
                directory.join("Cargo.toml"),
            )
            .unwrap();
        } else {
            fs::write(directory.join("Cargo.toml"), manifest).unwrap();
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("inspect")
        .arg(temp.0.join("server"))
        .args(["--json", "--", "--offline"])
        .env("CARGO", env!("CARGO"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let description: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(description["format_version"], 1);
}

/// Write `script` as an executable stand-in for cargo in `temp`.
#[cfg(target_os = "linux")]
fn fake_cargo(temp: &Temp, script: &str) -> PathBuf {
    let cargo = temp.0.join("fake-cargo.sh");
    fs::write(&cargo, script).unwrap();
    let chmod = Command::new("chmod")
        .arg("+x")
        .arg(&cargo)
        .status()
        .unwrap();
    assert!(chmod.success());
    cargo
}

/// A build that stops for terminal input (as a background process that
/// reads /dev/tty does, e.g. for git credentials) fails at once with a hint,
/// instead of waiting silently for the timeout; git is told not to prompt.
#[cfg(target_os = "linux")]
#[test]
fn inspect_fails_fast_when_the_build_stops_for_terminal_input() {
    let temp = Temp::new();
    plain_crate(&temp, "prompts", &[("src/main.rs", SERVER_MAIN)]);
    // SIGTTIN stops the stand-in itself (the group leader), or a process
    // it started; no terminal is needed for that.
    let cargo = fake_cargo(
        &temp,
        r#"#!/bin/sh
# fox inspect reads the packages first: list none, so it adds no `-p`.
[ "$1" = metadata ] && { echo '{"packages":[]}'; exit 0; }
echo "$GIT_TERMINAL_PROMPT" > "$FAKE_CARGO_DIR/prompt.env"
sleep 300 &
echo $! > "$FAKE_CARGO_DIR/grandchild.pid"
echo $$ > "$FAKE_CARGO_DIR/app.pid"
if [ -n "$FAKE_CARGO_MEMBER" ]; then
    sh -c 'kill -TTIN $$' &
else
    kill -TTIN $$
fi
while :; do sleep 0.1; done
"#,
    );
    for member in [false, true] {
        for file in ["app.pid", "grandchild.pid", "prompt.env"] {
            let _ = fs::remove_file(temp.0.join(file));
        }
        let started = std::time::Instant::now();
        let mut command = Command::new(env!("CARGO_BIN_EXE_fox"));
        command
            .arg("inspect")
            .arg(&temp.0)
            .args(["--build-timeout", "120", "--", "--example", "any"])
            .env("CARGO", &cargo)
            .env("FAKE_CARGO_DIR", &temp.0)
            .env_remove("GIT_TERMINAL_PROMPT");
        if member {
            command.env("FAKE_CARGO_MEMBER", "1");
        }
        let output = command.output().unwrap();
        let _reap = Reap(fs::read_to_string(temp.0.join("grandchild.pid")).ok());
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("the build stopped waiting for terminal input (e.g. git credentials); run `cargo build` once in this directory, then retry"),
            "member {member}: {stderr}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            fs::read_to_string(temp.0.join("prompt.env"))
                .unwrap()
                .trim(),
            "0"
        );
        assert_app_stopped(&temp);
    }
}

/// After SIGTERM the group gets the grace period to finish, not only until
/// cargo (which exits at once) is gone: a child that takes a second to
/// clean up completes before SIGKILL.
#[cfg(target_os = "linux")]
#[test]
fn inspect_lets_the_build_finish_cleaning_up_before_killing_it() {
    let temp = Temp::new();
    plain_crate(&temp, "cleans", &[("src/main.rs", SERVER_MAIN)]);
    let cargo = fake_cargo(
        &temp,
        r#"#!/bin/sh
# fox inspect reads the packages first: list none, so it adds no `-p`.
[ "$1" = metadata ] && { echo '{"packages":[]}'; exit 0; }
sh -c 'trap "sleep 1; echo cleaned > \"$FAKE_CARGO_DIR/marker\"; exit 0" TERM
while :; do sleep 0.1; done' &
trap 'exit 143' TERM
while :; do sleep 0.1; done
"#,
    );
    let started = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("inspect")
        .arg(&temp.0)
        .args(["--build-timeout", "1", "--", "--example", "any"])
        .env("CARGO", &cargo)
        .env("FAKE_CARGO_DIR", &temp.0)
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("cargo build did not finish within 1 s"),
        "{stderr}"
    );
    assert!(stderr.contains("git credentials"), "{stderr}");
    assert_eq!(
        fs::read_to_string(temp.0.join("marker")).unwrap().trim(),
        "cleaned"
    );
    // Done when the group was empty, before the 3 s grace period ended.
    assert!(elapsed < std::time::Duration::from_secs(4), "{elapsed:?}");
}
