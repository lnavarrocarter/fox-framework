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
    let main = fs::read_to_string(Path::new(project).join("src/main.rs")).unwrap();
    assert!(main.contains("FoxFactory"));
    assert!(main.contains("fox_framework::inspect::maybe_describe(&app)"));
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

#[test]
fn inspect_explains_how_to_opt_in_without_starting_the_app() {
    let temp = Temp::new();
    fs::write(
        temp.0.join("Cargo.toml"),
        "[package]\nname = \"plain\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::create_dir(temp.0.join("src")).unwrap();
    fs::write(temp.0.join("src/main.rs"), "fn main() {}\n").unwrap();
    let output = cli(&["inspect", temp.0.to_str().unwrap(), "--json"]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("fox_framework::inspect::maybe_describe(&app)"),
        "{stderr}"
    );
    // Nothing was built: the pre-check fails before cargo runs.
    assert!(!temp.0.join("target").exists());
    let missing = cli(&["inspect", temp.0.join("nowhere").to_str().unwrap()]);
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("has no Cargo.toml")
    );
    assert!(!cli(&["inspect", "--yaml"]).status.success());
}
