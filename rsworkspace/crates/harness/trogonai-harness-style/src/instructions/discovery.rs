//! Discover guidance files under an explicit host grant and trust decision.

use std::path::{Component, Path, PathBuf};

use trogonai_harness_host::{FileSystem, FsError};

use super::constants::UTF8_BOM;
use super::{Instructions, InstructionsError};

/// Whether project guidance may be read from granted directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionTrust {
    /// The caller did not supply a trust decision.
    Unavailable,
    /// Project files inside the host grant may be read.
    Trusted,
    /// Project files are not read.
    Untrusted,
}

/// Which directories a discovery walk considers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionWalk {
    /// Only the workspace root. The current style-session load.
    WorkspaceRoot,
    /// From an explicit project root down to cwd, one file per directory.
    ProjectRootToCwd,
    /// An optional agent directory, then cwd and its ancestors, root first.
    AncestorsFromCwd,
}

/// Where a discovered file came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionOrigin {
    /// A user-level guidance file the caller named.
    User,
    /// An agent directory the caller named.
    Agent,
    /// A project directory on the walk.
    Project,
}

/// Directories the host granted this discovery to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionGrant {
    roots: Vec<PathBuf>,
}

impl InstructionGrant {
    /// Grants only `root` and the paths under it.
    #[must_use]
    pub fn only(root: impl Into<PathBuf>) -> Self {
        Self {
            roots: vec![root.into()],
        }
    }

    /// Grants every listed root and the paths under each of them.
    #[must_use]
    pub fn of(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            roots: roots.into_iter().collect(),
        }
    }

    /// The granted roots, in the order they were listed.
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub(crate) fn covers(&self, path: &Path) -> bool {
        let path = lexical(path);
        self.roots.iter().any(|root| {
            let root = lexical(root);
            path == root || path.starts_with(&root)
        })
    }
}

/// Inputs a discovery walk may use.
///
/// Optional paths that are absent keep the workspace-root load. Trust and
/// the grant are required inputs: neither is inferred from a path.
#[derive(Debug, Clone)]
pub struct InstructionDiscovery<'a> {
    /// Workspace the session is working in.
    pub workspace: &'a Path,
    /// Working directory, when the caller knows it.
    pub cwd: Option<&'a Path>,
    /// Project root the walk starts from, when the caller supplied one.
    pub project_root: Option<&'a Path>,
    /// Exact user guidance file, when the host granted one.
    pub user_file: Option<&'a Path>,
    /// Agent directory whose guidance is loaded first, when granted.
    pub agent_dir: Option<&'a Path>,
    /// Directories the host granted.
    pub grant: InstructionGrant,
    /// Explicit trust of project files.
    pub trust: InstructionTrust,
    /// Walk the caller asked for.
    pub walk: InstructionWalk,
    /// Candidate file names in each project or agent directory, first wins.
    pub project_names: &'a [&'a str],
    /// Whether a leading UTF-8 BOM is removed from discovered text.
    pub strip_bom: bool,
    /// Pairs of (nested worktree file, main checkout file). When both
    /// are selected, the nested worktree file takes precedence.
    pub shadows: &'a [(PathBuf, PathBuf)],
}

impl<'a> InstructionDiscovery<'a> {
    /// The load a style session performs today: the first listed name at the
    /// workspace root, with trust unavailable and only the workspace granted.
    #[must_use]
    pub fn workspace_root(workspace: &'a Path, project_names: &'a [&'a str]) -> Self {
        Self {
            workspace,
            cwd: None,
            project_root: None,
            user_file: None,
            agent_dir: None,
            grant: InstructionGrant::only(workspace),
            trust: InstructionTrust::Unavailable,
            walk: InstructionWalk::WorkspaceRoot,
            project_names,
            strip_bom: false,
            shadows: &[],
        }
    }
}

/// One guidance file found by discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredInstruction {
    path: PathBuf,
    file_name: String,
    content: String,
    origin: InstructionOrigin,
}

impl DiscoveredInstruction {
    /// Path the file was read from.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// File name the guidance was found under.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// File text after any BOM strip the request asked for.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    /// Which input produced this file.
    #[must_use]
    pub const fn origin(&self) -> InstructionOrigin {
        self.origin
    }

    /// The same guidance as a single [`Instructions`] value.
    #[must_use]
    pub fn as_instructions(&self) -> Instructions {
        Instructions::new(self.file_name.clone(), self.content.clone())
    }
}

/// Guidance files the request is allowed to read, in placement order.
///
/// # Errors
///
/// Returns [`InstructionsError`] when a granted candidate exists but cannot
/// be read or is not UTF-8.
pub async fn discover_instructions(
    files: &dyn FileSystem,
    request: &InstructionDiscovery<'_>,
) -> Result<Vec<DiscoveredInstruction>, InstructionsError> {
    let mut found = Vec::new();
    if request.trust != InstructionTrust::Unavailable {
        if let Some(user_file) = request.user_file
            && let Some(file) = read_granted_file(files, request, user_file, InstructionOrigin::User).await?
        {
            found.push(file);
        }
        if let Some(agent_dir) = request.agent_dir
            && let Some(file) = read_first_in_directory(
                files,
                request,
                agent_dir,
                request.project_names,
                InstructionOrigin::Agent,
            )
            .await?
        {
            found.push(file);
        }
    }
    for directory in project_directories(request) {
        if let Some(file) = read_first_in_directory(
            files,
            request,
            &directory,
            request.project_names,
            InstructionOrigin::Project,
        )
        .await?
        {
            if found.iter().any(|existing| existing.path == file.path) {
                continue;
            }
            found.push(file);
        }
    }
    for (worktree, main) in request.shadows {
        if found
            .iter()
            .any(|file| file.origin == InstructionOrigin::Project && file.path == *worktree)
        {
            found.retain(|file| file.origin != InstructionOrigin::Project || file.path != *main);
        }
    }
    Ok(found)
}

/// `prompt` with each discovered file prepended, first file first.
#[must_use]
pub fn prepend_discovered(found: &[DiscoveredInstruction], prompt: &str) -> String {
    found.iter().rev().fold(prompt.to_owned(), |placed, file| {
        file.as_instructions().prepend_to(&placed)
    })
}

/// `system_prompt` with each discovered file appended, in discovery order.
#[must_use]
pub fn append_discovered_to_system_prompt(found: &[DiscoveredInstruction], system_prompt: &str) -> String {
    found.iter().fold(system_prompt.to_owned(), |placed, file| {
        file.as_instructions().append_to_system_prompt(&placed)
    })
}

fn project_directories(request: &InstructionDiscovery<'_>) -> Vec<PathBuf> {
    match request.trust {
        InstructionTrust::Unavailable => vec![lexical(request.workspace)],
        InstructionTrust::Untrusted => Vec::new(),
        InstructionTrust::Trusted => match request.walk {
            InstructionWalk::WorkspaceRoot => vec![lexical(request.workspace)],
            InstructionWalk::ProjectRootToCwd => nested_directories(request),
            InstructionWalk::AncestorsFromCwd => ancestor_directories(request),
        },
    }
}

fn nested_directories(request: &InstructionDiscovery<'_>) -> Vec<PathBuf> {
    let Some(project_root) = request.project_root else {
        return vec![lexical(request.workspace)];
    };
    let cwd = request.cwd.unwrap_or(request.workspace);
    let project_root = lexical(project_root);
    let cwd = lexical(cwd);
    if cwd != project_root && !cwd.starts_with(&project_root) {
        return vec![lexical(request.workspace)];
    }
    let mut directories = vec![project_root.clone()];
    if let Ok(relative) = cwd.strip_prefix(&project_root) {
        let mut current = project_root;
        for component in relative.components() {
            current.push(component);
            directories.push(current.clone());
        }
    }
    directories
        .into_iter()
        .filter(|directory| request.grant.covers(directory))
        .collect()
}

fn ancestor_directories(request: &InstructionDiscovery<'_>) -> Vec<PathBuf> {
    let start = lexical(request.cwd.unwrap_or(request.workspace));
    let mut directories = Vec::new();
    let mut current = start;
    loop {
        if request.grant.covers(&current) {
            directories.push(current.clone());
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
        if !request.grant.covers(&current) && !directories.is_empty() {
            break;
        }
    }
    directories.reverse();
    directories
}

async fn read_first_in_directory(
    files: &dyn FileSystem,
    request: &InstructionDiscovery<'_>,
    directory: &Path,
    names: &[&str],
    origin: InstructionOrigin,
) -> Result<Option<DiscoveredInstruction>, InstructionsError> {
    if !request.grant.covers(directory) {
        return Ok(None);
    }
    for name in names {
        if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name)) {
            continue;
        }
        let path = directory.join(name);
        if let Some(file) = read_granted_file(files, request, &path, origin).await? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

async fn read_granted_file(
    files: &dyn FileSystem,
    request: &InstructionDiscovery<'_>,
    path: &Path,
    origin: InstructionOrigin,
) -> Result<Option<DiscoveredInstruction>, InstructionsError> {
    let path = lexical(path);
    if !request.grant.covers(&path) {
        return Ok(None);
    }
    // Check the landing even for the compatibility workspace-only load.
    // A user file link must not turn into project guidance in an untrusted tree.
    let canonical = match files.canonicalize(&path).await {
        Ok(landing) => landing,
        Err(FsError::NotFound(_)) => return Ok(None),
        Err(source) => return Err(InstructionsError::Unreadable { path, source }),
    };
    if !request.grant.covers(&canonical) {
        return Ok(None);
    }
    if request.trust == InstructionTrust::Untrusted && canonical.starts_with(request.workspace) {
        return Ok(None);
    }
    let bytes = match files.read(&canonical).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Ok(None),
        Err(source) => {
            return Err(InstructionsError::Unreadable {
                path: path.clone(),
                source,
            });
        }
    };
    let mut content = String::from_utf8(bytes).map_err(|_| InstructionsError::NotUtf8(path.clone()))?;
    if request.strip_bom
        && let Some(stripped) = content.strip_prefix(UTF8_BOM)
    {
        content = stripped.to_owned();
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Some(DiscoveredInstruction {
        path,
        file_name,
        content,
        origin,
    }))
}

fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
        }
    }
    resolved
}
