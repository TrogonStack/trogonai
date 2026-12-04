//! Putting a fetched tool catalog onto the server it came from.
//!
//! A catalog arrives as a listing the server sent and leaves as a catalog the
//! model can be shown: every tool renamed to something unique, the whole set
//! stamped with which connection and which catalog generation produced it, and
//! a digest taken so a later refresh that changed nothing can be recognized as
//! having changed nothing.
//!
//! A server only ever takes a catalog when it is holding none. Replacing one
//! in place would leave the names of the old catalog claimed while the names
//! of the new one were being claimed as well, so the old one is given up
//! first, by whoever is doing the replacing.
//!
//! The identity a private catalog is partitioned by is handed in rather than
//! worked out here. Working it out means resolving the server's headers, which
//! can mean asking for credentials, and a caller that has just fetched a
//! catalog already knows the identity it fetched it under. A caller that has
//! not fetched anything yet asks [`current_cache_key`], which does that work
//! and is the only thing here that can wait on somebody else.

use std::collections::{HashMap, HashSet};

use trogonai_harness_host::{Environment, Tracer, trace_log};

use crate::auth_effects::AuthEffectAccess;
use crate::contract::McpTransport;
use crate::feature_cache::{
    CacheKey, CacheKeyInput, CacheScope, Capability, Digest, Freshness, SnapshotMetadata, SubscriptionIdentity,
    build_cache_key, effective_freshness,
};
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog_identity::catalog_auth_partition_matches;
use crate::server_runtime::credential_lifecycle::{
    CredentialError, CredentialLifecycle, current_auth_identity_for_access,
};
use crate::server_runtime::digest::{auth_identity_for_headers, digest_mcp_tools};
use crate::server_runtime::feature_request::ServerProtocolIdentity;
use crate::server_runtime::lookup::find_server;
use crate::server_runtime::published_tools::{ToolPublication, build_protocol_tools};
use crate::server_runtime::server::McpServer;

mod constants;
use constants::TRACE_SCOPE;

/// Why a fetched catalog could not be put onto its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum StoreError {
    /// The server is still holding a catalog, so this one has nowhere to go.
    #[error("the server is already holding a tool catalog")]
    CatalogNotEmpty,
    /// The server has been reconnected or refetched more times than a `u64`
    /// can count.
    #[error("the server has run out of generations")]
    GenerationExhausted,
}

/// Why a listing could not be turned into a catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ParseAndStoreError {
    /// The listing itself could not be read.
    #[error(transparent)]
    Listing(#[from] tools::Error),
    /// The listing was read but the catalog could not be stored.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Which revision the feature layer spells a stdio server's calls in.
///
/// A handshake that has not settled counts as legacy, because the legacy
/// spelling is what a server that has not said otherwise is assumed to speak.
#[must_use]
pub const fn feature_protocol(protocol: StdioProtocol) -> tools::Protocol {
    match protocol {
        StdioProtocol::Modern => tools::Protocol::Modern,
        StdioProtocol::Legacy | StdioProtocol::Unselected => tools::Protocol::Legacy,
    }
}

pub(crate) const fn cached_scope(scope: tools::CacheScope) -> CacheScope {
    match scope {
        tools::CacheScope::Private => CacheScope::Private,
        tools::CacheScope::Public => CacheScope::Public,
    }
}

/// The partition a server's tool catalog is cached under.
#[must_use]
pub fn tools_cache_key(server: &McpServer, scope: CacheScope, auth_identity: Digest) -> CacheKey {
    let identity = ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    };
    build_cache_key(CacheKeyInput {
        server_identity: identity.name,
        protocol_version: identity.cache_protocol_version(),
        capability: Capability::ToolsList,
        normalized_arguments: "{}",
        scope,
        auth_identity,
    })
}

/// Puts a fetched catalog onto the server, renaming every tool in it.
///
/// The generations are advanced before any name is claimed, so a server that
/// has run out of them leaves the claimed set exactly as it was found rather
/// than having to give names back.
///
/// # Errors
///
/// [`StoreError`] when the server is still holding a catalog, or when it has
/// been reconnected or refetched more times than can be counted.
pub fn store_protocol_tools(
    server: &mut McpServer,
    publication: &ToolPublication<'_>,
    catalog: &tools::Catalog,
    claimed: &mut HashSet<String>,
    auth_identity: Digest,
) -> Result<(), StoreError> {
    if !server.connection.tool_catalog.tools.is_empty() {
        return Err(StoreError::CatalogNotEmpty);
    }
    let connection_generation = server
        .connection_generation
        .checked_add(1)
        .ok_or(StoreError::GenerationExhausted)?;
    let catalog_generation = server
        .catalog_generation
        .checked_add(1)
        .ok_or(StoreError::GenerationExhausted)?;

    let scope = cached_scope(catalog.cache_scope);
    let key = tools_cache_key(server, scope, auth_identity);
    let mut candidate = build_protocol_tools(publication, &catalog.tools, claimed, &mut HashMap::new());
    candidate.metadata = Some(SnapshotMetadata {
        key,
        connection_generation,
        catalog_generation,
        fetched_at_ms: catalog.fetched_at_ms,
        expires_at_ms: catalog.expires_at_ms,
        scope,
        freshness: Freshness::default(),
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: digest_mcp_tools(&candidate.tools),
        subscription: None,
    });
    candidate.auth_generation = server.auth_generation;

    server.connection_generation = connection_generation;
    server.catalog_generation = catalog_generation;
    server.connection.tool_catalog = candidate;
    Ok(())
}

/// Says that a subscription is now keeping this server's catalogs current.
///
/// Everything the connection has published is stamped with which subscription
/// is watching it, so a snapshot served later can say what is keeping it
/// current rather than only when it was fetched.
///
/// Nothing here runs on a thread of its own, so what is stored is what a reader asks a server
/// for: that there is one.
pub fn publish_subscription(server: &mut McpServer, identity: SubscriptionIdentity, tracer: &Tracer) {
    server.connection.subscription.present = true;
    let features = &mut server.connection.features;
    for metadata in [
        server.connection.tool_catalog.metadata.as_mut(),
        features.resources.metadata.as_mut(),
        features.resource_templates.metadata.as_mut(),
        features.prompts.metadata.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        metadata.subscription = Some(identity);
    }
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "MCP subscription started server={} connection_generation={} subscription_generation={}",
        server.config.name,
        server.connection_generation,
        identity.generation
    );
}

/// Reads a single-page `tools/list` answer and puts it onto its server.
///
/// A listing that cannot be read fails the server with what was wrong with it,
/// because a server whose catalog could not be read is a server nothing can be
/// called on and the reason belongs where a reader will look for it.
///
/// # Errors
///
/// [`ParseAndStoreError`] when the listing is not a readable `tools/list`
/// answer, or for any reason [`store_protocol_tools`] gives.
pub fn parse_and_store_tools(
    server: &mut McpServer,
    publication: &ToolPublication<'_>,
    response: &str,
    received_at_ms: u64,
    claimed: &mut HashSet<String>,
    auth_identity: Digest,
) -> Result<(), ParseAndStoreError> {
    let protocol = feature_protocol(publication.protocol);
    let limits = tools::Limits::default();
    let page = match tools::parse_list_page(response, protocol, &limits) {
        Ok(page) => page,
        Err(error) => {
            server.fail(&error.to_string());
            return Err(error.into());
        }
    };
    let mut builder = tools::CatalogBuilder::new(protocol);
    builder.append_page(page, received_at_ms, &limits)?;
    let catalog = builder.finish()?;
    store_protocol_tools(server, publication, &catalog, claimed, auth_identity)?;
    Ok(())
}

/// Ages a server's tool catalog after a refresh of it failed.
///
/// The catalog itself is left where it is: a refresh that failed says nothing
/// about whether what is cached is still true, only that runtime could not check.
/// What moves is the bookkeeping, so a later reader knows the catalog is a
/// held one and when it is worth trying again.
///
/// A failure is only recorded against the catalog it was a refresh of. If the
/// connection or the catalog has moved on since the refresh was started, the
/// answer is about something that no longer exists and is dropped.
///
/// Returns whether the failure was recorded.
pub fn record_tool_refresh_failure(
    server: &mut McpServer,
    source: &SnapshotMetadata,
    may_serve_snapshot: bool,
    now_ms: u64,
    error: &str,
    tracer: &Tracer,
) -> bool {
    let Some(current) = server.connection.tool_catalog.metadata.as_ref() else {
        return false;
    };
    if current.connection_generation != source.connection_generation
        || current.catalog_generation != source.catalog_generation
    {
        return false;
    }
    let failed = crate::feature_cache::failed_refresh(current, now_ms);
    let retry_at_ms = failed.retry_at_ms;
    server.connection.tool_catalog.metadata = Some(failed);
    server.connection.tool_catalog.available = may_serve_snapshot;
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "tool cache refresh failed server={} freshness=failed_refresh retry_at_ms={} preserved_tools={} err={}",
        server.config.name,
        retry_at_ms,
        server.connection.tool_catalog.tools.len(),
        error
    );
    true
}

/// How fresh the tool catalog of the server going by `name` is.
///
/// Nothing has a freshness while discovery is running. The catalogs are half
/// built, and a catalog that is not finished being fetched says nothing about
/// how current it is.
///
/// A catalog fetched under an identity the server has since moved off is stale
/// whatever the clock says, because it is not the identity's to read any more.
///
/// Whether a subscription has seen changes nothing has acted on is handed in.
/// The subscription belongs to whoever is driving it, and what it has seen is
/// that driver's to report.
#[must_use]
pub fn server_tool_freshness(
    servers: &[McpServer],
    name: &str,
    discovering: bool,
    invalidated: bool,
    now_ms: u64,
) -> Option<Freshness> {
    if discovering {
        return None;
    }
    let server = find_server(servers, name)?;
    let metadata = server.connection.tool_catalog.metadata.as_ref()?;
    if !catalog_auth_partition_matches(server, metadata) {
        return Some(Freshness::Stale);
    }
    Some(effective_freshness(metadata, now_ms, invalidated))
}

/// The partition a server's tool catalog is cached under right now.
///
/// A public catalog is the same catalog whoever asks, so it is partitioned by
/// nothing and no credential work is done to find that out. A private one
/// belongs to whoever the runtime is to that server, which is exactly what the headers
/// the request would go out with say, so those are worked out first.
///
/// A server spoken to over a pipe carries no headers and no ambient credential
/// to vary. Every caller of a child process the runtime started is the same caller, so
/// a private catalog there is partitioned the same way a public one is.
///
/// # Errors
///
/// Returns whatever working out the current identity refused.
pub async fn current_cache_key(
    server: &mut McpServer,
    scope: CacheScope,
    lifecycle: &CredentialLifecycle<'_>,
    access: AuthEffectAccess<'_>,
    environment: &dyn Environment,
    now_ms: i64,
) -> Result<CacheKey, CredentialError> {
    let auth_identity = if scope == CacheScope::Private && server.config.transport != McpTransport::Stdio {
        current_auth_identity_for_access(server, lifecycle, access, environment, now_ms).await?
    } else {
        auth_identity_for_headers(&[])
    };
    Ok(tools_cache_key(server, scope, auth_identity))
}

#[cfg(test)]
mod tests;
