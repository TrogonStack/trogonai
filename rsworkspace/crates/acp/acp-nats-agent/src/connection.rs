use acp_nats::constants::RESUME_REWIND;
use acp_nats::jetstream::consumers::{
    COMMANDS_CONSUMER_DURABLE, agent_commands_consumer, resumed_agent_commands_consumer,
};
use acp_nats::jetstream::streams::commands_stream_name;
use acp_nats::nats::subscriptions::{AllAgentExtSubject, AllAgentSubject, GlobalAllSubject};
use acp_nats::nats::{GlobalAgentMethod, ParsedAgentSubject, SessionAgentMethod, parse_agent_subject};
use acp_nats::wire::{
    encode_agent_error, encode_success, req_id_from_request_headers, response_id_from_request_headers,
};
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, NatsClientProxy, ResponseSubject};
use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, AuthStatusRequest, AuthenticateRequest, CancelNotification, CloseSessionRequest,
    DeleteSessionRequest, DisableProviderRequest, ExtNotification, ExtRequest, ForkSessionRequest, InitializeRequest,
    ListProvidersRequest, ListSessionsRequest, LoadSessionRequest, LogoutRequest, NewSessionRequest, PromptRequest,
    ResumeSessionRequest, SessionId, SessionOptionsRequest, SessionStatusRequest, SetProviderRequest,
    SetSessionConfigOptionRequest, SetSessionModeRequest, SetSessionTitleRequest, UnarchiveSessionRequest,
};
use async_nats::Message;
use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use async_nats::jetstream::context::GetStreamError;
#[cfg(test)]
use bytes::Bytes;
use futures::StreamExt;
use futures::future::{Either, LocalBoxFuture, Ready, ready};
use serde::de::Error;
use serde_json::value::RawValue;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tracing::{debug, info, warn};
use trogon_nats::jetstream::{
    ConsumerLoss, JetStreamConsumer, JetStreamCreateConsumer, JetStreamGetOrCreateConsumer, JetStreamGetStream, JsAck,
    JsAckWith, JsDispatchMessage, JsMessageRef, is_get_stream_not_found, stream_sequence,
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

        let io_task = async move { serve(agent, nats_for_serve, &prefix, spawn).await };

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
        J::Stream: JetStreamGetOrCreateConsumer,
        trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
        CommandsMessagesError<J>: ConsumerLoss,
    {
        let nats_for_serve = nats.clone();
        let nats_for_js = nats.clone();
        let prefix = acp_prefix.clone();
        let prefix_js = prefix.clone();

        let io_task = async move {
            let agent = Rc::new(agent);

            let core = serve_global(agent.clone(), nats_for_serve, &prefix, spawn);
            let jetstream = serve_js(agent, nats_for_js, js, &prefix_js, spawn);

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

async fn serve<N, A>(
    agent: A,
    nats: N,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
) -> Result<(), ConnectionError>
where
    N: SubscribeClient + PublishClient + FlushClient + Clone + 'static,
    A: AgentHandler + Sync + 'static,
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
    let nats = Rc::new(nats);

    while let Some(msg) = subscriber.next().await {
        let agent = agent.clone();
        let nats = nats.clone();
        spawn(Box::pin(async move {
            dispatch_message(msg, agent.as_ref(), nats.as_ref()).await;
        }));
    }

    info!("Agent-side NATS connection ended");
    Ok(())
}

async fn serve_global<N, A>(
    agent: Rc<A>,
    nats: N,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
) -> Result<(), ConnectionError>
where
    N: SubscribeClient + PublishClient + FlushClient + Clone + 'static,
    A: AgentHandler + Sync + 'static,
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
        let nats = nats.clone();
        spawn(Box::pin(async move {
            dispatch_message(msg, agent.as_ref(), nats.as_ref()).await;
        }));
    }

    info!("Global-only NATS connection ended");
    Ok(())
}

async fn dispatch_message<N: PublishClient + FlushClient, A: AgentHandler + Sync>(msg: Message, agent: &A, nats: &N) {
    let subject = msg.subject.as_str();

    let Some(parsed) = parse_agent_subject(subject) else {
        reply_method_not_found(&msg, nats).await;
        return;
    };

    let (result, session_id) = match parsed {
        ParsedAgentSubject::Global(method) => {
            let r = dispatch_global(method, &msg, agent, nats).await;
            (r, None)
        }
        ParsedAgentSubject::Session { session_id, method } => {
            let r = dispatch_session(method, &session_id, &msg, agent, nats).await;
            (r, Some(session_id))
        }
    };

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
                method.protocol_method().as_str(),
                nats,
                |req: InitializeRequest| agent.initialize(req),
            )
            .await
        }
        GlobalAgentMethod::Authenticate => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: AuthenticateRequest| agent.authenticate(req),
            )
            .await
        }
        GlobalAgentMethod::AuthStatus => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: AuthStatusRequest| agent.auth_status(req),
            )
            .await
        }
        GlobalAgentMethod::Logout => {
            handle_jsonrpc_request(msg, method.protocol_method().as_str(), nats, |req: LogoutRequest| {
                agent.logout(req)
            })
            .await
        }
        GlobalAgentMethod::SessionNew => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: NewSessionRequest| agent.new_session(req),
            )
            .await
        }
        GlobalAgentMethod::SessionList => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: ListSessionsRequest| agent.list_sessions(req),
            )
            .await
        }
        GlobalAgentMethod::SessionOptions => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: SessionOptionsRequest| agent.session_options(req),
            )
            .await
        }
        GlobalAgentMethod::ProvidersList => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: ListProvidersRequest| agent.list_providers(req),
            )
            .await
        }
        GlobalAgentMethod::ProvidersSet => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: SetProviderRequest| agent.set_provider(req),
            )
            .await
        }
        GlobalAgentMethod::ProvidersDisable => {
            handle_jsonrpc_request(
                msg,
                method.protocol_method().as_str(),
                nats,
                |req: DisableProviderRequest| agent.disable_provider(req),
            )
            .await
        }
        GlobalAgentMethod::Ext(ref name) => {
            // `method` is `#[serde(skip)]` in the ACP schema, so the body carries only
            // the params; the subject token carries the exact name.
            if msg.reply.is_some() {
                handle_jsonrpc_request(msg, &name.protocol_method(), nats, |params: Arc<RawValue>| {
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
    let subject = msg.subject.as_str();
    let Some(reply_to) = msg.reply.as_deref() else {
        debug!(subject, "Ignoring notification on unrecognized agent subject");
        return;
    };
    let id = msg
        .headers
        .as_ref()
        .map_or(jsonrpc_nats::ResponseId::Null, response_id_from_request_headers);
    let encoded = encode_agent_error(id, &agent_client_protocol::Error::method_not_found());
    let _ = reply_wire(nats, reply_to, encoded)
        .await
        .inspect_err(|error| warn!(subject, %error, "Failed to reply to unrecognized agent subject"));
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

async fn serve_js<N, J, A>(
    agent: Rc<A>,
    nats: N,
    js: J,
    prefix: &AcpPrefix,
    spawn: impl Fn(LocalBoxFuture<'static, ()>) + 'static,
) -> Result<(), ConnectionError>
where
    N: PublishClient + FlushClient + Clone + 'static,
    J: JetStreamGetStream<Error = GetStreamError> + 'static,
    J::Stream: JetStreamGetOrCreateConsumer,
    trogon_nats::jetstream::JsMessageOf<J>: JsDispatchMessage,
    CommandsMessagesError<J>: ConsumerLoss,
    A: AgentHandler + Sync + 'static,
{
    let stream_name = commands_stream_name(prefix);

    info!(stream = %stream_name, "Starting JetStream consumer for COMMANDS stream");

    let resume = CommandsResume::starting_now();
    let mut messages = subscribe_commands(&js, &stream_name, agent_commands_consumer()).await?;

    let nats = Rc::new(nats);
    let prefix = Rc::new(prefix.clone());

    while let Some(msg_result) = messages.next().await {
        match msg_result {
            Ok(js_msg) => {
                let (js_msg, settle) = match resume.receive(js_msg) {
                    Received::New(js_msg, settle) => (js_msg, settle),
                    // Held and settled with the original (see `CommandsResume`).
                    Received::Running => {
                        info!("Command redelivered while still running; not dispatching it again");
                        continue;
                    }
                    Received::Settled(js_msg) => {
                        info!(subject = %js_msg.message().subject, "Command replayed after this host settled it; acking it");
                        ack_redelivered(&js_msg).await;
                        continue;
                    }
                };
                let agent = agent.clone();
                let nats = nats.clone();
                let prefix = prefix.clone();
                spawn(Box::pin(async move {
                    dispatch_js_message(js_msg, agent.as_ref(), nats.as_ref(), &prefix).await;
                    if let Some(settle) = settle {
                        settle.finish().await;
                    }
                }));
            }
            Err(e) if e.consumer_lost() => {
                warn!(error = %e, "COMMANDS consumer is gone; recreating it");
                let config = resumed_agent_commands_consumer(resume.start_replay());
                messages = resubscribe_commands(&js, &stream_name, config).await?;
            }
            Err(e) => {
                warn!(error = %e, "JetStream consumer error");
            }
        }
    }

    info!("JetStream COMMANDS consumer ended");
    Ok(())
}

type CommandsConsumer<J> = <<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer;
type CommandsMessages<J> = <CommandsConsumer<J> as JetStreamConsumer>::Messages;
/// The error the COMMANDS consumer's message stream yields for a JetStream
/// client `J`. The JetStream constructors bound it by `ConsumerLoss`, so
/// generic callers name it in their own bounds.
pub type CommandsMessagesError<J> = <CommandsConsumer<J> as JetStreamConsumer>::MessagesError;

/// Opens the stream, creates or updates the durable consumer from `config`,
/// and starts pulling from it.
///
/// An update that NATS refuses binds to the existing durable as it is. NATS
/// will not move a durable's start position, and the start positions here
/// differ: `New` at startup, the [`CommandsResume`] point on a recreate, and
/// whatever another host recreated it with. Updating when NATS allows it still
/// rolls out changes such as a new `ack_wait` to a durable that already exists.
async fn subscribe_commands<J>(
    js: &J,
    stream_name: &str,
    config: pull::Config,
) -> Result<CommandsMessages<J>, ConnectionError>
where
    J: JetStreamGetStream<Error = GetStreamError>,
    J::Stream: JetStreamGetOrCreateConsumer,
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

    let consumer = match stream.create_consumer(config.clone()).await {
        Ok(consumer) => consumer,
        Err(error) => {
            debug!(%error, "COMMANDS consumer update refused; binding to the existing one");
            stream
                .get_or_create_consumer(COMMANDS_CONSUMER_DURABLE, config)
                .await
                .map_err(|e| ConnectionError::JetStream(Box::new(e)))?
        }
    };

    consumer
        .messages()
        .await
        .map_err(|e| ConnectionError::JetStream(Box::new(e)))
}

/// Recreates the consumer after it was lost, starting from `config`'s deliver
/// policy (see [`CommandsResume`]).
///
/// The durable is recreated in place, since its config lives here; one that
/// another host recreated first, or that was never really gone, is bound to
/// as it is (see [`subscribe_commands`]). The stream is not: its subjects,
/// retention and limits are provisioned by the host at startup, together with the other ACP streams, which were most likely lost
/// with it. So a missing stream ends serving with
/// [`ConnectionError::CommandsStreamMissing`], and the supervisor's restart
/// provisions everything again.
///
/// Other failures (NATS unreachable) are retried with backoff for up to
/// [`RESUBSCRIBE_DEADLINE`], then serving ends so the supervisor restarts the
/// host.
async fn resubscribe_commands<J>(
    js: &J,
    stream_name: &str,
    config: pull::Config,
) -> Result<CommandsMessages<J>, ConnectionError>
where
    J: JetStreamGetStream<Error = GetStreamError>,
    J::Stream: JetStreamGetOrCreateConsumer,
{
    let deadline = tokio::time::Instant::now() + RESUBSCRIBE_DEADLINE;
    let mut delay = RESUBSCRIBE_MIN_DELAY;
    loop {
        match subscribe_commands(js, stream_name, config.clone()).await {
            Ok(messages) => {
                info!(stream = stream_name, "Recreated the COMMANDS consumer");
                return Ok(messages);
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

/// Where a recreated COMMANDS durable starts, and which of the commands it
/// replays this host already has.
///
/// It starts at the oldest command this host is still running, or right after
/// the highest stream sequence it saw when none is running. A running command
/// must be on the new durable: an ack on the lost one settles nothing, and if
/// this host dies first, only the new durable's `ack_wait` hands the command
/// to another host. Before any command arrived, it starts at the time this
/// host subscribed, less [`RESUME_REWIND`] for clock skew between host and
/// server, which may run a command acked just before then a second time.
///
/// A delivery of a command this host is running (a replay, or acks lost in a
/// partition) is held and acked with the original; one it already settled is
/// acked without running it again. Commands that another host held unsettled
/// are delivered again, as they would be after that host's `ack_wait`.
///
/// Per host on purpose: a command left unsettled by a host that stopped or
/// crashed must run on the next host, which starts with nothing tracked.
struct CommandsResume<M> {
    subscribed_at: SystemTime,
    deliveries: Rc<RefCell<Deliveries<M>>>,
}

struct Deliveries<M> {
    last_sequence: Option<u64>,
    /// Commands from the oldest running one on. Settled ones are kept while a
    /// replay may still deliver them.
    by_sequence: BTreeMap<u64, Delivery<M>>,
    /// The highest sequence a recreated durable replays, while it does.
    replaying_through: Option<u64>,
}

enum Delivery<M> {
    /// Not settled yet, with the latest redelivery to ack along with it.
    /// Boxed so settled entries stay small.
    Running(Option<Box<M>>),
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

impl<M: JsDispatchMessage> CommandsResume<M> {
    fn starting_now() -> Self {
        Self {
            subscribed_at: SystemTime::now(),
            deliveries: Rc::new(RefCell::new(Deliveries {
                last_sequence: None,
                by_sequence: BTreeMap::new(),
                replaying_through: None,
            })),
        }
    }

    fn receive(&self, js_msg: M) -> Received<M> {
        let Some(sequence) = stream_sequence(js_msg.message()) else {
            return Received::New(js_msg, None);
        };
        let mut deliveries = self.deliveries.borrow_mut();
        deliveries.last_sequence = deliveries.last_sequence.max(Some(sequence));
        let received = match deliveries.by_sequence.get_mut(&sequence) {
            Some(Delivery::Running(held)) => {
                *held = Some(Box::new(js_msg));
                Received::Running
            }
            Some(Delivery::Settled) => Received::Settled(js_msg),
            None => {
                deliveries.by_sequence.insert(sequence, Delivery::Running(None));
                Received::New(
                    js_msg,
                    Some(Settle {
                        deliveries: self.deliveries.clone(),
                        sequence,
                    }),
                )
            }
        };
        if deliveries.replaying_through.is_some_and(|through| sequence >= through) {
            deliveries.replaying_through = None;
            deliveries.prune();
        }
        received
    }

    /// The deliver policy for recreating the lost durable. Starts the replay
    /// it delivers, so call it once per recreate.
    fn start_replay(&self) -> DeliverPolicy {
        let mut deliveries = self.deliveries.borrow_mut();
        let oldest_running = deliveries
            .by_sequence
            .iter()
            .find_map(|(sequence, delivery)| matches!(delivery, Delivery::Running(_)).then_some(*sequence));
        if oldest_running.is_some() {
            deliveries.replaying_through = deliveries.last_sequence;
        }
        match oldest_running.or_else(|| deliveries.last_sequence.map(|sequence| sequence.saturating_add(1))) {
            Some(start_sequence) => DeliverPolicy::ByStartSequence { start_sequence },
            None => DeliverPolicy::ByStartTime {
                start_time: self
                    .subscribed_at
                    .checked_sub(RESUME_REWIND)
                    .unwrap_or(SystemTime::UNIX_EPOCH)
                    .into(),
            },
        }
    }
}

impl<M> Deliveries<M> {
    /// Drops the settled commands before the oldest running one.
    fn prune(&mut self) {
        while let Some(entry) = self.by_sequence.first_entry()
            && matches!(entry.get(), Delivery::Settled)
        {
            entry.remove();
        }
    }
}

/// Marks a dispatched command settled.
struct Settle<M> {
    deliveries: Rc<RefCell<Deliveries<M>>>,
    sequence: u64,
}

impl<M: JsAck> Settle<M> {
    /// Call once the command is settled; also acks a redelivery held meanwhile.
    async fn finish(self) {
        let held = {
            let mut deliveries = self.deliveries.borrow_mut();
            let held = match deliveries.by_sequence.insert(self.sequence, Delivery::Settled) {
                Some(Delivery::Running(held)) => held,
                _ => None,
            };
            if deliveries.replaying_through.is_none() {
                deliveries.prune();
            }
            held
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

async fn dispatch_js_message<N: PublishClient + FlushClient, A: AgentHandler + Sync, M: JsDispatchMessage>(
    js_msg: M,
    agent: &A,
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

    let result = match method {
        SessionAgentMethod::Prompt => {
            handle_jsonrpc_request(
                &msg,
                method.protocol_method(),
                nats,
                in_session(&session_id, |req: PromptRequest| {
                    with_keepalive(&js_msg, agent.prompt(req))
                }),
            )
            .await
        }
        other => dispatch_session(other, &session_id, &msg, agent, nats).await,
    };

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
