#![cfg(feature = "site")]

use fox_framework::site::{build, render, scaffold};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Project {
    root: PathBuf,
}
impl Project {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "fox-site-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        scaffold(&root).unwrap();
        Self { root }
    }
    fn manifest(&self) -> PathBuf {
        self.root.join("fox.site.json")
    }
    fn config(&self) -> Value {
        serde_json::from_slice(&fs::read(self.manifest()).unwrap()).unwrap()
    }
    fn save(&self, value: &Value) {
        fs::write(self.manifest(), serde_json::to_vec(value).unwrap()).unwrap();
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn scaffold_build_is_real_fox_repeatable_and_refuses_modified_output() {
    let project = Project::new();
    assert!(scaffold(&project.root).is_err());
    let initial = build(project.manifest()).unwrap();
    assert_eq!(initial.files().len(), 2);
    let html = fs::read_to_string(project.root.join("dist/index.html")).unwrap();
    assert!(html.contains("<p>Typed content</p>"));
    assert_eq!(html.matches("<html").count(), 1);
    assert_eq!(
        build(project.manifest()).unwrap().files()[1].bytes,
        initial.files()[1].bytes
    );
    assert!(!project.root.join("dist/page.fox").exists());
    assert!(!project.root.join("dist/page.json").exists());
    assert!(!project.root.join("dist/fox.site.json").exists());
    fs::write(project.root.join("dist/user.txt"), "keep").unwrap();
    assert!(build(project.manifest()).is_err());
    assert_eq!(
        fs::read_to_string(project.root.join("dist/user.txt")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(project.root.join("dist/index.html")).unwrap(),
        html
    );
}

#[test]
fn preview_accepts_every_built_route_and_extensionless_pages_write_index_html() {
    use fox_framework::{FoxFactory, ServerConfig};
    let project = Project::new();
    fs::write(project.root.join("app.js.map"), "{}").unwrap();
    fs::write(project.root.join("install.sh"), "echo fox").unwrap();
    let mut config = project.config();
    let page = config["pages"][0].clone();
    for route in ["/settings/", "/docs/configuration/", "/about"] {
        let mut extra = page.clone();
        extra["route"] = json!(route);
        config["pages"].as_array_mut().unwrap().push(extra);
    }
    for (route, source) in [
        ("/js/app.js.map", "app.js.map"),
        ("/install.sh", "install.sh"),
    ] {
        config["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"route": route, "source": source}));
    }
    project.save(&config);

    build(project.manifest()).unwrap();
    let dist = project.root.join("dist");
    for file in [
        "settings/index.html",
        "docs/configuration/index.html",
        "about/index.html",
        "js/app.js.map",
        "install.sh",
    ] {
        assert!(dist.join(file).is_file(), "{file}");
    }
    assert!(dist.join("about").is_dir());

    // `fox site preview` serves the same publication the build accepted.
    let publication = render(project.manifest()).unwrap();
    let assets = publication.assets().unwrap();
    assets
        .mount(FoxFactory::create(ServerConfig::default()).unwrap())
        .unwrap();
}

#[test]
fn failing_render_and_route_collisions_never_replace_previous_output() {
    let project = Project::new();
    build(project.manifest()).unwrap();
    let old = fs::read(project.root.join("dist/index.html")).unwrap();
    fs::write(
        project.root.join("page.json"),
        r#"{"title":23,"features":[]}"#,
    )
    .unwrap();
    assert!(build(project.manifest()).is_err());
    assert_eq!(fs::read(project.root.join("dist/index.html")).unwrap(), old);
    let mut config = project.config();
    config["pages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"route":"/index.html","template":"page.fox","data":"page.json"}));
    project.save(&config);
    assert!(
        render(project.manifest())
            .unwrap_err()
            .to_string()
            .contains("collision")
    );
    assert_eq!(fs::read(project.root.join("dist/index.html")).unwrap(), old);
}

#[test]
fn source_assets_traversal_unknown_configuration_and_host_budgets_fail() {
    let project = Project::new();
    let original = project.config();
    for (field, value) in [
        ("unexpected", json!(true)),
        (
            "assets",
            json!([{"route":"/source.txt","source":"page.fox"}]),
        ),
        ("assets", json!([{"route":"/.env","source":"site.css"}])),
        (
            "assets",
            json!([{"route":"/%2e%2e/leak","source":"site.css"}]),
        ),
        ("assets", json!([{"route":"/leak","source":"../leak"}])),
        ("limits", json!({"output_bytes":1})),
        ("limits", json!({"files":1})),
        ("limits", json!({"input_bytes":1})),
        ("limits", json!({"files":usize::MAX})),
        ("output", json!(".hidden")),
        ("assets", json!([{"route":"/bad path","source":"site.css"}])),
    ] {
        let mut config = original.clone();
        config[field] = value;
        project.save(&config);
        assert!(render(project.manifest()).is_err(), "{config}");
        assert!(!project.root.join("dist").exists());
    }
}

#[test]
fn interrupted_directory_swaps_recover_and_foreign_recovery_data_is_untouched() {
    for phase in ["prepared", "backed-up", "published", "initial"] {
        let project = Project::new();
        build(project.manifest()).unwrap();
        let output = project.root.join("dist");
        let staging = project.root.join(".fox-staging-test");
        fs::create_dir(&staging).unwrap();
        for name in ["index.html", "site.css", ".fox-output.json"] {
            fs::copy(output.join(name), staging.join(name)).unwrap();
        }
        if phase != "prepared" {
            fs::rename(&output, project.root.join(".fox-backup-test")).unwrap();
        }
        if phase == "published" {
            fs::rename(&staging, &output).unwrap();
        } else if phase == "initial" {
            fs::remove_dir_all(project.root.join(".fox-backup-test")).unwrap();
        }
        let journal = project.root.join(".fox-site-transaction.json");
        fs::write(
            &journal,
            serde_json::to_vec(&json!({
                "output":"dist","staging":".fox-staging-test","backup":".fox-backup-test"
            }))
            .unwrap(),
        )
        .unwrap();
        build(project.manifest()).unwrap();
        assert!(output.join("index.html").is_file(), "{phase}");
        assert!(!journal.exists(), "{phase}");
        assert!(!staging.exists(), "{phase}");
        assert!(!project.root.join(".fox-backup-test").exists(), "{phase}");
    }
    let project = Project::new();
    build(project.manifest()).unwrap();
    fs::create_dir(project.root.join(".fox-staging-test")).unwrap();
    fs::write(project.root.join(".fox-staging-test/user.txt"), "keep").unwrap();
    fs::write(
        project.root.join(".fox-site-transaction.json"),
        br#"{"output":"dist","staging":".fox-staging-test","backup":".fox-backup-test"}"#,
    )
    .unwrap();
    assert!(build(project.manifest()).is_err());
    assert_eq!(
        fs::read_to_string(project.root.join(".fox-staging-test/user.txt")).unwrap(),
        "keep"
    );
    assert!(project.root.join("dist/index.html").is_file());
}

#[test]
fn held_host_lock_rejects_another_build_and_releases_without_stale_lock_failure() {
    let project = Project::new();
    build(project.manifest()).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(project.root.join(".fox-build.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(
        build(project.manifest())
            .unwrap_err()
            .to_string()
            .contains("locked")
    );
    drop(lock);
    build(project.manifest()).unwrap();
}

#[test]
fn cli_build_and_preview_serve_only_declared_files_and_enforce_loopback() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        process::{Child, Command, Stdio},
        sync::mpsc,
        time::Duration,
    };
    struct Preview(Child);
    impl Drop for Preview {
        fn drop(&mut self) {
            if self.0.try_wait().unwrap().is_none() {
                self.0.kill().unwrap();
            }
            self.0.wait().unwrap();
        }
    }
    let project = Project::new();
    let cli = env!("CARGO_BIN_EXE_fox");
    let generated = project.root.join("cli-generated");
    let manifest = generated.join("fox.site.json");
    assert!(
        Command::new(cli)
            .args(["site", "new"])
            .arg(&generated)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !Command::new(cli)
            .args(["site", "new"])
            .arg(&generated)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        Command::new(cli)
            .args(["site", "build"])
            .arg(&manifest)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !Command::new(cli)
            .args(["site", "preview"])
            .arg(&manifest)
            .args(["--addr", "0.0.0.0:0"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut preview = Preview(
        Command::new(cli)
            .args(["site", "preview"])
            .arg(&manifest)
            .args(["--addr", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = preview.0.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });
    let ready = receiver
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let address = ready.trim().strip_prefix("Fox preview: http://").unwrap();
    for (method, path, status) in [
        ("GET", "/", "200"),
        ("HEAD", "/", "200"),
        ("GET", "/site.css", "200"),
        ("GET", "/fox.site.json", "404"),
        ("GET", "/page.json", "404"),
        ("GET", "/page.fox", "404"),
        ("GET", "/.fox-output.json", "404"),
    ] {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
        if method == "HEAD" {
            assert!(response.ends_with("\r\n\r\n"));
        } else if path == "/" {
            assert!(response.contains("<p>Typed content</p>"));
        }
    }
}

#[cfg(unix)]
#[test]
fn symlinks_in_sources_or_owned_output_are_rejected_without_touching_target() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    build(project.manifest()).unwrap();
    fs::rename(
        project.root.join("page.json"),
        project.root.join("real.json"),
    )
    .unwrap();
    symlink("real.json", project.root.join("page.json")).unwrap();
    assert!(build(project.manifest()).is_err());
    assert!(project.root.join("dist/index.html").is_file());
    fs::remove_file(project.root.join("page.json")).unwrap();
    fs::rename(
        project.root.join("real.json"),
        project.root.join("page.json"),
    )
    .unwrap();
    fs::write(project.root.join("target.txt"), "private").unwrap();
    symlink("../target.txt", project.root.join("dist/leak.txt")).unwrap();
    assert!(build(project.manifest()).is_err());
    assert_eq!(
        fs::read_to_string(project.root.join("target.txt")).unwrap(),
        "private"
    );
}

#[test]
fn markdown_code_is_typed_text_not_template_syntax_or_raw_html_values() {
    let project = Project::new();
    fs::write(project.root.join("guide.md"), "# Samples\n\n## API method {#method.compile}\n\n`{{old}}` and `$name`\n\n```fox\n<fox:each items=\"data.x\">$x</fox:each>\n```\n").unwrap();
    fs::write(project.root.join("entry.fox"), "Use::content = \"content.fox\";\n<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body><fox:component name=\"content\" props='{}'></fox:component></body></html>").unwrap();
    let mut config = project.config();
    config["templates"] = json!({"entry.fox":"entry.fox"});
    config["pages"][0]["template"] = json!("entry.fox");
    config["pages"][0]["modules"] = json!({"content.fox":{"markdown":"guide.md"}});
    project.save(&config);
    let publication = render(project.manifest()).unwrap();
    let html = String::from_utf8(
        publication
            .files()
            .iter()
            .find(|f| f.route == "/")
            .unwrap()
            .bytes
            .clone(),
    )
    .unwrap();
    assert!(html.contains("id=\"samples\""));
    assert!(html.contains("id=\"method.compile\""));
    assert!(html.contains("<code>{{old}}</code>"));
    assert!(html.contains("<code>$name</code>"));
    assert!(html.contains("&lt;fox:each"));
    assert_eq!(html.matches("<html").count(), 1);
}
