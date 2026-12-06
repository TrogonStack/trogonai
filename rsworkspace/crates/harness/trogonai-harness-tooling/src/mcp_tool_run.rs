//! One tool call, from the name the model wrote to the text it reads back.
//!
//! A question raised mid-call is put to whoever owns the registry of people
//! waiting on a legacy URL. That registry outlives every call made against it,
//! while the questions one call is asked belong to the call, so the two cannot
//! be borrowed against one another here. Whoever owns the registry is asked
//! instead, through [`LegacyUrlToolAsk`].
//!
//! A round's origin names the snapshot the round was planned against, and the
//! snapshot is refreshed by the round that follows. So a round that is owed a
//! terminal keeps the pieces of its origin rather than the origin itself, and
//! builds one again when the terminal is finally reported.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use trogonai_harness_host::trace_log;
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::call_result::{CallResult, CallStatus, InputOrigin};
use trogonai_harness_mcp::contract::McpTransport;
use trogonai_harness_mcp::elicitation::{LegacyUrlRetryDecision, Operation, Wire};
use trogonai_harness_mcp::feature_cache::{
    Freshness, NotificationDecision, NotificationKind, Protocol, SnapshotMetadata, SubscriptionExpectation,
    classify_notification, request_refresh,
};
use trogonai_harness_mcp::features::tools;
use trogonai_harness_mcp::legacy_url_interaction::{CatalogGuard, Interaction, InteractionError};
use trogonai_harness_mcp::legacy_url_registry::RuntimeStatus;
use trogonai_harness_mcp::mrtr;
use trogonai_harness_mcp::operation_control::{CancellationSources, OperationControl, OperationHalted};
use trogonai_harness_mcp::runtime::{
    CallOptions, Continuation, ContinuationTerminal, RuntimeError, stale_definition_output,
};
use trogonai_harness_mcp::server_runtime::access_guard::{AccessError, OperationAccessGuard, reauthorize_operation};
use trogonai_harness_mcp::server_runtime::catalog::ToolCallSnapshot;
use trogonai_harness_mcp::server_runtime::catalog_identity::{
    SnapshotConnection, ToolCatalogUnavailableError, refresh_snapshot_after_unsent_recovery, server_serves_snapshot,
    snapshot_still_current,
};
use trogonai_harness_mcp::server_runtime::catalog_refresh::{
    RefreshError, WatchedServer, refresh_tool_catalog_for_name,
};
use trogonai_harness_mcp::server_runtime::catalog_store::feature_protocol;
use trogonai_harness_mcp::server_runtime::connect::ServerConnect;
use trogonai_harness_mcp::server_runtime::connection::{
    ConnectionControl, catalog_operation_deadline_ms, elicitation_deadline_ms,
};
use trogonai_harness_mcp::server_runtime::feature_request::terminal_outcome_for_call_status;
use trogonai_harness_mcp::server_runtime::handshake::{legacy_wire_for_server, response_frame_cap};
use trogonai_harness_mcp::server_runtime::legacy_elicitation::LegacyElicitationHost;
use trogonai_harness_mcp::server_runtime::lookup::{Reach, lookup_tool};
use trogonai_harness_mcp::server_runtime::server::{McpServer, ServerTransport};
use trogonai_harness_mcp::server_runtime::server_recovery::{RecoverError, ServerRecovery, recover_server};
use trogonai_harness_mcp::server_runtime::tool_binding::binding_for_snapshot;
use trogonai_harness_mcp::server_runtime::tool_send::{StdioToolCall, call_stdio_tool_once_with_notifications};
use trogonai_harness_mcp::stdio::{RequestError, elapsed_millis};
use trogonai_harness_mcp::stdio_dispatcher::DispatcherSeams;
use trogonai_harness_mcp::tool_subscription::ReaderStatus;
use trogonai_harness_types::{IdError, McpServerId, McpToolBinding, ToolName};

use crate::limits::OutputLimit;
use crate::mcp_result::frame_too_large_call_result;
use crate::mcp_tool_call::{RemoteToolCall, RemoteToolCallError, call_tool_http, call_tool_sse};

mod constants;
use constants::{MAX_INPUT_ROUNDS, TRACE_SCOPE};

/// Whoever owns the registry of people waiting on a legacy URL, asked to wait
/// on one for the length of a question a tool call raised.
#[async_trait::async_trait(?Send)]
pub trait LegacyUrlToolAsk {
    /// Waits for the interaction to finish, and says what to do next.
    ///
    /// # Errors
    ///
    /// Returns whatever registering or waiting on the interaction refused with.
    async fn ask(&mut self, interaction: &Interaction<'_>) -> Result<LegacyUrlRetryDecision, InteractionError>;
}

/// Why a tool call did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum ToolRunError {
    /// Somebody asked for the call to stop, or the runtime is retiring.
    #[error("Cancelled")]
    Cancelled,
    /// The authority the call was admitted under no longer reaches the tool.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The catalog the call needs could not be brought up to date.
    #[error(transparent)]
    Catalog(#[from] RefreshError),
    /// The catalog entry the call was planned against is no longer published.
    #[error("McpToolCatalogChanged")]
    ToolCatalogChanged,
    /// The server has published no catalog to plan a call against.
    #[error(transparent)]
    CatalogUnavailable(#[from] ToolCatalogUnavailableError),
    /// The server has no connection left to put the call on.
    #[error("McpConnectionClosed")]
    ConnectionClosed,
    /// The arguments the model wrote do not fit the tool's schema.
    #[error("McpInvalidToolArguments")]
    InvalidToolArguments,
    /// The arguments could not be read against the tool's schema at all.
    #[error(transparent)]
    Arguments(#[from] tools::Error),
    /// The call could not be put on a remote connection.
    #[error(transparent)]
    Remote(#[from] Box<RemoteToolCallError>),
    /// The request on the child process failed.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// The connection could not be opened again after an unsent request.
    #[error(transparent)]
    Recover(#[from] Box<RecoverError>),
    /// The call ran out of time, or was given up on.
    #[error(transparent)]
    Halted(#[from] OperationHalted),
    /// The server asked a question in a shape nothing can read.
    #[error("McpInvalidInputRequired")]
    InvalidInputRequired,
    /// The answers to a question do not fit what was asked.
    #[error("McpInvalidInputResponses")]
    InvalidInputResponses,
    /// Waiting on a legacy URL interaction failed.
    #[error(transparent)]
    Interaction(#[from] InteractionError),
    /// A published name is not one the runtime can hand to the model.
    #[error(transparent)]
    Name(#[from] IdError),
}

impl From<RemoteToolCallError> for ToolRunError {
    fn from(error: RemoteToolCallError) -> Self {
        Self::Remote(Box::new(error))
    }
}

impl From<RecoverError> for ToolRunError {
    fn from(error: RecoverError) -> Self {
        Self::Recover(Box::new(error))
    }
}

/// Everything one tool call reaches that is neither the server nor the
/// catalog entry it was planned against.
#[derive(Clone, Copy)]
pub struct ToolRun<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// What a change subscription opened by a reconnect reports to.
    pub reader: &'reader dyn ReaderStatus,
    /// The arguments, as the model wrote them.
    pub arguments_json: &'call str,
    /// How much of the answer the model is shown.
    pub limit: OutputLimit,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// Where the runtime's own counters and completion registry are reached.
    pub host: Option<&'call dyn LegacyElicitationHost>,
    /// What the runtime is doing while the call runs.
    pub runtime: RuntimeStatus,
    /// Whether the change subscription has seen the tool catalog the call was
    /// planned against go out of date.
    pub catalog_invalidated: bool,
    /// Who the call is being made for, and what it may reach.
    pub options: CallOptions<'call>,
}

impl std::fmt::Debug for ToolRun<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolRun")
            .field("limit", &self.limit)
            .field("runtime", &self.runtime)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// A round that asked a question and is still owed a word about how the call
/// ended.
struct OwedRound {
    wire: Wire,
    server_name: String,
    original_name: String,
    runtime_generation: u64,
    connection_generation: u64,
    client_generation: u64,
    catalog_generation: u64,
    request_generation: u64,
    auth_generation: u64,
    deadline_ms: i64,
}

impl OwedRound {
    fn origin<'round>(&'round self, retiring: Option<&'round AtomicBool>) -> InputOrigin<'round> {
        InputOrigin {
            wire: self.wire,
            server_name: self.server_name.as_str(),
            operation: Operation::ToolsCall(self.original_name.as_str()),
            runtime_generation: self.runtime_generation,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            catalog_generation: self.catalog_generation,
            request_generation: self.request_generation,
            auth_generation: self.auth_generation,
            deadline_ms: self.deadline_ms,
            lifecycle_cancel_flag: retiring,
        }
    }
}

/// Runs the tool the model named, or reports that nothing publishes it.
///
/// # Errors
///
/// Returns [`ToolRunError`] when the catalog cannot be brought up to date, the
/// arguments fail the wire-boundary check, the authority the call was admitted
/// under no longer reaches it, or the call itself fails.
pub async fn call_tool_by_name<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    ask: &mut dyn LegacyUrlToolAsk,
) -> Result<Option<CallResult>, ToolRunError> {
    call_advertised_tool_by_name(watched, name, None, claimed, run, ask).await
}

/// Runs the tool the model named only if it is still the definition the model
/// was shown.
///
/// When `advertised` is present the live catalog is refreshed first and the
/// call runs only against a tool whose binding equals it. A tool that changed
/// or disappeared answers a failed [`CallResult`] and nothing reaches the server.
///
/// # Errors
///
/// Returns [`ToolRunError`] under the same conditions as [`call_tool_by_name`].
pub async fn call_advertised_tool_by_name<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    advertised: Option<McpToolBinding>,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    ask: &mut dyn LegacyUrlToolAsk,
) -> Result<Option<CallResult>, ToolRunError> {
    if run.runtime.discovering {
        return Ok(None);
    }
    let mut guard = OperationAccessGuard::new(run.options.access, run.connect.access.runtime_generation).await?;
    guard.authorize(Target::Tool(name))?;
    let mut by_identity = HashMap::new();
    if advertised.is_some() {
        refresh_before_advertised_call(watched, name, claimed, &mut by_identity, run.connect, run.reader).await?;
    } else {
        let connect = with_catalog_deadline(watched, run.connect);
        refresh_tool_catalog_for_name(watched, name, claimed, &mut by_identity, connect, run.reader).await?;
    }
    guard.refresh_and_authorize(Target::Tool(name)).await?;

    let mut snapshot = {
        let Some(found) = lookup_tool(
            watched.iter().map(|watched| &watched.server),
            name,
            Reach::Callable,
            false,
        ) else {
            return Ok(advertised.map(|_| stale_definition_result(&run, name)));
        };
        guard.authorize_owned_server(found.server)?;
        if let Some(known) = advertised
            && !binding_for_snapshot(run.connect.access.runtime_generation, found.server, found.tool)
                .same_definition(known)
        {
            return Ok(Some(stale_definition_result(&run, name)));
        }
        ToolCallSnapshot::of(found.server, found.tool)?
    };
    // Wire-boundary check only; the server owns tool semantic assertions (pin 4f9b152f).
    tools::validate_arguments(run.arguments_json, &tools::Limits::default())
        .map_err(|_| ToolRunError::InvalidToolArguments)?;
    let index = watched
        .iter()
        .position(|watched| watched.server.config.name == snapshot.server_name)
        .ok_or(ToolRunError::ToolCatalogChanged)?;
    let result =
        call_tool_from_snapshot(&mut watched[index], &mut snapshot, claimed, &mut by_identity, run, ask).await?;
    Ok(Some(result))
}

fn stale_definition_result(run: &ToolRun<'_, '_>, name: &str) -> CallResult {
    stale_definition_failure(run.limit, name)
}

/// The failed result a model gets when the tool it called is no longer the
/// definition it was shown.
///
/// # Panics
///
/// Panics when `name` is not a valid tool name, which a name the model called
/// and a catalog published cannot be.
#[must_use]
pub fn stale_definition_failure(limit: OutputLimit, name: &str) -> CallResult {
    let tool = ToolName::new(name).expect("a name the model called is a tool name");
    CallResult {
        model_output: prepared(limit, &tool, &stale_definition_output(name)),
        status: CallStatus::ToolFailure,
        ..CallResult::default()
    }
}

/// Re-reads the catalog of the server that published `name` from the server
/// itself, so an advertised definition is compared with what the server serves
/// now rather than with a copy that no change notification reached.
///
/// # Errors
///
/// Returns [`ToolRunError`] when the refresh is refused.
pub async fn refresh_before_advertised_call<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<(), ToolRunError> {
    for entry in watched.iter_mut().filter(|entry| {
        entry.server.connection.tools_list_changed
            && entry
                .server
                .connection
                .tool_catalog
                .tools
                .iter()
                .any(|tool| tool.prefixed_name == name)
    }) {
        let catalog = &mut entry.server.connection.tool_catalog;
        catalog.metadata = catalog.metadata.as_ref().map(request_refresh);
    }
    let connect = with_catalog_deadline(watched, connect);
    refresh_tool_catalog_for_name(watched, name, claimed, by_identity, connect, reader).await?;
    Ok(())
}

/// Runs the call the snapshot was planned for, answering whatever the server
/// asks back until it stops asking.
///
/// # Errors
///
/// Returns [`ToolRunError`] when a round of the call fails outright. A server
/// that asks a question nobody answers is not an error: the call comes back
/// still asking.
pub async fn call_tool_from_snapshot<'reader>(
    watched: &mut WatchedServer<'reader>,
    snapshot: &mut ToolCallSnapshot,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    run: ToolRun<'_, 'reader>,
    ask: &mut dyn LegacyUrlToolAsk,
) -> Result<CallResult, ToolRunError> {
    let tool_name = ToolName::new(snapshot.prefixed_name.as_str())?;
    let mut owed: Vec<OwedRound> = Vec::new();
    let mut carried: Option<(String, Option<String>)> = None;
    let mut round: u8 = 0;
    let outcome = loop {
        let continuation = carried.as_ref().map(|(responses, state)| Continuation {
            input_responses_json: responses.as_str(),
            request_state_json: state.as_deref(),
        });
        let round_run = ToolRun {
            options: CallOptions {
                continuation,
                ..run.options
            },
            ..run
        };
        let result = match one_round(watched, snapshot, claimed, by_identity, round_run).await {
            Ok(result) => result,
            Err(error) => break Err(error),
        };
        let Some(responder) = run.options.input_responder else {
            break Ok(result);
        };
        if result.status != CallStatus::InputRequired {
            break Ok(result);
        }
        let Some(required) = result.input_required.clone() else {
            break Err(ToolRunError::InvalidInputRequired);
        };
        if round >= MAX_INPUT_ROUNDS {
            break Ok(CallResult {
                model_output: prepared(
                    run.limit,
                    &tool_name,
                    "MCP protocol failure: input-required continuation limit exceeded",
                ),
                status: CallStatus::ProtocolFailure,
                ..CallResult::default()
            });
        }
        let wire = if required.legacy_retry_without_responses {
            match legacy_wire_for_server(&watched.server) {
                Some(wire) => wire,
                None => break Err(ToolRunError::InvalidInputRequired),
            }
        } else {
            Wire::ModernMcp
        };
        let limits = mrtr::Limits::default();
        let Ok(requests) = mrtr::parse_request_json_for_wire(&required.input_requests_json, wire, &limits) else {
            break Err(ToolRunError::InvalidInputRequired);
        };
        if let Some(host) = run.host {
            host.observe_source(
                &watched.server,
                watched.server.connection.transport.stdio().map_or(
                    watched.server.connection_generation,
                    trogonai_harness_mcp::stdio_dispatcher::Dispatcher::connection_generation,
                ),
            );
        }
        let owed_round = OwedRound {
            wire,
            server_name: snapshot.server_name.clone(),
            original_name: snapshot.original_name.clone(),
            runtime_generation: run.runtime.legacy_url_generation,
            connection_generation: snapshot.connection_generation,
            client_generation: snapshot.stdio_generation.unwrap_or(snapshot.connection_generation),
            catalog_generation: snapshot.catalog_generation,
            request_generation: u64::from(round) + 1,
            auth_generation: watched.server.auth_generation,
            deadline_ms: elicitation_deadline_ms(run.connect.seams.clock),
        };
        if required.legacy_retry_without_responses {
            let interaction = Interaction {
                origin: owed_round.origin(run.retiring),
                requests: &requests,
                requests_json: &required.input_requests_json,
                responder,
                runtime: run.runtime,
                server: Some(&watched.server),
                guard: CatalogGuard::Tool(snapshot),
            };
            let mut decision = match ask.ask(&interaction).await {
                Ok(decision) => decision,
                Err(InteractionError::Responder(_)) => break Ok(result),
                Err(error) => break Err(error.into()),
            };
            if decision == LegacyUrlRetryDecision::AwaitCompletion {
                decision =
                    match await_legacy_completion(watched, snapshot, &owed_round.origin(run.retiring), &requests, run)
                        .await
                    {
                        Ok(decision) => decision,
                        Err(error) => {
                            responder.continuation_terminal(
                                &owed_round.origin(run.retiring),
                                ContinuationTerminal::Abandoned,
                            );
                            break Err(error);
                        }
                    };
            }
            if decision != LegacyUrlRetryDecision::Retry {
                let message = if decision == LegacyUrlRetryDecision::Declined {
                    "MCP URL elicitation was declined"
                } else {
                    "MCP URL elicitation was cancelled"
                };
                responder.continuation_terminal(&owed_round.origin(run.retiring), ContinuationTerminal::Abandoned);
                break Ok(CallResult {
                    model_output: prepared(run.limit, &tool_name, message),
                    status: CallStatus::ToolFailure,
                    ..CallResult::default()
                });
            }
            carried = None;
        } else {
            let responses = match responder.respond(&owed_round.origin(run.retiring), &required).await {
                Ok(responses) => responses,
                Err(RuntimeError::Failed { .. }) => break Ok(result),
            };
            if mrtr::validate_responses(&requests, &responses, &limits).is_err() {
                break Err(ToolRunError::InvalidInputResponses);
            }
            carried = Some((responses, required.request_state_json.clone()));
        }
        owed.push(owed_round);
        round += 1;
    };
    let terminal = match &outcome {
        Ok(result) => terminal_outcome_for_call_status(result.status),
        Err(_) => ContinuationTerminal::Abandoned,
    };
    if let Some(responder) = run.options.input_responder {
        for asked in owed.iter().rev() {
            responder.continuation_terminal(&asked.origin(run.retiring), terminal);
        }
    }
    outcome
}

struct CompletionRegistration<'wait> {
    waiters: RefCell<trogonai_harness_mcp::legacy_url_registry::Waiters<'wait>>,
    token: trogonai_harness_mcp::legacy_url_registry::WaiterToken,
}

impl Drop for CompletionRegistration<'_> {
    fn drop(&mut self) {
        self.waiters.get_mut().unregister(self.token);
    }
}

fn invalidate_observed_snapshot(
    metadata: &trogonai_harness_mcp::feature_cache::SnapshotMetadata,
) -> trogonai_harness_mcp::feature_cache::SnapshotMetadata {
    SnapshotMetadata {
        freshness: match metadata.freshness {
            Freshness::Fresh => Freshness::Stale,
            other => other,
        },
        ..*metadata
    }
}

struct FeatureNotifications<'hold, 'reader> {
    tools_list_changed: bool,
    resources_list_changed: bool,
    prompts_list_changed: bool,
    protocol: trogonai_harness_mcp::feature_cache::Protocol,
    connection_generation: u64,
    subscription: RefCell<&'hold mut Option<trogonai_harness_mcp::tool_subscription::SubscriptionState<'reader>>>,
    invalidated: Cell<bool>,
    resources_invalidated: Cell<bool>,
    prompts_invalidated: Cell<bool>,
}

impl<'hold, 'reader> FeatureNotifications<'hold, 'reader> {
    fn new(
        server: &McpServer,
        subscription: &'hold mut Option<trogonai_harness_mcp::tool_subscription::SubscriptionState<'reader>>,
    ) -> Self {
        Self {
            tools_list_changed: server.connection.tools_list_changed,
            resources_list_changed: server.connection.capabilities.resources_list_changed,
            prompts_list_changed: server.connection.capabilities.prompts_list_changed,
            protocol: match server.stdio_protocol {
                trogonai_harness_mcp::protocol_negotiation::Protocol::Modern => {
                    trogonai_harness_mcp::feature_cache::Protocol::Modern
                }
                _ => trogonai_harness_mcp::feature_cache::Protocol::Legacy,
            },
            connection_generation: server.connection_generation,
            subscription: RefCell::new(subscription),
            invalidated: Cell::new(false),
            resources_invalidated: Cell::new(false),
            prompts_invalidated: Cell::new(false),
        }
    }

    fn invalidate_unwatched(&self, server: &mut McpServer) {
        if self.subscription.borrow().is_some() {
            return;
        }
        if self.invalidated.get() {
            server.connection.tool_catalog.metadata = server
                .connection
                .tool_catalog
                .metadata
                .as_ref()
                .map(invalidate_observed_snapshot);
        }
        if self.resources_invalidated.get() {
            server.connection.features.resources.metadata = server
                .connection
                .features
                .resources
                .metadata
                .as_ref()
                .map(invalidate_observed_snapshot);
            server.connection.features.resource_templates.metadata = server
                .connection
                .features
                .resource_templates
                .metadata
                .as_ref()
                .map(invalidate_observed_snapshot);
            server.connection.resource_read_cache.invalidate_all();
        }
        if self.prompts_invalidated.get() {
            server.connection.features.prompts.metadata = server
                .connection
                .features
                .prompts
                .metadata
                .as_ref()
                .map(invalidate_observed_snapshot);
        }
    }
}

impl trogonai_harness_mcp::contract::NotificationSink for FeatureNotifications<'_, '_> {
    fn notify(&self, notification: &serde_json::Value) {
        let mut subscription = self.subscription.borrow_mut();
        if subscription
            .as_ref()
            .is_some_and(|state| state.connection_generation() != self.connection_generation)
        {
            return;
        }
        let resources: Vec<_> = subscription.as_ref().map_or_else(Vec::new, |state| {
            state.resource_subscriptions().iter().map(String::as_str).collect()
        });
        let filters = trogonai_harness_mcp::tool_subscription::Filters {
            tools_list_changed: self.tools_list_changed,
            resources_list_changed: self.resources_list_changed,
            prompts_list_changed: self.prompts_list_changed,
            elicitation_complete: false,
            resource_subscriptions: &resources,
        };
        let Some(parsed) = trogonai_harness_mcp::tool_subscription::parse_notification(notification, &filters) else {
            return;
        };
        if self.protocol == Protocol::Modern {
            let Some(state) = subscription.as_mut() else {
                return;
            };
            match classify_notification(
                &SubscriptionExpectation {
                    protocol: self.protocol,
                    capability_advertised: true,
                    connection_generation: state.connection_generation(),
                    event_connection_generation: self.connection_generation,
                    subscription: Some(state.identity()),
                    acknowledged: state.is_acknowledged(),
                },
                &parsed,
            ) {
                NotificationDecision::Acknowledge => {
                    state.acknowledge();
                    return;
                }
                NotificationDecision::CloseSubscription => {
                    state.request_stop();
                    return;
                }
                NotificationDecision::CloseUnsupported => {
                    state.mark_unsupported();
                    state.request_stop();
                    return;
                }
                NotificationDecision::Invalidate => {}
                _ => return,
            }
        }
        match parsed.kind {
            NotificationKind::ToolsListChanged => self.invalidated.set(true),
            NotificationKind::ResourcesListChanged => self.resources_invalidated.set(true),
            NotificationKind::PromptsListChanged => self.prompts_invalidated.set(true),
            _ => {}
        }
        let Some(state) = subscription.as_mut() else {
            return;
        };
        let feature = match parsed.kind {
            NotificationKind::ToolsListChanged => trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Tools,
            NotificationKind::ResourcesListChanged => {
                trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Resources
            }
            NotificationKind::PromptsListChanged => {
                trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Prompts
            }
            NotificationKind::ResourceUpdated => {
                trogonai_harness_mcp::tool_subscription::FeatureInvalidation::ResourceRead
            }
            _ => return,
        };
        let coalesced = state.has_invalidation_for(feature);
        match parsed.kind {
            NotificationKind::ToolsListChanged => {
                state.raise_invalidation(trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Tools);
            }
            NotificationKind::ResourcesListChanged => {
                state.raise_invalidation(trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Resources);
            }
            NotificationKind::PromptsListChanged => {
                state.raise_invalidation(trogonai_harness_mcp::tool_subscription::FeatureInvalidation::Prompts);
            }
            NotificationKind::ResourceUpdated => {
                state.raise_resource_update();
            }
            _ => return,
        }
        state.record_notification(coalesced);
    }
}

struct CompletionNotifications<'hold, 'wait, 'reader> {
    host: &'hold dyn LegacyElicitationHost,
    registration: &'hold CompletionRegistration<'wait>,
    source: trogonai_harness_mcp::tool_subscription::NotificationSource<'wait>,
    features: FeatureNotifications<'hold, 'reader>,
}

impl trogonai_harness_mcp::contract::NotificationSink for CompletionNotifications<'_, '_, '_> {
    fn notify(&self, notification: &serde_json::Value) {
        if trogonai_harness_mcp::elicitation::classify_legacy_url_completion_notification(
            notification,
            &trogonai_harness_mcp::elicitation::Limits::default(),
        )
        .is_some()
        {
            self.host.route_completion_to_waiters(
                &self.source,
                notification,
                &mut self.registration.waiters.borrow_mut(),
            );
            return;
        }
        trogonai_harness_mcp::contract::NotificationSink::notify(&self.features, notification);
    }
}

async fn await_legacy_completion<'reader>(
    watched: &mut WatchedServer<'reader>,
    snapshot: &ToolCallSnapshot,
    origin: &InputOrigin<'_>,
    requests: &[mrtr::InputRequest],
    run: ToolRun<'_, 'reader>,
) -> Result<LegacyUrlRetryDecision, ToolRunError> {
    let Some(host) = run.host else {
        return Ok(LegacyUrlRetryDecision::Cancelled);
    };
    let ids: Vec<_> = requests
        .iter()
        .map(|request| match &request.payload {
            mrtr::RequestPayload::ElicitationCreate(request) => request.elicitation_id.as_deref(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(ToolRunError::InvalidInputRequired)?;
    let binding = trogonai_harness_mcp::elicitation::Binding {
        server_name: origin.server_name,
        scope: trogonai_harness_mcp::elicitation::Scope::Operation(origin.operation),
        runtime_generation: origin.runtime_generation,
        connection_generation: origin.connection_generation,
        client_generation: origin.client_generation,
        catalog_generation: origin.catalog_generation,
        request_generation: origin.request_generation,
        auth_generation: origin.auth_generation,
        user_identity: None,
        deadline_ms: origin.deadline_ms,
    };
    let mut waiters = trogonai_harness_mcp::legacy_url_registry::Waiters::new();
    let token = host
        .register_completion_waiter(
            &mut waiters,
            trogonai_harness_mcp::legacy_url_completion::Waiter::new(binding, ids),
            &watched.server,
        )
        .map_err(InteractionError::Register)?;
    let signal = Arc::clone(
        waiters
            .get(token)
            .ok_or(InteractionError::Register(
                trogonai_harness_mcp::legacy_url_registry::RegisterError::Cancelled,
            ))?
            .signal(),
    );
    let registration = CompletionRegistration {
        waiters: RefCell::new(waiters),
        token,
    };
    let source = trogonai_harness_mcp::tool_subscription::NotificationSource {
        server_name: origin.server_name,
        connection_generation: origin.connection_generation,
        client_generation: origin.client_generation,
        auth_generation: origin.auth_generation,
    };
    let control = OperationControl {
        sources: CancellationSources {
            caller: run.options.cancel_flag,
            runtime: run.retiring,
        },
        deadline_ms: origin.deadline_ms,
    };
    let invalidated = {
        let notifications = CompletionNotifications {
            host,
            registration: &registration,
            source,
            features: FeatureNotifications::new(&watched.server, &mut watched.subscription),
        };
        let wait = async {
            loop {
                if control.check(elapsed_millis(run.connect.seams.clock)).is_err()
                    || notifications.features.invalidated.get()
                {
                    return false;
                }
                if signal.status() == trogonai_harness_mcp::call_result::LegacyUrlCompletionStatus::Completed {
                    return true;
                }
                run.connect.seams.timer.sleep(Duration::from_millis(10)).await;
            }
        };
        let pump = async {
            match &mut watched.server.connection.transport {
                ServerTransport::Stdio(dispatcher) => {
                    while signal.status() != trogonai_harness_mcp::call_result::LegacyUrlCompletionStatus::Completed {
                        dispatcher
                            .pump(
                                DispatcherSeams {
                                    clock: run.connect.seams.clock,
                                    timer: run.connect.seams.timer,
                                },
                                trogonai_harness_mcp::stdio_dispatcher::Routes {
                                    notifications: Some(&notifications),
                                    ..trogonai_harness_mcp::stdio_dispatcher::Routes::default()
                                },
                            )
                            .await?;
                    }
                    Ok::<(), ToolRunError>(())
                }
                ServerTransport::LegacyHttp(client) => client
                    .listen_notifications(
                        run.connect.seams,
                        trogonai_harness_mcp::tool_subscription::NOTIFICATION_FRAME_LIMIT,
                        &notifications,
                        trogonai_harness_mcp::legacy_streamable_http::Control {
                            deadline_ms: origin.deadline_ms,
                            deadline_gate: None,
                            cancellation: CancellationSources {
                                caller: Some(signal.wake_flag()),
                                runtime: run.retiring,
                            },
                        },
                    )
                    .await
                    .map_err(|error| ToolRunError::Remote(Box::new(RemoteToolCallError::LegacyTransport(error)))),
                ServerTransport::LegacySse(connection) => connection
                    .pump_notifications(
                        run.connect.seams,
                        &notifications,
                        trogonai_harness_mcp::legacy_http_sse::Control {
                            deadline_ms: origin.deadline_ms,
                            cancel_flag: Some(signal.wake_flag()),
                            lifecycle_cancel_flag: run.retiring,
                        },
                    )
                    .await
                    .map_err(|error| ToolRunError::Remote(Box::new(RemoteToolCallError::Sse(error)))),
                ServerTransport::Detached => Err(ToolRunError::ConnectionClosed),
            }
        };
        let finished = futures_util::future::select(Box::pin(wait), Box::pin(pump)).await;
        let completed = match finished {
            futures_util::future::Either::Left((completed, pending)) => {
                drop(pending);
                completed
            }
            futures_util::future::Either::Right((result, pending)) => {
                drop(pending);
                let completed =
                    signal.status() == trogonai_harness_mcp::call_result::LegacyUrlCompletionStatus::Completed;
                if !completed {
                    result?;
                }
                completed
            }
        };
        !completed || notifications.features.invalidated.get()
    };
    if invalidated
        || control.check(elapsed_millis(run.connect.seams.clock)).is_err()
        || host.retirement_flag().load(Ordering::Acquire)
        || !trogonai_harness_mcp::legacy_url_interaction::binding_current(
            &trogonai_harness_mcp::legacy_url_interaction::BindingCheck {
                server: Some(&watched.server),
                runtime_generation: host.url_runtime_generation(),
                guard: CatalogGuard::Tool(snapshot),
                subscription_invalidated: run.catalog_invalidated
                    || watched
                        .subscription
                        .as_ref()
                        .is_some_and(|state| state.has_invalidation()),
            },
            &binding,
        )
    {
        return Ok(LegacyUrlRetryDecision::Cancelled);
    }
    Ok(LegacyUrlRetryDecision::Retry)
}

/// The text the model is shown when the call itself has something to say.
fn prepared(limit: OutputLimit, tool_name: &ToolName, message: &str) -> String {
    limit.apply_for(tool_name, message.to_owned()).text
}

/// Puts a catalog-wide deadline on the connections a name lookup may open.
fn with_catalog_deadline<'call>(watched: &[WatchedServer<'_>], connect: ServerConnect<'call>) -> ServerConnect<'call> {
    let started_ms = elapsed_millis(connect.seams.clock);
    let deadline_ms = catalog_operation_deadline_ms(watched.iter().map(|watched| &watched.server), started_ms);
    ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(deadline_ms),
            ..connect.control
        },
        ..connect
    }
}

/// One request of the call: the catalog is checked still to name the
/// connection the snapshot was planned against, and the request goes out.
async fn one_round<'reader>(
    watched: &mut WatchedServer<'reader>,
    snapshot: &mut ToolCallSnapshot,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
    run: ToolRun<'_, 'reader>,
) -> Result<CallResult, ToolRunError> {
    if run.retiring.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(ToolRunError::Cancelled);
    }
    let started_ms = elapsed_millis(run.connect.seams.clock);
    let catalog_deadline_ms = catalog_operation_deadline_ms(std::iter::once(&watched.server), started_ms);
    let connect = ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(catalog_deadline_ms),
            ..run.connect.control
        },
        ..run.connect
    };
    refresh_tool_catalog_for_name(
        std::slice::from_mut(watched),
        &snapshot.prefixed_name,
        claimed,
        by_identity,
        connect,
        run.reader,
    )
    .await?;
    trogonai_harness_mcp::server_runtime::access_guard::authorize_owned_server(
        run.options.access,
        run.connect.access.runtime_generation,
        &watched.server,
    )?;
    if !server_serves_snapshot(&watched.server, snapshot, run.catalog_invalidated) {
        return Err(ToolRunError::ToolCatalogChanged);
    }
    let deadline_ms = started_ms.saturating_add(i64::from(watched.server.config.operation_timeout_ms));
    let control = OperationControl {
        sources: CancellationSources {
            caller: run.options.cancel_flag,
            runtime: run.retiring,
        },
        deadline_ms,
    };
    control.check(elapsed_millis(run.connect.seams.clock))?;
    reauthorize_operation(
        run.options.access,
        run.connect.access.runtime_generation,
        Target::Tool(snapshot.prefixed_name.as_str()),
    )
    .await?;
    if watched.server.config.transport == McpTransport::Stdio {
        let planned = watched
            .server
            .connection
            .transport
            .stdio()
            .map(trogonai_harness_mcp::stdio_dispatcher::Dispatcher::connection_generation)
            .ok_or(ToolRunError::ToolCatalogChanged)?;
        if snapshot.stdio_generation != Some(planned) {
            return Err(ToolRunError::ToolCatalogChanged);
        }
    }
    call_tool(watched, snapshot, claimed, run, deadline_ms).await
}

/// Puts the request on whichever connection the server is reached over.
async fn call_tool<'reader>(
    watched: &mut WatchedServer<'reader>,
    snapshot: &mut ToolCallSnapshot,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    deadline_ms: i64,
) -> Result<CallResult, ToolRunError> {
    let server_id = McpServerId::new(snapshot.server_name.as_str())?;
    let tool_name = ToolName::new(snapshot.prefixed_name.as_str())?;
    let remote = RemoteToolCall {
        connect: run.connect,
        reader: run.reader,
        server_id: &server_id,
        tool_name: &tool_name,
        arguments_json: run.arguments_json,
        limit: run.limit,
        deadline_ms,
        retiring: run.retiring,
        host: run.host,
        catalog_invalidated: run.catalog_invalidated,
        options: run.options,
    };
    match watched.server.config.transport {
        McpTransport::Sse => {
            return Ok(call_tool_sse(watched, claimed, snapshot, remote).await?);
        }
        McpTransport::Http => {
            return Ok(call_tool_http(watched, claimed, snapshot, remote).await?);
        }
        McpTransport::Stdio => {}
    }
    call_tool_stdio(watched, snapshot, claimed, run, deadline_ms, &tool_name).await
}

/// Puts the request on the child process, opening it again once if the request
/// never left.
async fn call_tool_stdio<'reader>(
    watched: &mut WatchedServer<'reader>,
    snapshot: &mut ToolCallSnapshot,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    deadline_ms: i64,
    tool_name: &ToolName,
) -> Result<CallResult, ToolRunError> {
    let frame_cap =
        response_frame_cap(run.limit.max_bytes).max(trogonai_harness_mcp::tool_image::MAX_RESULT_FRAME_BYTES);
    let mut retried_unsent_call = false;
    loop {
        if !matches!(watched.server.connection.transport, ServerTransport::Stdio(_)) {
            return Err(ToolRunError::ConnectionClosed);
        }
        let mut outcome = {
            let notifications = FeatureNotifications::new(&watched.server, &mut watched.subscription);
            let call = StdioToolCall {
                snapshot,
                arguments_json: run.arguments_json,
                max_frame_bytes: frame_cap,
                app_version: run.connect.app_version,
                seams: DispatcherSeams {
                    clock: run.connect.seams.clock,
                    timer: run.connect.seams.timer,
                },
                deadline_ms,
                runtime_generation: run.connect.access.runtime_generation,
                retiring: run.retiring,
                catalog_invalidated: run.catalog_invalidated,
                host: run.host,
                options: run.options,
            };
            let mut transport = std::mem::take(&mut watched.server.connection.transport);
            let ServerTransport::Stdio(dispatcher) = &mut transport else {
                unreachable!("the transport was a child process a statement ago")
            };
            let mut outcome =
                call_stdio_tool_once_with_notifications(&watched.server, dispatcher, call, Some(&notifications)).await;
            notifications.invalidate_unwatched(&mut watched.server);
            if outcome.response.is_none() {
                outcome.finish_legacy(&watched.server, call, ContinuationTerminal::Abandoned);
            }
            watched.server.connection.transport = transport;
            outcome
        };
        let Some(response) = outcome.response.take() else {
            let failure = outcome.failure.take().unwrap_or(RequestError::ConnectionClosed);
            if matches!(failure, RequestError::Cancelled)
                || run.retiring.is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(ToolRunError::Cancelled);
            }
            if !outcome.connection_running && !outcome.request_started && !retried_unsent_call {
                reopen(watched, claimed, run, outcome.generation).await?;
                let planned = watched
                    .server
                    .connection
                    .transport
                    .stdio()
                    .map(trogonai_harness_mcp::stdio_dispatcher::Dispatcher::connection_generation)
                    .ok_or(ToolRunError::ToolCatalogChanged)?;
                let current = if run.options.continuation.is_none() {
                    refresh_snapshot_after_unsent_recovery(&watched.server, snapshot, planned)
                } else {
                    snapshot_still_current(
                        &watched.server,
                        snapshot,
                        run.catalog_invalidated,
                        SnapshotConnection::Stdio {
                            current: Some(planned),
                            planned,
                        },
                    )
                };
                if !current {
                    return Err(ToolRunError::ToolCatalogChanged);
                }
                retried_unsent_call = true;
                continue;
            }
            if matches!(failure, RequestError::ResponseFrameTooLarge) {
                let result = frame_too_large_call_result(
                    &McpServerId::new(snapshot.server_name.as_str())?,
                    tool_name,
                    frame_cap,
                    run.connect.publication.tracer,
                );
                best_effort_reopen(watched, claimed, run, outcome.generation).await?;
                return Ok(result);
            }
            if !matches!(failure, RequestError::TimedOut) && !outcome.connection_running {
                best_effort_reopen(watched, claimed, run, outcome.generation).await?;
            }
            return Err(failure.into());
        };
        let result = crate::mcp_result::extract(&crate::mcp_result::ExtractOptions {
            server_name: &McpServerId::new(snapshot.server_name.as_str())?,
            tool_name,
            response: &response,
            limit: run.limit,
            protocol: feature_protocol(outcome.protocol),
            output_schema_json: snapshot.output_schema_json.as_deref(),
            legacy_wire: legacy_wire_for_server(&watched.server),
        });
        let call = StdioToolCall {
            snapshot,
            arguments_json: run.arguments_json,
            max_frame_bytes: frame_cap,
            app_version: run.connect.app_version,
            seams: DispatcherSeams {
                clock: run.connect.seams.clock,
                timer: run.connect.seams.timer,
            },
            deadline_ms,
            runtime_generation: run.connect.access.runtime_generation,
            retiring: run.retiring,
            catalog_invalidated: run.catalog_invalidated,
            host: run.host,
            options: run.options,
        };
        outcome.finish_legacy(&watched.server, call, terminal_outcome_for_call_status(result.status));
        return Ok(result);
    }
}

/// Opens the connection again after a request that never left it.
async fn reopen<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    failed_generation: u64,
) -> Result<(), ToolRunError> {
    let recovery = recover_server(&mut watched.server, claimed, run.connect, failed_generation, run.reader).await?;
    if let ServerRecovery::Restarted(subscription) = recovery {
        watched.subscription = subscription;
    }
    Ok(())
}

/// Opens the connection again to leave the server usable, keeping a refusal
/// only when it says the caller's authority is gone.
async fn best_effort_reopen<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    run: ToolRun<'_, 'reader>,
    failed_generation: u64,
) -> Result<(), ToolRunError> {
    match reopen(watched, claimed, run, failed_generation).await {
        Ok(()) => Ok(()),
        Err(ToolRunError::Recover(error)) => {
            trace_log!(
                run.connect.publication.tracer,
                TRACE_SCOPE,
                "tool call recovery failed: {error}"
            );
            if matches!(error.as_ref(), RecoverError::Access(_)) {
                return Err(ToolRunError::Recover(error));
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
