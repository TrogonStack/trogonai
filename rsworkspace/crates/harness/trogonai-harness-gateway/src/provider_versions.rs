//! Which client release a provider expects, remembered between lookups.
//!
//! File I/O goes through [`PrivateStore`], so the same logic runs in tests with
//! an in-memory host and in production with whatever directory the embedder
//! opened at `HOME`. When no store is supplied, as on builds with no profile,
//! resolution is fetch-only.

use std::fmt::Write as _;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use trogonai_harness_host::private_state::{DurableError, LeafName, PrivateFileHandle, PrivateStore};
use trogonai_harness_host::{Tracer, trace_log};

mod constants;
pub use constants::REFRESH_INTERVAL;
use constants::{CACHE_DIR, MAX_CACHE_BYTES, TRACE_SCOPE, WRITE_CANNOT_FAIL};
#[cfg(test)]
use trogonai_harness_types::Profile;
use trogonai_harness_upgrade::Version;

/// Which upstream client a version lookup is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    /// OpenAI Codex.
    Codex,
    /// xAI Grok CLI.
    Grok,
}

/// Why a provider version could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderVersionError {
    /// The caller stopped waiting.
    #[error("the provider version lookup was cancelled")]
    Cancelled,
    /// No version could be fetched and nothing valid was cached.
    #[error("no provider version is available")]
    Unavailable,
}

/// A cache file that cannot be read as a version record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the provider version cache is not readable")]
pub struct InvalidProviderVersionCacheError;
/// Former name of [`InvalidProviderVersionCacheError`].
pub type InvalidProviderVersionCache = InvalidProviderVersionCacheError;

/// Reads a release version from text, trimming only ASCII whitespace bytes.
#[must_use]
pub fn parse_version(raw: &str) -> Option<Version> {
    let trimmed = raw.trim_matches(|byte| matches!(byte, ' ' | '\t' | '\r' | '\n'));
    Version::parse(trimmed).ok()
}

/// What a successful upstream lookup returns.
#[async_trait]
pub trait ProviderVersionFetcher: Send + Sync {
    /// Fetches the current release for `provider`.
    async fn fetch(&self, provider: Provider) -> Result<Version, ProviderVersionError>;
}

/// Resolves `provider`'s version, using a cache when one is available.
///
/// # Errors
///
/// [`ProviderVersionError::Cancelled`] when the fetcher reports cancellation.
/// [`ProviderVersionError::Unavailable`] when the fetcher fails and no fresh
/// cache entry exists.
pub async fn resolve(
    provider: Provider,
    fetcher: &dyn ProviderVersionFetcher,
    home: Option<&PrivateStore>,
    now_ms: i64,
    tracer: &Tracer,
) -> Result<Version, ProviderVersionError> {
    let cached = match home {
        Some(store) => load_cached(store, provider, tracer).await?,
        None => None,
    };

    if let Some(entry) = cached.as_ref().filter(|entry| entry.fresh(now_ms)) {
        return Ok(entry.version.clone());
    }

    let version = match fetcher.fetch(provider).await {
        Ok(version) => version,
        Err(ProviderVersionError::Cancelled) => return Err(ProviderVersionError::Cancelled),
        Err(ProviderVersionError::Unavailable) => {
            if let Some(previous) = cached {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "provider version lookup unavailable provider={provider:?}; using cached version={}",
                    previous.version.as_str()
                );
                if let Some(store) = home {
                    let entry = CachedEntry {
                        version: previous.version.clone(),
                        checked_at_ms: now_ms,
                    };
                    if let Err(error) = save_cached(store, provider, &entry).await {
                        trace_log!(
                            tracer,
                            TRACE_SCOPE,
                            "provider version cache write failed provider={provider:?} err={error}"
                        );
                    }
                }
                return Ok(previous.version);
            }
            return Err(ProviderVersionError::Unavailable);
        }
    };

    if let Some(store) = home {
        let entry = CachedEntry {
            version: version.clone(),
            checked_at_ms: now_ms,
        };
        if let Err(error) = save_cached(store, provider, &entry).await {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "provider version cache write failed provider={provider:?} err={error}"
            );
        }
    }

    Ok(version)
}

/// One row read from or written to a cache file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedEntry {
    version: Version,
    checked_at_ms: i64,
}

impl CachedEntry {
    fn fresh(&self, now_ms: i64) -> bool {
        let Some(age) = now_ms.checked_sub(self.checked_at_ms) else {
            return false;
        };
        age >= 0 && Duration::from_millis(age as u64) < REFRESH_INTERVAL
    }
}

#[derive(Debug, Deserialize)]
struct CacheRecord {
    version: String,
    checked_at_ms: i64,
}

fn cache_file(provider: Provider) -> &'static str {
    match provider {
        Provider::Codex => "codex.json",
        Provider::Grok => "grok.json",
    }
}

async fn cache_dir(home: &PrivateStore) -> Result<Option<PrivateStore>, DurableError> {
    let profile = home.profile_directory();
    let Some(profile) = home.existing_child(&profile).await? else {
        return Ok(None);
    };
    let versions = LeafName::new(CACHE_DIR).expect("static leaf");
    profile.existing_child(&versions).await
}

async fn cache_dir_or_create(home: &PrivateStore) -> Result<PrivateStore, DurableError> {
    let profile = home.child(&home.profile_directory()).await?;
    profile.child(&LeafName::new(CACHE_DIR).expect("static leaf")).await
}

async fn load_cached(
    home: &PrivateStore,
    provider: Provider,
    tracer: &Tracer,
) -> Result<Option<CachedEntry>, ProviderVersionError> {
    let dir = match cache_dir(home).await {
        Ok(dir) => dir,
        Err(error) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "provider version cache unreadable provider={provider:?} err={error}"
            );
            return Ok(None);
        }
    };
    let Some(dir) = dir else {
        return Ok(None);
    };
    match read_cached(&dir, provider).await {
        Ok(entry) => Ok(Some(entry)),
        Err(error) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "provider version cache unreadable provider={provider:?} err={error}"
            );
            Ok(None)
        }
    }
}

async fn save_cached(home: &PrivateStore, provider: Provider, entry: &CachedEntry) -> Result<(), DurableError> {
    let dir = cache_dir_or_create(home).await?;
    write_cached(&dir, provider, entry).await
}

/// Reads one provider's cache file from an already-open cache directory.
///
/// Exposed for tests that mount the cache directory directly.
pub(crate) async fn read_cached(
    dir: &PrivateStore,
    provider: Provider,
) -> Result<CachedEntry, InvalidProviderVersionCacheError> {
    let name = LeafName::new(cache_file(provider)).expect("static leaf");
    let Some(file) = dir
        .handle()
        .open_child_file(&name)
        .await
        .map_err(|_| InvalidProviderVersionCacheError)?
    else {
        return Err(InvalidProviderVersionCacheError);
    };
    read_cached_file(file).await
}

async fn read_cached_file(file: Box<dyn PrivateFileHandle>) -> Result<CachedEntry, InvalidProviderVersionCacheError> {
    let stat = file.stat().await.map_err(|_| InvalidProviderVersionCacheError)?;
    if !stat.is_lone_file() {
        return Err(InvalidProviderVersionCacheError);
    }
    let bytes = file
        .read_all(MAX_CACHE_BYTES)
        .await
        .map_err(|_| InvalidProviderVersionCacheError)?;
    let record: CacheRecord = serde_json::from_slice(&bytes).map_err(|_| InvalidProviderVersionCacheError)?;
    let version = parse_version(&record.version).ok_or(InvalidProviderVersionCacheError)?;
    Ok(CachedEntry {
        version,
        checked_at_ms: record.checked_at_ms,
    })
}

/// Writes one provider's cache file into an already-open cache directory.
pub(crate) async fn write_cached(
    dir: &PrivateStore,
    provider: Provider,
    entry: &CachedEntry,
) -> Result<(), DurableError> {
    let mut text = String::new();
    writeln!(
        text,
        "{{\"version\":\"{}\",\"checked_at_ms\":{}}}",
        entry.version.as_str(),
        entry.checked_at_ms
    )
    .expect(WRITE_CANNOT_FAIL);
    let name = LeafName::new(cache_file(provider)).expect("static leaf");
    dir.replace(&name, text.as_bytes()).await
}

#[cfg(test)]
mod tests;
