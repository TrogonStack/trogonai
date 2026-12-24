//! Independent native processes serialize profile edits across replacement.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use futures_executor::block_on;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use trogonai_harness_host::private_state::{DurableError, LockError, PrivateFileLock};
use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_host_native::fs::NativeFileSystem;
use trogonai_harness_mcp::config_store::StoreError;
use trogonai_harness_mcp::config_store::{add_or_replace_local_server, load_config_from_path};

fn wait(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "missing signal: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
struct GatedFiles {
    inner: NativeFileSystem,
    root: PathBuf,
    first: bool,
}
#[async_trait]
impl FileSystem for GatedFiles {
    async fn lock_private_file_mutation(&self, path: &Path, within: Duration) -> Result<PrivateFileLock, LockError> {
        if !self.first {
            std::fs::write(self.root.join("second-attempt"), b"").unwrap();
        }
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
        if self.first {
            std::fs::write(self.root.join("first-read"), b"").unwrap();
            wait(&self.root.join("release"));
        }
        Ok(bytes)
    }
    async fn read(&self, p: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(p).await
    }
    async fn write(&self, p: &Path, b: &[u8]) -> Result<(), FsError> {
        self.inner.write(p, b).await
    }
    async fn metadata(&self, p: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(p).await
    }
    async fn read_dir(&self, p: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(p).await
    }
    async fn remove(&self, p: &Path) -> Result<(), FsError> {
        self.inner.remove(p).await
    }
    async fn remove_dir(&self, p: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(p).await
    }
    async fn create_dir_all(&self, p: &Path) -> Result<(), FsError> {
        FileSystem::create_dir_all(&self.inner, p).await
    }
    async fn rename(&self, p: &Path, q: &Path) -> Result<(), FsError> {
        self.inner.rename(p, q).await
    }
    async fn canonicalize(&self, p: &Path) -> Result<PathBuf, FsError> {
        self.inner.canonicalize(p).await
    }
    async fn read_link(&self, p: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(p).await
    }
    async fn entry_identity(&self, p: &Path) -> Result<trogonai_harness_types::FileIdentity, FsError> {
        self.inner.entry_identity(p).await
    }
}
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn mutation_child() {
    let Ok(root) = std::env::var("TROGONAI_AGENT_PROFILE_MUTATION_CHILD") else {
        return;
    };
    let root = PathBuf::from(root);
    let name = std::env::var("TROGONAI_AGENT_PROFILE_MUTATION_NAME").unwrap();
    let files = GatedFiles {
        inner: NativeFileSystem,
        root: root.clone(),
        first: name == "first",
    };
    block_on(add_or_replace_local_server(
        &files,
        &root.join("mcp.json"),
        &name,
        &["bridge".into()],
    ))
    .unwrap();
}
#[test]
fn independent_process_additions_survive_atomic_replacement() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("trogonai-profile-mutation-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    block_on(add_or_replace_local_server(
        &NativeFileSystem,
        &root.join("mcp.json"),
        "old",
        &["bridge".into()],
    ))
    .unwrap();
    let spawn = |name| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mutation_child", "--nocapture"])
            .env("TROGONAI_AGENT_PROFILE_MUTATION_CHILD", &root)
            .env("TROGONAI_AGENT_PROFILE_MUTATION_NAME", name)
            .spawn()
            .unwrap()
    };
    let mut first = spawn("first");
    wait(&root.join("first-read"));
    assert!(matches!(
        block_on(NativeFileSystem.lock_private_file_mutation(&root.join("mcp.json"), Duration::ZERO)),
        Err(LockError::Busy)
    ));
    let mut second = spawn("second");
    wait(&root.join("second-attempt"));
    std::fs::write(root.join("release"), b"").unwrap();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    let mut names: Vec<_> = block_on(load_config_from_path(&NativeFileSystem, &root.join("mcp.json")))
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    names.sort();
    assert_eq!(names, ["first", "old", "second"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_lock_identities_refuse_without_changing_the_profile() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("trogonai-profile-lock-refusal-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("mcp.json");
    let bytes = br#"{"mcp":{"old":{"command":"bridge"}}}"#;
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let decoy = root.join("decoy");
    std::fs::write(&decoy, b"untouched").unwrap();
    std::fs::set_permissions(&decoy, std::fs::Permissions::from_mode(0o600)).unwrap();
    let lock = root.join(".trogonai-private-mutation.lock");
    for hard in [false, true] {
        if hard {
            std::fs::hard_link(&decoy, &lock).unwrap();
        } else {
            symlink(&decoy, &lock).unwrap();
        }
        assert!(
            block_on(add_or_replace_local_server(
                &NativeFileSystem,
                &path,
                "new",
                &["bridge".into()]
            ))
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read(&decoy).unwrap(), b"untouched");
        std::fs::remove_file(&lock).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn contention_reports_busy_without_publishing() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("trogonai-profile-contention-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("mcp.json");
    block_on(add_or_replace_local_server(
        &NativeFileSystem,
        &path,
        "old",
        &["bridge".into()],
    ))
    .unwrap();
    let old = std::fs::read(&path).unwrap();
    let guard = block_on(NativeFileSystem.lock_private_file_mutation(&path, Duration::ZERO)).unwrap();
    let start = Instant::now();
    let result = block_on(add_or_replace_local_server(
        &NativeFileSystem,
        &path,
        "new",
        &["bridge".into()],
    ));
    assert!(matches!(result, Err(StoreError::Lock(LockError::Busy))));
    assert_eq!(std::fs::read(&path).unwrap(), old);
    // This generous guard detects a broken deadline separately from mutation correctness.
    assert!(start.elapsed() < Duration::from_secs(15));
    drop(guard);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unsafe_or_uneditable_profiles_keep_original_bytes() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("trogonai-profile-safety-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let target = root.join("target.json");
    let profile = root.join("mcp.json");
    let old = br#"{"mcp":{"old":{"command":"bridge"}}}"#;
    std::fs::write(&target, old).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    let add = |p: &Path| {
        block_on(add_or_replace_local_server(
            &NativeFileSystem,
            p,
            "new",
            &["bridge".into()],
        ))
    };
    for hard in [false, true] {
        if hard {
            std::fs::hard_link(&target, &profile).unwrap();
        } else {
            symlink(&target, &profile).unwrap();
        }
        assert!(add(&profile).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), old);
        std::fs::remove_file(&profile).unwrap();
    }
    std::fs::write(&profile, old).unwrap();
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(add(&profile).is_err());
    assert_eq!(std::fs::read(&profile).unwrap(), old);
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o600)).unwrap();
    for bytes in [
        b"broken".as_slice(),
        br#"{"mcp":{"old":{"command":"bridge"}},"MCP-Servers":{"shadow":{"command":"bridge"}}}"#.as_slice(),
    ] {
        std::fs::write(&profile, bytes).unwrap();
        assert!(add(&profile).is_err());
        assert_eq!(std::fs::read(&profile).unwrap(), bytes);
    }
    let linked_parent = root.join("linked");
    symlink(&root, &linked_parent).unwrap();
    assert!(add(&linked_parent.join("target.json")).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), old);
    std::fs::remove_dir_all(root).unwrap();
}
