//! Opening a skill's files, judged on the file that was opened.
//!
//! Asking what a path is and then reading the path leaves a gap: a link put
//! there in between sends the read somewhere nobody judged. Here the file is
//! opened first, the open handle says where that file really is, and every byte
//! comes from that handle, so nothing done to the path afterwards matters.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{DirectoryTree, FileSystem, FinalSymlinkPolicy, FsError, Host, OpenedRegularFile};

use crate::resource_error::SkillResourceError;

/// The two host views the skill loader reads through.
///
/// Paths are asked about through `files`, and skill files are read through
/// `directories`, which is the view that hands out open handles. A host with no
/// directory handles can list skills but not read one.
#[derive(Clone, Copy)]
pub struct SkillHost<'host> {
    files: &'host dyn FileSystem,
    directories: Option<&'host dyn DirectoryTree>,
}

impl<'host> SkillHost<'host> {
    /// Reads through `files` and `directories`, two views of one filesystem.
    #[must_use]
    pub const fn new(files: &'host dyn FileSystem, directories: Option<&'host dyn DirectoryTree>) -> Self {
        Self { files, directories }
    }

    /// The view that answers about paths.
    #[must_use]
    pub const fn files(&self) -> &'host dyn FileSystem {
        self.files
    }

    /// Opens the file at `relative` inside `directory`.
    ///
    /// A link standing in the file's own place is refused, and so is a file
    /// that turns out to be outside the directory that was judged, whichever
    /// link led there.
    pub(crate) async fn open(
        &self,
        directory: &SkillDirectory,
        relative: &Path,
    ) -> Result<OpenedSkillFile, SkillResourceError> {
        let tree = self.directories.ok_or(FsError::Unsupported)?;
        let path = directory.path.join(relative);
        let file = tree
            .root()
            .await?
            .open_read_only_regular(&path, FinalSymlinkPolicy::NoFollow)
            .await
            .map_err(|error| match error {
                FsError::WrongKind(_) => SkillResourceError::NotAFile,
                error => SkillResourceError::Unreadable(error),
            })?;
        let opened = file.path_evidence().await.ok();
        if !opened.is_some_and(|opened| opened.starts_with(&directory.real)) {
            return Err(SkillResourceError::InvalidPath);
        }
        Ok(OpenedSkillFile { path, file })
    }
}

impl<'host> From<&'host Host> for SkillHost<'host> {
    fn from(host: &'host Host) -> Self {
        Self::new(host.files(), host.directories())
    }
}

/// A skill's directory, and where it really was when it was judged.
///
/// The real path travels with the directory instead of being resolved again at
/// each read, because resolving it again would follow whatever link is there by
/// then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDirectory {
    path: PathBuf,
    real: PathBuf,
}

impl SkillDirectory {
    /// A directory read through `path`, whose files must really be inside `real`.
    pub(crate) const fn new(path: PathBuf, real: PathBuf) -> Self {
        Self { path, real }
    }

    /// A directory named by its own canonical path.
    #[must_use]
    pub fn resolved(canonical: PathBuf) -> Self {
        Self::new(canonical.clone(), canonical)
    }

    /// The path the directory is read through and shown as.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The directory's canonical path when it was judged.
    pub(crate) fn real(&self) -> &Path {
        &self.real
    }
}

/// A skill file held open, inside the directory it was asked for in.
pub(crate) struct OpenedSkillFile {
    /// The name it was opened by, for messages only.
    pub(crate) path: PathBuf,
    /// The file itself, which is where every byte is read from.
    pub(crate) file: Box<dyn OpenedRegularFile>,
}

#[cfg(test)]
mod tests;
