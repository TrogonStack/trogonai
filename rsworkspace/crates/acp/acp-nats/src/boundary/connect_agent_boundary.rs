use super::eof_signal_reader::EofSignalReader;
use super::{BoundaryExit, BoundaryRequest, log_notification_error, respond_in_task};
use crate::agent_handler::AgentHandler;
use agent_client_protocol::v1::schema::{CancelRequestNotification, ClientNotification, ClientRequest};
use agent_client_protocol::v1::{ConnectionTo, Dispatch};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo, Error, Result};
use std::future::Future;
use std::sync::Arc;

async fn handle_client_dispatch<A: AgentHandler + Send + Sync + 'static>(
    agent: Arc<A>,
    dispatch: Dispatch<BoundaryRequest<ClientRequest>, ClientNotification>,
    cx: ConnectionTo<Client>,
) -> Result<()> {
    match dispatch {
        Dispatch::Request(request, responder) => {
            match request.routed() {
                Some(ClientRequest::AuthStatusRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.auth_status(req).await })
                }
                Some(ClientRequest::QuotaStatusRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.quota_status(req).await })
                }
                Some(ClientRequest::ArchiveSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.archive_session(req).await })
                }
                Some(ClientRequest::UnarchiveSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.unarchive_session(req).await })
                }
                Some(ClientRequest::SessionStatusRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.session_status(req).await })
                }
                Some(ClientRequest::SessionOptionsRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.session_options(req).await })
                }
                Some(ClientRequest::SetSessionTitleRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.set_session_title(req).await })
                }
                Some(ClientRequest::ListProvidersRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.list_providers(req).await })
                }
                Some(ClientRequest::SetProviderRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.set_provider(req).await })
                }
                Some(ClientRequest::DisableProviderRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.disable_provider(req).await })
                }
                Some(ClientRequest::InitializeRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.initialize(req).await })
                }
                Some(ClientRequest::AuthenticateRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.authenticate(req).await })
                }
                Some(ClientRequest::LogoutRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.logout(req).await })
                }
                Some(ClientRequest::NewSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.new_session(req).await })
                }
                Some(ClientRequest::LoadSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.load_session(req).await })
                }
                Some(ClientRequest::PromptRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.prompt(req).await })
                }
                Some(ClientRequest::SetSessionModeRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.set_session_mode(req).await })
                }
                Some(ClientRequest::SetSessionConfigOptionRequest(req)) => respond_in_task(
                    &cx,
                    responder,
                    async move { agent.set_session_config_option(req).await },
                ),
                Some(ClientRequest::ForkSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.fork_session(req).await })
                }
                Some(ClientRequest::ResumeSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.resume_session(req).await })
                }
                Some(ClientRequest::CloseSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.close_session(req).await })
                }
                Some(ClientRequest::DeleteSessionRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.delete_session(req).await })
                }
                Some(ClientRequest::ListSessionsRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.list_sessions(req).await })
                }
                Some(ClientRequest::ExtMethodRequest(req)) => {
                    respond_in_task(&cx, responder, async move { agent.ext_method(req).await })
                }
                _ => responder.respond_with_error(Error::method_not_found()),
            }
        }
        Dispatch::Notification(notification) => match notification {
            ClientNotification::CancelNotification(notif) => cx.spawn(async move {
                log_notification_error("session/cancel", agent.cancel(notif).await);
                Ok(())
            }),
            ClientNotification::ExtNotification(notif) => cx.spawn(async move {
                log_notification_error("ext notification", agent.ext_notification(notif).await);
                Ok(())
            }),
            _ => Ok(()),
        },
        Dispatch::Response(result, router) => router.route_with_result(result),
    }
}

/// Connects an [`AgentHandler`] implementation to a byte-stream boundary.
///
/// Registers a single typed dispatch handler using the SDK's
/// [`ClientRequest`]/[`ClientNotification`] method table, retaining unknown requests
/// for rejection by the boundary, and delegates each known variant to the
/// [`AgentHandler`] implementation, matching ADR#0020's "SDK builder
/// callbacks adapt boundaries to bridge traits" decision. Methods the bridge
/// does not route answer `method_not_found`; responses to the bridge's own
/// outbound requests pass through to their waiting callers. Shared by
/// `acp-nats-server` (WebSocket and HTTP duplex) and `acp-nats-stdio`.
///
/// The SDK treats incoming EOF as a graceful stream end and keeps the
/// connection alive, so the incoming stream is wrapped to detect closure:
/// when the peer closes the transport before `main_fn` completes, the
/// connection shuts down and [`BoundaryExit::TransportClosed`] is returned.
pub async fn connect_agent_boundary<A, W, R, T>(
    agent: Arc<A>,
    outgoing: W,
    incoming: R,
    main_fn: impl AsyncFnOnce(ConnectionTo<Client>) -> Result<T>,
) -> Result<BoundaryExit<T>>
where
    A: AgentHandler + Send + Sync + 'static,
    W: futures::AsyncWrite + Send + 'static,
    R: futures::AsyncRead + Send + Unpin + 'static,
{
    let (incoming, eof_rx) = EofSignalReader::new(incoming);
    let closed = |_: &ConnectionTo<Client>| async move {
        let _ = eof_rx.await;
    };
    serve_agent(agent, ByteStreams::new(outgoing, incoming), closed, main_fn).await
}

/// Connects an [`AgentHandler`] implementation to any SDK transport.
///
/// Same dispatch wiring as [`connect_agent_boundary`], but the transport is
/// supplied as a [`ConnectTo`] implementation instead of a byte-stream pair, so
/// boundaries that are not byte streams (an SDK-owned HTTP/WebSocket server, an
/// in-process [`Channel`](agent_client_protocol::Channel)) can reuse the same
/// bridge dispatch.
///
/// Closure detection differs by necessity. The byte-stream variant wraps the
/// reader to catch both clean EOF and read errors; here the transport is opaque,
/// so closure comes from [`ConnectionTo::incoming_closed`], which fires on clean
/// EOF only. A transport error instead surfaces as an `Err` out of this
/// function, so the connection still ends, just through the error path rather
/// than as [`BoundaryExit::TransportClosed`].
pub async fn connect_agent_boundary_with<A, C, T>(
    agent: Arc<A>,
    transport: C,
    main_fn: impl AsyncFnOnce(ConnectionTo<Client>) -> Result<T>,
) -> Result<BoundaryExit<T>>
where
    A: AgentHandler + Send + Sync + 'static,
    C: ConnectTo<Agent>,
{
    let closed = |cx: &ConnectionTo<Client>| {
        let cx = cx.clone();
        async move { cx.incoming_closed().await }
    };
    serve_agent(agent, transport, closed, main_fn).await
}

/// Routes every client message to `agent` until `main_fn` returns or `closed`
/// reports the transport gone.
async fn serve_agent<A, C, T, F>(
    agent: Arc<A>,
    transport: C,
    closed: impl FnOnce(&ConnectionTo<Client>) -> F,
    main_fn: impl AsyncFnOnce(ConnectionTo<Client>) -> Result<T>,
) -> Result<BoundaryExit<T>>
where
    A: AgentHandler + Send + Sync + 'static,
    C: ConnectTo<Agent>,
    F: Future<Output = ()>,
{
    Agent
        .v1()
        .on_receive_notification(
            async move |_notif: CancelRequestNotification, _cx| Ok(()),
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_dispatch(
            async move |dispatch: Dispatch<BoundaryRequest<ClientRequest>, ClientNotification>, cx| {
                handle_client_dispatch(agent.clone(), dispatch, cx).await
            },
            agent_client_protocol::on_receive_dispatch!(),
        )
        .connect_with(transport, async move |cx| {
            let closed = closed(&cx);
            tokio::select! {
                result = main_fn(cx) => result.map(BoundaryExit::Main),
                () = closed => Ok(BoundaryExit::TransportClosed),
            }
        })
        .await
}

#[cfg(test)]
mod tests;
