use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::DottedNatsToken;

use crate::{ReleaseCaller, TenantAccount};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticControlMethod {
    ProvisionStaticConnection,
    ReplaceStaticCredential,
}

impl StaticControlMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProvisionStaticConnection => "ProvisionStaticConnection",
            Self::ReplaceStaticCredential => "ReplaceStaticCredential",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "ProvisionStaticConnection" => Some(Self::ProvisionStaticConnection),
            "ReplaceStaticCredential" => Some(Self::ReplaceStaticCredential),
            _ => None,
        }
    }
}

/// The route-authenticated management-edge caller.
///
/// Only the tenant account and `service.{id}` principal come from the NATS
/// subject. The operator is deliberately absent here: custody accepts it only
/// from the sealed submission after the registered edge has authenticated it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaticManagementCaller {
    caller: ReleaseCaller,
}

impl StaticManagementCaller {
    pub fn tenant(&self) -> &TenantAccount {
        self.caller.tenant()
    }

    pub fn service(&self) -> &RuntimeServiceId {
        self.caller.runtime_service()
    }

    pub(crate) fn from_route(caller: ReleaseCaller) -> Self {
        Self { caller }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaticManagementRoute {
    pub caller: StaticManagementCaller,
    pub method: StaticControlMethod,
}

impl StaticManagementRoute {
    /// Parses `{tenant}.secrets.v1.service.{id}.StaticCredentialControlService.{method}`.
    pub fn parse(subject: &str) -> Result<Self, StaticManagementRouteError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [
            tenant,
            "secrets",
            "v1",
            "service",
            service,
            "StaticCredentialControlService",
            method,
        ] = tokens.as_slice()
        else {
            return Err(StaticManagementRouteError::OutsideEndpoint);
        };
        let method = StaticControlMethod::parse(method).ok_or(StaticManagementRouteError::OutsideEndpoint)?;
        let caller =
            ReleaseCaller::from_route_tokens(tenant, "service", service).map_err(StaticManagementRouteError::Caller)?;
        Ok(Self {
            caller: StaticManagementCaller::from_route(caller),
            method,
        })
    }

    /// Accepts replies only on the caller's exact service-scoped inbox.
    pub fn scoped_reply<'a>(&self, reply: &'a async_nats::Subject) -> Option<&'a async_nats::Subject> {
        let prefix = format!("_INBOX.{}.service.{}.", self.caller.tenant(), self.caller.service());
        DottedNatsToken::new(reply.as_str().strip_prefix(&prefix)?).ok()?;
        Some(reply)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticManagementRouteError {
    #[error("subject is outside the static credential control endpoint")]
    OutsideEndpoint,
    #[error("subject does not name an authenticated service caller")]
    Caller(#[from] crate::ReleaseCallerError),
}
