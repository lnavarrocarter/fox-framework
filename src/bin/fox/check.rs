//! `fox check [--json] [path]`: report project problems with stable codes.
//!
//! Exit codes: 0 when there are no errors, 1 when there are errors, 2 on a
//! usage error (unknown option, extra argument, unreadable path).

use std::{ffi::OsString, path::PathBuf, process::ExitCode};

pub const USAGE: &str = "Usage: fox check [--json] [path]

Checks the project at path (default: the current directory) and prints every
problem with a stable code (FOX-T0001...), its file and line, and a fix hint.

Checks today: each fox.site.json (manifest schema, records, page templates,
page data and bindings, an in-memory render, routes and assets). .fox files no
fox.site.json references are listed as not checked, because their types are
registered in Rust. Given a .fox path, it is checked through the nearest
fox.site.json at or above it that references it, searching up to the
repository root (.git) or the filesystem root.

  --json   Print one JSON report (format_version 1) instead of text.

Exit status: 0 no errors, 1 errors found, 2 usage error.
";

pub fn main(args: impl Iterator<Item = OsString>) -> ExitCode {
    let mut json = false;
    let mut path: Option<PathBuf> = None;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if arg == "--help" || arg == "-h" {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        } else if arg.to_string_lossy().starts_with('-') {
            return usage(&format!("unknown option {arg:?}"));
        } else if path.is_some() {
            return usage("fox check takes at most one path");
        } else {
            path = Some(arg.into());
        }
    }
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let report = match fox_framework::diagnostics::check_project(&path) {
        Ok(report) => report,
        Err(error) => return usage(&format!("cannot check {}: {error}", path.display())),
    };
    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("fox: {error}");
                return ExitCode::from(2);
            }
        }
    } else {
        print!("{}", report.to_human());
    }
    if report.has_errors() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("fox check: {message}\n\n{USAGE}");
    ExitCode::from(2)
}
