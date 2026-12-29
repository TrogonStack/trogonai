use std::{future::Future, pin::Pin, sync::Arc};

use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceErrorCode, ServiceFault,
    ServiceName, ServiceNameInput, ServiceVersion, ServiceVersionInput, SubjectPrefix, SubjectPrefixInput,
    serve_named_admitted,
};
use trogon_peer::{CallerId, TenantId, TrustedPeerOwner};
use trogon_peer_nats::{PeerAccount, PeerIngress, PeerReplySubject, PeerRpcServeError};
use trogon_team_rpc::{
    TEAM_CHANNEL_AGENT_METHODS, TEAM_CHANNEL_SERVICE_NAME, TEAM_INPUT_AGENT_METHODS, TEAM_INPUT_SERVICE_NAME,
    TEAM_JOB_AGENT_METHODS, TEAM_JOB_SERVICE_NAME, TEAM_TOOL_PERMISSION_AGENT_METHODS,
    TEAM_TOOL_PERMISSION_SERVICE_NAME, TEAM_WORK_AGENT_METHODS, TEAM_WORK_SERVICE_NAME,
};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{
    google::rpc::{Code, Status},
    nats::micro::v1alpha1::{ContentType as ServiceContentType, ServiceOptions},
};

use super::Host;

#[derive(Clone, Copy)]
enum AgentService {
    Channel,
    Work,
    Job,
    Input,
    ToolPermission,
}

impl AgentService {
    fn name(self) -> &'static str {
        match self {
            Self::Channel => TEAM_CHANNEL_SERVICE_NAME,
            Self::Work => TEAM_WORK_SERVICE_NAME,
            Self::Job => TEAM_JOB_SERVICE_NAME,
            Self::Input => TEAM_INPUT_SERVICE_NAME,
            Self::ToolPermission => TEAM_TOOL_PERMISSION_SERVICE_NAME,
        }
    }

    fn methods(self) -> &'static [&'static str] {
        match self {
            Self::Channel => &TEAM_CHANNEL_AGENT_METHODS,
            Self::Work => &TEAM_WORK_AGENT_METHODS,
            Self::Job => &TEAM_JOB_AGENT_METHODS,
            Self::Input => &TEAM_INPUT_AGENT_METHODS,
            Self::ToolPermission => &TEAM_TOOL_PERMISSION_AGENT_METHODS,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Channel => "Hosted Agent team channel operations",
            Self::Work => "Hosted Agent team work operations",
            Self::Job => "Hosted Agent team job operations",
            Self::Input => "Hosted Agent team review choices",
            Self::ToolPermission => "Hosted Agent team tool permissions",
        }
    }

    fn expected_encoding_message(self) -> &'static str {
        match self {
            Self::Channel => "expected a protobuf channel request",
            Self::Work => "expected a protobuf work request",
            Self::Job => "expected a protobuf job request",
            Self::Input => "expected a protobuf review request",
            Self::ToolPermission => "expected a protobuf tool permission request",
        }
    }
}

impl Host {
    /// Register Agent TeamChannelService endpoints on authenticated Peer subjects.
    ///
    /// Application dispatch is `agent_channel`; this transport only admits the
    /// subject-derived owner and forwards the raw protobuf body.
    pub(crate) async fn register_channels(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        self.register_agent_service(client, AgentService::Channel).await
    }

    /// Register Agent TeamWorkService endpoints on authenticated Peer subjects.
    ///
    /// Application dispatch is `agent_work`; this transport only admits the
    /// subject-derived owner and forwards the raw protobuf body.
    pub(crate) async fn register_work(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        self.register_agent_service(client, AgentService::Work).await
    }

    /// Register Agent TeamJobService endpoints on authenticated Peer subjects.
    ///
    /// Application dispatch is `agent_job`; this transport only admits the
    /// subject-derived owner and forwards the raw protobuf body.
    pub(crate) async fn register_jobs(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        self.register_agent_service(client, AgentService::Job).await
    }

    pub(crate) async fn register_session_input(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        anyhow::ensure!(self.session_input_enabled(), "session input disabled");
        self.register_agent_service(client, AgentService::Input).await
    }

    pub(crate) async fn register_tool_permissions(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        anyhow::ensure!(self.tool_permissions_enabled(), "session tool permissions disabled");
        self.register_agent_service(client, AgentService::ToolPermission).await
    }

    async fn register_agent_service(
        self: &Arc<Self>,
        client: &async_nats::Client,
        service: AgentService,
    ) -> anyhow::Result<async_nats::service::Service> {
        let account = PeerAccount::TenantAccount {
            tenant: self.tenant.clone(),
        };
        Ok(serve_agent_rpc(client, account, self.clone(), service).await?)
    }
}

async fn serve_agent_rpc(
    client: &async_nats::Client,
    account: PeerAccount,
    host: Arc<Host>,
    service: AgentService,
) -> Result<async_nats::service::Service, PeerRpcServeError> {
    let prefix = match &account {
        PeerAccount::TenantAccount { .. } => "peer.v1".to_owned(),
        PeerAccount::SharedFixture { tenant } => format!("{}.peer.v1", tenant.as_str()),
    };
    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(prefix.as_str()))?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(service.name()))?,
        ServiceVersion::from_input(&ServiceVersionInput::new(env!("CARGO_PKG_VERSION")))?,
    )
    .with_description(service.description());
    let mut endpoints = Vec::new();
    for &method in service.methods() {
        endpoints.push(NamedAdmittedEndpoint {
            method_name: MethodName::from_input(&MethodNameInput::new(method))?,
            metadata: DiscoveryMetadata::default(),
            subject: ServerSubjectPattern::new(&format!("{}.*.{}.{method}", prefix.as_str(), service.name(),))?,
            admission: Box::new(AgentAdmission {
                ingress: PeerIngress::new(account.clone()),
                service,
                method,
                host: host.clone(),
            }),
        });
    }
    Ok(serve_named_admitted(
        client,
        &descriptor,
        ServiceOptions {
            content_type: ServiceContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        },
        endpoints,
    )
    .await?)
}

struct AgentAdmission {
    ingress: PeerIngress,
    service: AgentService,
    method: &'static str,
    host: Arc<Host>,
}

impl EndpointAdmission for AgentAdmission {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let (principal, terminal) = self.ingress.parse_bound(metadata.subject, self.service.name()).ok()?;
        if terminal != self.method {
            return None;
        }
        PeerReplySubject::parse_for(&principal, metadata.reply?).ok()?;
        let owner = TrustedPeerOwner::new(
            TenantId::new(principal.tenant().as_str()).ok()?,
            CallerId::new(principal.caller().as_str()).ok()?,
        );
        Some(Box::new(AuthorizedHandler {
            host: self.host.as_ref(),
            owner,
            service: self.service,
            method: self.method,
        }))
    }
}

struct AuthorizedHandler<'a> {
    host: &'a Host,
    owner: TrustedPeerOwner,
    service: AgentService,
    method: &'static str,
}

impl EndpointHandler for AuthorizedHandler<'_> {
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            // Identity comes only from the admitted subject. Never decode actor
            // from the payload; the proto carries none and Host dispatch owns body parsing.
            if encoding != ContentType::Protobuf {
                return Err(ServiceFault::invalid_argument(self.service.expected_encoding_message()));
            }
            match self.service {
                AgentService::Channel => self.host.agent_channel(&self.owner, self.method, bytes).await,
                AgentService::Work => self.host.agent_work(&self.owner, self.method, bytes).await,
                AgentService::Job => self.host.agent_job(&self.owner, self.method, bytes).await,
                AgentService::Input => self.host.worker_input(&self.owner, self.method, bytes).await,
                AgentService::ToolPermission => self.host.worker_tool_permission(&self.owner, self.method, bytes).await,
            }
            .map_err(|error| agent_fault(self.service, error))
        })
    }
}

fn agent_fault(service: AgentService, error: Error) -> ServiceFault {
    let kind = match service {
        AgentService::Channel => "channel",
        AgentService::Work => "work",
        AgentService::Job => "job",
        AgentService::Input => "review",
        AgentService::ToolPermission => "tool permission",
    };
    let (code, message) = match error {
        Error::InvalidInput => (Code::INVALID_ARGUMENT, format!("invalid {kind} request")),
        Error::Conflict => (Code::ABORTED, format!("{kind} revision or request conflict")),
        Error::NotFound => (Code::NOT_FOUND, format!("{kind} not found")),
        Error::Unavailable | Error::InvalidHistory => (Code::UNAVAILABLE, format!("{kind} unavailable")),
        Error::HistoryLimit => (Code::RESOURCE_EXHAUSTED, format!("{kind} history limit reached")),
        _ => (Code::PERMISSION_DENIED, format!("{kind} access denied")),
    };
    ServiceFault::with_code(
        ServiceErrorCode::new(code.to_i32()).unwrap_or(ServiceErrorCode::INTERNAL),
        Status {
            message,
            ..Default::default()
        },
    )
}
