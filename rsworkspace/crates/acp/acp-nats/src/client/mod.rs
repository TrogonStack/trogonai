pub(crate) mod elicitation_complete;
pub(crate) mod elicitation_create;
pub(crate) mod ext;
pub(crate) mod fs_read_text_file;
pub(crate) mod fs_write_text_file;
pub(crate) mod request_permission;
pub(crate) mod rpc_reply;
pub(crate) mod session_update;
pub(crate) mod terminal_create;
pub(crate) mod terminal_kill;
pub(crate) mod terminal_output;
pub(crate) mod terminal_release;
pub(crate) mod terminal_wait_for_exit;
pub(crate) mod update_feed;

#[cfg(test)]
pub(crate) mod test_support;

use crate::agent::Bridge;
use crate::client_handler::ClientHandler;
use crate::error::AGENT_UNAVAILABLE;
use crate::in_flight_slot_guard::InFlightSlotGuard;
use crate::nats::{ClientMethod, FlushClient, PublishClient, RequestClient, SubscribeClient, parse_client_subject};
use crate::wire::{encode_agent_error, merge_jsonrpc_headers, response_id_from_request_headers};
use agent_client_protocol::ErrorCode;
use async_nats::Message;
use async_nats::header::HeaderMap;
use bytes::Bytes;
use futures::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{Span, error, info, instrument, warn};
use trogon_nats::jetstream::{
    JetStreamGetStream, JetStreamGetStreamInfo, JetStreamLastRawMessageBySubject, JsMessageOf, JsMessageRef,
};
use trogon_semconv::attribute::SESSION_ID;
use trogon_semconv::span::DISPATCH_CLIENT_METHOD;

async fn publish_backpressure_error_reply<N: PublishClient + FlushClient>(
    nats: &N,
    headers: &HeaderMap,
    reply_to: &str,
) {
    let response_id = response_id_from_request_headers(headers);
    let error = agent_client_protocol::Error::new(
        ErrorCode::new(AGENT_UNAVAILABLE),
        "Client proxy overloaded; retry with backoff",
    );
    let encoded = encode_agent_error(response_id, &error);
    let reply_headers = merge_jsonrpc_headers(crate::nats::headers_with_trace_context(), encoded.headers);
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
    let wildcard = crate::nats::subscriptions::AllClientSubject::new(bridge.config.acp_prefix_ref());
    info!(subject = %wildcard, "Starting client proxy");

    let mut subscriber = match nats.subscribe(wildcard).await {
        Ok(sub) => sub,
        Err(e) => {
            error!(error = %e, "Failed to subscribe to client subjects");
            return;
        }
    };

    let (feed, read_updates) = update_feed::start(
        bridge.js().clone(),
        bridge.config.acp_prefix_ref().clone(),
        client.clone(),
        bridge.metrics.clone(),
    );
    let _feed = FeedRegistration::new(&bridge.update_feed, feed);

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = bridge.config.max_concurrent_client_tasks();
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
struct FeedRegistration<'a>(&'a std::sync::Mutex<Option<update_feed::UpdateFeedHandle>>);

impl<'a> FeedRegistration<'a> {
    fn new(
        slot: &'a std::sync::Mutex<Option<update_feed::UpdateFeedHandle>>,
        feed: update_feed::UpdateFeedHandle,
    ) -> Self {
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
    let parsed = match parse_client_subject(&subject) {
        Some(parsed) => parsed,
        None => {
            warn!(subject = %subject, "Failed to parse client subject");
            return;
        }
    };

    // The update feed delivers these from the stream; this is the core copy.
    if parsed.method == ClientMethod::SessionUpdate {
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
    parsed: crate::nats::ParsedClientSubject,
    headers: &HeaderMap,
    payload: Bytes,
    reply: Option<String>,
    ctx: &DispatchContext<'_, N, Cl, C, J>,
) {
    Span::current().record(SESSION_ID, parsed.session_id.as_str());

    match parsed.method {
        ClientMethod::FsReadTextFile => {
            fs_read_text_file::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::FsWriteTextFile => {
            fs_write_text_file::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::SessionRequestPermission => {
            request_permission::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        // Read from the stream by [`update_feed`]; `process_message` drops the core copy.
        ClientMethod::SessionUpdate => {}
        ClientMethod::ElicitationCreate => {
            elicitation_create::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::ElicitationComplete => {
            elicitation_complete::handle(headers, &payload, ctx.client, reply.is_some(), &ctx.bridge.metrics).await;
        }
        ClientMethod::TerminalCreate => {
            terminal_create::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::TerminalKill => {
            terminal_kill::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::TerminalOutput => {
            terminal_output::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::TerminalRelease => {
            terminal_release::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
            )
            .await;
        }
        ClientMethod::TerminalWaitForExit => {
            terminal_wait_for_exit::handle(
                headers,
                &payload,
                ctx.client,
                reply.as_deref(),
                ctx.nats,
                parsed.session_id.as_str(),
                ctx.bridge.config.operation_timeout(),
            )
            .await;
        }
        ClientMethod::Ext(ref method_name) => {
            ext::handle(headers, &payload, ctx.client, reply.as_deref(), ctx.nats, method_name).await;
        }
    }
}

#[cfg(test)]
mod tests;
