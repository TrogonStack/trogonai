//! Bringing one server's tool catalog up to date.
//!
//! A refresh is not simply a fetch. What is cached says which identity it was
//! fetched for, which connection and which catalog produced it, and how fresh
//! it still is; every one of those has to still hold before an answer that came
//! back is allowed to replace it. So the work is: decide whether a fetch is
//! owed at all, fetch, and then decide again whether what came back is still an
//! answer to the question that was asked.
//!
//! The decision is taken twice on purpose. Between the first look and the fetch
//! the credential can be renewed, the connection can be replaced, and another
//! caller can have refreshed the catalog already. Taking it again just before
//! the fetch is what makes two callers asking at once cost one fetch rather
//! than two.
//!
//! A fetch that fails does not empty the catalog. The catalog is what was true
//! the last time the runtime could ask; a failure only says the runtime could not ask again, so
//! the bookkeeping ages and the tools stay. The exceptions are the two failures
//! that say the connection itself is wrong rather than unreachable: a refusal
//! and an expired session both get a new connection instead, and the caller is
//! told the catalog is worth asking for again.

use std::collections::{HashMap, HashSet};

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::feature_cache::{
    CacheScope, RefreshAction, ReplacementDecision, SnapshotMetadata, authorize_replacement, begin_refresh,
    decide_refresh, effective_freshness,
};
use crate::legacy_http_sse::HttpSseError;
use crate::legacy_streamable_http::LegacyError;
use crate::operation_control::OperationControl;
use crate::protocol_negotiation::{MODERN_PROTOCOL_VERSION, Protocol as StdioProtocol};
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::auth_challenge_capture::{AuthorityChangedError, capture_auth_header};
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::catalog_store::{
    cached_scope, current_cache_key, record_tool_refresh_failure, tools_cache_key,
};
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::{CredentialError, authorize_pending_challenge_if_automated};
use crate::server_runtime::digest::digest_mcp_tools;
use crate::server_runtime::legacy_reconnect::{
    Reconnect, ReconnectError, reconnect_legacy, recover_legacy_http_session,
};
use crate::server_runtime::published_tools::{ToolPublication, build_protocol_tools};
use crate::server_runtime::request_ids::HttpRequestIds;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, current_auth_identity};
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::server_runtime::subscription_recovery::{RecoveryError, recover_finished_tool_subscription};
use crate::server_runtime::tool_catalog_fetch::{
    CurrentToolCatalogFetch, ToolCatalogError, fetch_current_tool_catalog,
};
use crate::stdio::elapsed_millis;
use crate::streamable_http::now_ms;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::TRACE_SCOPE;

/// Why a tool catalog was not brought up to date.
///
/// Everything a fetch itself can refuse is written into the catalog's
/// bookkeeping instead of being returned, because a server the runtime could not reach
/// is not a caller error. Only the two refusals that say the caller may not ask
/// at all come back here.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// The authority the refresh was admitted under no longer reaches the
    /// server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// Working out or renewing the credential did not get there.
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    /// The authority the server answers to moved on mid-refresh.
    #[error(transparent)]
    Authority(#[from] AuthorityChangedError),
    /// The headers to reach the server with could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// A replacement connection could not be opened.
    #[error(transparent)]
    Reconnect(Box<ReconnectError>),
    /// The finished subscription could not be replaced.
    #[error(transparent)]
    Recovery(Box<RecoveryError>),
    /// The server has been refetched more times than a `u64` can count.
    #[error("the server has run out of catalog generations")]
    GenerationExhausted,
}

impl From<ReconnectError> for RefreshError {
    fn from(error: ReconnectError) -> Self {
        Self::Reconnect(Box::new(error))
    }
}

impl From<RecoveryError> for RefreshError {
    fn from(error: RecoveryError) -> Self {
        Self::Recovery(Box::new(error))
    }
}

impl RefreshError {
    /// Whether this failure is one the catalog's bookkeeping should record.
    ///
    /// A caller who may not ask has learned nothing about the server, so
    /// nothing about the catalog changes. Everything else is a refresh that was
    /// tried and did not get there.
    const fn worth_recording(&self) -> bool {
        !matches!(
            self,
            Self::Access(_) | Self::Authority(_) | Self::Credentials(CredentialError::AuthorityChanged)
        )
    }
}

/// What a failure would be recorded against, while a refresh is in flight.
#[derive(Clone, Copy, Debug)]
struct RefreshAttempt {
    source: SnapshotMetadata,
    may_serve_snapshot: bool,
}

/// What the server said when it refused the fetch, when that is what happened.
fn refusal_challenge(error: &ToolCatalogError) -> Option<Option<String>> {
    match error {
        ToolCatalogError::LegacyTransport(LegacyError::McpAuthenticationRequired { challenge })
        | ToolCatalogError::Sse(HttpSseError::McpAuthenticationRequired { challenge }) => Some(challenge.clone()),
        _ => None,
    }
}

/// Whether the fetch failed because the server no longer knows the session.
const fn session_expired(error: &ToolCatalogError) -> bool {
    matches!(error, ToolCatalogError::LegacyTransport(LegacyError::McpSessionExpired))
}

/// The fetch failure the caller may not recover from, when it is one of those.
fn fatal_refusal(error: &ToolCatalogError) -> Option<RefreshError> {
    match error {
        ToolCatalogError::Access(denied) => Some(RefreshError::Access(denied.clone())),
        ToolCatalogError::Post(
            crate::server_runtime::authenticated_post::AuthenticatedPostError::Credential(
                CredentialError::AuthorityChanged,
            )
            | crate::server_runtime::authenticated_post::AuthenticatedPostError::CredentialBeforeSend(
                CredentialError::AuthorityChanged,
            ),
        ) => Some(RefreshError::Credentials(CredentialError::AuthorityChanged)),
        _ => None,
    }
}

/// Whether `server` is holding one of the two older transports open.
const fn holds_legacy(transport: &ServerTransport) -> bool {
    matches!(
        transport,
        ServerTransport::LegacyHttp(_) | ServerTransport::LegacySse(_)
    )
}

/// Which revision this server's published tools are built for.
fn published_protocol(server: &McpServer) -> StdioProtocol {
    if server.connection.negotiated_protocol_version == MODERN_PROTOCOL_VERSION {
        StdioProtocol::Modern
    } else {
        StdioProtocol::Legacy
    }
}

/// Brings `server`'s tool catalog up to date, if it is owed a refresh.
///
/// Returns whether the catalog may be served: `true` both when it was refreshed
/// and when what is already there is good enough to answer out of, `false` when
/// what is cached belongs to a different identity and there is nothing to serve
/// until the fetch that is owed has happened.
///
/// # Errors
///
/// [`RefreshError`] when the caller may not reach the server, when the
/// credentials are being given up, or when opening a replacement connection did
/// not work out. A fetch that simply did not get through is written into the
/// catalog's bookkeeping and reported as whether the held catalog may still be
/// served.
pub async fn refresh_tool_catalog<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<bool, RefreshError> {
    let mut attempt = None;
    let outcome = refresh_catalog_once(server, held, claimed, by_identity, connect, reader, &mut attempt).await;
    if let Err(error) = &outcome
        && error.worth_recording()
        && let Some(attempt) = attempt
    {
        record_tool_refresh_failure(
            server,
            &attempt.source,
            attempt.may_serve_snapshot,
            wall_millis(connect),
            &error.to_string(),
            connect.publication.tracer,
        );
    }
    outcome
}

/// The wall clock the cache's freshness is measured against.
fn wall_millis(connect: ServerConnect<'_>) -> u64 {
    now_ms(connect.seams.clock).max(0).cast_unsigned()
}

/// Whether a subscription has seen changes nothing has acted on yet.
fn invalidated(held: &Option<SubscriptionState<'_>>) -> bool {
    held.as_ref().is_some_and(SubscriptionState::has_invalidation)
}

#[expect(
    clippy::too_many_lines,
    reason = "Kept together so admission decisions retain their ordering."
)]
async fn refresh_catalog_once<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
    attempt: &mut Option<RefreshAttempt>,
) -> Result<bool, RefreshError> {
    if server.state != ServerState::Ready && server.state != ServerState::Failed {
        return Ok(true);
    }
    let mut guard = OperationAccessGuard::new(connect.access.access, connect.access.runtime_generation).await?;
    let target = connect.access.target;
    let may_mutate = matches!(connect.access.access, crate::runtime::Access::Unrestricted);
    guard.authorize(target)?;

    let deadline_ms = connect.control.deadline_ms.unwrap_or_else(|| {
        elapsed_millis(connect.seams.clock).saturating_add(i64::from(server.config.operation_timeout_ms))
    });
    let connect = ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(deadline_ms),
            ..connect.control
        },
        ..connect
    };

    if may_mutate {
        recover_finished_tool_subscription(server, held, claimed, connect, reader).await?;
    }

    let Some(initial) = server.connection.tool_catalog.metadata else {
        return Ok(true);
    };
    let initially_invalidated = invalidated(held);
    guard.refresh_and_authorize(target).await?;
    let initial_key = current_cache_key(
        server,
        initial.scope,
        connect.lifecycle,
        connect.access,
        connect.environment,
        elapsed_millis(connect.seams.clock),
    )
    .await?;
    let initial_decision = decide_refresh(&initial, &initial_key, wall_millis(connect), initially_invalidated);
    if initial_decision.action != RefreshAction::Refresh {
        trogonai_harness_host::trace_log!(
            connect.publication.tracer,
            TRACE_SCOPE,
            "tool cache decision server={} action={:?} freshness={:?} catalog_generation={}",
            server.config.name,
            initial_decision.action,
            effective_freshness(&initial, wall_millis(connect), initially_invalidated),
            initial.catalog_generation
        );
        guard.refresh_and_authorize(target).await?;
        return Ok(initial_decision.may_serve_snapshot);
    }
    if initial.key != initial_key && holds_legacy(&server.connection.transport) {
        guard.refresh_and_authorize(target).await?;
        if !may_mutate {
            return Ok(initial_decision.may_serve_snapshot);
        }
        *held = reconnect_legacy(server, claimed, connect, Reconnect::WhenCredentialsChanged, reader).await?;
        return Ok(true);
    }

    guard.refresh_and_authorize(target).await?;
    let requested_key = current_cache_key(
        server,
        initial.scope,
        connect.lifecycle,
        connect.access,
        connect.environment,
        elapsed_millis(connect.seams.clock),
    )
    .await?;
    guard.refresh_and_authorize(target).await?;
    let Some(current) = server.connection.tool_catalog.metadata else {
        return Ok(true);
    };
    let decision = decide_refresh(&current, &requested_key, wall_millis(connect), invalidated(held));
    if decision.action != RefreshAction::Refresh {
        return Ok(decision.may_serve_snapshot);
    }
    if may_mutate {
        server.connection.tool_catalog.metadata = Some(begin_refresh(&current));
        if !decision.may_serve_snapshot {
            server.connection.tool_catalog.available = false;
        }
    }
    let invalidation_generation = held.as_ref().map_or(0, SubscriptionState::invalidation_generation);
    *attempt = Some(RefreshAttempt {
        source: current,
        may_serve_snapshot: decision.may_serve_snapshot,
    });

    let fetched = match fetch_current_tool_catalog(
        server,
        &mut HttpRequestIds::Server,
        CurrentToolCatalogFetch {
            seams: connect.seams,
            control: OperationControl {
                sources: connect.control.cancellation(),
                deadline_ms,
            },
            lifecycle: connect.lifecycle,
            access: connect.access,
            environment: connect.environment,
            app_version: connect.app_version,
            limits: connect.limits,
        },
    )
    .await
    {
        Ok(fetched) => fetched,
        Err(error) => {
            if let Some(fatal) = fatal_refusal(&error) {
                *attempt = None;
                return Err(fatal);
            }
            if let Some(challenge) = refusal_challenge(&error) {
                if !may_mutate {
                    guard.refresh_and_authorize(target).await?;
                    return Ok(decision.may_serve_snapshot);
                }
                capture_auth_header(server, challenge.as_deref(), connect.waiters)?;
                guard.refresh_and_authorize(target).await?;
                if authorize_pending_challenge_if_automated(server, connect.lifecycle, connect.environment).await? {
                    guard.refresh_and_authorize(target).await?;
                    *held =
                        reconnect_legacy(server, claimed, connect, Reconnect::WhenCredentialsChanged, reader).await?;
                    *attempt = None;
                    return Ok(true);
                }
                return Ok(decision.may_serve_snapshot);
            }
            if session_expired(&error) {
                guard.refresh_and_authorize(target).await?;
                if !may_mutate {
                    return Ok(decision.may_serve_snapshot);
                }
                *held = recover_legacy_http_session(server, claimed, connect, reader).await?;
                *attempt = None;
                return Ok(true);
            }
            if may_mutate {
                record_tool_refresh_failure(
                    server,
                    &current,
                    decision.may_serve_snapshot,
                    wall_millis(connect),
                    &error.to_string(),
                    connect.publication.tracer,
                );
            }
            return Ok(decision.may_serve_snapshot);
        }
    };

    let scope = cached_scope(fetched.catalog.cache_scope);
    let replacement_key = match fetched.auth_identity {
        Some(auth_identity) => tools_cache_key(server, scope, auth_identity),
        None => {
            current_cache_key(
                server,
                scope,
                connect.lifecycle,
                connect.access,
                connect.environment,
                elapsed_millis(connect.seams.clock),
            )
            .await?
        }
    };
    if fetched.auth_identity.is_none()
        && server.config.transport == crate::contract::McpTransport::Http
        && server.connection.transport.legacy_http().is_none()
    {
        record_tool_refresh_failure(
            server,
            &current,
            decision.may_serve_snapshot,
            wall_millis(connect),
            "the fetch produced no authenticated identity",
            connect.publication.tracer,
        );
        *attempt = None;
        return Ok(decision.may_serve_snapshot);
    }
    let subscription_identity = held.as_ref().map(|state| state.identity());
    guard.refresh_and_authorize(target).await?;

    let publication = ToolPublication {
        protocol: published_protocol(server),
        ..*connect.publication
    };
    let mut replacement = build_protocol_tools(&publication, &fetched.catalog.tools, claimed, by_identity);
    let proposed = SnapshotMetadata {
        key: replacement_key,
        connection_generation: current.connection_generation,
        catalog_generation: current.catalog_generation,
        fetched_at_ms: fetched.catalog.fetched_at_ms,
        expires_at_ms: fetched.catalog.expires_at_ms,
        scope,
        content_digest: digest_mcp_tools(&replacement.tools),
        subscription: subscription_identity,
        freshness: crate::feature_cache::Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
    };
    replacement.metadata = Some(proposed);

    if server.connection_generation != current.connection_generation {
        *attempt = None;
        return Ok(server_catalog_available(server));
    }

    let active_key = if scope == CacheScope::Private && server.config.transport != crate::contract::McpTransport::Stdio
    {
        tools_cache_key(server, scope, current_auth_identity(server, connect.environment)?)
    } else {
        replacement_key
    };
    let Some(latest) = server.connection.tool_catalog.metadata else {
        *attempt = None;
        return Ok(false);
    };
    let transition = authorize_replacement(
        &latest,
        current.connection_generation,
        current.catalog_generation,
        &active_key,
        &proposed.key,
        &proposed.content_digest,
    );
    *attempt = None;
    commit_replacement(
        server,
        held,
        CatalogCommit {
            transition,
            latest: &latest,
            source: &current,
            may_serve_snapshot: decision.may_serve_snapshot,
            invalidation_generation,
            now_ms: wall_millis(connect),
            tracer: connect.publication.tracer,
        },
        replacement,
    )
}

/// Everything writing a refreshed catalog back needs that is not the catalog.
struct CatalogCommit<'commit> {
    transition: ReplacementDecision,
    latest: &'commit SnapshotMetadata,
    source: &'commit SnapshotMetadata,
    may_serve_snapshot: bool,
    invalidation_generation: u64,
    now_ms: u64,
    tracer: &'commit trogonai_harness_host::Tracer,
}

/// Writes a refreshed catalog back, or says why it was not written.
fn commit_replacement(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'_>>,
    commit: CatalogCommit<'_>,
    mut replacement: crate::server_runtime::catalog::ToolCatalogSnapshot,
) -> Result<bool, RefreshError> {
    match commit.transition {
        ReplacementDecision::RejectStaleGeneration => {
            trogonai_harness_host::trace_log!(
                commit.tracer,
                TRACE_SCOPE,
                "rejected stale tool refresh server={} source_connection_generation={} source_catalog_generation={}",
                server.config.name,
                commit.source.connection_generation,
                commit.source.catalog_generation
            );
            Ok(server_catalog_available(server))
        }
        ReplacementDecision::RejectCacheKey => {
            record_tool_refresh_failure(
                server,
                commit.source,
                commit.may_serve_snapshot,
                commit.now_ms,
                "the credential changed while the catalog was being paged",
                commit.tracer,
            );
            Ok(commit.may_serve_snapshot)
        }
        ReplacementDecision::MetadataOnly => {
            let Some(mut metadata) = replacement.metadata.take() else {
                return Ok(server_catalog_available(server));
            };
            metadata.catalog_generation = commit.latest.catalog_generation;
            metadata.connection_generation = commit.latest.connection_generation;
            let fetched_at_ms = metadata.fetched_at_ms;
            let expires_at_ms = metadata.expires_at_ms;
            let catalog_generation = metadata.catalog_generation;
            server.connection.tool_catalog.metadata = Some(metadata);
            server.connection.tool_catalog.auth_generation = server.auth_generation;
            server.connection.tool_catalog.available = true;
            server.ready(commit.now_ms);
            if let Some(state) = held.as_mut() {
                state.clear_invalidation_through(commit.invalidation_generation);
            }
            let stats = held.as_ref().map(|state| state.notification_stats());
            trogonai_harness_host::trace_log!(
                commit.tracer,
                TRACE_SCOPE,
                "tool cache refreshed without schema change server={} catalog_generation={} fetched_at_ms={} expiry_ms={} notifications_seen={} notifications_coalesced={}",
                server.config.name,
                catalog_generation,
                fetched_at_ms,
                expires_at_ms,
                stats.map_or(0, |stats| stats.seen),
                stats.map_or(0, |stats| stats.coalesced)
            );
            Ok(true)
        }
        ReplacementDecision::ReplaceSnapshot => {
            let next_catalog_generation = commit
                .latest
                .catalog_generation
                .checked_add(1)
                .ok_or(RefreshError::GenerationExhausted)?;
            let Some(mut metadata) = replacement.metadata.take() else {
                return Ok(server_catalog_available(server));
            };
            metadata.catalog_generation = next_catalog_generation;
            metadata.connection_generation = commit.latest.connection_generation;
            replacement.metadata = Some(metadata);
            replacement.auth_generation = server.auth_generation;
            let tool_count = replacement.tools.len();
            server.connection.tool_catalog = replacement;
            server.catalog_generation = next_catalog_generation;
            server.ready(commit.now_ms);
            if let Some(state) = held.as_mut() {
                state.clear_invalidation_through(commit.invalidation_generation);
            }
            let stats = held.as_ref().map(|state| state.notification_stats());
            trogonai_harness_host::trace_log!(
                commit.tracer,
                TRACE_SCOPE,
                "tool cache snapshot replaced server={} catalog_generation={} tools={} notifications_seen={} notifications_coalesced={}",
                server.config.name,
                next_catalog_generation,
                tool_count,
                stats.map_or(0, |stats| stats.seen),
                stats.map_or(0, |stats| stats.coalesced)
            );
            Ok(true)
        }
    }
}

/// A server and whatever is watching it for changes.
///
/// The change subscription is not the server's: it belongs to whoever is
/// reading the transport's frames. Bringing a catalog up to date can end that
/// subscription and open a replacement, so the two travel together wherever a
/// refresh reaches more than one server.
#[derive(Debug)]
pub struct WatchedServer<'reader> {
    /// The server.
    pub server: McpServer,
    /// The change subscription open on it, when there is one.
    pub subscription: Option<SubscriptionState<'reader>>,
}

impl<'reader> WatchedServer<'reader> {
    /// Pairs servers with the subscriptions held for them, by position.
    ///
    /// A caller that keeps the two halves apart between calls has to put them
    /// back together for the length of one, and the pairing rule belongs
    /// beside the type it produces rather than in whichever crate is calling.
    /// Lengths that disagree are padded with no subscription rather than
    /// refused, so an alignment that has drifted costs the drifted servers
    /// their change notifications instead of costing the caller the call.
    #[must_use]
    pub fn pair(servers: Vec<McpServer>, subscriptions: Vec<Option<SubscriptionState<'reader>>>) -> Vec<Self> {
        let mut subscriptions = subscriptions.into_iter();
        servers
            .into_iter()
            .map(|server| Self {
                server,
                subscription: subscriptions.next().flatten(),
            })
            .collect()
    }

    /// Splits the pairing back into the halves [`WatchedServer::pair`] made it
    /// from, in the same order.
    #[must_use]
    pub fn unpair(watched: Vec<Self>) -> (Vec<McpServer>, Vec<Option<SubscriptionState<'reader>>>) {
        let mut servers = Vec::with_capacity(watched.len());
        let mut subscriptions = Vec::with_capacity(watched.len());
        for entry in watched {
            servers.push(entry.server);
            subscriptions.push(entry.subscription);
        }
        (servers, subscriptions)
    }
}

/// How one of `watched` is asked about, given how the caller was admitted.
fn per_server<'call>(
    connect: ServerConnect<'call>,
    publication: &'call ToolPublication<'call>,
    name: &'call str,
) -> ServerConnect<'call> {
    ServerConnect {
        publication,
        access: AuthEffectAccess {
            target: Target::ToolServer(name),
            ..connect.access
        },
        ..connect
    }
}

/// Brings every reachable server's tool catalog up to date.
///
/// A server the caller may not reach is skipped rather than refused, because a
/// sweep is not a request for any one of them. A server that could not be
/// asked is traced and the sweep goes on: one unreachable server does not stop
/// the others from being current.
pub async fn refresh_all_tool_catalogs<'reader>(
    watched: &mut [WatchedServer<'reader>],
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<(), AccessError> {
    let guard = OperationAccessGuard::new(connect.access.access, connect.access.runtime_generation).await?;
    for entry in watched {
        let name = entry.server.config.name.clone();
        if !guard.allows(Target::ToolServer(&name)) {
            continue;
        }
        let publication = ToolPublication {
            server_name: &name,
            server_instructions: None,
            transport: entry.server.config.transport,
            ..*connect.publication
        };
        if let Err(error) = refresh_tool_catalog(
            &mut entry.server,
            &mut entry.subscription,
            claimed,
            &mut HashMap::new(),
            per_server(connect, &publication, &name),
            reader,
        )
        .await
        {
            trogonai_harness_host::trace_log!(
                connect.publication.tracer,
                TRACE_SCOPE,
                "tool cache refresh check failed server={} err={}",
                name,
                error
            );
        }
    }
    Ok(())
}

/// Brings up to date whichever server publishes the tool called `name`.
///
/// Nothing happens when no server publishes it: a name the runtime does not know is not
/// a server the runtime should go and ask about.
///
/// # Errors
///
/// Whatever refreshing that one server refused.
pub async fn refresh_tool_catalog_for_name<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<(), RefreshError> {
    let Some(entry) = watched.iter_mut().find(|entry| {
        entry
            .server
            .connection
            .tool_catalog
            .tools
            .iter()
            .any(|tool| tool.prefixed_name == name)
    }) else {
        return Ok(());
    };
    let server_name = entry.server.config.name.clone();
    let publication = ToolPublication {
        server_name: &server_name,
        server_instructions: None,
        transport: entry.server.config.transport,
        ..*connect.publication
    };
    refresh_tool_catalog(
        &mut entry.server,
        &mut entry.subscription,
        claimed,
        by_identity,
        per_server(connect, &publication, &server_name),
        reader,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
