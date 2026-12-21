//! The three feature catalogs a server publishes, and what the runtime knows
//! about each of them.

use trogonai_harness_host::{Tracer, trace_log};

use crate::feature_cache::{CacheScope, Digest, SnapshotMetadata};
use crate::features::common::CacheScope as FeatureCacheScope;
use crate::features::{prompts, resources};

use super::catalog::{
    FeatureCatalogKind, PromptCatalogSnapshot, ResourceCatalogSnapshot, ResourceTemplateCatalogSnapshot,
};
use super::digest::{digest_prompts, digest_resource_templates, digest_resources};

mod constants;
use constants::TRACE_SCOPE;

/// The catalog a server just answered `resources/list` with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedResources {
    /// Every resource the server listed.
    pub catalog: resources::ResourceCatalog,
    /// Which authenticated identity produced it, when it is identity-specific.
    pub auth_identity: Option<Digest>,
}

/// The catalog a server just answered `resources/templates/list` with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedResourceTemplates {
    /// Every template the server listed.
    pub catalog: resources::TemplateCatalog,
    /// Which authenticated identity produced it, when it is identity-specific.
    pub auth_identity: Option<Digest>,
}

/// The catalog a server just answered `prompts/list` with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedPrompts {
    /// Every prompt the server listed.
    pub catalog: prompts::Catalog,
    /// Which authenticated identity produced it, when it is identity-specific.
    pub auth_identity: Option<Digest>,
}

/// Whichever of the three catalogs a fetch just produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchedFeatureCatalog {
    /// A `resources/list` answer.
    Resources(FetchedResources),
    /// A `resources/templates/list` answer.
    ResourceTemplates(FetchedResourceTemplates),
    /// A `prompts/list` answer.
    Prompts(FetchedPrompts),
}

const fn cache_scope_of(scope: FeatureCacheScope) -> CacheScope {
    match scope {
        FeatureCacheScope::Private => CacheScope::Private,
        FeatureCacheScope::Public => CacheScope::Public,
    }
}

impl FetchedFeatureCatalog {
    /// Which of the three catalogs this is.
    pub const fn kind(&self) -> FeatureCatalogKind {
        match self {
            Self::Resources(_) => FeatureCatalogKind::Resources,
            Self::ResourceTemplates(_) => FeatureCatalogKind::ResourceTemplates,
            Self::Prompts(_) => FeatureCatalogKind::Prompts,
        }
    }

    /// Who may cache what was fetched.
    pub const fn scope(&self) -> CacheScope {
        match self {
            Self::Resources(value) => cache_scope_of(value.catalog.cache_scope),
            Self::ResourceTemplates(value) => cache_scope_of(value.catalog.cache_scope),
            Self::Prompts(value) => cache_scope_of(value.catalog.cache_scope),
        }
    }

    /// Which authenticated identity the server answered, when it matters.
    pub const fn auth_identity(&self) -> Option<Digest> {
        match self {
            Self::Resources(value) => value.auth_identity,
            Self::ResourceTemplates(value) => value.auth_identity,
            Self::Prompts(value) => value.auth_identity,
        }
    }

    /// When the first page arrived.
    pub const fn fetched_at_ms(&self) -> u64 {
        match self {
            Self::Resources(value) => value.catalog.fetched_at_ms,
            Self::ResourceTemplates(value) => value.catalog.fetched_at_ms,
            Self::Prompts(value) => value.catalog.fetched_at_ms,
        }
    }

    /// When the shortest-lived page stops being fresh.
    pub const fn expires_at_ms(&self) -> u64 {
        match self {
            Self::Resources(value) => value.catalog.expires_at_ms,
            Self::ResourceTemplates(value) => value.catalog.expires_at_ms,
            Self::Prompts(value) => value.catalog.expires_at_ms,
        }
    }

    /// A digest of the contents, so an unchanged refresh can be recognized.
    pub fn digest(&self) -> Digest {
        match self {
            Self::Resources(value) => digest_resources(&value.catalog.items),
            Self::ResourceTemplates(value) => digest_resource_templates(&value.catalog.items),
            Self::Prompts(value) => digest_prompts(&value.catalog.prompts),
        }
    }
}

/// Whichever of the three catalogs a publish just displaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetiredFeatureCatalog {
    /// The resource catalog that was replaced.
    Resources(ResourceCatalogSnapshot),
    /// The resource template catalog that was replaced.
    ResourceTemplates(ResourceTemplateCatalogSnapshot),
    /// The prompt catalog that was replaced.
    Prompts(PromptCatalogSnapshot),
}

/// What the runtime knows about one catalog without looking at the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureCatalogState {
    /// When the catalog was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Whether the catalog may be served right now.
    pub available: bool,
}

/// The three fields a catalog's availability is decided from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureCatalogAvailability {
    /// Whether the server is currently offering this feature at all.
    pub available: bool,
    /// When the catalog was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Which authenticated identity the catalog was fetched under.
    pub auth_generation: u64,
}

impl FeatureCatalogAvailability {
    /// Whether the catalog may be served to a caller holding `auth_generation`.
    ///
    /// A public catalog is servable whoever asks. A private one is servable
    /// only while the identity that fetched it is still the current one.
    pub fn is_available_at(&self, auth_generation: u64) -> bool {
        if !self.available {
            return false;
        }
        let Some(metadata) = self.metadata.as_ref() else {
            return false;
        };
        metadata.scope == CacheScope::Public || self.auth_generation == auth_generation
    }

    /// Which authenticated identity a later read has to still agree with.
    ///
    /// A public catalog pins nothing, so it witnesses nothing.
    pub fn auth_witness(&self) -> Option<u64> {
        let metadata = self.metadata.as_ref()?;
        if metadata.scope == CacheScope::Public {
            return None;
        }
        Some(self.auth_generation)
    }
}

/// The authenticated identity moved while a catalog was being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the feature catalog was fetched under a different authenticated identity")]
pub struct FeatureCatalogChangedError;

/// Rejects a read whose catalog was fetched under an identity that has since
/// been replaced.
pub fn validate_auth_witness(witness: Option<u64>, auth_generation: u64) -> Result<(), FeatureCatalogChangedError> {
    let Some(generation) = witness else {
        return Ok(());
    };
    if generation == auth_generation {
        Ok(())
    } else {
        Err(FeatureCatalogChangedError)
    }
}

/// The three catalogs one server publishes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeatureCatalogs {
    /// What the server answered `resources/list` with.
    pub resources: ResourceCatalogSnapshot,
    /// What the server answered `resources/templates/list` with.
    pub resource_templates: ResourceTemplateCatalogSnapshot,
    /// What the server answered `prompts/list` with.
    pub prompts: PromptCatalogSnapshot,
}

impl FeatureCatalogs {
    /// The three fields one catalog's availability is decided from.
    pub fn availability(&self, kind: FeatureCatalogKind) -> FeatureCatalogAvailability {
        match kind {
            FeatureCatalogKind::Resources => FeatureCatalogAvailability {
                available: self.resources.available,
                metadata: self.resources.metadata,
                auth_generation: self.resources.auth_generation,
            },
            FeatureCatalogKind::ResourceTemplates => FeatureCatalogAvailability {
                available: self.resource_templates.available,
                metadata: self.resource_templates.metadata,
                auth_generation: self.resource_templates.auth_generation,
            },
            FeatureCatalogKind::Prompts => FeatureCatalogAvailability {
                available: self.prompts.available,
                metadata: self.prompts.metadata,
                auth_generation: self.prompts.auth_generation,
            },
        }
    }

    /// Whether one catalog may be served to a caller holding `auth_generation`.
    pub fn is_available(&self, kind: FeatureCatalogKind, auth_generation: u64) -> bool {
        self.availability(kind).is_available_at(auth_generation)
    }

    /// What the runtime knows about one catalog.
    pub fn state(&self, kind: FeatureCatalogKind, auth_generation: u64) -> FeatureCatalogState {
        let availability = self.availability(kind);
        FeatureCatalogState {
            available: availability.is_available_at(auth_generation),
            metadata: availability.metadata,
        }
    }

    /// Records whether the server is offering one feature at all.
    pub const fn set_available(&mut self, kind: FeatureCatalogKind, available: bool) {
        match kind {
            FeatureCatalogKind::Resources => self.resources.available = available,
            FeatureCatalogKind::ResourceTemplates => {
                self.resource_templates.available = available;
            }
            FeatureCatalogKind::Prompts => self.prompts.available = available,
        }
    }

    /// Which authenticated identity a later read of one catalog has to still
    /// agree with.
    pub fn auth_witness(&self, kind: FeatureCatalogKind) -> Option<u64> {
        self.availability(kind).auth_witness()
    }

    /// Puts a freshly fetched catalog in place of whatever was there.
    ///
    /// What was displaced comes back rather than being discarded, because the
    /// reference frees it outside the lock and the caller here decides the
    /// same thing: how long the old catalog stays alive is the caller's to say.
    pub fn publish(
        &mut self,
        fetched: FetchedFeatureCatalog,
        metadata: SnapshotMetadata,
        auth_generation: u64,
    ) -> RetiredFeatureCatalog {
        match fetched {
            FetchedFeatureCatalog::Resources(value) => RetiredFeatureCatalog::Resources(std::mem::replace(
                &mut self.resources,
                ResourceCatalogSnapshot {
                    catalog: Some(value.catalog),
                    metadata: Some(metadata),
                    auth_generation,
                    available: true,
                },
            )),
            FetchedFeatureCatalog::ResourceTemplates(value) => {
                RetiredFeatureCatalog::ResourceTemplates(std::mem::replace(
                    &mut self.resource_templates,
                    ResourceTemplateCatalogSnapshot {
                        catalog: Some(value.catalog),
                        metadata: Some(metadata),
                        auth_generation,
                        available: true,
                    },
                ))
            }
            FetchedFeatureCatalog::Prompts(value) => RetiredFeatureCatalog::Prompts(std::mem::replace(
                &mut self.prompts,
                PromptCatalogSnapshot {
                    catalog: Some(value.catalog),
                    metadata: Some(metadata),
                    auth_generation,
                    available: true,
                },
            )),
        }
    }

    /// Writes down that a refresh of one catalog failed.
    ///
    /// A failure is only written down against the catalog it was a refresh of.
    /// If something else replaced that catalog while the refresh was in the
    /// air, the failure is about a catalog nobody holds any more and saying so
    /// would age a snapshot that never failed.
    ///
    /// Here the clock is an argument and the borrow is the lock.
    pub fn record_refresh_failure(
        &mut self,
        failure: &RefreshFailure<'_>,
        now_ms: u64,
        server_name: &str,
        tracer: &Tracer,
    ) -> bool {
        let Some(source) = failure.source.as_ref() else {
            return false;
        };
        let Some(current) = self.availability(failure.kind).metadata else {
            return false;
        };
        if current.connection_generation != source.connection_generation
            || current.catalog_generation != source.catalog_generation
            || current.key != source.key
        {
            return false;
        }
        let failed = crate::feature_cache::failed_refresh(&current, now_ms);
        match failure.kind {
            FeatureCatalogKind::Resources => self.resources.metadata = Some(failed),
            FeatureCatalogKind::ResourceTemplates => {
                self.resource_templates.metadata = Some(failed);
            }
            FeatureCatalogKind::Prompts => self.prompts.metadata = Some(failed),
        }
        self.set_available(failure.kind, failure.may_serve_snapshot);
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "feature cache refresh failed server={} feature={} preserved_snapshot={} err={}",
            server_name,
            failure.kind.label(),
            failure.may_serve_snapshot,
            failure.error
        );
        true
    }
}

/// One failed attempt to refresh one of a server's catalogs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshFailure<'failure> {
    /// Which catalog the refresh was of.
    pub kind: FeatureCatalogKind,
    /// What the refresh was started against, when it was started against
    /// anything: a refresh of nothing cannot have aged anything.
    pub source: Option<SnapshotMetadata>,
    /// Whether what is already held may still be served despite the failure.
    pub may_serve_snapshot: bool,
    /// What went wrong, as it is reported.
    pub error: &'failure str,
}

#[cfg(test)]
mod tests;
