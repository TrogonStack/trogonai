use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use async_nats::Message;
use futures::StreamExt;
use jsonrpc_nats::{Direction, TransportError, jsonrpc_publish_with_timeout, jsonrpc_request_raw};
use rmcp::model::{JsonRpcMessage, RequestId};
use rmcp::service::{RoleClient, RoleServer, RxJsonRpcMessage, ServiceRole, TxJsonRpcMessage};
use rmcp::transport::Transport;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tracing::{Instrument, Span, instrument};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{FlushClient, PublishClient, RequestClient, SubscribeClient, headers_with_trace_context};
use trogon_semconv::span::RECEIVE;
use trogon_semconv::span::SEND;

use crate::nats::subjects::{
    McpRole, PeerSubject, PrincipalPeerSubject, PrincipalPeerSubjectError, PrincipalReplyInbox, method_from_suffix,
};
use crate::{Config, McpPeerId, McpPrefix, nats, wire};

type PendingReplies = Arc<Mutex<HashMap<RequestId, String>>>;

#[derive(Clone)]
enum TransportScope {
    Legacy,
    Principal {
        local_role: McpRole,
        local_peer_id: McpPeerId,
        caller: SubjectPrincipal,
    },
}

pub struct NatsTransport<R, N>
where
    R: ServiceRole,
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
{
    nats: N,
    prefix: McpPrefix,
    remote_peer_id: McpPeerId,
    operation_timeout: Duration,
    subscription: N::Subscription,
    inbound_prefix: String,
    inbound_rx: mpsc::Receiver<RxJsonRpcMessage<R>>,
    inbound_tx: mpsc::Sender<RxJsonRpcMessage<R>>,
    pending_replies: PendingReplies,
    scope: TransportScope,
}

impl<N> NatsTransport<RoleClient, N>
where
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    N::SubscribeError: 'static,
{
    pub async fn for_client(
        nats: N,
        config: &Config,
        client_id: McpPeerId,
        server_id: McpPeerId,
    ) -> Result<Self, NatsTransportError> {
        let subject = nats::subjects::subscriptions::OneClientSubject::new(config.prefix(), &client_id);
        Self::new(
            nats,
            config.prefix().clone(),
            server_id,
            config.operation_timeout(),
            subject,
            TransportScope::Legacy,
        )
        .await
    }

    /// Bind this client to one caller. Configure both peers' NATS connections with
    /// [`crate::nats::subjects::CallerInboxPrefix`] for that caller before use.
    /// Requests with a default or foreign reply inbox are discarded. The broker
    /// must separately enforce the caller's permissions.
    pub async fn for_client_principal(
        nats: N,
        config: &Config,
        client_id: McpPeerId,
        server_id: McpPeerId,
        caller: SubjectPrincipal,
    ) -> Result<Self, NatsTransportError> {
        let subject =
            nats::subjects::subscriptions::OnePrincipalClientSubject::new(config.prefix(), &client_id, &caller);
        Self::new(
            nats,
            config.prefix().clone(),
            server_id,
            config.operation_timeout(),
            subject,
            TransportScope::Principal {
                local_role: McpRole::Client,
                local_peer_id: client_id,
                caller,
            },
        )
        .await
    }
}

impl<N> NatsTransport<RoleServer, N>
where
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    N::SubscribeError: 'static,
{
    pub async fn for_server(
        nats: N,
        config: &Config,
        server_id: McpPeerId,
        client_id: McpPeerId,
    ) -> Result<Self, NatsTransportError> {
        let subject = nats::subjects::subscriptions::OneServerSubject::new(config.prefix(), &server_id);
        Self::new(
            nats,
            config.prefix().clone(),
            client_id,
            config.operation_timeout(),
            subject,
            TransportScope::Legacy,
        )
        .await
    }

    /// Bind this server to one caller. Configure both peers' NATS connections with
    /// [`crate::nats::subjects::CallerInboxPrefix`] for that caller before use.
    /// Requests with a default or foreign reply inbox are discarded. The broker
    /// must separately enforce the caller's permissions.
    pub async fn for_server_principal(
        nats: N,
        config: &Config,
        server_id: McpPeerId,
        client_id: McpPeerId,
        caller: SubjectPrincipal,
    ) -> Result<Self, NatsTransportError> {
        let subject =
            nats::subjects::subscriptions::OnePrincipalServerSubject::new(config.prefix(), &server_id, &caller);
        Self::new(
            nats,
            config.prefix().clone(),
            client_id,
            config.operation_timeout(),
            subject,
            TransportScope::Principal {
                local_role: McpRole::Server,
                local_peer_id: server_id,
                caller,
            },
        )
        .await
    }
}

impl<R, N> NatsTransport<R, N>
where
    R: ServiceRole,
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    N::SubscribeError: 'static,
{
    async fn new(
        nats: N,
        prefix: McpPrefix,
        remote_peer_id: McpPeerId,
        operation_timeout: Duration,
        subject: impl nats::markers::Subscribable,
        scope: TransportScope,
    ) -> Result<Self, NatsTransportError> {
        let subject = subject.to_string();
        // Retain the final dot so a peer ID cannot match a longer ID with the same prefix.
        let inbound_prefix = subject.trim_end_matches('>').to_owned();
        let subscription = nats
            .subscribe(subject)
            .await
            .map_err(|source| NatsTransportError::Subscribe {
                source: Box::new(source),
            })?;
        let (inbound_tx, inbound_rx) = mpsc::channel(64);

        Ok(Self {
            nats,
            prefix,
            remote_peer_id,
            operation_timeout,
            subscription,
            inbound_prefix,
            inbound_rx,
            inbound_tx,
            pending_replies: Arc::new(Mutex::new(HashMap::new())),
            scope,
        })
    }
}

impl<R, N> Transport<R> for NatsTransport<R, N>
where
    R: ServiceRole,
    R::Not: rmcp::model::GetExtensions,
    N: SubscribeClient + RequestClient + PublishClient + FlushClient,
    N::RequestError: 'static,
    N::PublishError: 'static,
    N::FlushError: 'static,
{
    type Error = NatsTransportError;

    #[instrument(name = SEND, skip(self, item), fields(mcp.nats.subject = tracing::field::Empty, mcp.nats.direction = "send"))]
    fn send(&mut self, item: TxJsonRpcMessage<R>) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let nats = self.nats.clone();
        let prefix = self.prefix.clone();
        let remote_peer_id = self.remote_peer_id.clone();
        let timeout = self.operation_timeout;
        let inbound_tx = self.inbound_tx.clone();
        let pending_replies = self.pending_replies.clone();
        let scope = self.scope.clone();
        let span = Span::current();

        async move {
            match item {
                JsonRpcMessage::Request(_) => {
                    let subject = subject_for_message::<R>(&prefix, &remote_peer_id, &scope, &item)?;
                    crate::telemetry::transport::record_subject(&Span::current(), &subject);
                    let encoded = wire::encode_tx::<R>(&item)?;
                    let headers = wire::merge_headers(headers_with_trace_context(), encoded.headers);
                    let (response_headers, response_body) =
                        jsonrpc_request_raw(&nats, &subject, headers, encoded.body, timeout)
                            .await
                            .map_err(map_transport_error)?;
                    let parsed = wire::decode_rx::<R>(Direction::Response, None, &response_headers, &response_body)?;
                    inbound_tx
                        .send(parsed)
                        .await
                        .map_err(|_| NatsTransportError::InboundClosed)?;
                    Ok(())
                }
                JsonRpcMessage::Notification(_) => {
                    let subject = subject_for_message::<R>(&prefix, &remote_peer_id, &scope, &item)?;
                    crate::telemetry::transport::record_subject(&Span::current(), &subject);
                    let encoded = wire::encode_tx::<R>(&item)?;
                    jsonrpc_publish_with_timeout(&nats, &subject, encoded, headers_with_trace_context(), timeout)
                        .await
                        .map_err(map_transport_error)
                }
                JsonRpcMessage::Response(response) => {
                    let request_id = response.id.clone();
                    let subject = reply_subject_for_response(&request_id, &pending_replies, &scope)
                        .await
                        .ok_or(NatsTransportError::MissingReplySubject)?;
                    let item: TxJsonRpcMessage<R> = JsonRpcMessage::Response(response);
                    crate::telemetry::transport::record_subject(&Span::current(), &subject);
                    let encoded = wire::encode_tx::<R>(&item)?;
                    jsonrpc_publish_with_timeout(&nats, &subject, encoded, headers_with_trace_context(), timeout)
                        .await
                        .map_err(map_transport_error)?;
                    forget_reply_subject(&request_id, &pending_replies).await;
                    Ok(())
                }
                JsonRpcMessage::Error(error) => {
                    let request_id = error.id.clone().ok_or(NatsTransportError::MissingReplySubject)?;
                    let subject = reply_subject_for_response(&request_id, &pending_replies, &scope)
                        .await
                        .ok_or(NatsTransportError::MissingReplySubject)?;
                    let item: TxJsonRpcMessage<R> = JsonRpcMessage::Error(error);
                    crate::telemetry::transport::record_subject(&Span::current(), &subject);
                    let encoded = wire::encode_tx::<R>(&item)?;
                    jsonrpc_publish_with_timeout(&nats, &subject, encoded, headers_with_trace_context(), timeout)
                        .await
                        .map_err(map_transport_error)?;
                    forget_reply_subject(&request_id, &pending_replies).await;
                    Ok(())
                }
            }
        }
        .instrument(span)
    }

    #[instrument(name = RECEIVE, skip(self), fields(mcp.nats.subject = tracing::field::Empty, mcp.nats.direction = "receive"))]
    async fn receive(&mut self) -> Option<RxJsonRpcMessage<R>> {
        loop {
            tokio::select! {
                inbound = self.inbound_rx.recv() => {
                    if inbound.is_some() {
                        return inbound;
                    }
                }
                message = self.subscription.next() => {
                    let message = message?;
                    crate::telemetry::transport::record_subject(&Span::current(), message.subject.as_str());
                    crate::telemetry::transport::record_direction(&Span::current(), "receive");
                    match inbound_method(message.subject.as_str(), &self.prefix, &self.inbound_prefix, &self.scope) {
                        Ok(method) => {
                            let headers = message.headers.clone().unwrap_or_default();
                            match wire::decode_rx::<R>(
                                Direction::Request,
                                Some(&method),
                                &headers,
                                &message.payload,
                            ) {
                                Ok(parsed) => {
                                    if remember_reply_subject::<R>(&parsed, &message, &self.pending_replies, &self.scope)
                                        .await
                                    {
                                        return Some(parsed);
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(error = %error, subject = %message.subject, "Failed to decode MCP NATS message");
                                }
                            }
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, subject = %message.subject, "Failed to resolve MCP method from subject");
                        }
                    }
                }
            }
        }
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

fn map_transport_error(err: TransportError) -> NatsTransportError {
    match err {
        TransportError::Codec(source) => NatsTransportError::Codec(source),
        TransportError::Timeout { subject } => NatsTransportError::RequestTimedOut { subject },
        TransportError::Request { subject, error } => NatsTransportError::Request {
            subject,
            source: error.into(),
        },
        TransportError::Publish { subject, error } => NatsTransportError::Publish {
            subject,
            source: error.into(),
        },
        TransportError::PublishTimeout { subject } => NatsTransportError::PublishTimedOut { subject },
        TransportError::Flush { error } => NatsTransportError::Flush { source: error.into() },
        TransportError::UnexpectedResponse => NatsTransportError::Deserialize(
            <serde_json::Error as serde::de::Error>::custom("unexpected JSON-RPC response variant"),
        ),
    }
}

async fn reply_subject_for_response(
    request_id: &RequestId,
    pending_replies: &PendingReplies,
    scope: &TransportScope,
) -> Option<String> {
    let subject = pending_replies.lock().await.get(request_id).cloned()?;
    match scope {
        TransportScope::Legacy => Some(subject),
        TransportScope::Principal { caller, .. } => {
            PrincipalReplyInbox::confined_to(&subject, caller).then_some(subject)
        }
    }
}

async fn forget_reply_subject(request_id: &RequestId, pending_replies: &PendingReplies) {
    pending_replies.lock().await.remove(request_id);
}

async fn remember_reply_subject<R: ServiceRole>(
    item: &RxJsonRpcMessage<R>,
    message: &Message,
    pending_replies: &PendingReplies,
    scope: &TransportScope,
) -> bool {
    let JsonRpcMessage::Request(request) = item else {
        return true;
    };
    match scope {
        TransportScope::Legacy => {
            if let Some(reply) = &message.reply {
                pending_replies
                    .lock()
                    .await
                    .insert(request.id.clone(), reply.to_string());
            }
            true
        }
        TransportScope::Principal { caller, .. } => {
            let Some(reply) = &message.reply else {
                return false;
            };
            if !PrincipalReplyInbox::confined_to(reply.as_str(), caller) {
                return false;
            }
            pending_replies
                .lock()
                .await
                .insert(request.id.clone(), reply.to_string());
            true
        }
    }
}

fn subject_for_message<R: ServiceRole>(
    prefix: &McpPrefix,
    peer_id: &McpPeerId,
    scope: &TransportScope,
    item: &TxJsonRpcMessage<R>,
) -> Result<String, NatsTransportError> {
    let method = method_for_message::<R>(item)?;
    let role = if R::IS_CLIENT { McpRole::Server } else { McpRole::Client };
    match scope {
        TransportScope::Legacy => Ok(PeerSubject::for_method(prefix, role, peer_id, &method)?.to_string()),
        TransportScope::Principal { caller, .. } => {
            Ok(PrincipalPeerSubject::for_method(prefix, role, peer_id, caller, &method)?.to_string())
        }
    }
}

fn method_for_message<R: ServiceRole>(item: &TxJsonRpcMessage<R>) -> Result<String, NatsTransportError> {
    let value = serde_json::to_value(item).map_err(NatsTransportError::Serialize)?;
    value
        .get("method")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or(NatsTransportError::MissingMethod)
}

fn inbound_method(
    subject: &str,
    prefix: &McpPrefix,
    inbound_prefix: &str,
    scope: &TransportScope,
) -> Result<String, NatsTransportError> {
    match scope {
        TransportScope::Legacy => method_from_subject(subject, inbound_prefix),
        TransportScope::Principal {
            local_role,
            local_peer_id,
            caller,
        } => {
            let parsed = PrincipalPeerSubject::parse(prefix, subject)?;
            if parsed.role() != *local_role || parsed.peer_id() != local_peer_id || parsed.caller() != caller {
                return Err(NatsTransportError::PrincipalRouteMismatch);
            }
            Ok(parsed.method().to_owned())
        }
    }
}

fn method_from_subject(subject: &str, inbound_prefix: &str) -> Result<String, NatsTransportError> {
    let suffix = subject
        .strip_prefix(inbound_prefix)
        .ok_or_else(|| NatsTransportError::UnsupportedMethod {
            method: subject.to_string(),
        })?;
    Ok(method_from_suffix(suffix)?)
}

#[derive(Debug, thiserror::Error)]
pub enum NatsTransportError {
    #[error("JSON-RPC over NATS codec error")]
    Codec(#[from] jsonrpc_nats::CodecError),
    #[error("failed to subscribe to MCP NATS subject")]
    Subscribe { source: Box<dyn Error + Send + Sync> },
    #[error("failed to request MCP NATS subject {subject}")]
    Request {
        subject: String,
        source: Box<dyn Error + Send + Sync>,
    },
    #[error("timed out requesting MCP NATS subject {subject}")]
    RequestTimedOut { subject: String },
    #[error("failed to publish MCP NATS subject {subject}")]
    Publish {
        subject: String,
        source: Box<dyn Error + Send + Sync>,
    },
    #[error("timed out publishing MCP NATS subject {subject}")]
    PublishTimedOut { subject: String },
    #[error("failed to flush MCP NATS client")]
    Flush { source: Box<dyn Error + Send + Sync> },
    #[error("failed to serialize MCP JSON-RPC message")]
    Serialize(#[source] serde_json::Error),
    #[error("failed to deserialize MCP JSON-RPC message")]
    Deserialize(#[source] serde_json::Error),
    #[error("MCP JSON-RPC message is missing a method")]
    MissingMethod,
    #[error(transparent)]
    MethodMap(#[from] crate::nats::subjects::methods::MethodMapError),
    #[error(transparent)]
    PrincipalRoute(#[from] PrincipalPeerSubjectError),
    #[error("unsupported MCP method for NATS routing: {method}")]
    UnsupportedMethod { method: String },
    #[error("invalid encoded custom MCP method suffix: {suffix}")]
    InvalidCustomMethodSuffix { suffix: String },
    #[error("MCP NATS subject does not match the bound principal route")]
    PrincipalRouteMismatch,
    #[error("missing reply subject for MCP response")]
    MissingReplySubject,
    #[error("MCP NATS inbound queue is closed")]
    InboundClosed,
}

#[cfg(test)]
mod tests;
