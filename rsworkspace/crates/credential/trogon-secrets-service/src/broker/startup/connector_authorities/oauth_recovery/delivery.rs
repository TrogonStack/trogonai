use std::future::Future;
use std::time::{Duration, SystemTime};

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use async_nats::jetstream::stream::{ConsumerCreateStrictError, RawMessageError, Stream};
use async_nats::jetstream::{AckKind, Message};
use futures::StreamExt as _;
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::record_stream_message;
use trogon_decider_runtime::EventDecodeOutcome;
use trogon_secret_store::SecretStoreTokenSetGet;
use trogonai_proto::secrets::broker::custody::v1alpha1::{
    CredentialRefreshRef, CustodyOperationRef, custody_operation_event,
};

use super::{NativeOAuthRecovery, NativeOAuthRecoveryError, NativeOAuthRecoveryProgress};
use crate::CredentialEventDelivery;
use crate::broker::codec::CustodyOperationEventEnvelope;
use crate::broker::store::{CUSTODY_SUBJECT_PREFIX, custody_stream_id};
use crate::broker_material::TokenSetOpener;

const DURABLE: &str = "secrets-broker-oauth-recovery";
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const ACK_WAIT: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_ACK_PENDING: i64 = 256;

#[derive(Debug, thiserror::Error)]
pub enum NativeOAuthRecoveryDeliveryError {
    #[error("could not provision the durable OAuth refresh recovery consumer")]
    Consumer(#[source] ConsumerCreateStrictError),
    #[error("could not read OAuth refresh recovery deliveries")]
    Messages(#[source] async_nats::jetstream::consumer::StreamError),
    #[error("could not receive an OAuth refresh recovery delivery")]
    Delivery(#[source] pull::MessagesError),
    #[error("the OAuth refresh recovery delivery stream ended")]
    Ended,
    #[error("could not settle an OAuth refresh recovery delivery")]
    Settle(#[source] async_nats::Error),
}

struct RefreshLink {
    operation: CustodyOperationRef,
    refresh: Box<CredentialRefreshRef>,
}

#[derive(Debug, thiserror::Error)]
enum LinkReadError {
    #[error("the delivery does not match a stored Broker custody event")]
    Invalid,
    #[error("the stored Broker custody event could not be read")]
    Fetch(#[from] RawMessageError),
}

/// A native OAuth recovery worker with its durable delivery stream open.
pub struct NativeOAuthRecoveryWorker<S, O> {
    recovery: NativeOAuthRecovery<S, O>,
    messages: pull::Stream,
}

impl<S, O> NativeOAuthRecovery<S, O> {
    /// Validates recovery delivery before the Broker admits new work.
    pub async fn open_worker(self) -> Result<NativeOAuthRecoveryWorker<S, O>, NativeOAuthRecoveryDeliveryError> {
        let messages = open_deliveries(self.stores.custody.events_stream()).await?;
        Ok(NativeOAuthRecoveryWorker {
            recovery: self,
            messages,
        })
    }
}

impl<S, O> NativeOAuthRecoveryWorker<S, O>
where
    S: SecretStoreTokenSetGet,
    O: TokenSetOpener,
{
    /// Watches protected custody for linked refresh dispatches. A retry observes
    /// a fresh time for sender expiry and never redispatches the provider.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), NativeOAuthRecoveryDeliveryError> {
        let Self { recovery, messages } = self;
        let stream = recovery.stores.custody.events_stream();
        run(stream, messages, shutdown, |work| {
            let recovery = &recovery;
            async move {
                recovery
                    .recover_exact(&work.operation, &work.refresh, SystemTime::now())
                    .await
            }
        })
        .await
    }
}

fn consumer_config() -> pull::Config {
    pull::Config {
        durable_name: Some(DURABLE.to_owned()),
        filter_subject: format!("{CUSTODY_SUBJECT_PREFIX}.>"),
        deliver_policy: DeliverPolicy::All,
        ack_policy: AckPolicy::Explicit,
        ack_wait: ACK_WAIT,
        max_deliver: -1,
        max_ack_pending: MAX_ACK_PENDING,
        max_batch: 1,
        ..Default::default()
    }
}

async fn open_deliveries(stream: &Stream) -> Result<pull::Stream, NativeOAuthRecoveryDeliveryError> {
    use NativeOAuthRecoveryDeliveryError as Error;
    let consumer: PullConsumer = stream
        .create_consumer_strict(consumer_config())
        .await
        .map_err(Error::Consumer)?;
    consumer
        .stream()
        .max_messages_per_batch(1)
        .messages()
        .await
        .map_err(Error::Messages)
}

async fn run<F>(
    stream: &Stream,
    mut messages: pull::Stream,
    shutdown: CancellationToken,
    mut recover: impl FnMut(RefreshLink) -> F,
) -> Result<(), NativeOAuthRecoveryDeliveryError>
where
    F: Future<Output = Result<NativeOAuthRecoveryProgress, NativeOAuthRecoveryError>>,
{
    use NativeOAuthRecoveryDeliveryError as Error;
    loop {
        let message = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            next = messages.next() => next.ok_or(Error::Ended)?.map_err(Error::Delivery)?,
        };
        let ack = match tokio::time::timeout(RECOVERY_TIMEOUT, async {
            match read_link(stream, &message).await {
                Ok(Some(work)) => match recover(work).await {
                    Ok(NativeOAuthRecoveryProgress::Ignored | NativeOAuthRecoveryProgress::Settled(_)) => AckKind::Ack,
                    Ok(NativeOAuthRecoveryProgress::Pending) => AckKind::Nak(Some(RETRY_DELAY)),
                    Err(_) => {
                        tracing::warn!("OAuth refresh recovery is unavailable; retrying the link");
                        AckKind::Nak(Some(RETRY_DELAY))
                    }
                },
                Ok(None) => AckKind::Ack,
                Err(LinkReadError::Invalid) => {
                    tracing::error!("OAuth refresh recovery rejected an invalid custody delivery");
                    AckKind::Term
                }
                Err(LinkReadError::Fetch(_)) => AckKind::Nak(Some(RETRY_DELAY)),
            }
        })
        .await
        {
            Ok(ack) => ack,
            Err(_) => AckKind::Nak(Some(RETRY_DELAY)),
        };
        message.ack_with(ack).await.map_err(Error::Settle)?;
    }
}

async fn read_link(stream: &Stream, message: &Message) -> Result<Option<RefreshLink>, LinkReadError> {
    let delivery = message.stored().map_err(|_| LinkReadError::Invalid)?;
    if delivery.stream != stream.cached_info().config.name || delivery.message.sequence == 0 {
        return Err(LinkReadError::Invalid);
    }
    let raw = stream.get_raw_message(delivery.message.sequence).await?;
    if raw.sequence != delivery.message.sequence
        || raw.subject != delivery.message.subject
        || raw.payload != delivery.message.payload
        || raw.time != delivery.message.time
    {
        return Err(LinkReadError::Invalid);
    }
    let subject = raw.subject.clone();
    let stored = record_stream_message(raw, subject.as_str()).map_err(|_| LinkReadError::Invalid)?;
    let decoded = stored
        .decode::<CustodyOperationEventEnvelope>()
        .map_err(|_| LinkReadError::Invalid)?;
    let EventDecodeOutcome::Decoded(event) = decoded else {
        return Err(LinkReadError::Invalid);
    };
    let event = event.into_proto();
    let Some(custody_operation_event::Event::RefreshLinked(refresh)) = event.event else {
        return Ok(None);
    };
    let operation = event.operation.into_option().ok_or(LinkReadError::Invalid)?;
    let stream_id = custody_stream_id(&operation).map_err(|_| LinkReadError::Invalid)?;
    if subject.as_str() != format!("{CUSTODY_SUBJECT_PREFIX}.{stream_id}") {
        return Err(LinkReadError::Invalid);
    }
    Ok(Some(RefreshLink { operation, refresh }))
}

#[cfg(test)]
mod tests;
