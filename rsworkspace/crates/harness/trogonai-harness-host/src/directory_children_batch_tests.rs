use super::*;

use std::any::Any;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::{FileIdentity, FileKind};

use crate::{
    Child, Directory, DirectoryEntryLimit, EntryState, FilePermissions, FinalSymlinkPolicy, FsError, OpenedRegularFile,
    StagedFile,
};

struct EagerOnly;

#[async_trait]
impl Directory for EagerOnly {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn open_child(&self, _: &str) -> Result<Child, FsError> {
        Err(FsError::Unsupported)
    }
    async fn child_identity(&self, _: &str) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
    async fn read_child_link(&self, _: &str) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }
    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        panic!("strict acquisition cannot call the eager directory API")
    }
    async fn read_child_prefix(&self, _: &str, _: usize) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn open_read_only_regular(
        &self,
        _: &Path,
        _: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
    async fn child_state(&self, _: &str) -> Result<EntryState, FsError> {
        Err(FsError::Unsupported)
    }
    async fn create_child_dir(&self, _: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn remove_child_dir(&self, _: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn remove_child_file(&self, _: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn create_child_file(&self, _: &str, _: FilePermissions) -> Result<Box<dyn StagedFile>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn rename_child(&self, _: &str, _: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn rename_child_to(&self, _: &str, _: &dyn Directory, _: &str, _: bool) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
}

#[test]
fn default_held_acquisition_refuses_without_calling_eager_children() {
    for limit in [NonZeroUsize::MIN, NonZeroUsize::MAX] {
        assert!(matches!(
            block_on(EagerOnly.children_bounded(DirectoryEntryLimit::new(limit))),
            Err(FsError::Unsupported)
        ));
    }
}

#[test]
fn projected_names_preserve_distinct_raw_work_and_completion_evidence() {
    let batch = DirectoryChildrenBatch::new(
        vec![ChildEntry {
            name: "visible".to_owned(),
            kind: FileKind::SymLink,
        }],
        3,
        DirectoryCoverage::Limited,
    );
    assert_eq!(batch.raw_entries(), 3);
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert_eq!(batch.entries()[0].kind, FileKind::SymLink);
    assert_eq!(batch.into_entries()[0].name, "visible");
    let opaque = DirectoryChildrenBatch::new(Vec::new(), 1, DirectoryCoverage::Complete);
    assert!(opaque.entries().is_empty());
    assert_eq!(opaque.raw_entries(), 1);
    assert_eq!(opaque.coverage(), DirectoryCoverage::Complete);
}
