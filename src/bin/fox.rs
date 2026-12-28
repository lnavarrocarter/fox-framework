#![forbid(unsafe_code)]

use std::{env, error::Error, fs, path::Path, process::ExitCode};

#[path = "fox/check.rs"]
mod check;
#[cfg(feature = "mcp")]
#[path = "fox/docs.rs"]
mod docs;
#[path = "fox/generate.rs"]
mod generate;
#[path = "fox/inspect.rs"]
mod inspect;
#[cfg(feature = "mcp")]
#[path = "fox/mcp.rs"]
mod mcp;

const HELP: &str = "Fox Framework CLI

Usage:
  fox new <directory> [--framework-path <directory>]
  fox check [--json] [path]  (exit 0 clean, 1 errors, 2 usage)
  fox gen <route|plugin|adapter> <name> [options] [--write] [--force] [--json]
              (dry run unless --write; exit 0 planned, 1 refused, 2 usage)
  fox site <new|build|preview> <path>  (requires the site feature)
  fox inspect [<directory>] [--json] [--timeout <seconds>] [--build-timeout <seconds>]
              [--assume-opt-in] [-- <cargo build arguments>]
  fox mcp [--root <directory>]  (MCP server on stdio; requires the mcp feature)
  fox --help
  fox --version

Creates a Rust HTTP application without overwriting an existing directory.
Before the first crates.io release, supply --framework-path pointing to the
Fox checkout. The generated app listens on FOX_ADDR (default 127.0.0.1:3000).

`fox inspect` builds and runs the project's examples/fox-describe.rs, which
prints the app's routes, middleware, plugins, health checks, OpenAPI path,
features and config schema without serving; --json prints the full JSON.

`fox gen` adds a route, a plugin or an adapter to a project made by `fox new`.
It prints the unified diff of every file it would create or change and writes
nothing unless given --write; it never overwrites a file without --force.
`fox gen route --help` lists the options; see docs/en/generators.md.

`fox mcp` serves fox_check, fox_inspect, fox_gen_plan and the embedded guides
to a coding agent over the Model Context Protocol (stdio), confined to --root
(default: the current directory). Install it with --features mcp; see docs/en/mcp.md.
";

fn main() -> ExitCode {
    if env::args_os()
        .nth(1)
        .is_some_and(|command| command == "check")
    {
        return check::main(env::args_os().skip(2));
    }
    if env::args_os()
        .nth(1)
        .is_some_and(|command| command == "gen")
    {
        return generate::main(env::args_os().skip(2));
    }
    if env::args_os()
        .nth(1)
        .is_some_and(|command| command == "mcp")
    {
        #[cfg(feature = "mcp")]
        return mcp::main(env::args_os().skip(2));
        #[cfg(not(feature = "mcp"))]
        {
            eprintln!(
                "fox mcp: this fox was built without the mcp feature. Install it with: cargo install --path <fox checkout> --locked --features mcp"
            );
            return ExitCode::from(2);
        }
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fox: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let command = args.next().ok_or(HELP)?;
    if command == "--help" || command == "-h" {
        if args.next().is_some() {
            return Err("unexpected arguments after --help".into());
        }
        print!("{HELP}");
        return Ok(());
    }
    if command == "--version" || command == "-V" {
        if args.next().is_some() {
            return Err("unexpected arguments after --version".into());
        }
        println!("fox {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if command == "site" {
        #[cfg(feature = "site")]
        return site_command(args);
        #[cfg(not(feature = "site"))]
        return Err("site commands require cargo run --features site --bin fox -- site ...".into());
    }
    if command == "inspect" {
        return inspect::command(args);
    }
    if command != "new" {
        return Err(format!("unknown command {:?}\n{HELP}", command).into());
    }
    let directory = args.next().ok_or("new requires a directory")?;
    let mut framework = None;
    if let Some(option) = args.next() {
        if option != "--framework-path" {
            return Err(format!("unknown option {option:?}").into());
        }
        framework = Some(args.next().ok_or("--framework-path requires a directory")?);
    }
    if args.next().is_some() {
        return Err("unexpected additional arguments".into());
    }
    let directory = Path::new(&directory);
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("directory must have a UTF-8 project name")?;
    if !valid_name(name) {
        return Err("project name must start with a lowercase ASCII letter and contain only lowercase letters, digits, '-' or '_' (not a Rust keyword)".into());
    }
    if let Some(reason) = crate_name_collision(name) {
        return Err(format!(
            "project name {name:?} would be the crate `{}`, {reason}; choose another name",
            name.replace('-', "_")
        )
        .into());
    }
    let dependency = match framework {
        Some(path) => {
            let path = Path::new(&path).canonicalize()?;
            let manifest = fs::read_to_string(path.join("Cargo.toml"))?;
            if !manifest
                .lines()
                .any(|line| line.trim() == "name = \"fox-framework\"")
            {
                return Err("--framework-path must point to the fox-framework crate".into());
            }
            let escaped =
                serde_json::to_string(path.to_str().ok_or("framework path must be UTF-8")?)?;
            format!(
                "{{ version = \"{}\", path = {escaped} }}",
                env!("CARGO_PKG_VERSION")
            )
        }
        None => format!("\"{}\"", env!("CARGO_PKG_VERSION")),
    };
    let mut manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nrust-version = \"1.100\"\n\n[dependencies]\nfox-framework = {dependency}\n"
    );
    for (dependency, requirement) in SCAFFOLD_DEPENDENCIES {
        manifest.push_str(&format!("{dependency} = {requirement}\n"));
    }
    // What the tests `fox gen` writes use to build requests and read bodies.
    manifest.push_str("\n[dev-dependencies]\n");
    for (dependency, requirement) in SCAFFOLD_DEV_DEPENDENCIES {
        manifest.push_str(&format!("{dependency} = {requirement}\n"));
    }
    fs::create_dir(directory)?;
    fs::create_dir(directory.join("src"))?;
    fs::write(directory.join("Cargo.toml"), manifest)?;
    // The app is built in src/lib.rs, served by src/main.rs and described,
    // without serving, by examples/fox-describe.rs (see `fox inspect`).
    let library = name.replace('-', "_");
    fs::create_dir(directory.join("examples"))?;
    for (path, template) in [
        ("src/lib.rs", include_str!("../scaffold/lib.rs")),
        ("src/main.rs", include_str!("../scaffold/main.rs")),
        (
            "examples/fox-describe.rs",
            include_str!("../scaffold/fox-describe.rs"),
        ),
    ] {
        fs::write(
            directory.join(path),
            template.replace("__CRATE__", &library),
        )?;
    }
    fs::write(directory.join(".gitignore"), "/target/\n")?;
    fs::write(
        directory.join("AGENTS.md"),
        include_str!("../scaffold/AGENTS.md"),
    )?;
    println!(
        "Created {}. Run: cd {} && cargo run",
        directory.display(),
        directory.display()
    );
    Ok(())
}

#[cfg(feature = "site")]
fn site_command(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<(), Box<dyn Error>> {
    let command = args.next().ok_or("site requires new, build or preview")?;
    let path = args.next().ok_or("site command requires a path")?;
    if command == "preview" {
        let address = match args.next() {
            Some(option) if option == "--addr" => args
                .next()
                .ok_or("--addr requires an address")?
                .to_str()
                .ok_or("address must be UTF-8")?
                .parse::<std::net::SocketAddr>()?,
            Some(_) => return Err("unexpected preview option".into()),
            None => "127.0.0.1:4173".parse()?,
        };
        if args.next().is_some() || !address.ip().is_loopback() {
            return Err("preview requires a loopback address and no extra arguments".into());
        }
        return preview_site(Path::new(&path), address);
    }
    if args.next().is_some() {
        return Err("unexpected additional site arguments".into());
    }
    if command == "new" {
        fox_framework::site::scaffold(Path::new(&path))?;
        println!("Created Fox site {}", Path::new(&path).display());
    } else if command == "build" {
        let publication = fox_framework::site::build(Path::new(&path))?;
        println!("Built {} public files with Fox", publication.files().len());
    } else {
        return Err("unknown site command".into());
    }
    Ok(())
}

#[cfg(feature = "site")]
fn preview_site(path: &Path, address: std::net::SocketAddr) -> Result<(), Box<dyn Error>> {
    use fox_framework::{FoxFactory, ServerConfig};
    let publication = fox_framework::site::render(path)?;
    let assets = publication.assets()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let app = FoxFactory::create(ServerConfig {
            listen_addr: address,
            ..ServerConfig::default()
        })?;
        let server = assets.mount(app)?.bind().await?;
        println!("Fox preview: http://{}", server.local_addr()?);
        let mut signal_error = None;
        server
            .serve_until(async {
                if let Err(error) = tokio::signal::ctrl_c().await {
                    signal_error = Some(error);
                }
            })
            .await?;
        if let Some(error) = signal_error {
            return Err(error.into());
        }
        Ok(())
    })
}

/// The generated project's dependencies besides `fox-framework`, whose
/// requirement depends on `--framework-path`.
const SCAFFOLD_DEPENDENCIES: [(&str, &str); 4] = [
    (
        "tokio",
        r#"{ version = "1", features = ["macros", "rt-multi-thread", "signal", "sync"] }"#,
    ),
    ("serde_json", r#""1""#),
    ("tracing", r#""0.1""#),
    (
        "tracing-subscriber",
        r#"{ version = "0.3", features = ["env-filter"] }"#,
    ),
];

/// The generated project's dev-dependencies, for tests that dispatch
/// requests without a socket.
const SCAFFOLD_DEV_DEPENDENCIES: [(&str, &str); 2] =
    [("http", r#""1""#), ("http-body-util", r#""0.1""#)];

/// Crates of the Rust distribution that every crate can name: a library
/// called like one of them would not compile.
const SYSROOT_CRATES: [&str; 5] = ["std", "core", "alloc", "test", "proc_macro"];

/// Why the project's library crate name cannot be used, when it equals a
/// sysroot crate or one of the generated dependencies.
fn crate_name_collision(name: &str) -> Option<String> {
    let crate_name = |name: &str| name.replace('-', "_");
    if SYSROOT_CRATES.contains(&crate_name(name).as_str()) {
        return Some("which is part of the Rust distribution".into());
    }
    std::iter::once("fox-framework")
        .chain(SCAFFOLD_DEPENDENCIES.map(|(dependency, _)| dependency))
        .chain(SCAFFOLD_DEV_DEPENDENCIES.map(|(dependency, _)| dependency))
        .find(|dependency| crate_name(dependency) == crate_name(name))
        .map(|dependency| {
            format!("which the generated project already depends on as `{dependency}`")
        })
}

fn valid_name(name: &str) -> bool {
    let keywords = [
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
        "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final",
        "gen", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
    ];
    !keywords.contains(&name)
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}
