//! Finding guidance files and the workspace facts they are checked against.
//!
//! Everything here reads through [`FileSystem`], so a native run, a wasm guest
//! and an in-memory test all walk the same code. The walk is bounded: a
//! workspace with more entries than [`GatherLimits::max_entries`] is checked as
//! far as the walk got, and the report says nothing about the rest rather than
//! taking minutes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_skills::roots::WORKSPACE_ROOTS;
use trogonai_harness_skills::{
    DEFAULT_SKILL_RESOURCE, SkillDiagnosticCause, skill_file_refusal, skill_file_verdict, workspace_skill_file_source,
};

use crate::check::{Options, Report, lint, probes};
use crate::constants::{ALWAYS_IGNORED, MISE_CONFIGS, MISE_TASK_DIRS};
use crate::facts::{
    DuplicateSkill, Known, PackageManager, WorkspaceFacts, cargo_package_name, cargo_workspace_members, gitignore_roots,
    mise_config_tasks, mise_file_task_name, package_scripts,
};
use crate::scan::{Document, DocumentKind, Reference, Runner};

/// How far a lint run walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatherLimits {
    /// Directory levels below the root.
    pub max_depth: usize,
    /// Directory entries looked at, in total.
    pub max_entries: usize,
}

impl Default for GatherLimits {
    fn default() -> Self {
        Self {
            max_depth: 12,
            max_entries: 50_000,
        }
    }
}

/// Why a lint run could not start.
#[derive(Debug, thiserror::Error)]
pub enum GatherError {
    /// The workspace root could not be listed.
    #[error("cannot list the workspace root: {0}")]
    RootUnreadable(FsError),
    /// A path given to lint is not inside the workspace.
    #[error("{} is not inside the workspace", .0.display())]
    OutsideWorkspace(PathBuf),
    /// A path given to lint could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Unreadable {
        /// The path.
        path: PathBuf,
        /// What the host said.
        source: FsError,
    },
}

/// Finds the guidance files under `root` (or reads `explicit` ones) and lints them.
///
/// `explicit` paths may be files or directories, absolute or relative to
/// `root`. When it is empty, every `AGENTS.md` and `CLAUDE.md` in the workspace
/// and every workspace skill is checked.
///
/// # Errors
///
/// When the root cannot be listed or an explicit path cannot be read.
pub async fn lint_workspace(
    fs: &dyn FileSystem,
    root: &Path,
    explicit: &[PathBuf],
    options: Options,
    limits: GatherLimits,
) -> Result<Report, GatherError> {
    let (documents, facts) = gather(fs, root, explicit, limits).await?;
    Ok(lint(&documents, &facts, options))
}

/// The documents to lint and the facts to lint them against.
///
/// # Errors
///
/// When the root cannot be listed or an explicit path cannot be read.
pub async fn gather(
    fs: &dyn FileSystem,
    root: &Path,
    explicit: &[PathBuf],
    limits: GatherLimits,
) -> Result<(Vec<Document>, WorkspaceFacts), GatherError> {
    let mut facts = WorkspaceFacts::default();
    if let Ok(text) = fs.read_to_string(&root.join(".gitignore")).await {
        facts.ignored_names = gitignore_roots(&text);
    }
    facts.ignored_names.extend(ALWAYS_IGNORED.map(str::to_owned));

    // What the skill loader reads, in the order it lists it. The lint's skill
    // set is this set, whether or not a directory was named.
    let catalog = loader_skill_files(fs, root).await;
    let mut walker = Walker::new(fs, root, &facts.ignored_names, limits);
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    // The default run walks the whole tree once; its file list also says
    // where the package manifests are, so they need no second walk.
    let mut tree: Option<Vec<PathBuf>> = None;
    if explicit.is_empty() {
        let all = walker
            .files_under(Path::new(""))
            .await
            .map_err(GatherError::RootUnreadable)?;
        files.extend(all.iter().filter(|p| is_guidance(p, false)).cloned());
        tree = Some(all);
        files.extend(catalog.iter().cloned());
    } else {
        for path in explicit {
            let relative = relative_to(root, path).ok_or_else(|| GatherError::OutsideWorkspace(path.clone()))?;
            let unreadable = |source| GatherError::Unreadable {
                path: path.clone(),
                source,
            };
            let meta = fs.metadata(&root.join(&relative)).await.map_err(unreadable)?;
            if meta.is_dir {
                let found = walker.files_under(&relative).await.map_err(unreadable)?;
                files.extend(found.into_iter().filter(|p| is_guidance(p, true)));
            } else {
                files.insert(relative);
            }
        }
    }

    let mut documents = Vec::new();
    for relative in files {
        let kind = DocumentKind::from_file_name(&file_name(&relative));
        // A `SKILL.md` the loader never opens has no loader verdict.
        let refused = match kind {
            DocumentKind::Skill if workspace_skill_file_source(&relative).is_some() => {
                skill_refusal(fs, root, &relative).await
            }
            _ => None,
        };
        let bytes = match (fs.read(&root.join(&relative)).await, refused) {
            (Ok(bytes), _) => bytes,
            // A skill the loader refuses is still reported when its body
            // cannot be read, such as a `SKILL.md` link to nothing.
            (Err(_), Some(_)) => Vec::new(),
            (Err(source), None) => {
                return Err(GatherError::Unreadable {
                    path: relative.clone(),
                    source,
                });
            }
        };
        if let Some(cause) = refused {
            facts.skipped_skills.insert(relative.clone(), cause);
        }
        documents.push(Document::from_bytes(relative, kind, bytes));
    }

    facts.duplicate_skills = duplicate_skills(fs, root, &catalog).await;

    for probe in probes(&documents) {
        let exists = fs.entry_exists(&root.join(&probe)).await.unwrap_or(false);
        if exists {
            facts.existing.insert(probe);
        } else {
            facts.missing.insert(probe);
        }
    }

    let (mut package, mut mise, mut cargo) = (false, false, false);
    for reference in documents.iter().flat_map(|d| &d.references) {
        match reference {
            Reference::Task {
                runner: Runner::Package(_),
                ..
            } => package = true,
            Reference::Task {
                runner: Runner::Mise, ..
            } => mise = true,
            Reference::CargoPackage { .. } => cargo = true,
            _ => {}
        }
    }
    if package {
        let tree = match tree {
            Some(tree) => tree,
            None => Walker::new(fs, root, &facts.ignored_names, limits)
                .files_under(Path::new(""))
                .await
                .unwrap_or_default(),
        };
        for manifest in tree.iter().filter(|p| file_name(p) == "package.json") {
            if let Ok(text) = fs.read_to_string(&root.join(manifest)).await {
                let dir = manifest.parent().unwrap_or(Path::new("")).to_path_buf();
                facts.package_scripts.insert(dir, package_scripts(&text));
            }
        }
    }
    if mise {
        let mut walker = Walker::new(fs, root, &facts.ignored_names, limits);
        facts.mise_tasks = mise_facts(fs, root, &mut walker).await;
    }
    if cargo {
        facts.cargo_packages = cargo_facts(fs, root).await;
    }
    for manager in PackageManager::ALL {
        for lockfile in manager.lockfiles() {
            if fs.entry_exists(&root.join(lockfile)).await.unwrap_or(false) {
                facts.lockfiles.insert(manager, (*lockfile).to_owned());
            }
        }
    }
    Ok((documents, facts))
}

/// `path` relative to `root`, accepting either form.
fn relative_to(root: &Path, path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        path.strip_prefix(root).ok().map(Path::to_path_buf)
    } else {
        Some(path.to_path_buf())
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether a walked file is one to lint. Skills are found from their roots,
/// so a walk counts a `SKILL.md` only when a directory was named outright, and
/// then only one the loader would read.
fn is_guidance(path: &Path, skills: bool) -> bool {
    match DocumentKind::from_file_name(&file_name(path)) {
        DocumentKind::Instructions | DocumentKind::ForeignInstructions => true,
        DocumentKind::Skill => skills && workspace_skill_file_source(path).is_some(),
        DocumentKind::Other => false,
    }
}

/// One bounded walk budget, shared by every walk it is asked for.
struct Walker<'a> {
    fs: &'a dyn FileSystem,
    root: &'a Path,
    skipped: &'a BTreeSet<String>,
    max_depth: usize,
    budget: usize,
}

impl<'a> Walker<'a> {
    fn new(fs: &'a dyn FileSystem, root: &'a Path, skipped: &'a BTreeSet<String>, limits: GatherLimits) -> Self {
        Self {
            fs,
            root,
            skipped,
            max_depth: limits.max_depth,
            budget: limits.max_entries,
        }
    }

    /// Every file under `start`, relative to the root, in sorted order per
    /// directory. Hidden and ignored names are passed over without a
    /// `metadata` call: nothing a lint reads lives there except skills,
    /// which are found from their roots, and a named `start` is entered even
    /// when it is hidden.
    ///
    /// # Errors
    ///
    /// Only when `start` itself cannot be listed; a subdirectory that cannot
    /// be is skipped.
    async fn files_under(&mut self, start: &Path) -> Result<Vec<PathBuf>, FsError> {
        let mut out = Vec::new();
        let mut entries = self.fs.read_dir(&self.root.join(start)).await?;
        // An explicit stack keeps the walk iterative: async recursion would
        // need boxing, and depth is bounded anyway.
        let mut stack: Vec<(PathBuf, usize)> = Vec::new();
        let mut dir = start.to_path_buf();
        let mut depth = 0;
        loop {
            entries.sort();
            for entry in entries {
                if self.budget == 0 {
                    return Ok(out);
                }
                self.budget -= 1;
                let name = file_name(&entry);
                if name.is_empty() || name.starts_with('.') || self.skipped.contains(&name) {
                    continue;
                }
                match self.fs.metadata(&entry).await {
                    Ok(meta) if meta.is_dir && depth < self.max_depth => {
                        stack.push((dir.join(&name), depth + 1));
                    }
                    Ok(meta) if meta.is_file => out.push(dir.join(&name)),
                    _ => {}
                }
            }
            let Some((next, next_depth)) = stack.pop() else {
                return Ok(out);
            };
            entries = self.fs.read_dir(&self.root.join(&next)).await.unwrap_or_default();
            dir = next;
            depth = next_depth;
        }
    }
}

/// `<skill root>/<skill>/SKILL.md` for every skill directly under a workspace
/// skill root, in the order the loader lists them: root order, then skill
/// directory name.
async fn loader_skill_files(fs: &dyn FileSystem, root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for spec in WORKSPACE_ROOTS {
        let skill_root = spec.path.as_path();
        let Ok(mut entries) = fs.read_dir(&root.join(skill_root)).await else {
            continue;
        };
        entries.sort();
        for entry in entries {
            let Some(name) = entry.file_name() else {
                continue;
            };
            let relative = skill_root.join(name).join(DEFAULT_SKILL_RESOURCE);
            if fs.entry_exists(&root.join(&relative)).await.unwrap_or(false) {
                found.push(relative);
            }
        }
    }
    found
}

/// The skills among `catalog` whose name another skill there also has.
///
/// The loader advertises every skill it accepts, and only collapses two
/// candidates that are the same directory reached by two links, as
/// `.claude/skills` is often a link to `.agents/skills`. This does the same,
/// so a linked root is not a duplicate of itself.
async fn duplicate_skills(fs: &dyn FileSystem, root: &Path, catalog: &[PathBuf]) -> BTreeMap<PathBuf, DuplicateSkill> {
    let mut seen_directories: BTreeSet<PathBuf> = BTreeSet::new();
    let mut by_name: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for relative in catalog {
        let directory = relative.parent().unwrap_or(Path::new(""));
        let fallback_name = file_name(directory);
        let Some(Ok(name)) = skill_file_verdict(fs, &root.join(relative), &fallback_name).await else {
            continue;
        };
        let same_directory = match fs.canonicalize(&root.join(directory)).await {
            Ok(canonical) => !seen_directories.insert(canonical),
            Err(_) => false,
        };
        if same_directory {
            continue;
        }
        by_name.entry(name.as_str().to_owned()).or_default().push(relative.clone());
    }
    let mut out = BTreeMap::new();
    for (name, paths) in by_name {
        if paths.len() < 2 {
            continue;
        }
        for path in &paths {
            let others = paths.iter().filter(|p| *p != path).cloned().collect();
            out.insert(
                path.clone(),
                DuplicateSkill {
                    name: name.clone(),
                    others,
                },
            );
        }
    }
    out
}

/// Why the skill loader would skip the `SKILL.md` at `relative`, judged from
/// the entry itself before its body is read.
async fn skill_refusal(fs: &dyn FileSystem, root: &Path, relative: &Path) -> Option<SkillDiagnosticCause> {
    let fallback_name = file_name(relative.parent().unwrap_or(Path::new("")));
    skill_file_refusal(fs, &root.join(relative), &fallback_name).await
}

/// Every mise task the root defines, inline or as a file. Unknown when there
/// is no mise config at all, or one that pulls tasks in from elsewhere.
async fn mise_facts(fs: &dyn FileSystem, root: &Path, walker: &mut Walker<'_>) -> Known {
    let mut names = BTreeSet::new();
    let mut any = false;
    for config in MISE_CONFIGS {
        let Ok(text) = fs.read_to_string(&root.join(config)).await else {
            continue;
        };
        any = true;
        match mise_config_tasks(&text) {
            Known::Names(found) => names.extend(found),
            Known::Unknown => return Known::Unknown,
        }
    }
    for dir in MISE_TASK_DIRS {
        let Ok(found) = walker.files_under(Path::new(dir)).await else {
            continue;
        };
        any = true;
        names.extend(
            found
                .iter()
                .filter_map(|p| p.strip_prefix(dir).ok().and_then(mise_file_task_name)),
        );
    }
    if any { Known::Names(names) } else { Known::Unknown }
}

/// Every package name in the root Cargo workspace.
async fn cargo_facts(fs: &dyn FileSystem, root: &Path) -> Known {
    let Ok(manifest) = fs.read_to_string(&root.join("Cargo.toml")).await else {
        return Known::Unknown;
    };
    let mut names = BTreeSet::new();
    if let Some(name) = cargo_package_name(&manifest) {
        names.insert(name);
    }
    let Some(members) = cargo_workspace_members(&manifest) else {
        return Known::Names(names);
    };
    let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for member in members {
        dirs.extend(expand_member(fs, root, &member).await);
    }
    for dir in &dirs {
        match fs.read_to_string(&root.join(dir).join("Cargo.toml")).await {
            Ok(text) => {
                if let Some(name) = cargo_package_name(&text) {
                    names.insert(name);
                }
            }
            // A member that cannot be read could hold any name, so nothing can
            // be called missing.
            Err(_) => return Known::Unknown,
        }
    }
    Known::Names(names)
}

/// The directories a workspace `members` entry names. Only `*` within a
/// segment is a wildcard, which is all Cargo manifests use in practice.
async fn expand_member(fs: &dyn FileSystem, root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut current = vec![PathBuf::new()];
    for segment in pattern.split('/').filter(|s| !s.is_empty() && *s != ".") {
        let mut next = Vec::new();
        for base in &current {
            if !segment.contains('*') {
                next.push(base.join(segment));
                continue;
            }
            let Ok(mut entries) = fs.read_dir(&root.join(base)).await else {
                continue;
            };
            entries.sort();
            for entry in entries {
                let Some(name) = entry.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                if wildcard(segment, &name) && fs.metadata(&entry).await.is_ok_and(|m| m.is_dir) {
                    next.push(base.join(name));
                }
            }
        }
        current = next;
    }
    current
}

/// `*` matches any run of characters; everything else matches itself.
fn wildcard(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = name;
    for (index, part) in parts.iter().enumerate() {
        if index == 0 {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
        } else if index == parts.len() - 1 {
            return rest.ends_with(part);
        } else if let Some(at) = rest.find(part) {
            rest = &rest[at + part.len()..];
        } else {
            return false;
        }
    }
    rest.is_empty()
}

#[cfg(test)]
#[path = "gather_tests.rs"]
mod tests;
