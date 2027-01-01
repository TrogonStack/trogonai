use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_nats::{Client, Subscriber};
use futures::StreamExt as _;
use grpc_nats_micro::constants::DEFAULT_QUEUE_GROUP;
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};
use trogonai_credential_broker_proto::material::v1alpha1::{
    ProvisionStaticConnectionRequest, ProvisionStaticConnectionResponse, ReplaceStaticCredentialRequest,
    ReplaceStaticCredentialResponse,
};

use super::{
    STATIC_CREDENTIAL_CONTROL_SUBSCRIPTION, StaticControlError, StaticControlMethod, StaticControlWire,
    StaticCredentialControlService, StaticManagementCaller, StaticManagementRoute,
};
use crate::AdmissionLimit;
use crate::release_server::respond;

pub trait StaticControlHandler: Send + Sync + 'static {
    fn provision(
        &self,
        caller: StaticManagementCaller,
        request: ProvisionStaticConnectionRequest,
    ) -> impl Future<Output = Result<ProvisionStaticConnectionResponse, StaticControlError>> + Send;

    fn replace(
        &self,
        caller: StaticManagementCaller,
        request: ReplaceStaticCredentialRequest,
    ) -> impl Future<Output = Result<ReplaceStaticCredentialResponse, StaticControlError>> + Send;
}

impl<D> StaticControlHandler for StaticCredentialControlService<D>
where
    D: super::StaticControlDependencyProvider + Send + Sync + 'static,
{
    async fn provision(
        &self,
        caller: StaticManagementCaller,
        request: ProvisionStaticConnectionRequest,
    ) -> Result<ProvisionStaticConnectionResponse, StaticControlError> {
        self.provision_static_connection(caller, request).await
    }

    async fn replace(
        &self,
        caller: StaticManagementCaller,
        request: ReplaceStaticCredentialRequest,
    ) -> Result<ReplaceStaticCredentialResponse, StaticControlError> {
        self.replace_static_credential(caller, request).await
    }
}

/// Serves the protected static-control route in the platform account.
///
/// The server subscribes with wildcard tenant/service tokens only because the
/// NATS route is the authenticated source of those identities. It does not
/// inspect bodies for logging or tracing and it rejects the request before
/// protobuf decoding when it exceeds the hard wire bound.
pub struct StaticCredentialControlServer<S> {
    client: Client,
    service: Arc<S>,
    wire: Arc<StaticControlWire>,
    limit: Arc<Semaphore>,
    subscription: Subscriber,
}

impl<S> StaticCredentialControlServer<S>
where
    S: StaticControlHandler,
{
    pub async fn bind(
        client: Client,
        service: S,
        limit: AdmissionLimit,
    ) -> Result<Self, StaticCredentialControlServerError> {
        let subscription = client
            .queue_subscribe(STATIC_CREDENTIAL_CONTROL_SUBSCRIPTION, DEFAULT_QUEUE_GROUP.to_owned())
            .await
            .map_err(StaticCredentialControlServerError::Subscribe)?;
        client
            .flush()
            .await
            .map_err(StaticCredentialControlServerError::Flush)?;
        Ok(Self {
            client,
            service: Arc::new(service),
            wire: Arc::new(StaticControlWire::new()?),
            limit: Arc::new(Semaphore::new(limit.get())),
            subscription,
        })
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), StaticCredentialControlServerError> {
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
                break Err(StaticCredentialControlServerError::SubscriptionEnded);
            };
            let Ok(route) = StaticManagementRoute::parse(message.subject.as_str()) else {
                continue;
            };
            let Some(reply) = message.reply.clone() else {
                continue;
            };
            if route.scoped_reply(&reply).is_none() {
                continue;
            }
            if message.payload.len() > super::MAX_REQUEST_BYTES {
                respond(&self.client, &options, reply.clone(), &message, &Refusal::TooLarge).await;
                continue;
            }
            let Ok(permit) = Arc::clone(&self.limit).try_acquire_owned() else {
                respond(&self.client, &options, reply.clone(), &message, &Refusal::Busy).await;
                continue;
            };
            let client = self.client.clone();
            let service = Arc::clone(&self.service);
            let wire = Arc::clone(&self.wire);
            let options = Arc::clone(&options);
            tasks.spawn(async move {
                let _permit = permit;
                let answer = StaticControlAnswer {
                    route,
                    service: service.as_ref(),
                    wire: wire.as_ref(),
                };
                respond(&client, &options, reply, &message, &answer).await;
            });
        };
        drop(self.subscription);
        tasks.close();
        tasks.wait().await;
        result
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StaticCredentialControlServerError {
    #[error("invalid static credential control wire descriptor")]
    Wire(#[from] super::wire::StaticControlWireError),
    #[error("could not subscribe to static credential control")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm static credential control subscriptions")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("a static credential control subscription ended")]
    SubscriptionEnded,
}

struct StaticControlAnswer<'a, S> {
    route: StaticManagementRoute,
    service: &'a S,
    wire: &'a StaticControlWire,
}

impl<S> StaticControlAnswer<'_, S>
where
    S: StaticControlHandler,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        match self.route.method {
            StaticControlMethod::ProvisionStaticConnection => {
                let request = self.wire.decode_provision(request_bytes).map_err(static_fault)?;
                let response = self
                    .service
                    .provision(self.route.caller.clone(), request)
                    .await
                    .map_err(static_fault)?;
                content_type
                    .encode(&response)
                    .map_err(|_| ServiceFault::internal("static credential control reply did not encode"))
            }
            StaticControlMethod::ReplaceStaticCredential => {
                let request = self.wire.decode_replace(request_bytes).map_err(static_fault)?;
                let response = self
                    .service
                    .replace(self.route.caller.clone(), request)
                    .await
                    .map_err(static_fault)?;
                content_type
                    .encode(&response)
                    .map_err(|_| ServiceFault::internal("static credential control reply did not encode"))
            }
        }
    }
}

impl<S> EndpointHandler for StaticControlAnswer<'_, S>
where
    S: StaticControlHandler,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await })
    }
}

fn static_fault(error: StaticControlError) -> ServiceFault {
    match error {
        StaticControlError::Malformed => ServiceFault::invalid_argument("invalid static credential request"),
        StaticControlError::Denied => ServiceFault::invalid_argument("static credential request denied"),
        StaticControlError::Conflict => {
            ServiceFault::invalid_argument("static credential request conflicts with accepted intent")
        }
        StaticControlError::BasicStorageNotPinned => {
            ServiceFault::invalid_argument("Basic credential storage is not enabled")
        }
        StaticControlError::Unavailable => ServiceFault::internal("static credential custody unavailable"),
        StaticControlError::Internal => ServiceFault::internal("static credential custody failed"),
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
        _content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::TooLarge => Err(ServiceFault::invalid_argument(
                    "static credential control request is too large",
                )),
                Self::Busy => Err(ServiceFault::internal("static credential custody is busy")),
            }
        })
    }
}
