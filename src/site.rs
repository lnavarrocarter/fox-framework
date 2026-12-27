//! Explicit, capability-confined static sites built by the shared Fox engine.

use crate::template::{EngineBuilder, Field, Limits, Record, RenderOptions, Type};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt, io,
    io::{Read, Write},
    path::{Component, Path},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const INVENTORY: &str = ".fox-output.json";
const TRANSACTION: &str = ".fox-site-transaction.json";
const MAX_PATH_BYTES: usize = 4096;
const MAX_FILES: usize = 16_384;
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A failed configuration, confined I/O operation or render; no partial build.
#[derive(Debug)]
pub struct SiteError(String);

impl fmt::Display for SiteError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}
impl Error for SiteError {}
impl SiteError {
    /// Stable catalogue code, such as `FOX-K0008`, for this error. I/O,
    /// JSON and engine failures without a specific code map to `FOX-K0001`;
    /// [`check`] reports those with their precise codes and positions.
    pub fn fox_code(&self) -> &'static str {
        use crate::diagnostics::{Source, catalogue};
        // A message may end with context in parentheses, such as the route
        // it is about; the kind is the text before it.
        let kind = |message: &str| catalogue::by_kind(Source::Contract, message);
        kind(&self.0)
            .or_else(|| kind(self.0.split_once(" (")?.0))
            .unwrap_or_else(|| catalogue::unclassified(Source::Contract))
            .code
    }
}
impl From<io::Error> for SiteError {
    fn from(error: io::Error) -> Self {
        Self(error.to_string())
    }
}
impl From<serde_json::Error> for SiteError {
    fn from(error: serde_json::Error) -> Self {
        Self(error.to_string())
    }
}

fn fail(message: &str) -> SiteError {
    SiteError(message.into())
}

/// `error` with `context` after it in parentheses; `fox_code` still finds
/// the kind before it.
fn about(error: SiteError, context: impl std::fmt::Display) -> SiteError {
    SiteError(format!("{} ({context})", error.0))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    format_version: u32,
    data_type: String,
    records: BTreeMap<String, BTreeMap<String, FieldSpec>>,
    templates: BTreeMap<String, Module>,
    pages: Vec<Page>,
    assets: Vec<Asset>,
    output: String,
    #[serde(default)]
    limits: SiteLimits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldSpec {
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    optional: bool,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Module {
    Source(String),
    Markdown(Markdown),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Markdown {
    markdown: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    route: String,
    template: String,
    data: String,
    bindings: Option<String>,
    #[serde(default)]
    modules: BTreeMap<String, Module>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    source: String,
    route: String,
}

/// Finite host snapshot/publication ceilings, separate from engine budgets.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteLimits {
    /// Maximum distinct input files and published files.
    pub files: usize,
    /// Maximum combined raw input bytes, including the manifest.
    pub input_bytes: usize,
    /// Maximum combined generated page and public asset bytes.
    pub output_bytes: usize,
}
impl Default for SiteLimits {
    fn default() -> Self {
        Self {
            files: 1024,
            input_bytes: 32 * 1024 * 1024,
            output_bytes: 64 * 1024 * 1024,
        }
    }
}

/// A public file produced by a successful complete build.
#[derive(Clone, Debug)]
pub struct PublicFile {
    /// Explicit absolute publication URL.
    pub route: String,
    /// Complete content, not a path to fetch on an HTTP request.
    pub bytes: Vec<u8>,
    /// MIME type including charset for text.
    pub content_type: String,
}

/// An immutable complete publication; safe to share with preview/HTTP adapters.
#[derive(Debug)]
pub struct Publication {
    files: Vec<PublicFile>,
}
impl Publication {
    /// Return only explicitly published files.
    pub fn files(&self) -> &[PublicFile] {
        &self.files
    }

    /// Serve exactly what `build` writes, for `fox site preview`.
    ///
    /// Routes were already validated when the manifest was rendered, so the
    /// preview applies the same rules as the build instead of the stricter
    /// `StaticAssets` deny-list, which is meant for hand-written manifests.
    /// `/` serves `/index.html` when the site does not publish `/` itself.
    pub fn assets(&self) -> Result<crate::web::StaticAssets, crate::ConfigError> {
        let mut entries: Vec<_> = self
            .files
            .iter()
            .map(|file| {
                crate::web::StaticAsset::new(
                    file.route.clone(),
                    file.bytes.clone(),
                    file.content_type.clone(),
                )
            })
            .collect();
        if !self.files.iter().any(|file| file.route == "/")
            && let Some(index) = self.files.iter().find(|file| file.route == "/index.html")
        {
            entries.push(crate::web::StaticAsset::new(
                "/",
                index.bytes.clone(),
                index.content_type.clone(),
            ));
        }
        crate::web::StaticAssets::published(entries)
    }
}

struct Snapshot {
    root: Dir,
    cache: BTreeMap<String, Arc<[u8]>>,
    size: usize,
    limits: SiteLimits,
}

fn relative(path: &str) -> Result<Vec<&str>, SiteError> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || !path.is_ascii()
        || path.contains(['\\', ':', '\0'])
        || Path::new(path)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || path.split('/').count() > 64
        || path
            .split('/')
            .any(|part| part.is_empty() || part.len() > 255 || part == "." || part == "..")
    {
        return Err(fail("invalid project-relative path"));
    }
    Ok(path.split('/').collect())
}

fn parent(root: &Dir, path: &str, create: bool) -> Result<(Dir, String), SiteError> {
    let parts = relative(path)?;
    let (name, directories) = parts.split_last().expect("nonempty path");
    let mut directory = root.try_clone()?;
    for part in directories {
        if create {
            match directory.create_dir(part) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        directory = directory.open_dir_nofollow(part)?;
    }
    Ok((directory, (*name).into()))
}

fn read_file(root: &Dir, path: &str, maximum: usize) -> Result<Vec<u8>, SiteError> {
    let (directory, name) = parent(root, path, false)?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = directory.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(fail("input is not a regular file"));
    }
    let ceiling = maximum
        .checked_add(1)
        .ok_or_else(|| fail("invalid byte ceiling"))?;
    let mut bytes = Vec::new();
    file.take(ceiling as u64).read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err(fail("site input byte limit exceeded"));
    }
    Ok(bytes)
}

impl Snapshot {
    fn read(&mut self, path: &str) -> Result<Arc<[u8]>, SiteError> {
        if let Some(bytes) = self.cache.get(path) {
            return Ok(bytes.clone());
        }
        if self.cache.len() >= self.limits.files {
            return Err(fail("site input file limit exceeded"));
        }
        let bytes: Arc<[u8]> = read_file(
            &self.root,
            path,
            self.limits.input_bytes.saturating_sub(self.size),
        )?
        .into();
        self.size += bytes.len();
        self.cache.insert(path.into(), bytes.clone());
        Ok(bytes)
    }
    fn text(&mut self, path: &str) -> Result<String, SiteError> {
        String::from_utf8(self.read(path)?.to_vec()).map_err(|_| fail("source must be UTF-8"))
    }
    fn module(&mut self, module: &Module) -> Result<String, SiteError> {
        match module {
            Module::Source(path) => self.text(path),
            Module::Markdown(markdown) => markdown_fragment(&self.text(&markdown.markdown)?),
        }
    }
}

/// Map a publication route to the file `build` writes.
///
/// `/` and routes ending in `/` write `index.html` inside that directory. An
/// HTML file whose last segment has no extension (`/about`) also writes
/// `about/index.html`, so static hosts serve it as HTML rather than as an
/// extensionless download; other files keep their exact path.
fn output_path(route: &str, html: bool) -> Result<String, SiteError> {
    if !route.starts_with('/')
        || !route.is_ascii()
        || route.contains(['%', '?', '#', '\\', ':', '*'])
        || route.parse::<crate::Uri>().is_err()
    {
        return Err(fail("invalid publication route"));
    }
    let tail = &route[1..];
    let extensionless = tail
        .rsplit('/')
        .next()
        .is_some_and(|last| !last.is_empty() && !last.contains('.'));
    let path = if tail.is_empty() {
        "index.html".into()
    } else if tail.ends_with('/') {
        format!("{tail}index.html")
    } else if html && extensionless {
        format!("{tail}/index.html")
    } else {
        tail.into()
    };
    relative(&path)?;
    Ok(path)
}

fn public_asset(path: &str) -> Result<(), SiteError> {
    let parts = relative(path)?;
    for part in &parts {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with('.')
            || lower.ends_with(".fox")
            || lower.ends_with(".rs")
            || lower.ends_with(".toml")
            || lower.ends_with(".lock")
            || lower.ends_with(".pem")
            || lower.ends_with(".key")
            || lower == "fox.site.json"
            || lower.contains("credential")
            || lower.contains("secret")
        {
            return Err(fail(
                "source, configuration or secret is not a public asset",
            ));
        }
    }
    Ok(())
}

fn mime(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
    {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The manifest's format version and resource limits are within Fox's
/// ceilings. Checked before any limit is used.
fn check_limits(config: &Config, manifest_bytes: usize) -> Result<(), SiteError> {
    if config.format_version != 1
        || config.limits.files == 0
        || config.limits.files > MAX_FILES
        || config.limits.input_bytes == 0
        || config.limits.output_bytes == 0
        || config.limits.input_bytes >= isize::MAX as usize
        || config.limits.output_bytes >= isize::MAX as usize
        || manifest_bytes > config.limits.input_bytes
    {
        return Err(fail("invalid site version or resource limits"));
    }
    Ok(())
}

fn check_output(config: &Config) -> Result<(), SiteError> {
    if relative(&config.output)?.len() != 1 || config.output.starts_with('.') {
        return Err(fail("output must be one non-hidden project directory"));
    }
    Ok(())
}

/// Assumes valid limits (see [`check_limits`]).
fn check_file_count(config: &Config) -> Result<(), SiteError> {
    if config
        .pages
        .len()
        .checked_add(config.assets.len())
        .is_none_or(|n| n == 0 || n > config.limits.files)
    {
        return Err(fail("invalid publication file count"));
    }
    Ok(())
}

/// Every route's problem, in manifest order: invalid routes, non-public
/// output paths and collisions with an earlier route.
fn check_routes(config: &Config) -> Vec<SiteError> {
    let mut errors = Vec::new();
    // Output path -> the page or asset that publishes it.
    let mut paths: BTreeMap<String, String> = BTreeMap::new();
    let entries = config
        .pages
        .iter()
        .map(|p| (&p.route, true, format!("page `{}`", p.route)))
        .chain(config.assets.iter().map(|a| {
            let html = is_html(mime(&a.source));
            (
                &a.route,
                html,
                format!("asset `{}` (`{}`)", a.route, a.source),
            )
        }));
    for (route, html, owner) in entries {
        // Each error names its route, so several are told apart.
        let path = match output_path(route, html) {
            Ok(path) => path.to_ascii_lowercase(),
            Err(error) => {
                errors.push(about(error, format_args!("route `{route}`")));
                continue;
            }
        };
        if let Err(error) = public_asset(&path) {
            errors.push(about(error, format_args!("route `{route}`")));
            continue;
        }
        let prefix = format!("{path}/");
        let clash = paths
            .get_key_value(&path)
            .or_else(|| {
                paths
                    .range(prefix.clone()..)
                    .next()
                    .filter(|(p, _)| p.starts_with(&prefix))
            })
            .or_else(|| {
                path.match_indices('/')
                    .find_map(|(i, _)| paths.get_key_value(&path[..i]))
            });
        if let Some((other_path, other)) = clash {
            errors.push(about(
                fail("publication route/output collision"),
                format_args!(
                    "{owner} publishes `{path}`, which collides with `{other_path}` from {other}"
                ),
            ));
        }
        paths.insert(path, owner);
    }
    errors
}

fn is_html(content_type: &str) -> bool {
    content_type.starts_with("text/html")
}

/// Freeze and render a manifest without writing output or binding a socket.
pub fn render(manifest: impl AsRef<Path>) -> Result<Publication, SiteError> {
    prepare(manifest.as_ref()).map(|(publication, _, _, _)| publication)
}

fn prepare(manifest: &Path) -> Result<(Publication, Dir, String, SiteLimits), SiteError> {
    let root = Dir::open_ambient_dir(
        manifest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
        cap_std::ambient_authority(),
    )?;
    let name = manifest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| fail("invalid manifest path"))?;
    let raw = read_file(&root, name, SiteLimits::default().input_bytes)?;
    let mut config: Config = serde_json::from_slice(&raw)?;
    check_limits(&config, raw.len())?;
    check_output(&config)?;
    let mut snapshot = Snapshot {
        root,
        cache: BTreeMap::from([(name.into(), raw.clone().into())]),
        size: raw.len(),
        limits: config.limits.clone(),
    };
    let mut builder = EngineBuilder::new(std::mem::take(&mut config.data_type));
    for (name, fields) in std::mem::take(&mut config.records) {
        let fields = fields
            .into_iter()
            .map(|(name, spec)| {
                let ty = Type::parse(&spec.ty).map_err(|e| SiteError(e.to_string()))?;
                Ok((
                    name,
                    if spec.optional {
                        Field::optional(ty)
                    } else {
                        Field::required(ty)
                    },
                ))
            })
            .collect::<Result<Vec<_>, SiteError>>()?;
        builder = builder
            .record(
                name,
                Record::new(fields).map_err(|e| SiteError(e.to_string()))?,
            )
            .map_err(|e| SiteError(e.to_string()))?;
    }
    let engine = Arc::new(builder.build().map_err(|e| SiteError(e.to_string()))?);
    check_file_count(&config)?;
    if let Some(error) = check_routes(&config).into_iter().next() {
        return Err(error);
    }
    for module in config
        .templates
        .values()
        .chain(config.pages.iter().flat_map(|p| p.modules.values()))
    {
        let path = match module {
            Module::Source(path) => path,
            Module::Markdown(md) => &md.markdown,
        };
        snapshot.read(path)?;
    }
    for page in &config.pages {
        snapshot.read(&page.data)?;
        if let Some(path) = &page.bindings {
            snapshot.read(path)?;
        }
    }
    for asset in &config.assets {
        public_asset(&asset.source)?;
        snapshot.read(&asset.source)?;
    }
    let mut common = BTreeMap::new();
    for (id, module) in &config.templates {
        common.insert(id.clone(), snapshot.module(module)?);
    }
    let mut files = Vec::new();
    let mut size = 0usize;
    for asset in &config.assets {
        let bytes = snapshot.read(&asset.source)?;
        size = size
            .checked_add(bytes.len())
            .ok_or_else(|| fail("site output byte limit exceeded"))?;
        if size > config.limits.output_bytes {
            return Err(fail("site output byte limit exceeded"));
        }
        files.push(PublicFile {
            route: asset.route.clone(),
            content_type: mime(&asset.source).into(),
            bytes: bytes.to_vec(),
        });
    }
    for page in &config.pages {
        let mut sources = common.clone();
        for (id, module) in &page.modules {
            if sources
                .insert(id.clone(), snapshot.module(module)?)
                .is_some()
            {
                return Err(fail("page module shadows a common module"));
            }
        }
        let data: Value = serde_json::from_slice(&snapshot.read(&page.data)?)?;
        let bindings: Value = match &page.bindings {
            Some(path) => serde_json::from_slice(&snapshot.read(path)?)?,
            None => json!({}),
        };
        let plan = engine
            .compile_bundle(&page.template, &sources)
            .map_err(|e| SiteError(e.to_string()))?;
        let mut limits = Limits::default();
        let remaining = config.limits.output_bytes.saturating_sub(size);
        // When the site's remaining output budget is the tighter bound, a
        // render that hits it has exceeded the site total, not a page limit.
        let site_bound = remaining < limits.output_bytes;
        limits.output_bytes = limits.output_bytes.min(remaining);
        let bytes = plan
            .render_with(
                &data,
                &bindings,
                RenderOptions {
                    limits: Some(limits),
                    ..RenderOptions::default()
                },
            )
            .map_err(|e| {
                let output = e.diagnostic.code == "resource_limit"
                    && e.diagnostic.resource == Some("output_bytes");
                if site_bound && output {
                    fail("site output byte limit exceeded")
                } else {
                    SiteError(e.to_string())
                }
            })?
            .into_bytes();
        size = size
            .checked_add(bytes.len())
            .ok_or_else(|| fail("site output byte limit exceeded"))?;
        if size > config.limits.output_bytes {
            return Err(fail("site output byte limit exceeded"));
        }
        files.push(PublicFile {
            route: page.route.clone(),
            bytes,
            content_type: "text/html; charset=utf-8".into(),
        });
    }
    Ok((
        Publication { files },
        snapshot.root,
        config.output,
        config.limits,
    ))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    version: u8,
    files: BTreeMap<String, String>,
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write_new(root: &Dir, path: &str, bytes: &[u8]) -> Result<(), SiteError> {
    let (directory, name) = parent(root, path, true)?;
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .follow(FollowSymlinks::No);
    let mut file = directory.open_with(name, &options)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn inspect(
    root: &Dir,
    prefix: &str,
    files: &mut BTreeMap<String, String>,
    expected: &BTreeMap<String, String>,
    limits: &SiteLimits,
    remaining: &mut usize,
) -> Result<(), SiteError> {
    for entry in root.entries()? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| fail("non-UTF8 output entry"))?;
        let path = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(fail("symlink in owned output"));
        }
        if kind.is_dir() {
            let prefix = format!("{path}/");
            if !expected
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(key, _)| key.starts_with(&prefix))
            {
                return Err(fail("unknown directory in owned output"));
            }
            inspect(
                &root.open_dir_nofollow(&name)?,
                &prefix,
                files,
                expected,
                limits,
                remaining,
            )?;
        } else if kind.is_file() {
            if path != INVENTORY {
                if files.len() >= limits.files || !expected.contains_key(&path) {
                    return Err(fail("unknown file in owned output"));
                }
                let bytes = read_file(root, &name, *remaining)?;
                *remaining -= bytes.len();
                files.insert(path, digest(&bytes));
            }
        } else {
            return Err(fail("nonregular owned output"));
        }
    }
    Ok(())
}

fn verify_owned(root: &Dir, limits: &SiteLimits) -> Result<(), SiteError> {
    let inventory_ceiling = limits.files * (MAX_PATH_BYTES * 2 + 96) + 64;
    let inventory: Inventory =
        serde_json::from_slice(&read_file(root, INVENTORY, inventory_ceiling)?)?;
    if inventory.version != 1 || inventory.files.len() > limits.files {
        return Err(fail("unsupported output inventory"));
    }
    for path in inventory.files.keys() {
        relative(path)?;
    }
    let mut actual = BTreeMap::new();
    let mut remaining = limits.output_bytes;
    inspect(
        root,
        "",
        &mut actual,
        &inventory.files,
        limits,
        &mut remaining,
    )?;
    if inventory.files != actual {
        return Err(fail("owned output was modified or contains unknown files"));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transaction {
    output: String,
    staging: String,
    backup: String,
}

fn optional_dir(root: &Dir, path: &str) -> Result<Option<Dir>, SiteError> {
    match root.open_dir_nofollow(path) {
        Ok(directory) => Ok(Some(directory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn recover(root: &Dir, limits: &SiteLimits) -> Result<(), SiteError> {
    match root.symlink_metadata(TRANSACTION) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let raw = read_file(root, TRANSACTION, 4096)?;
    let transaction: Transaction = serde_json::from_slice(&raw)?;
    for path in [
        &transaction.output,
        &transaction.staging,
        &transaction.backup,
    ] {
        let pieces = relative(path)?;
        if pieces.len() != 1 {
            return Err(fail("invalid recovery transaction"));
        }
    }
    if transaction.output.starts_with('.')
        || !transaction.staging.starts_with(".fox-staging-")
        || !transaction.backup.starts_with(".fox-backup-")
    {
        return Err(fail("invalid recovery transaction"));
    }
    let output = optional_dir(root, &transaction.output)?;
    let backup = optional_dir(root, &transaction.backup)?;
    let staging = optional_dir(root, &transaction.staging)?;
    for directory in [&output, &backup, &staging].into_iter().flatten() {
        verify_owned(directory, limits)?;
    }
    if output.is_none() {
        if backup.is_some() {
            root.rename(&transaction.backup, root, &transaction.output)?;
        } else if staging.is_some() {
            root.rename(&transaction.staging, root, &transaction.output)?;
            root.remove_file(TRANSACTION)?;
            return Ok(());
        } else {
            return Err(fail("recovery transaction has no intact publication"));
        }
    } else if backup.is_some() {
        root.remove_dir_all(&transaction.backup)?;
    }
    if staging.is_some() {
        root.remove_dir_all(&transaction.staging)?;
    }
    root.remove_file(TRANSACTION)?;
    Ok(())
}

/// The held build lock, released explicitly when the build ends.
///
/// Closing the file is not enough: `flock` belongs to the open file
/// description, and a child process another thread forks while the build
/// runs shares it until the child calls `exec` (close-on-exec only closes
/// it then). Unlocking releases the description's lock for every holder.
struct BuildLock(std::fs::File);

impl Drop for BuildLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Render and publish atomically staged files, replacing only intact owned output.
///
/// A journal permits recovery if interrupted between the two directory renames.
/// Concurrent framework builds are rejected by an OS-held advisory lock.
pub fn build(manifest: impl AsRef<Path>) -> Result<Publication, SiteError> {
    let manifest = manifest.as_ref();
    let (publication, root, output, limits) = prepare(manifest)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .follow(FollowSymlinks::No);
    let lock = root.open_with(".fox-build.lock", &options)?.into_std();
    if !lock.metadata()?.is_file() {
        return Err(fail("build lock is not a regular file"));
    }
    lock.try_lock()
        .map_err(|e| SiteError(format!("site build is locked: {e}")))?;
    let _lock = BuildLock(lock);
    recover(&root, &limits)?;
    let old = match root.open_dir_nofollow(&output) {
        Ok(directory) => {
            verify_owned(&directory, &limits)?;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let staging = format!(".fox-staging-{suffix}");
    let backup = format!(".fox-backup-{suffix}");
    root.create_dir(&staging)?;
    let directory = root.open_dir_nofollow(&staging)?;
    let mut inventory = Inventory {
        version: 1,
        files: BTreeMap::new(),
    };
    let staged = (|| {
        for file in &publication.files {
            let path = output_path(&file.route, is_html(&file.content_type))?;
            write_new(&directory, &path, &file.bytes)?;
            inventory.files.insert(path, digest(&file.bytes));
        }
        write_new(&directory, INVENTORY, &serde_json::to_vec(&inventory)?)
    })();
    if let Err(error) = staged {
        root.remove_dir_all(&staging)
            .map_err(|cleanup| SiteError(format!("{error}; failed to clean staging: {cleanup}")))?;
        return Err(error);
    }
    let transaction = Transaction {
        output: output.clone(),
        staging: staging.clone(),
        backup: backup.clone(),
    };
    write_new(&root, TRANSACTION, &serde_json::to_vec(&transaction)?)?;
    if old {
        root.rename(&output, &root, &backup)?;
    }
    if let Err(error) = root.rename(&staging, &root, &output) {
        if old {
            root.rename(&backup, &root, &output)?;
        }
        return Err(error.into());
    }
    if old {
        verify_owned(&root.open_dir_nofollow(&backup)?, &limits)?;
        root.remove_dir_all(backup)?;
    }
    root.remove_file(TRANSACTION)?;
    Ok(publication)
}

fn atom(
    value: &str,
    declarations: &mut String,
    counter: &mut usize,
) -> Result<CowStr<'static>, SiteError> {
    let name = format!("md_{}", *counter);
    let declaration = format!("Input::{name}: string = {};\n", json!(value));
    if declaration.len()
        > Limits::default()
            .source_bytes
            .saturating_sub(declarations.len())
    {
        return Err(fail("generated Markdown source byte limit exceeded"));
    }
    *counter += 1;
    declarations.push_str(&declaration);
    Ok(format!("${name}").into())
}

struct MarkdownOutput {
    bytes: Vec<u8>,
    maximum: usize,
}

impl Write for MarkdownOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other(
                "generated Markdown source byte limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Convert trusted project Markdown to source compiled by the ordinary Fox engine.
///
/// Text/code become typed literal Inputs, never raw-HTML render values.
pub fn markdown_fragment(source: &str) -> Result<String, SiteError> {
    if source.len() > Limits::default().source_bytes {
        return Err(fail("Markdown source byte limit exceeded"));
    }
    let mut declarations = String::from("Fragment::flow;\n");
    let mut counter = 0;
    let mut heading_counts = BTreeMap::<String, usize>::new();
    let events: Vec<_> = Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_HEADING_ATTRIBUTES,
    )
    .collect();
    let mut transformed = Vec::with_capacity(events.len());
    for (index, event) in events.iter().cloned().enumerate() {
        transformed.push(match event {
            Event::Text(text) => Event::Text(atom(&text, &mut declarations, &mut counter)?),
            Event::Code(text) => Event::Code(atom(&text, &mut declarations, &mut counter)?),
            Event::Start(Tag::Heading {
                level,
                id,
                classes,
                attrs,
            }) => {
                let mut title = String::new();
                for event in &events[index + 1..] {
                    match event {
                        Event::End(TagEnd::Heading(_)) => break,
                        Event::Text(text) | Event::Code(text) => title.push_str(text),
                        _ => {}
                    }
                }
                let explicit = id.is_some();
                let slug: String = match id {
                    Some(id) => id.to_string(),
                    None => title
                        .to_lowercase()
                        .chars()
                        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                        .map(|c| if c == ' ' { '-' } else { c })
                        .collect(),
                };
                let count = heading_counts.entry(slug.clone()).or_default();
                if explicit && *count != 0 {
                    return Err(fail("duplicate explicit Markdown heading ID"));
                }
                let id = if *count == 0 {
                    slug
                } else {
                    format!("{slug}-{count}")
                };
                *count += 1;
                Event::Start(Tag::Heading {
                    level,
                    id: Some(id.replace('$', "$$").into()),
                    classes: classes
                        .into_iter()
                        .map(|class| class.replace('$', "$$").into())
                        .collect(),
                    attrs: attrs
                        .into_iter()
                        .map(|(key, value)| {
                            (
                                key.replace('$', "$$").into(),
                                value.map(|value| value.replace('$', "$$").into()),
                            )
                        })
                        .collect(),
                })
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => Event::Start(Tag::Link {
                link_type,
                dest_url: dest_url.replace('$', "$$").into(),
                title: title.replace('$', "$$").into(),
                id,
            }),
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => Event::Start(Tag::Image {
                link_type,
                dest_url: dest_url.replace('$', "$$").into(),
                title: title.replace('$', "$$").into(),
                id,
            }),
            Event::Html(text) => Event::Html(text.replace('$', "$$").into()),
            Event::InlineHtml(text) => Event::InlineHtml(text.replace('$', "$$").into()),
            other => other,
        });
    }
    let mut body = MarkdownOutput {
        bytes: Vec::new(),
        maximum: Limits::default()
            .source_bytes
            .saturating_sub(declarations.len() + 32),
    };
    html::write_html_io(&mut body, transformed.into_iter())?;
    let body = String::from_utf8(body.bytes).map_err(|_| fail("Markdown output must be UTF-8"))?;
    Ok(format!("{declarations}<article>{body}</article>"))
}

/// Create a minimal real Fox site, refusing to overwrite an existing directory.
pub fn scaffold(path: impl AsRef<Path>) -> Result<(), SiteError> {
    let path = path.as_ref();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| fail("invalid site directory"))?;
    relative(name)?;
    let parent = Dir::open_ambient_dir(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
        cap_std::ambient_authority(),
    )?;
    parent.create_dir(name)?;
    let root = parent.open_dir_nofollow(name)?;
    let config = json!({
        "format_version": 1, "data_type": "Page",
        "records": {"Page": {"title":{"type":"string"}, "features":{"type":"string[]"}}},
        "templates": {"page.fox":"page.fox", "feature.fox":"feature.fox"},
        "pages": [{"route":"/", "template":"page.fox", "data":"page.json"}],
        "assets": [{"route":"/site.css", "source":"site.css"}], "output":"dist"
    });
    write_new(&root, "fox.site.json", &serde_json::to_vec_pretty(&config)?)?;
    write_new(&root, "page.fox", br#"Use::feature = "feature.fox";
Input::title: string = () => data.title;
<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>$title</title><link rel="stylesheet" href="site.css"></head>
<body><main><h1>$title</h1><section><fox:each items="data.features" as="feature"><fox:component name="feature" props='{"label":locals.feature}'></fox:component></fox:each></section></main></body></html>"#)?;
    write_new(
        &root,
        "feature.fox",
        b"Fragment::flow;\nInput::label: string;\n<p>$label</p>",
    )?;
    write_new(
        &root,
        "page.json",
        &serde_json::to_vec_pretty(&json!({
            "title":"Fox site", "features":["Typed content", "Shared Rust engine", "Static HTML without JavaScript"]
        }))?,
    )?;
    write_new(&root, "site.css", b"body{font:1.1rem system-ui;line-height:1.6;margin:auto;padding:2rem;max-width:60rem}*{box-sizing:border-box}pre{overflow:auto}img{max-width:100%}")?;
    write_new(&root, ".gitignore", b"/dist/\n/.fox-*\n")?;
    Ok(())
}

/// What [`check`] found for one manifest.
#[derive(Clone, Debug, Default)]
pub struct SiteCheck {
    /// Diagnostics, with `file` relative to the manifest's directory.
    pub diagnostics: Vec<crate::diagnostics::Diagnostic>,
    /// Template and Markdown paths the manifest names, relative to its directory.
    pub templates: BTreeSet<String>,
    /// Number of files read, including the manifest.
    pub files: usize,
    /// Whether `templates` is known: false when the manifest is not JSON, so
    /// a caller cannot tell which templates it was meant to cover.
    pub templates_known: bool,
    /// Template and Markdown paths that were compiled (a subset of
    /// `templates`): a template the manifest names but that did not compile,
    /// because the manifest or its records failed first, is not here.
    pub compiled: BTreeSet<String>,
    /// Paths each template or Markdown module imports directly, as resolved
    /// in the pages that use it.
    pub imports: BTreeMap<String, BTreeSet<String>>,
}

/// Check a site manifest without writing anything: parse `fox.site.json`,
/// register its records, compile every page's templates, validate page data
/// and bindings, render each page in memory, then apply every remaining rule
/// that [`render`] applies (routes, assets, limits).
///
/// Unlike [`render`], it does not stop at the first broken page: each page is
/// compiled, and every diagnostic carries a catalogue code, the file it is
/// about and, for templates and JSON, a line/column span.
pub fn check(manifest: impl AsRef<Path>) -> SiteCheck {
    let mut checker = Checker::default();
    checker.run(manifest.as_ref());
    checker.out
}

type Finding = crate::diagnostics::Diagnostic;

#[derive(Default)]
struct Checker {
    out: SiteCheck,
    /// Module sources by manifest path and kind; `None` when reading failed.
    modules: BTreeMap<(String, bool), Option<String>>,
    /// Per-file read ceiling: the manifest's effective `limits.input_bytes`
    /// once it is parsed, as `fox site build` applies it.
    input_bytes: usize,
    /// Shared template ids some page's bundle compiled.
    reached: BTreeSet<String>,
}

impl Checker {
    fn push(&mut self, diagnostic: Finding) {
        // A module reached by several pages, or checked standalone after a
        // page failed, reports the same finding once.
        if !self.out.diagnostics.contains(&diagnostic) {
            self.out.diagnostics.push(diagnostic);
        }
    }

    fn read(&mut self, root: &Dir, path: &str) -> Option<Vec<u8>> {
        self.out.files += 1;
        let limit = if self.input_bytes == 0 {
            SiteLimits::default().input_bytes
        } else {
            self.input_bytes
        };
        match read_file(root, path, limit) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                let mut code = error.fox_code();
                if code == "FOX-K0001" {
                    code = "FOX-K0011";
                }
                let message = format!("cannot read `{path}`: {error}");
                self.push(Finding::new(code, message).in_file(path));
                None
            }
        }
    }

    fn json(&mut self, root: &Dir, path: &str, what: &str) -> Option<Value> {
        let bytes = self.read(root, path)?;
        match serde_json::from_slice(&bytes) {
            Ok(value) => Some(value),
            Err(error) => {
                self.push(json_finding(&error, &bytes, path, what));
                None
            }
        }
    }

    fn module(&mut self, root: &Dir, module: &Module) -> Option<String> {
        let (path, markdown) = module_path(module);
        self.out.templates.insert(path.clone());
        if let Some(cached) = self.modules.get(&(path.clone(), markdown)) {
            return cached.clone();
        }
        let source = self.read(root, &path).and_then(|bytes| {
            let Ok(text) = String::from_utf8(bytes) else {
                let message = format!("`{path}` is not valid UTF-8");
                self.push(Finding::new("FOX-K0013", message).in_file(&path));
                return None;
            };
            if !markdown {
                return Some(text);
            }
            match markdown_fragment(&text) {
                Ok(source) => Some(source),
                Err(error) => {
                    self.push(Finding::new(error.fox_code(), error.to_string()).in_file(&path));
                    None
                }
            }
        });
        self.modules.insert((path, markdown), source.clone());
        source
    }

    fn run(&mut self, manifest: &Path) {
        let name = manifest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("fox.site.json")
            .to_owned();
        let root = match Dir::open_ambient_dir(
            manifest
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
            cap_std::ambient_authority(),
        ) {
            Ok(root) => root,
            Err(error) => {
                let message = format!("cannot open the manifest directory: {error}");
                self.push(Finding::new("FOX-K0011", message).in_file(&name));
                return;
            }
        };
        let Some(raw) = self.read(&root, &name) else {
            return;
        };
        let config: Config = match serde_json::from_slice(&raw) {
            Ok(config) => config,
            Err(error) => {
                self.push(json_finding(&error, &raw, &name, "site manifest"));
                // A schema error still names its templates; mark them covered
                // so they are not reported as unreferenced.
                if let Ok(value) = serde_json::from_slice::<Value>(&raw) {
                    self.out.templates_known = true;
                    self.out.templates.extend(declared_modules(&value));
                }
                return;
            }
        };
        self.out.templates_known = true;
        for module in config
            .templates
            .values()
            .chain(config.pages.iter().flat_map(|page| page.modules.values()))
        {
            self.out.templates.insert(module_path(module).0);
        }
        // Limits are validated before any is used; invalid ones are
        // reported and the defaults apply to the rest of the check.
        let limits = check_limits(&config, raw.len());
        let limits_valid = limits.is_ok();
        if limits_valid {
            self.input_bytes = config.limits.input_bytes;
        }
        self.rule(limits, &name);
        // Publication rules that need neither templates nor data run
        // whatever else fails, so one run shows every problem.
        self.rule(check_output(&config), &name);
        if limits_valid {
            self.rule(check_file_count(&config), &name);
        }
        for error in check_routes(&config) {
            self.rule(Err(error), &name);
        }
        for page in &config.pages {
            if page
                .modules
                .keys()
                .any(|id| config.templates.contains_key(id))
            {
                let error = fail("page module shadows a common module");
                let mut finding = Finding::new(error.fox_code(), error.to_string());
                finding.message = format!("{} (page `{}`)", finding.message, page.route);
                self.push(finding.in_file(&name));
            }
        }
        for asset in &config.assets {
            match public_asset(&asset.source) {
                Ok(()) => drop(self.read(&root, &asset.source)),
                Err(error) => self
                    .push(Finding::new(error.fox_code(), error.to_string()).in_file(&asset.source)),
            }
        }
        if let Some(engine) = self.engine(&config, &name) {
            let engine = Arc::new(engine);
            for page in &config.pages {
                self.page(&root, &engine, &config, page, &name);
            }
            self.unreached(&root, &engine, &config, &name);
        }
        let clean = !self
            .out
            .diagnostics
            .iter()
            .any(|d| d.severity == crate::diagnostics::Severity::Error);
        if clean {
            if let Err(error) = prepare(manifest) {
                self.push(Finding::new(error.fox_code(), error.to_string()).in_file(&name));
            }
        } else {
            // The totals need every file read and every page rendered.
            let message = "not checked because of the errors above: the total input bytes \
                and total output bytes limits; fix the errors and run `fox check` again";
            self.push(Finding::new("FOX-K0023", message).in_file(&name));
        }
    }

    /// Report a publication rule's failure against the manifest.
    fn rule(&mut self, result: Result<(), SiteError>, name: &str) {
        if let Err(error) = result {
            self.push(Finding::new(error.fox_code(), error.to_string()).in_file(name));
        }
    }

    fn engine(&mut self, config: &Config, name: &str) -> Option<crate::template::Engine> {
        let template = |error: &crate::template::Diagnostic, context: String| {
            let mut finding = Finding::from_template(error, None, Some(name));
            finding.message = format!("{} ({context})", finding.message);
            finding
        };
        // Report every bad record, not only the first: keep validating after
        // a failure, registering the rest on a throwaway builder.
        let mut builder = Some(EngineBuilder::new(config.data_type.clone()));
        for (record, fields) in &config.records {
            let mut parsed = Vec::new();
            let mut valid = true;
            for (field, spec) in fields {
                match Type::parse(&spec.ty) {
                    Ok(ty) if spec.optional => parsed.push((field.clone(), Field::optional(ty))),
                    Ok(ty) => parsed.push((field.clone(), Field::required(ty))),
                    Err(error) => {
                        let context = format!("record `{record}`, field `{field}`");
                        self.push(template(&error, context));
                        valid = false;
                    }
                }
            }
            if !valid {
                builder = None;
                continue;
            }
            let registered = Record::new(parsed).and_then(|r| match builder.take() {
                Some(current) => current.record(record.clone(), r).map(Some),
                None => EngineBuilder::new("_")
                    .record(record.clone(), r)
                    .map(|_| None),
            });
            builder = match registered {
                Ok(next) => next,
                Err(error) => {
                    self.push(template(&error, format!("record `{record}`")));
                    None
                }
            };
        }
        match builder?.build() {
            Ok(engine) => Some(engine),
            Err(error) => {
                let context = format!("records and data type `{}`", config.data_type);
                self.push(template(&error, context));
                None
            }
        }
    }

    fn page(
        &mut self,
        root: &Dir,
        engine: &Arc<crate::template::Engine>,
        config: &Config,
        page: &Page,
        name: &str,
    ) {
        let mut sources = BTreeMap::new();
        let mut files = BTreeMap::new();
        let mut complete = true;
        for (id, module) in config.templates.iter().chain(&page.modules) {
            // Every declared module has a path, read or not, so an import of
            // an unreadable one still points at it (and its read error).
            files.insert(id.clone(), module_path(module));
            match self.module(root, module) {
                Some(source) => {
                    sources.insert(id.clone(), source);
                }
                None => complete = false,
            }
        }
        let data = self.json(root, &page.data, "page data");
        let bindings = match &page.bindings {
            Some(path) => self.json(root, path, "page bindings"),
            None => Some(json!({})),
        };
        let data = data.filter(|data| match engine.validate_data(data) {
            Ok(()) => true,
            Err(error) => {
                let mut finding = Finding::from_template(&error, None, Some(&page.data));
                let schema = engine.data_schema();
                let at = match first_mismatch(&schema, &schema, data, String::new()) {
                    Some(pointer) if !pointer.is_empty() => format!(" at `{pointer}`"),
                    _ => String::new(),
                };
                finding.message = format!(
                    "{}{at} (page data does not match data type `{}`)",
                    finding.message, config.data_type
                );
                self.push(finding);
                false
            }
        });
        self.record_imports(engine, &sources, &files);
        let locate = |error: &crate::template::BundleDiagnostic| {
            let id = error.module.as_deref().unwrap_or_default();
            match files.get(id) {
                Some((path, markdown)) => {
                    let source = if *markdown { None } else { sources.get(id) };
                    Finding::from_template(
                        &error.diagnostic,
                        source.map(String::as_str),
                        Some(path),
                    )
                }
                None => {
                    let mut finding = Finding::from_template(&error.diagnostic, None, Some(name));
                    finding.message = format!(
                        "{} (page `{}`, template `{}`)",
                        finding.message, page.route, page.template
                    );
                    finding
                }
            }
        };
        // An unreadable module (already reported) leaves the bundle
        // incomplete: skip only the page's compile and render.
        let compiled = complete.then(|| engine.compile_bundle(&page.template, &sources));
        let finding = match &compiled {
            Some(Err(error)) => Some(locate(error)),
            Some(Ok(plan)) => match (data, bindings) {
                (Some(data), Some(bindings)) => {
                    plan.render(&data, &bindings).err().map(|e| locate(&e))
                }
                _ => None,
            },
            None => None,
        };
        if let Some(finding) = finding {
            self.push(finding);
        }
        let reached: BTreeSet<String> = match &compiled {
            Some(Ok(plan)) => plan.module_ids().map(Into::into).collect(),
            _ => BTreeSet::new(),
        };
        let paths = |ids: &mut dyn Iterator<Item = &String>| -> Vec<String> {
            ids.filter_map(|id| files.get(id).map(|(path, _)| path.clone()))
                .collect()
        };
        let mut done = paths(&mut reached.iter());
        // A page module this page's entry does not import is still compiled,
        // with the page's other modules, so a broken one never passes.
        for id in page.modules.keys().filter(|id| !reached.contains(*id)) {
            if !sources.contains_key(id) {
                continue;
            }
            match engine.check_module(id, &sources) {
                Ok(()) => done.extend(paths(&mut std::iter::once(id))),
                Err(error) if !(missing_import(&error) && !complete) => {
                    self.push(locate(&error));
                }
                Err(_) => {}
            }
        }
        self.out.compiled.extend(done);
        self.reached.extend(
            reached
                .into_iter()
                .filter(|id| !page.modules.contains_key(id)),
        );
    }

    /// Compile every shared template no page reaches, standalone with the
    /// manifest's types: a template the manifest names is checked even when
    /// it is unused.
    fn unreached(
        &mut self,
        root: &Dir,
        engine: &Arc<crate::template::Engine>,
        config: &Config,
        name: &str,
    ) {
        let mut sources = BTreeMap::new();
        let mut files = BTreeMap::new();
        let mut complete = true;
        for (id, module) in &config.templates {
            // An unreadable module is reported where it is read; skip only it.
            match self.module(root, module) {
                Some(source) => {
                    sources.insert(id.clone(), source);
                    files.insert(id.clone(), module_path(module));
                }
                None => complete = false,
            }
        }
        // A shared template's imports resolve to shared modules, or to the
        // modules pages supply; record them even when no page uses it.
        let mut declared = files.clone();
        for (id, module) in config
            .templates
            .iter()
            .chain(config.pages.iter().flat_map(|page| &page.modules))
        {
            declared
                .entry(id.clone())
                .or_insert_with(|| module_path(module));
        }
        self.record_imports(engine, &sources, &declared);
        let unreached: Vec<&String> = config
            .templates
            .keys()
            .filter(|id| !self.reached.contains(*id) && sources.contains_key(*id))
            .collect();
        for id in unreached {
            let Some((error, sources, files)) =
                self.unreached_failure(root, engine, config, id, &sources, &files)
            else {
                if let Some((path, _)) = files.get(id) {
                    self.out.compiled.insert(path.clone());
                }
                continue;
            };
            // A module importing an unreadable one cannot be checked; that
            // module's read error is already reported.
            if !complete && missing_import(&error) {
                continue;
            }
            let module = error.module.as_deref().unwrap_or(id);
            let finding = match files.get(module) {
                Some((path, markdown)) => {
                    let source = if *markdown { None } else { sources.get(module) };
                    Finding::from_template(
                        &error.diagnostic,
                        source.map(String::as_str),
                        Some(path),
                    )
                }
                None => {
                    let mut finding = Finding::from_template(&error.diagnostic, None, Some(name));
                    finding.message = format!("{} (template `{id}`)", finding.message);
                    finding
                }
            };
            self.push(finding);
        }
    }
}

impl Checker {
    /// Record, for each read module in `sources`, the paths of the modules
    /// it imports, resolved through `files` (module id to declared path).
    /// An import of a module that could not be read is recorded too, so a
    /// single-file check keeps that module's read error.
    fn record_imports(
        &mut self,
        engine: &crate::template::Engine,
        sources: &BTreeMap<String, String>,
        files: &BTreeMap<String, (String, bool)>,
    ) {
        for (id, source) in sources {
            let (Some((path, _)), Some(targets)) = (files.get(id), engine.module_imports(source))
            else {
                continue;
            };
            let imported = self.out.imports.entry(path.clone()).or_default();
            imported.extend(
                targets
                    .iter()
                    .filter_map(|t| files.get(t).map(|f| f.0.clone())),
            );
        }
    }

    /// Compile unreached shared template `id`: `None` if it compiles, else
    /// the error with the module set it was found in. A shared template may
    /// import a module that pages supply in their `modules`, so when the
    /// shared set lacks an import, it is compiled within each such page's
    /// module set, as that page's bundle would.
    fn unreached_failure(
        &mut self,
        root: &Dir,
        engine: &Arc<crate::template::Engine>,
        config: &Config,
        id: &str,
        sources: &BTreeMap<String, String>,
        files: &BTreeMap<String, (String, bool)>,
    ) -> Option<ModuleFailure> {
        let error = engine.check_module(id, sources).err()?;
        if !missing_import(&error) {
            return Some((error, sources.clone(), files.clone()));
        }
        for page in config.pages.iter().filter(|page| !page.modules.is_empty()) {
            let (mut page_sources, mut page_files) = (sources.clone(), files.clone());
            for (module_id, module) in &page.modules {
                if let Some(source) = self.module(root, module) {
                    page_sources.insert(module_id.clone(), source);
                    page_files.insert(module_id.clone(), module_path(module));
                }
            }
            match engine.check_module(id, &page_sources) {
                Ok(()) => return None,
                Err(found) if !missing_import(&found) => {
                    return Some((found, page_sources, page_files));
                }
                Err(_) => {}
            }
        }
        Some((error, sources.clone(), files.clone()))
    }
}

/// A module's compile error, with the module sources and files it was
/// compiled with (to locate the error).
type ModuleFailure = (
    crate::template::BundleDiagnostic,
    BTreeMap<String, String>,
    BTreeMap<String, (String, bool)>,
);

/// Whether a bundle error is an import of a module missing from `sources`.
fn missing_import(error: &crate::template::BundleDiagnostic) -> bool {
    error.diagnostic.code == "unknown_module"
}

/// Module paths a manifest names, read from JSON that does not match the
/// manifest schema.
fn declared_modules(manifest: &Value) -> Vec<String> {
    let path = |module: &Value| match module {
        Value::String(path) => Some(path.clone()),
        Value::Object(fields) => fields.get("markdown")?.as_str().map(Into::into),
        _ => None,
    };
    let mut paths: Vec<String> = manifest
        .get("templates")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|t| t.values())
        .filter_map(path)
        .collect();
    for page in manifest
        .get("pages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(modules) = page.get("modules").and_then(Value::as_object) {
            paths.extend(modules.values().filter_map(path));
        }
    }
    paths
}

fn module_path(module: &Module) -> (String, bool) {
    match module {
        Module::Source(path) => (path.clone(), false),
        Module::Markdown(md) => (md.markdown.clone(), true),
    }
}

/// Stands for a key that comes from the data (a `map<…>` key or an unknown
/// field) in a [`first_mismatch`] pointer, so the pointer never repeats it.
const DATA_KEY: &str = "*";

/// JSON Pointer to the first value in `value` that does not fit the
/// engine-exported data schema `node`, or `None` if it fits. It follows the
/// engine's order (`schema::validate`): unknown fields first, then each
/// field in name order, missing or with a wrong value.
///
/// Diagnostics never contain render data, so only names from the schema
/// (record fields) and array indexes appear as they are; a key taken from
/// the data is written as [`DATA_KEY`].
fn first_mismatch(root: &Value, node: &Value, value: &Value, at: String) -> Option<String> {
    let child = |key: &str| format!("{at}/{}", key.replace('~', "~0").replace('/', "~1"));
    let data_key = || format!("{at}/{DATA_KEY}");
    if let Some(name) = node
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        return first_mismatch(root, root.get("$defs")?.get(name)?, value, at);
    }
    if let Some(variants) = node.get("anyOf").and_then(Value::as_array) {
        if value.is_null() {
            return None;
        }
        return first_mismatch(root, variants.first()?, value, at);
    }
    let fits = match node.get("type").and_then(Value::as_str)? {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "array" => {
            let items = node.get("items")?;
            let Some(values) = value.as_array() else {
                return Some(at);
            };
            return values
                .iter()
                .enumerate()
                .find_map(|(i, v)| first_mismatch(root, items, v, format!("{at}/{i}")));
        }
        "object" => {
            let Some(map) = value.as_object() else {
                return Some(at);
            };
            let Some(properties) = node.get("properties").and_then(Value::as_object) else {
                let inner = node.get("additionalProperties")?;
                return map
                    .values()
                    .find_map(|v| first_mismatch(root, inner, v, data_key()));
            };
            if map.keys().any(|k| !properties.contains_key(k)) {
                return Some(data_key());
            }
            let required: BTreeSet<&str> = node
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            // Fields in name order, stopping at the first missing or wrong
            // one, as the engine validates a record.
            let mut fields: Vec<&String> = properties.keys().collect();
            fields.sort();
            return fields.into_iter().find_map(|name| match map.get(name) {
                Some(v) => first_mismatch(root, &properties[name], v, child(name)),
                None if required.contains(name.as_str()) => Some(child(name)),
                None => None,
            });
        }
        _ => true,
    };
    (!fits).then_some(at)
}

fn json_finding(error: &serde_json::Error, source: &[u8], path: &str, what: &str) -> Finding {
    let code = if error.is_data() {
        "FOX-K0003"
    } else {
        "FOX-K0002"
    };
    let (line, bytes) = (error.line(), error.column());
    // serde_json counts columns in bytes; spans count characters.
    let column = source
        .split(|byte| *byte == b'\n')
        .nth(line.saturating_sub(1))
        .map_or(bytes, |text| {
            String::from_utf8_lossy(&text[..bytes.min(text.len())])
                .chars()
                .count()
        });
    let text = error.to_string();
    let suffix = format!(" at line {line} column {bytes}");
    let message = match text.strip_suffix(&suffix) {
        Some(text) if line > 0 => format!("{what}: {text} at line {line} column {column}"),
        _ => format!("{what}: {text}"),
    };
    Finding::new(code, message)
        .in_file(path)
        .at(crate::diagnostics::Span::point(line, column))
}

#[cfg(test)]
mod tests {
    use super::BuildLock;

    /// A build's lock is released when the build ends even if another
    /// descriptor for the same open file is still alive, as in a child
    /// process forked by another thread that has not yet called `exec`.
    #[test]
    fn the_build_lock_is_released_while_an_inherited_descriptor_lives() {
        let path = std::env::temp_dir().join(format!("fox-build-lock-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .unwrap();
        file.try_lock().unwrap();
        // Shares the open file description, like an inherited descriptor.
        let inherited = file.try_clone().unwrap();
        drop(BuildLock(file));
        let next = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let result = next.try_lock();
        drop(inherited);
        std::fs::remove_file(&path).unwrap();
        result.unwrap();
    }
}

#[cfg(test)]
mod digest_tests {
    #[test]
    fn digest_is_lowercase_sha256_hex() {
        assert_eq!(
            super::digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
