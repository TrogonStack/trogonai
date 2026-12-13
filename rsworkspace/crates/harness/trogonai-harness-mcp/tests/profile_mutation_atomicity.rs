//! Profile persistence retains private-store publication failure semantics.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_trait::async_trait;
use futures_executor::block_on;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{DurableError, LeafName, Mode, PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_mcp::config_store::add_or_replace_local_server;
use trogonai_harness_mcp::config_store::{StoreError, save_configs_to_path};

struct PrivateFiles(PrivateStore);

#[async_trait]
impl FileSystem for PrivateFiles {
    async fn lock_private_file_mutation(
        &self,
        _: &Path,
        within: std::time::Duration,
    ) -> Result<trogonai_harness_host::private_state::PrivateFileLock, trogonai_harness_host::private_state::LockError>
    {
        let clock = trogonai_harness_host::memory::FixedClock::new();
        self.0
            .lock(
                &LeafName::new("profile.lock").unwrap(),
                within,
                &clock,
                &trogonai_harness_host::memory::FixedTimer::on(clock.clone()),
                &trogonai_harness_host::CancelToken::new(),
            )
            .await
    }
    async fn replace_private_file(&self, path: &Path, bytes: &[u8]) -> Result<(), DurableError> {
        let name = LeafName::new(path.file_name().unwrap().to_str().unwrap()).unwrap();
        self.0.replace(&name, bytes).await
    }
    async fn create_dir_all(&self, _: &Path) -> Result<(), FsError> {
        Ok(())
    }
    async fn read(&self, _: &Path) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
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
    async fn rename(&self, _: &Path, _: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }
    async fn canonicalize(&self, _: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }
    async fn read_link(&self, _: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }
    async fn entry_identity(&self, _: &Path) -> Result<trogonai_harness_types::FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}

#[test]
fn a_failed_profile_rename_keeps_old_bytes_and_discards_its_temporary() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("mcp.json", b"old".to_vec(), Mode::PRIVATE_FILE);
    dir.faults().fail_rename();
    let files = PrivateFiles(PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>));
    assert!(matches!(
        block_on(save_configs_to_path(&files, Path::new("/profile/mcp.json"), &[])),
        Err(StoreError::Durable(DurableError::NotWritten(_)))
    ));
    assert_eq!(dir.read("mcp.json").unwrap(), b"old");
    assert_eq!(dir.names(), vec!["mcp.json", "profile.lock"]);
}

#[test]
fn a_profile_published_before_directory_sync_failure_is_reported_indeterminate() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("mcp.json", b"old".to_vec(), Mode::PRIVATE_FILE);
    dir.put_file("profile.lock", Vec::new(), Mode::PRIVATE_FILE);
    dir.faults().fail_dir_sync();
    let files = PrivateFiles(PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>));
    assert!(matches!(
        block_on(save_configs_to_path(&files, Path::new("/profile/mcp.json"), &[])),
        Err(StoreError::Durable(DurableError::Indeterminate(_)))
    ));
    let bytes = dir.read("mcp.json").unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["mcp"].is_object());
    assert_eq!(dir.names(), vec!["mcp.json", "profile.lock"]);
}

#[test]
fn a_profile_cannot_be_published_beneath_a_regular_file() {
    block_on(async {
        for path in ["/profile/mcp.json", "/profile/nested/mcp.json"] {
            let files = MemoryFileSystem::new().with_file("/profile", "existing file");
            let result = add_or_replace_local_server(&files, Path::new(path), "new", &["bridge".into()]).await;
            assert!(
                matches!(result, Err(StoreError::Durable(DurableError::PathUnsafe))),
                "{result:?}"
            );
            assert!(matches!(files.read(Path::new(path)).await, Err(FsError::NotFound(_))));
            assert_eq!(files.read(Path::new("/profile")).await.unwrap(), b"existing file");
        }
    });
}
