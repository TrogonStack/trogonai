//! Persisted workspace file index for instant @-completion on launch.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use trogonai_harness_host::FileReadLimit;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_text::is_terminal_safe;

use crate::access::AccessScope;
use crate::file_index::{CandidateKind, MAX_INDEXED_FILES, MAX_PATH_LEN, SHA256_DIGEST_LEN, roots_digest};
use crate::indexed_path::IndexedPath;
use crate::root::WorkspaceRoot;

mod constants;
pub use constants::{MAGIC, MAX_BYTES};

/// A cache entry that survived validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFileIndex {
    /// When the index was written, in milliseconds since the Unix epoch.
    pub written_at_ms: i64,
    /// Every path the cache offers, owned.
    pub entries: Vec<IndexedPath>,
}

/// Why a cache write refused to finish.
#[derive(Debug, thiserror::Error)]
pub enum CacheSaveError {
    /// The JSON payload alone would exceed the cache size limit.
    #[error("the file index cache would exceed the size limit")]
    TooLarge,
    /// The host refused the write.
    #[error("the cache could not be written: {0}")]
    Host(FsError),
}

#[derive(Debug, Deserialize)]
struct Payload {
    written_at_ms: i64,
    roots: Vec<String>,
    entries: Vec<PayloadEntry>,
}

#[derive(Debug, Deserialize)]
struct PayloadEntry {
    path: String,
    kind: u8,
}

/// The digest of every root in a scope.
#[must_use]
pub fn scope_roots_digest(scope: &AccessScope) -> [u8; SHA256_DIGEST_LEN] {
    roots_digest(
        &scope
            .roots()
            .iter()
            .map(WorkspaceRoot::as_path)
            .map(|path| path.as_os_str().as_encoded_bytes())
            .collect::<Vec<_>>(),
    )
}

fn cache_key_hex(digest: [u8; SHA256_DIGEST_LEN]) -> String {
    trogonai_harness_types::hex::encode(&digest)
}

#[cfg(test)]
fn cache_path(home: &str, roots: &[impl AsRef<[u8]>]) -> PathBuf {
    let key = cache_key_hex(roots_digest(roots));
    PathBuf::from(home)
        .join(".trogonai-agent")
        .join("file-index")
        .join(format!("{key}.idx"))
}

fn profile_cache_path(profile: &trogonai_harness_types::Profile, roots: &[impl AsRef<[u8]>]) -> PathBuf {
    profile
        .root()
        .join("file-index")
        .join(format!("{}.idx", cache_key_hex(roots_digest(roots))))
}

fn root_strings(scope: &AccessScope) -> Vec<String> {
    scope
        .roots()
        .iter()
        .map(|root| root.as_path().to_string_lossy().into_owned())
        .collect()
}

fn millis_since_epoch(clock: &dyn Clock) -> i64 {
    match clock.now().duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |millis| -millis),
    }
}

/// Loads the persisted index for `scope` under `$HOME`, or nothing when absent,
/// unreadable, or invalid. All validation failures degrade to a rescan.
pub async fn load(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    scope: &AccessScope,
) -> Option<CachedFileIndex> {
    let profile = trogonai_harness_host::selected_profile(environment).ok().flatten()?;
    load_from_profile(files, &profile, scope).await
}

/// Loads from an explicit home directory (tests and non-`HOME` callers).
pub async fn load_from(files: &dyn FileSystem, home: &str, scope: &AccessScope) -> Option<CachedFileIndex> {
    load_from_profile(files, &trogonai_harness_types::Profile::in_home(home), scope).await
}

async fn load_from_profile(
    files: &dyn FileSystem,
    profile: &trogonai_harness_types::Profile,
    scope: &AccessScope,
) -> Option<CachedFileIndex> {
    let roots = root_strings(scope);
    let path = profile_cache_path(profile, &roots);
    match load_path(files, &path, &roots).await {
        Ok(value) => value,
        Err(FsError::NotFound(_)) => None,
        Err(_) => None,
    }
}

async fn load_path(files: &dyn FileSystem, path: &Path, roots: &[String]) -> Result<Option<CachedFileIndex>, FsError> {
    let metadata = match files.metadata(path).await {
        Ok(metadata) => metadata,
        Err(FsError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file || metadata.is_dir || metadata.len > MAX_BYTES as u64 {
        return Ok(None);
    }

    let bytes = files
        .read_prefix_bounded(path, FileReadLimit::new(MAX_BYTES + 1))
        .await?;
    if bytes.len() > MAX_BYTES {
        return Ok(None);
    }
    if bytes.len() < MAGIC.len() + SHA256_DIGEST_LEN || !bytes.starts_with(MAGIC.as_bytes()) {
        return Ok(None);
    }
    let payload = &bytes[MAGIC.len() + SHA256_DIGEST_LEN..];
    let digest = Sha256::digest(payload);
    if digest.as_slice() != &bytes[MAGIC.len()..MAGIC.len() + SHA256_DIGEST_LEN] {
        return Ok(None);
    }

    let parsed: Payload = match serde_json::from_slice(payload) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    if parsed.written_at_ms < 0 || parsed.roots.is_empty() {
        return Ok(None);
    }
    if parsed.entries.len() > MAX_INDEXED_FILES || parsed.roots.len() != roots.len() {
        return Ok(None);
    }
    for (cached, expected) in parsed.roots.iter().zip(roots.iter()) {
        if cached != expected {
            return Ok(None);
        }
    }

    let mut entries = Vec::with_capacity(parsed.entries.len());
    for entry in parsed.entries {
        if entry.path.is_empty() || entry.path.len() > MAX_PATH_LEN {
            return Ok(None);
        }
        if !is_terminal_safe(entry.path.as_bytes()) {
            return Ok(None);
        }
        let kind = match entry.kind {
            0 => CandidateKind::File,
            1 => CandidateKind::Directory,
            _ => return Ok(None),
        };
        entries.push(IndexedPath::new(entry.path, kind));
    }

    Ok(Some(CachedFileIndex {
        written_at_ms: parsed.written_at_ms,
        entries,
    }))
}

/// Persists the index for `scope` under `$HOME`. Best-effort by contract:
/// callers log and continue on failure because the in-memory index is already
/// complete.
pub async fn save(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    clock: &dyn Clock,
    scope: &AccessScope,
    entries: &[IndexedPath],
) -> Result<(), CacheSaveError> {
    let Some(profile) = trogonai_harness_host::selected_profile(environment).ok().flatten() else {
        return Ok(());
    };
    save_to_profile(files, &profile, clock, scope, entries).await
}

/// Saves under an explicit home directory (tests and non-`HOME` callers).
pub async fn save_to(
    files: &dyn FileSystem,
    home: &str,
    clock: &dyn Clock,
    scope: &AccessScope,
    entries: &[IndexedPath],
) -> Result<(), CacheSaveError> {
    save_to_profile(
        files,
        &trogonai_harness_types::Profile::in_home(home),
        clock,
        scope,
        entries,
    )
    .await
}

async fn save_to_profile(
    files: &dyn FileSystem,
    profile: &trogonai_harness_types::Profile,
    clock: &dyn Clock,
    scope: &AccessScope,
    entries: &[IndexedPath],
) -> Result<(), CacheSaveError> {
    let roots = root_strings(scope);
    if roots.is_empty() {
        return Ok(());
    }
    let path = profile_cache_path(profile, &roots);
    if entries.is_empty() {
        // An empty index paints nothing, so never create one. If a prior scan
        // persisted entries and the workspace is now empty, drop the stale file
        // instead of serving ghosts.
        let _ = files.remove(&path).await;
        return Ok(());
    }

    let filtered = filtered_entries(entries);
    let payload = build_payload(clock, &roots, &filtered)?;
    let mut out = Vec::with_capacity(MAGIC.len() + SHA256_DIGEST_LEN + payload.len());
    out.extend_from_slice(MAGIC.as_bytes());
    let digest = Sha256::digest(&payload);
    out.extend_from_slice(&digest);
    out.extend_from_slice(&payload);

    if let Some(parent) = path.parent() {
        files.create_dir_all(parent).await.map_err(CacheSaveError::Host)?;
    }

    let temp = temp_path(&path);
    files.write(&temp, &out).await.map_err(CacheSaveError::Host)?;
    files.rename(&temp, &path).await.map_err(CacheSaveError::Host)?;
    let _ = files.remove(&temp).await;
    Ok(())
}

fn filtered_entries(entries: &[IndexedPath]) -> Vec<&IndexedPath> {
    entries
        .iter()
        .filter(|entry| {
            !entry.path().is_empty() && entry.path().len() <= MAX_PATH_LEN && is_terminal_safe(entry.path().as_bytes())
        })
        .collect()
}

fn build_payload(clock: &dyn Clock, roots: &[String], entries: &[&IndexedPath]) -> Result<Vec<u8>, CacheSaveError> {
    let mut payload = format!("{{\"written_at_ms\":{},\"roots\":", millis_since_epoch(clock));
    #[expect(clippy::expect_used, reason = "a slice of strings always serializes as JSON")]
    let roots = serde_json::to_string(roots).expect("roots serialize");
    payload.push_str(&roots);
    payload.push_str(",\"entries\":[");
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            payload.push(',');
        }
        let kind = match entry.kind() {
            CandidateKind::File => 0,
            CandidateKind::Directory => 1,
        };
        payload.push_str("{\"path\":");
        #[expect(clippy::expect_used, reason = "a string always serializes as JSON")]
        let path = serde_json::to_string(entry.path()).expect("path serializes as JSON string");
        payload.push_str(&path);
        payload.push_str(&format!(",\"kind\":{kind}}}"));
        if payload.len() > MAX_BYTES {
            return Err(CacheSaveError::TooLarge);
        }
    }
    payload.push_str("]}");
    if payload.len() > MAX_BYTES {
        return Err(CacheSaveError::TooLarge);
    }
    Ok(payload.into_bytes())
}

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| format!("{}.tmp", name.to_string_lossy()))
        .unwrap_or_else(|| "file-index.tmp".to_owned());
    path.with_file_name(name)
}

#[cfg(test)]
mod tests;
