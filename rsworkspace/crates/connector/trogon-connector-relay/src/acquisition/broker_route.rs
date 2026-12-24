use grpc_nats_micro::{
    DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput, SubjectPrefix,
    SubjectPrefixInput,
};
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::{DottedNatsToken, NatsToken};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokerMethod {
    AcquireCredential,
    GetCredentialAcquisition,
}

impl BrokerMethod {
    const fn as_str(self) -> &'static str {
        match self {
            Self::AcquireCredential => ACQUIRE_METHOD,
            Self::GetCredentialAcquisition => GET_METHOD,
        }
    }
}

/// The protected broker route for one runtime service in one tenant.
///
/// The subject is never exported to tenant accounts. The caller's NATS
/// credentials must publish only to this exact subject and subscribe only to
/// its own `_INBOX.{tenant}.service.{id}` reply prefix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokerRoute {
    tenant: NatsToken,
    account: NatsToken,
    runtime_service: RuntimeServiceId,
}

impl BrokerRoute {
    pub fn new(tenant: impl AsRef<str>, runtime_service: impl AsRef<str>) -> Result<Self, BrokerRouteError> {
        Self::for_account(tenant.as_ref(), tenant.as_ref(), runtime_service)
    }

    /// The NATS account scopes transport. The hierarchy node scopes the
    /// acquisition identity checked against the broker's tenant mapping.
    pub fn for_account(
        tenant: &str,
        account: &str,
        runtime_service: impl AsRef<str>,
    ) -> Result<Self, BrokerRouteError> {
        Ok(Self {
            tenant: NatsToken::new(tenant).map_err(BrokerRouteError::Tenant)?,
            account: NatsToken::new(account).map_err(BrokerRouteError::Tenant)?,
            runtime_service: RuntimeServiceId::new(runtime_service).map_err(BrokerRouteError::RuntimeService)?,
        })
    }

    pub const fn tenant(&self) -> &NatsToken {
        &self.tenant
    }

    pub const fn runtime_service(&self) -> &RuntimeServiceId {
        &self.runtime_service
    }

    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, BrokerRouteError> {
        DottedNatsToken::new(format!("_INBOX.{}.service.{}", self.account, self.runtime_service))
            .map_err(BrokerRouteError::InboxPrefix)
    }

    pub fn subject_prefix(&self) -> Result<SubjectPrefix, BrokerRouteError> {
        SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{}.{}.{}",
            self.account, BROKER_DOMAIN, self.runtime_service
        )))
        .map_err(BrokerRouteError::SubjectPrefix)
    }

    pub fn endpoint(&self, method: BrokerMethod) -> Result<EndpointBinding, BrokerRouteError> {
        let service =
            ServiceName::from_input(&ServiceNameInput::new(BROKER_SERVICE)).map_err(BrokerRouteError::ServiceName)?;
        let method =
            MethodName::from_input(&MethodNameInput::new(method.as_str())).map_err(BrokerRouteError::MethodName)?;
        EndpointBinding::new(&self.subject_prefix()?, &service, method, DiscoveryMetadata::default())
            .map_err(BrokerRouteError::Endpoint)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BrokerRouteError {
    #[error("tenant is not a valid NATS subject token")]
    Tenant(#[source] trogon_nats::SubjectTokenViolationError),
    #[error("runtime service id is invalid")]
    RuntimeService(#[source] trogon_credential_domain::RuntimeServiceIdError),
    #[error("broker reply inbox prefix is invalid")]
    InboxPrefix(#[source] trogon_nats::SubjectTokenViolationError),
    #[error("broker subject prefix is invalid")]
    SubjectPrefix(#[source] grpc_nats_micro::SubjectPrefixError),
    #[error("broker service name is invalid")]
    ServiceName(#[source] grpc_nats_micro::ServiceNameError),
    #[error("broker method name is invalid")]
    MethodName(#[source] grpc_nats_micro::MethodNameError),
    #[error("broker endpoint subject is invalid")]
    Endpoint(#[source] grpc_nats_micro::EndpointSubjectError),
}

mod constants;
use constants::ACQUIRE_METHOD;
use constants::BROKER_DOMAIN;
use constants::BROKER_SERVICE;
use constants::GET_METHOD;
