//! Waits until the server has registered a connection's subscriptions.
//!
//! [`async_nats::Client::flush`] only writes the client's buffer to the socket; it never asks the server anything. A
//! message another connection publishes right after it can reach the server before the server has read the SUB, and
//! is then lost. Measured on a shared Linux bench box (subscribe and flush, then publish from a second connection, 2000
//! rounds): 6 lost with the machine idle, 68 lost with 24 busy loops.

use std::time::Duration;

use async_nats::{Client, PublishError, SubscribeError};
use bytes::Bytes;
use futures::StreamExt;

/// How long [`confirm_subscribed`] waits for the server to answer.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

/// Why [`confirm_subscribed`] could not confirm the subscriptions.
#[derive(Debug, thiserror::Error)]
pub enum ConfirmSubscribedError {
    #[error("subscribing to the confirmation inbox failed")]
    Subscribe(#[source] SubscribeError),
    #[error("publishing to the confirmation inbox failed")]
    Publish(#[source] PublishError),
    #[error("the server did not answer the subscription confirmation within {CONFIRM_TIMEOUT:?}")]
    TimedOut,
    #[error("the confirmation subscription closed before the server answered")]
    Closed,
}

/// Returns once the server has processed every subscription `client` made before the call, so a message another
/// connection publishes afterwards is delivered to them.
///
/// The server reads one connection's commands in order. The call subscribes `client` to a private inbox and publishes
/// to it; hearing that message back means every earlier SUB on `client` is in place. Use it instead of
/// [`Client::flush`] wherever a test publishes from a different connection right after subscribing. It subscribes
/// to an `_INBOX.` subject, so a client whose permissions deny that cannot use it.
pub async fn confirm_subscribed(client: &Client) -> Result<(), ConfirmSubscribedError> {
    let inbox = client.new_inbox();
    let mut echoed = client
        .subscribe(inbox.clone())
        .await
        .map_err(ConfirmSubscribedError::Subscribe)?;
    client
        .publish(inbox, Bytes::new())
        .await
        .map_err(ConfirmSubscribedError::Publish)?;
    match tokio::time::timeout(CONFIRM_TIMEOUT, echoed.next()).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(ConfirmSubscribedError::Closed),
        Err(_) => Err(ConfirmSubscribedError::TimedOut),
    }
}
