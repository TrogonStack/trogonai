//! Bringing one server's resource, template or prompt catalog up to date.
//!
//! The three feature catalogs are refreshed the same way the tool catalog is,
//! and for the same reason: what is cached says which identity fetched it,
//! which connection and which catalog generation produced it, and how fresh it
//! still is. All of that has to still hold before an answer that came back is
//! allowed to replace what is there.
//!
//! What separates this from the tool catalog is what happens when the catalog
//! cannot be served. A tool catalog that is out of date is still published,
//! because the tools it names are what the model was told about. A feature
//! catalog is only ever read on demand, so one that is known to be answering
//! for the wrong identity is marked unavailable straight away, before anything
//! is sent, and stays that way until a fetch replaces it.

use std::collections::HashSet;

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::contract::McpTransport;
use crate::feature_cache::{
    CacheScope, Freshness, RefreshAction, ReplacementDecision, SnapshotMetadata, authorize_replacement, decide_refresh,
};
use crate::features::{prompts, resources};
use crate::operation_control::OperationControl;
use crate::runtime::Access;
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::authenticated_post::AuthenticatedPostError;
use crate::server_runtime::catalog::FeatureCatalogKind;
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::CredentialError;
use crate::server_runtime::feature_catalog::RefreshFailure;
use crate::server_runtime::feature_catalog_fetch::{
    FeatureCatalogError, FeatureCatalogFetch, fetch_feature_catalog_with_auth_retry,
};
use crate::server_runtime::feature_request::{FeatureCacheRequest, ServerProtocolIdentity, current_feature_cache_key};
use crate::server_runtime::feature_send::FeatureRequestError;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, current_auth_identity};
use crate::server_runtime::server::McpServer;
use crate::server_runtime::server_recovery::{RecoverError, ServerRecovery, ensure_feature_server_running};
use crate::stdio::elapsed_millis;
use crate::streamable_http::now_ms;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::{NO_ARGUMENTS, TRACE_SCOPE};

/// Why a feature catalog was not brought up to date.
#[derive(Debug, thiserror::Error)]
pub enum FeatureRefreshError {
    /// The authority the refresh was admitted under no longer reaches the
    /// server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// Working out or renewing the credential did not get there.
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    /// The headers to reach the server with could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// The child process could not be started again.
    #[error(transparent)]
    Recover(Box<RecoverError>),
    /// The listing itself did not get through.
    #[error(transparent)]
    Fetch(Box<FeatureCatalogError>),
    /// The credential changed between the pages of one listing.
    #[error("the credential changed while the catalog was being paged")]
    AuthIdentityChangedDuringPagination,
    /// The catalog has been refetched more times than a `u64` can count.
    #[error("the server has run out of catalog generations")]
    GenerationExhausted,
}

impl FeatureRefreshError {
    /// Whether this failure is one the catalog's bookkeeping should record.
    ///
    /// A caller who may not ask has learned nothing about the server, so
    /// nothing about the catalog changes.
    const fn worth_recording(&self) -> bool {
        !matches!(
            self,
            Self::Access(_) | Self::Credentials(CredentialError::AuthorityChanged)
        )
    }
}

/// The two refusals a recovery reports that the caller may not recover from.
fn from_recover(error: RecoverError) -> FeatureRefreshError {
    match error {
        RecoverError::Access(denied) => FeatureRefreshError::Access(denied),
        other => FeatureRefreshError::Recover(Box::new(other)),
    }
}

/// The two refusals a listing reports that the caller may not recover from.
fn from_fetch(error: FeatureCatalogError) -> FeatureRefreshError {
    match error {
        FeatureCatalogError::Access(denied) => FeatureRefreshError::Access(denied),
        FeatureCatalogError::Send(FeatureRequestError::Post(AuthenticatedPostError::Credential(
            CredentialError::AuthorityChanged,
        ))) => FeatureRefreshError::Credentials(CredentialError::AuthorityChanged),
        FeatureCatalogError::AuthIdentityChanged(_) => FeatureRefreshError::AuthIdentityChangedDuringPagination,
        other => FeatureRefreshError::Fetch(Box::new(other)),
    }
}

/// How much of each kind of listing this client will read.
///
/// The two are chosen together wherever a feature catalog is refreshed, because
/// which of them applies is decided by the catalog being refreshed rather than
/// by the caller.
#[derive(Clone, Copy, Debug)]
pub struct FeatureLimits<'call> {
    /// How much of a resource or template listing this client will read.
    pub resources: &'call resources::Limits,
    /// How much of a prompt listing this client will read.
    pub prompts: &'call prompts::Limits,
}

/// The wall clock the cache's freshness is measured against.
fn wall_millis(connect: ServerConnect<'_>) -> u64 {
    now_ms(connect.seams.clock).max(0).cast_unsigned()
}

/// What names this server and which revision its answers are filed under.
fn protocol_identity(server: &McpServer) -> ServerProtocolIdentity<'_> {
    ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    }
}

/// Writes a failed refresh into the catalog's bookkeeping, and says what the
/// caller is left with.
///
/// A failure does not empty the catalog: what is held is what was true the last
/// time the runtime could ask, and a failure only says the runtime could not ask again. So a
/// catalog that was servable before stays servable and the caller is told so;
/// only a caller who had nothing to serve gets the error.
fn recorded(
    server: &mut McpServer,
    kind: FeatureCatalogKind,
    source: Option<SnapshotMetadata>,
    may_serve_snapshot: bool,
    error: FeatureRefreshError,
    connect: ServerConnect<'_>,
) -> Result<bool, FeatureRefreshError> {
    if !error.worth_recording() {
        return Err(error);
    }
    let message = error.to_string();
    let now_ms = wall_millis(connect);
    server.connection.features.record_refresh_failure(
        &RefreshFailure {
            kind,
            source,
            may_serve_snapshot,
            error: &message,
        },
        now_ms,
        &server.config.name,
        connect.publication.tracer,
    );
    if may_serve_snapshot { Ok(true) } else { Err(error) }
}

/// Brings `server`'s resource or resource template catalog up to date.
///
/// # Errors
///
/// Whatever [`refresh_feature_catalog`] refused.
pub async fn refresh_resource_catalog<'reader>(
    server: &mut McpServer,
    templates: bool,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
    limits: FeatureLimits<'_>,
) -> Result<bool, FeatureRefreshError> {
    let kind = if templates {
        FeatureCatalogKind::ResourceTemplates
    } else {
        FeatureCatalogKind::Resources
    };
    refresh_feature_catalog(server, kind, held, claimed, connect, reader, limits).await
}

/// Brings `server`'s prompt catalog up to date.
///
/// # Errors
///
/// Whatever [`refresh_feature_catalog`] refused.
pub async fn refresh_prompt_catalog<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
    limits: FeatureLimits<'_>,
) -> Result<bool, FeatureRefreshError> {
    refresh_feature_catalog(
        server,
        FeatureCatalogKind::Prompts,
        held,
        claimed,
        connect,
        reader,
        limits,
    )
    .await
}

/// Brings one of `server`'s three feature catalogs up to date, if it is owed a
/// refresh.
///
/// Returns whether the catalog may be served: `true` both when it was refreshed
/// and when what is already there is good enough to answer out of, `false` when
/// what is cached belongs to a different identity and there is nothing to serve
/// until the fetch that is owed has happened.
///
/// # Errors
///
/// [`FeatureRefreshError`] when the caller may not reach the server, when the
/// credentials are being given up, when the child process could not be started
/// again, or when a fetch that had nothing to fall back on did not get through.
#[expect(
    clippy::too_many_lines,
    reason = "Kept together so admission decisions retain their ordering."
)]
pub async fn refresh_feature_catalog<'reader>(
    server: &mut McpServer,
    kind: FeatureCatalogKind,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
    limits: FeatureLimits<'_>,
) -> Result<bool, FeatureRefreshError> {
    let name = server.config.name.clone();
    let target = Target::FeatureServer(name.as_str());
    let access = AuthEffectAccess {
        target,
        ..connect.access
    };
    let may_mutate = matches!(access.access, Access::Unrestricted);
    let deadline_ms = connect.control.deadline_ms.unwrap_or_else(|| {
        elapsed_millis(connect.seams.clock).saturating_add(i64::from(server.config.operation_timeout_ms))
    });
    let connect = ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(deadline_ms),
            ..connect.control
        },
        access,
        ..connect
    };

    loop {
        let mut guard = OperationAccessGuard::new(access.access, access.runtime_generation).await?;
        guard.authorize(target)?;

        let initial = server.connection.features.state(kind, server.auth_generation);
        let initially_invalidated = held
            .as_ref()
            .is_some_and(|state| state.has_invalidation_for(kind.invalidation()));
        let initial_scope = initial.metadata.map_or(CacheScope::Private, |metadata| metadata.scope);
        guard.refresh_and_authorize(target).await?;
        let requested_key = current_feature_cache_key(
            server,
            FeatureCacheRequest {
                capability: kind.capability(),
                normalized_arguments: NO_ARGUMENTS,
                scope: initial_scope,
            },
            connect.lifecycle,
            access,
            connect.environment,
            elapsed_millis(connect.seams.clock),
        )
        .await?;

        let mut may_serve_snapshot = false;
        if let Some(metadata) = initial.metadata {
            let decision = decide_refresh(&metadata, &requested_key, wall_millis(connect), initially_invalidated);
            may_serve_snapshot = decision.may_serve_snapshot && initial.available;
            if decision.action != RefreshAction::Refresh {
                guard.refresh_and_authorize(target).await?;
                return Ok(may_serve_snapshot);
            }
            if !may_serve_snapshot
                && may_mutate
                && server
                    .connection
                    .features
                    .availability(kind)
                    .metadata
                    .is_some_and(|current| {
                        current.connection_generation == metadata.connection_generation
                            && current.catalog_generation == metadata.catalog_generation
                            && current.key == metadata.key
                    })
            {
                server.connection.features.set_available(kind, false);
            }
        }

        match ensure_feature_server_running(server, claimed, connect, reader).await {
            Ok(None) => {}
            Ok(Some(recovery)) => {
                if let ServerRecovery::Restarted(subscription) = recovery {
                    *held = subscription;
                }
                continue;
            }
            Err(error) => {
                return recorded(
                    server,
                    kind,
                    initial.metadata,
                    may_serve_snapshot,
                    from_recover(error),
                    connect,
                );
            }
        }

        let invalidation_generation = held
            .as_ref()
            .map_or(0, |state| state.invalidation_generation_for(kind.invalidation()));
        let source_connection_generation = server.connection_generation;
        let fetched = match fetch_feature_catalog_with_auth_retry(
            server,
            kind,
            FeatureCatalogFetch {
                seams: connect.seams,
                control: OperationControl {
                    sources: connect.control.cancellation(),
                    deadline_ms,
                },
                lifecycle: connect.lifecycle,
                access,
                environment: connect.environment,
                app_version: connect.app_version,
                resource_limits: limits.resources,
                prompt_limits: limits.prompts,
            },
        )
        .await
        {
            Ok(fetched) => fetched,
            Err(error) => {
                return recorded(
                    server,
                    kind,
                    initial.metadata,
                    may_serve_snapshot,
                    from_fetch(error),
                    connect,
                );
            }
        };
        guard.refresh_and_authorize(target).await?;

        let scope = fetched.scope();
        let replacement_key = match fetched.auth_identity() {
            Some(identity) => protocol_identity(server).cache_key(kind.capability(), NO_ARGUMENTS, scope, identity),
            None => {
                current_feature_cache_key(
                    server,
                    FeatureCacheRequest {
                        capability: kind.capability(),
                        normalized_arguments: NO_ARGUMENTS,
                        scope,
                    },
                    connect.lifecycle,
                    access,
                    connect.environment,
                    elapsed_millis(connect.seams.clock),
                )
                .await?
            }
        };
        let digest = fetched.digest();

        if server.connection_generation != source_connection_generation {
            return Ok(server.connection.features.is_available(kind, server.auth_generation));
        }
        let active_key = if scope == CacheScope::Private && server.config.transport != McpTransport::Stdio {
            let identity = current_auth_identity(server, connect.environment)?;
            protocol_identity(server).cache_key(kind.capability(), NO_ARGUMENTS, scope, identity)
        } else {
            replacement_key
        };
        if active_key != replacement_key {
            return Err(FeatureRefreshError::AuthIdentityChangedDuringPagination);
        }

        let latest = server.connection.features.state(kind, server.auth_generation);
        let generation = match latest.metadata {
            Some(metadata) => {
                let Some(source) = initial.metadata else {
                    trogonai_harness_host::trace_log!(
                        connect.publication.tracer,
                        TRACE_SCOPE,
                        "rejected stale feature refresh server={} feature={} reason=source_missing",
                        name,
                        kind.label()
                    );
                    return Ok(latest.available);
                };
                match authorize_replacement(
                    &metadata,
                    source.connection_generation,
                    source.catalog_generation,
                    &active_key,
                    &replacement_key,
                    &digest,
                ) {
                    ReplacementDecision::RejectStaleGeneration => {
                        trogonai_harness_host::trace_log!(
                            connect.publication.tracer,
                            TRACE_SCOPE,
                            "rejected stale feature refresh server={} feature={} source_connection_generation={} source_catalog_generation={}",
                            name,
                            kind.label(),
                            source.connection_generation,
                            source.catalog_generation
                        );
                        return Ok(latest.available);
                    }
                    ReplacementDecision::RejectCacheKey => {
                        let message = FeatureRefreshError::AuthIdentityChangedDuringPagination.to_string();
                        let now_ms = wall_millis(connect);
                        server.connection.features.record_refresh_failure(
                            &RefreshFailure {
                                kind,
                                source: Some(source),
                                may_serve_snapshot: false,
                                error: &message,
                            },
                            now_ms,
                            &name,
                            connect.publication.tracer,
                        );
                        return Ok(latest.available);
                    }
                    ReplacementDecision::MetadataOnly => metadata.catalog_generation,
                    ReplacementDecision::ReplaceSnapshot => metadata
                        .catalog_generation
                        .checked_add(1)
                        .ok_or(FeatureRefreshError::GenerationExhausted)?,
                }
            }
            None => {
                if initial.metadata.is_some() {
                    return Ok(latest.available);
                }
                1
            }
        };

        let metadata = SnapshotMetadata {
            key: replacement_key,
            connection_generation: source_connection_generation,
            catalog_generation: generation,
            fetched_at_ms: fetched.fetched_at_ms(),
            expires_at_ms: fetched.expires_at_ms(),
            scope,
            freshness: Freshness::Fresh,
            refresh_attempt: 0,
            retry_at_ms: 0,
            content_digest: digest,
            subscription: held.as_ref().map(SubscriptionState::identity),
        };
        let auth_generation = server.auth_generation;
        drop(server.connection.features.publish(fetched, metadata, auth_generation));
        if let Some(state) = held.as_mut() {
            state.clear_invalidation_through_for(kind.invalidation(), invalidation_generation);
        }
        trogonai_harness_host::trace_log!(
            connect.publication.tracer,
            TRACE_SCOPE,
            "feature cache snapshot replaced server={} feature={} generation={}",
            name,
            kind.label(),
            generation
        );
        return Ok(true);
    }
}

#[cfg(test)]
mod tests;
