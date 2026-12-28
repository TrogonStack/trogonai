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
use trogon_team_rpc::{TEAM_CHANNEL_AGENT_METHODS, TEAM_CHANNEL_SERVICE_NAME};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{
    google::rpc::{Code, Status},
    nats::micro::v1alpha1::{ContentType as ServiceContentType, ServiceOptions},
};

use super::Host;

impl Host {
    /// Register Agent TeamChannelService endpoints on authenticated Peer subjects.
    ///
    /// Application dispatch is `agent_channel`; this transport only admits the
    /// subject-derived owner and forwards the raw protobuf body.
    pub(crate) async fn register_channels(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        let account = PeerAccount::TenantAccount {
            tenant: self.tenant.clone(),
        };
        Ok(serve_channel_rpc(client, account, self.clone()).await?)
    }
}

async fn serve_channel_rpc(
    client: &async_nats::Client,
    account: PeerAccount,
    host: Arc<Host>,
) -> Result<async_nats::service::Service, PeerRpcServeError> {
    let prefix = match &account {
        PeerAccount::TenantAccount { .. } => "peer.v1".to_owned(),
        PeerAccount::SharedFixture { tenant } => format!("{}.peer.v1", tenant.as_str()),
    };
    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(prefix.as_str()))?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(TEAM_CHANNEL_SERVICE_NAME))?,
        ServiceVersion::from_input(&ServiceVersionInput::new(env!("CARGO_PKG_VERSION")))?,
    )
    .with_description("Hosted Agent team channel operations");
    let mut endpoints = Vec::new();
    for method in TEAM_CHANNEL_AGENT_METHODS {
        endpoints.push(NamedAdmittedEndpoint {
            method_name: MethodName::from_input(&MethodNameInput::new(method))?,
            metadata: DiscoveryMetadata::default(),
            subject: ServerSubjectPattern::new(
                &format!("{}.*.{TEAM_CHANNEL_SERVICE_NAME}.{method}", prefix.as_str(),),
            )?,
            admission: Box::new(ChannelAdmission {
                ingress: PeerIngress::new(account.clone()),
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

struct ChannelAdmission {
    ingress: PeerIngress,
    method: &'static str,
    host: Arc<Host>,
}

impl EndpointAdmission for ChannelAdmission {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let (principal, terminal) = self
            .ingress
            .parse_bound(metadata.subject, TEAM_CHANNEL_SERVICE_NAME)
            .ok()?;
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
            method: self.method,
        }))
    }
}

struct AuthorizedHandler<'a> {
    host: &'a Host,
    owner: TrustedPeerOwner,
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
            // from the payload; the proto carries none and agent_channel owns body parsing.
            if encoding != ContentType::Protobuf {
                return Err(ServiceFault::invalid_argument("expected a protobuf channel request"));
            }
            self.host
                .agent_channel(&self.owner, self.method, bytes)
                .await
                .map_err(channel_fault)
        })
    }
}

fn channel_fault(error: Error) -> ServiceFault {
    let (code, message) = match error {
        Error::InvalidInput => (Code::INVALID_ARGUMENT, "invalid channel request"),
        Error::Conflict => (Code::ABORTED, "channel revision or request conflict"),
        Error::NotFound => (Code::NOT_FOUND, "channel not found"),
        Error::Unavailable | Error::InvalidHistory => (Code::UNAVAILABLE, "channel unavailable"),
        Error::HistoryLimit => (Code::RESOURCE_EXHAUSTED, "channel history limit reached"),
        _ => (Code::PERMISSION_DENIED, "channel access denied"),
    };
    ServiceFault::with_code(
        ServiceErrorCode::new(code.to_i32()).unwrap_or(ServiceErrorCode::INTERNAL),
        Status {
            message: message.into(),
            ..Default::default()
        },
    )
}
