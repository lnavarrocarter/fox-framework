//! `fox check`: golden JSON on a broken fixture project, a clean project, and
//! exit codes. Regenerate the golden file with `FOX_BLESS=1`.

use fox_framework::diagnostics::{FORMAT_VERSION, Report, Severity};
use std::{
    path::Path,
    process::{Command, Output},
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/check");

fn fox(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(args)
        .output()
        .unwrap()
}

fn fixture(name: &str) -> String {
    format!("{FIXTURES}/{name}")
}

#[test]
fn broken_project_matches_the_golden_json_and_exits_1() {
    let output = fox(&["check", "--json", &fixture("broken")]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let golden = Path::new(FIXTURES).join("broken.json");
    if std::env::var_os("FOX_BLESS").is_some() {
        std::fs::write(&golden, &stdout).unwrap();
    }
    assert_eq!(
        stdout,
        std::fs::read_to_string(&golden).unwrap(),
        "run with FOX_BLESS=1 to update"
    );

    // The golden file is the versioned format, and every diagnostic is fixable.
    let report: Report = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report.format_version, FORMAT_VERSION);
    for diagnostic in &report.diagnostics {
        let info = fox_framework::diagnostics::lookup(&diagnostic.code).unwrap();
        assert_eq!(diagnostic.hint, info.hint);
        assert!(diagnostic.file.is_some());
    }
    let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    for code in [
        "FOX-K0002",
        "FOX-T0063",
        "FOX-T0066",
        "FOX-T0024",
        "FOX-P0001",
    ] {
        assert!(codes.contains(&code), "{code} missing from {codes:?}");
    }
    let typo = report
        .diagnostics
        .iter()
        .find(|d| d.code == "FOX-T0063")
        .unwrap();
    assert_eq!(typo.file.as_deref(), Some("site/page.fox"));
    let span = typo.span.unwrap();
    assert_eq!(
        (span.line, span.column, span.end_line, span.end_column),
        (5, 17, 5, 23)
    );
    // HTML rejections point at the offending line, not the whole document.
    let script = report
        .diagnostics
        .iter()
        .find(|d| d.code == "FOX-T0066")
        .unwrap();
    assert_eq!(script.span.map(|s| s.line), Some(5));
}

#[test]
fn human_output_names_code_file_line_and_hint() {
    let output = fox(&["check", &fixture("broken")]);
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("error[FOX-T0063]: Interpolation names an undeclared input: `$titel`"),
        "{text}"
    );
    assert!(text.contains("  --> site/page.fox:5:17\n"), "{text}");
    assert!(
        text.contains("  hint: Declare `Input::name: type ...;`"),
        "{text}"
    );
    assert!(text.contains("info[FOX-P0001]"), "{text}");
}

#[test]
fn clean_project_exits_0_with_an_empty_report() {
    let output = fox(&["check", "--json", &fixture("clean")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let report: Report = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.summary.errors, 0);
    let names: Vec<&str> = report.checks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["site-manifests", "templates"]);
    assert_eq!(report.checks[1].files, 2, "both templates were compiled");

    let output = fox(&["check", &fixture("clean")]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .starts_with("fox check: 0 errors")
    );
}

#[test]
fn notes_and_warnings_alone_exit_0() {
    let output = fox(&["check", "--json", &fixture("broken/views")]);
    assert_eq!(output.status.code(), Some(0));
    let report: Report = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].severity, Severity::Info);
}

#[test]
fn a_new_project_is_clean_and_its_agents_file_mentions_fox_check() {
    let directory = std::env::temp_dir().join(format!("fox-check-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let project = directory.join("hello-check");
    let created = fox(&["new", project.to_str().unwrap()]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let output = fox(&["check", "--json", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0));
    let report: Report = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.diagnostics.is_empty());
    let agents = std::fs::read_to_string(project.join("AGENTS.md")).unwrap();
    assert!(agents.contains("fox check --json"));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn usage_errors_exit_2() {
    for args in [
        &["check", "--bogus"][..],
        &["check", "a", "b"],
        &["check", "/nonexistent/fox-check-path"],
    ] {
        let output = fox(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Usage: fox check"));
    }
    let help = fox(&["check", "--help"]);
    assert_eq!(help.status.code(), Some(0));
}

/// A site that `fox site build` rejects for its total output size fails
/// `fox check` too: `FOX-K0016` and exit 1.
#[test]
fn a_site_over_its_output_limit_exits_1() {
    let root = std::env::temp_dir().join(format!("fox-check-output-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for entry in std::fs::read_dir(fixture("clean")).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, root.join(path.file_name().unwrap())).unwrap();
    }
    let manifest = root.join("fox.site.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    config["limits"] = serde_json::json!({"output_bytes": 100});
    std::fs::write(&manifest, serde_json::to_vec(&config).unwrap()).unwrap();
    let output = fox(&["check", "--json", root.to_str().unwrap()]);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report: Report = serde_json::from_slice(&output.stdout).unwrap();
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["FOX-K0016"]);
}

/// The search for a template's manifest goes past the current directory, up
/// to the repository root: `cd site/pages && fox check card.fox` uses
/// `site/fox.site.json`.
#[test]
fn a_template_is_checked_from_a_subdirectory() {
    let root = std::env::temp_dir().join(format!("fox-check-cwd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pages = root.join("site/pages");
    std::fs::create_dir_all(&pages).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for name in [
        "fox.site.json",
        "page.json",
        "site.css",
        "page.fox",
        "feature.fox",
    ] {
        std::fs::copy(
            Path::new(&fixture("clean")).join(name),
            root.join("site").join(name),
        )
        .unwrap();
    }
    std::fs::write(pages.join("card.fox"), "<main><p>$nope</p></main>").unwrap();
    let manifest = root.join("site/fox.site.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    config["templates"]["pages/card.fox"] = serde_json::json!("pages/card.fox");
    std::fs::write(&manifest, serde_json::to_vec(&config).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(["check", "--json", "card.fox"])
        .current_dir(&pages)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Report = serde_json::from_slice(&output.stdout).unwrap();
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            ("FOX-K0023", Some("../fox.site.json")),
            ("FOX-T0063", Some("card.fox")),
        ]
    );
}

/// `check_project_within` never reads a manifest above its root: the
/// template that `site/fox.site.json` references is then not checked
/// (`FOX-P0001`) instead of being checked through it, while
/// `check_project` still finds that manifest.
#[test]
fn check_project_within_stops_the_manifest_search_at_its_root() {
    let root = std::env::temp_dir().join(format!("fox-check-within-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pages = root.join("site/pages");
    std::fs::create_dir_all(&pages).unwrap();
    std::fs::write(root.join("site/fox.site.json"), "{ broken").unwrap();
    std::fs::write(pages.join("card.fox"), "<main><p>hi</p></main>").unwrap();
    let card = pages.join("card.fox");
    let within = fox_framework::diagnostics::check_project_within(&card, &pages).unwrap();
    let unbounded = fox_framework::diagnostics::check_project(&card).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let codes = |report: &Report| -> Vec<String> {
        report.diagnostics.iter().map(|d| d.code.clone()).collect()
    };
    assert_eq!(codes(&within), ["FOX-P0001"]);
    assert_eq!(codes(&unbounded), ["FOX-K0002"]);
}

/// Each directory above the checked path is compared with the boundary
/// after resolving its links: `r/a` links out of `r`, so `r/a/fox.site.json`
/// is not read although `r/a/c/page.fox` is lexically inside `r`.
#[cfg(unix)]
#[test]
fn check_project_within_does_not_follow_an_ancestor_link_out_of_its_root() {
    let temp = std::env::temp_dir().join(format!("fox-check-ancestor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    let root = temp.join("r");
    let outside = temp.join("outside/b");
    std::fs::create_dir_all(root.join("site")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("site/page.fox"), "<p>hi</p>\n").unwrap();
    std::fs::write(outside.join("fox.site.json"), "{ broken").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("a")).unwrap();
    std::os::unix::fs::symlink(root.join("site"), outside.join("c")).unwrap();
    let report =
        fox_framework::diagnostics::check_project_within(root.join("a/c/page.fox"), &root).unwrap();
    std::fs::remove_dir_all(&temp).unwrap();
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["FOX-P0001"]);
}
