//! `fox check` from a `fox` built without the `site` feature (the default
//! features): a site manifest cannot be checked, which is an error (exit 1)
//! whose hint gives the install command, never a pass.
//!
//! Run with the default features:
//! `cargo test -p fox-framework --locked --test check_without_site`.
#![cfg(not(feature = "site"))]

use serde_json::Value;
use std::{path::Path, process::Command};

#[test]
fn a_site_manifest_without_the_site_feature_fails_with_the_install_command() {
    let clean = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check/clean");
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(["check", "--json"])
        .arg(&clean)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let diagnostics = report["diagnostics"].as_array().unwrap();
    let missing = diagnostics
        .iter()
        .find(|d| d["code"] == "FOX-P0002")
        .expect("FOX-P0002");
    assert_eq!(missing["severity"], "error");
    assert_eq!(missing["file"], "fox.site.json");
    assert!(
        missing["hint"]
            .as_str()
            .unwrap()
            .contains("cargo install --path . --locked --features site"),
        "{missing}"
    );
    // The manifest's templates are unchecked, not unreferenced.
    assert!(diagnostics.iter().all(|d| d["code"] != "FOX-P0001"));

    let text = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("check")
        .arg(&clean)
        .output()
        .unwrap();
    assert_eq!(text.status.code(), Some(1));
    let stdout = String::from_utf8(text.stdout).unwrap();
    assert!(stdout.contains("error[FOX-P0002]"), "{stdout}");
    assert!(stdout.contains("--features site"), "{stdout}");

    // A template path whose enclosing manifest cannot be checked fails too.
    let page = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(["check", "--json"])
        .arg(clean.join("page.fox"))
        .output()
        .unwrap();
    assert_eq!(page.status.code(), Some(1), "{page:?}");
    let report: Value = serde_json::from_slice(&page.stdout).unwrap();
    let codes: Vec<_> = report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["FOX-P0002"]);
}

/// The default features have no `mcp` either: `fox mcp` says how to install
/// it, prints nothing on stdout (which would be read as protocol) and exits 2.
#[test]
fn fox_mcp_without_the_mcp_feature_says_how_to_install_it() {
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(["mcp", "--root", "."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--features mcp"), "{stderr}");
}
