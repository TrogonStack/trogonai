//! What the runtime already fetched, for as long as it is worth keeping.
//!
//! Three ceilings hold the cache down, and all three evict least-recently-used:
//! how many pages it keeps, how much converted text it holds, and how much
//! bookkeeping the urls and media types add up to. The third exists because a
//! thousand entries of nothing but long urls costs real memory that the second
//! ceiling, which counts only content, never sees.
//!
//! An entry too large for the cache still replaces the one it supersedes. The
//! reference removes the old entry before it measures the new one, so a page
//! fetched again and found to have grown past a ceiling leaves nothing behind
//! rather than leaving a stale answer that would be served instead of the fresh
//! one.

use std::sync::Arc;
use std::time::SystemTime;

use trogonai_harness_host::Clock;
use trogonai_harness_types::HttpStatus;

use crate::web_fetch_content::{Kind, MAX_CONVERTED_CONTENT_BYTES};

mod constants;
use constants::ENTRY_OVERHEAD_BYTES;
pub use constants::{DEFAULT_MAX_CONVERTED_BYTES, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_METADATA_BYTES, TIME_TO_LIVE};

/// The binary a fetched page was written to, as a cached entry remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRef {
    /// Which store holds it.
    pub store_id: String,
    /// What the store calls it.
    pub handle: String,
    /// What a person is shown in place of the handle.
    pub display_path: String,
    /// How large it is.
    pub byte_count: usize,
}

impl ArtifactRef {
    /// What remembering this reference costs.
    fn weight(&self) -> usize {
        self.store_id.len() + self.handle.len() + self.display_path.len() + std::mem::size_of::<usize>()
    }
}

/// One fetched page, as the cache holds it and hands it back.
///
/// One owned type does both: what goes in is what comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPage {
    /// The url that was asked for.
    pub submitted_url: String,
    /// The url the response actually came from.
    pub final_url: String,
    /// What the server answered.
    pub status: HttpStatus,
    /// What the body was said to be.
    pub mime_type: String,
    /// How the runtime read the body.
    pub content_kind: Kind,
    /// The body, converted to what the model reads.
    pub converted_content: String,
    /// The binary the body was written to, when it was not text.
    pub artifact_ref: Option<ArtifactRef>,
}

impl CachedPage {
    /// What remembering everything but the content costs.
    fn metadata_weight(&self) -> usize {
        ENTRY_OVERHEAD_BYTES
            + self.submitted_url.len()
            + self.final_url.len()
            + self.mime_type.len()
            + self.artifact_ref.as_ref().map_or(0, ArtifactRef::weight)
    }
}

/// Why a page could not be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InsertError {
    /// The converted body is larger than the runtime converts at all.
    #[error("the converted page is larger than trogonai will hold")]
    ContentTooLarge,
}

/// The artifact store could not say whether it still holds something.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the artifact store could not be read: {0}")]
pub struct ArtifactStoreUnreadableError(pub String);
/// Former name of [`ArtifactStoreUnreadableError`].
pub type ArtifactStoreUnreadable = ArtifactStoreUnreadableError;

/// Whoever can say whether a fetched binary is still where it was put.
///
/// A trait because the store belongs to the session, which is built on top of
/// this crate. Only two questions are ever asked of it, and both are about
/// identity rather than content: which store this is, and whether it still holds
/// a handle. A cached entry naming an artifact in a store that has since been
/// replaced is an entry pointing at nothing, and serving it would hand the model
/// a path that no longer resolves.
pub trait ArtifactPresence {
    /// Which store this is.
    fn id(&self) -> &str;

    /// Whether the store still holds `handle`.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactStoreUnreadableError`] when the store cannot be asked, which
    /// is not the same answer as "no": a cache does not forget a page because a
    /// directory was briefly unreadable.
    fn contains(&self, handle: &str) -> Result<bool, ArtifactStoreUnreadableError>;
}

/// How much the cache may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    /// How much converted text it holds.
    pub max_converted_bytes: usize,
    /// How many pages it keeps.
    pub max_entries: usize,
    /// How much bookkeeping it holds.
    pub max_metadata_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_converted_bytes: DEFAULT_MAX_CONVERTED_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_metadata_bytes: DEFAULT_MAX_METADATA_BYTES,
        }
    }
}

/// One entry, and what the cache remembers about keeping it.
#[derive(Debug)]
struct Entry {
    page: CachedPage,
    expires_at: SystemTime,
    last_used: u64,
    metadata_weight: usize,
}

/// The pages the runtime fetched recently.
pub struct WebFetchCache {
    clock: Arc<dyn Clock>,
    limits: CacheLimits,
    entries: Vec<Entry>,
    converted_bytes: usize,
    metadata_bytes: usize,
    lru_tick: u64,
}

impl WebFetchCache {
    /// An empty cache holding as much as `limits` allows.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, limits: CacheLimits) -> Self {
        Self {
            clock,
            limits,
            entries: Vec::new(),
            converted_bytes: 0,
            metadata_bytes: 0,
            lru_tick: 0,
        }
    }

    /// The page fetched from `submitted_url`, when one is still worth serving.
    ///
    /// An entry naming an artifact is only served while the artifact is where it
    /// was left. A different store, no store at all, or a handle the store no
    /// longer holds all mean the same thing, and the entry goes rather than being
    /// handed over with a dangling path in it.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactStoreUnreadableError`] when the store could not be asked. The
    /// entry is kept: not knowing is not the same as knowing it is gone.
    pub fn lookup(
        &mut self,
        submitted_url: &str,
        artifacts: Option<&dyn ArtifactPresence>,
    ) -> Result<Option<CachedPage>, ArtifactStoreUnreadableError> {
        self.evict_expired();
        let Some(index) = self.index_of(submitted_url) else {
            return Ok(None);
        };

        if let Some(reference) = self.entries[index].page.artifact_ref.clone() {
            let Some(store) = artifacts.filter(|store| store.id() == reference.store_id) else {
                self.remove(index);
                return Ok(None);
            };
            if !store.contains(&reference.handle)? {
                self.remove(index);
                return Ok(None);
            }
        }

        self.lru_tick += 1;
        self.entries[index].last_used = self.lru_tick;
        Ok(Some(self.entries[index].page.clone()))
    }

    /// Keeps `page`, in place of whatever was held for the same url.
    ///
    /// A page that does not fit under the ceilings is not kept, and neither is
    /// the entry it replaced: a url fetched again has a fresh answer, and the
    /// stale one must not outlive it.
    ///
    /// # Errors
    ///
    /// Returns [`InsertError::ContentTooLarge`] when the converted body is larger
    /// than the runtime converts at all, which is a caller that converted more than it was
    /// allowed to rather than a cache that is full.
    pub fn insert(&mut self, page: CachedPage) -> Result<(), InsertError> {
        if page.converted_content.len() > MAX_CONVERTED_CONTENT_BYTES {
            return Err(InsertError::ContentTooLarge);
        }

        self.evict_expired();
        if let Some(index) = self.index_of(&page.submitted_url) {
            self.remove(index);
        }

        let metadata_weight = page.metadata_weight();
        if metadata_weight > self.limits.max_metadata_bytes
            || page.converted_content.len() > self.limits.max_converted_bytes
        {
            return Ok(());
        }

        self.lru_tick += 1;
        self.converted_bytes += page.converted_content.len();
        self.metadata_bytes += metadata_weight;
        self.entries.push(Entry {
            expires_at: self.clock.now() + TIME_TO_LIVE,
            last_used: self.lru_tick,
            metadata_weight,
            page,
        });
        self.evict_over_budget();
        Ok(())
    }

    /// How much converted text the cache is holding.
    #[must_use]
    pub const fn converted_bytes(&self) -> usize {
        self.converted_bytes
    }

    /// How much bookkeeping the cache is holding.
    #[must_use]
    pub const fn metadata_bytes(&self) -> usize {
        self.metadata_bytes
    }

    /// How many pages the cache is holding.
    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is holding nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn index_of(&self, submitted_url: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.page.submitted_url == submitted_url)
    }

    fn evict_expired(&mut self) {
        let now = self.clock.now();
        let mut index = 0;
        while index < self.entries.len() {
            if self.entries[index].expires_at > now {
                index += 1;
                continue;
            }
            self.remove(index);
        }
    }

    fn evict_over_budget(&mut self) {
        while self.entries.len() > self.limits.max_entries
            || self.converted_bytes > self.limits.max_converted_bytes
            || self.metadata_bytes > self.limits.max_metadata_bytes
        {
            let Some(index) = self.least_recently_used() else {
                return;
            };
            self.remove(index);
        }
    }

    fn least_recently_used(&self) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(index, _)| index)
    }

    fn remove(&mut self, index: usize) {
        let entry = self.entries.swap_remove(index);
        self.converted_bytes -= entry.page.converted_content.len();
        self.metadata_bytes -= entry.metadata_weight;
    }
}

impl std::fmt::Debug for WebFetchCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebFetchCache")
            .field("limits", &self.limits)
            .field("entries", &self.entries.len())
            .field("converted_bytes", &self.converted_bytes)
            .field("metadata_bytes", &self.metadata_bytes)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
