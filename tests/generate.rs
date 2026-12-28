//! `fox gen` against projects made by `fox new`: the generated code passes
//! `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test`, and is
//! listed by `fox inspect`; a dry run writes nothing; existing files are
//! never overwritten without `--force`; refusals carry `FOX-G` codes; the
//! JSON plan matches docs/contracts/gen-plan-v1.schema.json.

use serde_json::Value;
use std::{
    collections::BTreeMap,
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
            "fox-gen-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FRAMEWORK: &str = env!("CARGO_MANIFEST_DIR");
const LONG_PATH: &str =
    "/a-long-path-for-a-route/that-rustfmt-breaks/over-two-lines/in-the-generated-fil";

/// A project made by `fox new` in `temp`, with the workspace lock so it
/// builds offline.
fn new_project(temp: &Temp, name: &str) -> PathBuf {
    let project = temp.0.join(name);
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("new")
        .arg(&project)
        .args(["--framework-path", FRAMEWORK])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::copy(
        Path::new(FRAMEWORK).join("Cargo.lock"),
        project.join("Cargo.lock"),
    )
    .unwrap();
    project
}

/// `fox gen <args>` in `project`.
fn fox_gen(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("gen")
        .args(args)
        .current_dir(project)
        .output()
        .unwrap()
}

/// `fox gen <args> --json` in `project`: the exit code and the plan, which
/// must match the published schema.
fn gen_plan(project: &Path, args: &[&str]) -> (i32, Value) {
    let mut all = args.to_vec();
    all.push("--json");
    let output = fox_gen(project, &all);
    let plan: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    let schema: Value =
        serde_json::from_str(include_str!("../docs/contracts/gen-plan-v1.schema.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(&plan)
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}\n{plan:#}");
    (output.status.code().unwrap(), plan)
}

fn codes(plan: &Value) -> Vec<&str> {
    plan["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().unwrap())
        .collect()
}

/// Every file under `root` but `target/`, with its bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, directory: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                let target = target.to_string_lossy().into_owned().into_bytes();
                out.insert(path.strip_prefix(root).unwrap().to_path_buf(), target);
            } else if kind.is_dir() {
                out.insert(path.strip_prefix(root).unwrap().to_path_buf(), Vec::new());
                walk(root, &path, out);
            } else {
                let bytes = fs::read(&path).unwrap();
                out.insert(path.strip_prefix(root).unwrap().to_path_buf(), bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn cargo(project: &Path, args: &[&str]) {
    let (command, rest) = args.split_first().unwrap();
    let output = Command::new(env!("CARGO"))
        .arg(command)
        .arg("--manifest-path")
        .arg(project.join("Cargo.toml"))
        .args(rest)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cargo {args:?}:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn generated_routes_plugins_and_adapters_pass_fmt_clippy_tests_and_inspect() {
    let temp = Temp::new();
    let project = new_project(&temp, "gen-app");
    let target = Path::new(FRAMEWORK).join("target/scaffold-check");
    let target = target.to_str().unwrap();
    for args in [
        &["route", "list_users"][..],
        &[
            "route",
            "user_posts",
            "--method",
            "POST",
            "--path",
            "/users/:id/posts/:post_id",
        ],
        &[
            "route",
            "remove_user",
            "--method",
            "DELETE",
            "--path",
            "/users/:id",
        ],
        &["route", "root_put", "--method", "PUT", "--path", "/"],
        // Parameter names that are also keys of the generated JSON.
        &[
            "route",
            "collide",
            "--method",
            "POST",
            "--path",
            "/collide/:route/:received/:params",
        ],
        // rustfmt sorts `mod` lines in byte order (`v10` before `v2`),
        // which cargo fmt --check below confirms.
        &["route", "v2"],
        &["route", "v10"],
        // An 80-byte path, whose PATH constant rustfmt breaks over two lines.
        &["route", "long_path", "--path", LONG_PATH],
        &["plugin", "audit_log"],
        &[
            "plugin",
            "metrics",
            "--path",
            "/metrics",
            "--depends-on",
            "audit_log",
        ],
        &["adapter", "billing"],
        &["adapter", "search", "--timeout-ms", "500"],
    ] {
        let mut write = args.to_vec();
        write.push("--write");
        let (code, plan) = gen_plan(&project, &write);
        assert_eq!(code, 0, "{args:?}: {plan:#}");
        assert_eq!(plan["written"], true);
        assert_eq!(plan["mode"], "write");
        assert!(plan["diagnostics"].as_array().unwrap().is_empty());
        // What the plan says is what is on disk.
        for file in plan["files"].as_array().unwrap() {
            let path = project.join(file["path"].as_str().unwrap());
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                file["content"].as_str().unwrap(),
                "{}",
                path.display()
            );
        }
        // Writing it again changes nothing: the module exists.
        let (again, refused) = gen_plan(&project, &write);
        assert_eq!(again, 1);
        assert_eq!(codes(&refused), ["FOX-G0003"]);
    }
    let library = fs::read_to_string(project.join("src/lib.rs")).unwrap();
    for line in [
        "pub mod adapters;\npub mod plugins;\npub mod routes;\n// fox:gen:modules",
        "    let app = routes::list_users::register(app)?;\n",
        "    let app = plugins::audit_log::register(app)?;\n    let app = plugins::metrics::register(app)?;\n",
        "    let app = adapters::billing::register(app)?;\n    let app = app.health_endpoints(fox_framework::health::HealthConfig::default())?;\n    let app = adapters::search::register(app)?;\n    // fox:gen:register",
    ] {
        assert!(library.contains(line), "{line}\n{library}");
    }
    // The first adapter mounted the health endpoints; the second did not
    // mount them again.
    assert_eq!(library.matches("health_endpoints(").count(), 1);
    // GET /readyz answers 503 while the generated `ping` fails closed.
    fs::create_dir_all(project.join("tests")).unwrap();
    fs::write(
        project.join("tests/readiness.rs"),
        include_str!("fixtures/generate/readiness.rs"),
    )
    .unwrap();
    assert_eq!(LONG_PATH.len(), 80);
    let long = fs::read_to_string(project.join("src/routes/long_path.rs")).unwrap();
    assert!(
        long.contains(&format!("pub const PATH: &str =\n    \"{LONG_PATH}\";")),
        "{long}"
    );
    let (code, refused) = gen_plan(&project, &["route", "same_long_path", "--path", LONG_PATH]);
    assert_eq!(code, 1);
    assert_eq!(codes(&refused), ["FOX-G0006"]);
    let routes = fs::read_to_string(project.join("src/routes.rs")).unwrap();
    assert!(
        routes.contains("pub mod v10;\npub mod v2;\n// fox:gen:modules"),
        "{routes}"
    );
    let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    assert!(
        manifest.contains("features = [\"plugins\", \"health\"] }"),
        "{manifest}"
    );
    // --force regenerates a module without duplicating its registration.
    let (code, forced) = gen_plan(&project, &["route", "list_users", "--force", "--write"]);
    assert_eq!(code, 0, "{forced:#}");
    assert!(forced["files"].as_array().unwrap().is_empty(), "{forced:#}");
    fs::write(project.join("src/routes/list_users.rs"), "// edited\n").unwrap();
    let (code, forced) = gen_plan(&project, &["route", "list_users", "--force"]);
    assert_eq!(code, 0);
    assert_eq!(forced["files"][0]["action"], "overwrite");
    assert_eq!(
        forced["command"],
        "fox gen route list_users --method GET --path /list-users --force"
    );
    let (code, _) = gen_plan(&project, &["route", "list_users", "--force", "--write"]);
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(project.join("src/lib.rs")).unwrap(),
        library
    );

    cargo(&project, &["fmt", "--check"]);
    cargo(
        &project,
        &[
            "clippy",
            "--offline",
            "--all-targets",
            "--target-dir",
            target,
            "--",
            "-D",
            "warnings",
        ],
    );
    cargo(&project, &["test", "--offline", "--target-dir", target]);

    // fox inspect lists what was generated.
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("inspect")
        .arg(&project)
        .args([
            "--json",
            "--timeout",
            "120",
            "--",
            "--offline",
            "--target-dir",
            target,
        ])
        .env("CARGO", env!("CARGO"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let description: Value = serde_json::from_slice(&output.stdout).unwrap();
    let routes: Vec<String> = description["routes"]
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
    for route in [
        "GET /list-users",
        "POST /users/:id/posts/:post_id",
        "DELETE /users/:id",
        "PUT /",
        "POST /collide/:route/:received/:params",
        "GET /v2",
        "GET /v10",
        "GET /a-long-path-for-a-route/that-rustfmt-breaks/over-two-lines/in-the-generated-fil",
        "GET /audit-log",
        "GET /metrics",
        "GET /healthz",
        "GET /readyz",
    ] {
        assert!(routes.contains(&route.to_owned()), "{route}: {routes:?}");
    }
    let plugins = &description["plugins"]["plugins"];
    assert_eq!(plugins[0]["name"], "audit-log");
    assert_eq!(plugins[1]["name"], "metrics");
    assert_eq!(plugins[1]["depends_on"], serde_json::json!(["audit-log"]));
    let checks: Vec<_> = description["health"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| {
            (
                check["name"].as_str().unwrap(),
                check["timeout_ms"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(checks, [("billing", 2000), ("search", 500)]);
}

#[test]
fn a_dry_run_prints_the_diff_and_writes_nothing() {
    let temp = Temp::new();
    let project = new_project(&temp, "dry-app");
    let before = snapshot(&project);
    let output = fox_gen(&project, &["plugin", "audit_log"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "--- a/Cargo.toml\n+++ b/Cargo.toml\n",
        "+fox-framework = { version = ",
        "--- /dev/null\n+++ b/src/plugins/audit_log.rs\n@@ -0,0 +1,",
        "+impl Plugin for AuditLogPlugin {\n",
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n",
        "+pub mod plugins;\n // fox:gen:modules",
        "+    let app = plugins::audit_log::register(app)?;\n",
        "dry run, nothing written. Would modify Cargo.toml, modify src/lib.rs, create src/plugins.rs, create src/plugins/audit_log.rs.",
        "Apply with: fox gen plugin audit_log --path /audit-log --write\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    // From elsewhere, the command names the project, quoted for a shell,
    // and running it as printed writes into that project.
    fs::create_dir(temp.0.join("other dir")).unwrap();
    let output = fox_gen(
        &temp.0,
        &["route", "users", "--project", "other dir/../dry-app"],
    );
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let apply =
        "fox gen route users --method GET --path /users --project 'other dir/../dry-app' --write";
    assert!(text.contains(&format!("Apply with: {apply}\n")), "{text}");
    assert_eq!(snapshot(&project), before);
    let fox = Path::new(env!("CARGO_BIN_EXE_fox")).parent().unwrap();
    let path = std::env::join_paths(std::iter::once(fox.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let applied = Command::new("sh")
        .args(["-c", apply])
        .current_dir(&temp.0)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(applied.status.success(), "{applied:?}");
    assert!(project.join("src/routes/users.rs").is_file());
    assert!(!temp.0.join("src").exists());
    let project = new_project(&temp, "dry-app-2");
    let before = snapshot(&project);
    let (code, plan) = gen_plan(&project, &["plugin", "audit_log"]);
    assert_eq!(code, 0);
    assert_eq!(plan["mode"], "dry_run");
    assert_eq!(plan["written"], false);
    assert_eq!(plan["features"], serde_json::json!(["plugins"]));
    assert_eq!(plan["registers"]["plugin"], "audit-log");
    let paths: Vec<_> = plan["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            "src/lib.rs",
            "src/plugins.rs",
            "src/plugins/audit_log.rs"
        ]
    );
    // The plan is deterministic.
    assert_eq!(plan, gen_plan(&project, &["plugin", "audit_log"]).1);
    assert_eq!(snapshot(&project), before);
}

/// A --write that fails is reported as a refused plan in write mode: only
/// the diagnostic, no command, registrations, files or next steps.
#[cfg(unix)]
#[test]
fn a_failed_write_is_a_refused_plan_in_json() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new();
    let project = new_project(&temp, "locked-app");
    let locked = project.join("src/routes");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(locked.join("probe"), "").is_ok() {
        // Running as root: permissions do not stop the write.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let before = snapshot(&project);
    let (code, plan) = gen_plan(&project, &["route", "users", "--write"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code, 1, "{plan:#}");
    assert_eq!(codes(&plan), ["FOX-G0014"]);
    assert_eq!(plan["mode"], "write");
    assert_eq!(plan["written"], false);
    for field in ["command", "registers"] {
        assert!(plan[field].is_null(), "{field}: {plan:#}");
    }
    for field in ["features", "files", "next_steps"] {
        assert_eq!(plan[field], serde_json::json!([]), "{field}: {plan:#}");
    }
    assert_eq!(snapshot(&project), before);
}

#[test]
fn an_existing_file_is_refused_without_force_and_nothing_is_written() {
    let temp = Temp::new();
    let project = new_project(&temp, "taken-app");
    fs::create_dir(project.join("src/routes")).unwrap();
    fs::write(project.join("src/routes/users.rs"), "// mine\n").unwrap();
    let before = snapshot(&project);
    let (code, plan) = gen_plan(&project, &["route", "users", "--write"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0003"]);
    assert_eq!(plan["diagnostics"][0]["file"], "src/routes/users.rs");
    assert_eq!(plan["written"], false);
    assert!(plan["files"].as_array().unwrap().is_empty());
    assert_eq!(snapshot(&project), before);
    let text = fox_gen(&project, &["route", "users", "--write"]);
    assert_eq!(text.status.code(), Some(1));
    let stderr = String::from_utf8(text.stderr).unwrap();
    assert!(stderr.contains("error[FOX-G0003]"), "{stderr}");
    assert!(stderr.contains("--force"), "{stderr}");
    assert_eq!(snapshot(&project), before);
}

#[test]
fn refusals_have_generator_codes_and_write_nothing() {
    let temp = Temp::new();
    let project = new_project(&temp, "refused-app");
    let before = snapshot(&project);
    for (args, expected) in [
        (&["route", "Users", "--write"][..], &["FOX-G0001"][..]),
        (&["route", "type", "--write"], &["FOX-G0002"]),
        (
            &[
                "route", "bad-name", "--method", "get", "--path", "users", "--write",
            ],
            &["FOX-G0001", "FOX-G0004", "FOX-G0005"],
        ),
        (
            &["route", "hello", "--path", "/hello/:who", "--write"],
            &["FOX-G0006"],
        ),
        (
            &["plugin", "events", "--depends-on", "audit_log", "--write"],
            &["FOX-G0007"],
        ),
        (
            &["plugin", "cache", "--path", "/cache/:key"],
            &["FOX-G0005"],
        ),
        (&["adapter", "billing", "--timeout-ms", "0"], &["FOX-G0012"]),
        (
            &["adapter", "billing", "--timeout-ms", "5001"],
            &["FOX-G0012"],
        ),
    ] {
        let (code, plan) = gen_plan(&project, args);
        assert_eq!(code, 1, "{args:?}: {plan:#}");
        assert_eq!(codes(&plan), expected, "{args:?}");
        for diagnostic in plan["diagnostics"].as_array().unwrap() {
            assert!(!diagnostic["hint"].as_str().unwrap().is_empty());
        }
    }
    assert_eq!(snapshot(&project), before);
    // The health endpoints' total timeout caps an adapter's timeout.
    let (_, plan) = gen_plan(&project, &["adapter", "billing", "--timeout-ms", "5001"]);
    let message = plan["diagnostics"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("between 1 and 5000") && message.contains("total_timeout of 5 s"),
        "{message}"
    );
    let (code, plan) = gen_plan(&project, &["adapter", "billing", "--timeout-ms", "5000"]);
    assert_eq!(code, 0, "{plan:#}");

    // A project from before the markers, or edited: the exact line to add.
    let library = project.join("src/lib.rs");
    let text = fs::read_to_string(&library).unwrap();
    fs::write(&library, text.replace("    // fox:gen:register", "")).unwrap();
    let (code, plan) = gen_plan(&project, &["route", "users"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0009"]);
    let message = plan["diagnostics"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("add the line `// fox:gen:register` inside `pub fn app`"),
        "{message}"
    );

    // A one-line dependency fox gen cannot edit.
    fs::write(&library, &text).unwrap();
    let manifest = project.join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        cargo_toml.replace(
            "fox-framework = {",
            "# pinned\n[dependencies.fox-framework]\n#",
        ),
    )
    .unwrap();
    let (code, plan) = gen_plan(&project, &["adapter", "billing"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0010"]);
    assert!(
        plan["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("features = [\"health\"]")
    );
    fs::write(&manifest, &cargo_toml).unwrap();

    // Not a project.
    let empty = temp.0.join("empty");
    fs::create_dir(&empty).unwrap();
    let (code, plan) = gen_plan(&empty, &["route", "users"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0008"]);
    let (code, plan) = gen_plan(&project, &["route", "users", "--project", "nowhere"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0008"]);

    // Usage errors exit 2 without a plan.
    for args in [
        &["route"][..],
        &["widget", "x"],
        &["route", "users", "--dry-run"],
        &["adapter", "billing", "--path", "/x"],
    ] {
        let output = fox_gen(&project, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    let help = fox_gen(&project, &["--help"]);
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("fox gen route <name>")
    );
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_out_of_the_project_is_refused() {
    let temp = Temp::new();
    let project = new_project(&temp, "linked-app");
    let outside = temp.0.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.join("src/routes")).unwrap();
    let before = snapshot(&project);
    let (code, plan) = gen_plan(&project, &["route", "users", "--write"]);
    assert_eq!(code, 1);
    assert_eq!(codes(&plan), ["FOX-G0011"]);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(snapshot(&project), before);
}
