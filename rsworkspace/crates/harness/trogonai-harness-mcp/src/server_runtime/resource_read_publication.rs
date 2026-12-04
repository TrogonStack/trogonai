//! Putting a read a server just answered into the cache, and throwing away the
//! reads a subscription says are out of date.
//!
//! A read is only worth caching if it is still the read the caller would get by
//! asking again: the credential it went out under has to be the credential that
//! is current, the connection has to be the one that answered, and the catalog
//! entry it was planned against has to still be published. Each of those can
//! move while the server is thinking, so each is checked again here rather than
//! assumed from when the read was started.

use trogonai_harness_host::{Environment, Tracer, trace_log};

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::contract::McpTransport;
use crate::feature_cache::{self, CacheKey, CacheScope, Capability};
use crate::features::common::CacheScope as FeatureCacheScope;
use crate::features::common::Protocol as FeatureProtocol;
use crate::tool_subscription::FeatureInvalidation;

use super::access_guard::{AccessError, OperationAccessGuard};
use super::catalog::{FeatureIdentitySnapshot, ResourceReadResult};
use super::catalog_refresh::WatchedServer;
use super::credential_lifecycle::{CredentialError, CredentialLifecycle};
use super::digest::digest_resource_contents;
use super::feature_request::{FeatureCacheRequest, ServerProtocolIdentity, current_feature_cache_key};
use super::identity_snapshot::CatalogIdentity;
use super::resolved_headers::{HeaderResolutionError, current_auth_identity};
use super::resource_read_cache::{FetchedResourceRead, GenerationExhaustedError, PublishedResourceRead};
use super::server::McpServer;

mod constants;
use constants::TRACE_SCOPE;

/// Why a read could not be filed one way or the other.
///
/// These are the three ways the decision itself fails. An answer that is simply
/// no longer wanted is not one of them: that is
/// [`ResourceReadPublished::Discarded`].
#[derive(Debug, thiserror::Error)]
pub enum PublishResourceReadError {
    /// Settling which credential the read belongs to failed.
    #[error("{0}")]
    Credential(#[from] CredentialError),
    /// Working out what the request would present failed.
    #[error("{0}")]
    Headers(#[from] HeaderResolutionError),
    /// The entry being replaced has been replaced as often as it can be.
    #[error("{0}")]
    Generation(#[from] GenerationExhaustedError),
}

/// What became of a read handed over to be cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceReadPublished {
    /// It is in the cache.
    Stored,
    /// Something moved under it, so it was thrown away instead.
    Discarded,
}

/// One answered read, and the catalog entry it was planned against.
#[derive(Clone, Copy, Debug)]
pub struct ResourceReadPublication<'read> {
    /// The entry the read was pinned to when it was started.
    pub snapshot: &'read FeatureIdentitySnapshot,
    /// Which resource was read.
    pub uri: &'read str,
    /// What came back, and when.
    pub fetched: &'read FetchedResourceRead,
}

/// What settling where an answer belongs needs that is not the answer itself.
///
/// Every one of these is the caller's to choose and none of them is ever
/// chosen without the others, so they travel as one value rather than as four
/// parameters repeated at each step.
#[derive(Clone, Copy)]
pub struct CacheSettlement<'call> {
    /// Who may renew the credential a private answer is filed under.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the read was made under.
    pub access: AuthEffectAccess<'call>,
    /// Where the ambient half of a credential is read from.
    pub environment: &'call dyn Environment,
    /// What the clock says.
    pub now_ms: i64,
}

impl std::fmt::Debug for CacheSettlement<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CacheSettlement")
            .field("access", &self.access)
            .field("now_ms", &self.now_ms)
            .finish_non_exhaustive()
    }
}

const fn cache_scope_of(scope: FeatureCacheScope) -> CacheScope {
    match scope {
        FeatureCacheScope::Private => CacheScope::Private,
        FeatureCacheScope::Public => CacheScope::Public,
    }
}

fn protocol_identity(server: &McpServer) -> ServerProtocolIdentity<'_> {
    ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    }
}

fn read_cache_key(server: &McpServer, uri: &str, scope: CacheScope, identity: [u8; 32]) -> CacheKey {
    protocol_identity(server).cache_key(Capability::ResourceRead, uri, scope, identity)
}

/// Forgets every cached read once a subscription says a resource has changed.
///
/// The generation is read before the check rather than after it, so an update
/// arriving while the cache is being emptied is not marked handled by an
/// emptying that happened before it.
pub fn invalidate_resource_read_cache_if_needed(watched: &mut WatchedServer<'_>, tracer: &Tracer) {
    let Some(subscription) = watched.subscription.as_mut() else {
        return;
    };
    let generation = subscription.resource_update_generation();
    if !subscription.has_invalidation_for(FeatureInvalidation::ResourceRead) {
        return;
    }
    watched.server.connection.resource_read_cache.clear();
    subscription.clear_resource_updates_through(generation);
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "resource read cache invalidated server={} notification_generation={}",
        watched.server.config.name,
        generation
    );
}

/// Files one answered read, unless something moved under it first.
///
/// # Errors
///
/// Returns [`PublishResourceReadError`] when deciding where the read belongs
/// failed, or when the entry it would replace has counted as far as it can.
pub async fn publish_resource_read_cache(
    watched: &mut WatchedServer<'_>,
    publication: ResourceReadPublication<'_>,
    settlement: CacheSettlement<'_>,
) -> Result<ResourceReadPublished, PublishResourceReadError> {
    let fetched = publication.fetched;
    let scope = cache_scope_of(fetched.result.cache.scope);
    let active_key = current_feature_cache_key(
        &mut watched.server,
        FeatureCacheRequest {
            capability: Capability::ResourceRead,
            normalized_arguments: publication.uri,
            scope,
        },
        settlement.lifecycle,
        settlement.access,
        settlement.environment,
        settlement.now_ms,
    )
    .await?;
    let replacement_key = fetched.auth_identity.map_or(active_key, |identity| {
        read_cache_key(&watched.server, publication.uri, scope, identity)
    });
    if replacement_key != active_key {
        return Ok(ResourceReadPublished::Discarded);
    }
    if watched.server.connection_generation != publication.snapshot.connection_generation {
        return Ok(ResourceReadPublished::Discarded);
    }
    let _commit = match watched.subscription.as_mut() {
        Some(subscription) => {
            let Some(lock) = subscription.lock_feature_commit_if_current(FeatureInvalidation::ResourceRead) else {
                return Ok(ResourceReadPublished::Discarded);
            };
            Some(lock)
        }
        None => None,
    };
    let committed_key = if scope == CacheScope::Private && watched.server.config.transport != McpTransport::Stdio {
        let identity = current_auth_identity(&watched.server, settlement.environment)?;
        read_cache_key(&watched.server, publication.uri, scope, identity)
    } else {
        active_key
    };
    if replacement_key != committed_key {
        return Ok(ResourceReadPublished::Discarded);
    }
    let server = &mut watched.server;
    let catalogs = CatalogIdentity {
        server_name: server.config.name.as_str(),
        connection_generation: server.connection_generation,
        auth_generation: server.auth_generation,
    };
    if !server
        .connection
        .features
        .snapshot_is_current(catalogs, publication.snapshot)
    {
        return Ok(ResourceReadPublished::Discarded);
    }
    let expires_at_ms = feature_cache::page_expiry(
        match protocol_identity(server).feature_protocol() {
            FeatureProtocol::Legacy => feature_cache::Protocol::Legacy,
            FeatureProtocol::Modern => feature_cache::Protocol::Modern,
        },
        fetched.received_at_ms,
        fetched.result.cache.ttl_ms,
    );
    let entry = PublishedResourceRead {
        uri: publication.uri,
        result: &fetched.result,
        key: replacement_key,
        connection_generation: server.connection_generation,
        received_at_ms: fetched.received_at_ms,
        expires_at_ms,
        scope,
        content_digest: digest_resource_contents(&fetched.result.contents),
        auth_generation: server.auth_generation,
    };
    server.connection.resource_read_cache.publish(entry)?;
    Ok(ResourceReadPublished::Stored)
}

/// Why a fetched read could not be turned into an answer.
#[derive(Debug, thiserror::Error)]
pub enum FinishResourceReadError {
    /// The authority the read was made under no longer reaches the server.
    #[error("{0}")]
    Access(#[from] AccessError),
    /// Filing the answer failed.
    #[error("{0}")]
    Publish(#[from] PublishResourceReadError),
}

/// Turns a read the server answered into the answer the caller asked for.
///
/// The authority is checked twice, once before the answer is filed and once
/// before it is handed back, because a read that took a while is a read the
/// caller may have lost the right to somewhere in the middle of.
///
/// An answer the server said not to cache is handed straight back. An answer
/// that is no longer the one the cache wants is still handed back: it is what
/// this caller asked for and got, whatever has moved since.
///
/// The protocol diagnostic belongs to the round-trip rather than to the read,
/// so it is left for the caller that made the round-trip to attach.
///
/// # Errors
///
/// Returns [`FinishResourceReadError`] when the authority no longer reaches the
/// server, or when filing the answer failed.
pub async fn finish_fetched_resource_read(
    watched: &mut WatchedServer<'_>,
    uri: &str,
    fetched: FetchedResourceRead,
    snapshot: &FeatureIdentitySnapshot,
    settlement: CacheSettlement<'_>,
) -> Result<ResourceReadResult, FinishResourceReadError> {
    let server_name = watched.server.config.name.clone();
    let mut guard = OperationAccessGuard::new(settlement.access.access, settlement.access.runtime_generation).await?;
    guard.authorize(Target::FeatureServer(&server_name))?;
    if fetched.result.cache_eligible {
        publish_resource_read_cache(
            watched,
            ResourceReadPublication {
                snapshot,
                uri,
                fetched: &fetched,
            },
            settlement,
        )
        .await?;
    }
    guard.refresh_and_authorize(Target::FeatureServer(&server_name)).await?;
    Ok(ResourceReadResult {
        server_name,
        uri: uri.to_owned(),
        contents: fetched.result.contents,
        untrusted: true,
        protocol_diagnostic: None,
    })
}

#[cfg(test)]
mod tests;
