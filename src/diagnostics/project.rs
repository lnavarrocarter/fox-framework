//! `fox check`: find a project's checkable files and check them.

use super::{CheckRun, Diagnostic, Report};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 32;
const MANIFEST: &str = "fox.site.json";

/// The files `fox check` found in a project.
///
/// Discovery walks the directory tree and skips hidden entries, `target` and
/// `node_modules`. Symbolic links that resolve inside the project are
/// followed (each real directory and file is visited once, under its real
/// path, so link loops end); broken links and links that leave the project
/// are reported (`FOX-P0005` for a `fox.site.json`, else `FOX-P0006`).
#[derive(Clone, Debug)]
pub struct Project {
    root: PathBuf,
    manifests: Vec<String>,
    templates: Vec<String>,
    diagnostics: Vec<Diagnostic>,
    /// Paths of reported entries known not to be directories (nor links to
    /// one), so nothing can be hidden under them.
    leaves: BTreeSet<String>,
    /// Discovered from one `.fox` file: check it through the nearest
    /// enclosing `fox.site.json` that references it.
    single: bool,
    /// The directory above which no enclosing `fox.site.json` is looked
    /// for (see [`check_project_within`]); `None` searches up to a
    /// repository root or the filesystem root.
    boundary: Option<PathBuf>,
}

impl Project {
    /// Discover a project at `path`: a directory, a `fox.site.json` or a
    /// `.fox` file. Fails only if `path` itself cannot be read or is another
    /// kind of file; problems below it become diagnostics.
    pub fn discover(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let metadata = fs::metadata(path)?;
        let mut project = Self {
            root: path.to_path_buf(),
            manifests: Vec::new(),
            templates: Vec::new(),
            diagnostics: Vec::new(),
            leaves: BTreeSet::new(),
            single: false,
            boundary: None,
        };
        if metadata.is_file() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            project.root = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_path_buf();
            if name == MANIFEST {
                project.manifests.push(name.into());
            } else if name.ends_with(".fox") {
                project.templates.push(name.into());
                project.single = true;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a directory, a fox.site.json or a .fox file",
                ));
            }
            return Ok(project);
        }
        let real = fs::canonicalize(path)?;
        let mut walk = Walk {
            visited: BTreeSet::from([real.clone()]),
            real,
            entries: 0,
        };
        project.walk(Path::new(""), 0, &mut walk);
        project.manifests.sort();
        project.manifests.dedup();
        project.templates.sort();
        project.templates.dedup();
        project.classify();
        Ok(project)
    }

    /// Once every manifest is known, a non-UTF-8 name (`FOX-P0008`) stays an
    /// error where it can hide something a site needs: a directory (or an
    /// entry that may be one), anything inside a site's directory tree, or
    /// a name like a `.fox` file or a `fox.site.json`. Only a file outside
    /// every site becomes a warning (`FOX-P0011`). An unreadable path
    /// (`FOX-P0003`) is always a directory or an entry of unknown kind, so
    /// it stays an error: whatever is under it was not checked.
    fn classify(&mut self) {
        let sites: Vec<String> = self
            .manifests
            .iter()
            .map(|m| {
                m.rsplit_once('/')
                    .map_or(String::new(), |(dir, _)| dir.to_owned())
            })
            .collect();
        let in_site = |path: &str| {
            sites.iter().any(|dir| {
                dir.is_empty()
                    || path == dir
                    || path
                        .strip_prefix(dir.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            })
        };
        let named = |path: &str| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name.ends_with(".fox") || name == MANIFEST
        };
        for diagnostic in &mut self.diagnostics {
            let path = diagnostic.file.clone().unwrap_or_default();
            if diagnostic.code != "FOX-P0008"
                || !self.leaves.contains(&path)
                || in_site(&path)
                || named(&path)
            {
                continue;
            }
            *diagnostic = Diagnostic::new("FOX-P0011", diagnostic.message.clone()).in_file(path);
        }
    }

    fn walk(&mut self, relative: &Path, depth: usize, walk: &mut Walk) {
        let directory = self.root.join(relative);
        let listing = match fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) => {
                self.unreadable(relative, &error);
                return;
            }
        };
        let mut children = Vec::new();
        for entry in listing {
            match entry {
                Ok(entry) => children.push(entry),
                Err(error) => self.unreadable(relative, &error),
            }
        }
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            walk.entries += 1;
            if walk.entries > MAX_ENTRIES {
                self.limit(relative);
                return;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                // Manifests name files in UTF-8, so nothing here can be
                // checked or built; report it with a lossy name.
                let shown = display(&relative.join(entry.file_name()));
                if !shown.rsplit('/').next().is_some_and(|n| n.starts_with('.')) {
                    // A broken link hides nothing; an entry of unknown kind
                    // may be a directory.
                    let leaf = match entry.file_type() {
                        Ok(kind) if kind.is_symlink() => {
                            fs::metadata(entry.path()).map_or(true, |m| !m.is_dir())
                        }
                        Ok(kind) => !kind.is_dir(),
                        Err(_) => false,
                    };
                    if leaf {
                        self.leaves.insert(shown.clone());
                    }
                    self.diagnostics.push(
                        Diagnostic::new(
                            "FOX-P0008",
                            format!("`{shown}` was not checked: its name is not UTF-8"),
                        )
                        .in_file(shown),
                    );
                }
                continue;
            };
            if skipped(&name) {
                continue;
            }
            let child = relative.join(&name);
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    self.unreadable(&child, &error);
                    continue;
                }
            };
            if kind.is_symlink() {
                self.link(&child, &name, depth, walk);
            } else if kind.is_dir() {
                self.directory(&child, depth, walk);
            } else if kind.is_file() {
                self.file(&child, &name);
            }
        }
    }

    fn directory(&mut self, relative: &Path, depth: usize, walk: &mut Walk) {
        // A directory reached twice (through a link) is walked once.
        let real = walk.real.join(relative);
        if !walk.visited.insert(fs::canonicalize(&real).unwrap_or(real)) {
            return;
        }
        if depth + 1 >= MAX_DEPTH {
            self.limit(relative);
        } else {
            self.walk(relative, depth + 1, walk);
        }
    }

    fn file(&mut self, relative: &Path, name: &str) {
        if name == MANIFEST {
            self.manifests.push(display(relative));
        } else if name.ends_with(".fox") {
            self.templates.push(display(relative));
        }
    }

    /// Follow a symbolic link that resolves inside the project, under its
    /// real path; report one that is broken or leaves the project, and every
    /// linked `fox.site.json`, which `fox site build` refuses.
    fn link(&mut self, relative: &Path, name: &str, depth: usize, walk: &mut Walk) {
        let target = fs::canonicalize(self.root.join(relative));
        if name == MANIFEST {
            // The build opens a manifest without following links, so the
            // check must not pass one through a link either.
            let shown = display(relative);
            let why = match &target {
                Ok(target) => format!("it is a link to `{}`", target.display()),
                Err(error) => format!("it is a broken link: {error}"),
            };
            self.diagnostics.push(
                Diagnostic::new(
                    "FOX-P0005",
                    format!("`{shown}` was not checked: {why}, and `fox site build` refuses links"),
                )
                .in_file(shown),
            );
            return;
        }
        let inside = target.as_ref().ok().and_then(|target| {
            let rest = target.strip_prefix(&walk.real).ok()?;
            Some((rest.to_path_buf(), fs::metadata(target).ok()?))
        });
        match inside {
            // The walk's skip rules apply to where a link leads: a link into
            // `node_modules`, `target` or a hidden directory is not followed.
            // A directory link is then skipped silently, as the directory
            // itself is (`public -> node_modules/pkg/dist`), unless it leads
            // straight to a site: that `fox.site.json` would go unchecked.
            Some((rest, metadata))
                if rest
                    .components()
                    .any(|part| part.as_os_str().to_str().is_none_or(skipped)) =>
            {
                let site = metadata.is_dir()
                    && target
                        .as_ref()
                        .is_ok_and(|target| target.join(MANIFEST).exists());
                if metadata.is_dir() && !site {
                    return;
                }
                let shown = display(relative);
                let code = if site { "FOX-P0007" } else { "FOX-P0006" };
                self.diagnostics.push(
                    Diagnostic::new(
                        code,
                        format!(
                            "`{shown}` was not followed: the link points into `{}`, which `fox check` skips",
                            display(&rest)
                        ),
                    )
                    .in_file(shown),
                );
            }
            // A linked directory is walked at its real path, as
            // `fox site build dir/fox.site.json` opens a manifest's
            // directory through links. Inside a site, the build opens files
            // and subdirectories without following links; `site::check`
            // reads them the same way and reports those.
            Some((rest, metadata)) if metadata.is_dir() => self.directory(&rest, depth, walk),
            // A linked template keeps the link's path, the one a manifest
            // beside it names.
            Some((_, metadata)) if metadata.is_file() => self.file(relative, name),
            Some(_) => {}
            None => {
                let shown = display(relative);
                // Whatever is behind a directory link that leaves the project
                // goes unchecked: an error. A file link is only a warning.
                let directory = target
                    .as_ref()
                    .is_ok_and(|target| fs::metadata(target).is_ok_and(|m| m.is_dir()));
                let why = match target {
                    Ok(target) => format!("points outside the project, to `{}`", target.display()),
                    Err(error) => format!("is broken: {error}"),
                };
                let code = if directory { "FOX-P0007" } else { "FOX-P0006" };
                self.diagnostics.push(
                    Diagnostic::new(code, format!("`{shown}` was not followed: the link {why}"))
                        .in_file(shown),
                );
            }
        }
    }

    fn unreadable(&mut self, path: &Path, error: &io::Error) {
        let shown = if path.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            display(path)
        };
        self.diagnostics.push(
            Diagnostic::new("FOX-P0003", format!("cannot read `{shown}`: {error}")).in_file(shown),
        );
    }

    fn limit(&mut self, path: &Path) {
        if !self.diagnostics.iter().any(|d| d.code == "FOX-P0004") {
            let shown = display(path);
            self.diagnostics.push(
                Diagnostic::new(
                    "FOX-P0004",
                    format!("stopped walking the project at `{shown}`"),
                )
                .in_file(shown),
            );
        }
    }

    /// The project directory every reported path is relative to.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `fox.site.json` files, relative to [`Project::root`], with `/` separators.
    pub fn manifests(&self) -> &[String] {
        &self.manifests
    }

    /// `.fox` files, relative to [`Project::root`], with `/` separators.
    pub fn templates(&self) -> &[String] {
        &self.templates
    }
}

/// Entries the walk never enters: hidden ones, `target` and `node_modules`.
fn skipped(name: &str) -> bool {
    name.starts_with('.') || name == "target" || name == "node_modules"
}

/// Walk state: the project's real path, every real directory visited (to end
/// link loops) and the entry count.
struct Walk {
    real: PathBuf,
    visited: BTreeSet<PathBuf>,
    entries: usize,
}

fn display(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// An additional project check, run after the built-in ones.
///
/// This is the extension point for checks that need more than files, such as
/// application-level checks from `fox inspect` (issue #144). A check appends
/// diagnostics with `file` relative to [`Project::root`] and returns how many
/// files it read; its [`Check::name`] appears in [`Report::checks`].
pub trait Check {
    /// Stable name, shown in the report's `checks`.
    fn name(&self) -> &'static str;
    /// Run the check, appending diagnostics; return the number of files read.
    fn run(&self, project: &Project, diagnostics: &mut Vec<Diagnostic>) -> usize;
}

/// Check a project with the built-in checks.
///
/// Built-in checks:
/// - `site-manifests`: every `fox.site.json` (see `site::check`, which needs
///   the `site` feature): manifest schema, records, every page's templates,
///   page data and bindings, an in-memory render and the publication rules.
/// - `templates`: `.fox` files no manifest references are reported as not
///   checked (`FOX-P0001`), because their types are registered in Rust.
pub fn check_project(path: impl AsRef<Path>) -> io::Result<Report> {
    check_project_with(path, &[])
}

/// Check a project with the built-in checks and `extra` checks.
pub fn check_project_with(path: impl AsRef<Path>, extra: &[&dyn Check]) -> io::Result<Report> {
    run_checks(Project::discover(path)?, extra)
}

/// Check a project with the built-in checks, reading nothing above `root`.
///
/// Like [`check_project`], except that the search for an enclosing
/// `fox.site.json` (for a `.fox` path, or templates no manifest below the
/// path covers) stops at `root` instead of at a repository root, so a
/// manifest above `root` is never read. `fox mcp` uses it with its project
/// root. `path` should be inside `root`. Each directory above `path` must
/// be inside `root` both as written (made absolute without resolving
/// links) and with its links resolved, so a directory that links out of
/// `root` ends the search.
pub fn check_project_within(path: impl AsRef<Path>, root: impl AsRef<Path>) -> io::Result<Report> {
    let mut project = Project::discover(path)?;
    project.boundary = Some(lexical_absolute(root.as_ref()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "the current directory is unknown")
    })?);
    run_checks(project, &[])
}

/// `path` made absolute against the current directory, with `.` and `..`
/// removed lexically (links are not resolved).
fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    let current = std::env::current_dir().ok()?;
    let mut absolute = PathBuf::new();
    for part in current.join(path).components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                absolute.pop();
            }
            part => absolute.push(part),
        }
    }
    Some(absolute)
}

fn run_checks(project: Project, extra: &[&dyn Check]) -> io::Result<Report> {
    let mut diagnostics = project.diagnostics.clone();
    let mut checks = Vec::new();
    let mut covered = BTreeSet::new();
    let mut files = 0;
    if !project.single {
        (covered, files) = site_manifests(&project, &mut diagnostics);
    }
    // A `.fox` path, and every template no manifest the walk found covers
    // (`site/pages/card.fox` in `fox check site/pages`, even with a site
    // nested below), is checked through the manifests above the checked
    // path, so the directory and `.fox` forms give the same result.
    let uncovered: Vec<&String> = project
        .templates
        .iter()
        .filter(|t| !covered.contains(*t))
        .collect();
    if !uncovered.is_empty() {
        let (enclosed, read) = enclosing_manifest(&project, uncovered, &mut diagnostics);
        covered.extend(enclosed);
        files += read;
    }
    if cfg!(feature = "site") {
        checks.push(CheckRun {
            name: "site-manifests".into(),
            files,
        });
    }
    let mut unchecked = 0;
    for template in &project.templates {
        if !covered.contains(template) {
            unchecked += 1;
            diagnostics.push(
                Diagnostic::new(
                    "FOX-P0001",
                    format!(
                        "`{template}` is not referenced by a fox.site.json, so it was not compiled"
                    ),
                )
                .in_file(template.clone()),
            );
        }
    }
    checks.push(CheckRun {
        name: "templates".into(),
        files: project.templates.len() - unchecked,
    });
    for check in extra {
        let files = check.run(&project, &mut diagnostics);
        checks.push(CheckRun {
            name: check.name().into(),
            files,
        });
    }
    Ok(Report::new(checks, diagnostics))
}

/// A `fox.site.json` above the checked path: its path, its path relative to
/// the project root (`../fox.site.json`), and the project root relative to
/// the manifest's directory (`pages`, or empty for the same directory).
#[cfg_attr(not(feature = "site"), allow(dead_code))]
struct Enclosing {
    manifest: PathBuf,
    shown: String,
    inner: String,
}

#[cfg_attr(not(feature = "site"), allow(dead_code))]
impl Enclosing {
    /// A path relative to the manifest's directory, as `fox check` shows
    /// it: relative to the project root.
    fn show(&self, path: &str) -> String {
        if self.inner.is_empty() {
            return path.to_owned();
        }
        if let Some(rest) = path
            .strip_prefix(self.inner.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return rest.to_owned();
        }
        let prefix = self.shown.strip_suffix(MANIFEST).unwrap_or_default();
        format!("{prefix}{path}")
    }

    /// A template path relative to the project root, made relative to the
    /// manifest's directory.
    fn relative(&self, template: &str) -> String {
        if self.inner.is_empty() {
            template.to_owned()
        } else {
            format!("{}/{template}", self.inner)
        }
    }
}

/// `fox.site.json` files above the project root, nearest first: from the
/// root itself for a `.fox` path, from its parent for a directory (the walk
/// already checked a manifest in it). The search stops at a repository root (a directory
/// with `.git`) or the filesystem root.
fn enclosing_manifests(project: &Project) -> Vec<Enclosing> {
    // The path as given, made absolute lexically: links are not resolved,
    // so a linked template is found beside its manifest and read without
    // following the link, as `fox site build` reads it.
    let Some(root) = lexical_absolute(&project.root) else {
        return Vec::new();
    };
    // The boundary with its links resolved: each directory is compared
    // with it after resolving its own, so a directory that is lexically
    // inside but links out (`root/a -> /elsewhere`) ends the search.
    let real_boundary = project
        .boundary
        .as_ref()
        .map(|boundary| fs::canonicalize(boundary).ok());
    let mut found = Vec::new();
    for (level, directory) in root.ancestors().enumerate() {
        if let Some(boundary) = &project.boundary
            && !directory.starts_with(boundary)
        {
            break;
        }
        if let Some(real_boundary) = &real_boundary {
            let inside = real_boundary.as_ref().is_some_and(|real_boundary| {
                fs::canonicalize(directory).is_ok_and(|real| real.starts_with(real_boundary))
            });
            if !inside {
                break;
            }
        }
        // A directory's own manifest was looked for by the walk; only the
        // lookup is skipped there, never the repository-root stop below.
        let manifest = directory.join(MANIFEST);
        if (project.single || level > 0) && manifest.exists() {
            found.push(Enclosing {
                manifest,
                shown: format!("{}{MANIFEST}", "../".repeat(level)),
                inner: root
                    .strip_prefix(directory)
                    .map(display)
                    .unwrap_or_default(),
            });
        }
        if directory.join(".git").exists() {
            break;
        }
    }
    found
}

/// Check `templates` (a `.fox` path, or the templates of a directory that
/// no manifest found by the walk covers, such as `site/pages/card.fox` in
/// `fox check site/pages`) through the nearest enclosing manifest that
/// references them, reporting only their diagnostics: so
/// `fox check site/pages` and `fox check site/pages/card.fox` agree. A
/// manifest that cannot be read well enough to tell fails the run with its
/// own errors. Returns the templates covered and the files read.
#[cfg(feature = "site")]
fn enclosing_manifest(
    project: &Project,
    templates: Vec<&String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> (BTreeSet<String>, usize) {
    let mut files = 0;
    let mut covered = BTreeSet::new();
    let mut remaining = templates;
    for enclosing in enclosing_manifests(project) {
        if remaining.is_empty() {
            break;
        }
        let result = crate::site::check(&enclosing.manifest);
        files += result.files;
        let shown = enclosing.shown.clone();
        if !result.templates_known {
            diagnostics.extend(
                result
                    .diagnostics
                    .into_iter()
                    .map(|d| d.in_file(shown.clone())),
            );
            covered.extend(remaining.into_iter().cloned());
            break;
        }
        // (template, its path relative to the manifest) for those it names.
        let (matched, rest): (Vec<_>, Vec<_>) = remaining
            .into_iter()
            .partition(|t| result.templates.contains(&enclosing.relative(t)));
        remaining = rest;
        if matched.is_empty() {
            continue;
        }
        // Each template and every module it imports, transitively.
        let closure_of = |relative: &str| {
            let mut closure = BTreeSet::from([relative.to_owned()]);
            let mut pending = vec![relative.to_owned()];
            while let Some(module) = pending.pop() {
                for imported in result.imports.get(&module).into_iter().flatten() {
                    if closure.insert(imported.clone()) {
                        pending.push(imported.clone());
                    }
                }
            }
            closure
        };
        let closures: Vec<(&String, String, BTreeSet<String>)> = matched
            .iter()
            .map(|t| {
                let relative = enclosing.relative(t);
                let closure = closure_of(&relative);
                (*t, relative, closure)
            })
            .collect();
        let in_any = |file: &str| closures.iter().any(|(_, _, c)| c.contains(file));
        let mut examined: Vec<bool> = closures
            .iter()
            .map(|(_, relative, _)| result.compiled.contains(relative))
            .collect();
        let mut manifest_errors = false;
        for diagnostic in result.diagnostics {
            // Everything except diagnostics about templates outside the
            // closures: the templates' and their imports' own, and manifest,
            // record, data and rule errors.
            let file = match diagnostic.file.as_deref() {
                Some(file) if result.templates.contains(file) && !in_any(file) => continue,
                Some(file) => enclosing.show(file),
                None => shown.clone(),
            };
            if diagnostic.severity == super::Severity::Error {
                match diagnostic.file.as_deref() {
                    Some(file) if in_any(file) => {
                        for (seen, (_, _, closure)) in examined.iter_mut().zip(&closures) {
                            *seen |= closure.contains(file);
                        }
                    }
                    Some(MANIFEST) | None => manifest_errors = true,
                    _ => {}
                }
            }
            diagnostics.push(diagnostic.in_file(file));
        }
        for ((template, _, _), seen) in closures.iter().zip(examined) {
            if !seen {
                let cause = if manifest_errors {
                    format!("errors in `{shown}` stopped the check first")
                } else {
                    "the errors reported with it stopped the check first".to_owned()
                };
                diagnostics.push(
                    Diagnostic::new(
                        "FOX-P0009",
                        format!("`{template}` was not compiled: {cause}"),
                    )
                    .in_file((*template).clone()),
                );
            }
            covered.insert((*template).clone());
        }
    }
    (covered, files)
}

/// Without the `site` feature an enclosing manifest cannot be checked: it
/// is an error (`FOX-P0002`), never a pass.
#[cfg(not(feature = "site"))]
fn enclosing_manifest(
    project: &Project,
    templates: Vec<&String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> (BTreeSet<String>, usize) {
    let Some(enclosing) = enclosing_manifests(project).into_iter().next() else {
        return (BTreeSet::new(), 0);
    };
    let shown = enclosing.shown;
    diagnostics.push(
        Diagnostic::new(
            "FOX-P0002",
            format!("`{shown}` was not checked: this build has no `site` feature"),
        )
        .in_file(shown),
    );
    (templates.into_iter().cloned().collect(), 0)
}

#[cfg(feature = "site")]
fn site_manifests(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
) -> (BTreeSet<String>, usize) {
    let mut covered = BTreeSet::new();
    let mut files = 0;
    for manifest in &project.manifests {
        let directory = manifest.rsplit_once('/').map(|(dir, _)| dir);
        let prefix = |path: &str| match directory {
            Some(dir) => format!("{dir}/{path}"),
            None => path.to_owned(),
        };
        let result = crate::site::check(project.root.join(manifest));
        files += result.files;
        covered.extend(result.templates.iter().map(|path| prefix(path)));
        if !result.templates_known {
            covered.extend(templates_under(project, directory));
        }
        diagnostics.extend(result.diagnostics.into_iter().map(|mut diagnostic| {
            diagnostic.file = diagnostic.file.as_deref().map(prefix);
            diagnostic
        }));
    }
    (covered, files)
}

#[cfg(not(feature = "site"))]
fn site_manifests(
    project: &Project,
    diagnostics: &mut Vec<Diagnostic>,
) -> (BTreeSet<String>, usize) {
    let mut covered = BTreeSet::new();
    for manifest in &project.manifests {
        diagnostics.push(
            Diagnostic::new(
                "FOX-P0002",
                format!("`{manifest}` was not checked: this build has no `site` feature"),
            )
            .in_file(manifest.clone()),
        );
        // Its templates are unchecked because of P0002, not unreferenced.
        let directory = manifest.rsplit_once('/').map(|(dir, _)| dir);
        covered.extend(templates_under(project, directory));
    }
    (covered, 0)
}

/// Templates in `directory` (relative to the root, `None` for the root) or
/// below it: the files a manifest there could reference.
fn templates_under<'a>(
    project: &'a Project,
    directory: Option<&'a str>,
) -> impl Iterator<Item = String> + 'a {
    project
        .templates
        .iter()
        .filter_map(move |template| match directory {
            None => Some(template.clone()),
            Some(dir) => template
                .strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'))
                .then(|| template.clone()),
        })
}

#[cfg(all(test, not(feature = "site")))]
mod tests {
    use super::*;
    use crate::diagnostics::Severity;

    /// Without the `site` feature a manifest is an error, never a pass, and
    /// its templates are unchecked rather than unreferenced.
    #[test]
    fn an_unchecked_manifest_is_an_error_that_covers_its_templates() {
        let root = std::env::temp_dir().join(format!("fox-p0002-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in [
            ("site/fox.site.json", "{}"),
            ("site/page.fox", "<p>a</p>"),
            ("site/parts/card.fox", "<p>b</p>"),
            ("sites/loose.fox", "<p>c</p>"),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let report = check_project(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let found: Vec<_> = report
            .diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.severity, d.file.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("FOX-P0002", Severity::Error, Some("site/fox.site.json")),
                ("FOX-P0001", Severity::Info, Some("sites/loose.fox")),
            ]
        );
        assert!(report.has_errors());
    }
}
