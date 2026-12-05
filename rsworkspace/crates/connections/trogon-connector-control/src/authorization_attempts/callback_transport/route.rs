use std::time::Duration;

use grpc_nats_micro::{
    DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput, SubjectPrefix,
    SubjectPrefixInput,
};
use trogon_nats::{DottedNatsToken, NatsToken};

pub const CALLBACK_HANDOFF_SUBJECT_DOMAIN: &str = "connections.v1";
pub const CALLBACK_HANDOFF_SERVICE_NAME: &str = "CallbackHandoffService";
pub const CALLBACK_DELIVER_METHOD: &str = "DeliverCallback";
pub const CALLBACK_HANDOFF_SUBSCRIPTION: &str = "*.connections.v1.service.*.CallbackHandoffService.DeliverCallback";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackHandoffRouteError {
    #[error("tenant account is not a valid NATS subject token: {0}")]
    Tenant(String),
    #[error("gateway service id is not a valid NATS subject token: {0}")]
    GatewayService(String),
    #[error("invalid callback handoff reply inbox: {0}")]
    Inbox(String),
    #[error("invalid callback handoff route: {0}")]
    Route(String),
    #[error("subject is not the callback handoff endpoint")]
    Subject,
}

#[derive(Debug, thiserror::Error)]
pub enum CallbackEdgeConnectError {
    #[error(transparent)]
    Route(#[from] CallbackHandoffRouteError),
    #[error(transparent)]
    Connect(#[from] trogon_nats::ConnectError),
}

/// The tenant-scoped route the trusted edge publishes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackHandoffRoute {
    tenant: NatsToken,
    gateway_service: NatsToken,
}

impl CallbackHandoffRoute {
    pub fn new(tenant: impl AsRef<str>, gateway_service: impl AsRef<str>) -> Result<Self, CallbackHandoffRouteError> {
        let tenant = NatsToken::new(tenant).map_err(|error| CallbackHandoffRouteError::Tenant(error.to_string()))?;
        let gateway_service = NatsToken::new(gateway_service)
            .map_err(|error| CallbackHandoffRouteError::GatewayService(error.to_string()))?;
        let route = Self {
            tenant,
            gateway_service,
        };
        let _ = route.inbox_prefix()?;
        let _ = route.endpoint()?;
        Ok(route)
    }

    pub fn tenant(&self) -> &NatsToken {
        &self.tenant
    }

    pub fn gateway_service(&self) -> &NatsToken {
        &self.gateway_service
    }

    /// `{tenant}.connections.v1.service.{gateway}.CallbackHandoffService.DeliverCallback`
    pub fn subject(&self) -> String {
        format!(
            "{}.{CALLBACK_HANDOFF_SUBJECT_DOMAIN}.service.{}.{CALLBACK_HANDOFF_SERVICE_NAME}.{CALLBACK_DELIVER_METHOD}",
            self.tenant, self.gateway_service
        )
    }

    /// `_INBOX.{tenant}.service.{gateway}`. The edge connection must be
    /// created with this exact prefix so the receiver can confine replies.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, CallbackHandoffRouteError> {
        DottedNatsToken::new(format!("_INBOX.{}.service.{}", self.tenant, self.gateway_service))
            .map_err(|error| CallbackHandoffRouteError::Inbox(error.to_string()))
    }

    pub fn endpoint(&self) -> Result<EndpointBinding, CallbackHandoffRouteError> {
        let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{}.{CALLBACK_HANDOFF_SUBJECT_DOMAIN}.service.{}",
            self.tenant, self.gateway_service
        )))
        .map_err(|error| CallbackHandoffRouteError::Route(error.to_string()))?;
        let service = ServiceName::from_input(&ServiceNameInput::new(CALLBACK_HANDOFF_SERVICE_NAME))
            .map_err(|error| CallbackHandoffRouteError::Route(error.to_string()))?;
        let method = MethodName::from_input(&MethodNameInput::new(CALLBACK_DELIVER_METHOD))
            .map_err(|error| CallbackHandoffRouteError::Route(error.to_string()))?;
        EndpointBinding::new(&prefix, &service, method, DiscoveryMetadata::default())
            .map_err(|error| CallbackHandoffRouteError::Route(error.to_string()))
    }
}

/// The caller and tenant named by a delivered callback subject. These tokens
/// select a registration; they never become the callback session principal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackHandoffSubject {
    tenant: NatsToken,
    gateway_service: NatsToken,
}

impl CallbackHandoffSubject {
    pub fn parse(subject: &str) -> Result<Self, CallbackHandoffRouteError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [
            tenant,
            "connections",
            "v1",
            "service",
            gateway,
            CALLBACK_HANDOFF_SERVICE_NAME,
            CALLBACK_DELIVER_METHOD,
        ] = tokens[..]
        else {
            return Err(CallbackHandoffRouteError::Subject);
        };
        Ok(Self {
            tenant: NatsToken::new(tenant).map_err(|error| CallbackHandoffRouteError::Tenant(error.to_string()))?,
            gateway_service: NatsToken::new(gateway)
                .map_err(|error| CallbackHandoffRouteError::GatewayService(error.to_string()))?,
        })
    }

    pub fn tenant(&self) -> &NatsToken {
        &self.tenant
    }

    pub fn gateway_service(&self) -> &NatsToken {
        &self.gateway_service
    }

    pub fn route(&self) -> CallbackHandoffRoute {
        CallbackHandoffRoute {
            tenant: self.tenant.clone(),
            gateway_service: self.gateway_service.clone(),
        }
    }
}

/// Connects the trusted edge with the exact service-scoped reply inbox.
pub async fn connect_callback_edge(
    config: &trogon_nats::NatsConfig,
    connection_timeout: Duration,
    route: &CallbackHandoffRoute,
) -> Result<async_nats::Client, CallbackEdgeConnectError> {
    let inbox = route.inbox_prefix()?;
    Ok(trogon_nats::connect_with_inbox_prefix(config, connection_timeout, &inbox).await?)
}

/// Accepts only `_INBOX.{tenant}.service.{gateway}.{suffix}` with a
/// token-safe dotted suffix. The registration supplies both components.
pub(crate) fn scoped_reply_subject(
    reply: Option<&async_nats::Subject>,
    tenant: &str,
    gateway_service: &str,
) -> Option<async_nats::Subject> {
    let reply = reply?;
    let prefix = format!("_INBOX.{tenant}.service.{gateway_service}.");
    let suffix = reply.as_str().strip_prefix(&prefix)?;
    DottedNatsToken::new(suffix).ok()?;
    Some(reply.clone())
}
