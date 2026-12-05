//! Production PKCE transaction-capsule custody for Connector consent.
//!
//! [`ConsentService`](crate::authorization_attempts::ConsentService) opens a
//! single-use PKCE capsule before it commits `BeginAuthorization`. This module
//! is the production [`ConsentCustody`] adapter for that port: it calls
//! `SecretExchangeService.OpenTransactionCapsule` on the secrets exchange
//! route (ADR#0094 Decision 3, ADR#0095 Decision 5) and returns only the
//! public S256 challenge and opaque capsule reference. The verifier never
//! leaves custody.
//!
//! The caller is the subject. The tenant account and runtime service id come
//! from trusted composition-root configuration and are validated as single
//! NATS tokens, so neither a caller nor a malformed configuration can redirect
//! the request into another custody namespace. The request payload carries
//! only the attempt reference and expiry.

use std::time::Duration;

use grpc_nats_micro::client::{self, RequestError};
use grpc_nats_micro::status_codec::ReplyError;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use trogon_nats::{ConnectError, DottedNatsToken, NatsConfig, NatsToken, connect_with_inbox_prefix};
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;
use trogonai_proto::secrets::exchange::v1alpha1::open_transaction_capsule_response::Result as OpenCapsuleResult;

use crate::authorization_attempts::ConsentCustody;

const SUBJECT_DOMAIN: &str = "secrets.v1";
const SERVICE_NAME: &str = "SecretExchangeService";
const OPEN_CAPSULE_METHOD: &str = "OpenTransactionCapsule";

/// How long one capsule open waits for custody.
pub const DEFAULT_CAPSULE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConsentCustodyConfigError {
    #[error("tenant account is not a valid NATS subject token: {0}")]
    Tenant(String),
    #[error("runtime service id is not a valid NATS subject token: {0}")]
    RuntimeService(String),
    #[error("invalid custody route: {0}")]
    Route(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ConsentCustodyConnectError {
    #[error("invalid custody configuration: {0}")]
    Config(#[from] ConsentCustodyConfigError),
    #[error("invalid scoped custody inbox: {0}")]
    Inbox(String),
    #[error("connect custody: {0}")]
    Connect(#[from] ConnectError),
}

#[derive(Debug, thiserror::Error)]
pub enum ConsentCustodyError {
    #[error("custody is unavailable: {0}")]
    Unavailable(String),
    #[error("custody refused the request: {0}")]
    Refused(String),
    #[error("custody returned an invalid response: {0}")]
    InvalidResponse(String),
    #[error("custody returned an invalid capsule: {0}")]
    InvalidCapsule(String),
}

/// NATS client for the secrets service's PKCE transaction-capsule endpoint.
#[derive(Clone)]
pub struct NatsConsentCustody {
    client: async_nats::Client,
    endpoint: EndpointBinding,
    timeout: Duration,
}

impl NatsConsentCustody {
    /// Connects with the connections service's scoped credentials and inbox.
    ///
    /// `config` carries the authenticated NATS identity (for example the
    /// credentials file or nkey) selected by the composition root. The inbox
    /// is pinned to `_INBOX.{tenant}.service.{runtime_service}` so replies
    /// cannot be observed outside this tenant/service scope.
    pub async fn connect(
        config: &NatsConfig,
        tenant: &str,
        runtime_service: &str,
        connection_timeout: Duration,
    ) -> Result<Self, ConsentCustodyConnectError> {
        let tenant_token =
            NatsToken::new(tenant).map_err(|error| ConsentCustodyConfigError::Tenant(error.to_string()))?;
        let runtime_token = NatsToken::new(runtime_service)
            .map_err(|error| ConsentCustodyConfigError::RuntimeService(error.to_string()))?;
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant_token}.service.{runtime_token}"))
            .map_err(|error| ConsentCustodyConnectError::Inbox(error.to_string()))?;
        let client = connect_with_inbox_prefix(config, connection_timeout, &inbox).await?;
        Ok(Self::new(client, tenant, runtime_service)?.with_timeout(DEFAULT_CAPSULE_TIMEOUT))
    }

    /// Binds the custody client to one tenant account and runtime service.
    ///
    /// `tenant` is the NATS account public key in production. `runtime_service`
    /// is the connections service's registered `service.{id}` principal. Both
    /// are single subject tokens; the resulting route is
    /// `{tenant}.secrets.v1.service.{runtime_service}.SecretExchangeService.OpenTransactionCapsule`.
    /// Configure the connection's inbox prefix as `_INBOX.{tenant}.service.{runtime_service}`.
    pub fn new(
        client: async_nats::Client,
        tenant: &str,
        runtime_service: &str,
    ) -> Result<Self, ConsentCustodyConfigError> {
        let tenant = NatsToken::new(tenant).map_err(|error| ConsentCustodyConfigError::Tenant(error.to_string()))?;
        let runtime_service = NatsToken::new(runtime_service)
            .map_err(|error| ConsentCustodyConfigError::RuntimeService(error.to_string()))?;
        let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{tenant}.{SUBJECT_DOMAIN}.service.{runtime_service}"
        )))
        .map_err(|error| ConsentCustodyConfigError::Route(error.to_string()))?;
        let service = ServiceName::from_input(&ServiceNameInput::new(SERVICE_NAME))
            .map_err(|error| ConsentCustodyConfigError::Route(error.to_string()))?;
        let method = MethodName::from_input(&MethodNameInput::new(OPEN_CAPSULE_METHOD))
            .map_err(|error| ConsentCustodyConfigError::Route(error.to_string()))?;
        let endpoint = EndpointBinding::new(&prefix, &service, method, DiscoveryMetadata::default())
            .map_err(|error| ConsentCustodyConfigError::Route(error.to_string()))?;
        Ok(Self {
            client,
            endpoint,
            timeout: DEFAULT_CAPSULE_TIMEOUT,
        })
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl ConsentCustody for NatsConsentCustody {
    type Error = ConsentCustodyError;

    async fn open_capsule(
        &self,
        request: exchange_v1::OpenTransactionCapsuleRequest,
    ) -> Result<exchange_v1::TransactionCapsule, Self::Error> {
        let response: exchange_v1::OpenTransactionCapsuleResponse = client::request(
            &self.client,
            &self.endpoint,
            ContentType::Protobuf,
            &request,
            self.timeout,
        )
        .await
        .map_err(map_request_error)?;
        match response.result {
            Some(OpenCapsuleResult::Capsule(capsule)) => validate_capsule(*capsule),
            Some(OpenCapsuleResult::Failure(failure)) => Err(refusal(*failure)),
            None => Err(ConsentCustodyError::InvalidResponse(
                "OpenTransactionCapsuleResponse carried no result".to_owned(),
            )),
        }
    }
}

fn validate_capsule(
    capsule: exchange_v1::TransactionCapsule,
) -> Result<exchange_v1::TransactionCapsule, ConsentCustodyError> {
    let capsule_ref = capsule
        .capsule_ref
        .as_option()
        .ok_or_else(|| ConsentCustodyError::InvalidCapsule("capsule reference is missing".to_owned()))?;
    if capsule_ref.id.len() != 43 {
        return Err(ConsentCustodyError::InvalidCapsule(
            "capsule reference is not 43 characters".to_owned(),
        ));
    }
    if capsule.code_challenge_method != "S256" {
        return Err(ConsentCustodyError::InvalidCapsule(
            "code challenge method is not S256".to_owned(),
        ));
    }
    if capsule.code_challenge.len() != 43
        || !capsule
            .code_challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ConsentCustodyError::InvalidCapsule(
            "code challenge is not a base64url S256 challenge".to_owned(),
        ));
    }
    Ok(capsule)
}

fn refusal(failure: exchange_v1::ResolveFailure) -> ConsentCustodyError {
    let category = failure.category.as_known().map_or_else(
        || format!("unknown category {}", failure.category.to_i32()),
        |category| format!("{category:?}"),
    );
    ConsentCustodyError::Refused(category)
}

fn map_request_error(error: RequestError<async_nats::client::RequestError>) -> ConsentCustodyError {
    match error {
        RequestError::Encode(error) => {
            ConsentCustodyError::InvalidResponse(format!("request encoding failed: {error}"))
        }
        RequestError::Timeout { subject } => {
            ConsentCustodyError::Unavailable(format!("request to {subject} timed out"))
        }
        RequestError::Transport { subject, error } => {
            ConsentCustodyError::Unavailable(format!("request to {subject} failed: {error}"))
        }
        RequestError::Reply(ReplyError::Service(service)) => {
            ConsentCustodyError::Refused(format!("{} ({})", service.message(), service.code()))
        }
        RequestError::Reply(error) => ConsentCustodyError::InvalidResponse(error.to_string()),
    }
}
