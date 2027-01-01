use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_nats::{Client, Message, Subject, Subscriber};
use futures::StreamExt as _;
use grpc_nats_micro::constants::DEFAULT_QUEUE_GROUP;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use trogon_nats::DottedNatsToken;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};

use crate::AdmissionLimit;
use crate::release_server::respond;

use super::admission::ExchangeCaller;
use super::custody::{AuthorizationCodeCustody, ExchangeFailure};
use super::ports::{
    AuthorizationCodeEffect, AuthorizationCodeStage, ExchangeJournal, ExchangeStateBinder, PkceCapsuleConsumer,
    SealedAuthorizationCodeOpener, SealedVerifierOpener,
};
use super::wire::{
    EXCHANGE_AUTHORIZATION_CODE_SUBSCRIPTION, ExchangeAuthorizationCodeAnswer, ExchangeAuthorizationCodeReply,
};

/// Serves `SecretExchangeService.ExchangeAuthorizationCode` for the
/// registered connections service. Replies are accepted only on the caller's
/// service-scoped inbox.
#[allow(clippy::type_complexity)]
pub struct AuthorizationCodeExchangeServer<A, J, C, O, V, B, E, S> {
    client: Client,
    custody: Arc<AuthorizationCodeCustody<A, J, C, O, V, B, E, S>>,
    limit: Arc<Semaphore>,
    subscription: Subscriber,
}

impl<A, J, C, O, V, B, E, S> AuthorizationCodeExchangeServer<A, J, C, O, V, B, E, S>
where
    A: super::admission::AuthorizationCodeAdmission + 'static,
    J: ExchangeJournal + 'static,
    C: PkceCapsuleConsumer + 'static,
    O: SealedAuthorizationCodeOpener + 'static,
    V: SealedVerifierOpener + 'static,
    B: ExchangeStateBinder + 'static,
    E: AuthorizationCodeEffect + 'static,
    S: AuthorizationCodeStage + 'static,
{
    pub async fn bind(
        client: Client,
        custody: AuthorizationCodeCustody<A, J, C, O, V, B, E, S>,
        limit: AdmissionLimit,
    ) -> Result<Self, AuthorizationCodeExchangeServerError> {
        let subscription = client
            .queue_subscribe(EXCHANGE_AUTHORIZATION_CODE_SUBSCRIPTION, DEFAULT_QUEUE_GROUP.to_owned())
            .await
            .map_err(AuthorizationCodeExchangeServerError::Subscribe)?;
        client
            .flush()
            .await
            .map_err(AuthorizationCodeExchangeServerError::Flush)?;
        Ok(Self {
            client,
            custody: Arc::new(custody),
            limit: Arc::new(Semaphore::new(limit.get())),
            subscription,
        })
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), AuthorizationCodeExchangeServerError> {
        let tasks = TaskTracker::new();
        let options = Arc::new(ServiceOptions {
            content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        });
        let result = loop {
            let message = tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                message = self.subscription.next() => message,
            };
            let Some(message) = message else {
                break Err(AuthorizationCodeExchangeServerError::SubscriptionEnded);
            };
            let Some(reply) = scoped_reply(&message) else {
                continue;
            };
            if message.payload.len() > MAX_REQUEST_BYTES {
                respond(&self.client, &options, reply, &message, &Refusal::TooLarge).await;
                continue;
            }
            let Ok(permit) = Arc::clone(&self.limit).try_acquire_owned() else {
                respond(&self.client, &options, reply, &message, &Refusal::Busy).await;
                continue;
            };
            let client = self.client.clone();
            let custody = Arc::clone(&self.custody);
            let options = Arc::clone(&options);
            tasks.spawn(async move {
                let _permit = permit;
                let handler = ExchangeAuthorizationCodeAnswer::new(message.subject.as_str(), custody.as_ref());
                respond(&client, &options, reply, &message, &handler).await;
            });
        };
        drop(self.subscription);
        tasks.close();
        tasks.wait().await;
        result
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AuthorizationCodeExchangeServerError {
    #[error("could not subscribe to the authorization-code exchange")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the authorization-code exchange subscription")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("the authorization-code exchange subscription ended")]
    SubscriptionEnded,
}

fn scoped_reply(message: &Message) -> Option<Subject> {
    let caller = ExchangeCaller::from_subject(message.subject.as_str()).ok()?;
    let reply = message.reply.as_ref()?;
    let prefix = format!("_INBOX.{}.service.{}.", caller.tenant(), caller.service());
    DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
    Some(reply.clone())
}

enum Refusal {
    TooLarge,
    Busy,
}

impl EndpointHandler for Refusal {
    fn handle<'a>(
        &'a self,
        _request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::TooLarge => Err(ServiceFault::invalid_argument(
                    "authorization-code exchange request is too large",
                )),
                Self::Busy => {
                    ExchangeAuthorizationCodeReply::of(Err(ExchangeFailure::unavailable())).encode(content_type)
                }
            }
        })
    }
}

mod constants;
use constants::MAX_REQUEST_BYTES;
