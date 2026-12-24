//! The client proxy: serves the agent's calls into the local ACP client.

pub(crate) mod update_feed;

#[cfg(test)]
pub(crate) mod test_support;

use crate::agent::Bridge;
use crate::client_handler::ClientHandler;
use crate::constants::CONTENT_TYPE_JSON;
use crate::error::AGENT_UNAVAILABLE;
use crate::ext_method_name::ExtMethodName;
use crate::in_flight_slot_guard::InFlightSlotGuard;
use crate::metrics::Metrics;
use crate::nats::{
    ClientMethod, FlushClient, ParsedClientSubject, PublishClient, RequestClient, SubscribeClient,
    headers_with_trace_context, parse_client_subject,
};
use crate::update_feed_handle::UpdateFeedHandle;
use crate::wire::{
    decode_notification_params, decode_request_params, encode_agent_error, encode_success,
    response_id_from_request_headers,
};
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, CreateTerminalRequest, ElicitationScope, ExtNotification, ExtRequest,
    KillTerminalRequest, ReadTextFileRequest, ReleaseTerminalRequest, RequestPermissionRequest, TerminalOutputRequest,
    WaitForTerminalExitRequest, WriteTextFileRequest,
};
use agent_client_protocol::{Error, ErrorCode, Result};
use async_nats::Message;
use async_nats::header::HeaderMap;
use bytes::Bytes;
use futures::StreamExt;
use jsonrpc_nats::{ResponseId, merge_jsonrpc_headers};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tracing::{Instrument, Span, error, info, info_span, instrument, warn};
use trogon_nats::jetstream::{
    JetStreamGetStream, JetStreamGetStreamInfo, JetStreamLastRawMessageBySubject, JsMessageOf, JsMessageRef,
};
use trogon_semconv::attribute::SESSION_ID;
use trogon_semconv::span::{
    ACP_CLIENT_ELICITATION_COMPLETE, ACP_CLIENT_ELICITATION_CREATE, ACP_CLIENT_EXT, ACP_CLIENT_FS_READ_TEXT_FILE,
    ACP_CLIENT_FS_WRITE_TEXT_FILE, ACP_CLIENT_SESSION_REQUEST_PERMISSION, ACP_CLIENT_SESSION_UPDATE,
    ACP_CLIENT_TERMINAL_CREATE, ACP_CLIENT_TERMINAL_KILL, ACP_CLIENT_TERMINAL_OUTPUT, ACP_CLIENT_TERMINAL_RELEASE,
    ACP_CLIENT_TERMINAL_WAIT_FOR_EXIT, DISPATCH_CLIENT_METHOD,
};

async fn publish_backpressure_error_reply<N: PublishClient + FlushClient>(
    nats: &N,
    headers: &HeaderMap,
    reply_to: &str,
) {
    let response_id = response_id_from_request_headers(headers);
    let error = Error::new(
        ErrorCode::new(AGENT_UNAVAILABLE),
        "Client proxy overloaded; retry with backoff",
    );
    let encoded = encode_agent_error(response_id, &error);
    let reply_headers = merge_jsonrpc_headers(headers_with_trace_context(), encoded.headers);
    if let Err(e) = nats
        .publish_with_headers(reply_to.to_string(), reply_headers, encoded.body)
        .await
    {
        warn!(error = %e, "Failed to publish backpressure error reply");
    }
    if let Err(e) = nats.flush().await {
        warn!(error = %e, "Failed to flush backpressure error reply");
    }
}

/// Runs the client proxy, subscribing to client subjects and dispatching to handlers.
///
/// `session/update` comes from the `CLIENT_OPS` stream rather than the core
/// subscription (see [`update_feed`]), so updates sent while NATS restarted or
/// while this bridge reconnected still arrive, once each and in order; the
/// core copy of each is ignored. Other notifications (`elicitation/complete`, ext
/// notifications) are delivered to the client inline, one at a time, in the order
/// NATS delivered them, so a streamed reply reaches the client in the order the
/// agent sent it. That makes the
/// [`ClientHandler`] notification methods part of this loop: they must hand the
/// message off, not wait on the client. A slow handler slows intake instead of
/// dropping updates; core NATS buffers behind it and reports a slow consumer if the
/// buffer overflows.
///
/// Requests wait on a client answer (a permission prompt can take minutes), so each
/// runs in its own [`tokio::spawn`] task and never holds up the notifications behind
/// it. Only requests count toward `max_concurrent_client_tasks`; past that limit a
/// request is answered with an overloaded error so the agent can retry. Spawned tasks
/// need no [`tokio::task::LocalSet`], so this runs on any multi-threaded runtime.
pub async fn run<
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    Cl: ClientHandler + Send + Sync + 'static,
    C: trogon_std::time::GetElapsed + Send + Sync + 'static,
    J: JetStreamGetStream,
>(
    nats: N,
    client: Arc<Cl>,
    bridge: Arc<Bridge<N, C, J>>,
) where
    C::Instant: Send,
    J::Stream: JetStreamGetStreamInfo + JetStreamLastRawMessageBySubject,
    JsMessageOf<J>: JsMessageRef,
{
    let wildcard = crate::nats::subscriptions::AllClientSubject::new(&bridge.config.acp_prefix);
    info!(subject = %wildcard, "Starting client proxy");

    let mut subscriber = match nats.subscribe(wildcard).await {
        Ok(sub) => sub,
        Err(e) => {
            error!(error = %e, "Failed to subscribe to client subjects");
            return;
        }
    };

    let (feed, read_updates) = update_feed::start(
        bridge.js.clone(),
        bridge.config.acp_prefix.clone(),
        client.clone(),
        bridge.metrics.clone(),
    );
    let _feed = FeedRegistration::new(&bridge.update_feed, feed);

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = bridge.config.max_concurrent_client_tasks;
    let serve_core = async {
        while let Some(msg) = subscriber.next().await {
            process_message(msg, &nats, &client, &bridge, &in_flight, max_concurrent).await;
        }
    };

    // The feed only ends with the run; the core subscription ending ends both.
    tokio::select! {
        () = serve_core => {}
        () = read_updates => {}
    }

    info!("Client proxy subscriber ended");
}

/// Offers a feed to the bridge for as long as the run reading it lasts, so a
/// prompt never waits on a feed nobody is reading.
struct FeedRegistration<'a>(&'a std::sync::Mutex<Option<UpdateFeedHandle>>);

impl<'a> FeedRegistration<'a> {
    fn new(slot: &'a std::sync::Mutex<Option<UpdateFeedHandle>>, feed: UpdateFeedHandle) -> Self {
        *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(feed);
        Self(slot)
    }
}

impl Drop for FeedRegistration<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

async fn process_message<
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    Cl: ClientHandler + Send + Sync + 'static,
    C: trogon_std::time::GetElapsed + Send + Sync + 'static,
    J: Send + Sync + 'static,
>(
    msg: Message,
    nats: &N,
    client: &Arc<Cl>,
    bridge: &Arc<Bridge<N, C, J>>,
    in_flight: &Arc<AtomicUsize>,
    max_concurrent: usize,
) where
    C::Instant: Send,
{
    let subject = msg.subject.to_string();

    // Validate subject before backpressure so unrecognised methods always
    // get InvalidParams, not a misleading "Bridge overloaded" error.
    let Some(parsed) = parse_client_subject(&subject) else {
        warn!(subject = %subject, "Failed to parse client subject");
        return;
    };

    // The update feed delivers stored methods from their stream; this is the core copy.
    if parsed.method.stream().is_some() {
        return;
    }

    let payload = msg.payload.clone();
    let reply = msg.reply.as_ref().map(|r| r.to_string());
    let headers = msg.headers.clone().unwrap_or_default();

    if parsed.method.is_notification(reply.is_some()) {
        let ctx = DispatchContext {
            nats,
            client: client.as_ref(),
            bridge: bridge.as_ref(),
        };
        dispatch_client_method(&subject, parsed, &headers, payload, reply, &ctx).await;
        return;
    }

    let current_in_flight = in_flight.load(Ordering::Acquire);
    if current_in_flight >= max_concurrent {
        warn!(
            in_flight = current_in_flight,
            method = ?parsed.method,
            subject = %subject,
            "Client task backpressure — rejecting message"
        );
        bridge.metrics.record_error("client", "client_backpressure_rejected");

        if let Some(reply_to) = &reply {
            publish_backpressure_error_reply(nats, &headers, reply_to).await;
        }
        return;
    }
    let nats = nats.clone();
    let client = client.clone();
    let bridge = bridge.clone();
    let in_flight_guard = InFlightSlotGuard::new(in_flight.clone());
    tokio::spawn(async move {
        let _in_flight_guard = in_flight_guard;
        let ctx = DispatchContext {
            nats: &nats,
            client: client.as_ref(),
            bridge: bridge.as_ref(),
        };
        dispatch_client_method(&subject, parsed, &headers, payload, reply, &ctx).await;
    });
}

struct DispatchContext<'a, N, Cl, C, J>
where
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    C: trogon_std::time::GetElapsed + 'static,
{
    nats: &'a N,
    client: &'a Cl,
    bridge: &'a Bridge<N, C, J>,
}

#[instrument(name = DISPATCH_CLIENT_METHOD, skip(headers, payload, ctx), fields(subject = %subject, session_id = tracing::field::Empty))]
async fn dispatch_client_method<
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    Cl: ClientHandler + Sync,
    C: trogon_std::time::GetElapsed + 'static,
    J: 'static,
>(
    subject: &str,
    parsed: ParsedClientSubject,
    headers: &HeaderMap,
    payload: Bytes,
    reply: Option<String>,
    ctx: &DispatchContext<'_, N, Cl, C, J>,
) {
    Span::current().record(SESSION_ID, parsed.session_id.as_str());
    let request = Incoming {
        session_id: parsed.session_id.as_str(),
        headers,
        payload: &payload,
        reply: reply.as_deref(),
    };
    serve(
        ctx.nats,
        ctx.client,
        &parsed.method,
        &request,
        ctx.bridge.config.operation_timeout,
    )
    .await;
}

/// One agent -> client message, as it arrived on its subject.
pub(crate) struct Incoming<'a> {
    /// The session the subject names.
    pub(crate) session_id: &'a str,
    pub(crate) headers: &'a HeaderMap,
    pub(crate) payload: &'a [u8],
    pub(crate) reply: Option<&'a str>,
}

/// How a request whose params cannot be used is answered. The text reaches
/// the agent, so each method keeps the wording it has always had.
enum Rules {
    /// The detail is appended to `invalid` as is; a session mismatch is the detail alone.
    Plain { invalid: (ErrorCode, &'static str) },
    /// The detail, after `invalid`, went through `serde_json::Error::custom`,
    /// which drops a trailing ` at line 0 column N`; `outer` comes before it.
    Serde { outer: &'static str, invalid: &'static str },
}

impl Rules {
    fn of(method: &ClientMethod) -> Self {
        let plain = |invalid| Self::Plain {
            invalid: (ErrorCode::INVALID_PARAMS, invalid),
        };
        match method {
            ClientMethod::FsReadTextFile => plain("Invalid read_text_file request: "),
            ClientMethod::FsWriteTextFile => Self::Serde {
                outer: "Invalid write_text_file request: ",
                invalid: "Invalid write_text_file request: ",
            },
            ClientMethod::SessionRequestPermission => Self::Serde {
                outer: "Invalid request_permission request: ",
                invalid: "",
            },
            ClientMethod::ElicitationCreate => plain("Invalid elicitation/create request: "),
            ClientMethod::TerminalCreate => Self::Serde {
                outer: "Invalid terminal/create request: ",
                invalid: "Invalid terminal/create request: ",
            },
            ClientMethod::TerminalKill => plain("Invalid terminal/kill request: "),
            ClientMethod::TerminalOutput => plain("Invalid request: "),
            ClientMethod::TerminalRelease => plain("Invalid terminal/release request: "),
            ClientMethod::TerminalWaitForExit => plain("Invalid terminal/wait_for_exit request: "),
            ClientMethod::Ext(_) => Self::Plain {
                invalid: (ErrorCode::PARSE_ERROR, "Malformed ext request JSON: "),
            },
            ClientMethod::SessionUpdate | ClientMethod::ElicitationComplete => plain(""),
        }
    }

    /// The answer to params that do not decode.
    fn invalid(&self, detail: impl std::fmt::Display) -> Error {
        match self {
            Self::Plain {
                invalid: (code, prefix),
            } => Error::new(*code, format!("{prefix}{detail}")),
            Self::Serde { outer, invalid } => Self::serde(outer, format!("{invalid}{detail}")),
        }
    }

    /// The answer to params that name a session other than the subject's.
    fn mismatch(&self, field: &str, named: &str, subject: &str) -> Error {
        let detail = format!("{field} ({named}) does not match subject session id ({subject})");
        match self {
            Self::Plain { .. } => Error::new(ErrorCode::INVALID_PARAMS, detail),
            Self::Serde { outer, .. } => Self::serde(outer, detail),
        }
    }

    fn serde(outer: &str, detail: String) -> Error {
        let detail = <serde_json::Error as serde::de::Error>::custom(detail);
        Error::new(ErrorCode::INVALID_PARAMS, format!("{outer}{detail}"))
    }
}

/// Where a request's params name the session they act on (the field, and
/// the id there), checked against the subject's session. `None`: nothing to check.
trait NamedSession {
    fn named_session(&self) -> Option<(&'static str, &str)>;
}

macro_rules! named_by_params {
    ($($request:ty),*) => {$(
        impl NamedSession for $request {
            fn named_session(&self) -> Option<(&'static str, &str)> {
                Some(("params.sessionId", &self.session_id.0))
            }
        }
    )*};
}

named_by_params!(
    WriteTextFileRequest,
    RequestPermissionRequest,
    CreateTerminalRequest,
    KillTerminalRequest,
    TerminalOutputRequest,
    ReleaseTerminalRequest,
    WaitForTerminalExitRequest
);

/// `fs/read_text_file` has never been checked against the subject's session.
impl NamedSession for ReadTextFileRequest {
    fn named_session(&self) -> Option<(&'static str, &str)> {
        None
    }
}

impl NamedSession for CreateElicitationRequest {
    fn named_session(&self) -> Option<(&'static str, &str)> {
        match self.scope() {
            ElicitationScope::Session(scope) => Some(("scope.sessionId", &scope.session_id.0)),
            _ => None,
        }
    }
}

impl NamedSession for Arc<RawValue> {
    fn named_session(&self) -> Option<(&'static str, &str)> {
        None
    }
}

/// Serves one agent -> client message that core NATS delivered: a request is
/// answered on its reply subject, an ext notification is handed to the client,
/// and the stored notifications are left to [`update_feed`].
pub(crate) async fn serve<N: PublishClient + FlushClient, Cl: ClientHandler + Sync>(
    nats: &N,
    client: &Cl,
    method: &ClientMethod,
    request: &Incoming<'_>,
    operation_timeout: Duration,
) {
    match method {
        ClientMethod::FsReadTextFile => {
            let call = answer(nats, request, method, |r| client.read_text_file(r));
            call.instrument(
                info_span!(ACP_CLIENT_FS_READ_TEXT_FILE, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::FsWriteTextFile => {
            let call = answer(nats, request, method, |r| client.write_text_file(r));
            call.instrument(
                info_span!(ACP_CLIENT_FS_WRITE_TEXT_FILE, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::SessionRequestPermission => {
            let call = answer(nats, request, method, |r| client.request_permission(r));
            call.instrument(info_span!(ACP_CLIENT_SESSION_REQUEST_PERMISSION, reply = ?request.reply, session_id = request.session_id)).await;
        }
        ClientMethod::ElicitationCreate => {
            let call = answer(nats, request, method, |r| client.elicitation_create(r));
            call.instrument(
                info_span!(ACP_CLIENT_ELICITATION_CREATE, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::TerminalCreate => {
            let call = answer(nats, request, method, |r| client.create_terminal(r));
            call.instrument(
                info_span!(ACP_CLIENT_TERMINAL_CREATE, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::TerminalKill => {
            let call = answer(nats, request, method, |r| client.kill_terminal(r));
            call.instrument(
                info_span!(ACP_CLIENT_TERMINAL_KILL, reply = ?request.reply, expected_session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::TerminalOutput => {
            let call = answer(nats, request, method, |r| client.terminal_output(r));
            call.instrument(
                info_span!(ACP_CLIENT_TERMINAL_OUTPUT, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::TerminalRelease => {
            let call = answer(nats, request, method, |r| client.release_terminal(r));
            call.instrument(
                info_span!(ACP_CLIENT_TERMINAL_RELEASE, reply = ?request.reply, session_id = request.session_id),
            )
            .await;
        }
        ClientMethod::TerminalWaitForExit => {
            let timed_out = || {
                Err(Error::new(
                    ErrorCode::INTERNAL_ERROR,
                    "Timed out waiting for terminal exit",
                ))
            };
            let wait = |r| async move {
                let waiting = tokio::time::timeout(operation_timeout, client.wait_for_terminal_exit(r));
                waiting.await.unwrap_or_else(|_| timed_out())
            };
            answer(nats, request, method, wait)
                .instrument(info_span!(ACP_CLIENT_TERMINAL_WAIT_FOR_EXIT, reply = ?request.reply, expected_session_id = request.session_id, operation_timeout = ?operation_timeout, session_id = request.session_id))
                .await;
        }
        ClientMethod::Ext(name) => {
            serve_ext(nats, client, method, name, request)
                .instrument(
                    info_span!(ACP_CLIENT_EXT, ext_method = %name, reply = ?request.reply, ext_method_name = ?name),
                )
                .await;
        }
        // Read from the stream by [`update_feed`]; `process_message` drops the core copy.
        ClientMethod::SessionUpdate | ClientMethod::ElicitationComplete => {}
    }
}

/// An extension call: a request when it has a reply subject, a notification
/// otherwise. The method name is the subject's, exactly as the agent sent it.
async fn serve_ext<N: PublishClient + FlushClient, Cl: ClientHandler + Sync>(
    nats: &N,
    client: &Cl,
    method: &ClientMethod,
    name: &ExtMethodName,
    request: &Incoming<'_>,
) {
    if request.reply.is_some() {
        let call = |params| client.ext_method(ExtRequest::new(name.as_str(), params));
        answer(nats, request, method, call).await;
        return;
    }
    match decode_notification_params::<Arc<RawValue>>(name.protocol_method(), request.headers, request.payload) {
        Ok(params) => {
            if let Err(e) = client
                .ext_notification(ExtNotification::new(name.as_str(), params))
                .await
            {
                warn!(error = %e, "Failed to send ext notification to client");
            }
        }
        Err(e) => warn!(error = %e, "Failed to parse ext notification payload"),
    }
}

/// Answers one request: decodes its params, checks they name the subject's
/// session, asks the client, and publishes the answer on the reply subject.
async fn answer<N, Req, Res, Fut>(
    nats: &N,
    request: &Incoming<'_>,
    method: &ClientMethod,
    call: impl FnOnce(Req) -> Fut,
) where
    N: PublishClient + FlushClient,
    Req: DeserializeOwned + NamedSession,
    Res: Serialize,
    Fut: Future<Output = Result<Res>>,
{
    let (session_id, protocol_method) = (request.session_id, method.protocol_method());
    let Some(reply_to) = request.reply else {
        warn!(
            session_id,
            method = protocol_method,
            "Client request has no reply subject; ignoring it"
        );
        return;
    };
    let rules = Rules::of(method);
    let result = match decode_request_params::<Req>(protocol_method, request.headers, request.payload) {
        Err(e) => Err(rules.invalid(e)),
        Ok(params) => match params.named_session() {
            Some((field, named)) if named != session_id => Err(rules.mismatch(field, named, session_id)),
            _ => call(params).await,
        },
    };
    if let Err(error) = &result {
        warn!(%error, session_id, method = protocol_method, "Client request failed");
    }
    let response_id = response_id_from_request_headers(request.headers);
    publish_reply(nats, reply_to, response_id, result).await;
}

/// Publishes a request's answer on its reply subject. An answer that cannot
/// be encoded is replaced by an internal error, so the agent is never left
/// waiting.
pub(crate) async fn publish_reply<N: PublishClient + FlushClient, Res: Serialize>(
    nats: &N,
    reply_to: &str,
    response_id: ResponseId,
    result: Result<Res>,
) {
    let encoded = match result.map(|response| encode_success(response_id.clone(), &response)) {
        Ok(Ok(encoded)) => encoded,
        Ok(Err(e)) => {
            warn!(error = %e, "Failed to encode success reply");
            encode_agent_error(response_id, &Error::new(ErrorCode::INTERNAL_ERROR, "Internal error"))
        }
        Err(error) => encode_agent_error(response_id, &error),
    };
    let mut headers = merge_jsonrpc_headers(headers_with_trace_context(), encoded.headers);
    headers.insert("Content-Type", CONTENT_TYPE_JSON);
    if let Err(e) = nats
        .publish_with_headers(reply_to.to_string(), headers, encoded.body)
        .await
    {
        warn!(error = %e, "Failed to publish reply");
    }
    if let Err(e) = nats.flush().await {
        warn!(error = %e, "Failed to flush reply");
    }
}

/// Hands a stored `session/update` to the client. One that does not decode
/// is dropped and counted.
pub(crate) async fn session_update<C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    metrics: &Metrics,
) {
    deliver("session/update", "session_update", headers, payload, metrics, |n| {
        client.session_notification(n)
    })
    .instrument(info_span!(ACP_CLIENT_SESSION_UPDATE))
    .await;
}

/// Hands a stored `elicitation/complete` to the client, as [`session_update`] does.
pub(crate) async fn elicitation_complete<C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    metrics: &Metrics,
) {
    deliver(
        "elicitation/complete",
        "elicitation_complete",
        headers,
        payload,
        metrics,
        |n| client.elicitation_complete(n),
    )
    .instrument(info_span!(ACP_CLIENT_ELICITATION_COMPLETE))
    .await;
}

async fn deliver<Req: DeserializeOwned, Fut: Future<Output = Result<()>>>(
    method: &'static str,
    operation: &'static str,
    headers: &HeaderMap,
    payload: &[u8],
    metrics: &Metrics,
    call: impl FnOnce(Req) -> Fut,
) {
    match decode_notification_params::<Req>(method, headers, payload) {
        Ok(notification) => {
            if let Err(e) = call(notification).await {
                warn!(error = %e, method, "Failed to deliver notification to the client");
            }
        }
        Err(e) => {
            metrics.record_error(operation, "decode_failure");
            warn!(error = %e, method, "Failed to parse notification; dropping it");
        }
    }
}

#[cfg(test)]
mod tests;
