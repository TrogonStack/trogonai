//! Finding guidance files and the workspace facts they are checked against.
//!
//! Everything here goes through [`FileSystem`] and [`DirectoryTree`], so a
//! native run and an in-memory test walk the same code. The walk is bounded: a
//! workspace with more entries than [`GatherLimits::max_entries`], or deeper
//! than [`GatherLimits::max_depth`], is checked as far as the walk got rather
//! than taking minutes, and the report says where the walk stopped, as it does
//! for skill roots that hold more entries than that: a run that passes promises
//! to have checked every guidance file.
//!
//! Every file is read only when it resolves inside the workspace, or, for a
//! file under a skill root, inside a directory the skill loader lets linked
//! skills resolve into. That holds for named paths, walked files, listed
//! skills and the manifests facts are read from alike, and it is judged on the
//! file that was opened, so a link changed while lint runs cannot lead the read
//! outside those bounds. An `AGENTS.md` that is a link is read only when the agent's
//! instruction loader would follow it, which is judged on the opened file too.
//! The skill loader, which lint asks for skill verdicts, judges the files it
//! opens the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use trogonai_harness_host::fs::{FileSystem, FsError, contained_link_target};
use trogonai_harness_host::{DirectoryTree, FinalSymlinkPolicy, OpenedRegularFile};
use trogonai_harness_skills::roots::WORKSPACE_ROOTS;
use trogonai_harness_skills::{
    DEFAULT_SKILL_RESOURCE, RootPolicy, SkillDiagnosticCause, SkillDirectory, SkillHost, SymlinkAuthorities,
    canonical_path_has_read_authority, linked_candidate_refusal, load_visible_skills_with_authorities,
    skill_file_refusal, workspace_skill_file_source, workspace_skill_root_of,
};

use crate::check::{Options, Report, fold, lint, probes};
use crate::constants::{ALWAYS_IGNORED, MAX_LISTED_DUPLICATES, MISE_CONFIGS, MISE_TASK_DIRS, READ_CHUNK_BYTES};
use crate::facts::{
    DuplicateSkill, Known, PackageManager, SkillCatalogCut, Walk, WalkCut, WalkLimit, WorkspaceFacts,
    cargo_package_name, cargo_workspace_members, gitignore_roots, mise_config_tasks, mise_file_task_name,
    package_scripts,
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
/// and every workspace skill is checked. `authorities` are the directories the
/// skill loader lets linked skills resolve into, so lint reads the same skills
/// a run loads. `tree` opens the files whose contents are read, and must show
/// the same files as `fs`.
///
/// # Errors
///
/// When the root cannot be listed or an explicit path cannot be read.
pub async fn lint_workspace(
    fs: &dyn FileSystem,
    tree: &dyn DirectoryTree,
    root: &Path,
    explicit: &[PathBuf],
    authorities: &SymlinkAuthorities,
    options: Options,
    limits: GatherLimits,
) -> Result<Report, GatherError> {
    let (documents, facts) = gather(fs, tree, root, explicit, authorities, limits).await?;
    Ok(lint(&documents, &facts, options))
}

/// The documents to lint and the facts to lint them against.
///
/// # Errors
///
/// When the root cannot be listed or an explicit path cannot be read.
pub async fn gather(
    fs: &dyn FileSystem,
    tree: &dyn DirectoryTree,
    root: &Path,
    explicit: &[PathBuf],
    authorities: &SymlinkAuthorities,
    limits: GatherLimits,
) -> Result<(Vec<Document>, WorkspaceFacts), GatherError> {
    let bounds = Bounds::new(fs, tree, root, authorities).await;
    let mut facts = WorkspaceFacts::default();
    if let Ok(text) = bounds.read_to_string(Path::new(".gitignore")).await {
        facts.ignored_names = gitignore_roots(&text);
    }
    facts.ignored_names.extend(ALWAYS_IGNORED.map(str::to_owned));

    // What the skill loader reads, in the order it lists it. A default run
    // lints exactly this set; a targeted run lists it only when a named file
    // is one the loader reads, to look for duplicates.
    let mut catalog: Option<SkillCatalog> = None;
    let mut walker = Walker::new(fs, root, &facts.ignored_names, limits, &bounds);
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    // The default run walks the whole tree once; its file list also says
    // where the package manifests are, so they need no second walk.
    let mut walked: Option<Vec<PathBuf>> = None;
    if explicit.is_empty() {
        let all = walker
            .files_under(Path::new(""))
            .await
            .map_err(GatherError::RootUnreadable)?;
        files.extend(all.iter().filter(|p| is_guidance(p, false)).cloned());
        walked = Some(all);
        let listed = loader_skill_files(fs, root, limits.max_entries).await;
        files.extend(listed.files.iter().cloned());
        if let Some(root) = &listed.cut_at {
            facts.skill_catalog_cut = Some(SkillCatalogCut {
                root: root.clone(),
                limit: limits.max_entries,
                skills_unchecked: true,
            });
        }
        catalog = Some(listed);
    } else {
        for path in explicit {
            let relative = relative_to(fs, &bounds, path, limits.max_entries)
                .await
                .ok_or_else(|| GatherError::OutsideWorkspace(path.clone()))?;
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
    facts.walk_cuts = walker.cuts(limits, Walk::Guidance);

    let named_skills: Vec<PathBuf> = files
        .iter()
        .filter(|p| DocumentKind::from_file_name(&file_name(p)) == DocumentKind::Skill)
        .filter(|p| workspace_skill_file_source(p).is_some())
        .cloned()
        .collect();
    if !named_skills.is_empty() {
        let catalog = match catalog {
            Some(catalog) => catalog,
            None => loader_skill_files(fs, root, limits.max_entries).await,
        };
        // A catalog cut short by the budget cannot say which names repeat, so
        // the report checks no duplicates rather than half of them, and says so.
        match &catalog.cut_at {
            None => {
                facts.duplicate_skills =
                    duplicate_skills(SkillHost::new(fs, Some(tree)), root, authorities, &named_skills).await
            }
            Some(cut) => {
                facts.skill_catalog_cut.get_or_insert_with(|| SkillCatalogCut {
                    root: cut.clone(),
                    limit: limits.max_entries,
                    skills_unchecked: false,
                });
            }
        }
    }

    let mut documents = Vec::new();
    for relative in files {
        let kind = DocumentKind::from_file_name(&file_name(&relative));
        let loader_reads = kind == DocumentKind::Skill && workspace_skill_file_source(&relative).is_some();
        // A file found by walking or listing may still be a link out of what
        // lint may read. Its body is never read; a skill the loader would
        // read is reported with the loader's reason, anything else as a file
        // lint could not check.
        if !bounds.admits(fs, &relative).await {
            if loader_reads {
                facts
                    .skipped_skills
                    .insert(relative.clone(), linked_out_cause(fs, &bounds, &relative).await);
                documents.push(Document::from_bytes(relative, kind, Vec::new()));
            } else {
                facts.outside_workspace.insert(relative);
            }
            continue;
        }
        // The agent follows an `AGENTS.md` link only into the directory
        // holding it, so lint reads no more than that.
        if kind == DocumentKind::Instructions && !loader_follows(fs, root, &relative).await {
            facts.unloaded_instructions.insert(relative);
            continue;
        }
        // A `SKILL.md` the loader never opens has no loader verdict.
        let refused = if loader_reads {
            skill_refusal(SkillHost::new(fs, Some(tree)), root, &relative).await
        } else {
            None
        };
        let read = if kind == DocumentKind::Instructions {
            bounds.read_instructions(fs, &relative).await
        } else {
            bounds.read(&relative).await.map(Some)
        };
        let bytes = match (read, refused) {
            (Ok(Some(bytes)), _) => bytes,
            (Ok(None), _) => {
                facts.unloaded_instructions.insert(relative);
                continue;
            }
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
        // A cut in the default run's walk is already reported; a walk of its
        // own reports its cuts as one for manifests.
        let walked = match walked {
            Some(walked) => walked,
            None => {
                let mut walker = Walker::new(fs, root, &facts.ignored_names, limits, &bounds);
                let walked = walker.files_under(Path::new("")).await.unwrap_or_default();
                facts.walk_cuts.extend(walker.cuts(limits, Walk::PackageManifests));
                walked
            }
        };
        for manifest in walked.iter().filter(|p| file_name(p) == "package.json") {
            let scripts = match bounds.read_to_string(manifest).await {
                Ok(text) => package_scripts(&text),
                // Gone, or replaced by a directory, since the walk.
                Err(FsError::NotFound(_) | FsError::WrongKind(_)) => continue,
                // A manifest that is there but cannot be read could define any script.
                Err(_) => Known::Unknown,
            };
            let dir = manifest.parent().unwrap_or(Path::new("")).to_path_buf();
            facts.package_scripts.insert(dir, scripts);
        }
    }
    if mise {
        let mut walker = Walker::new(fs, root, &facts.ignored_names, limits, &bounds);
        facts.mise_tasks = mise_facts(&bounds, &mut walker).await;
        facts.walk_cuts.extend(walker.cuts(limits, Walk::MiseTasks));
    }
    if cargo {
        facts.cargo_packages = cargo_facts(fs, &bounds).await;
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

/// `path` relative to the workspace root, accepting either form, with `.`
/// and `..` folded.
///
/// A `..` is applied to where the path has got to on the filesystem, not to
/// its spelling: `link/..` is the parent of what `link` points at, which is
/// not the directory holding `link` when it is a symlink. A path that ends up
/// outside the workspace that way is judged by where it resolves, as the skill
/// loader judges a linked skill: a `SKILL.md` in a directory its read
/// authorities admit is taken as the loader's own spelling of that skill. `None`
/// when the path ends up outside what [`Bounds`] admits, by its spelling or
/// through a link anywhere on it, the last component included.
async fn relative_to(fs: &dyn FileSystem, bounds: &Bounds<'_>, path: &Path, budget: usize) -> Option<PathBuf> {
    let relative = if path.is_absolute() {
        path.strip_prefix(bounds.root).ok()?
    } else {
        path
    };
    let folded = if relative.components().any(|c| matches!(c, Component::ParentDir)) {
        let at = fold_through_links(fs, bounds.root, &bounds.canonical_root, relative).await?;
        match at
            .strip_prefix(bounds.root)
            .or_else(|_| at.strip_prefix(&bounds.canonical_root))
        {
            Ok(inside) => inside.to_path_buf(),
            Err(_) => loader_spelling(fs, bounds.root, &at, budget).await?,
        }
    } else {
        fold(relative)?
    };
    if !bounds.admits(fs, &folded).await {
        return None;
    }
    Some(folded)
}

/// What a lint run may read through a link.
///
/// The workspace itself, and, under a workspace skill root, also the
/// directories the skill loader lets linked skill roots and skills resolve
/// into, judged by the loader's own rule
/// ([`canonical_path_has_read_authority`]), so lint checks exactly the skills a
/// run loads.
struct Bounds<'a> {
    tree: &'a dyn DirectoryTree,
    root: &'a Path,
    canonical_root: PathBuf,
    authorities: &'a SymlinkAuthorities,
}

impl<'a> Bounds<'a> {
    async fn new(
        fs: &dyn FileSystem,
        tree: &'a dyn DirectoryTree,
        root: &'a Path,
        authorities: &'a SymlinkAuthorities,
    ) -> Self {
        let canonical_root = fs.canonicalize(root).await.unwrap_or_else(|_| root.to_path_buf());
        Self {
            tree,
            root,
            canonical_root,
            authorities,
        }
    }

    /// Whether `canonical`, where `relative` leads, may be read.
    fn may_read(&self, relative: &Path, canonical: &Path) -> bool {
        let none = SymlinkAuthorities::default();
        let authorities = match workspace_skill_root_of(relative) {
            Some(_) => self.authorities,
            None => &none,
        };
        canonical_path_has_read_authority(authorities, &self.canonical_root, canonical)
    }

    /// Whether `relative`, with every link on it followed, may be read. A path
    /// that does not resolve is judged by its nearest ancestor that does:
    /// nothing past that point exists to be read.
    ///
    /// This judges a name, to sort out what to walk and report.
    /// [`Self::open`] judges the file actually opened.
    async fn admits(&self, fs: &dyn FileSystem, relative: &Path) -> bool {
        let mut probe = relative;
        loop {
            if let Ok(target) = fs.canonicalize(&self.root.join(probe)).await {
                return self.may_read(relative, &target);
            }
            match probe.parent() {
                Some(parent) => probe = parent,
                None => return true,
            }
        }
    }

    /// Holds the file at `relative` open, having checked the real path of what
    /// was opened. A file whose real path cannot be told is refused.
    async fn open(&self, relative: &Path) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let path = self.canonical_root.join(relative);
        let file = self
            .tree
            .root()
            .await?
            .open_read_only_regular(&path, FinalSymlinkPolicy::Follow)
            .await?;
        match file.path_evidence().await {
            Ok(opened) if self.may_read(relative, &opened) => Ok(file),
            _ => Err(FsError::PermissionDenied(path)),
        }
    }

    /// The contents of the file at `relative`, from the handle that was checked.
    async fn read(&self, relative: &Path) -> Result<Vec<u8>, FsError> {
        read_all(self.open(relative).await?.as_ref()).await
    }

    /// The contents of the `AGENTS.md` at `relative`, when the agent's
    /// instruction loader reads the file that was opened: it lies inside the
    /// directory holding the name, as a regular file there and a link into
    /// that directory both do. `None` when it lies anywhere else.
    async fn read_instructions(&self, fs: &dyn FileSystem, relative: &Path) -> Result<Option<Vec<u8>>, FsError> {
        let path = self.root.join(relative);
        // Resolved before the open, so a directory swapped for a link afterwards
        // cannot vouch for what was opened.
        let holder = fs.canonicalize(path.parent().unwrap_or(self.root)).await?;
        let file = self.open(relative).await?;
        let opened = file
            .path_evidence()
            .await
            .map_err(|_| FsError::PermissionDenied(path))?;
        if !canonical_path_has_read_authority(&SymlinkAuthorities::default(), &holder, &opened) {
            return Ok(None);
        }
        read_all(file.as_ref()).await.map(Some)
    }

    async fn read_to_string(&self, relative: &Path) -> Result<String, FsError> {
        String::from_utf8(self.read(relative).await?).map_err(|_| FsError::NotUtf8(self.canonical_root.join(relative)))
    }
}

/// Everything in the held file, a chunk at a time up to where it now ends.
async fn read_all(file: &dyn OpenedRegularFile) -> Result<Vec<u8>, FsError> {
    let mut bytes = Vec::new();
    loop {
        let chunk = file.read_range(bytes.len() as u64, READ_CHUNK_BYTES).await?;
        if chunk.is_empty() {
            return Ok(bytes);
        }
        bytes.extend(chunk);
    }
}

/// `root` joined with `relative`, each `..` stepping up from where the path
/// has got to on the filesystem. The result lies outside the workspace only
/// when a link led there: a `..` that climbs above the workspace root itself
/// is `None`.
async fn fold_through_links(
    fs: &dyn FileSystem,
    root: &Path,
    canonical_root: &Path,
    relative: &Path,
) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                // Step up from where the path has got to on the filesystem.
                // When that is the directory holding the last component, keep
                // the spelling, which the loader's skill roots are matched
                // by; when the last component is a link to somewhere else,
                // follow it. A path that cannot be resolved yet is stepped
                // up lexically.
                let parent = out.parent()?.to_path_buf();
                if let (Ok(here), Ok(holder)) = (fs.canonicalize(&out).await, fs.canonicalize(&parent).await)
                    && here.parent() != Some(holder.as_path())
                {
                    out = here.parent()?.to_path_buf();
                    continue;
                }
                if out == root || out == canonical_root || !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The workspace spelling the skill loader lists for the `SKILL.md` at
/// `resolved`, a path outside the workspace: the loader reads a skill there
/// only through a link under one of its roots, so lint reads it the same
/// way, under that link's name, or not at all.
async fn loader_spelling(fs: &dyn FileSystem, root: &Path, resolved: &Path, budget: usize) -> Option<PathBuf> {
    if file_name(resolved) != DEFAULT_SKILL_RESOURCE {
        return None;
    }
    let directory = fs.canonicalize(resolved.parent()?).await.ok()?;
    for spelling in loader_skill_files(fs, root, budget).await.files {
        let Some(skill_dir) = spelling.parent() else {
            continue;
        };
        if fs.canonicalize(&root.join(skill_dir)).await.ok().as_ref() == Some(&directory) {
            return Some(spelling);
        }
    }
    None
}

/// Whether the agent's instruction loader reads the `AGENTS.md` at
/// `relative`: a regular file always, a link only into the directory holding
/// it, by the loader's own rule.
///
/// This judges a name, to report a link without opening it.
/// [`Bounds::read_instructions`] judges the file actually opened.
async fn loader_follows(fs: &dyn FileSystem, root: &Path, relative: &Path) -> bool {
    let path = root.join(relative);
    match fs.read_link(&path).await {
        Ok(Some(_)) => contained_link_target(fs, &path, None).await.is_some(),
        _ => true,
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
    /// A start directory, and a linked directory under it, is entered only
    /// when it resolves inside, so a link to a large tree elsewhere neither
    /// spends the budget nor is read.
    bounds: &'a Bounds<'a>,
    /// The directory being listed when the budget ran out with entries left.
    cut_at: Option<PathBuf>,
    /// The first directory not entered because it is deeper than the limit.
    too_deep: Option<PathBuf>,
    /// Whether a directory under a start was there but not entered, because it
    /// resolves outside the bounds or the host would not list it. What it
    /// holds is unknown.
    refused: bool,
}

impl<'a> Walker<'a> {
    fn new(
        fs: &'a dyn FileSystem,
        root: &'a Path,
        skipped: &'a BTreeSet<String>,
        limits: GatherLimits,
        bounds: &'a Bounds<'a>,
    ) -> Self {
        Self {
            fs,
            root,
            skipped,
            max_depth: limits.max_depth,
            budget: limits.max_entries,
            bounds,
            cut_at: None,
            too_deep: None,
            refused: false,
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
    /// Only when `start` itself cannot be listed, or resolves outside the
    /// bounds; a subdirectory either is true of is skipped, and recorded in
    /// [`Self::refused`].
    async fn files_under(&mut self, start: &Path) -> Result<Vec<PathBuf>, FsError> {
        if !self.bounds.admits(self.fs, start).await {
            return Err(FsError::PermissionDenied(self.root.join(start)));
        }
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
                    self.cut_at = Some(dir);
                    return Ok(out);
                }
                self.budget -= 1;
                let name = file_name(&entry);
                if name.is_empty() || name.starts_with('.') || self.skipped.contains(&name) {
                    continue;
                }
                match self.fs.metadata(&entry).await {
                    Ok(meta) if meta.is_dir => {
                        let relative = dir.join(&name);
                        if self.fs.read_link(&entry).await.ok().flatten().is_some()
                            && !self.bounds.admits(self.fs, &relative).await
                        {
                            self.refused = true;
                            continue;
                        }
                        if depth >= self.max_depth {
                            self.too_deep.get_or_insert(relative);
                            continue;
                        }
                        stack.push((relative, depth + 1));
                    }
                    Ok(meta) if meta.is_file => out.push(dir.join(&name)),
                    // Neither a file nor a directory, or nothing by now.
                    Ok(_) | Err(FsError::NotFound(_) | FsError::WrongKind(_)) => {}
                    Err(_) => self.refused = true,
                }
            }
            let Some((next, next_depth)) = stack.pop() else {
                return Ok(out);
            };
            entries = match self.fs.read_dir(&self.root.join(&next)).await {
                Ok(entries) => entries,
                // Gone, or replaced by a file, since it was listed.
                Err(FsError::NotFound(_) | FsError::WrongKind(_)) => Vec::new(),
                Err(_) => {
                    self.refused = true;
                    Vec::new()
                }
            };
            dir = next;
            depth = next_depth;
        }
    }

    /// Where the walks stopped short, by which of `limits`, for a walk looking
    /// for `walk`.
    fn cuts(&mut self, limits: GatherLimits, walk: Walk) -> Vec<WalkCut> {
        let found = [
            (self.cut_at.take(), WalkLimit::Entries(limits.max_entries)),
            (self.too_deep.take(), WalkLimit::Depth(limits.max_depth)),
        ];
        found
            .into_iter()
            .filter_map(|(at, limit)| {
                let at = at?;
                let at = if at.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    at
                };
                Some(WalkCut { at, limit, walk })
            })
            .collect()
    }
}

/// The `SKILL.md` files directly under the workspace's skill roots.
struct SkillCatalog {
    /// `<skill root>/<skill>/SKILL.md` for every skill directory, in the order
    /// the loader lists them: root order, then skill directory name. A linked
    /// root is listed under each of its spellings.
    files: Vec<PathBuf>,
    /// The skill root being listed when the walk budget ran out, so `files`
    /// stops short there.
    cut_at: Option<PathBuf>,
}

async fn loader_skill_files(fs: &dyn FileSystem, root: &Path, budget: usize) -> SkillCatalog {
    let mut files = Vec::new();
    let mut remaining = budget;
    for spec in WORKSPACE_ROOTS {
        let skill_root = spec.path.as_path();
        let Ok(mut entries) = fs.read_dir(&root.join(skill_root)).await else {
            continue;
        };
        entries.sort();
        for entry in entries {
            if remaining == 0 {
                return SkillCatalog {
                    files,
                    cut_at: Some(skill_root.to_path_buf()),
                };
            }
            remaining -= 1;
            let Some(name) = entry.file_name() else {
                continue;
            };
            let relative = skill_root.join(name).join(DEFAULT_SKILL_RESOURCE);
            if fs.entry_exists(&root.join(&relative)).await.unwrap_or(false) {
                files.push(relative);
            }
        }
    }
    SkillCatalog { files, cut_at: None }
}

/// The skills the loader keeps whose name another kept skill also has.
///
/// This asks the loader itself: it checks each linked root and skill against
/// its read authority and collapses a directory reached by two links, as
/// `.claude/skills` is often a link to `.agents/skills`. The loader keeps
/// only the first spelling of such a directory, so every spelling in `named`
/// of a kept skill gets the same duplicate fact: naming the other spelling
/// finds the same skill. Only the workspace's own skill roots count, so the
/// walk stops at `root`.
async fn duplicate_skills(
    host: SkillHost<'_>,
    root: &Path,
    authorities: &SymlinkAuthorities,
    named: &[PathBuf],
) -> BTreeMap<PathBuf, DuplicateSkill> {
    let policy = RootPolicy {
        workspace_roots: &WORKSPACE_ROOTS,
        managed_root_source: None,
        global_roots: &[],
    };
    let discovery =
        load_visible_skills_with_authorities(host, Some(root), root.parent(), root, &policy, authorities).await;
    // One entry per kept skill: its name, the directory it really is, and
    // every spelling of its `SKILL.md` the lint may be asked about.
    let mut kept: Vec<(String, PathBuf, Vec<PathBuf>)> = Vec::new();
    for skill in &discovery.skills {
        let Ok(directory) = skill.path().strip_prefix(root) else {
            continue;
        };
        let canonical = host
            .files()
            .canonicalize(skill.path())
            .await
            .unwrap_or_else(|_| skill.path().to_path_buf());
        kept.push((
            skill.name().as_str().to_owned(),
            canonical,
            vec![directory.join(DEFAULT_SKILL_RESOURCE)],
        ));
    }
    // Looked up once per named file, so a workspace with many skills does not
    // scan every kept skill for each of them.
    let by_directory: BTreeMap<PathBuf, usize> = kept
        .iter()
        .enumerate()
        .map(|(index, (_, canonical, _))| (canonical.clone(), index))
        .collect();
    for spelling in named {
        let Some(directory) = spelling.parent() else {
            continue;
        };
        let Ok(canonical) = host.files().canonicalize(&root.join(directory)).await else {
            continue;
        };
        if let Some(&index) = by_directory.get(&canonical) {
            let spellings = &mut kept[index].2;
            if !spellings.contains(spelling) {
                spellings.push(spelling.clone());
            }
        }
    }
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, (name, _, _)) in kept.iter().enumerate() {
        by_name.entry(name.as_str()).or_default().push(index);
    }
    let mut out = BTreeMap::new();
    for (name, group) in by_name {
        if group.len() < 2 {
            continue;
        }
        for &index in &group {
            let others: Vec<PathBuf> = group
                .iter()
                .filter(|&&other| other != index)
                .take(MAX_LISTED_DUPLICATES)
                .map(|&other| kept[other].2[0].clone())
                .collect();
            let omitted = group.len() - 1 - others.len();
            for spelling in &kept[index].2 {
                out.insert(
                    spelling.clone(),
                    DuplicateSkill {
                        name: name.to_owned(),
                        others: others.clone(),
                        omitted,
                    },
                );
            }
        }
    }
    out
}

/// Why the skill loader would skip the `SKILL.md` at `relative`, judged from
/// the entry itself before its body is read. Like the loader, it looks at the
/// file inside the skill directory's resolved path.
async fn skill_refusal(host: SkillHost<'_>, root: &Path, relative: &Path) -> Option<SkillDiagnosticCause> {
    let skill_dir = relative.parent().unwrap_or(Path::new(""));
    let resolved = host
        .files()
        .canonicalize(&root.join(skill_dir))
        .await
        .unwrap_or_else(|_| root.join(skill_dir));
    skill_file_refusal(host, &SkillDirectory::resolved(resolved), &file_name(skill_dir)).await
}

/// The loader's reason for skipping a skill file that leads out of what it may
/// read: a skill directory it refuses, else a `SKILL.md` that is itself a link
/// out, which is not a regular file.
async fn linked_out_cause(fs: &dyn FileSystem, bounds: &Bounds<'_>, relative: &Path) -> SkillDiagnosticCause {
    let skill_dir = bounds.root.join(relative.parent().unwrap_or(Path::new("")));
    linked_candidate_refusal(fs, bounds.authorities, &bounds.canonical_root, &skill_dir)
        .await
        .unwrap_or(SkillDiagnosticCause::Unreadable)
}

/// Every mise task the root defines, inline or as a file. Unknown when there
/// is no mise config at all, one that pulls tasks in from elsewhere, or a task
/// directory lint may not or cannot look into.
async fn mise_facts(bounds: &Bounds<'_>, walker: &mut Walker<'_>) -> Known {
    let mut names = BTreeSet::new();
    let mut any = false;
    for config in MISE_CONFIGS {
        let text = match bounds.read_to_string(Path::new(config)).await {
            Ok(text) => text,
            // Nothing there, or a directory or a file in the way of the name.
            Err(FsError::NotFound(_) | FsError::WrongKind(_)) => continue,
            // A config that is there but cannot be read could define any task.
            Err(_) => return Known::Unknown,
        };
        any = true;
        match mise_config_tasks(&text) {
            Known::Names(found) => names.extend(found),
            Known::Unknown => return Known::Unknown,
        }
    }
    for dir in MISE_TASK_DIRS {
        // Asked first, as the walk refuses a name below a link out of the
        // workspace whether or not anything is there.
        match walker.fs.metadata(&bounds.root.join(dir)).await {
            Ok(meta) if meta.is_dir => {}
            Ok(_) | Err(FsError::NotFound(_) | FsError::WrongKind(_)) => continue,
            Err(_) => return Known::Unknown,
        }
        // mise follows a link out of the workspace, so a task directory that is
        // there but not walked could hold any task.
        let Ok(found) = walker.files_under(Path::new(dir)).await else {
            return Known::Unknown;
        };
        // The same goes for a directory below it.
        if walker.refused {
            return Known::Unknown;
        }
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
async fn cargo_facts(fs: &dyn FileSystem, bounds: &Bounds<'_>) -> Known {
    let Ok(manifest) = bounds.read_to_string(Path::new("Cargo.toml")).await else {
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
        dirs.extend(expand_member(fs, bounds.root, &member).await);
    }
    for dir in &dirs {
        match bounds.read_to_string(&dir.join("Cargo.toml")).await {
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
