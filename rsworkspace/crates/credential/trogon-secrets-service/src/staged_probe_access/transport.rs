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
use trogonai_secrets_exchange_proto::v1alpha1::{ResolveForTrustedUseResponse, resolve_for_trusted_use_response};

use super::{
    MAX_STAGED_PROBE_REQUEST_BYTES, StagedProbeAccessError, StagedProbeAccessService, StagedProbeAuthority,
    StagedProbeCaller, StagedProbeMaterial, StagedProbeStageSource, StagedProbeWire, StagedProbeWireError,
};
use crate::AdmissionLimit;
use crate::release_server::respond;

/// The identity-probe worker's `ResolveForTrustedUse` subject.
///
/// Core NATS request/reply only. No stream or bucket captures these messages.
pub const RESOLVE_FOR_TRUSTED_USE_SUBSCRIPTION: &str =
    "*.secrets.v1.service.*.SecretExchangeService.ResolveForTrustedUse";

/// Serves the attempt-scoped identity-probe resolve in the platform account.
///
/// The caller is the registered probe worker. Replies go only to its
/// caller-scoped inbox; the service never binds an audit RPC.
pub struct StagedProbeServer<A, T, M, S, C> {
    client: Client,
    service: Arc<StagedProbeAccessService<A, T, M, S, C>>,
    wire: Arc<StagedProbeWire>,
    limit: Arc<Semaphore>,
    subscription: Subscriber,
}

impl<A, T, M, S, C> StagedProbeServer<A, T, M, S, C>
where
    A: StagedProbeAuthority + 'static,
    T: StagedProbeStageSource + 'static,
    M: StagedProbeMaterial + 'static,
    S: crate::Sealer + 'static,
    C: trogon_std::time::EpochClock + 'static,
{
    pub async fn bind(
        client: Client,
        service: StagedProbeAccessService<A, T, M, S, C>,
        limit: AdmissionLimit,
    ) -> Result<Self, StagedProbeServerError> {
        let wire = StagedProbeWire::new()?;
        let subscription = client
            .queue_subscribe(
                RESOLVE_FOR_TRUSTED_USE_SUBSCRIPTION.to_owned(),
                DEFAULT_QUEUE_GROUP.to_owned(),
            )
            .await
            .map_err(StagedProbeServerError::Subscribe)?;
        client.flush().await.map_err(StagedProbeServerError::Flush)?;
        Ok(Self {
            client,
            service: Arc::new(service),
            wire: Arc::new(wire),
            limit: Arc::new(Semaphore::new(limit.get())),
            subscription,
        })
    }

    /// Runs until cancelled and drains admitted requests before returning.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), StagedProbeServerError> {
        let tasks = TaskTracker::new();
        let options = Arc::new(ServiceOptions {
            content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        });
        let result = loop {
            let message = tokio::select! {
                () = shutdown.cancelled() => break Ok(()),
                message = self.subscription.next() => match message {
                    Some(message) => message,
                    None => break Err(StagedProbeServerError::SubscriptionEnded),
                },
            };
            let Some(reply) = scoped_reply(&message) else {
                continue;
            };
            if message.payload.len() > MAX_STAGED_PROBE_REQUEST_BYTES {
                respond(&self.client, &options, reply, &message, &Refusal::TooLarge).await;
                continue;
            }
            let Ok(permit) = Arc::clone(&self.limit).try_acquire_owned() else {
                respond(&self.client, &options, reply, &message, &Refusal::Busy).await;
                continue;
            };
            let client = self.client.clone();
            let service = Arc::clone(&self.service);
            let wire = Arc::clone(&self.wire);
            let options = Arc::clone(&options);
            tasks.spawn(async move {
                let _permit = permit;
                let handler = Answer {
                    subject: message.subject.as_str(),
                    service: service.as_ref(),
                    wire: wire.as_ref(),
                };
                respond(&client, &options, reply, &message, &handler).await;
            });
        };
        tasks.close();
        tasks.wait().await;
        result
    }
}

fn scoped_reply(message: &Message) -> Option<Subject> {
    let caller = StagedProbeCaller::from_subject(message.subject.as_str()).ok()?;
    let reply = message.reply.as_ref()?;
    let prefix = format!("_INBOX.{}.service.{}.", caller.tenant(), caller.service());
    DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
    Some(reply.clone())
}

#[derive(Debug, thiserror::Error)]
pub enum StagedProbeServerError {
    #[error("could not subscribe to the identity-probe resolve")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the identity-probe resolve subscription")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("the identity-probe resolve subscription ended")]
    SubscriptionEnded,
    #[error(transparent)]
    Wire(#[from] StagedProbeWireError),
}

struct Answer<'a, A, T, M, S, C> {
    subject: &'a str,
    service: &'a StagedProbeAccessService<A, T, M, S, C>,
    wire: &'a StagedProbeWire,
}

impl<A, T, M, S, C> Answer<'_, A, T, M, S, C>
where
    A: StagedProbeAuthority,
    T: StagedProbeStageSource,
    M: StagedProbeMaterial,
    S: crate::Sealer,
    C: trogon_std::time::EpochClock,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let caller = StagedProbeCaller::from_subject(self.subject).ok();
        let result = match caller {
            Some(caller) => match self.wire.decode_request(request_bytes) {
                Ok(request) => self.service.resolve(&caller, request).await,
                Err(_) => Err(StagedProbeAccessError::Denied),
            },
            None => Err(StagedProbeAccessError::Denied),
        };
        let result = match result {
            Ok(access) => resolve_for_trusted_use_response::Result::Access(Box::new(access)),
            Err(error) => resolve_for_trusted_use_response::Result::Failure(Box::new(error.failure())),
        };
        content_type
            .encode(&ResolveForTrustedUseResponse { result: Some(result) })
            .map_err(|error| ServiceFault::internal(format!("resolve reply did not encode: {error}")))
    }
}

impl<A, T, M, S, C> EndpointHandler for Answer<'_, A, T, M, S, C>
where
    A: StagedProbeAuthority,
    T: StagedProbeStageSource,
    M: StagedProbeMaterial,
    S: crate::Sealer,
    C: trogon_std::time::EpochClock,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await })
    }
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
            let error = match self {
                Self::TooLarge => StagedProbeAccessError::Denied,
                Self::Busy => StagedProbeAccessError::Throttled,
            };
            content_type
                .encode(&ResolveForTrustedUseResponse {
                    result: Some(resolve_for_trusted_use_response::Result::Failure(Box::new(
                        error.failure(),
                    ))),
                })
                .map_err(|error| ServiceFault::internal(format!("resolve refusal did not encode: {error}")))
        })
    }
}
