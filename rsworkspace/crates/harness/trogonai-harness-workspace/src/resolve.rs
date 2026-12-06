//! Turning what the model typed into where it lands.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::path;

use crate::root::WorkspaceRoot;

mod constants;
use constants::MAX_LINK_HOPS;
pub(crate) use constants::TRIMMED;

/// Whether the path has to exist already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// The path must exist; resolution fails if it does not.
    Existing,
    /// The path is about to be created, so only its nearest existing ancestor
    /// can be resolved for real.
    Create,
}

/// How far outside the workspace the caller is willing to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathScope {
    /// Everything resolves against the workspace and must land inside it.
    WorkspaceOnly,
    /// An absolute or `~`-prefixed input is taken as a deliberate reach outside,
    /// and skips the containment check.
    WorkspaceOrExternal,
}

/// A path the resolver has spoken for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    absolute: PathBuf,
    external: bool,
}

impl ResolvedPath {
    /// The resolved location.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.absolute
    }

    /// The resolved location, consuming the wrapper.
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        self.absolute
    }

    /// Whether the input asked to leave the workspace.
    ///
    /// True only when the caller spelled the path in a way that says so, which
    /// is what exempts it from the containment check. A workspace-relative input
    /// that climbs out with `..` is external in exactly the same sense, and the
    /// reference marks it so too, which is why the check is skipped by intent
    /// rather than by where the path ended up.
    #[must_use]
    pub fn is_external(&self) -> bool {
        self.external
    }
}

/// Why a path could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// The input was empty, or nothing but whitespace.
    #[error("path is empty")]
    Empty,
    /// The input is not a shape the resolver expands.
    #[error("{path} is not a usable path: {reason}")]
    InvalidPath {
        /// What the caller supplied.
        path: String,
        /// Why it was refused.
        reason: &'static str,
    },
    /// A `~` path was given but no home directory is configured.
    #[error("cannot expand ~ without a home directory")]
    HomeNotSet,
    /// The path resolved outside the workspace without asking to.
    #[error("{0} is outside the workspace")]
    PathOutsideWorkspace(PathBuf),
    /// The host refused or failed.
    #[error(transparent)]
    Fs(#[from] FsError),
}

/// How an input names its starting point.
pub(crate) enum Anchor<'a> {
    Absolute(&'a str),
    Home(&'a str),
    Workspace(&'a str),
}

/// Where a walk up the tree stopped.
enum Ancestor {
    /// The nearest existing ancestor, with the components below it.
    Existing(PathBuf),
    /// A dangling symlink, already joined with the components below it.
    Link(PathBuf),
}

/// Resolves path arguments against a workspace using a host filesystem.
pub struct PathResolver {
    files: Arc<dyn FileSystem>,
    home: Option<PathBuf>,
}

impl PathResolver {
    /// Builds a resolver with no home directory, so `~` cannot be expanded.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self { files, home: None }
    }

    /// The host every resolution asks.
    pub(crate) fn files(&self) -> &dyn FileSystem {
        self.files.as_ref()
    }

    /// Supplies the directory `~` expands to.
    ///
    /// Passed in rather than read from the environment, because the resolver
    /// runs on hosts that have no environment.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Resolves one path argument.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the input is unusable, when the host
    /// refuses, or when a workspace-scoped path lands outside the workspace.
    pub async fn resolve(
        &self,
        root: &WorkspaceRoot,
        input: &str,
        mode: ResolveMode,
        scope: PathScope,
    ) -> Result<ResolvedPath, ResolveError> {
        self.resolve_literal(root, input.trim_matches(TRIMMED), mode, scope)
            .await
    }

    /// Resolves one path argument exactly as spelled.
    ///
    /// A caller that already knows where its input ends, because it decoded it
    /// from a completion candidate or an attachment rather than reading it off
    /// a command line, needs the surrounding spaces kept: a file may be named
    /// with them, and trimming would resolve a different file or none at all.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the input is unusable, when the host
    /// refuses, or when a workspace-scoped path lands outside the workspace.
    pub async fn resolve_literal(
        &self,
        root: &WorkspaceRoot,
        input: &str,
        mode: ResolveMode,
        scope: PathScope,
    ) -> Result<ResolvedPath, ResolveError> {
        if input.is_empty() {
            return Err(ResolveError::Empty);
        }

        let (absolute, external) = self.anchor(root, input, scope)?;

        // A workspace-only input that already lexically escapes is refused
        // before the host is asked anything. The containment check below would
        // reach the same answer, but only for a path that resolves; a create
        // target outside the workspace fails on the walk towards an ancestor it
        // will never be allowed to use, and reports that walk instead of the
        // escape that caused it.
        if !external && !root.contains(&absolute) {
            return Err(ResolveError::PathOutsideWorkspace(absolute));
        }

        let resolved = match mode {
            ResolveMode::Existing => self.files.canonicalize(&absolute).await?,
            ResolveMode::Create if external => self.create_outside(&absolute).await?,
            ResolveMode::Create => self.create_inside(root, &absolute).await?,
        };

        if !external && !root.contains(&resolved) {
            return Err(ResolveError::PathOutsideWorkspace(resolved));
        }

        Ok(ResolvedPath {
            absolute: resolved,
            external,
        })
    }

    /// The absolute path an input names, and whether it asked to leave.
    fn anchor(&self, root: &WorkspaceRoot, cleaned: &str, scope: PathScope) -> Result<(PathBuf, bool), ResolveError> {
        if scope == PathScope::WorkspaceOnly {
            // An absolute input is still anchored here rather than refused, and
            // the containment check at the end is what decides it. Refusing
            // early would reject a path spelled absolutely that names a file
            // the workspace plainly holds.
            return Ok((root.join(cleaned), false));
        }

        match Self::classify(cleaned)? {
            Anchor::Absolute(absolute) => Ok((path::normalize(Path::new(absolute)), true)),
            Anchor::Home(relative) => {
                let home = self.home.as_ref().ok_or(ResolveError::HomeNotSet)?;
                if home.as_os_str().is_empty() || !path::is_absolute(home) {
                    return Err(ResolveError::InvalidPath {
                        path: home.display().to_string(),
                        reason: "home directory is not absolute",
                    });
                }
                Ok((path::resolve_against(home, Path::new(relative)), true))
            }
            Anchor::Workspace(relative) => {
                let absolute = root.join(relative);
                let external = !root.contains(&absolute);
                Ok((absolute, external))
            }
        }
    }

    pub(crate) fn classify(cleaned: &str) -> Result<Anchor<'_>, ResolveError> {
        if path::is_absolute(Path::new(cleaned)) {
            return Ok(Anchor::Absolute(cleaned));
        }
        if cleaned == "~" {
            return Ok(Anchor::Home(""));
        }
        if let Some(rest) = cleaned.strip_prefix("~/") {
            return Ok(Anchor::Home(rest));
        }
        if cleaned.starts_with('~') {
            return Err(ResolveError::InvalidPath {
                path: cleaned.to_string(),
                reason: "only ~ and ~/ expand to a home directory",
            });
        }
        Ok(Anchor::Workspace(cleaned))
    }

    /// Resolves where a path would land if it were created, without requiring
    /// it to exist.
    ///
    /// The identity of a directory that is not there is still the identity it will have once it
    /// is, which is what lets a saved directory keep its place in the list while the drive
    /// holding it is unmounted.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the host refuses, or when the target is
    /// reachable only through a link that leaves `root`.
    pub async fn resolve_create_target(&self, root: &WorkspaceRoot, absolute: &Path) -> Result<PathBuf, ResolveError> {
        self.create_inside(root, absolute).await
    }

    /// Creates every directory above a path that is not there yet.
    ///
    /// It asks nothing about where the path is: this runs on a path the caller already resolved
    /// and had authorized, and a `mkdir -p` that re-decided containment would be a second
    /// answer to a question already settled. What it is for is the caller who forgot, since
    /// writing a file into a directory nobody made fails on the write with nothing to say about
    /// which part was missing.
    ///
    /// A path whose parent is the filesystem root, or which is the root, has
    /// nothing above it to create and is success.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when a directory cannot be created, including when
    /// something that is not a directory already holds one of the names.
    pub async fn ensure_parent_directories(&self, target: &ResolvedPath) -> Result<(), FsError> {
        let Some(parent) = target.as_path().parent() else {
            return Ok(());
        };
        if parent.parent().is_none() {
            return Ok(());
        }
        self.files.create_dir_all(parent).await
    }

    /// Resolves a create target that must land inside the workspace.
    async fn create_inside(&self, root: &WorkspaceRoot, absolute: &Path) -> Result<PathBuf, ResolveError> {
        match self.files.canonicalize(absolute).await {
            Ok(resolved) => return Ok(resolved),
            Err(FsError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }

        self.refuse_links_leaving_workspace(root, absolute).await?;

        let mut missing = Vec::new();
        let mut current = absolute.to_path_buf();
        loop {
            match self.files.canonicalize(&current).await {
                Ok(existing) => {
                    // A rule written for the resolved ancestor is the only rule
                    // that can speak for what is created under it, so the
                    // ancestor is checked even though the target does not exist.
                    if !root.contains(&existing) {
                        return Err(ResolveError::PathOutsideWorkspace(existing));
                    }
                    self.require_directory(&existing, &missing).await?;
                    return Ok(descend(existing, &missing));
                }
                Err(FsError::NotFound(_)) => {
                    let (parent, name) = climb(&current)?;
                    missing.push(name);
                    current = parent;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Refuses a create target reachable only through a link that leaves.
    ///
    /// A dangling symlink reads as missing, so the walk above would happily
    /// treat it as a component still to be created. Writing through it lands
    /// wherever the link points, which is the escape this closes.
    async fn refuse_links_leaving_workspace(&self, root: &WorkspaceRoot, absolute: &Path) -> Result<(), ResolveError> {
        let mut pending = vec![(absolute.to_path_buf(), 0usize)];

        while let Some((start, hops)) = pending.pop() {
            if hops > MAX_LINK_HOPS {
                return Err(ResolveError::PathOutsideWorkspace(start));
            }

            let mut current = start;
            loop {
                match self.files.canonicalize(&current).await {
                    Ok(existing) => {
                        if !root.contains(&existing) {
                            return Err(ResolveError::PathOutsideWorkspace(existing));
                        }
                        break;
                    }
                    Err(FsError::NotFound(_)) => {
                        if let Some(target) = self.link_target(&current).await? {
                            pending.push((target, hops + 1));
                        }
                        current = climb(&current)?.0;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }

        Ok(())
    }

    /// Resolves a create target the caller deliberately aimed outside.
    ///
    /// Nothing bounds where it may land, so the only limit is how many links it
    /// may be chased through.
    async fn create_outside(&self, absolute: &Path) -> Result<PathBuf, ResolveError> {
        let mut target = absolute.to_path_buf();

        for _ in 0..=MAX_LINK_HOPS {
            match self.files.canonicalize(&target).await {
                Ok(resolved) => return Ok(resolved),
                Err(FsError::NotFound(_)) => {}
                Err(error) => return Err(error.into()),
            }

            match self.nearest_existing(&target).await? {
                Ancestor::Existing(resolved) => return Ok(resolved),
                Ancestor::Link(next) => target = next,
            }
        }

        Err(ResolveError::PathOutsideWorkspace(target))
    }

    /// Walks up until something exists, or until a dangling link redirects.
    async fn nearest_existing(&self, absolute: &Path) -> Result<Ancestor, ResolveError> {
        let mut missing = Vec::new();
        let mut current = absolute.to_path_buf();

        loop {
            match self.files.canonicalize(&current).await {
                Ok(existing) => {
                    self.require_directory(&existing, &missing).await?;
                    return Ok(Ancestor::Existing(descend(existing, &missing)));
                }
                Err(FsError::NotFound(_)) => {
                    if let Some(target) = self.link_target(&current).await? {
                        return Ok(Ancestor::Link(descend(target, &missing)));
                    }
                    let (parent, name) = climb(&current)?;
                    missing.push(name);
                    current = parent;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// A symlink's target, made absolute against the link's own directory.
    async fn link_target(&self, path: &Path) -> Result<Option<PathBuf>, ResolveError> {
        let Some(raw) = self.files.read_link(path).await? else {
            return Ok(None);
        };
        if path::is_absolute(&raw) {
            return Ok(Some(path::normalize(&raw)));
        }
        let Some(parent) = path.parent() else {
            return Err(ResolveError::PathOutsideWorkspace(path.to_path_buf()));
        };
        Ok(Some(path::resolve_against(parent, &raw)))
    }

    /// Confirms the nearest existing ancestor can hold what goes under it.
    async fn require_directory(&self, existing: &Path, missing: &[OsString]) -> Result<(), ResolveError> {
        if missing.is_empty() {
            return Ok(());
        }
        if self.files.metadata(existing).await?.is_dir {
            return Ok(());
        }
        Err(FsError::WrongKind(existing.to_path_buf()).into())
    }
}

impl std::fmt::Debug for PathResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathResolver")
            .field("home", &self.home)
            .finish_non_exhaustive()
    }
}

/// Steps one level up, handing back the component left behind.
fn climb(current: &Path) -> Result<(PathBuf, OsString), ResolveError> {
    let stuck = || FsError::NotFound(current.to_path_buf());
    let Some(name) = current.file_name() else {
        return Err(stuck().into());
    };
    let Some(parent) = current.parent() else {
        return Err(stuck().into());
    };
    if parent == current {
        return Err(stuck().into());
    }
    Ok((parent.to_path_buf(), name.to_os_string()))
}

/// Reattaches the components stripped on the way up, outermost first.
fn descend(mut base: PathBuf, missing: &[OsString]) -> PathBuf {
    for component in missing.iter().rev() {
        base.push(component);
    }
    base
}

#[cfg(test)]
mod tests;
