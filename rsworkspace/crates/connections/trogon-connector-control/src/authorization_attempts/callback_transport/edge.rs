use std::time::Duration;

use async_nats::HeaderMap;
use buffa::Message as _;
use bytes::Bytes;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::constants::HEADER_CONTENT_TYPE;
use grpc_nats_micro::status_codec::decode_reply;
use trogonai_proto::connections::authorization_attempts::v1alpha1 as attempts_v1;

use crate::authorization_attempts::callback_gateway::{CallbackIngressReply, VerifiedGatewaySession, XkeyRegistration};

use super::keys::{CallbackReceiverKeyPin, GatewayCallbackXkey};
use super::route::CallbackHandoffRoute;
use super::wire::{
    self, MAX_DELIVER_CALLBACK_REQUEST_BYTES, MAX_DELIVER_CALLBACK_RESPONSE_BYTES, MAX_HANDOFF_COOKIE_HEADER_BYTES,
    MAX_HANDOFF_QUERY_BYTES, MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES,
};

pub const DEFAULT_CALLBACK_HANDOFF_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackEdgeError {
    #[error("verified session tenant does not match the configured callback route")]
    TenantMismatch,
    #[error("callback gateway xkey is not registered")]
    SenderNotRegistered,
    #[error("callback handoff request is invalid")]
    InvalidRequest,
    #[error("callback handoff request could not be sealed")]
    Seal,
    #[error("callback handoff is unavailable")]
    Unavailable,
    #[error("callback handoff returned an invalid response")]
    InvalidResponse,
    #[error("callback handoff response could not be opened")]
    Open,
}

/// Trusted console-edge client for the sealed callback handoff.
///
/// The caller supplies the already verified platform session, the raw Cookie
/// header and the raw query. The edge never accepts a principal, tenant or
/// destination from callback query input.
#[derive(Clone)]
pub struct TrustedCallbackEdge<R> {
    client: async_nats::Client,
    route: CallbackHandoffRoute,
    sender: GatewayCallbackXkey,
    receiver: CallbackReceiverKeyPin,
    registration: R,
    timeout: Duration,
}

impl<R> TrustedCallbackEdge<R>
where
    R: XkeyRegistration + Send + Sync,
{
    pub fn new(
        client: async_nats::Client,
        route: CallbackHandoffRoute,
        sender: GatewayCallbackXkey,
        receiver: CallbackReceiverKeyPin,
        registration: R,
    ) -> Self {
        Self {
            client,
            route,
            sender,
            receiver,
            registration,
            timeout: DEFAULT_CALLBACK_HANDOFF_TIMEOUT,
        }
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Delivers one callback. Local malformed/anonymous inputs are answered
    /// neutrally without a NATS request; transport and receiver failures are
    /// errors so the HTTP edge can apply its own fixed failure response.
    pub async fn deliver(
        &self,
        session: VerifiedGatewaySession,
        cookie_header: Option<String>,
        raw_query: impl Into<String>,
    ) -> Result<CallbackIngressReply, CallbackEdgeError> {
        if session.tenant_account_id() != self.route.tenant().as_str() {
            return Err(CallbackEdgeError::TenantMismatch);
        }
        let raw_query = raw_query.into();
        if raw_query.is_empty() || raw_query.len() > MAX_HANDOFF_QUERY_BYTES || raw_query.chars().any(char::is_control)
        {
            return Ok(CallbackIngressReply::Neutral);
        }
        let Some(cookie_header) = cookie_header.filter(|header| {
            !header.is_empty()
                && header.len() <= MAX_HANDOFF_COOKIE_HEADER_BYTES
                && !header.chars().any(char::is_control)
        }) else {
            return Ok(CallbackIngressReply::Neutral);
        };

        let request = attempts_v1::CallbackHandoffRequest {
            tenant_account_id: session.tenant_account_id().to_owned(),
            principal_id: session.principal_id().to_owned(),
            raw_query,
            cookie_header,
        };
        self.registration
            .require_registered(&self.sender.public_key())
            .await
            .map_err(|_| CallbackEdgeError::SenderNotRegistered)?;
        let sealed = wire::seal_request(&request, &self.sender, &self.receiver).map_err(|_| CallbackEdgeError::Seal)?;
        let payload = attempts_v1::DeliverCallbackRequest {
            xkey_sealed_request: sealed,
        }
        .encode_to_vec();
        if payload.len() > MAX_DELIVER_CALLBACK_REQUEST_BYTES {
            return Err(CallbackEdgeError::InvalidRequest);
        }
        let response = self.request(payload).await?;
        if response.xkey_sealed_reply.is_empty()
            || response.xkey_sealed_reply.len() > MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES
        {
            return Err(CallbackEdgeError::InvalidResponse);
        }
        wire::open_reply(&response.xkey_sealed_reply, &self.sender, &self.receiver).map_err(|_| CallbackEdgeError::Open)
    }

    async fn request(&self, payload: Vec<u8>) -> Result<attempts_v1::DeliverCallbackResponse, CallbackEdgeError> {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
        let response = tokio::time::timeout(
            self.timeout,
            self.client
                .request_with_headers(self.route.subject(), headers, Bytes::from(payload)),
        )
        .await
        .map_err(|_| CallbackEdgeError::Unavailable)?
        .map_err(|_| CallbackEdgeError::Unavailable)?;
        if response.payload.len() > MAX_DELIVER_CALLBACK_RESPONSE_BYTES {
            return Err(CallbackEdgeError::InvalidResponse);
        }
        decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf)
            .map_err(|_| CallbackEdgeError::InvalidResponse)
    }
}

impl<R> std::fmt::Debug for TrustedCallbackEdge<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrustedCallbackEdge")
            .field("route", &self.route)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timeout", &self.timeout)
            .finish()
    }
}
