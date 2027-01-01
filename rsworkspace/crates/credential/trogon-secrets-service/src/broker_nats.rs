use std::future::Future;
use std::sync::Arc;

use async_nats::{Client, Message, Subject};
use buffa::Message as _;
use futures::StreamExt as _;
use grpc_nats_micro::constants::{DEFAULT_QUEUE_GROUP, HEADER_CONTENT_TYPE};
use grpc_nats_micro::status_codec::{Outcome, encode_reply};
use grpc_nats_micro::{ContentType, ContentTypeInput, ServiceFault};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use trogon_credential_domain::AuditCorrelationId;
use trogon_nats::DottedNatsToken;
use trogon_proto_preflight::{WireLimitsError, WireSchemaError};
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as WireContentType, ServiceOptions};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquireCredentialResponse, AcquisitionFailure, AcquisitionFailureReason, AcquisitionRef,
    AcquisitionStatus, GetCredentialAcquisitionRequest, GetCredentialAcquisitionResponse, SealedCredentialReply,
    acquire_credential_response, acquisition_purpose, connector_credential_use, get_credential_acquisition_response,
};

use crate::broker::store::BrokerStoreError;
use crate::{AdmissionLimit, ReleaseCaller};

mod wire;
use wire::BrokerWire;

/// The broker supplies its live authorization and durable acquisition logic.
/// The route supplies the NATS principal. The original payload is preserved
/// so retries can compare its digest without re-encoding it.
pub trait BrokerEndpoint: Send + Sync + 'static {
    fn acquire(
        &self,
        caller: &ReleaseCaller,
        request: AcquireCredentialRequest,
        original_payload: &[u8],
        reply: &mut CredentialReplyPublisher<'_>,
    ) -> impl Future<Output = Result<AcquisitionStatus, AcquisitionFailure>> + Send;

    fn get(
        &self,
        caller: &ReleaseCaller,
        request: GetCredentialAcquisitionRequest,
    ) -> impl Future<Output = Result<AcquisitionStatus, AcquisitionFailure>> + Send;
}

/// One publication right on the original, caller-scoped Core NATS inbox.
/// The broker must reserve the reply durably before invoking this method.
pub struct CredentialReplyPublisher<'a> {
    client: &'a Client,
    reply: Option<Subject>,
}

impl CredentialReplyPublisher<'_> {
    pub async fn publish(&mut self, credential: SealedCredentialReply) -> Result<(), CredentialReplyPublishError> {
        if credential.xkey_sealed_reply.is_empty() || credential.xkey_sealed_reply.len() > MAX_SEALED_REPLY_BYTES {
            return Err(CredentialReplyPublishError::InvalidCredential);
        }
        let reply = self.reply.take().ok_or(CredentialReplyPublishError::AlreadyAttempted)?;
        let payload = AcquireCredentialResponse {
            result: Some(acquire_credential_response::Result::Credential(Box::new(credential))),
        }
        .encode_to_vec();
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
        self.client
            .publish_with_headers(reply, headers, payload.into())
            .await
            .map_err(|_| CredentialReplyPublishError::OutcomeUnknown)?;
        self.client
            .flush()
            .await
            .map_err(|_| CredentialReplyPublishError::OutcomeUnknown)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CredentialReplyPublishError {
    #[error("the sealed credential is outside the wire bounds")]
    InvalidCredential,
    #[error("the reply was already attempted")]
    AlreadyAttempted,
    #[error("the transport did not confirm publication")]
    OutcomeUnknown,
}

#[derive(Debug, thiserror::Error)]
pub enum BrokerNatsError {
    #[error("invalid credential broker request descriptor")]
    WireDescriptor(#[from] WireSchemaError),
    #[error("credential broker service descriptor omits a request message")]
    MissingRequestDescriptor,
    #[error("invalid credential broker request limits")]
    WireLimits(#[from] WireLimitsError),
    #[error("could not subscribe to the credential broker subjects")]
    Subscribe(#[source] async_nats::client::SubscribeError),
    #[error("a credential broker subscription ended")]
    SubscriptionEnded,
    #[error("could not open the credential broker stores")]
    Stores(#[from] BrokerStoreError),
    #[cfg(feature = "connector-authority")]
    #[error("could not open the protected Connector authorities")]
    ConnectorAuthorities(#[from] crate::broker::startup::ConnectorAuthoritiesError),
    #[cfg(feature = "connector-authority")]
    #[error("could not open native Broker custody")]
    NativeCustody(#[from] crate::broker::BrokerStartupError),
    #[cfg(feature = "connector-authority")]
    #[error("could not open the native OAuth refresh recovery consumer")]
    NativeOAuthRecovery(#[from] crate::broker::startup::NativeOAuthRecoveryDeliveryError),
}

/// Serve in the platform account under publish permissions that pin each
/// caller's tenant and service subject. Deploy the broker subjects without
/// tenant exports and restrict executor subscriptions to their own inbox.
pub async fn serve(
    client: Client,
    endpoint: Arc<impl BrokerEndpoint>,
    limit: AdmissionLimit,
    shutdown: CancellationToken,
) -> Result<(), BrokerNatsError> {
    let wire = Arc::new(BrokerWire::new()?);
    let queue = DEFAULT_QUEUE_GROUP.to_owned();
    let mut acquire = client
        .queue_subscribe(ACQUIRE_SUBJECT, queue.clone())
        .await
        .map_err(BrokerNatsError::Subscribe)?;
    let mut get = client
        .queue_subscribe(GET_SUBJECT, queue)
        .await
        .map_err(BrokerNatsError::Subscribe)?;
    let limit = Arc::new(Semaphore::new(limit.get()));
    let tasks = TaskTracker::new();
    let result = loop {
        let message = tokio::select! {
            () = shutdown.cancelled() => break Ok(()),
            message = acquire.next() => message,
            message = get.next() => message,
        };
        let Some(message) = message else {
            break Err(BrokerNatsError::SubscriptionEnded);
        };
        let Some((caller, method)) = admitted_route(&message) else {
            continue;
        };
        let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else {
            if let Some(reply) = message.reply {
                send(&client, reply, ContentType::Protobuf, throttled(method)).await;
            }
            continue;
        };
        let client = client.clone();
        let endpoint = Arc::clone(&endpoint);
        let wire = Arc::clone(&wire);
        tasks.spawn(async move {
            let _permit = permit;
            respond(&client, endpoint.as_ref(), message, &caller, method, &wire).await;
        });
    };
    drop(acquire);
    drop(get);
    tasks.close();
    tasks.wait().await;
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Method {
    Acquire,
    Get,
}

fn admitted_route(message: &Message) -> Option<(ReleaseCaller, Method)> {
    let mut tokens = message.subject.as_str().split('.');
    let tenant = tokens.next()?;
    if tokens.next()? != "secrets-broker" || tokens.next()? != "v1" || tokens.next()? != "service" {
        return None;
    }
    let service = tokens.next()?;
    if tokens.next()? != "CredentialBrokerService" {
        return None;
    }
    let method = match tokens.next()? {
        "AcquireCredential" => Method::Acquire,
        "GetCredentialAcquisition" => Method::Get,
        _ => return None,
    };
    if tokens.next().is_some() {
        return None;
    }
    let caller = ReleaseCaller::from_route_tokens(tenant, "service", service).ok()?;
    let reply = message.reply.as_ref()?.as_str();
    let prefix = format!("_INBOX.{tenant}.service.{service}.");
    DottedNatsToken::new(reply.strip_prefix(&prefix)?).ok()?;
    Some((caller, method))
}

async fn respond(
    client: &Client,
    endpoint: &impl BrokerEndpoint,
    message: Message,
    caller: &ReleaseCaller,
    method: Method,
    wire: &BrokerWire,
) {
    let Some(reply) = message.reply else {
        return;
    };
    let policy = ServiceOptions {
        content_type: WireContentType::CONTENT_TYPE_PROTOBUF.into(),
        ..Default::default()
    };
    let requested = message
        .headers
        .as_ref()
        .and_then(|headers| headers.get(HEADER_CONTENT_TYPE))
        .map(|header| ContentTypeInput::new(header.as_str()));
    let content_type = match ContentType::negotiate(&policy, requested.as_ref()) {
        Ok(content_type) => content_type,
        Err(_) => {
            let encoding = requested
                .as_ref()
                .and_then(ContentType::from_input)
                .unwrap_or(ContentType::Protobuf);
            let fault = ServiceFault::invalid_argument("credential broker requires protobuf");
            send(client, reply, encoding, Outcome::Error(fault)).await;
            return;
        }
    };
    let mut publisher = CredentialReplyPublisher {
        client,
        reply: Some(reply),
    };
    let payload = &message.payload;
    let outcome = match method {
        Method::Acquire => match wire.decode(&wire.acquire, payload) {
            Some(request) if valid_acquire_shape(&request) => {
                let result = endpoint.acquire(caller, request, payload, &mut publisher).await;
                let result = match result {
                    Ok(status) => acquire_credential_response::Result::Status(Box::new(status)),
                    Err(failure) => acquire_credential_response::Result::Failure(Box::new(failure)),
                };
                Outcome::Success(
                    AcquireCredentialResponse { result: Some(result) }
                        .encode_to_vec()
                        .into(),
                )
            }
            _ => invalid_payload(),
        },
        Method::Get => match wire.decode::<GetCredentialAcquisitionRequest>(&wire.get, payload) {
            Some(request) if valid_acquisition_ref(&request.acquisition_ref) => {
                let result = match endpoint.get(caller, request).await {
                    Ok(status) => get_credential_acquisition_response::Result::Status(Box::new(status)),
                    Err(failure) => get_credential_acquisition_response::Result::Failure(Box::new(failure)),
                };
                Outcome::Success(
                    GetCredentialAcquisitionResponse { result: Some(result) }
                        .encode_to_vec()
                        .into(),
                )
            }
            _ => invalid_payload(),
        },
    };
    if let Some(reply) = publisher.reply {
        send(client, reply, content_type, outcome).await;
    }
}

fn invalid_payload() -> Outcome {
    Outcome::Error(ServiceFault::invalid_argument("invalid credential broker request"))
}

fn valid_acquire_shape(request: &AcquireCredentialRequest) -> bool {
    if request.invocation_id.value.is_empty() || AuditCorrelationId::new(&request.correlation_id.value).is_err() {
        return false;
    }
    let valid_binding = match request.r#use.binding.as_ref() {
        Some(connector_credential_use::Binding::HttpProxy(binding)) => {
            let id = binding.binding_id.value.as_bytes();
            valid_grant_ref(&binding.grant_ref)
                && (1..=128).contains(&id.len())
                && id
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(byte))
        }
        Some(connector_credential_use::Binding::McpSession(grant)) => {
            valid_grant_ref(&grant.grant_ref) && !grant.credential_role.value.is_empty()
        }
        None => false,
    };
    let valid_purpose = match request.purpose.purpose.as_ref() {
        Some(acquisition_purpose::Purpose::Initial(_)) => true,
        Some(acquisition_purpose::Purpose::Replacement(previous)) => {
            (1..u64::MAX).contains(&previous.rejected_credential_generation)
                && valid_acquisition_ref(&previous.original_acquisition_ref)
        }
        None => false,
    };
    valid_binding && valid_purpose
}

fn valid_grant_ref(grant: &ConnectionGrantRef) -> bool {
    !grant.grant_id.value.is_empty() && !grant.resource_parent.project_id.value.is_empty()
}

fn valid_acquisition_ref(acquisition: &AcquisitionRef) -> bool {
    !acquisition.tenant_id.value.is_empty()
        && !acquisition.resource_parent.project_id.value.is_empty()
        && acquisition.acquisition_id.sha256.len() == 32
}

fn throttled(method: Method) -> Outcome {
    let failure = AcquisitionFailure {
        reason: AcquisitionFailureReason::ACQUISITION_FAILURE_REASON_THROTTLED.into(),
        ..Default::default()
    };
    let encoded = match method {
        Method::Acquire => AcquireCredentialResponse {
            result: Some(acquire_credential_response::Result::Failure(Box::new(failure))),
        }
        .encode_to_vec(),
        Method::Get => GetCredentialAcquisitionResponse {
            result: Some(get_credential_acquisition_response::Result::Failure(Box::new(failure))),
        }
        .encode_to_vec(),
    };
    Outcome::Success(encoded.into())
}

async fn send(client: &Client, reply: Subject, content_type: ContentType, outcome: Outcome) {
    let Ok(mut encoded) = encode_reply(outcome, content_type) else {
        tracing::error!("credential broker reply encoding failed");
        return;
    };
    encoded.headers.insert(HEADER_CONTENT_TYPE, content_type.header_value());
    if client
        .publish_with_headers(reply, encoded.headers, encoded.body)
        .await
        .is_err()
    {
        tracing::warn!("credential broker metadata reply publication failed");
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::ACQUIRE_SUBJECT;
use constants::GET_SUBJECT;
use constants::MAX_SEALED_REPLY_BYTES;
