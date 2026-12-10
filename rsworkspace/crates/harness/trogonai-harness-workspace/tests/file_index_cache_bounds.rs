#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Cache admission must use acquired bytes even when metadata is stale.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use trogonai_harness_host::{FileReadLimit, FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::file_index_cache::{MAGIC, MAX_BYTES, load_from};
use trogonai_harness_workspace::{AccessScope, WorkspaceRoot};

#[derive(Debug, Default)]
struct Reads {
    whole: usize,
    prefixes: Vec<usize>,
}

struct GrowingCache {
    bytes: Arc<Vec<u8>>,
    metadata_len: u64,
    reads: Arc<Mutex<Reads>>,
}

#[async_trait]
impl FileSystem for GrowingCache {
    async fn read(&self, _: &Path) -> Result<Vec<u8>, FsError> {
        self.reads.lock().unwrap().whole += 1;
        Ok(self.bytes.as_ref().clone())
    }

    async fn read_prefix(&self, _: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.reads.lock().unwrap().prefixes.push(limit);
        Ok(self.bytes[..self.bytes.len().min(limit)].to_vec())
    }

    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.read_prefix(path, limit.get()).await
    }

    async fn metadata(&self, _: &Path) -> Result<Metadata, FsError> {
        Ok(Metadata {
            is_dir: false,
            is_file: true,
            len: self.metadata_len,
            modified: None,
        })
    }

    async fn write(&self, _: &Path, _: &[u8]) -> Result<(), FsError> {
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
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        Ok(path.to_path_buf())
    }
    async fn read_link(&self, _: &Path) -> Result<Option<PathBuf>, FsError> {
        Ok(None)
    }
    async fn entry_identity(&self, _: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}

fn signed_cache(total_bytes: usize, cached_root: &str) -> Vec<u8> {
    let mut payload = serde_json::to_vec(&serde_json::json!({
        "written_at_ms": 1,
        "roots": [cached_root],
        "entries": [{"path": "kept.txt", "kind": 0}],
    }))
    .unwrap();
    let framing = MAGIC.len() + 32;
    payload.resize(total_bytes.max(payload.len() + framing) - framing, b' ');
    let mut bytes = Vec::with_capacity(framing + payload.len());
    bytes.extend_from_slice(MAGIC.as_bytes());
    bytes.extend_from_slice(&Sha256::digest(&payload));
    bytes.extend_from_slice(&payload);
    bytes
}

fn host(bytes: Vec<u8>, metadata_len: u64) -> GrowingCache {
    GrowingCache {
        bytes: Arc::new(bytes),
        metadata_len,
        reads: Arc::default(),
    }
}

fn scope() -> AccessScope {
    AccessScope::primary_only(WorkspaceRoot::new("/w").unwrap())
}

#[test]
fn a_valid_cache_that_grows_past_the_byte_limit_is_not_adopted() {
    block_on(async {
        let files = host(signed_cache(MAX_BYTES + 1, "/w"), 128);
        let result = load_from(&files, "/home", &scope()).await;
        assert!(result.is_none(), "signed valid JSON beyond MAX_BYTES must be rejected");
    });
}

#[test]
fn cache_loading_never_requests_an_unrestricted_file_read() {
    block_on(async {
        let files = host(signed_cache(256, "/w"), 256);
        let result = load_from(&files, "/home", &scope()).await.expect("valid small cache");
        assert_eq!(result.entries[0].path(), "kept.txt");
        let reads = files.reads.lock().unwrap();
        assert_eq!(
            reads.whole, 0,
            "metadata admission must not permit an unrestricted read"
        );
        assert_eq!(reads.prefixes, [MAX_BYTES + 1]);
    });
}

#[test]
fn a_valid_cache_exactly_at_the_byte_limit_is_adopted() {
    block_on(async {
        let files = host(signed_cache(MAX_BYTES, "/w"), MAX_BYTES as u64);
        let result = load_from(&files, "/home", &scope())
            .await
            .expect("exact limit remains readable");
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].path(), "kept.txt");
    });
}

#[test]
fn oversized_metadata_prevents_any_cache_acquisition() {
    block_on(async {
        let files = host(signed_cache(256, "/w"), MAX_BYTES as u64 + 1);
        assert!(load_from(&files, "/home", &scope()).await.is_none());
        let reads = files.reads.lock().unwrap();
        assert_eq!(reads.whole, 0);
        assert!(reads.prefixes.is_empty());
    });
}

#[test]
fn bounded_cache_admission_still_checks_roots_and_the_digest() {
    block_on(async {
        let files = host(signed_cache(256, "/other"), 256);
        assert!(load_from(&files, "/home", &scope()).await.is_none());
        let mut tampered = signed_cache(256, "/w");
        tampered[MAGIC.len()] ^= 1;
        let files = host(tampered, 256);
        assert!(load_from(&files, "/home", &scope()).await.is_none());
    });
}
