use super::*;

struct LegacyOnly;

#[async_trait]
impl FileSystem for LegacyOnly {
    async fn read(&self, _: &Path) -> Result<Vec<u8>, FsError> {
        panic!("bounded acquisition must never call whole-file read");
    }

    async fn read_prefix(&self, _: &Path, _: usize) -> Result<Vec<u8>, FsError> {
        panic!("bounded acquisition must never call legacy prefix");
    }

    async fn read_range(&self, _: &Path, _: u64, _: usize) -> Result<Vec<u8>, FsError> {
        panic!("bounded acquisition must never call legacy range");
    }

    async fn write(&self, _: &Path, _: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn metadata(&self, _: &Path) -> Result<Metadata, FsError> {
        Err(FsError::Unsupported)
    }
    async fn read_dir(&self, _: &Path) -> Result<Vec<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn remove(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn remove_dir(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn create_dir_all(&self, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn rename(&self, _: &Path, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn canonicalize(&self, _: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }
    async fn read_link(&self, _: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn entry_identity(&self, _: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}

#[test]
fn bounded_prefix_default_never_calls_either_legacy_read_method() {
    for bytes in [0, 1, usize::MAX] {
        let result =
            futures_executor::block_on(LegacyOnly.read_prefix_bounded(Path::new("/file"), FileReadLimit::new(bytes)));
        assert!(matches!(result, Err(FsError::Unsupported)));
    }
}

#[test]
fn bounded_range_default_never_calls_any_legacy_read_method() {
    for offset in [0, 1, u64::MAX] {
        for bytes in [0, 1, usize::MAX] {
            let result = futures_executor::block_on(LegacyOnly.read_range_bounded(
                Path::new("/file"),
                offset,
                FileReadLimit::new(bytes),
            ));
            assert!(matches!(result, Err(FsError::Unsupported)));
        }
    }
}
