use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_nats::jetstream;
use async_nats::{Client, Message, Subject, Subscriber};
use futures::StreamExt as _;
use grpc_nats_micro::constants::DEFAULT_QUEUE_GROUP;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use trogon_nats::DottedNatsToken;
use trogon_std::EpochClock;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};

use crate::release_server::respond;
use crate::{AdmissionLimit, Sealer};

use super::wire::{CapsuleConsumeReply, CapsuleOpenReply};
use super::{
    CAPSULE_CONSUME_SUBSCRIPTION, CAPSULE_OPEN_SUBSCRIPTION, CapsuleAdmission, CapsuleCaller, CapsuleConsumeAnswer,
    CapsuleCustody, CapsuleError, CapsuleOpenAnswer, CapsuleStore, JetStreamCapsuleStore, JetStreamCapsuleStoreError,
};

/// Serves capsule calls in the platform NATS account. Publish permissions
/// must pin each caller's tenant and service tokens. The service only uses
/// replies scoped to that same caller.
pub struct CapsuleServer<S, A, X, K> {
    client: Client,
    custody: Arc<CapsuleCustody<S, A, X, K>>,
    limit: Arc<Semaphore>,
    open: Subscriber,
    consume: Subscriber,
}

impl<S, A, X, K> CapsuleServer<S, A, X, K>
where
    S: CapsuleStore,
    A: CapsuleAdmission,
    X: Sealer + 'static,
    K: EpochClock + 'static,
{
    /// Joins the protected subjects with the supplied capsule authority.
    pub async fn bind(
        client: Client,
        custody: CapsuleCustody<S, A, X, K>,
        limit: AdmissionLimit,
    ) -> Result<Self, CapsuleServerError> {
        let open = client
            .queue_subscribe(CAPSULE_OPEN_SUBSCRIPTION, DEFAULT_QUEUE_GROUP.to_owned())
            .await
            .map_err(CapsuleServerError::Subscribe)?;
        let consume = client
            .queue_subscribe(CAPSULE_CONSUME_SUBSCRIPTION, DEFAULT_QUEUE_GROUP.to_owned())
            .await
            .map_err(CapsuleServerError::Subscribe)?;
        client.flush().await.map_err(CapsuleServerError::Flush)?;
        tracing::info!(
            open_subject = CAPSULE_OPEN_SUBSCRIPTION,
            consume_subject = CAPSULE_CONSUME_SUBSCRIPTION,
            queue_group = DEFAULT_QUEUE_GROUP,
            "capsule exchange joined its queue group"
        );
        Ok(Self {
            client,
            custody: Arc::new(custody),
            limit: Arc::new(Semaphore::new(limit.get())),
            open,
            consume,
        })
    }

    /// Shares the bound capsule custody with the in-process code exchanger.
    pub fn shared_custody(&self) -> Arc<CapsuleCustody<S, A, X, K>> {
        Arc::clone(&self.custody)
    }

    /// Runs until cancelled and drains admitted requests before returning.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), CapsuleServerError> {
        let tasks = TaskTracker::new();
        let options = Arc::new(ServiceOptions {
            content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        });
        let result = loop {
            let (verb, message) = tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                message = self.open.next() => (Verb::Open, message),
                message = self.consume.next() => (Verb::Consume, message),
            };
            let Some(message) = message else {
                break Err(CapsuleServerError::SubscriptionEnded);
            };
            let Some(reply) = verb.scoped_reply(&message) else {
                tracing::warn!(
                    subject = %message.subject,
                    "capsule call reply is outside the caller's scoped inbox; dropped"
                );
                continue;
            };
            if message.payload.len() > MAX_REQUEST_BYTES {
                respond(&self.client, &options, reply, &message, &Refusal::TooLarge).await;
                continue;
            }
            let Ok(permit) = Arc::clone(&self.limit).try_acquire_owned() else {
                respond(&self.client, &options, reply, &message, &Refusal::Busy(verb)).await;
                continue;
            };
            let client = self.client.clone();
            let custody = Arc::clone(&self.custody);
            let options = Arc::clone(&options);
            tasks.spawn(async move {
                let _permit = permit;
                let subject = message.subject.as_str();
                match verb {
                    Verb::Open => {
                        let handler = CapsuleOpenAnswer::new(subject, custody.as_ref());
                        respond(&client, &options, reply, &message, &handler).await;
                    }
                    Verb::Consume => {
                        let handler = CapsuleConsumeAnswer::new(subject, custody.as_ref());
                        respond(&client, &options, reply, &message, &handler).await;
                    }
                }
            });
        };
        drop(self.open);
        drop(self.consume);
        tasks.close();
        tasks.wait().await;
        result
    }
}

impl<A, X, K> CapsuleServer<JetStreamCapsuleStore, A, X, K>
where
    A: CapsuleAdmission,
    X: Sealer + 'static,
    K: EpochClock + 'static,
{
    /// Opens the operator-managed capsule bucket and joins the protected
    /// exchange subjects with the supplied capsule authority. `context` must
    /// belong to `client`, `cipher` must be derived from the same service
    /// xkey seed as `sealer`, and `admission` must be the exact caller
    /// registry, never a permissive default.
    pub async fn bind_protected(
        client: Client,
        context: &jetstream::Context,
        admission: A,
        cipher: super::CapsuleCipher,
        sealer: X,
        clock: K,
        limit: AdmissionLimit,
    ) -> Result<Self, CapsuleServerError> {
        let store = JetStreamCapsuleStore::open(context).await?;
        let custody = CapsuleCustody::new(store, admission, cipher, sealer, clock);
        Self::bind(client, custody, limit).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CapsuleServerError {
    #[error("could not subscribe to the capsule exchange")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the capsule exchange subscriptions")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("could not open the protected capsule store")]
    Store(#[from] JetStreamCapsuleStoreError),
    #[error("a capsule exchange subscription ended")]
    SubscriptionEnded,
}

#[derive(Clone, Copy)]
enum Verb {
    Open,
    Consume,
}

impl Verb {
    fn scoped_reply(self, message: &Message) -> Option<Subject> {
        let subject = message.subject.as_str();
        let caller = match self {
            Self::Open => CapsuleCaller::from_open_subject(subject),
            Self::Consume => CapsuleCaller::from_consume_subject(subject),
        }
        .ok()?;
        let reply = message.reply.as_ref()?;
        let prefix = format!("_INBOX.{}.service.{}.", caller.tenant(), caller.service());
        DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
        Some(reply.clone())
    }
}

enum Refusal {
    TooLarge,
    Busy(Verb),
}

impl EndpointHandler for Refusal {
    fn handle<'a>(
        &'a self,
        _request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::TooLarge => Err(ServiceFault::invalid_argument("capsule request is too large")),
                Self::Busy(Verb::Open) => CapsuleOpenReply::of(Err(CapsuleError::Unavailable)).encode(content_type),
                Self::Busy(Verb::Consume) => {
                    CapsuleConsumeReply::of(Err(CapsuleError::Unavailable)).encode(content_type)
                }
            }
        })
    }
}

mod constants;
use constants::MAX_REQUEST_BYTES;
