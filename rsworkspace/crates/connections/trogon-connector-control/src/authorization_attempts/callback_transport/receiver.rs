use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_nats::{Client, Message, Subject, Subscriber};
use buffa::Message as _;
use futures::StreamExt as _;
use grpc_nats_micro::constants::{DEFAULT_QUEUE_GROUP, HEADER_CONTENT_TYPE};
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault, answer};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;

use crate::authorization_attempts::callback_gateway::{
    AttemptProjectDirectory, CallbackIngress, CallbackIngressReply, CallbackStateAuthority, GatewayCallbackRequest,
    VerifiedGatewaySession,
};

use super::keys::{CallbackCallerRegistry, CallbackReceiverXkey, RegisteredCallbackCaller};
use super::route::{CALLBACK_HANDOFF_SUBSCRIPTION, CallbackHandoffSubject, scoped_reply_subject};
use super::wire::{self, MAX_DELIVER_CALLBACK_REQUEST_BYTES};

/// The receiver's dispatch port. The production implementation is
/// [`CallbackIngress`], so state verification, attempt routing, browser and
/// initiator binding checks, the single-use claim, and the write-ahead exchange
/// stay in the completed callback path.
pub trait CallbackHandoffHandler: Send + Sync {
    fn deliver(&self, request: GatewayCallbackRequest) -> impl Future<Output = Option<CallbackIngressReply>> + Send;
}

impl<A, D> CallbackHandoffHandler for CallbackIngress<A, D>
where
    A: CallbackStateAuthority + Send + Sync,
    D: AttemptProjectDirectory + Send + Sync,
{
    async fn deliver(&self, request: GatewayCallbackRequest) -> Option<CallbackIngressReply> {
        CallbackIngress::handle(self, request).await.ok()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CallbackHandoffServerError {
    #[error("callback handoff capacity must be greater than zero")]
    Capacity,
    #[error("could not subscribe to the callback handoff")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the callback handoff subscription")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("a callback handoff subscription ended")]
    SubscriptionEnded,
}

/// Embeddable connections-service receiver for the sealed callback handoff.
pub struct CallbackHandoffServer<I, R> {
    client: Client,
    ingress: Arc<I>,
    callers: Arc<R>,
    receiver: Arc<CallbackReceiverXkey>,
    limit: Arc<Semaphore>,
    subscription: Subscriber,
}

impl<I, R> CallbackHandoffServer<I, R>
where
    I: CallbackHandoffHandler + 'static,
    R: CallbackCallerRegistry + 'static,
{
    /// Joins the scoped Core NATS subject. NATS credentials and the caller
    /// registry, not the payload, decide who may reach this receiver.
    pub async fn bind(
        client: Client,
        ingress: I,
        callers: R,
        receiver: CallbackReceiverXkey,
        max_in_flight: usize,
    ) -> Result<Self, CallbackHandoffServerError> {
        if max_in_flight == 0 {
            return Err(CallbackHandoffServerError::Capacity);
        }
        let subscription = client
            .queue_subscribe(CALLBACK_HANDOFF_SUBSCRIPTION, DEFAULT_QUEUE_GROUP.to_owned())
            .await
            .map_err(CallbackHandoffServerError::Subscribe)?;
        client.flush().await.map_err(CallbackHandoffServerError::Flush)?;
        Ok(Self {
            client,
            ingress: Arc::new(ingress),
            callers: Arc::new(callers),
            receiver: Arc::new(receiver),
            limit: Arc::new(Semaphore::new(max_in_flight)),
            subscription,
        })
    }

    /// Runs until `shutdown` resolves, then drains admitted requests.
    pub async fn run(mut self, shutdown: impl Future<Output = ()> + Send) -> Result<(), CallbackHandoffServerError> {
        let mut tasks = JoinSet::new();
        let options = Arc::new(ServiceOptions {
            content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        });
        tokio::pin!(shutdown);
        let result = loop {
            let next = tokio::select! {
                () = &mut shutdown => break Ok(()),
                message = self.subscription.next() => message,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let Some(message) = next else {
                break Err(CallbackHandoffServerError::SubscriptionEnded);
            };
            self.dispatch(message, &mut tasks, &options);
        };
        drop(self.subscription);
        while tasks.join_next().await.is_some() {}
        result
    }

    fn dispatch(&self, message: Message, tasks: &mut JoinSet<()>, options: &Arc<ServiceOptions>) {
        let Some((caller, reply)) = self.admit(&message) else {
            return;
        };
        let client = self.client.clone();
        let ingress = Arc::clone(&self.ingress);
        let receiver = Arc::clone(&self.receiver);
        let options = Arc::clone(options);
        let limit = Arc::clone(&self.limit);
        tasks.spawn(async move {
            let Ok(_permit) = limit.try_acquire_owned() else {
                respond_neutral(&client, reply, receiver.as_ref(), &caller).await;
                return;
            };
            if message.payload.len() > MAX_DELIVER_CALLBACK_REQUEST_BYTES {
                respond_neutral(&client, reply, receiver.as_ref(), &caller).await;
                return;
            }
            let handler = HandoffEndpoint {
                ingress: ingress.as_ref(),
                caller: &caller,
                receiver: receiver.as_ref(),
            };
            respond(&client, &options, reply, &message, &handler).await;
        });
    }

    fn admit(&self, message: &Message) -> Option<(RegisteredCallbackCaller, Subject)> {
        let subject = CallbackHandoffSubject::parse(message.subject.as_str()).ok()?;
        let caller = self
            .callers
            .lookup(subject.tenant().as_str(), subject.gateway_service().as_str())?;
        if caller.tenant_account_id() != subject.tenant().as_str()
            || caller.gateway_service_id() != subject.gateway_service().as_str()
        {
            return None;
        }
        let reply = scoped_reply_subject(
            message.reply.as_ref(),
            caller.tenant_account_id(),
            caller.gateway_service_id(),
        )?;
        Some((caller, reply))
    }
}

struct HandoffEndpoint<'a, I> {
    ingress: &'a I,
    caller: &'a RegisteredCallbackCaller,
    receiver: &'a CallbackReceiverXkey,
}

impl<I> HandoffEndpoint<'_, I>
where
    I: CallbackHandoffHandler,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let reply = self.process(request_bytes, content_type).await;
        let sealed = wire::seal_reply(&reply, self.receiver, self.caller.gateway_xkey())
            .map_err(|_| ServiceFault::internal("callback handoff reply could not be sealed"))?;
        let response = attempts_v1::DeliverCallbackResponse {
            xkey_sealed_reply: sealed,
        };
        content_type
            .encode(&response)
            .map_err(|error| ServiceFault::internal(format!("callback handoff reply did not encode: {error}")))
    }

    async fn process(&self, request_bytes: &[u8], content_type: ContentType) -> CallbackIngressReply {
        let Ok(request) = content_type.decode::<attempts_v1::DeliverCallbackRequest>(request_bytes) else {
            return CallbackIngressReply::Neutral;
        };
        let Ok(handoff) = wire::open_request(&request.xkey_sealed_request, self.receiver, self.caller.gateway_xkey())
        else {
            return CallbackIngressReply::Neutral;
        };
        if handoff.tenant_account_id != self.caller.tenant_account_id() {
            return CallbackIngressReply::Neutral;
        }
        let Ok(session) =
            VerifiedGatewaySession::from_verified_session(handoff.tenant_account_id, handoff.principal_id)
        else {
            return CallbackIngressReply::Neutral;
        };
        let request = GatewayCallbackRequest::new(handoff.raw_query, Some(handoff.cookie_header), Some(session));
        self.ingress
            .deliver(request)
            .await
            .unwrap_or(CallbackIngressReply::Neutral)
    }
}

impl<I> EndpointHandler for HandoffEndpoint<'_, I>
where
    I: CallbackHandoffHandler,
{
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move { self.reply(request_bytes, content_type).await })
    }
}

async fn respond(
    client: &Client,
    options: &ServiceOptions,
    reply: Subject,
    message: &Message,
    handler: &dyn EndpointHandler,
) {
    if let Ok(encoded) = answer(message.headers.as_ref(), &message.payload, options, handler).await {
        let _ = client.publish_with_headers(reply, encoded.headers, encoded.body).await;
    }
}

async fn respond_neutral(
    client: &Client,
    reply: Subject,
    receiver: &CallbackReceiverXkey,
    caller: &RegisteredCallbackCaller,
) {
    let Ok(sealed) = wire::seal_reply(&CallbackIngressReply::Neutral, receiver, caller.gateway_xkey()) else {
        return;
    };
    let response = attempts_v1::DeliverCallbackResponse {
        xkey_sealed_reply: sealed,
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
    let _ = client
        .publish_with_headers(reply, headers, response.encode_to_vec().into())
        .await;
}
