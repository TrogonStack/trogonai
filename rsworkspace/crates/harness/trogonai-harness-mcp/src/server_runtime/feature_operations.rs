//! Reading one resource and fetching one prompt.
//!
//! Both are the same shape: the catalog the thing was named out of has to be
//! readable, the entry itself has to still be listed, and the child process
//! has to still be running. Any of those can have to be put right before the
//! request goes out, and putting one right can move another, so each is a loop
//! that re-plans from the top rather than a straight line.
//!
//! A read has more to it than a prompt fetch, because reads are cached. The
//! cache is consulted twice: once for an answer fresh enough to hand back on
//! its own, and once for a stale one worth falling back on if the server turns
//! out not to be reachable. The stale copy is only served when the failure is
//! the kind that says the connection went away, never when the server answered
//! and said no.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use trogonai_harness_host::{HttpError, trace_log};

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::feature_cache::{CacheKey, CacheScope, Capability};
use crate::features::resources;
use crate::legacy_http_sse::HttpSseError;
use crate::legacy_streamable_http::LegacyError;
use crate::operation_control::OperationControl;
use crate::runtime::InputResponder;
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::authenticated_post::AuthenticatedPostError;
use crate::server_runtime::catalog::{PromptGetResult, ResourceReadResult};
use crate::server_runtime::catalog_refresh::WatchedServer;
use crate::server_runtime::connect::{ConnectError, ServerConnect};
use crate::server_runtime::connection::{ConnectionControl, operation_deadline_ms};
use crate::server_runtime::credential_lifecycle::CredentialError;
use crate::server_runtime::feature_call::{
    FeatureCall, FeatureCallError, LegacyUrlAsk, request_prompt_get, request_resource_read,
};
use crate::server_runtime::feature_catalog_refresh::{
    FeatureLimits, FeatureRefreshError, refresh_prompt_catalog, refresh_resource_catalog,
};
use crate::server_runtime::feature_request::{FeatureCacheRequest, current_feature_cache_key};
use crate::server_runtime::feature_send::FeatureRequestError;
use crate::server_runtime::identity_snapshot::{CatalogIdentity, FeatureIdentityError};
use crate::server_runtime::legacy_elicitation::LegacyElicitationHost;
use crate::server_runtime::legacy_url_registry::RuntimeStatus;
use crate::server_runtime::resource_read_cache::{PublicProbe, ResourceReadLookup};
use crate::server_runtime::resource_read_publication::{
    CacheSettlement, FinishResourceReadError, finish_fetched_resource_read, invalidate_resource_read_cache_if_needed,
};
use crate::server_runtime::resource_update_subscription::{ResourceWatchError, ensure_resource_update_subscription};
use crate::server_runtime::server::McpServer;
use crate::server_runtime::server_recovery::{RecoverError, ServerRecovery, ensure_feature_server_running};
use crate::streamable_http::{PostError, now_ms};
use crate::tool_subscription::ReaderStatus;

mod constants;
use constants::TRACE_SCOPE;

/// Why a read or a fetch did not hand back what was asked for.
#[derive(Debug, thiserror::Error)]
pub enum FeatureOperationError {
    /// Servers are being discovered, so nothing can be planned against them.
    #[error("McpDiscoveryInProgress")]
    DiscoveryInProgress,
    /// The server publishes no resources.
    #[error("McpResourcesUnsupported")]
    ResourcesUnsupported,
    /// The server publishes no prompts.
    #[error("McpPromptsUnsupported")]
    PromptsUnsupported,
    /// The resource catalog is not one this caller may be served.
    #[error("McpResourceCatalogUnavailable")]
    ResourceCatalogUnavailable,
    /// The authority the call was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The catalog could not be brought up to date.
    #[error(transparent)]
    Catalog(#[from] FeatureRefreshError),
    /// Nothing the server publishes answers to what was asked for.
    #[error(transparent)]
    Identity(#[from] FeatureIdentityError),
    /// The child process could not be started again.
    #[error(transparent)]
    Recover(#[from] RecoverError),
    /// Asking the server failed.
    #[error(transparent)]
    Call(Box<FeatureCallError>),
    /// Where a cached answer belongs could not be worked out.
    #[error(transparent)]
    CacheKey(#[from] CredentialError),
    /// The answer could not be filed and handed back.
    #[error(transparent)]
    Finish(#[from] FinishResourceReadError),
}

impl From<FeatureCallError> for FeatureOperationError {
    fn from(error: FeatureCallError) -> Self {
        Self::Call(Box::new(error))
    }
}

/// Everything one read or fetch reaches that is neither the server nor what is
/// being asked for.
#[derive(Clone, Copy)]
pub struct FeatureOperation<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// Whether the subscription's reader is still going.
    pub reader: &'reader dyn ReaderStatus,
    /// How much of a catalog listing, a read, or a rendering this client will
    /// take.
    pub catalog_limits: FeatureLimits<'call>,
    /// Who answers a question the server asks mid-call.
    pub responder: Option<&'call dyn InputResponder>,
    /// Where the runtime's own counters and completion registry are reached.
    pub elicitation_host: Option<&'call dyn LegacyElicitationHost>,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// What the runtime is doing, including whether it is still discovering.
    pub runtime: RuntimeStatus,
    /// Whether the change subscription has seen the catalog go out of date.
    pub catalog_invalidated: bool,
}

impl std::fmt::Debug for FeatureOperation<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureOperation")
            .field("connect", &self.connect)
            .field("runtime", &self.runtime)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .finish_non_exhaustive()
    }
}

/// What every read and every fetch settles before it plans anything.
struct Admitted<'call> {
    /// The guard the call is checked against, before and after.
    authority: OperationAccessGuard<'call>,
    /// What the authority is being checked against.
    target: Target<'call>,
    /// How the call reaches the server.
    connect: ServerConnect<'call>,
    /// When the call runs out of time.
    deadline_ms: i64,
}

/// Checks who is asking and works out how long the call has.
async fn admit<'call>(
    server: &McpServer,
    name: &'call str,
    operation: FeatureOperation<'call, '_>,
) -> Result<Admitted<'call>, FeatureOperationError> {
    if operation.runtime.discovering {
        return Err(FeatureOperationError::DiscoveryInProgress);
    }
    let target = Target::FeatureServer(name);
    let authority = OperationAccessGuard::new(
        operation.connect.access.access,
        operation.connect.access.runtime_generation,
    )
    .await?;
    authority.authorize(target)?;
    let deadline_ms = operation_deadline_ms(server, operation.connect.seams.clock);
    Ok(Admitted {
        authority,
        target,
        connect: ServerConnect {
            control: ConnectionControl {
                deadline_ms: Some(deadline_ms),
                ..operation.connect.control
            },
            access: AuthEffectAccess {
                target,
                ..operation.connect.access
            },
            ..operation.connect
        },
        deadline_ms,
    })
}

/// What names the server the catalogs were published by.
fn catalogs_of<'server>(server: &McpServer, name: &'server str) -> CatalogIdentity<'server> {
    CatalogIdentity {
        server_name: name,
        connection_generation: server.connection_generation,
        auth_generation: server.auth_generation,
    }
}

const fn transport_went_away(error: &HttpError) -> bool {
    matches!(error, HttpError::Transport { .. })
}

fn failure_name(error: &FeatureRequestError) -> Option<&'static str> {
    match error {
        FeatureRequestError::Request(request) => Some(request.name()),
        FeatureRequestError::LegacyTransport(LegacyError::McpConnectionClosed)
        | FeatureRequestError::Sse(HttpSseError::McpConnectionClosed) => Some("McpConnectionClosed"),
        FeatureRequestError::LegacyTransport(LegacyError::Transport(http))
        | FeatureRequestError::Sse(HttpSseError::Transport(http))
        | FeatureRequestError::Post(AuthenticatedPostError::Post(PostError::Transport(http)))
            if transport_went_away(http) =>
        {
            Some("McpConnectionClosed")
        }
        _ => None,
    }
}

/// Whether a failed read leaves a stale cached copy worth serving instead.
fn stale_fallback_eligible(error: &FeatureCallError) -> bool {
    let name = match error {
        FeatureCallError::Request(request) => Some(request.name()),
        FeatureCallError::Send(send) => failure_name(send),
        _ => None,
    };
    name.is_some_and(resources::stale_fallback_eligible)
}

/// Whether a server that would not start again leaves a stale cached copy
/// worth serving instead.
///
/// A server that has been restarted as many times as it is allowed to be is
/// not coming back within this call, which is exactly when a stale copy is
/// worth more than the failure.
fn recovery_stale_fallback(error: &RecoverError) -> bool {
    match error {
        RecoverError::RestartLimitReached => true,
        RecoverError::Connect(connect) => match connect.as_ref() {
            ConnectError::Request(request) => resources::stale_fallback_eligible(request.name()),
            _ => false,
        },
        _ => false,
    }
}

/// Works out where an answer to this read belongs in the cache.
async fn feature_cache_key(
    server: &mut McpServer,
    uri: &str,
    scope: CacheScope,
    connect: ServerConnect<'_>,
    now_ms: i64,
) -> Result<CacheKey, CredentialError> {
    current_feature_cache_key(
        server,
        FeatureCacheRequest {
            capability: Capability::ResourceRead,
            normalized_arguments: uri,
            scope,
        },
        connect.lifecycle,
        connect.access,
        connect.environment,
        now_ms,
    )
    .await
}

/// Searches the read cache for an answer this caller may be handed.
///
/// The public half is searched first and the private key is only worked out
/// when something private is actually sitting there, because settling the
/// credential a private key is partitioned by costs a round-trip of its own.
async fn cached_resource_read(
    server: &mut McpServer,
    name: &str,
    uri: &str,
    allow_stale: bool,
    connect: ServerConnect<'_>,
) -> Result<Option<ResourceReadResult>, CredentialError> {
    let wall_ms = now_ms(connect.seams.clock);
    let public_key = feature_cache_key(server, uri, CacheScope::Public, connect, wall_ms).await?;
    let lookup = ResourceReadLookup {
        server_name: name,
        uri,
        public_key,
        auth_generation: server.auth_generation,
        now_ms: wall_ms.max(0).cast_unsigned(),
        allow_stale,
    };
    match server.connection.resource_read_cache.probe_public(lookup) {
        PublicProbe::Hit(result) => Ok(Some(*result)),
        PublicProbe::Miss => Ok(None),
        PublicProbe::PrivateCandidate => {
            let private_key = feature_cache_key(server, uri, CacheScope::Private, connect, wall_ms).await?;
            Ok(server
                .connection
                .resource_read_cache
                .lookup_private(lookup, &private_key))
        }
    }
}

/// Reads `uri` from the server `watched` holds.
///
/// # Errors
///
/// [`FeatureOperationError`] for a server that publishes no resources, a
/// catalog that could not be read, a URI nothing answers to, a child that
/// would not start again, or a request the server did not answer.
pub async fn read_resource<'reader>(
    watched: &mut WatchedServer<'reader>,
    uri: &str,
    claimed: &mut HashSet<String>,
    ask: &mut dyn LegacyUrlAsk,
    operation: FeatureOperation<'_, 'reader>,
) -> Result<ResourceReadResult, FeatureOperationError> {
    let name = watched.server.config.name.clone();
    let mut admitted = admit(&watched.server, name.as_str(), operation).await?;
    if !watched.server.connection.capabilities.resources {
        return Err(FeatureOperationError::ResourcesUnsupported);
    }
    let connect = admitted.connect;
    let control = OperationControl {
        deadline_ms: admitted.deadline_ms,
        sources: connect.control.cancellation(),
    };

    loop {
        if !refresh_resource_catalog(
            &mut watched.server,
            false,
            &mut watched.subscription,
            claimed,
            connect,
            operation.reader,
            operation.catalog_limits,
        )
        .await?
        {
            return Err(FeatureOperationError::ResourceCatalogUnavailable);
        }

        let concrete = watched
            .server
            .connection
            .features
            .concrete_resource_identity(catalogs_of(&watched.server, name.as_str()), uri)?;
        let snapshot = match concrete {
            Some(pinned) => pinned,
            None => {
                if !refresh_resource_catalog(
                    &mut watched.server,
                    true,
                    &mut watched.subscription,
                    claimed,
                    connect,
                    operation.reader,
                    operation.catalog_limits,
                )
                .await?
                {
                    return Err(FeatureOperationError::ResourceCatalogUnavailable);
                }
                watched.server.connection.features.resource_identity_with_templates(
                    catalogs_of(&watched.server, name.as_str()),
                    uri,
                    &control,
                    connect.seams.clock,
                )?
            }
        };
        admitted.authority.refresh_and_authorize(admitted.target).await?;

        invalidate_resource_read_cache_if_needed(watched, connect.publication.tracer);
        match ensure_resource_update_subscription(
            watched,
            uri,
            connect.access,
            operation.reader,
            connect.elicitation.url,
            connect.publication.tracer,
        )
        .await
        {
            Ok(_) => {}
            Err(ResourceWatchError::Access(denied)) => return Err(denied.into()),
            Err(error) => trace_log!(
                connect.publication.tracer,
                TRACE_SCOPE,
                "resource update subscription skipped server={} uri={} err={}",
                name,
                uri,
                error
            ),
        }

        if let Some(fresh) = cached_resource_read(&mut watched.server, &name, uri, false, connect).await? {
            admitted.authority.refresh_and_authorize(admitted.target).await?;
            return Ok(fresh);
        }
        let mut stale = cached_resource_read(&mut watched.server, &name, uri, true, connect).await?;

        match ensure_feature_server_running(&mut watched.server, claimed, connect, operation.reader).await {
            Ok(None) => {}
            Ok(Some(recovery)) => {
                if let ServerRecovery::Restarted(subscription) = recovery {
                    watched.subscription = subscription;
                }
                continue;
            }
            Err(error) => {
                if recovery_stale_fallback(&error)
                    && let Some(cached) = stale.take()
                {
                    admitted.authority.refresh_and_authorize(admitted.target).await?;
                    return Ok(cached);
                }
                return Err(error.into());
            }
        }

        let call = FeatureCall {
            snapshot: &snapshot,
            seams: connect.seams,
            control,
            lifecycle: connect.lifecycle,
            access: connect.access,
            environment: connect.environment,
            app_version: connect.app_version,
            responder: operation.responder,
            elicitation_host: operation.elicitation_host,
            retiring: operation.retiring,
            runtime: operation.runtime,
            catalog_invalidated: operation.catalog_invalidated,
        };
        let fetched = match request_resource_read(
            &mut watched.server,
            uri,
            call,
            ask,
            operation.catalog_limits.resources,
        )
        .await
        {
            Ok(fetched) => fetched,
            Err(error) => {
                if stale_fallback_eligible(&error)
                    && let Some(cached) = stale.take()
                {
                    admitted.authority.refresh_and_authorize(admitted.target).await?;
                    return Ok(cached);
                }
                return Err(error.into());
            }
        };

        let settlement = CacheSettlement {
            lifecycle: connect.lifecycle,
            access: connect.access,
            environment: connect.environment,
            now_ms: now_ms(connect.seams.clock),
        };
        return Ok(finish_fetched_resource_read(watched, uri, fetched, &snapshot, settlement).await?);
    }
}

/// Fetches the prompt `prompt_name` renders, with `arguments_json` filled in.
///
/// # Errors
///
/// [`FeatureOperationError`] for a server that publishes no prompts, a catalog
/// that could not be read, a prompt nothing answers to, arguments the prompt
/// will not take, a child that would not start again, or a request the server
/// did not answer.
pub async fn get_prompt<'reader>(
    watched: &mut WatchedServer<'reader>,
    prompt_name: &str,
    arguments_json: &str,
    claimed: &mut HashSet<String>,
    ask: &mut dyn LegacyUrlAsk,
    operation: FeatureOperation<'_, 'reader>,
) -> Result<PromptGetResult, FeatureOperationError> {
    let name = watched.server.config.name.clone();
    let mut admitted = admit(&watched.server, name.as_str(), operation).await?;
    if !watched.server.connection.capabilities.prompts {
        return Err(FeatureOperationError::PromptsUnsupported);
    }
    let connect = admitted.connect;
    let control = OperationControl {
        deadline_ms: admitted.deadline_ms,
        sources: connect.control.cancellation(),
    };

    loop {
        refresh_prompt_catalog(
            &mut watched.server,
            &mut watched.subscription,
            claimed,
            connect,
            operation.reader,
            operation.catalog_limits,
        )
        .await?;
        let snapshot = watched.server.connection.features.prompt_identity(
            catalogs_of(&watched.server, name.as_str()),
            prompt_name,
            Some(arguments_json),
        )?;

        if let Some(recovery) =
            ensure_feature_server_running(&mut watched.server, claimed, connect, operation.reader).await?
        {
            if let ServerRecovery::Restarted(subscription) = recovery {
                watched.subscription = subscription;
            }
            continue;
        }

        let call = FeatureCall {
            snapshot: &snapshot,
            seams: connect.seams,
            control,
            lifecycle: connect.lifecycle,
            access: connect.access,
            environment: connect.environment,
            app_version: connect.app_version,
            responder: operation.responder,
            elicitation_host: operation.elicitation_host,
            retiring: operation.retiring,
            runtime: operation.runtime,
            catalog_invalidated: operation.catalog_invalidated,
        };
        let rendered = request_prompt_get(
            &mut watched.server,
            prompt_name,
            arguments_json,
            call,
            ask,
            operation.catalog_limits.prompts,
        )
        .await?;
        admitted.authority.refresh_and_authorize(admitted.target).await?;

        return Ok(PromptGetResult {
            server_name: name.clone(),
            name: prompt_name.to_owned(),
            description: rendered.description,
            messages: rendered.messages,
            untrusted: true,
            protocol_diagnostic: None,
        });
    }
}

#[cfg(test)]
mod tests;
