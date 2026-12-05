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
use trogonai_proto::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};
use trogonai_proto::secrets::exchange::v1alpha1::{
    FingerprintAccountIdentityResponse, GetAccountIdentityReceiptResponse, fingerprint_account_identity_response,
    get_account_identity_receipt_response,
};

use super::authority::{AccountIdentityCaller, AccountIdentityMethod};
use super::service::{AccountIdentityError, AccountIdentityService};
use super::wire::MAX_IDENTITY_WIRE_BYTES;
use crate::AdmissionLimit;
use crate::release_server::respond;

/// The registered probe worker's subject.
pub const FINGERPRINT_ACCOUNT_IDENTITY_SUBSCRIPTION: &str =
    "*.secrets.v1.service.*.SecretExchangeService.FingerprintAccountIdentity";
/// The registered connections service's subject.
pub const GET_ACCOUNT_IDENTITY_RECEIPT_SUBSCRIPTION: &str =
    "*.secrets.v1.service.*.SecretExchangeService.GetAccountIdentityReceipt";

pub struct AccountIdentityServer<S, A, K, X, C> {
    client: Client,
    service: Arc<AccountIdentityService<S, A, K, X, C>>,
    limit: Arc<Semaphore>,
    subscriptions: Vec<(AccountIdentityMethod, Subscriber)>,
}

impl<S, A, K, X, C> AccountIdentityServer<S, A, K, X, C>
where
    S: super::registry::AccountIdentityStore,
    A: super::authority::AccountIdentityAuthority,
    K: super::keys::AccountIdentityKeys,
    X: super::sealer::AccountIdentityProbeSealer,
    C: trogon_std::EpochClock + 'static,
{
    pub async fn bind(
        client: Client,
        service: AccountIdentityService<S, A, K, X, C>,
        limit: AdmissionLimit,
    ) -> Result<Self, AccountIdentityServerError> {
        let mut subscriptions = Vec::new();
        for method in AccountIdentityMethod::ALL {
            let subscriber = client
                .queue_subscribe(subscription(method), DEFAULT_QUEUE_GROUP.to_owned())
                .await
                .map_err(AccountIdentityServerError::Subscribe)?;
            subscriptions.push((method, subscriber));
        }
        client.flush().await.map_err(AccountIdentityServerError::Flush)?;
        Ok(Self {
            client,
            service: Arc::new(service),
            limit: Arc::new(Semaphore::new(limit.get())),
            subscriptions,
        })
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), AccountIdentityServerError> {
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
                    None => break Err(AccountIdentityServerError::SubscriptionEnded),
                },
            };
            let Some(reply) = scoped_reply(method, &message) else {
                continue;
            };
            if message.payload.len() > MAX_IDENTITY_WIRE_BYTES {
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
                let handler = AccountIdentityAnswer {
                    method,
                    subject: message.subject.as_str(),
                    service: service.as_ref(),
                };
                respond(&client, &options, reply, &message, &handler).await;
            });
        };
        drop(messages);
        tasks.close();
        tasks.wait().await;
        result
    }
}

fn subscription(method: AccountIdentityMethod) -> &'static str {
    match method {
        AccountIdentityMethod::FingerprintAccountIdentity => FINGERPRINT_ACCOUNT_IDENTITY_SUBSCRIPTION,
        AccountIdentityMethod::GetAccountIdentityReceipt => GET_ACCOUNT_IDENTITY_RECEIPT_SUBSCRIPTION,
    }
}

fn scoped_reply(method: AccountIdentityMethod, message: &Message) -> Option<Subject> {
    let caller = AccountIdentityCaller::from_subject(message.subject.as_str(), method).ok()?;
    let reply = message.reply.as_ref()?;
    let prefix = format!("_INBOX.{}.service.{}.", caller.tenant(), caller.service());
    DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
    Some(reply.clone())
}

#[derive(Debug, thiserror::Error)]
pub enum AccountIdentityServerError {
    #[error("could not subscribe to account identity")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("could not confirm the account-identity subscriptions")]
    Flush(#[source] async_nats::client::FlushError),
    #[error("an account-identity subscription ended")]
    SubscriptionEnded,
}

struct AccountIdentityAnswer<'a, S, A, K, X, C> {
    method: AccountIdentityMethod,
    subject: &'a str,
    service: &'a AccountIdentityService<S, A, K, X, C>,
}

impl<S, A, K, X, C> AccountIdentityAnswer<'_, S, A, K, X, C>
where
    S: super::registry::AccountIdentityStore,
    A: super::authority::AccountIdentityAuthority,
    K: super::keys::AccountIdentityKeys,
    X: super::sealer::AccountIdentityProbeSealer,
    C: trogon_std::EpochClock,
{
    async fn reply(&self, request_bytes: &[u8], content_type: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let caller = AccountIdentityCaller::from_subject(self.subject, self.method).ok();
        match self.method {
            AccountIdentityMethod::FingerprintAccountIdentity => {
                let result = match caller {
                    Some(caller) => match self.service.wire().decode_fingerprint_request(request_bytes) {
                        Ok(request) => self.service.fingerprint(&caller, request).await,
                        Err(_) => Err(AccountIdentityError::ProbeInvalid),
                    },
                    None => Err(AccountIdentityError::Denied),
                };
                let result = match result {
                    Ok(receipt) => fingerprint_account_identity_response::Result::Identified(Box::new(receipt)),
                    Err(error) => fingerprint_account_identity_response::Result::Failure(Box::new(error.failure())),
                };
                content_type
                    .encode(&FingerprintAccountIdentityResponse { result: Some(result) })
                    .map_err(|error| ServiceFault::internal(format!("identity reply did not encode: {error}")))
            }
            AccountIdentityMethod::GetAccountIdentityReceipt => {
                let result = match caller {
                    Some(caller) => match self.service.wire().decode_get_request(request_bytes) {
                        Ok(request) => self.service.account_identity_receipt(&caller, request).await,
                        Err(_) => Err(AccountIdentityError::Denied),
                    },
                    None => Err(AccountIdentityError::Denied),
                };
                let result = match result {
                    Ok(Some(receipt)) => get_account_identity_receipt_response::Result::Receipt(Box::new(receipt)),
                    Ok(None) => get_account_identity_receipt_response::Result::Absent(Box::default()),
                    Err(error) => get_account_identity_receipt_response::Result::Failure(Box::new(error.failure())),
                };
                content_type
                    .encode(&GetAccountIdentityReceiptResponse { result: Some(result) })
                    .map_err(|error| ServiceFault::internal(format!("identity reply did not encode: {error}")))
            }
        }
    }
}

impl<S, A, K, X, C> EndpointHandler for AccountIdentityAnswer<'_, S, A, K, X, C>
where
    S: super::registry::AccountIdentityStore,
    A: super::authority::AccountIdentityAuthority,
    K: super::keys::AccountIdentityKeys,
    X: super::sealer::AccountIdentityProbeSealer,
    C: trogon_std::EpochClock,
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
    TooLarge(AccountIdentityMethod),
    Busy(AccountIdentityMethod),
}

impl EndpointHandler for Refusal {
    fn handle<'a>(
        &'a self,
        _request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let (method, error) = match self {
                Self::TooLarge(method) => {
                    let error = match method {
                        AccountIdentityMethod::FingerprintAccountIdentity => AccountIdentityError::ProbeInvalid,
                        AccountIdentityMethod::GetAccountIdentityReceipt => AccountIdentityError::Denied,
                    };
                    (*method, error)
                }
                Self::Busy(method) => (*method, AccountIdentityError::Throttled),
            };
            let failure = Box::new(error.failure());
            match method {
                AccountIdentityMethod::FingerprintAccountIdentity => {
                    content_type.encode(&FingerprintAccountIdentityResponse {
                        result: Some(fingerprint_account_identity_response::Result::Failure(failure)),
                    })
                }
                AccountIdentityMethod::GetAccountIdentityReceipt => {
                    content_type.encode(&GetAccountIdentityReceiptResponse {
                        result: Some(get_account_identity_receipt_response::Result::Failure(failure)),
                    })
                }
            }
            .map_err(|error| ServiceFault::internal(format!("identity refusal did not encode: {error}")))
        })
    }
}
