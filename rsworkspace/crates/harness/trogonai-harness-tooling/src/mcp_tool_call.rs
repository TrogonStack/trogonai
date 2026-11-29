//! One tool call, put on a remote server and read back as model text.
//!
//! The answer comes back as the bounded text the model reads, which is why
//! this lives here rather than beside the transports: rendering a result is
//! `mcp_result`'s subject, and a frame that came back too big is rendered the
//! same way.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::{Clock, Tracer, trace_log};
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::auth_effects::{AuthEffectAccess, AuthRetryPolicy};
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::contract::{NotificationSink, TransportPrecommit};
use trogonai_harness_mcp::elicitation::{Capabilities, Operation, Wire};
use trogonai_harness_mcp::features::tools as tools_feature;
use trogonai_harness_mcp::legacy_http_sse::{Control as SseControl, HttpSseError, RequestOptions as SseRequestOptions};
use trogonai_harness_mcp::legacy_sse::SseError;
use trogonai_harness_mcp::legacy_streamable_http::{
    Client as LegacyClient, Control as LegacyControl, LegacyError, PrecommitHandle,
    RequestOptions as LegacyRequestOptions, RequestSinks as LegacyRequestSinks, ResponseWatcher, ServerRequestRouter,
    Version as LegacyVersion, send_cancellation,
};
use trogonai_harness_mcp::legacy_url_registry::RegisterError;
use trogonai_harness_mcp::operation_control::{CancellationSources, OperationControl};
use trogonai_harness_mcp::protocol_negotiation::Protocol as StdioProtocol;
use trogonai_harness_mcp::runtime::{Access, CallOptions, ContinuationTerminal};
use trogonai_harness_mcp::server_runtime::access_guard::{AccessError, reauthorize_operation};
use trogonai_harness_mcp::server_runtime::auth_challenge_capture::{AuthorityChangedError, capture_auth_header};
use trogonai_harness_mcp::server_runtime::authenticated_post::{
    AuthenticatedPostError, PostAuthorization, authenticated_post,
};
use trogonai_harness_mcp::server_runtime::call_precommit::{CallCommitment, ToolPrecommit};
use trogonai_harness_mcp::server_runtime::catalog::ToolCallSnapshot;
use trogonai_harness_mcp::server_runtime::catalog_identity::{
    SnapshotConnection, refresh_snapshot_generations_if_identity_matches, snapshot_still_current,
};
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::connect::ServerConnect;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialError;
use trogonai_harness_mcp::server_runtime::feature_request::terminal_outcome_for_call_status;
use trogonai_harness_mcp::server_runtime::handshake::{legacy_wire_for_http_version, response_frame_cap};
use trogonai_harness_mcp::server_runtime::legacy_credentials::legacy_connection_needs_credential_update;
use trogonai_harness_mcp::server_runtime::legacy_elicitation::{
    LegacyCompletions, LegacyElicitation, LegacyElicitationContext, LegacyElicitationHost,
};
use trogonai_harness_mcp::server_runtime::legacy_reconnect::{
    Reconnect, ReconnectError, reconnect_legacy, recover_legacy_http_session,
};
use trogonai_harness_mcp::server_runtime::legacy_server_requests::{LegacyResponses, LegacyServerRequests};
use trogonai_harness_mcp::server_runtime::request_ids::reserve_http_request_id;
use trogonai_harness_mcp::server_runtime::requests::{
    ToolCallRequest, build_tool_call_request, responder_capabilities,
};
use trogonai_harness_mcp::server_runtime::resolved_headers::HeaderResolutionError;
use trogonai_harness_mcp::server_runtime::server::{McpServer, ServerTransport};
use trogonai_harness_mcp::stdio::RequestError;
use trogonai_harness_mcp::streamable_http::{
    EventSinks, PostError, PostOptions, ResponseLimits, SseParseError, StatusAllowances, now_ms,
};
use trogonai_harness_mcp::tool_subscription::ReaderStatus;
use trogonai_harness_types::{McpServerId, ToolName};

use crate::limits::OutputLimit;
use crate::mcp_result::{ExtractOptions, extract, frame_too_large_call_result};

mod constants;
use constants::TRACE_SCOPE;

/// Why a tool call on a remote server did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum RemoteToolCallError {
    /// The authority the call was admitted under no longer reaches the tool.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The server wants a credential the runtime is not holding.
    #[error("McpAuthenticationRequired")]
    AuthenticationRequired,
    /// The connection could not be opened again under a fresh credential.
    #[error(transparent)]
    Reconnect(#[from] ReconnectError),
    /// What the configured headers resolve to could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// The catalog entry the call was planned against is no longer published.
    #[error("McpToolCatalogChanged")]
    ToolCatalogChanged,
    /// The server has no connection left to put the call on.
    #[error("McpConnectionClosed")]
    ConnectionClosed,
    /// The 2025 transport refused the request.
    #[error(transparent)]
    LegacyTransport(#[from] LegacyError),
    /// The 2024 transport refused the request.
    #[error(transparent)]
    Sse(#[from] HttpSseError),
    /// The post could not be made under any credential the runtime could work out.
    #[error(transparent)]
    Post(#[from] AuthenticatedPostError),
    /// No request id could be taken off the connection.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// The run of legacy questions could not be registered.
    #[error(transparent)]
    Completion(#[from] RegisterError),
    /// The identity the challenge was captured against has been given up.
    #[error(transparent)]
    Authority(#[from] AuthorityChangedError),
}

/// Everything one remote tool call reaches that is neither the server nor the
/// catalog entry it was planned against.
#[derive(Clone, Copy)]
pub struct RemoteToolCall<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// What a change subscription opened by a reconnect reports to.
    pub reader: &'reader dyn ReaderStatus,
    /// What names the server in the text the model reads.
    pub server_id: &'call McpServerId,
    /// What names the tool in the text the model reads.
    pub tool_name: &'call ToolName,
    /// The arguments, as the model wrote them.
    pub arguments_json: &'call str,
    /// How much of the answer the model is shown.
    pub limit: OutputLimit,
    /// The moment the call runs out of time.
    pub deadline_ms: i64,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// Where the runtime's own counters and completion registry are reached.
    pub host: Option<&'call dyn LegacyElicitationHost>,
    /// Whether the change subscription has seen the tool catalog the call was
    /// planned against go out of date.
    pub catalog_invalidated: bool,
    /// Who the call is being made for, and what it may reach.
    pub options: CallOptions<'call>,
}

impl std::fmt::Debug for RemoteToolCall<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteToolCall")
            .field("server_id", &self.server_id)
            .field("tool_name", &self.tool_name)
            .field("deadline_ms", &self.deadline_ms)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'call> RemoteToolCall<'call, '_> {
    /// When the call runs out of time, and who may give up on it.
    fn control(&self) -> OperationControl<'call> {
        OperationControl {
            sources: CancellationSources {
                caller: self.options.cancel_flag,
                runtime: self.retiring,
            },
            deadline_ms: self.deadline_ms,
        }
    }

    /// Where a refusal the caller cannot see is written down.
    fn tracer(&self) -> &'call Tracer {
        self.connect.publication.tracer
    }

    /// What is read to tell the time.
    fn clock(&self) -> &'call dyn Clock {
        self.connect.seams.clock
    }

    /// The authority the transport holds while it commits the call.
    fn commitment<'guard>(&self, snapshot: &'guard ToolCallSnapshot) -> CallCommitment<'guard>
    where
        'call: 'guard,
    {
        CallCommitment {
            access: self.options.access,
            runtime_generation: self.connect.access.runtime_generation,
            target: Target::Tool(snapshot.prefixed_name.as_str()),
            retiring: self.retiring,
            control: self.control(),
            clock: self.clock(),
            invalidated: self.catalog_invalidated,
        }
    }

    /// The answer this call will read, at most.
    fn frame_cap(&self) -> usize {
        response_frame_cap(self.limit.max_bytes).max(trogonai_harness_mcp::tool_image::MAX_RESULT_FRAME_BYTES)
    }

    /// The result a frame that came back too big is reported as.
    fn frame_too_large(&self) -> CallResult {
        frame_too_large_call_result(self.server_id, self.tool_name, self.frame_cap(), self.tracer())
    }

    /// Turns a raw answer into the bounded text the model reads.
    fn extracted(
        &self,
        snapshot: &ToolCallSnapshot,
        response: &str,
        protocol: tools_feature::Protocol,
        legacy_wire: Option<Wire>,
    ) -> CallResult {
        extract(&ExtractOptions {
            server_name: self.server_id,
            tool_name: self.tool_name,
            response,
            limit: self.limit,
            protocol,
            output_schema_json: snapshot.output_schema_json.as_deref(),
            legacy_wire,
        })
    }
}

/// What the server may put a question back about.
fn operation(snapshot: &ToolCallSnapshot) -> Operation<'_> {
    Operation::ToolsCall(snapshot.original_name.as_str())
}

/// Which of the two superseded remote transports a call is asking about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteWire {
    /// A connection already open on the 2025 transport.
    Http,
    /// A connection already open on the 2024 transport.
    Sse,
}

/// Whether the server is holding the connection `wire` names.
fn holds(server: &McpServer, wire: RemoteWire) -> bool {
    match wire {
        RemoteWire::Http => matches!(server.connection.transport, ServerTransport::LegacyHttp(_)),
        RemoteWire::Sse => matches!(server.connection.transport, ServerTransport::LegacySse(_)),
    }
}

/// Abandons any run of questions that was started, once asking has failed.
fn abandon(context: Option<&LegacyElicitationContext<'_>>) {
    if let Some(terminal) = context.and_then(LegacyElicitationContext::direct_terminal) {
        terminal.finish(ContinuationTerminal::Abandoned);
    }
}

/// What a request the caller gave up on is cancelled for.
const fn abandonment_reason(refusal: &LegacyError) -> &'static str {
    match refusal {
        LegacyError::McpRequestTimedOut => "McpRequestTimedOut",
        _ => "Cancelled",
    }
}

/// Makes sure the connection presents current credentials and that the catalog
/// entry the call was planned against still names it.
///
/// A connection holding a credential the runtime has since replaced is opened again
/// before anything is sent, and opening it again can publish a different
/// catalog, so the entry is checked afterwards and the call is given up on when
/// it no longer stands.
async fn admit<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    snapshot: &mut ToolCallSnapshot,
    call: RemoteToolCall<'_, 'reader>,
    wire: RemoteWire,
) -> Result<(), RemoteToolCallError> {
    let mut reconnected = false;
    if holds(&watched.server, wire)
        && legacy_connection_needs_credential_update(&watched.server, call.connect.environment, now_ms(call.clock()))?
    {
        reauthorize_operation(
            call.options.access,
            call.connect.access.runtime_generation,
            Target::Tool(snapshot.prefixed_name.as_str()),
        )
        .await?;
        if !matches!(call.options.access, Access::Unrestricted) {
            return Err(RemoteToolCallError::AuthenticationRequired);
        }
        watched.subscription = reconnect_legacy(
            &mut watched.server,
            claimed,
            call.connect,
            Reconnect::WhenCredentialsChanged,
            call.reader,
        )
        .await?;
        reconnected = true;
    }
    let current = if reconnected && call.options.continuation.is_none() {
        refresh_snapshot_generations_if_identity_matches(&watched.server, snapshot, None)
    } else {
        snapshot_still_current(
            &watched.server,
            snapshot,
            call.catalog_invalidated,
            SnapshotConnection::Remote,
        )
    };
    if current {
        Ok(())
    } else {
        Err(RemoteToolCallError::ToolCatalogChanged)
    }
}

fn temporary_unsent_authentication(call: RemoteToolCall<'_, '_>) -> CallResult {
    CallResult {
        model_output: crate::model_output::ModelOutput::prepare(
            call.tool_name,
            "The MCP tool did not run because credential renewal is temporarily unavailable. Please retry the tool call later.",
            call.limit,
        ).into_string(),
        status: trogonai_harness_mcp::call_result::CallStatus::ProtocolFailure,
        ..CallResult::default()
    }
}

fn admission_refusal(
    refusal: RemoteToolCallError,
    call: RemoteToolCall<'_, '_>,
) -> Result<CallResult, RemoteToolCallError> {
    if matches!(
        refusal,
        RemoteToolCallError::Reconnect(ReconnectError::Credentials(CredentialError::Authorization(
            trogonai_harness_mcp::authorization::AuthorizationError::RefreshUnavailable
        )))
    ) {
        Ok(temporary_unsent_authentication(call))
    } else {
        Err(refusal)
    }
}

/// Puts one tool call on whichever HTTP transport the server is holding, and
/// reads the answer back as the text the model is shown.
///
/// # Errors
///
/// Returns [`RemoteToolCallError`] when the call was not admitted, when no
/// request id could be taken off the connection, or when the transport refused
/// the request.
pub async fn call_tool_http<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    snapshot: &mut ToolCallSnapshot,
    call: RemoteToolCall<'_, 'reader>,
) -> Result<CallResult, RemoteToolCallError> {
    if let Err(refusal) = admit(watched, claimed, snapshot, call, RemoteWire::Http).await {
        return admission_refusal(refusal, call);
    }
    let guard = ToolPrecommit::new(call.commitment(snapshot));
    let mut precommit = TransportPrecommit::new(&guard);
    let request_id = reserve_http_request_id(&mut watched.server)?;
    if let Some(requests) = call.options.requests {
        requests.sent(request_id);
    }
    let transport = std::mem::take(&mut watched.server.connection.transport);
    if let ServerTransport::LegacyHttp(client) = &transport {
        let version = client.version();
        let answer = call_tool_legacy_http(&watched.server, client, request_id, snapshot, call, &mut precommit).await;
        watched.server.connection.transport = transport;
        return match answer {
            Ok(result) => Ok(result),
            Err(RemoteToolCallError::LegacyTransport(LegacyError::McpAuthenticationRequired { challenge })) => {
                capture_auth_header(&mut watched.server, challenge.as_deref(), call.connect.waiters)?;
                Err(RemoteToolCallError::AuthenticationRequired)
            }
            Err(refusal) => {
                if matches!(
                    refusal,
                    RemoteToolCallError::LegacyTransport(LegacyError::McpSessionExpired)
                ) {
                    recover_expired_session(watched, claimed, snapshot, call, version).await;
                }
                Err(refusal)
            }
        };
    }
    watched.server.connection.transport = transport;
    call_tool_modern_http(&mut watched.server, request_id, snapshot, call, &mut precommit).await
}

/// Shakes hands again after a server has forgotten the session a call was made
/// on.
///
/// Nothing here changes what the caller is told: the call failed, and the
/// recovery is only so the next one need not. A recovery that is refused or
/// that fails outright is written down rather than reported, because the
/// caller already has the failure that matters.
async fn recover_expired_session<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    snapshot: &ToolCallSnapshot,
    call: RemoteToolCall<'_, 'reader>,
    version: LegacyVersion,
) {
    if !matches!(call.options.access, Access::Unrestricted) {
        return;
    }
    if let Err(refusal) = reauthorize_operation(
        call.options.access,
        call.connect.access.runtime_generation,
        Target::Tool(snapshot.prefixed_name.as_str()),
    )
    .await
    {
        trace_log!(
            call.tracer(),
            TRACE_SCOPE,
            "legacy HTTP session recovery denied server={} err={refusal}",
            watched.server.config.name
        );
        return;
    }
    match recover_legacy_http_session(&mut watched.server, claimed, call.connect, call.reader).await {
        Ok(subscription) => watched.subscription = subscription,
        Err(refusal) => trace_log!(
            call.tracer(),
            TRACE_SCOPE,
            "legacy HTTP session recovery failed server={} version={} err={refusal}",
            watched.server.config.name,
            version.as_str()
        ),
    }
}

/// Posts one tool call to a modern remote under whatever credential is current.
async fn call_tool_modern_http(
    server: &mut McpServer,
    request_id: u64,
    snapshot: &ToolCallSnapshot,
    call: RemoteToolCall<'_, '_>,
    precommit: &mut TransportPrecommit<&ToolPrecommit<'_>>,
) -> Result<CallResult, RemoteToolCallError> {
    let body = build_tool_call_request(&ToolCallRequest {
        request_id,
        original_name: snapshot.original_name.as_str(),
        arguments_json: call.arguments_json,
        protocol: StdioProtocol::Modern,
        progress_token: call.options.progress.map(|_| request_id),
        continuation: call.options.continuation,
        capabilities: responder_capabilities(call.options.input_responder),
        app_version: call.connect.app_version,
        traceparent: call.options.traceparent,
    });
    let frame_cap = call.frame_cap();
    let url = server
        .config
        .remote_url()
        .map_err(|_| AuthenticatedPostError::Credential(CredentialError::NotRemote))?
        .to_owned();
    let answer = authenticated_post(
        server,
        call.connect.seams,
        PostOptions {
            url: &url,
            static_headers: &[],
            request_body: &body,
            input_schema_json: Some(snapshot.input_schema_json.as_str()),
            limits: ResponseLimits {
                max_response_bytes: frame_cap,
                max_event_bytes: frame_cap,
            },
            allowances: StatusAllowances::default(),
            sinks: EventSinks {
                progress: call.options.progress,
                notifications: None,
            },
            long_lived: false,
            control: call.control(),
        },
        PostAuthorization {
            lifecycle: call.connect.lifecycle,
            access: AuthEffectAccess {
                access: call.options.access,
                runtime_generation: call.connect.access.runtime_generation,
                target: Target::Tool(snapshot.prefixed_name.as_str()),
            },
            retry_policy: AuthRetryPolicy::Never,
            environment: call.connect.environment,
        },
        Some(precommit),
    )
    .await;
    match answer {
        Ok(post) => Ok(call.extracted(snapshot, &post.response.body, tools_feature::Protocol::Modern, None)),
        Err(AuthenticatedPostError::CredentialBeforeSend(CredentialError::Authorization(
            trogonai_harness_mcp::authorization::AuthorizationError::RefreshUnavailable,
        ))) => Ok(temporary_unsent_authentication(call)),
        Err(AuthenticatedPostError::Post(
            PostError::ResponseTooLarge
            | PostError::SseStream(SseParseError::ResponseTooLarge | SseParseError::SseEventTooLarge),
        )) => Ok(call.frame_too_large()),
        Err(refusal) => Err(refusal.into()),
    }
}

/// Puts one tool call on a connection already open on the 2025 transport.
///
/// The oldest legacy revisions ask their questions through the request itself,
/// so a call may be interrupted by a server asking a person something. The run
/// of questions is opened before the request goes out and finished however the
/// call ends, including when it ends by being too big to read.
///
/// # Errors
///
/// Returns [`RemoteToolCallError`] when the transport refused the request. An
/// authentication refusal carries the challenge the server answered with, so
/// the caller, which still holds the server, can write it down.
pub async fn call_tool_legacy_http(
    server: &McpServer,
    client: &LegacyClient,
    request_id: u64,
    snapshot: &ToolCallSnapshot,
    call: RemoteToolCall<'_, '_>,
    precommit: &mut TransportPrecommit<&ToolPrecommit<'_>>,
) -> Result<CallResult, RemoteToolCallError> {
    let body = build_tool_call_request(&ToolCallRequest {
        request_id,
        original_name: snapshot.original_name.as_str(),
        arguments_json: call.arguments_json,
        protocol: StdioProtocol::Legacy,
        progress_token: call.options.progress.map(|_| request_id),
        continuation: call.options.continuation,
        capabilities: Capabilities::default(),
        app_version: call.connect.app_version,
        traceparent: call.options.traceparent,
    });
    let frame_cap = call.frame_cap();
    let committed = AtomicBool::new(false);
    let wire = legacy_wire_for_http_version(client.version());
    let context = wire.map(|wire| {
        LegacyElicitationContext::for_http(
            LegacyElicitation {
                server,
                wire,
                responder: call.options.input_responder,
                operation: operation(snapshot),
                deadline_ms: call.deadline_ms,
                cancel_flag: call.options.cancel_flag,
            },
            call.host,
        )
    });
    if let Some(context) = context.as_ref() {
        context.begin_completion_window()?;
    }
    let router = context
        .as_ref()
        .filter(|context| context.takes_server_requests())
        .map(|context| LegacyServerRequests::new(context, call.clock()));
    let watcher = context
        .as_ref()
        .filter(|context| context.watches_responses())
        .map(LegacyResponses::new);
    let completions = context
        .as_ref()
        .filter(|context| context.takes_completion_notifications())
        .map(LegacyCompletions::new);
    let answer = client
        .request(
            call.connect.seams,
            LegacyRequestOptions {
                request_id: request_id.cast_signed(),
                request_body: &body,
                limits: ResponseLimits {
                    max_response_bytes: frame_cap,
                    max_event_bytes: frame_cap,
                },
                sinks: LegacyRequestSinks {
                    progress: call.options.progress,
                    notifications: completions.as_ref().map(|sink| sink as &dyn NotificationSink),
                    response_observer: watcher.as_ref().map(|watcher| watcher as &dyn ResponseWatcher),
                    server_requests: router.as_ref().map(|router| router as &dyn ServerRequestRouter),
                },
                control: LegacyControl {
                    deadline_ms: call.deadline_ms,
                    deadline_gate: context.as_ref().map(LegacyElicitationContext::deadline_gate),
                    cancellation: call.control().sources,
                },
                committed: Some(&committed),
                precommit: Some(precommit as &mut dyn PrecommitHandle),
            },
        )
        .await;
    if let Err(refusal) = answer.as_ref()
        && matches!(refusal, LegacyError::Cancelled | LegacyError::McpRequestTimedOut)
        && committed.load(Ordering::Acquire)
    {
        send_cancellation(
            client,
            call.connect.seams,
            server.config.name.as_str(),
            request_id,
            abandonment_reason(refusal),
            call.tracer(),
        )
        .await;
    }
    if let Some(context) = context.as_ref() {
        context.end_completion_window();
    }
    match answer {
        Ok(response) => {
            let result = call.extracted(snapshot, &response, tools_feature::Protocol::Legacy, wire);
            if let Some(terminal) = context.as_ref().and_then(LegacyElicitationContext::direct_terminal) {
                terminal.finish(terminal_outcome_for_call_status(result.status));
            }
            Ok(result)
        }
        Err(
            LegacyError::ResponseTooLarge | LegacyError::Sse(SseError::ResponseTooLarge | SseError::SseEventTooLarge),
        ) => {
            abandon(context.as_ref());
            Ok(call.frame_too_large())
        }
        Err(refusal) => {
            abandon(context.as_ref());
            Err(refusal.into())
        }
    }
}

/// Puts one tool call on a connection already open on the 2024 transport.
///
/// The oldest transport predates elicitation, so nothing here asks anybody
/// anything and no progress token is offered: the request goes out and the
/// answer comes back.
///
/// # Errors
///
/// Returns [`RemoteToolCallError`] when the call was not admitted, when the
/// server is no longer holding a stream, or when the transport refused the
/// request.
pub async fn call_tool_sse<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    snapshot: &mut ToolCallSnapshot,
    call: RemoteToolCall<'_, 'reader>,
) -> Result<CallResult, RemoteToolCallError> {
    if let Err(refusal) = admit(watched, claimed, snapshot, call, RemoteWire::Sse).await {
        return admission_refusal(refusal, call);
    }
    if !holds(&watched.server, RemoteWire::Sse) {
        return Err(RemoteToolCallError::ConnectionClosed);
    }
    let request_id = reserve_http_request_id(&mut watched.server)?;
    if let Some(requests) = call.options.requests {
        requests.sent(request_id);
    }
    let body = build_tool_call_request(&ToolCallRequest {
        request_id,
        original_name: snapshot.original_name.as_str(),
        arguments_json: call.arguments_json,
        protocol: StdioProtocol::Legacy,
        progress_token: None,
        continuation: call.options.continuation,
        capabilities: Capabilities::default(),
        app_version: call.connect.app_version,
        traceparent: call.options.traceparent,
    });
    let frame_cap = call.frame_cap();
    let guard = ToolPrecommit::new(call.commitment(snapshot));
    let mut precommit = TransportPrecommit::new(&guard);
    let mut transport = std::mem::take(&mut watched.server.connection.transport);
    let answer = match &mut transport {
        ServerTransport::LegacySse(connection) => {
            connection
                .request(
                    call.connect.seams,
                    SseRequestOptions {
                        request_id,
                        body: &body,
                        max_frame_bytes: frame_cap,
                        control: SseControl {
                            deadline_ms: call.deadline_ms,
                            cancel_flag: call.options.cancel_flag,
                            lifecycle_cancel_flag: call.retiring,
                        },
                        notifications: None,
                        precommit: Some(&mut precommit as &mut dyn PrecommitHandle),
                    },
                )
                .await
        }
        _ => Err(HttpSseError::McpConnectionClosed),
    };
    watched.server.connection.transport = transport;
    match answer {
        Ok(response) => Ok(call.extracted(snapshot, &response, tools_feature::Protocol::Legacy, None)),
        Err(
            HttpSseError::McpResponseFrameTooLarge
            | HttpSseError::Sse(SseError::ResponseTooLarge | SseError::SseEventTooLarge),
        ) => Ok(call.frame_too_large()),
        Err(HttpSseError::McpAuthenticationRequired { challenge }) => {
            capture_auth_header(&mut watched.server, challenge.as_deref(), call.connect.waiters)?;
            Err(RemoteToolCallError::AuthenticationRequired)
        }
        Err(refusal) => Err(refusal.into()),
    }
}

#[cfg(test)]
mod tests;
