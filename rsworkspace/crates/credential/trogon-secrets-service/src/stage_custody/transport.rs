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
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::DottedNatsToken;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};
use trogonai_secrets_exchange_proto::v1alpha1::{
    CloseStageResponse, GetStagedTokenBundleResponse, PromoteTokenBundleResponse, ProtectStagePromotionResponse,
};

use super::error::StageError;
use super::ports::{StageAuthority, StageCaller, StageMaterial, StageMethod};
use super::service::StageCustodyService;
use super::wire::{StageAnswer, resolve_failure};
use super::{
    CLOSE_STAGE_SUBSCRIPTION, GET_STAGED_SUBSCRIPTION, PROMOTE_STAGE_SUBSCRIPTION, PROTECT_STAGE_SUBSCRIPTION,
};
use crate::AdmissionLimit;
use crate::release_server::respond;

/// Serves the four staged exchange operations in the platform account.
///
/// The caller is the registered connections service. The service uses only
/// the caller-scoped inbox for replies; it never binds an audit RPC.
pub struct StageServer<S, A, M> {
    client: Client,
    service: Arc<StageCustodyService<S, A, M>>,
    limit: Arc<Semaphore>,
    subscriptions: Vec<(StageMethod, Subscriber)>,
}

impl<S, A, M> StageServer<S, A, M>
where
    S: StreamRead<str> + StreamAppend<str> + 'static,
    A: StageAuthority + 'static,
    M: StageMaterial + 'static,
{
    /// Joins the protected staged subjects with the supplied authority.
    pub async fn bind(
        client: Client,
        service: StageCustodyService<S, A, M>,
        limit: AdmissionLimit,
    ) -> Result<Self, StageServerError> {
        let mut subscriptions = Vec::new();
        for method in StageMethod::ALL {
            let subscriber = client
                .queue_subscribe(subscription(method), DEFAULT_QUEUE_GROUP.to_owned())
                .await
                .map_err(StageServerError::Subscribe)?;
            subscriptions.push((method, subscriber));
        }
        client.flush().await.map_err(StageServerError::Flush)?;
        Ok(Self {
            client,
            service: Arc::new(service),
            limit: Arc::new(Semaphore::new(limit.get())),
            subscriptions,
        })
    }

    /// Runs until cancelled and drains admitted requests before returning.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), StageServerError> {
        let tasks = TaskTracker::new();
        let options = Arc::new(ServiceOptions {
            content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        });
        let streams = self
            .subscriptions
            .drain(..)
            .map(|(method, subscriber)| subscriber.map(move |message| (method, message)));
        let mut messages = futures::stream::select_all(streams);
        let result = loop {
            let (method, message) = tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                message = messages.next() => match message {
                    Some(message) => message,
                    None => break Err(StageServerError::SubscriptionEnded),
                },
            };
            let Some(reply) = scoped_reply(method, &message) else {
                continue;
            };
            if message.payload.len() > MAX_REQUEST_BYTES {
                respond(&self.client, &options, reply, &message, &Refusal::TooLarge(method)).await;
                continue;
            }
            let Ok(permit) = Arc::clone(&self.limit).try_acquire_owned() else {
                respond(&self.client, &options, reply, &message, &Refusal::Busy(method)).await;
                continue;
            };
            let client = self.client.clone();
            let service = Arc::clone(&self.service);
            let options = Arc::clone(&options);
            tasks.spawn(async move {
                let _permit = permit;
                let handler = StageAnswer::new(message.subject.as_str(), service.as_ref());
                respond(&client, &options, reply, &message, &handler).await;
            });
        };
        drop(messages);
        tasks.close();
        tasks.wait().await;
        result
    }
}

fn subscription(method: StageMethod) -> &'static str {
    match method {
        StageMethod::GetStagedTokenBundle => GET_STAGED_SUBSCRIPTION,
        StageMethod::ProtectStagePromotion => PROTECT_STAGE_SUBSCRIPTION,
        StageMethod::PromoteTokenBundle => PROMOTE_STAGE_SUBSCRIPTION,
        StageMethod::CloseStage => CLOSE_STAGE_SUBSCRIPTION,
    }
}

fn scoped_reply(method: StageMethod, message: &Message) -> Option<Subject> {
    let caller = StageCaller::from_subject(message.subject.as_str(), method).ok()?;
    let reply = message.reply.as_ref()?;
    let prefix = format!("_INBOX.{}.service.{}.", caller.tenant(), caller.service());
    DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
    Some(reply.clone())
}

#[derive(Debug, thiserror::Error)]
pub enum StageServerError {
    #[error("could not subscribe to the staged exchange")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the staged exchange subscriptions")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("a staged exchange subscription ended")]
    SubscriptionEnded,
}

enum Refusal {
    TooLarge(StageMethod),
    Busy(StageMethod),
}

impl EndpointHandler for Refusal {
    fn handle<'a>(
        &'a self,
        _request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let (method, error) = match self {
                Self::TooLarge(method) => (*method, StageError::Invalid("request is too large".to_owned())),
                Self::Busy(method) => (*method, StageError::Throttled),
            };
            let failure = Box::new(resolve_failure(&error));
            match method {
                StageMethod::GetStagedTokenBundle => content_type.encode(&GetStagedTokenBundleResponse {
                    result: Some(
                        trogonai_secrets_exchange_proto::v1alpha1::get_staged_token_bundle_response::Result::Failure(
                            failure,
                        ),
                    ),
                }),
                StageMethod::ProtectStagePromotion => content_type.encode(&ProtectStagePromotionResponse {
                    result: Some(
                        trogonai_secrets_exchange_proto::v1alpha1::protect_stage_promotion_response::Result::Failure(
                            failure,
                        ),
                    ),
                }),
                StageMethod::PromoteTokenBundle => content_type.encode(&PromoteTokenBundleResponse {
                    result: Some(
                        trogonai_secrets_exchange_proto::v1alpha1::promote_token_bundle_response::Result::Failure(
                            failure,
                        ),
                    ),
                }),
                StageMethod::CloseStage => content_type.encode(&CloseStageResponse {
                    result: Some(
                        trogonai_secrets_exchange_proto::v1alpha1::close_stage_response::Result::Failure(failure),
                    ),
                }),
            }
            .map_err(|error| ServiceFault::internal(format!("staged exchange refusal did not encode: {error}")))
        })
    }
}

mod constants;
use constants::MAX_REQUEST_BYTES;
