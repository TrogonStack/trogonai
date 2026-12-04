//! Directory handles for a workspace the guest cannot read.
//!
//! A file mutation is proved by walking open directories, not by asking whether
//! a whole path exists. The guest does not see the host filesystem, so the only
//! directory it can hold is the workspace root and the ancestors required to
//! reach it. A name under that root is missing. Create-mode resolution treats
//! that as a file that would be written there, which is enough to select the
//! project rules for that directory. The host tool performs the write.

use std::any::Any;
use std::path::{Path, PathBuf};

use crate::directory::{Child, Directory, DirectoryTree, EntryState, FilePermissions};
use crate::fs::FsError;
use async_trait::async_trait;
use trogonai_harness_types::{FileIdentity, FileKind};

/// Opens the workspace root and nothing beneath it.
#[derive(Debug, Clone)]
pub struct WorkspaceDirectories {
    workspace: PathBuf,
}

impl WorkspaceDirectories {
    /// The workspace at `workspace`, and the ancestors needed to reach it.
    #[must_use]
    pub const fn new(workspace: PathBuf) -> Self {
        Self { workspace }
    }
}

#[async_trait]
impl DirectoryTree for WorkspaceDirectories {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(LexicalDir {
            path: PathBuf::from("/"),
            workspace: self.workspace.clone(),
        }))
    }
}

struct LexicalDir {
    path: PathBuf,
    workspace: PathBuf,
}

impl LexicalDir {
    fn child_path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn is_held_directory(&self, path: &Path) -> bool {
        self.workspace.starts_with(path)
    }

    fn identity_of(&self, path: &Path) -> FileIdentity {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in path.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        FileIdentity {
            birth: trogonai_harness_types::FileBirth::Unreported,
            device: 1,
            inode: hash,
            kind: FileKind::Directory,
        }
    }

    fn opened(&self, path: PathBuf) -> Self {
        Self {
            path,
            workspace: self.workspace.clone(),
        }
    }
}

#[async_trait]
impl Directory for LexicalDir {
    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(self.opened(self.path.clone())))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        let path = self.child_path(name);
        if self.is_held_directory(&path) {
            return Ok(Child::Directory(Box::new(self.opened(path))));
        }
        Err(FsError::NotFound(path))
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        let path = self.child_path(name);
        if self.is_held_directory(&path) {
            return Ok(self.identity_of(&path));
        }
        Err(FsError::NotFound(path))
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        Err(FsError::NotFound(self.child_path(name)))
    }

    async fn children(&self) -> Result<Vec<crate::directory::ChildEntry>, FsError> {
        Ok(Vec::new())
    }

    async fn read_child_prefix(&self, name: &str, _limit: usize) -> Result<Vec<u8>, FsError> {
        Err(FsError::NotFound(self.child_path(name)))
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        _final_symlink: crate::directory::FinalSymlinkPolicy,
    ) -> Result<Box<dyn crate::directory::OpenedRegularFile>, FsError> {
        Err(FsError::NotFound(self.path.join(path)))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Ok(self.identity_of(&self.path))
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        let path = self.child_path(name);
        if !self.is_held_directory(&path) {
            return Err(FsError::NotFound(path));
        }
        Ok(EntryState {
            identity: self.identity_of(&path),
            size: 0,
            names: 1,
            permissions: FilePermissions::from_mode(0o755),
        })
    }

    async fn create_child_dir(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_child_dir(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_child_file(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_child_file(
        &self,
        _name: &str,
        _permissions: FilePermissions,
    ) -> Result<Box<dyn crate::directory::StagedFile>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename_child(&self, _from: &str, _to: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename_child_to(
        &self,
        _from: &str,
        _destination: &dyn Directory,
        _to: &str,
        _replace: bool,
    ) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
}
