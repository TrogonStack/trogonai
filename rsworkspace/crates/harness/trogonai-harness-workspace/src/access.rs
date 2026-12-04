//! Which directories a session may reach, and how they came to be reachable.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::path;

use crate::resolve::{PathResolver, PathScope, ResolveError, ResolveMode, ResolvedPath, TRIMMED};
use crate::root::{WorkspaceRoot, WorkspaceRootError};

mod constants;
pub use constants::{MAX_ADDITIONAL_DIRECTORIES, MAX_PATH_BYTES};

/// Why a directory could not join, leave, or stay in the access scope.
#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    /// The input is not a shape a directory can be named with.
    #[error("{path} is not a usable directory path: {reason}")]
    InvalidPath {
        /// What the caller supplied.
        path: PathBuf,
        /// Why it was refused.
        reason: &'static str,
    },
    /// Nothing exists at the path.
    #[error("no such directory: {0}")]
    PathNotFound(PathBuf),
    /// Something is there and it is not a directory.
    #[error("{0} is not a directory")]
    NotDirectory(PathBuf),
    /// The path names a directory the session does not carry.
    #[error("{0} is not one of the additional directories")]
    UnknownAdditionalDirectory(PathBuf),
    /// The path names the primary root, which is already in scope and cannot be
    /// added, removed, or suppressed alongside the directories that can.
    #[error("{0} is the primary directory")]
    PrimaryDirectory(PathBuf),
    /// The scope is full.
    #[error("a session carries at most {MAX_ADDITIONAL_DIRECTORIES} additional directories")]
    TooManyDirectories,
    /// A resolved directory could not serve as a root.
    #[error(transparent)]
    Root(#[from] WorkspaceRootError),
    /// The host refused or failed.
    #[error(transparent)]
    Fs(#[from] FsError),
}

/// A directory the session may reach beyond its primary root.
///
/// `active` is derived here rather than stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdditionalDirectory {
    path: WorkspaceRoot,
    saved: bool,
    command_line: bool,
    available: bool,
}

impl AdditionalDirectory {
    /// Where the directory is.
    #[must_use]
    pub fn root(&self) -> &WorkspaceRoot {
        &self.path
    }

    /// Where the directory is, as a path.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    /// Whether saved configuration asked for this directory.
    #[must_use]
    pub fn is_saved(&self) -> bool {
        self.saved
    }

    /// Whether the command line asked for this directory.
    #[must_use]
    pub fn is_from_command_line(&self) -> bool {
        self.command_line
    }

    /// Whether the directory was there the last time anyone looked.
    ///
    /// An unavailable directory keeps its place in the list so that unplugging
    /// a drive does not silently drop what the user configured.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.available
    }

    /// Whether the directory is in scope right now.
    #[must_use]
    pub fn is_active(&self, saved_suppressed: bool) -> bool {
        self.available && (self.command_line || (self.saved && !saved_suppressed))
    }
}

#[cfg(test)]
impl AdditionalDirectory {
    pub(crate) fn with_flags(path: WorkspaceRoot, saved: bool, command_line: bool) -> Self {
        Self::from_parts(path, saved, command_line, true)
    }

    pub(crate) const fn from_parts(path: WorkspaceRoot, saved: bool, command_line: bool, available: bool) -> Self {
        Self {
            path,
            saved,
            command_line,
            available,
        }
    }
}

/// The spelling a saved directory was configured with, beside what it resolved
/// to.
///
/// Both are kept because they answer different questions: the spelling is what
/// gets written back to configuration, and the identity is what a path is
/// matched against. A directory that has moved has one but not the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSource {
    source: PathBuf,
    identity: WorkspaceRoot,
    identity_canonical: bool,
}

impl SavedSource {
    /// Names a saved directory by its spelling and what that spelling resolved
    /// to.
    #[must_use]
    pub fn new(source: impl Into<PathBuf>, identity: WorkspaceRoot, identity_canonical: bool) -> Self {
        Self {
            source: source.into(),
            identity,
            identity_canonical,
        }
    }

    /// The path as it was configured.
    #[must_use]
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// The directory the spelling resolved to.
    #[must_use]
    pub fn identity(&self) -> &WorkspaceRoot {
        &self.identity
    }

    /// Whether the identity came from the filesystem rather than from lexical
    /// resolution of a directory that was not there.
    #[must_use]
    pub fn is_identity_canonical(&self) -> bool {
        self.identity_canonical
    }
}

/// The directories a path may land in.
///
/// Only active directories reach here: an inactive one that slipped in would authorize a path
/// nobody asked to reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessScope {
    roots: Vec<WorkspaceRoot>,
}

impl AccessScope {
    /// A scope holding nothing but the primary root.
    #[must_use]
    pub fn primary_only(primary: WorkspaceRoot) -> Self {
        Self { roots: vec![primary] }
    }

    /// A scope holding the primary root and whatever else is reachable.
    #[must_use]
    pub fn new(primary: WorkspaceRoot, additional: impl IntoIterator<Item = WorkspaceRoot>) -> Self {
        let mut roots = vec![primary];
        for root in additional {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        Self { roots }
    }

    /// The root everything relative is resolved against.
    #[must_use]
    pub fn primary(&self) -> &WorkspaceRoot {
        &self.roots[0]
    }

    /// The reachable directories beyond the primary root.
    #[must_use]
    pub fn additional(&self) -> &[WorkspaceRoot] {
        &self.roots[1..]
    }

    /// Every reachable directory, primary first.
    #[must_use]
    pub fn roots(&self) -> &[WorkspaceRoot] {
        &self.roots
    }

    /// Whether the path lands in any reachable directory.
    #[must_use]
    pub fn contains(&self, candidate: &Path) -> bool {
        self.root_for_path(candidate).is_some()
    }

    /// The reachable directory the path lands in, primary first.
    #[must_use]
    pub fn root_for_path(&self, candidate: &Path) -> Option<&WorkspaceRoot> {
        self.roots.iter().find(|root| root.contains(candidate))
    }

    /// The reachable directory the path lands in, ignoring the primary root.
    #[must_use]
    pub fn additional_root_for_path(&self, candidate: &Path) -> Option<&WorkspaceRoot> {
        self.additional().iter().find(|root| root.contains(candidate))
    }

    /// Names the path an input points at without asking the host anything.
    ///
    /// The ordinary [`AccessScope::resolve`] canonicalizes, which means it follows symlinks,
    /// which means it fails when the entry is not there. That is the wrong answer for a caller
    /// that already knows the lookup failed and only needs something to name the request by, so
    /// this one normalizes the input lexically and checks the result against the scope. It
    /// proves the request stayed inside a reachable directory. It proves nothing about what is
    /// at the other end, and is not enough on its own to authorize a call.
    ///
    /// Synchronous on purpose: no filesystem is reached, and a caller that finds
    /// itself awaiting this is asking the wrong question.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the input is not a shape a path can take,
    /// or when it normalizes to somewhere no reachable directory holds.
    pub fn resolve_lexically(&self, input: &str) -> Result<PathBuf, ResolveError> {
        let cleaned = input.trim_matches(TRIMMED);
        if cleaned.is_empty() {
            return Err(ResolveError::Empty);
        }
        let invalid = |reason| ResolveError::InvalidPath {
            path: cleaned.to_owned(),
            reason,
        };
        if cleaned.len() > MAX_PATH_BYTES {
            return Err(invalid("path is longer than the platform allows"));
        }
        if cleaned.contains('\0') {
            return Err(invalid("path contains a zero byte"));
        }
        // Refused rather than expanded: expanding needs the home directory, and
        // the caller reached here precisely because the host was no help.
        if cleaned.starts_with('~') {
            return Err(invalid("path starts with ~ and cannot be expanded here"));
        }

        let cleaned = Path::new(cleaned);
        let resolved = if path::is_absolute(cleaned) {
            path::normalize(cleaned)
        } else {
            path::resolve_against(self.primary().as_path(), cleaned)
        };
        if !self.contains(&resolved) {
            return Err(ResolveError::PathOutsideWorkspace(resolved));
        }
        Ok(resolved)
    }

    /// Resolves one path argument against the whole scope.
    ///
    /// A relative input is resolved against the primary root and must stay
    /// there: additional directories widen where a path may *land*, not what a
    /// bare name means. Only an input that names its own starting point, with a
    /// leading `/` or `~`, can reach one of them.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the input is unusable, when the host
    /// refuses, or when the path lands outside every reachable directory.
    pub async fn resolve(
        &self,
        resolver: &PathResolver,
        input: &str,
        mode: ResolveMode,
    ) -> Result<ResolvedPath, ResolveError> {
        let cleaned = input.trim_matches(TRIMMED);
        if !path::is_absolute(Path::new(cleaned)) && !cleaned.starts_with('~') {
            return resolver
                .resolve(self.primary(), input, mode, PathScope::WorkspaceOnly)
                .await;
        }

        let resolved = resolver
            .resolve(self.primary(), input, mode, PathScope::WorkspaceOrExternal)
            .await?;
        if !self.contains(resolved.as_path()) {
            return Err(ResolveError::PathOutsideWorkspace(resolved.into_path()));
        }
        Ok(resolved)
    }
}

/// What a directory input resolved to, and whether it was there.
struct DirectoryResolution {
    path: WorkspaceRoot,
    available: bool,
}

/// Turns a directory input into the identity a session stores it under.
///
/// The identity of a directory that is present is its real path, so two
/// spellings of one directory cannot occupy two slots. The identity of one that
/// is absent is where it would be, so unplugging a drive does not rewrite
/// configuration.
pub struct DirectoryIdentities {
    files: Arc<dyn FileSystem>,
    resolver: PathResolver,
}

impl DirectoryIdentities {
    /// Builds a resolver of directory identities over a host filesystem.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self {
            resolver: PathResolver::new(Arc::clone(&files)),
            files,
        }
    }

    /// The identity of a directory that has to exist.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when the input is unusable, when nothing is
    /// there, when it is not a directory, or when it is the primary root.
    pub async fn canonical_directory(
        &self,
        primary: &WorkspaceRoot,
        input: &Path,
    ) -> Result<WorkspaceRoot, AccessError> {
        validate_input(input)?;

        let absolute = if path::is_absolute(input) {
            input.to_path_buf()
        } else {
            primary.join(input)
        };

        let canonical = match self.files.canonicalize(&absolute).await {
            Ok(canonical) => canonical,
            // The host could not establish an identity for the path at all: it is gone, or the
            // host refuses to say.
            Err(FsError::NotFound(missing) | FsError::PermissionDenied(missing)) => {
                return Err(AccessError::PathNotFound(missing));
            }
            // The same outcome for the same reason, one step further out: a
            // symlink loop, an absurd name, or an I/O failure partway down the
            // path are all the host declining to name what is there. The
            // reference folds each of them into `PathNotFound` too, and this
            // side reaches them through `Other` because the standard library
            // has no stable kind for any of the three.
            Err(FsError::Other { path, .. }) => {
                return Err(AccessError::PathNotFound(path));
            }
            // Something answers to the name, partway down the path, and it is not a directory.
            Err(FsError::WrongKind(wrong)) => return Err(AccessError::NotDirectory(wrong)),
            Err(error) => return Err(error.into()),
        };

        let metadata = match self.files.metadata(&canonical).await {
            Ok(metadata) => metadata,
            Err(FsError::NotFound(missing)) => return Err(AccessError::PathNotFound(missing)),
            Err(FsError::WrongKind(wrong)) => return Err(AccessError::NotDirectory(wrong)),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir {
            return Err(AccessError::NotDirectory(canonical));
        }

        let root = WorkspaceRoot::new(canonical)?;
        if root == *primary {
            return Err(AccessError::PrimaryDirectory(root.into_path()));
        }
        Ok(root)
    }

    /// The identity a directory is stored under, beside whether it was there.
    async fn stored(&self, primary: &WorkspaceRoot, input: &Path) -> Result<DirectoryResolution, AccessError> {
        if !path::is_absolute(input) {
            return Err(AccessError::InvalidPath {
                path: input.to_path_buf(),
                reason: "a stored directory is spelled absolutely",
            });
        }
        validate_input(input)?;

        match self.canonical_directory(primary, input).await {
            Ok(path) => Ok(DirectoryResolution { path, available: true }),
            Err(AccessError::PathNotFound(_) | AccessError::NotDirectory(_)) => {
                let normalized = absolute_input(primary, input)?;
                if normalized == primary.as_path() {
                    return Err(AccessError::PrimaryDirectory(normalized));
                }
                let identity = self
                    .resolver
                    .resolve_create_target(&filesystem_root(), &normalized)
                    .await
                    .map_err(|_| AccessError::InvalidPath {
                        path: normalized,
                        reason: "no part of the path could be resolved",
                    })?;
                Ok(DirectoryResolution {
                    path: WorkspaceRoot::new(identity)?,
                    available: false,
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Whether a directory already stored under `identity` is still there.
    ///
    /// A directory that now canonicalizes somewhere else counts as absent
    /// rather than as moved, because rewriting the identity would silently
    /// repoint a grant the user wrote for the old one.
    async fn observed(
        &self,
        primary: &WorkspaceRoot,
        identity: &WorkspaceRoot,
    ) -> Result<DirectoryResolution, AccessError> {
        match self.canonical_directory(primary, identity.as_path()).await {
            Ok(canonical) if canonical == *identity => Ok(DirectoryResolution {
                path: canonical,
                available: true,
            }),
            Ok(_) | Err(AccessError::PathNotFound(_) | AccessError::NotDirectory(_)) => Ok(DirectoryResolution {
                path: identity.clone(),
                available: false,
            }),
            Err(error) => Err(error),
        }
    }
}

/// Every directory a session reaches beyond its primary root, with where each
/// one came from.
///
/// Every change returns a new value rather than mutating in place. The
/// reference stages the same way, by building a replacement and swapping it in,
/// because a half-applied change would leave the session reaching directories
/// nobody asked for; here the type gives that for free.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceAccess {
    entries: Vec<AdditionalDirectory>,
    saved_sources: Vec<SavedSource>,
    saved_suppressed: bool,
}

impl WorkspaceAccess {
    /// A session reaching nothing beyond its primary root.
    #[must_use]
    pub fn empty(saved_suppressed: bool) -> Self {
        Self {
            entries: Vec::new(),
            saved_sources: Vec::new(),
            saved_suppressed,
        }
    }

    /// Resolves configured and command-line directories into a session's scope.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when a directory cannot be resolved or when more
    /// than [`MAX_ADDITIONAL_DIRECTORIES`] distinct ones are named.
    pub async fn load(
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        saved: &[PathBuf],
        command_line: &[PathBuf],
        saved_suppressed: bool,
    ) -> Result<Self, AccessError> {
        let mut access = Self::empty(saved_suppressed);

        for input in saved {
            let resolved = identities.stored(primary, input).await?;
            access.merge(resolved.path.clone(), true, false, resolved.available)?;
            access.saved_sources.push(SavedSource {
                source: input.clone(),
                identity: resolved.path,
                identity_canonical: resolved.available,
            });
        }
        for input in command_line {
            let canonical = identities.canonical_directory(primary, input).await?;
            access.merge(canonical, false, true, true)?;
        }

        Ok(access)
    }

    /// The directories beyond the primary root, active or not.
    #[must_use]
    pub fn directories(&self) -> &[AdditionalDirectory] {
        &self.entries
    }

    /// The configured spellings, in the order they are written back.
    #[must_use]
    pub fn saved_sources(&self) -> &[SavedSource] {
        &self.saved_sources
    }

    /// Whether saved directories are withheld for this launch.
    #[must_use]
    pub fn saved_is_suppressed(&self) -> bool {
        self.saved_suppressed
    }

    /// The directories in scope right now.
    pub fn active_directories(&self) -> impl Iterator<Item = &AdditionalDirectory> {
        self.entries
            .iter()
            .filter(|entry| entry.is_active(self.saved_suppressed))
    }

    /// The scope a path is judged against.
    #[must_use]
    pub fn scope(&self, primary: WorkspaceRoot) -> AccessScope {
        AccessScope::new(
            primary,
            self.active_directories()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
        )
    }

    /// The identities written back to saved configuration.
    #[must_use]
    pub fn saved_directories(&self) -> Vec<&Path> {
        self.entries
            .iter()
            .filter(|entry| entry.saved)
            .map(AdditionalDirectory::path)
            .collect()
    }

    /// The directories the command line asked for.
    #[must_use]
    pub fn command_line_directories(&self) -> Vec<&Path> {
        self.entries
            .iter()
            .filter(|entry| entry.command_line)
            .map(AdditionalDirectory::path)
            .collect()
    }

    /// Whether two sessions reach the same directories, from the same sources.
    #[must_use]
    pub fn same_directories(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self.entries.iter().zip(&other.entries).all(|(left, right)| {
                left.path == right.path
                    && left.saved == right.saved
                    && left.command_line == right.command_line
                    && left.available == right.available
                    && left.is_active(self.saved_suppressed) == right.is_active(other.saved_suppressed)
            })
    }

    /// Whether the replacement drops a directory the command line asked for.
    ///
    /// Withdrawing a command-line directory is what a restart cannot do
    /// silently, so the caller needs to know before applying the replacement.
    #[must_use]
    pub fn command_line_source_removed(&self, replacement: &Self) -> bool {
        self.entries.iter().filter(|entry| entry.command_line).any(|entry| {
            !replacement
                .entries
                .iter()
                .any(|candidate| candidate.command_line && candidate.path == entry.path)
        })
    }

    /// The session with a directory added to saved configuration.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when the directory is not there, is the primary
    /// root, or would be one too many.
    pub async fn with_saved(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        input: &Path,
    ) -> Result<Self, AccessError> {
        let canonical = identities.canonical_directory(primary, input).await?;
        if self.entries.iter().any(|entry| entry.saved && entry.path == canonical) {
            return Ok(self.clone());
        }

        let mut replacement = self.clone();
        replacement.saved_sources.push(SavedSource {
            source: canonical.as_path().to_path_buf(),
            identity: canonical.clone(),
            identity_canonical: true,
        });
        if let Some(entry) = replacement.entries.iter_mut().find(|entry| entry.path == canonical) {
            entry.saved = true;
            return Ok(replacement);
        }
        if replacement.entries.len() >= MAX_ADDITIONAL_DIRECTORIES {
            return Err(AccessError::TooManyDirectories);
        }
        replacement.entries.push(AdditionalDirectory {
            path: canonical,
            saved: true,
            command_line: false,
            available: true,
        });
        Ok(replacement)
    }

    /// The session with a directory withdrawn.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when the input names no directory the session
    /// carries.
    pub async fn without(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        input: &Path,
    ) -> Result<Self, AccessError> {
        let identity = self.removal_identity(identities, primary, input).await?;
        let mut replacement = self.clone();
        replacement.entries.retain(|entry| entry.path != identity);
        replacement.saved_sources.retain(|source| source.identity != identity);
        Ok(replacement)
    }

    /// The session with every additional directory withdrawn.
    #[must_use]
    pub fn cleared(&self) -> Self {
        Self::empty(self.saved_suppressed)
    }

    /// The session with availability looked up again, or `None` when nothing
    /// changed.
    ///
    /// A directory that came back is reachable again without the user saying so
    /// twice, and one that went away keeps its place in the list.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when the host refuses.
    pub async fn refreshed(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
    ) -> Result<Option<Self>, AccessError> {
        // Availability rides alongside the refreshed source rather than inside
        // it, because a source records what a directory is called and not
        // whether anyone can reach it right now. The two differ exactly once a
        // directory has been resolved while absent: the identity stays, and
        // only availability moves.
        let mut refreshed: Vec<(SavedSource, bool)> = Vec::with_capacity(self.saved_sources.len());
        for source in &self.saved_sources {
            let resolved = if source.identity_canonical {
                identities.observed(primary, &source.identity).await?
            } else {
                identities.stored(primary, &source.source).await?
            };
            refreshed.push((
                SavedSource {
                    source: source.source.clone(),
                    identity: resolved.path,
                    identity_canonical: source.identity_canonical || resolved.available,
                },
                resolved.available,
            ));
        }

        let mut replacement = Self::empty(self.saved_suppressed);
        replacement.saved_sources = refreshed.iter().map(|(source, _)| source.clone()).collect();

        let mut placed = vec![false; refreshed.len()];
        for entry in &self.entries {
            for (index, (source, available)) in refreshed.iter().enumerate() {
                if placed[index] || self.saved_sources[index].identity != entry.path {
                    continue;
                }
                replacement.merge(source.identity.clone(), true, false, *available)?;
                placed[index] = true;
            }
            if !entry.command_line {
                continue;
            }
            let observed = identities.observed(primary, &entry.path).await?;
            replacement.merge(observed.path, false, true, observed.available)?;
        }
        for (index, (source, available)) in refreshed.iter().enumerate() {
            if placed[index] {
                continue;
            }
            replacement.merge(source.identity.clone(), true, false, *available)?;
        }

        if self.same_directories(&replacement) && self.saved_sources == replacement.saved_sources {
            return Ok(None);
        }
        Ok(Some(replacement))
    }

    /// The session as a relaunch leaves it: saved directories kept, command-line
    /// ones replaced by the new invocation's.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when a named directory cannot be resolved.
    pub async fn relaunched(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        command_line: &[PathBuf],
        saved_suppressed: bool,
    ) -> Result<Self, AccessError> {
        let mut replacement = Self::empty(saved_suppressed);
        for entry in self.entries.iter().filter(|entry| entry.saved) {
            replacement.entries.push(AdditionalDirectory {
                path: entry.path.clone(),
                saved: true,
                command_line: false,
                available: entry.available,
            });
        }
        replacement.saved_sources = self.saved_sources.clone();
        for input in command_line {
            let canonical = identities.canonical_directory(primary, input).await?;
            replacement.merge(canonical, false, true, true)?;
        }
        Ok(replacement)
    }

    /// The identity a removal request names.
    ///
    /// The configured spelling is tried first, so a directory can be removed by
    /// the name it was added under even after it has gone away and its identity
    /// can no longer be looked up.
    async fn removal_identity(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        input: &Path,
    ) -> Result<WorkspaceRoot, AccessError> {
        let requested = absolute_input(primary, input)?;
        for source in &self.saved_sources {
            if absolute_input(primary, &source.source)? == requested {
                return Ok(source.identity.clone());
            }
        }

        let resolved = identities.stored(primary, input).await?;
        if self.entries.iter().any(|entry| entry.path == resolved.path) {
            return Ok(resolved.path);
        }
        Err(AccessError::UnknownAdditionalDirectory(input.to_path_buf()))
    }

    /// Records a directory, folding it into an entry already naming it.
    fn merge(
        &mut self,
        path: WorkspaceRoot,
        saved: bool,
        command_line: bool,
        available: bool,
    ) -> Result<(), AccessError> {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
            entry.saved |= saved;
            entry.command_line |= command_line;
            entry.available |= available;
            return Ok(());
        }
        if self.entries.len() >= MAX_ADDITIONAL_DIRECTORIES {
            return Err(AccessError::TooManyDirectories);
        }
        self.entries.push(AdditionalDirectory {
            path,
            saved,
            command_line,
            available,
        });
        Ok(())
    }
}

/// The root every path is inside, used when resolving a directory that is not
/// there and so has no workspace of its own to be bounded by.
fn filesystem_root() -> WorkspaceRoot {
    WorkspaceRoot::new(Path::new("/")).expect("the filesystem root is absolute")
}

/// Refuses inputs no directory can be named with.
fn validate_input(input: &Path) -> Result<(), AccessError> {
    let Some(text) = input.to_str() else {
        return Err(AccessError::InvalidPath {
            path: input.to_path_buf(),
            reason: "a directory path is valid UTF-8",
        });
    };
    if text.is_empty() {
        return Err(AccessError::InvalidPath {
            path: input.to_path_buf(),
            reason: "a directory path is not empty",
        });
    }
    if text.len() > MAX_PATH_BYTES {
        return Err(AccessError::InvalidPath {
            path: input.to_path_buf(),
            reason: "a directory path fits in the platform's path limit",
        });
    }
    if text.contains('\0') {
        return Err(AccessError::InvalidPath {
            path: input.to_path_buf(),
            reason: "a directory path holds no NUL byte",
        });
    }
    Ok(())
}

/// The absolute, normalized path an input names, without asking the host.
fn absolute_input(primary: &WorkspaceRoot, input: &Path) -> Result<PathBuf, AccessError> {
    validate_input(input)?;
    Ok(if path::is_absolute(input) {
        path::normalize(input)
    } else {
        primary.join(input)
    })
}

#[cfg(test)]
mod tests;
