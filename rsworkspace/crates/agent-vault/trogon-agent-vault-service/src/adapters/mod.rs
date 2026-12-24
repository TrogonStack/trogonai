//! Production adapters for the processor ports.
//!
//! - [`stripe`]: card capture and payment over a Stripe-compatible HTTP API.
//! - [`trusted_fill`]: trusted fill over NATS request-reply to a worker.
//! - [`sandbox_binding`]: sandbox binding over NATS request-reply to the
//!   sandbox side.

use std::time::Duration;

pub mod sandbox_binding;
pub mod stripe;
pub mod trusted_fill;

use buffa::Message;
use bytes::Bytes;
use trogon_nats::RequestClient;

pub use crate::constants::DEFAULT_REPLY_TIMEOUT;

/// Sends one protobuf request and decodes the protobuf reply. `None` covers
/// every transport failure: no responder, a timeout, an undecodable reply.
async fn request_reply<C: RequestClient, Req: Message, Rep: Message>(
    client: &C,
    subject: &str,
    timeout: Duration,
    request: &Req,
) -> Option<Rep> {
    let payload = Bytes::from(request.encode_to_vec());
    let reply = tokio::time::timeout(
        timeout,
        client.request_with_headers_and_timeout(subject.to_owned(), async_nats::HeaderMap::new(), payload, timeout),
    )
    .await
    .ok()?
    .ok()?;
    Rep::decode_from_slice(&reply.payload).ok()
}
