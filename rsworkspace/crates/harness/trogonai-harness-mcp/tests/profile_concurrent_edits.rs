//! Concurrent public profile edits retain every successful addition.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use async_trait::async_trait;
use futures_executor::block_on;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::DurableError;
use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_mcp::command_provider::AddIntent;
use trogonai_harness_mcp::config_store::{StoreError, save_configs_to_path};
use trogonai_harness_mcp::config_store::{add_or_replace_local_server, load_config_from_path};
use trogonai_harness_mcp::config_store::{add_profile_server_at_path, remove_server_from_path};

struct YieldingFiles {
    inner: MemoryFileSystem,
    yielded: AtomicBool,
}
#[async_trait]
impl FileSystem for YieldingFiles {
    async fn lock_private_file_mutation(
        &self,
        path: &Path,
        within: std::time::Duration,
    ) -> Result<trogonai_harness_host::private_state::PrivateFileLock, trogonai_harness_host::private_state::LockError>
    {
        self.inner.lock_private_file_mutation(path, within).await
    }
    async fn validate_private_file_mutation(&self, path: &Path) -> Result<(), DurableError> {
        self.inner.validate_private_file_mutation(path).await
    }
    async fn replace_private_file(&self, path: &Path, bytes: &[u8]) -> Result<(), DurableError> {
        self.inner.replace_private_file(path, bytes).await
    }
    async fn read_prefix(&self, path: &Path, max: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.read_prefix(path, max).await?;
        if !self.yielded.swap(true, Ordering::SeqCst) {
            let mut pending = true;
            futures_util::future::poll_fn(|cx| {
                if std::mem::take(&mut pending) {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
        }
        Ok(bytes)
    }
    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(_path).await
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
fn overlapping_successful_additions_retain_old_and_both_new_servers() {
    block_on(async {
        let files = YieldingFiles {
            inner: MemoryFileSystem::new().with_file("/profile/mcp.json", r#"{"mcp":{"old":{"command":"bridge"}}}"#),
            yielded: AtomicBool::new(false),
        };
        let path = Path::new("/profile/mcp.json");
        let command = vec!["bridge".into()];
        let (a, b) = futures_util::future::join(
            add_or_replace_local_server(&files, path, "first", &command),
            add_or_replace_local_server(&files, path, "second", &command),
        )
        .await;
        a.expect("first addition succeeds");
        b.expect("second addition succeeds");
        let mut names: Vec<_> = load_config_from_path(&files, path)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        names.sort();
        assert_eq!(names, ["first", "old", "second"]);
    });
}

#[test]
fn overlapping_remove_and_slack_add_preserve_both_effects() {
    block_on(async {
        let files = YieldingFiles {
            inner: MemoryFileSystem::new().with_file(
                "/profile/mcp.json",
                r#"{"mcp":{"old":{"command":"bridge"},"keep":{"command":"bridge"}}}"#,
            ),
            yielded: AtomicBool::new(false),
        };
        let path = Path::new("/profile/mcp.json");
        let (removed, added) = futures_util::future::join(
            remove_server_from_path(&files, path, "old"),
            add_profile_server_at_path(
                &files,
                path,
                AddIntent::Slack {
                    client_id: "client".into(),
                    client_secret_env: "SLACK_SECRET".into(),
                    callback_port: None,
                },
            ),
        )
        .await;
        assert!(removed.unwrap());
        added.unwrap();
        let mut names: Vec<_> = load_config_from_path(&files, path)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        names.sort();
        assert_eq!(names, ["keep", "slack"]);
    });
}
#[test]
fn unsupported_hosts_refuse_profile_publication() {
    assert!(matches!(
        block_on(save_configs_to_path(
            &trogonai_harness_host::fs::NoFileSystem,
            Path::new("/profile/mcp.json"),
            &[]
        )),
        Err(StoreError::Lock(
            trogonai_harness_host::private_state::LockError::Unsupported
        ))
    ));
}
