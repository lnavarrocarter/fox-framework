#![forbid(unsafe_code)]

use std::{env, error::Error, fs, path::Path, process::ExitCode};

const HELP: &str = "Fox Framework CLI

Usage:
  fox new <directory> [--framework-path <directory>]
  fox site <new|build|preview> <path>  (requires the site feature)
  fox --help
  fox --version

Creates a Rust HTTP application without overwriting an existing directory.
Before the first crates.io release, supply --framework-path pointing to the
Fox checkout. The generated app listens on FOX_ADDR (default 127.0.0.1:3000).
";

fn main() -> ExitCode {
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
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nrust-version = \"1.100\"\n\n[dependencies]\nfox-framework = {dependency}\ntokio = {{ version = \"1\", features = [\"macros\", \"rt-multi-thread\", \"signal\", \"sync\"] }}\nserde_json = \"1\"\ntracing = \"0.1\"\ntracing-subscriber = {{ version = \"0.3\", features = [\"env-filter\"] }}\n"
    );
    fs::create_dir(directory)?;
    fs::create_dir(directory.join("src"))?;
    fs::write(directory.join("Cargo.toml"), manifest)?;
    fs::write(
        directory.join("src/main.rs"),
        include_str!("../../examples/hello.rs"),
    )?;
    fs::write(directory.join(".gitignore"), "/target/\n")?;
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
    use fox_framework::{
        FoxFactory, ServerConfig,
        web::{StaticAsset, StaticAssets},
    };
    let publication = fox_framework::site::render(path)?;
    let mut files: Vec<_> = publication
        .files()
        .iter()
        .map(|file| {
            StaticAsset::new(
                file.route.clone(),
                file.bytes.clone(),
                file.content_type.clone(),
            )
        })
        .collect();
    if !publication.files().iter().any(|file| file.route == "/")
        && let Some(index) = publication
            .files()
            .iter()
            .find(|file| file.route == "/index.html")
    {
        files.push(StaticAsset::new(
            "/",
            index.bytes.clone(),
            index.content_type.clone(),
        ));
    }
    let assets = StaticAssets::new(files)?;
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

fn valid_name(name: &str) -> bool {
    let keywords = [
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
        "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final",
        "gen", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "test",
        "std", "core", "alloc",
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
