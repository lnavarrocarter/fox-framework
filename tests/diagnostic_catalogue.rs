//! Repository checks of the diagnostic catalogue: the append-only code lock,
//! the generated tables in the guides, and source scans proving every code
//! is emitted. They read files outside the packaged crate, so they live here
//! rather than in the library's unit tests.

use fox_framework::diagnostics::{CodeInfo, Source, Status, catalogue, catalogue_markdown, lookup};
use std::{collections::BTreeSet, fs, path::Path};

const LOCK: &str = "docs/contracts/diagnostic-codes.tsv";
const START: &str = "<!-- fox:diagnostic-catalogue:start -->\n";
const END: &str = "<!-- fox:diagnostic-catalogue:end -->";

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn bless() -> bool {
    std::env::var_os("FOX_BLESS").is_some()
}

/// Non-test source of one file.
fn source(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    match text.find("#[cfg(test)]\nmod tests") {
        Some(index) => text[..index].to_owned(),
        None => text,
    }
}

/// String literals passed as the first argument after each `prefix`.
fn literals(text: &str, prefix: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (index, _) in text.match_indices(prefix) {
        let rest = text[index + prefix.len()..].trim_start();
        if let Some(rest) = rest.strip_prefix('"') {
            let end = rest.find('"').expect("closed literal");
            found.insert(rest[..end].to_owned());
        }
    }
    found
}

fn rust_files(directory: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn active(source: Source) -> BTreeSet<&'static str> {
    catalogue()
        .iter()
        .filter(|i| i.source == source && i.status == Status::Active)
        .map(|i| i.kind)
        .collect()
}

#[test]
fn codes_are_never_reused() {
    // The lock is append-only: an existing line may never change. A new
    // code is added with FOX_BLESS=1; a removed one must stay, Reserved.
    let path = root().join(LOCK);
    let lock = fs::read_to_string(&path).unwrap_or_default();
    let line = |info: &CodeInfo| format!("{}\t{:?}\t{}", info.code, info.source, info.kind);
    let mut seen = BTreeSet::new();
    for entry in lock.lines().skip(1) {
        let code = entry.split('\t').next().unwrap();
        let info =
            lookup(code).unwrap_or_else(|| panic!("{code} was deleted; mark it Reserved instead"));
        assert_eq!(
            line(info),
            entry,
            "{code} changed meaning; add a new code instead"
        );
        seen.insert(code);
    }
    let missing: Vec<String> = catalogue()
        .iter()
        .filter(|i| !seen.contains(i.code))
        .map(line)
        .collect();
    if missing.is_empty() {
        return;
    }
    assert!(
        bless(),
        "new codes are not in {LOCK}; run with FOX_BLESS=1:\n{}",
        missing.join("\n")
    );
    let mut text = if lock.is_empty() {
        "code\tsource\tkind\n".to_owned()
    } else {
        lock
    };
    for entry in missing {
        text.push_str(&entry);
        text.push('\n');
    }
    fs::write(path, text).unwrap();
}

#[test]
fn guides_embed_the_generated_catalogue() {
    let generated = catalogue_markdown();
    for language in ["en", "es"] {
        let path = root().join(format!("docs/{language}/diagnostics.md"));
        let text = fs::read_to_string(&path).unwrap();
        let start = text.find(START).expect("start marker") + START.len();
        let end = text.find(END).expect("end marker");
        let embedded = text[start..end].trim_end();
        if embedded != generated {
            assert!(
                bless(),
                "{} is out of date; run with FOX_BLESS=1",
                path.display()
            );
            fs::write(
                &path,
                format!("{}{generated}\n{}", &text[..start], &text[end..]),
            )
            .unwrap();
        }
    }
}

#[test]
fn every_template_kind_has_a_code_and_every_code_is_emitted() {
    let mut emitted = BTreeSet::new();
    for entry in fs::read_dir(root().join("src/template")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == "conformance.rs") {
            continue;
        }
        let text = source(&path);
        for prefix in ["Diagnostic::new(", ".error(", "failure(", ".reject("] {
            emitted.extend(literals(&text, prefix));
        }
        emitted.extend(
            literals(&text, "Diagnostic::limit(")
                .into_iter()
                .map(|r| format!("resource_limit.{r}")),
        );
    }
    let mut catalogued: BTreeSet<String> = active(Source::Template)
        .into_iter()
        .map(Into::into)
        .collect();
    catalogued.remove("unclassified");
    assert_eq!(
        emitted, catalogued,
        "map new kinds; mark kinds no longer emitted Reserved"
    );
}

#[test]
fn every_config_message_has_a_code_and_every_code_is_emitted() {
    let mut files = Vec::new();
    rust_files(&root().join("src"), &mut files);
    let mut emitted = BTreeSet::new();
    for path in files {
        emitted.extend(literals(&source(&path), "ConfigError("));
    }
    let mut catalogued: BTreeSet<String> =
        active(Source::Config).into_iter().map(Into::into).collect();
    catalogued.remove("unclassified");
    assert_eq!(
        emitted, catalogued,
        "map new messages; mark removed ones Reserved"
    );
}

#[test]
fn contract_project_and_generator_codes_are_emitted() {
    let site = source(&root().join("src/site.rs"));
    let project = source(&root().join("src/diagnostics/project.rs"));
    let generator = source(&root().join("src/bin/fox/generate.rs"));
    let messages = literals(&site, "fail(");
    for info in catalogue().iter().filter(|i| i.status == Status::Active) {
        match info.source {
            Source::Contract if info.kind != "unclassified" => assert!(
                messages.contains(info.kind) || site.contains(&format!("\"{}\"", info.code)),
                "{} is never emitted by src/site.rs",
                info.code
            ),
            Source::Project => assert!(
                project.contains(&format!("\"{}\"", info.code)),
                "{} is never emitted by the project checker",
                info.code
            ),
            Source::Generator => assert!(
                generator.contains(&format!("\"{}\"", info.code)),
                "{} is never emitted by fox gen (src/bin/fox/generate.rs)",
                info.code
            ),
            _ => {}
        }
    }
}
