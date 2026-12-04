//! The reads of individual resources one server has already answered.
//!
//! A resource read is cached per URI, and a URI can be cached twice over: once
//! publicly, for anyone talking to the server, and once privately, for the one
//! authenticated identity the server answered. Deciding which of the two
//! applies costs an authentication round-trip, so the public half is tried
//! first and the private key is only worked out when a private candidate is
//! actually sitting there.

use crate::feature_cache::{CacheKey, CacheScope, Digest, Freshness, SnapshotMetadata, effective_freshness};
use crate::features::resources;

use super::catalog::{ResourceReadCacheEntry, ResourceReadResult, ToolCatalogSnapshot};
use super::feature_catalog::FeatureCatalogs;
use super::limits::MAX_RESOURCE_READ_CACHE_ENTRIES;

/// The read a server just answered, before anywhere is decided for it.
///
/// A read only becomes a cache entry once it is known which half of the cache
/// it belongs in, and that depends on what the server said about caching it.
/// Until then it is what arrived, who it arrived for, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedResourceRead {
    /// The contents the server handed over.
    pub result: resources::ReadResult,
    /// Which authenticated identity the server answered, when it answered one.
    pub auth_identity: Option<Digest>,
    /// What the clock said when the answer arrived.
    pub received_at_ms: u64,
}

/// Everything about one lookup that does not depend on which half of the cache
/// is being searched.
#[derive(Clone, Copy, Debug)]
pub struct ResourceReadLookup<'lookup> {
    /// Which server is being read from.
    pub server_name: &'lookup str,
    /// Which resource was asked for.
    pub uri: &'lookup str,
    /// Where a public answer to this read would be cached.
    pub public_key: CacheKey,
    /// Which authenticated identity is current.
    pub auth_generation: u64,
    /// What the clock says.
    pub now_ms: u64,
    /// Whether the caller wants the stale entry rather than the fresh one.
    ///
    /// A caller serving a stale answer while a refresh runs wants exactly the
    /// entry a fresh-only caller would skip, so the two are mutually exclusive
    /// rather than one being a widening of the other.
    pub allow_stale: bool,
}

impl ResourceReadLookup<'_> {
    fn accepts(&self, metadata: &SnapshotMetadata) -> bool {
        let freshness = effective_freshness(metadata, self.now_ms, false);
        if self.allow_stale {
            freshness != Freshness::Fresh
        } else {
            freshness == Freshness::Fresh
        }
    }
}

/// What searching the public half of the cache concluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicProbe {
    /// A public entry answered.
    Hit(
        /// The answer, ready to hand back.
        Box<ResourceReadResult>,
    ),
    /// Nothing answered, and nothing private is sitting there either.
    Miss,
    /// Nothing public answered, but a private entry for this URI exists, so the
    /// private key is worth working out.
    PrivateCandidate,
}

/// The reads one server has already answered, newest last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceReadCache {
    entries: Vec<ResourceReadCacheEntry>,
}

impl ResourceReadCache {
    /// An empty cache.
    #[must_use]
    pub const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// How many reads are remembered.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is remembered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every remembered read, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[ResourceReadCacheEntry] {
        &self.entries
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Invalidates reads without restarting in-flight or failed refresh bookkeeping.
    pub fn invalidate_all(&mut self) {
        for entry in &mut self.entries {
            if entry.metadata.freshness == Freshness::Fresh {
                entry.metadata.freshness = Freshness::Stale;
            }
        }
    }

    /// Searches the public half.
    #[must_use]
    pub fn probe_public(&self, lookup: ResourceReadLookup<'_>) -> PublicProbe {
        let mut has_private_candidate = false;
        for entry in &self.entries {
            if entry.uri != lookup.uri {
                continue;
            }
            if entry.metadata.scope == CacheScope::Private {
                has_private_candidate = true;
                continue;
            }
            if entry.metadata.key != lookup.public_key || !lookup.accepts(&entry.metadata) {
                continue;
            }
            return PublicProbe::Hit(Box::new(ResourceReadResult::from_cached(
                lookup.server_name,
                lookup.uri,
                &entry.result,
            )));
        }
        if has_private_candidate {
            PublicProbe::PrivateCandidate
        } else {
            PublicProbe::Miss
        }
    }

    /// Searches the private half, once the private key is known.
    ///
    /// A private entry fetched under an identity that has since been replaced
    /// is skipped rather than served, whatever its key says.
    #[must_use]
    pub fn lookup_private(&self, lookup: ResourceReadLookup<'_>, private_key: &CacheKey) -> Option<ResourceReadResult> {
        self.entries
            .iter()
            .find(|entry| {
                entry.uri == lookup.uri
                    && entry.metadata.scope == CacheScope::Private
                    && entry.metadata.key == *private_key
                    && entry.auth_generation == lookup.auth_generation
                    && lookup.accepts(&entry.metadata)
            })
            .map(|entry| ResourceReadResult::from_cached(lookup.server_name, lookup.uri, &entry.result))
    }

    /// The whole two-phase search, working the private key out only when a
    /// private candidate is actually there.
    ///
    /// # Errors
    ///
    /// Returns whatever working out the private key failed with.
    pub fn cached_read<E>(
        &self,
        lookup: ResourceReadLookup<'_>,
        private_key: impl FnOnce() -> Result<CacheKey, E>,
    ) -> Result<Option<ResourceReadResult>, E> {
        match self.probe_public(lookup) {
            PublicProbe::Hit(result) => Ok(Some(*result)),
            PublicProbe::Miss => Ok(None),
            PublicProbe::PrivateCandidate => Ok(self.lookup_private(lookup, &private_key()?)),
        }
    }

    /// A cache entry ran out of generations to count.
    ///
    /// Records a read, replacing the entry for the same URI when there is one
    /// and evicting the oldest when there is not and the cache is full.
    ///
    /// The generation of a replaced entry is carried forward and bumped, so a
    /// snapshot taken against the old entry can tell it has been replaced.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationExhaustedError`] when the entry being replaced has
    /// counted as far as it can.
    pub fn publish(&mut self, entry: PublishedResourceRead<'_>) -> Result<(), GenerationExhaustedError> {
        let mut generation = 1;
        let mut replacement_index = None;
        for (index, existing) in self.entries.iter().enumerate() {
            if existing.uri != entry.uri {
                continue;
            }
            generation = existing
                .metadata
                .catalog_generation
                .checked_add(1)
                .ok_or(GenerationExhaustedError)?;
            replacement_index = Some(index);
            break;
        }
        if let Some(index) = replacement_index {
            self.entries.remove(index);
        } else if self.entries.len() >= MAX_RESOURCE_READ_CACHE_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push(ResourceReadCacheEntry {
            uri: entry.uri.to_owned(),
            metadata: SnapshotMetadata {
                key: entry.key,
                connection_generation: entry.connection_generation,
                catalog_generation: generation,
                fetched_at_ms: entry.received_at_ms,
                expires_at_ms: entry.expires_at_ms,
                scope: entry.scope,
                freshness: Freshness::Fresh,
                refresh_attempt: 0,
                retry_at_ms: 0,
                content_digest: entry.content_digest,
                subscription: None,
            },
            result: entry.result.clone(),
            auth_generation: entry.auth_generation,
        });
        Ok(())
    }
}

/// A cache entry has been replaced as many times as a `u64` can count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("McpGenerationExhausted")]
pub struct GenerationExhaustedError;

/// One read, and everything decided about it, on its way into the cache.
#[derive(Clone, Copy, Debug)]
pub struct PublishedResourceRead<'read> {
    /// Which resource was read.
    pub uri: &'read str,
    /// What came back.
    pub result: &'read resources::ReadResult,
    /// Where the answer is cached.
    pub key: CacheKey,
    /// Which connection produced it.
    pub connection_generation: u64,
    /// When it arrived.
    pub received_at_ms: u64,
    /// When it stops being fresh.
    pub expires_at_ms: u64,
    /// Who may read it.
    pub scope: CacheScope,
    /// A digest of the contents.
    pub content_digest: Digest,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
}

/// Adds `uri` to `uris` unless it is already there.
pub fn append_unique_uri(uris: &mut Vec<String>, uri: &str) {
    if uris.iter().any(|candidate| candidate == uri) {
        return;
    }
    uris.push(uri.to_owned());
}

/// Makes every cached snapshot for one server expire at once.
///
/// A subscription taking over the job of saying when something changed cannot
/// vouch for anything learned before it existed, so everything learned before
/// it is expired rather than trusted.
pub fn expire_snapshots_for_subscription_handoff(
    tools: &mut ToolCatalogSnapshot,
    catalogs: &mut FeatureCatalogs,
    reads: &mut ResourceReadCache,
) {
    for metadata in [
        tools.metadata.as_mut(),
        catalogs.resources.metadata.as_mut(),
        catalogs.resource_templates.metadata.as_mut(),
        catalogs.prompts.metadata.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        metadata.expires_at_ms = 0;
    }
    reads.clear();
}

#[cfg(test)]
mod tests;
