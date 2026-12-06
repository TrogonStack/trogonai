//! Naming an entry in a directory, rather than what it points at.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use trogonai_harness_host::FsError;

use crate::resolve::{PathResolver, ResolveError, TRIMMED};
use crate::root::WorkspaceRoot;

/// What has to be true of an entry before the caller is handed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryExpectation {
    /// The directory holding the entry must exist. The entry itself need not.
    ParentExists,
    /// The entry itself must exist. A link pointing at nothing still counts,
    /// because the name is what is being asked about.
    EntryExists,
    /// The directory holding the entry may still have to be created, so only
    /// its nearest existing ancestor is resolved.
    ParentCreatable,
}

/// A last path component that named something other than an entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` names a place in the tree rather than an entry in a directory")]
pub struct NotAnEntryNameError(pub String);

/// The name of one entry in a directory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryName(OsString);

impl EntryName {
    /// The name, if it names an entry rather than a place in the tree.
    ///
    /// # Errors
    ///
    /// Returns [`NotAnEntryNameError`] for an empty name and for `.` or `..`. Those
    /// are the three `invalidPathEntryBasename` refuses.
    pub fn new(name: impl Into<OsString>) -> Result<Self, NotAnEntryNameError> {
        let name = name.into();
        if name.is_empty() || name == "." || name == ".." {
            return Err(NotAnEntryNameError(name.to_string_lossy().into_owned()));
        }
        Ok(Self(name))
    }

    /// The name as the host spells it.
    #[must_use]
    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }
}

impl std::fmt::Display for EntryName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.to_string_lossy().fmt(f)
    }
}

/// An input split into the directory it names and the entry inside it.
///
/// Lexical only: nothing here has asked the disk anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEntry {
    parent: PathBuf,
    name: EntryName,
}

impl PathEntry {
    /// Splits a path argument into the directory and the entry it names.
    ///
    /// # Errors
    ///
    /// [`ResolveError::Empty`] for an input that is nothing but whitespace,
    /// [`ResolveError::InvalidPath`] when the last component is `.`, `..`, or
    /// missing, and [`ResolveError::PathOutsideWorkspace`] for an input that
    /// climbs all the way to the filesystem root, which has no directory
    /// holding it.
    pub fn parse(root: &WorkspaceRoot, input: &str) -> Result<Self, ResolveError> {
        let cleaned = input.trim_matches(TRIMMED);
        if cleaned.is_empty() {
            return Err(ResolveError::Empty);
        }
        // Checked against what was typed, before `.` and `..` are collapsed
        // away: `docs/..` names the directory above `docs` and not an entry in
        // it, and the collapsed form no longer says so.
        EntryName::new(trailing_name(cleaned)).map_err(|_| ResolveError::InvalidPath {
            path: cleaned.to_owned(),
            reason: "a path entry cannot be named `.` or `..`",
        })?;

        let absolute = root.join(cleaned);
        let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
            return Err(ResolveError::PathOutsideWorkspace(absolute));
        };
        Ok(Self {
            parent: parent.to_path_buf(),
            name: EntryName(name.to_os_string()),
        })
    }

    /// The directory the entry is in, as the input named it.
    #[must_use]
    pub fn parent(&self) -> &Path {
        &self.parent
    }

    /// The entry's own name.
    #[must_use]
    pub fn name(&self) -> &EntryName {
        &self.name
    }
}

/// An entry whose directory the disk has spoken for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEntry {
    parent: PathBuf,
    name: EntryName,
}

impl ResolvedEntry {
    /// The resolved directory holding the entry.
    #[must_use]
    pub fn parent(&self) -> &Path {
        &self.parent
    }

    /// The entry's own name, still exactly as it was written.
    #[must_use]
    pub fn name(&self) -> &EntryName {
        &self.name
    }

    /// The whole path to the entry.
    ///
    /// The two parts are kept apart here because a caller acting on the entry wants the
    /// directory open and the name to act on inside it, and rebuilding that split from a joined
    /// string is where a name gets followed by accident.
    #[must_use]
    pub fn to_path(&self) -> PathBuf {
        self.parent.join(&self.name.0)
    }
}

impl PathResolver {
    /// Resolves a path argument that names an entry rather than a location.
    ///
    /// The directory is resolved through every link; the entry's own name never
    /// is. What has to already exist is [`EntryExpectation`].
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when the input does not name an entry, when the
    /// directory holding it lands outside `root`, or when the host refuses.
    /// [`EntryExpectation::EntryExists`] adds [`FsError::NotFound`] for a name
    /// nothing is under.
    pub async fn resolve_entry(
        &self,
        root: &WorkspaceRoot,
        input: &str,
        expectation: EntryExpectation,
    ) -> Result<ResolvedEntry, ResolveError> {
        let entry = PathEntry::parse(root, input)?;
        let parent = match expectation {
            EntryExpectation::ParentExists | EntryExpectation::EntryExists => {
                self.resolve_existing_directory(root, entry.parent()).await?
            }
            EntryExpectation::ParentCreatable => self.resolve_creatable_directory(root, entry.parent()).await?,
        };

        let resolved = ResolvedEntry {
            parent,
            name: entry.name,
        };
        if expectation == EntryExpectation::EntryExists {
            let path = resolved.to_path();
            if !self.files().entry_exists(&path).await? {
                return Err(FsError::NotFound(path).into());
            }
        }
        Ok(resolved)
    }

    /// Resolves a directory that has to be there already.
    async fn resolve_existing_directory(&self, root: &WorkspaceRoot, parent: &Path) -> Result<PathBuf, ResolveError> {
        let resolved = self.files().canonicalize(parent).await?;
        if !root.contains(&resolved) {
            return Err(ResolveError::PathOutsideWorkspace(resolved));
        }
        Ok(resolved)
    }

    /// Resolves a directory that may still have to be created.
    async fn resolve_creatable_directory(&self, root: &WorkspaceRoot, parent: &Path) -> Result<PathBuf, ResolveError> {
        let resolved = match self.files().canonicalize(parent).await {
            Ok(resolved) => resolved,
            Err(FsError::NotFound(_)) => return self.resolve_create_target(root, parent).await,
            Err(error) => return Err(error.into()),
        };
        if !root.contains(&resolved) {
            return Err(ResolveError::PathOutsideWorkspace(resolved));
        }
        if !self.files().metadata(&resolved).await?.is_dir {
            return Err(FsError::WrongKind(resolved).into());
        }
        Ok(resolved)
    }
}

/// The last component of a path, before `.` and `..` mean anything.
fn trailing_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "";
    }
    match trimmed.rfind('/') {
        Some(last) => &trimmed[last + 1..],
        None => trimmed,
    }
}

#[cfg(test)]
mod tests;
