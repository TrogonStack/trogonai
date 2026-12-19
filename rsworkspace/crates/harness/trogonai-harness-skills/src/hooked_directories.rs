//! A memory filesystem's handles, with a test told each time one is used.
//!
//! The hook runs at the exact step a test wants to change the filesystem at,
//! so a swap lands between an open and a read without any timing.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{
    Child, ChildEntry, Directory, DirectoryTree, EntryState, FilePermissions, FinalSymlinkPolicy, FsError,
    HandlePathUnavailableError, Metadata, OpenedRegularFile, StagedFile,
};
use trogonai_harness_types::FileIdentity;

/// What is being done to a file.
pub(crate) enum HandleUse<'path> {
    /// The file was just opened.
    Opened,
    /// This many bytes are about to be read from the handle opened by this path.
    Reading(&'path Path, usize),
}

type Hook = Arc<dyn Fn(HandleUse<'_>) + Send + Sync>;

/// `inner`'s directory handles, which tell `hook` what is done to their files.
pub(crate) struct HookedDirectories {
    inner: MemoryFileSystem,
    hook: Hook,
}

impl HookedDirectories {
    pub(crate) fn new(inner: &MemoryFileSystem, hook: impl Fn(HandleUse<'_>) + Send + Sync + 'static) -> Self {
        Self {
            inner: inner.clone(),
            hook: Arc::new(hook),
        }
    }
}

#[async_trait]
impl DirectoryTree for HookedDirectories {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(HookedDirectory {
            inner: self.inner.root().await?,
            hook: Arc::clone(&self.hook),
        }))
    }
}

struct HookedDirectory {
    inner: Box<dyn Directory>,
    hook: Hook,
}

#[async_trait]
impl Directory for HookedDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(Self {
            inner: self.inner.duplicate().await?,
            hook: Arc::clone(&self.hook),
        }))
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let inner = self.inner.open_read_only_regular(path, policy).await?;
        (self.hook)(HandleUse::Opened);
        Ok(Box::new(HookedFile {
            inner,
            path: path.to_path_buf(),
            hook: Arc::clone(&self.hook),
        }))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        self.inner.open_child(name).await
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.inner.child_identity(name).await
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        self.inner.read_child_link(name).await
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.inner.children().await
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.inner.read_child_prefix(name, limit).await
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.inner.identity().await
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.inner.child_state(name).await
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.create_child_dir(name).await
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_dir(name).await
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_file(name).await
    }

    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        self.inner.create_child_file(name, permissions).await
    }

    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.inner.rename_child(from, to).await
    }

    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        self.inner.rename_child_to(from, destination, to, replace).await
    }
}

struct HookedFile {
    inner: Box<dyn OpenedRegularFile>,
    path: PathBuf,
    hook: Hook,
}

#[async_trait]
impl OpenedRegularFile for HookedFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.inner.metadata().await
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        self.inner.state().await
    }

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.inner.path_evidence().await
    }

    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        (self.hook)(HandleUse::Reading(&self.path, limit));
        self.inner.read_range(offset, limit).await
    }
}
