//! NATS adapters for the two custody calls made by the identity executor.
//!
//! Both routes use the caller-scoped `{tenant}.secrets.v1.service.{worker}`
//! identity and its scoped inbox. There is no live-grant fallback and no
//! connections-service receipt read on this worker client.

use std::time::Duration;

use grpc_nats_micro::client::{self, RequestError};
use grpc_nats_micro::status_codec::ReplyError;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use trogon_nats::{ConnectError, DottedNatsToken, NatsConfig, NatsToken, connect_with_inbox_prefix};
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;

use super::ports::{IdentityCustody, StagedAccessResolver};
use trogon_connector_control::authorization_attempts::{CustodyRouteError, IdentityError};

const SUBJECT_DOMAIN: &str = "secrets.v1";
const SERVICE_NAME: &str = "SecretExchangeService";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// The protected worker route for one tenant and registered probe worker.
///
/// The route is fixed to the secrets exchange service and the worker's own
/// `_INBOX.{tenant}.service.{worker}` reply namespace. The exchange built on
/// it exposes no connections-service-only receipt operation.
#[derive(Clone, Debug)]
pub struct NatsIdentityProbeRoute {
    tenant: NatsToken,
    worker_service: NatsToken,
    inbox: DottedNatsToken,
    prefix: SubjectPrefix,
    service: ServiceName,
}

impl NatsIdentityProbeRoute {
    pub fn new(tenant: &str, worker_service: &str) -> Result<Self, CustodyRouteError> {
        let tenant = NatsToken::new(tenant).map_err(|error| CustodyRouteError::Tenant(error.to_string()))?;
        let worker_service =
            NatsToken::new(worker_service).map_err(|error| CustodyRouteError::RuntimeService(error.to_string()))?;
        let inbox = DottedNatsToken::new(format!("_INBOX.{tenant}.service.{worker_service}"))
            .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{tenant}.{SUBJECT_DOMAIN}.service.{worker_service}"
        )))
        .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        let service = ServiceName::from_input(&ServiceNameInput::new(SERVICE_NAME))
            .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        Ok(Self {
            tenant,
            worker_service,
            inbox,
            prefix,
            service,
        })
    }

    pub const fn tenant(&self) -> &NatsToken {
        &self.tenant
    }

    pub const fn worker_service(&self) -> &NatsToken {
        &self.worker_service
    }

    pub const fn inbox_prefix(&self) -> &DottedNatsToken {
        &self.inbox
    }

    pub fn endpoint(&self, method: &str) -> Result<EndpointBinding, CustodyRouteError> {
        let method = MethodName::from_input(&MethodNameInput::new(method))
            .map_err(|error| CustodyRouteError::Route(error.to_string()))?;
        EndpointBinding::new(&self.prefix, &self.service, method, DiscoveryMetadata::default())
            .map_err(|error| CustodyRouteError::Route(error.to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NatsIdentityProbeConnectError {
    #[error(transparent)]
    Route(#[from] CustodyRouteError),
    #[error(transparent)]
    Connect(#[from] ConnectError),
}

#[derive(Clone)]
pub struct NatsIdentityProbeExchange {
    client: async_nats::Client,
    route: NatsIdentityProbeRoute,
    timeout: Duration,
}

impl NatsIdentityProbeExchange {
    /// Binds both custody calls to the registered probe-worker route.
    pub fn new(client: async_nats::Client, tenant: &str, worker_service: &str) -> Result<Self, CustodyRouteError> {
        Ok(Self {
            client,
            route: NatsIdentityProbeRoute::new(tenant, worker_service)?,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Connects with the worker's authenticated NATS identity and the scoped
    /// inbox required by custody's admission checks.
    pub async fn connect(
        config: &NatsConfig,
        tenant: &str,
        worker_service: &str,
        connection_timeout: Duration,
    ) -> Result<Self, NatsIdentityProbeConnectError> {
        let route = NatsIdentityProbeRoute::new(tenant, worker_service)?;
        let client = connect_with_inbox_prefix(config, connection_timeout, route.inbox_prefix()).await?;
        Ok(Self {
            client,
            route,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    pub const fn route(&self) -> &NatsIdentityProbeRoute {
        &self.route
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn endpoint(&self, method: &str) -> Result<EndpointBinding, IdentityError> {
        self.route
            .endpoint(method)
            .map_err(|_| invalid("identity custody endpoint is invalid"))
    }

    async fn call<Req, Resp>(&self, method: &str, request: &Req) -> Result<Resp, IdentityError>
    where
        Req: buffa::Message + Serialize,
        Resp: buffa::Message + DeserializeOwned,
    {
        if request.encode_to_vec().len() > MAX_REQUEST_BYTES {
            return Err(invalid("identity custody request exceeded its wire bound"));
        }
        let endpoint = self.endpoint(method)?;
        client::request(&self.client, &endpoint, ContentType::Protobuf, request, self.timeout)
            .await
            .map_err(map_request_error)
    }
}

impl StagedAccessResolver for NatsIdentityProbeExchange {
    async fn resolve(
        &self,
        request: exchange_v1::ResolveForTrustedUseRequest,
    ) -> Result<exchange_v1::SealedAccess, IdentityError> {
        let response: exchange_v1::ResolveForTrustedUseResponse = self.call("ResolveForTrustedUse", &request).await?;
        match response.result {
            Some(exchange_v1::resolve_for_trusted_use_response::Result::Access(access)) => Ok(*access),
            Some(exchange_v1::resolve_for_trusted_use_response::Result::Failure(failure)) => {
                Err(resolve_failure(*failure))
            }
            None => Err(invalid("ResolveForTrustedUse response carried no result")),
        }
    }
}

impl IdentityCustody for NatsIdentityProbeExchange {
    async fn fingerprint(
        &self,
        request: exchange_v1::FingerprintAccountIdentityRequest,
    ) -> Result<exchange_v1::AccountIdentityReceipt, IdentityError> {
        if request.xkey_sealed_probe.is_empty() || request.xkey_sealed_probe.len() > MAX_REQUEST_BYTES {
            return Err(invalid("sealed identity probe exceeded its wire bound"));
        }
        let response: exchange_v1::FingerprintAccountIdentityResponse =
            self.call("FingerprintAccountIdentity", &request).await?;
        match response.result {
            Some(exchange_v1::fingerprint_account_identity_response::Result::Identified(receipt)) => Ok(*receipt),
            Some(exchange_v1::fingerprint_account_identity_response::Result::Failure(failure)) => {
                Err(identity_failure(*failure))
            }
            None => Err(invalid("FingerprintAccountIdentity response carried no result")),
        }
    }
}

fn resolve_failure(failure: exchange_v1::ResolveFailure) -> IdentityError {
    let category = failure.category.as_known();
    let label = category.map_or_else(
        || format!("unknown resolve failure {}", failure.category.to_i32()),
        |category| format!("{category:?}"),
    );
    match category {
        Some(
            exchange_v1::ResolveFailureCategory::Unavailable
            | exchange_v1::ResolveFailureCategory::Throttled
            | exchange_v1::ResolveFailureCategory::RefreshPending,
        ) => IdentityError::Unavailable(label),
        _ => IdentityError::Invalid(label),
    }
}

fn identity_failure(failure: exchange_v1::AccountIdentityFailure) -> IdentityError {
    let reason = failure.reason.as_known();
    let label = reason.map_or_else(
        || format!("unknown account identity failure {}", failure.reason.to_i32()),
        |reason| format!("{reason:?}"),
    );
    match reason {
        Some(
            exchange_v1::AccountIdentityFailureReason::Unavailable
            | exchange_v1::AccountIdentityFailureReason::Throttled
            | exchange_v1::AccountIdentityFailureReason::KeyDenied
            | exchange_v1::AccountIdentityFailureReason::RegistryFenced
            | exchange_v1::AccountIdentityFailureReason::KeyCompromised,
        ) => IdentityError::Unavailable(label),
        _ => IdentityError::Invalid(label),
    }
}

fn map_request_error(error: RequestError<async_nats::client::RequestError>) -> IdentityError {
    match error {
        RequestError::Encode(_) => invalid("identity custody request encoding failed"),
        RequestError::Timeout { .. } => IdentityError::Unavailable("identity custody request timed out".to_owned()),
        RequestError::Transport { .. } => IdentityError::Unavailable("identity custody transport failed".to_owned()),
        RequestError::Reply(ReplyError::Service(service)) => IdentityError::Invalid(format!(
            "identity custody refused the request: {} ({})",
            service.message(),
            service.code()
        )),
        RequestError::Reply(_) => invalid("identity custody returned an invalid reply"),
    }
}

fn invalid(message: &'static str) -> IdentityError {
    IdentityError::Invalid(message.to_owned())
}

#[cfg(test)]
mod tests;
