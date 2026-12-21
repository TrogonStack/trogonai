//! Putting one feature request on whatever connection a server has.
//!
//! Resources, prompts and completions all travel the same four ways a tool
//! call does, and each way wants different pieces: a child process wants a
//! dispatcher and a pipe, the superseded transports want the connection that
//! was already opened, and a modern remote wants a fresh post under whatever
//! credential is current. A caller reaching for a feature does not know which
//! it will get, so it hands over all of them once and the dispatch takes what
//! the transport it finds asks for.

use std::time::Duration;

use trogonai_harness_host::Environment;

use crate::auth_effects::{AuthEffectAccess, AuthRetryPolicy};
use crate::contract::{McpTransport, PrecommitGuard, TransportPrecommit};
use crate::feature_cache::Digest;
use crate::legacy_http_sse::{
    Connection as SseConnection, Control as SseControl, HttpSseError, RequestOptions as SseRequestOptions,
};
use crate::legacy_streamable_http::{
    Client as LegacyClient, Control as LegacyControl, LegacyError, RequestOptions as LegacyRequestOptions,
    RequestSinks as LegacyRequestSinks, ServerRequestRouter,
};
use crate::operation_control::OperationControl;
use crate::runtime::ContinuationTerminal;
use crate::server_runtime::authenticated_post::{AuthenticatedPostError, PostAuthorization, authenticated_post};
use crate::server_runtime::credential_lifecycle::{CredentialError, CredentialLifecycle};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::feature_request::{FeatureResponse, LegacyDirectTerminal, LegacyElicitationSpec};
use crate::server_runtime::handshake::{legacy_wire_for_http_version, legacy_wire_for_server};
use crate::server_runtime::legacy_elicitation::{
    LegacyCompletions, LegacyElicitation, LegacyElicitationContext, LegacyElicitationHost, LegacyRunCounters,
};
use crate::server_runtime::legacy_server_requests::{LegacyResponses, LegacyServerRequests};
use crate::server_runtime::legacy_url_registry::RegisterError;
use crate::server_runtime::limits::MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::stdio::{Deadline, RequestError};
use crate::stdio_dispatcher::{
    Dispatcher, DispatcherSeams, PrecommitHandle, RequestControl, RequestOptions as StdioRequestOptions,
    ResponseWatcher, Routes,
};
use crate::streamable_http::{EventSinks, PostOptions, PostSeams, ResponseLimits, StatusAllowances};

/// Why a feature request did not get an answer.
#[derive(Debug, thiserror::Error)]
pub enum FeatureRequestError {
    /// The post to a modern remote failed, or its credential could not be
    /// worked out.
    #[error(transparent)]
    Post(#[from] AuthenticatedPostError),
    /// The request down a child process's pipe failed.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// The request over the 2025 transport failed.
    #[error(transparent)]
    LegacyTransport(#[from] LegacyError),
    /// The request over the 2024 event-stream transport failed.
    #[error(transparent)]
    Sse(#[from] HttpSseError),
    /// No stretch could be opened for an early answer to land in.
    #[error(transparent)]
    Completion(#[from] RegisterError),
}

/// Everything one feature request needs that is not the server itself.
#[derive(Clone, Copy)]
pub struct FeatureRequest<'call> {
    /// The id the request frame names.
    pub request_id: u64,
    /// The request frame, already rendered.
    pub body: &'call str,
    /// Sends the request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the call runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What renews the credential when a modern remote asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the call is being made under.
    pub access: AuthEffectAccess<'call>,
    /// Where the unattended-authorization switch is read from.
    pub environment: &'call dyn Environment,
    /// The question a legacy server may put back, and who can answer it.
    pub elicitation: Option<LegacyElicitationSpec<'call>>,
    /// Where the runtime's own counters and completion registry are reached.
    pub host: Option<&'call dyn LegacyElicitationHost>,
}

impl std::fmt::Debug for FeatureRequest<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureRequest")
            .field("request_id", &self.request_id)
            .field("control", &self.control)
            .field("access", &self.access)
            .field("elicitation", &self.elicitation)
            .finish_non_exhaustive()
    }
}

/// What came back off the wire, before the server can be named again.
struct Sent {
    /// The response frame.
    body: String,
    /// Which authenticated identity answered, when the transport names one.
    auth_identity: Option<Digest>,
    /// Set when questions were put to a person and an ending is owed.
    counters: Option<LegacyRunCounters>,
}

/// Sends one feature request over whatever the server is connected by.
///
/// # Errors
///
/// Returns [`RequestError::ConnectionClosed`] when the transport the server was
/// configured for is not the one it has, and otherwise whatever asking failed
/// with.
pub async fn send_feature_request<'call, 'server, G>(
    server: &'server mut McpServer,
    request: FeatureRequest<'call>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<FeatureResponse<'server>, FeatureRequestError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
    'call: 'server,
{
    match server.config.transport {
        McpTransport::Stdio => {
            let mut transport = std::mem::take(&mut server.connection.transport);
            let ServerTransport::Stdio(ref mut dispatcher) = transport else {
                server.connection.transport = transport;
                return Err(RequestError::ConnectionClosed.into());
            };
            let sent = send_over_stdio(server, dispatcher, request, precommit).await;
            server.connection.transport = transport;
            Ok(finish(server, request, sent?))
        }
        McpTransport::Http => match std::mem::take(&mut server.connection.transport) {
            ServerTransport::LegacyHttp(client) => {
                let sent = send_over_legacy_http(server, &client, request, precommit).await;
                server.connection.transport = ServerTransport::LegacyHttp(client);
                Ok(finish(server, request, sent?))
            }
            modern => {
                server.connection.transport = modern;
                let sent = send_over_modern_http(server, request, precommit).await?;
                Ok(finish(server, request, sent))
            }
        },
        McpTransport::Sse => match std::mem::take(&mut server.connection.transport) {
            ServerTransport::LegacySse(mut connection) => {
                let sent = send_over_sse(server, &mut connection, request, precommit).await;
                server.connection.transport = ServerTransport::LegacySse(connection);
                Ok(finish(server, request, sent?))
            }
            other => {
                server.connection.transport = other;
                Err(RequestError::ConnectionClosed.into())
            }
        },
    }
}

/// Names the server on a run of questions now that its connection is back.
fn finish<'call, 'server>(
    server: &'server McpServer,
    request: FeatureRequest<'call>,
    sent: Sent,
) -> FeatureResponse<'server>
where
    'call: 'server,
{
    let mut response = FeatureResponse::new(sent.body);
    response.auth_identity = sent.auth_identity;
    let Some(counters) = sent.counters else {
        return response;
    };
    let Some(spec) = request.elicitation else {
        return response;
    };
    let Some(responder) = spec.responder else {
        return response;
    };
    response.with_legacy_terminal(LegacyDirectTerminal {
        responder,
        origin: counters.origin(
            &server.config.name,
            spec.operation,
            request.host.map(LegacyElicitationHost::retirement_flag),
        ),
    })
}

/// The context a legacy server would put its questions on, when it may.
fn context_for<'ctx>(
    server: &'ctx McpServer,
    request: FeatureRequest<'ctx>,
    kind: ContextKind<'_>,
) -> Option<LegacyElicitationContext<'ctx>> {
    let spec = request.elicitation?;
    let wire = match kind {
        ContextKind::Stdio(_) => legacy_wire_for_server(server)?,
        ContextKind::Http(client) => legacy_wire_for_http_version(client.version())?,
    };
    let call = LegacyElicitation {
        server,
        wire,
        responder: spec.responder,
        operation: spec.operation,
        deadline_ms: request.control.deadline_ms,
        cancel_flag: request.control.sources.caller,
    };
    Some(match kind {
        ContextKind::Stdio(dispatcher) => LegacyElicitationContext::for_stdio(call, dispatcher, request.host),
        ContextKind::Http(_) => LegacyElicitationContext::for_http(call, request.host),
    })
}

/// Which connection a context is being raised over.
#[derive(Clone, Copy)]
enum ContextKind<'call> {
    /// A child process, whose dispatcher counts the connection.
    Stdio(&'call Dispatcher),
    /// A remote server, whose client settles the revision.
    Http(&'call LegacyClient),
}

/// Abandons any run of questions that was started, once asking has failed.
fn abandon(context: Option<&LegacyElicitationContext<'_>>) {
    if let Some(terminal) = context.and_then(LegacyElicitationContext::direct_terminal) {
        terminal.finish(ContinuationTerminal::Abandoned);
    }
}

/// Sends the request down a child process's pipe.
async fn send_over_stdio<'call, G>(
    server: &McpServer,
    dispatcher: &mut Dispatcher,
    request: FeatureRequest<'call>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<Sent, FeatureRequestError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let context = context_for(server, request, ContextKind::Stdio(dispatcher));
    let router = context
        .as_ref()
        .filter(|context| context.takes_server_requests())
        .map(|context| LegacyServerRequests::new(context, request.seams.clock));
    let watcher = context
        .as_ref()
        .filter(|context| context.watches_responses())
        .map(LegacyResponses::new);
    let timeout = Duration::from_millis(server.config.operation_timeout_ms.into());
    let answer = dispatcher
        .request(
            DispatcherSeams {
                clock: request.seams.clock,
                timer: request.seams.timer,
            },
            StdioRequestOptions {
                control: RequestControl {
                    deadline: Some(Deadline::at_millis(request.control.deadline_ms)),
                    cancel_flag: request.control.sources.caller,
                    lifecycle_cancel_flag: request.control.sources.runtime,
                    deadline_gate: context.as_ref().map(LegacyElicitationContext::deadline_gate),
                    ..RequestControl::default()
                },
                precommit: precommit.map(|precommit| precommit as &mut dyn PrecommitHandle),
                routes: Routes {
                    notifications: None,
                    progress: None,
                    responses: watcher.as_ref().map(|watcher| watcher as &dyn ResponseWatcher),
                    server_requests: router.as_ref().map(|router| router as &dyn ServerRequestRouter),
                },
                ..StdioRequestOptions::new(request.request_id, request.body, MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES)
                    .within(timeout)
            },
        )
        .await;
    match answer {
        Ok(body) => Ok(Sent {
            body,
            auth_identity: None,
            counters: context.as_ref().and_then(LegacyElicitationContext::run_counters),
        }),
        Err(refusal) => {
            abandon(context.as_ref());
            Err(refusal.into())
        }
    }
}

/// Sends the request over a connection already open on the 2025 transport.
async fn send_over_legacy_http<'call, G>(
    server: &McpServer,
    client: &LegacyClient,
    request: FeatureRequest<'call>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<Sent, FeatureRequestError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let context = context_for(server, request, ContextKind::Http(client));
    if let Some(context) = context.as_ref() {
        context.begin_completion_window()?;
    }
    let router = context
        .as_ref()
        .filter(|context| context.takes_server_requests())
        .map(|context| LegacyServerRequests::new(context, request.seams.clock));
    let watcher = context
        .as_ref()
        .filter(|context| context.watches_responses())
        .map(LegacyResponses::new);
    let completions = context
        .as_ref()
        .filter(|context| context.takes_completion_notifications())
        .map(LegacyCompletions::new);
    let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
    let answer = client
        .request(
            request.seams,
            LegacyRequestOptions {
                request_id: request.request_id.cast_signed(),
                request_body: request.body,
                limits: ResponseLimits {
                    max_response_bytes: MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
                    max_event_bytes: MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
                },
                sinks: LegacyRequestSinks {
                    progress: None,
                    notifications: completions
                        .as_ref()
                        .map(|sink| sink as &dyn crate::contract::NotificationSink),
                    response_observer: watcher.as_ref().map(|watcher| watcher as &dyn ResponseWatcher),
                    server_requests: router.as_ref().map(|router| router as &dyn ServerRequestRouter),
                },
                control: LegacyControl {
                    deadline_ms: request.control.deadline_ms,
                    deadline_gate: context.as_ref().map(LegacyElicitationContext::deadline_gate),
                    cancellation: request.control.sources,
                },
                committed: None,
                precommit: precommit.map(|precommit| precommit as &mut dyn PrecommitHandle),
            },
        )
        .await;
    if let Some(context) = context.as_ref() {
        context.end_completion_window();
    }
    match answer {
        Ok(body) => Ok(Sent {
            body,
            auth_identity: Some(auth_identity),
            counters: context.as_ref().and_then(LegacyElicitationContext::run_counters),
        }),
        Err(refusal) => {
            abandon(context.as_ref());
            Err(refusal.into())
        }
    }
}

/// Sends the request over a connection already open on the 2024 transport.
///
/// The oldest transport predates elicitation, so nothing here asks anybody
/// anything: the request goes out and the answer comes back.
async fn send_over_sse<G>(
    server: &McpServer,
    connection: &mut SseConnection,
    request: FeatureRequest<'_>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<Sent, FeatureRequestError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
    let body = connection
        .request(
            request.seams,
            SseRequestOptions {
                request_id: request.request_id,
                body: request.body,
                max_frame_bytes: MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
                control: SseControl {
                    deadline_ms: request.control.deadline_ms,
                    cancel_flag: request.control.sources.caller,
                    lifecycle_cancel_flag: request.control.sources.runtime,
                },
                notifications: None,
                precommit: precommit.map(|precommit| precommit as &mut dyn PrecommitHandle),
            },
        )
        .await?;
    Ok(Sent {
        body,
        auth_identity: Some(auth_identity),
        counters: None,
    })
}

/// Posts the request to a modern remote under whatever credential is current.
///
/// A modern remote holds nothing open, so there is no connection for a server
/// to put a question back on and no elicitation context to build.
async fn send_over_modern_http<G>(
    server: &mut McpServer,
    request: FeatureRequest<'_>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<Sent, FeatureRequestError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let url = server
        .config
        .remote_url()
        .map_err(|_| AuthenticatedPostError::Credential(CredentialError::NotRemote))?
        .to_owned();
    let post = authenticated_post(
        server,
        request.seams,
        PostOptions {
            url: &url,
            static_headers: &[],
            request_body: request.body,
            input_schema_json: None,
            limits: ResponseLimits {
                max_response_bytes: MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
                max_event_bytes: MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
            },
            allowances: StatusAllowances::default(),
            sinks: EventSinks {
                progress: None,
                notifications: None,
            },
            long_lived: false,
            control: request.control,
        },
        PostAuthorization {
            lifecycle: request.lifecycle,
            access: request.access,
            retry_policy: AuthRetryPolicy::Safe,
            environment: request.environment,
        },
        precommit,
    )
    .await?;
    Ok(Sent {
        body: post.response.body,
        auth_identity: Some(post.identity),
        counters: None,
    })
}

#[cfg(test)]
mod tests;
