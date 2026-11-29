use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::{
    Child, ChildEntry, Directory, DirectoryChildrenBatch, DirectoryEntryLimit, DirectoryTree,
    EntryState, FilePermissions, FinalSymlinkPolicy, FsError, HandlePathUnavailableError, Metadata,
    OpenedRegularFile, StagedFile,
};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_types::FileIdentity;

use super::CaptureFiles;

pub(super) struct ReadOnlyDirectories {
    root: PathBuf,
    capture: Arc<CaptureFiles>,
}

struct Scope {
    root: PathBuf,
    ancestors: BTreeMap<PathBuf, Arc<dyn Directory>>,
    capture: Arc<CaptureFiles>,
}

impl ReadOnlyDirectories {
    pub(super) fn new(root: PathBuf, capture: Arc<CaptureFiles>) -> Self {
        Self { root, capture }
    }

    async fn scope(&self) -> Result<Arc<Scope>, FsError> {
        let mut path = PathBuf::from("/");
        let mut directory = NativeDirectoryTree::new().root().await?;
        let mut ancestors = BTreeMap::<PathBuf, Arc<dyn Directory>>::new();
        ancestors.insert(path.clone(), Arc::from(directory.duplicate().await?));
        for component in self.root.components() {
            match component {
                Component::RootDir => continue,
                Component::Normal(name) => {
                    let name = name
                        .to_str()
                        .ok_or_else(|| FsError::PermissionDenied(self.root.clone()))?;
                    directory = match directory.open_child(name).await? {
                        Child::Directory(directory) => directory,
                        Child::SymLink => {
                            return Err(FsError::PermissionDenied(self.root.clone()));
                        }
                    };
                    path.push(name);
                    ancestors.insert(path.clone(), Arc::from(directory.duplicate().await?));
                }
                _ => return Err(FsError::PermissionDenied(self.root.clone())),
            }
        }
        Ok(Arc::new(Scope {
            root: self.root.clone(),
            ancestors,
            capture: self.capture.clone(),
        }))
    }
}

#[async_trait]
impl DirectoryTree for ReadOnlyDirectories {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        let scope = self.scope().await?;
        let path = PathBuf::from("/");
        Ok(Box::new(ReadOnlyDirectory {
            inner: scope.ancestors[&path].clone(),
            path,
            scope,
        }))
    }
}

struct ReadOnlyDirectory {
    inner: Arc<dyn Directory>,
    path: PathBuf,
    scope: Arc<Scope>,
}

impl ReadOnlyDirectory {
    fn child(&self, name: &str) -> Result<PathBuf, FsError> {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
            return Err(FsError::PermissionDenied(self.path.join(name)));
        }
        let path = self.path.join(name);
        if !path.starts_with(&self.scope.root) && !self.scope.root.starts_with(&path) {
            return Err(FsError::PermissionDenied(path));
        }
        Ok(path)
    }

    fn workspace_child(&self, name: &str) -> Result<PathBuf, FsError> {
        let path = self.child(name)?;
        if !self.path.starts_with(&self.scope.root) {
            return Err(FsError::PermissionDenied(path));
        }
        Ok(path)
    }

    fn workspace(&self) -> Result<(), FsError> {
        if !self.path.starts_with(&self.scope.root) {
            return Err(FsError::PermissionDenied(self.path.clone()));
        }
        Ok(())
    }
}

#[async_trait]
impl Directory for ReadOnlyDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(Self {
            inner: self.inner.clone(),
            path: self.path.clone(),
            scope: self.scope.clone(),
        }))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        let path = self.child(name)?;
        let inner = if let Some(ancestor) = self.scope.ancestors.get(&path) {
            ancestor.clone()
        } else {
            match self.inner.open_child(name).await? {
                Child::Directory(directory) => Arc::from(directory),
                Child::SymLink => return Ok(Child::SymLink),
            }
        };
        Ok(Child::Directory(Box::new(Self {
            inner,
            path,
            scope: self.scope.clone(),
        })))
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        let path = self.child(name)?;
        if let Some(ancestor) = self.scope.ancestors.get(&path) {
            return ancestor.identity().await;
        }
        self.inner.child_identity(name).await
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        self.workspace_child(name)?;
        self.inner.read_child_link(name).await
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.workspace()?;
        self.inner.children().await
    }

    async fn children_bounded(
        &self,
        limit: DirectoryEntryLimit,
    ) -> Result<DirectoryChildrenBatch, FsError> {
        self.workspace()?;
        self.inner.children_bounded(limit).await
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.workspace_child(name)?;
        self.open_read_only_regular(Path::new(name), FinalSymlinkPolicy::NoFollow)
            .await?
            .read_prefix(limit)
            .await
    }

    async fn open_read_only_regular(
        &self,
        requested: &Path,
        final_symlink: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let path = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            self.path.join(requested)
        };
        let relative = path
            .strip_prefix(&self.scope.root)
            .map_err(|_| FsError::PermissionDenied(path.clone()))?;
        let components = relative
            .components()
            .map(|component| match component {
                Component::Normal(name) => name
                    .to_str()
                    .ok_or_else(|| FsError::PermissionDenied(path.clone())),
                _ => Err(FsError::PermissionDenied(path.clone())),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (name, parents) = components
            .split_last()
            .ok_or_else(|| FsError::WrongKind(path.clone()))?;
        let mut directory = self.scope.ancestors[&self.scope.root].duplicate().await?;
        for parent in parents {
            directory = match directory.open_child(parent).await? {
                Child::Directory(directory) => directory,
                Child::SymLink => return Err(FsError::PermissionDenied(path)),
            };
        }
        let opened = directory
            .open_read_only_regular(Path::new(name), final_symlink)
            .await?;
        let evidence = opened
            .path_evidence()
            .await
            .map_err(|_| FsError::PermissionDenied(path.clone()))?;
        if !evidence.starts_with(&self.scope.root) {
            return Err(FsError::PermissionDenied(path));
        }
        Ok(Box::new(CapturedRegularFile {
            inner: opened,
            path: evidence,
            capture: self.scope.capture.clone(),
        }))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.inner.identity().await
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.workspace_child(name)?;
        self.inner.child_state(name).await
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(self.path.join(name)))
    }
    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(self.path.join(name)))
    }
    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(self.path.join(name)))
    }
    async fn create_child_file(
        &self,
        name: &str,
        _permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        Err(FsError::PermissionDenied(self.path.join(name)))
    }
    async fn rename_child(&self, from: &str, _to: &str) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(self.path.join(from)))
    }
    async fn rename_child_to(
        &self,
        from: &str,
        _destination: &dyn Directory,
        _to: &str,
        _replace: bool,
    ) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(self.path.join(from)))
    }
}

struct CapturedRegularFile {
    inner: Box<dyn OpenedRegularFile>,
    path: PathBuf,
    capture: Arc<CaptureFiles>,
}

#[async_trait]
impl OpenedRegularFile for CapturedRegularFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.inner.metadata().await
    }

    async fn read_prefix(&self, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.read_prefix(limit).await?;
        Ok(self.capture.after_read(&self.path, bytes).await)
    }

    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.read_range(offset, limit).await?;
        Ok(self.capture.after_read(&self.path, bytes).await)
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        self.inner.state().await
    }

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.inner.path_evidence().await
    }
}
