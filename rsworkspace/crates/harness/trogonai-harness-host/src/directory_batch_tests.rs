use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::FileIdentity;

use crate::{DirectoryEntryLimit, FileSystem, FsError, Metadata};

struct EagerOnly;

#[async_trait]
impl FileSystem for EagerOnly {
    async fn read(&self, _path: &Path) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn write(&self, _path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn metadata(&self, _path: &Path) -> Result<Metadata, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_dir(&self, _path: &Path) -> Result<Vec<PathBuf>, FsError> {
        Ok(vec![PathBuf::from("/w/visible")])
    }

    async fn remove(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_dir(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn canonicalize(&self, _path: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_link(&self, _path: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn entry_identity(&self, _path: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}

#[test]
fn an_eager_only_host_refuses_bounded_acquisition_without_falling_back() {
    block_on(async {
        assert_eq!(EagerOnly.read_dir(Path::new("/w")).await.unwrap().len(), 1);
        assert!(matches!(
            EagerOnly
                .read_dir_bounded(Path::new("/w"), DirectoryEntryLimit::new(NonZeroUsize::MIN))
                .await,
            Err(FsError::Unsupported),
        ));
    });
}
