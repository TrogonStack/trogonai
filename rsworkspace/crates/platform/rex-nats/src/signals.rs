//! Best-effort live signals on Core NATS.
//!
//! Signals never enter JetStream. Losing one cannot make a projection
//! incorrect; the durable event stream remains the correctness path.

use async_trait::async_trait;
use buffa::Message;
use bytes::Bytes;
use trogon_nats::PublishClient;
use trogonai_proto::rex::v1::{Heartbeat, ScreenInvalidated};

use crate::subjects::{HostAlias, SignalKind, SignalSubject};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignalError {
    #[error("signal publish failed: {0}")]
    Publish(String),
}

#[async_trait]
pub trait SignalPublisher: Send + Sync {
    async fn heartbeat(&self, host: &HostAlias, heartbeat: &Heartbeat) -> Result<(), SignalError>;
    async fn screen_invalidated(&self, host: &HostAlias, invalidated: &ScreenInvalidated) -> Result<(), SignalError>;
}

#[derive(Clone, Debug)]
pub struct CoreSignalPublisher<C> {
    client: C,
}

impl<C> CoreSignalPublisher<C> {
    pub const fn new(client: C) -> Self {
        Self { client }
    }
}

impl<C> CoreSignalPublisher<C>
where
    C: PublishClient,
{
    async fn publish<M: Message>(&self, host: &HostAlias, kind: SignalKind, message: &M) -> Result<(), SignalError> {
        let subject = SignalSubject::new(host.clone(), kind);
        let headers = trogon_nats::headers_with_trace_context();
        self.client
            .publish_with_headers(subject.to_string(), headers, Bytes::from(message.encode_to_vec()))
            .await
            .map_err(|error| SignalError::Publish(error.to_string()))
    }
}

#[async_trait]
impl<C> SignalPublisher for CoreSignalPublisher<C>
where
    C: PublishClient,
{
    async fn heartbeat(&self, host: &HostAlias, heartbeat: &Heartbeat) -> Result<(), SignalError> {
        self.publish(host, SignalKind::Heartbeat, heartbeat).await
    }

    async fn screen_invalidated(&self, host: &HostAlias, invalidated: &ScreenInvalidated) -> Result<(), SignalError> {
        self.publish(host, SignalKind::ScreenInvalidated, invalidated).await
    }
}

#[cfg(test)]
mod tests;
