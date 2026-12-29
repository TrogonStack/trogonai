use crate::client_gate::{AdmitAll, ClientGate, scope_request_client};
use crate::constants::SESSION_READY_SUFFIX;
use acp_nats::jetstream::consumers;
use acp_nats::nats::subscriptions::{AllAgentExtSubject, AllAgentSubject, GlobalAllSubject};
use acp_nats::nats::{AcpStream, GlobalAgentMethod, ParsedAgentSubject, SessionAgentMethod, parse_agent_subject};
use acp_nats::wire::{
    encode_agent_error, encode_success, req_id_from_request_headers, response_id_from_request_headers,
};
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, NatsClientProxy, ResponseSubject, requesting_client};
use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, AuthStatusRequest, AuthenticateRequest, CancelNotification, CloseSessionRequest,
    DeleteSessionRequest, DisableProviderRequest, ExtNotification, ExtRequest, ForkSessionRequest,
    ListProvidersRequest, ListSessionsRequest, LoadSessionRequest, LogoutRequest, NewSessionRequest, PromptRequest,
    QuotaStatusRequest, ResumeSessionRequest, SessionId, SessionOptionsRequest, SessionStatusRequest,
    SetProviderRequest, SetSessionConfigOptionRequest, SetSessionModeRequest, SetSessionTitleRequest,
    UnarchiveSessionRequest,
};
use async_nats::Message;
use async_nats::jetstream::AckKind;
use async_nats::jetstream::context::GetStreamError;
use async_nats::jetstream::stream::RetentionPolicy;
#[cfg(test)]
use bytes::Bytes;
use futures::future::{Either, LocalBoxFuture, Ready, ready};
use futures::{FutureExt, StreamExt};
use serde::de::Error;
use serde_json::value::RawValue;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};
use trogon_nats::jetstream::{
    ConsumerLoss, JetStreamCachedInfo, JetStreamConsumer, JetStreamCreateConsumer, JetStreamDeletedSequences,
    JetStreamGetStream, JsAck, JsAckWith, JsDispatchMessage, JsMessageRef, is_get_stream_not_found, stream_sequence,
};
use trogon_nats::{FlushClient, PublishClient, RequestClient, SubscribeClient};

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("failed to subscribe: {0}")]
    Subscribe(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("jetstream error: {0}")]
    JetStream(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("stream {stream} no longer exists; restart the host to provision it again")]
    CommandsStreamMissing { stream: String },
    /// The durable reads COMMANDS from the start, which is only safe on the
    /// declared work queue, where an ack deletes the command (ADR#0100); on
    /// any other retention it would run every stored command again.
    #[error("stream {stream} has {live:?} retention, not {declared:?}; delete it and provision again")]
    CommandsRetentionMismatch {
        stream: String,
        live: RetentionPolicy,
        declared: RetentionPolicy,
    },
}

#[derive(Debug, thiserror::Error)]
enum DispatchError {
    #[error("no reply subject")]
    NoReplySubject,
    #[error("deserialize request: {0}")]
    DeserializeRequest(#[source] serde_json::Error),
    #[error("deserialize notification: {0}")]
    DeserializeNotification(#[source] serde_json::Error),
    #[error("reply: {0}")]
    Reply(#[source] trogon_nats::NatsError),
    #[error("notification handler: {0}")]
    NotificationHandler(#[source] agent_client_protocol::Error),
    #[error("jsonrpc wire: {0}")]
    Wire(#[from] acp_nats::wire::WireError),
}

use crate::constants::{
    DEFAULT_OPERATION_TIMEOUT, KEEPALIVE_INTERVAL, RESUBSCRIBE_DEADLINE, RESUBSCRIBE_MAX_DELAY, RESUBSCRIBE_MIN_DELAY,
    SETTLED_RECHECK_INTERVAL,
};

pub struct AgentSideNatsConnection<N> {
    nats: N,
    acp_prefix: AcpPrefix,
    operation_timeout: Duration,
}

impl<N> AgentSideNatsConnection<N>
where
    N: SubscribeClient + RequestClient + PublishClient + FlushClient + Clone + 'static,
{
    pub fn new(
        agent: impl AgentHandler + Sync + 'static,
        nats: N,
        acp_prefix: AcpPrefix,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    ) -> (Self, impl std::future::Future<Output = Result<(), ConnectionError>>) {
        let nats_for_serve = nats.clone();
        let prefix = acp_prefix.clone();

        let io_task = async move { serve(agent, AdmitAll, nats_for_serve, &prefix, spawn).await };

        let conn = Self {
            nats,
            acp_prefix,
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
        };
        (conn, io_task)
    }

    pub fn with_jetstream<J>(
        agent: impl AgentHandler + Sync + 'static,
        nats: N,
        js: J,
        acp_prefix: AcpPrefix,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + Copy + 'static,
    ) -> (Self, impl std::future::Future<Output = Result<(), ConnectionError>>)
    where
        J: JetStreamGetStream<Error = GetStreamError> + 'static,
        J::Stream: JetStreamCreateConsumer + JetStreamDeletedSequences + JetStreamCachedInfo,
        trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
        CommandsMessagesError<J>: ConsumerLoss,
    {
        Self::with_jetstream_gated(agent, AdmitAll, nats, js, acp_prefix, spawn)
    }

    /// [`Self::with_jetstream`], with every request first put to `gate`: one
    /// it refuses never reaches the agent. For an agent that serves one
    /// client, such as `acp-host`.
    pub fn with_jetstream_gated<J>(
        agent: impl AgentHandler + Sync + 'static,
        gate: impl ClientGate + 'static,
        nats: N,
        js: J,
        acp_prefix: AcpPrefix,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + Copy + 'static,
    ) -> (Self, impl std::future::Future<Output = Result<(), ConnectionError>>)
    where
        J: JetStreamGetStream<Error = GetStreamError> + 'static,
        J::Stream: JetStreamCreateConsumer + JetStreamDeletedSequences + JetStreamCachedInfo,
        CommandsMessagesError<J>: ConsumerLoss,
        trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
    {
        Self::with_jetstream_gated_until(agent, gate, nats, js, acp_prefix, spawn, std::future::pending())
    }

    /// [`Self::with_jetstream_gated`], serving until `stop` resolves and then
    /// handing back every COMMANDS message it holds, so none waits out
    /// `ack_wait` on a host that is going away.
    ///
    /// On `stop` it stops pulling first (the pull subscription goes, so no
    /// command is delivered here again), then nacks every message already
    /// delivered: the ones not yet dispatched and the ones the agent is still
    /// working on, whose work is dropped. The future resolves once all of them
    /// are nacked. Nothing is acked or answered after that, so the caller can
    /// flush and close the NATS connection. A command the server sends in the
    /// instant between the last read and the unsubscribe is still only
    /// redelivered after `ack_wait`.
    ///
    pub fn with_jetstream_gated_until<J>(
        agent: impl AgentHandler + Sync + 'static,
        gate: impl ClientGate + 'static,
        nats: N,
        js: J,
        acp_prefix: AcpPrefix,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + Copy + 'static,
        stop: impl std::future::Future<Output = ()> + 'static,
    ) -> (Self, impl std::future::Future<Output = Result<(), ConnectionError>>)
    where
        J: JetStreamGetStream<Error = GetStreamError> + 'static,
        J::Stream: JetStreamCreateConsumer + JetStreamDeletedSequences + JetStreamCachedInfo,
        CommandsMessagesError<J>: ConsumerLoss,
        trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
    {
        let (ready, _) = tokio::sync::oneshot::channel();
        Self::with_jetstream_gated_until_ready(agent, gate, nats, js, acp_prefix, spawn, stop, ready)
    }

    /// [`Self::with_jetstream_gated_until`], signalling `ready` once after this
    /// run's initial COMMANDS [`subscribe_commands`] succeeds. A failed startup
    /// never signals. Recreating the consumer after a loss does not signal
    /// again. Readiness is that subscribe, not a global stream `consumer_count`.
    #[allow(clippy::too_many_arguments)] // same surface as `with_jetstream_gated_until`, plus ready
    pub fn with_jetstream_gated_until_ready<J>(
        agent: impl AgentHandler + Sync + 'static,
        gate: impl ClientGate + 'static,
        nats: N,
        js: J,
        acp_prefix: AcpPrefix,
        spawn: impl Fn(LocalBoxFuture<'static, ()>) + Copy + 'static,
        stop: impl std::future::Future<Output = ()> + 'static,
        ready: tokio::sync::oneshot::Sender<()>,
    ) -> (Self, impl std::future::Future<Output = Result<(), ConnectionError>>)
    where
        J: JetStreamGetStream<Error = GetStreamError> + 'static,
        J::Stream: JetStreamCreateConsumer + JetStreamDeletedSequences + JetStreamCachedInfo,
        CommandsMessagesError<J>: ConsumerLoss,
        trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
    {
        let nats_for_serve = nats.clone();
        let nats_for_js = nats.clone();
        let prefix = acp_prefix.clone();
        let prefix_js = prefix.clone();

        let io_task = async move {
            let agent = Rc::new(agent);
            let gate = Rc::new(gate);

            // The JetStream side ends the run once `stop` has fired and its
            // commands are settled; the core side ends with it.
            let core = serve_global(agent.clone(), gate.clone(), nats_for_serve, &prefix, spawn);
            let jetstream = serve_js(agent, gate, nats_for_js, js, &prefix_js, spawn, stop, ready);

            tokio::select! {
                result = core => result,
                result = jetstream => result,
            }
        };

        let conn = Self {
            nats,
            acp_prefix,
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
        };
        (conn, io_task)
    }

    pub fn client_for_session(&self, session_id: AcpSessionId) -> NatsClientProxy<N> {
        NatsClientProxy::new(
            self.nats.clone(),
            session_id,
            self.acp_prefix.clone(),
            self.operation_timeout,
        )
    }
}

async fn serve<N, A, G>(
    agent: A,
    gate: G,
    nats: N,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
) -> Result<(), ConnectionError>
where
    N: SubscribeClient + PublishClient + FlushClient + Clone + 'static,
    A: AgentHandler + Sync + 'static,
    G: ClientGate + 'static,
{
    let global_wildcard = GlobalAllSubject::new(prefix);
    let session_wildcard = AllAgentSubject::new(prefix);

    info!(
        global = %global_wildcard,
        session = %session_wildcard,
        "Starting agent-side NATS connection"
    );

    let global_sub = nats
        .subscribe(global_wildcard)
        .await
        .map_err(|e| ConnectionError::Subscribe(Box::new(e)))?;

    let session_sub = nats
        .subscribe(session_wildcard)
        .await
        .map_err(|e| ConnectionError::Subscribe(Box::new(e)))?;

    let mut subscriber = futures::stream::select(global_sub, session_sub);

    let agent = Rc::new(agent);
    let gate = Rc::new(gate);
    let nats = Rc::new(nats);

    while let Some(msg) = subscriber.next().await {
        let agent = agent.clone();
        let gate = gate.clone();
        let nats = nats.clone();
        spawn(Box::pin(async move {
            dispatch_message(msg, agent.as_ref(), gate.as_ref(), nats.as_ref()).await;
        }));
    }

    info!("Agent-side NATS connection ended");
    Ok(())
}

async fn serve_global<N, A, G>(
    agent: Rc<A>,
    gate: Rc<G>,
    nats: N,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
) -> Result<(), ConnectionError>
where
    N: SubscribeClient + PublishClient + FlushClient + Clone + 'static,
    A: AgentHandler + Sync + 'static,
    G: ClientGate + 'static,
{
    let global_wildcard = GlobalAllSubject::new(prefix);
    let ext_wildcard = AllAgentExtSubject::new(prefix);

    info!(
        global = %global_wildcard,
        ext = %ext_wildcard,
        "Starting global + ext NATS connection (session commands via JetStream)"
    );

    let global_sub = nats
        .subscribe(global_wildcard)
        .await
        .map_err(|e| ConnectionError::Subscribe(Box::new(e)))?;

    let ext_sub = nats
        .subscribe(ext_wildcard)
        .await
        .map_err(|e| ConnectionError::Subscribe(Box::new(e)))?;

    let mut subscriber = futures::stream::select(global_sub, ext_sub);

    let nats = Rc::new(nats);

    while let Some(msg) = subscriber.next().await {
        let agent = agent.clone();
        let gate = gate.clone();
        let nats = nats.clone();
        spawn(Box::pin(async move {
            dispatch_message(msg, agent.as_ref(), gate.as_ref(), nats.as_ref()).await;
        }));
    }

    info!("Global-only NATS connection ended");
    Ok(())
}

/// Whether `subject` is the bridge's `session.ready` signal. The bridge
/// publishes it on `{prefix}.v1.session.{id}.agent.ext.ready` once a session is
/// set up, for its own clients to wait on. It falls inside the
/// `session.*.agent.ext.>` space the agent serves, but it is no call to the
/// agent: forwarding it would hand the agent a `_ready` notification on every
/// new session and prompt.
fn is_session_ready_signal(subject: &str) -> bool {
    subject
        .strip_suffix(SESSION_READY_SUFFIX)
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(head, _session_id)| head.ends_with(".session"))
}

async fn dispatch_message<N: PublishClient + FlushClient, A: AgentHandler + Sync, G: ClientGate>(
    msg: Message,
    agent: &A,
    gate: &G,
    nats: &N,
) {
    let subject = msg.subject.as_str();

    if is_session_ready_signal(subject) {
        return;
    }

    let Some(parsed) = parse_agent_subject(subject) else {
        reply_method_not_found(&msg, nats).await;
        return;
    };

    let client = requesting_client(msg.headers.as_ref());
    if let Err(refusal) = gate.admit(client) {
        refuse(&msg, &refusal, nats).await;
        return;
    }

    let (result, session_id) = scope_request_client(client, async {
        match parsed {
            ParsedAgentSubject::Global(method) => {
                let r = dispatch_global(method, &msg, agent, nats).await;
                (r, None)
            }
            ParsedAgentSubject::Session { session_id, method } => {
                let r = dispatch_session(method, &session_id, &msg, agent, nats).await;
                (r, Some(session_id))
            }
        }
    })
    .await;

    if let Err(e) = result {
        let sid = session_id.as_ref().map(|s| s.as_str()).unwrap_or("-");
        warn!(subject, session_id = sid, error = %e, "Error handling agent request");
    }
}

async fn dispatch_global<N: PublishClient + FlushClient, A: AgentHandler + Sync>(
    method: GlobalAgentMethod,
    msg: &Message,
    agent: &A,
    nats: &N,
) -> Result<(), DispatchError> {
    match method {
        GlobalAgentMethod::Initialize => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                // As sent, so members the typed request does not name reach
                // an agent that relays the handshake.
                |params: serde_json::Value| agent.initialize_raw(params),
            )
            .await
        }
        GlobalAgentMethod::Authenticate => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: AuthenticateRequest| {
                agent.authenticate(req)
            })
            .await
        }
        GlobalAgentMethod::AuthStatus => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: AuthStatusRequest| {
                agent.auth_status(req)
            })
            .await
        }
        GlobalAgentMethod::QuotaStatus => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: QuotaStatusRequest| {
                agent.quota_status(req)
            })
            .await
        }
        GlobalAgentMethod::Logout => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: LogoutRequest| {
                agent.logout(req)
            })
            .await
        }
        GlobalAgentMethod::SessionNew => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: NewSessionRequest| {
                agent.new_session(req)
            })
            .await
        }
        GlobalAgentMethod::SessionList => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: ListSessionsRequest| {
                agent.list_sessions(req)
            })
            .await
        }
        GlobalAgentMethod::SessionOptions => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: SessionOptionsRequest| {
                agent.session_options(req)
            })
            .await
        }
        GlobalAgentMethod::ProvidersList => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: ListProvidersRequest| {
                agent.list_providers(req)
            })
            .await
        }
        GlobalAgentMethod::ProvidersSet => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: SetProviderRequest| {
                agent.set_provider(req)
            })
            .await
        }
        GlobalAgentMethod::ProvidersDisable => {
            handle_jsonrpc_request(msg, method.protocol_method(), nats, |req: DisableProviderRequest| {
                agent.disable_provider(req)
            })
            .await
        }
        GlobalAgentMethod::Ext(ref name) => {
            // `method` is `#[serde(skip)]` in the ACP schema, so the body carries only
            // the params; the subject token carries the exact name.
            if msg.reply.is_some() {
                handle_jsonrpc_request(msg, name.protocol_method(), nats, |params: Arc<RawValue>| {
                    agent.ext_method(ExtRequest::new(name.as_str(), params))
                })
                .await
            } else {
                handle_notification(msg, |params: Arc<RawValue>| {
                    agent.ext_notification(ExtNotification::new(name.as_str(), params))
                })
                .await
            }
        }
    }
}

async fn dispatch_session<N: PublishClient + FlushClient, A: AgentHandler + Sync>(
    method: SessionAgentMethod,
    session_id: &AcpSessionId,
    msg: &Message,
    agent: &A,
    nats: &N,
) -> Result<(), DispatchError> {
    match method {
        SessionAgentMethod::Load => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: LoadSessionRequest| agent.load_session(req)),
            )
            .await
        }
        SessionAgentMethod::Prompt => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: PromptRequest| agent.prompt(req)),
            )
            .await
        }
        SessionAgentMethod::Cancel => {
            handle_wire_notification(
                msg,
                method.protocol_method(),
                in_session(session_id, |req: CancelNotification| agent.cancel(req)),
            )
            .await
        }
        SessionAgentMethod::SetMode => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: SetSessionModeRequest| agent.set_session_mode(req)),
            )
            .await
        }
        SessionAgentMethod::SetConfigOption => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: SetSessionConfigOptionRequest| {
                    agent.set_session_config_option(req)
                }),
            )
            .await
        }
        SessionAgentMethod::Fork => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: ForkSessionRequest| agent.fork_session(req)),
            )
            .await
        }
        SessionAgentMethod::Resume => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: ResumeSessionRequest| agent.resume_session(req)),
            )
            .await
        }
        SessionAgentMethod::Close => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: CloseSessionRequest| agent.close_session(req)),
            )
            .await
        }
        SessionAgentMethod::Archive => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: ArchiveSessionRequest| agent.archive_session(req)),
            )
            .await
        }
        SessionAgentMethod::Unarchive => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: UnarchiveSessionRequest| agent.unarchive_session(req)),
            )
            .await
        }
        SessionAgentMethod::Status => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: SessionStatusRequest| agent.session_status(req)),
            )
            .await
        }
        SessionAgentMethod::SetTitle => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: SetSessionTitleRequest| agent.set_session_title(req)),
            )
            .await
        }
        SessionAgentMethod::Delete => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method(),
                nats,
                in_session(session_id, |req: DeleteSessionRequest| agent.delete_session(req)),
            )
            .await
        }
    }
}

/// Answers a request the [`ClientGate`] refused with the refusal, so its
/// sender sees why; a refused notification has no one to answer.
async fn refuse<N: PublishClient + FlushClient>(msg: &Message, refusal: &agent_client_protocol::Error, nats: &N) {
    let client = requesting_client(msg.headers.as_ref());
    warn!(subject = msg.subject.as_str(), client, error = %refusal, "Refused a request from a client this agent does not serve");
    reply_error(msg, refusal, nats).await;
}

/// Answers a request with `error`. Notifications (no reply subject) get nothing.
async fn reply_error<N: PublishClient + FlushClient>(msg: &Message, error: &agent_client_protocol::Error, nats: &N) {
    let Some(reply_to) = msg.reply.as_deref() else {
        return;
    };
    let id = msg
        .headers
        .as_ref()
        .map_or(jsonrpc_nats::ResponseId::Null, response_id_from_request_headers);
    let _ = reply_wire(nats, reply_to, encode_agent_error(id, error))
        .await
        .inspect_err(
            |failure| warn!(subject = msg.subject.as_str(), error = %failure, "Failed to send an error reply"),
        );
}

/// Requests and notifications that name the session they act on in their body.
trait SessionScoped {
    fn session_id(&self) -> &SessionId;
}

macro_rules! session_scoped {
    ($($request:ty),+ $(,)?) => {
        $(impl SessionScoped for $request {
            fn session_id(&self) -> &SessionId {
                &self.session_id
            }
        })+
    };
}

session_scoped!(
    LoadSessionRequest,
    PromptRequest,
    CancelNotification,
    SetSessionModeRequest,
    SetSessionConfigOptionRequest,
    ForkSessionRequest,
    ResumeSessionRequest,
    CloseSessionRequest,
    ArchiveSessionRequest,
    UnarchiveSessionRequest,
    SessionStatusRequest,
    SetSessionTitleRequest,
    DeleteSessionRequest,
);

/// Runs `handler` only when the body's `sessionId` is the session the subject
/// names. The subject is what NATS permissions authorize, so a body naming
/// another session is refused with invalid params instead of acting on it.
fn in_session<'a, ReqT, Resp, F>(
    subject_session: &'a AcpSessionId,
    handler: impl FnOnce(ReqT) -> F + 'a,
) -> impl FnOnce(ReqT) -> Either<F, Ready<agent_client_protocol::Result<Resp>>> + 'a
where
    ReqT: SessionScoped,
    F: std::future::Future<Output = agent_client_protocol::Result<Resp>>,
{
    move |request| {
        let body_session = request.session_id();
        if body_session.0.as_ref() == subject_session.as_str() {
            return Either::Left(handler(request));
        }
        warn!(
            subject_session_id = subject_session.as_str(),
            body_session_id = %body_session,
            "Rejecting session request whose body names another session"
        );
        Either::Right(ready(Err(agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            format!("params.sessionId ({body_session}) does not match subject session id ({subject_session})"),
        ))))
    }
}

/// Answers a request on a subject that names no method this agent serves, so
/// the caller gets `-32601` instead of waiting out its timeout. Notifications
/// (no reply subject) are dropped.
async fn reply_method_not_found<N: PublishClient + FlushClient>(msg: &Message, nats: &N) {
    if msg.reply.is_none() {
        debug!(
            subject = msg.subject.as_str(),
            "Ignoring notification on unrecognized agent subject"
        );
        return;
    }
    reply_error(msg, &agent_client_protocol::Error::method_not_found(), nats).await;
}

/// Maps a request decode failure to its JSON-RPC error: a body that is not
/// JSON at all is `-32700` Parse error; anything else is `-32602` Invalid params.
fn request_decode_error(error: &acp_nats::wire::WireError) -> agent_client_protocol::Error {
    let code = match error {
        acp_nats::wire::WireError::Codec(jsonrpc_nats::CodecError::Deserialize(json))
            if json.is_syntax() || json.is_eof() =>
        {
            agent_client_protocol::ErrorCode::PARSE_ERROR
        }
        _ => agent_client_protocol::ErrorCode::INVALID_PARAMS,
    };
    agent_client_protocol::Error::new(code, format!("Failed to deserialize request: {error}"))
}

async fn reply_wire<N: PublishClient + FlushClient>(
    nats: &N,
    reply_to: &str,
    encoded: jsonrpc_nats::Encoded,
) -> Result<(), DispatchError>
where
    N::PublishError: std::error::Error + Send + Sync + 'static,
    N::FlushError: std::error::Error + Send + Sync + 'static,
{
    nats.publish_with_headers(reply_to.to_string(), encoded.headers, encoded.body)
        .await
        .map_err(|error| DispatchError::Reply(trogon_nats::NatsError::Other(error.to_string())))?;
    nats.flush()
        .await
        .map_err(|error| DispatchError::Reply(trogon_nats::NatsError::Other(error.to_string())))
}

async fn handle_jsonrpc_request<N, Resp, ReqT, F>(
    msg: &Message,
    method: &str,
    nats: &N,
    handler: impl FnOnce(ReqT) -> F,
) -> Result<(), DispatchError>
where
    N: PublishClient + FlushClient,
    ReqT: serde::de::DeserializeOwned,
    F: std::future::Future<Output = agent_client_protocol::Result<Resp>>,
    Resp: serde::Serialize,
{
    let reply_to = msg.reply.as_deref().ok_or(DispatchError::NoReplySubject)?;
    let headers = msg.headers.clone().unwrap_or_default();

    let request: ReqT = match acp_nats::wire::decode_request_params(method, &headers, &msg.payload) {
        Ok(req) => req,
        Err(e) => {
            let id = response_id_from_request_headers(&headers);
            let encoded = encode_agent_error(id, &request_decode_error(&e));
            let _ = reply_wire(nats, reply_to, encoded).await;
            return Err(DispatchError::DeserializeRequest(serde_json::Error::custom(format!(
                "{e}"
            ))));
        }
    };

    let response_id = response_id_from_request_headers(&headers);
    match handler(request).await {
        Ok(resp) => {
            let encoded = encode_success(response_id, &resp)?;
            reply_wire(nats, reply_to, encoded).await
        }
        Err(err) => {
            let encoded = encode_agent_error(response_id, &err);
            reply_wire(nats, reply_to, encoded).await
        }
    }
}

async fn handle_wire_notification<ReqT, F>(
    msg: &Message,
    method: &str,
    handler: impl FnOnce(ReqT) -> F,
) -> Result<(), DispatchError>
where
    ReqT: serde::de::DeserializeOwned,
    F: std::future::Future<Output = agent_client_protocol::Result<()>>,
{
    let headers = msg.headers.clone().unwrap_or_default();
    let request: ReqT = acp_nats::wire::decode_notification_params(method, &headers, &msg.payload)
        .map_err(|error| DispatchError::DeserializeNotification(serde_json::Error::custom(format!("{error}"))))?;

    handler(request).await.map_err(DispatchError::NotificationHandler)
}

async fn handle_notification<ReqT, F>(msg: &Message, handler: impl FnOnce(ReqT) -> F) -> Result<(), DispatchError>
where
    ReqT: serde::de::DeserializeOwned,
    F: std::future::Future<Output = agent_client_protocol::Result<()>>,
{
    let request: ReqT = serde_json::from_slice(&msg.payload).map_err(DispatchError::DeserializeNotification)?;

    handler(request).await.map_err(DispatchError::NotificationHandler)
}

/// Runs `fut` while sending JetStream in-progress acks every
/// [`KEEPALIVE_INTERVAL`], so a long-running handler is not redelivered.
async fn with_keepalive<M: JsAckWith, F: std::future::Future>(js_msg: &M, fut: F) -> F::Output {
    tokio::pin!(fut);
    let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.tick().await;

    loop {
        tokio::select! {
            output = &mut fut => return output,
            _ = keepalive.tick() => {
                let _ = js_msg.ack_with(AckKind::Progress).await
                    .inspect_err(|e| warn!(error = %e, "Failed to send in_progress keepalive"));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)] // stop + ready sit beside the shared serving inputs
async fn serve_js<N, J, A, G>(
    agent: Rc<A>,
    gate: Rc<G>,
    nats: N,
    js: J,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
    stop: impl std::future::Future<Output = ()>,
    ready: tokio::sync::oneshot::Sender<()>,
) -> Result<(), ConnectionError>
where
    N: PublishClient + FlushClient + Clone + 'static,
    J: JetStreamGetStream<Error = GetStreamError> + 'static,
    J::Stream: JetStreamCreateConsumer + JetStreamDeletedSequences + JetStreamCachedInfo,
    trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
    CommandsMessagesError<J>: ConsumerLoss,
    A: AgentHandler + Sync + 'static,
    G: ClientGate + 'static,
{
    let stream_name = AcpStream::Commands.stream_name(prefix);

    info!(stream = %stream_name, "Starting JetStream consumer for COMMANDS stream");

    let deliveries = Deliveries::default();
    let (mut stream, mut messages) = subscribe_commands(&js, &stream_name).await?;
    // This run's initial COMMANDS pull only; not a resubscribe, and not a
    // stream-wide consumer_count observation.
    let _ = ready.send(());
    let mut recheck = tokio::time::interval_at(
        tokio::time::Instant::now() + SETTLED_RECHECK_INTERVAL,
        SETTLED_RECHECK_INTERVAL,
    );
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let nats = Rc::new(nats);
    let prefix = Rc::new(prefix.clone());

    // Every dispatch task holds a `settled` sender until its message is acked
    // or nacked, and gives its message back once `nack_in_flight` is set.
    let (settled, mut all_settled) = tokio::sync::mpsc::channel::<()>(1);
    let (nack_in_flight, nack_signal) = tokio::sync::watch::channel(false);

    tokio::pin!(stop);
    loop {
        let msg_result = tokio::select! {
            biased;
            () = &mut stop => break,
            next = messages.next() => match next {
                Some(msg_result) => msg_result,
                None => {
                    info!("JetStream COMMANDS consumer ended");
                    return Ok(());
                }
            },
            _ = recheck.tick() => {
                deliveries.forget_deleted(&stream).await;
                continue;
            }
        };
        match msg_result {
            Ok(js_msg) => {
                let (js_msg, settle) = match deliveries.receive(js_msg) {
                    Received::New(js_msg, settle) => (js_msg, settle),
                    // Held and settled with the original (see `Deliveries`).
                    Received::Running => {
                        info!("Command redelivered while still running; not dispatching it again");
                        continue;
                    }
                    Received::Settled(js_msg) => {
                        info!(subject = %js_msg.message().subject, "Command delivered again after this host settled it; acking it");
                        ack_redelivered(&js_msg).await;
                        continue;
                    }
                };
                let agent = agent.clone();
                let gate = gate.clone();
                let nats = nats.clone();
                let prefix = prefix.clone();
                let settled = settled.clone();
                let mut nack_signal = nack_signal.clone();
                spawn(Box::pin(async move {
                    tokio::select! {
                        biased;
                        () = dispatch_js_message(&js_msg, agent.as_ref(), gate.as_ref(), nats.as_ref(), &prefix) => {
                            if let Some(settle) = settle { settle.finish().await; }
                        }
                        Ok(_) = nack_signal.wait_for(|nack| *nack) => {
                            nack_for_redelivery(&js_msg).await;
                            if let Some(settle) = settle { settle.hand_back().await; }
                        }
                    }
                    drop(settled);
                }));
            }
            Err(e) if e.consumer_lost() => {
                warn!(error = %e, "COMMANDS consumer is gone; recreating it");
                (stream, messages) = tokio::select! {
                    biased;
                    () = &mut stop => break,
                    result = resubscribe_commands(&js, &stream_name) => result?,
                };
                deliveries.forget_deleted(&stream).await;
            }
            Err(e) => {
                warn!(error = %e, "JetStream consumer error");
            }
        }
    }

    info!("Stopping the JetStream COMMANDS consumer; handing back undelivered commands");
    // Stop pulling before nacking anything: a nacked command is redelivered
    // at once, and it must not come back to this subscription.
    let mut undispatched = Vec::new();
    while let Some(Some(msg_result)) = messages.next().now_or_never() {
        undispatched.extend(msg_result.ok());
    }
    drop(messages);
    nack_in_flight.send_replace(true);
    for js_msg in &undispatched {
        nack_for_redelivery(js_msg).await;
    }
    drop(settled);
    let _ = all_settled.recv().await;
    info!(undispatched = undispatched.len(), "JetStream COMMANDS consumer stopped");
    Ok(())
}

type CommandsStream<J> = <J as JetStreamGetStream>::Stream;
type CommandsConsumer<J> = <CommandsStream<J> as JetStreamCreateConsumer>::Consumer;
type CommandsMessages<J> = <CommandsConsumer<J> as JetStreamConsumer>::Messages;
/// The error the COMMANDS consumer's message stream yields for a JetStream
/// client `J`. The JetStream constructors bound it by `ConsumerLoss`, so
/// generic callers name it in their own bounds.
pub type CommandsMessagesError<J> = <CommandsConsumer<J> as JetStreamConsumer>::MessagesError;

/// Opens the stream, creates the durable consumer or binds to it, and starts
/// pulling from it, with the same config at startup and after a loss
/// (ADR#0100). Refuses a stream without the declared retention.
async fn subscribe_commands<J>(
    js: &J,
    stream_name: &str,
) -> Result<(CommandsStream<J>, CommandsMessages<J>), ConnectionError>
where
    J: JetStreamGetStream<Error = GetStreamError>,
    J::Stream: JetStreamCreateConsumer + JetStreamCachedInfo,
{
    let stream = js.get_stream(stream_name).await.map_err(|e| {
        if is_get_stream_not_found(&e) {
            ConnectionError::CommandsStreamMissing {
                stream: stream_name.to_owned(),
            }
        } else {
            ConnectionError::JetStream(Box::new(e))
        }
    })?;

    let live = stream.cached_info().config.retention;
    let declared = AcpStream::Commands.retention();
    if live != declared {
        return Err(ConnectionError::CommandsRetentionMismatch {
            stream: stream_name.to_owned(),
            live,
            declared,
        });
    }

    let consumer = stream
        .create_consumer(consumers::agent_commands_consumer())
        .await
        .map_err(|e| ConnectionError::JetStream(Box::new(e)))?;

    let messages = consumer
        .messages()
        .await
        .map_err(|e| ConnectionError::JetStream(Box::new(e)))?;
    Ok((stream, messages))
}

/// Recreates the consumer after it was lost (see [`subscribe_commands`]).
///
/// The durable is recreated in place, since its config lives here; one that
/// another host recreated first is bound to. The stream is not: its subjects,
/// retention and limits are provisioned together with the other ACP streams,
/// which were most likely lost with it. So a missing stream ends serving with
/// [`ConnectionError::CommandsStreamMissing`].
///
/// Other failures (NATS unreachable) are retried with backoff for up to
/// [`RESUBSCRIBE_DEADLINE`], then serving ends so the supervisor restarts the
/// host.
async fn resubscribe_commands<J>(
    js: &J,
    stream_name: &str,
) -> Result<(CommandsStream<J>, CommandsMessages<J>), ConnectionError>
where
    J: JetStreamGetStream<Error = GetStreamError>,
    J::Stream: JetStreamCreateConsumer + JetStreamCachedInfo,
{
    let deadline = tokio::time::Instant::now() + RESUBSCRIBE_DEADLINE;
    let mut delay = RESUBSCRIBE_MIN_DELAY;
    loop {
        match subscribe_commands(js, stream_name).await {
            Ok(subscribed) => {
                info!(stream = stream_name, "Recreated the COMMANDS consumer");
                return Ok(subscribed);
            }
            Err(e @ ConnectionError::JetStream(_)) if tokio::time::Instant::now() + delay < deadline => {
                warn!(error = %e, retry_in = ?delay, "Failed to recreate the COMMANDS consumer");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(RESUBSCRIBE_MAX_DELAY);
            }
            Err(e) => return Err(e),
        }
    }
}

/// The COMMANDS deliveries this host must recognise when they come again.
///
/// COMMANDS is a `WorkQueue` stream (ADR#0100): an ack that lands deletes the
/// command, and every durable delivers all that remain. A command comes again
/// when JetStream redelivers it (acks lost in a partition, `ack_wait` out) or
/// when a recreated durable delivers it from the start.
///
/// - One this host is still running is held and acked with the original, so
///   the request is not answered twice.
/// - One this host settled is acked again without running it. Its ack can
///   have been lost: sent to a durable that was gone, or before a new one had
///   delivered it. A successful double ack proves nothing either: while no
///   durable exists, NATS answers it and keeps the command. So a settled
///   command stays tracked until the stream shows it deleted.
///
/// Per host on purpose: a command left unsettled by a host that stopped or
/// crashed must run on the next host, which starts with nothing tracked.
/// `tlaworkspace/acp-commands` checks this design (`WorkQueue`).
struct Deliveries<M> {
    by_sequence: Rc<RefCell<BTreeMap<u64, Delivery<M>>>>,
}

// By hand: a derive would require `M: Default` and `M: Clone`.
impl<M> Default for Deliveries<M> {
    fn default() -> Self {
        Self {
            by_sequence: Rc::default(),
        }
    }
}

impl<M> Clone for Deliveries<M> {
    fn clone(&self) -> Self {
        Self {
            by_sequence: self.by_sequence.clone(),
        }
    }
}

enum Delivery<M> {
    /// Not settled yet, with the latest redelivery to ack along with it.
    /// Boxed so settled entries stay small.
    Running(Option<Box<M>>),
    /// Settled, and not yet seen deleted from the stream.
    Settled,
}

/// What to do with a command the COMMANDS consumer delivered.
enum Received<M> {
    /// Not seen before: dispatch it, then [`Settle::finish`] it.
    New(M, Option<Settle<M>>),
    /// Still running here; held to settle with the original.
    Running,
    /// Already settled here: ack it without running it again.
    Settled(M),
}

impl<M: JsDispatchMessage> Deliveries<M> {
    fn receive(&self, js_msg: M) -> Received<M> {
        let Some(sequence) = stream_sequence(js_msg.message()) else {
            return Received::New(js_msg, None);
        };
        let mut by_sequence = self.by_sequence.borrow_mut();
        match by_sequence.get_mut(&sequence) {
            Some(Delivery::Running(held)) => {
                *held = Some(Box::new(js_msg));
                Received::Running
            }
            Some(Delivery::Settled) => Received::Settled(js_msg),
            None => {
                by_sequence.insert(sequence, Delivery::Running(None));
                Received::New(
                    js_msg,
                    Some(Settle {
                        deliveries: self.clone(),
                        sequence,
                    }),
                )
            }
        }
    }
}

impl<M> Deliveries<M> {
    /// Stops tracking the settled commands the stream no longer holds, from
    /// one request for its first sequence and the sequences deleted above it.
    async fn forget_deleted<S: JetStreamDeletedSequences>(&self, stream: &S) {
        if !self
            .by_sequence
            .borrow()
            .values()
            .any(|delivery| matches!(delivery, Delivery::Settled))
        {
            return;
        }
        let gone = match stream.deleted_sequences().await {
            Ok(gone) => gone,
            Err(error) => {
                warn!(%error, "Could not read which settled commands were deleted");
                return;
            }
        };
        let deleted: std::collections::HashSet<u64> = gone.deleted.into_iter().collect();
        self.by_sequence.borrow_mut().retain(|sequence, delivery| {
            matches!(delivery, Delivery::Running(_))
                || (*sequence >= gone.first_sequence && !deleted.contains(sequence))
        });
    }
}

/// Marks a dispatched command settled.
struct Settle<M> {
    deliveries: Deliveries<M>,
    sequence: u64,
}

impl<M: JsAck + JsAckWith> Settle<M> {
    /// A recreated durable can hold another delivery of this unfinished command.
    async fn hand_back(self) {
        let delivery = self.deliveries.by_sequence.borrow_mut().remove(&self.sequence);
        if let Some(Delivery::Running(Some(held))) = delivery {
            nack_for_redelivery(held.as_ref()).await;
        }
    }

    /// Call once the command is settled; also acks a redelivery held
    /// meanwhile. It stays tracked until [`Deliveries::forget_deleted`] sees
    /// it deleted.
    async fn finish(self) {
        let held = match self
            .deliveries
            .by_sequence
            .borrow_mut()
            .insert(self.sequence, Delivery::Settled)
        {
            Some(Delivery::Running(held)) => held,
            _ => None,
        };
        if let Some(redelivered) = held {
            ack_redelivered(redelivered.as_ref()).await;
        }
    }
}

/// Acks a delivery of a command this host already ran or is running.
async fn ack_redelivered(js_msg: &impl JsAck) {
    let _ = js_msg
        .ack()
        .await
        .inspect_err(|e| warn!(error = %e, "Failed to ack redelivered command"));
}

/// Gives a delivered command back to the consumer for another host.
async fn nack_for_redelivery<M: JsAckWith>(js_msg: &M) {
    if let Err(e) = js_msg.ack_with(AckKind::Nak(None)).await {
        warn!(error = %e, "Failed to nack a JetStream command on shutdown");
    }
}

async fn dispatch_js_message<
    N: PublishClient + FlushClient,
    A: AgentHandler + Sync,
    G: ClientGate,
    M: JsDispatchMessage,
>(
    js_msg: &M,
    agent: &A,
    gate: &G,
    nats: &N,
    prefix: &AcpPrefix,
) {
    let subject = js_msg.message().subject.to_string();

    let (session_id, method) = match parse_agent_subject(&subject) {
        Some(ParsedAgentSubject::Session { session_id, method }) => (session_id, method),
        Some(ParsedAgentSubject::Global(_)) => {
            warn!(subject, "Global method on JetStream path; handled by core NATS");
            if let Err(e) = js_msg.ack().await {
                warn!(subject, error = %e, "Failed to ack misrouted global method");
            }
            return;
        }
        None => {
            if let Err(e) = js_msg.ack_with(AckKind::Term).await {
                warn!(error = %e, subject, "Failed to term unknown subject");
            }
            return;
        }
    };

    let req_id = js_msg.message().headers.as_ref().and_then(req_id_from_request_headers);

    let reply_subject: Option<String> = match (&req_id, &method) {
        (_, SessionAgentMethod::Cancel) => None,
        (Some(_), _) => Some(ResponseSubject::new(prefix, &session_id).to_string()),
        (None, _) => {
            warn!(subject, "JetStream message missing Jsonrpc-Id header");
            None
        }
    };

    let inner = js_msg.message();
    let msg = Message {
        subject: subject.as_str().into(),
        reply: reply_subject.map(|s| s.into()),
        payload: inner.payload.clone(),
        headers: inner.headers.clone(),
        status: None,
        description: None,
        length: inner.payload.len(),
    };
    let subject = msg.subject.as_str();

    // Delivered after its last run: every host that took it stopped before
    // settling it, so another run would most likely stop this one too.
    if let Some(delivered) = trogon_nats::jetstream::delivery_count(inner)
        && delivered > consumers::COMMANDS_MAX_RUNS
    {
        warn!(subject, delivered, "Giving up on a command no host has finished");
        let gave_up = agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INTERNAL_ERROR,
            format!(
                "Gave up after {} runs: every host that ran this request stopped before finishing it",
                consumers::COMMANDS_MAX_RUNS
            ),
        );
        reply_error(&msg, &gave_up, nats).await;
        if let Err(e) = js_msg.ack_with(AckKind::Term).await {
            warn!(subject, error = %e, "Failed to term a command out of runs");
        }
        return;
    }

    let client = requesting_client(msg.headers.as_ref());
    if let Err(refusal) = gate.admit(client) {
        refuse(&msg, &refusal, nats).await;
        // Consumed: redelivering it would only be refused again.
        if let Err(e) = js_msg.ack().await {
            warn!(subject, error = %e, "Failed to ack refused JetStream message");
        }
        return;
    }

    let result = scope_request_client(client, async {
        match method {
            SessionAgentMethod::Prompt => {
                handle_jsonrpc_request(
                    &msg,
                    method.protocol_method(),
                    nats,
                    in_session(&session_id, |req: PromptRequest| {
                        with_keepalive(js_msg, agent.prompt(req))
                    }),
                )
                .await
            }
            other => dispatch_session(other, &session_id, &msg, agent, nats).await,
        }
    })
    .await;

    match &result {
        Ok(()) => {
            if let Err(e) = js_msg.ack().await {
                warn!(subject, error = %e, "Failed to ack JetStream message");
            }
        }
        Err(DispatchError::DeserializeRequest(_) | DispatchError::DeserializeNotification(_)) => {
            if let Err(e) = js_msg.ack_with(AckKind::Term).await {
                warn!(subject, error = %e, "Failed to term bad payload");
            }
        }
        Err(DispatchError::NoReplySubject) => {
            if let Err(e) = js_msg.ack_with(AckKind::Term).await {
                warn!(subject, error = %e, "Failed to term missing reply subject");
            }
        }
        Err(DispatchError::Reply(_) | DispatchError::Wire(_)) => {
            if let Err(e) = js_msg.ack().await {
                warn!(subject, error = %e, "Failed to ack after reply failure");
            }
        }
        Err(DispatchError::NotificationHandler(_)) => {
            let _ = js_msg
                .ack()
                .await
                .inspect_err(|e| warn!(subject, error = %e, "Failed to ack after notification handler error"));
        }
    }

    let _ = result.inspect_err(|e| {
        warn!(
            subject,
            session_id = session_id.as_str(),
            error = %e,
            "Error handling JetStream request"
        );
    });
}

#[cfg(test)]
mod tests;
