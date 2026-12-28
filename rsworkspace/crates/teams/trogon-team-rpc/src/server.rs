use std::sync::Arc;

use grpc_nats_micro::{
    DiscoveryMetadata, MethodName, MethodNameInput, NamedAdmittedEndpoint, ServerSubjectPattern, ServiceDescriptor,
    ServiceName, ServiceNameInput, ServiceVersion, ServiceVersionInput, serve_named_admitted,
};
use trogon_nats::NatsToken;
use trogon_team_service::{AgentDirectory, ScopedTeamStore, TeamPolicy, TeamService};
use trogonai_proto::nats::micro::v1alpha1::{ContentType, ServiceOptions};
use trogonai_proto::teams::TenantId;

use crate::admission::{Admission, Method};
use crate::constants::SERVICE;

#[derive(Debug, thiserror::Error)]
pub enum TeamRpcServeError {
    #[error("invalid team tenant token")]
    Tenant(#[from] trogon_nats::SubjectTokenViolationError),
    #[error("invalid team RPC service name")]
    Name(#[from] grpc_nats_micro::ServiceNameError),
    #[error("invalid team RPC version")]
    Version(#[from] grpc_nats_micro::ServiceVersionError),
    #[error("invalid team RPC method")]
    Method(#[from] grpc_nats_micro::MethodNameError),
    #[error("invalid team RPC subscription")]
    Pattern(#[from] grpc_nats_micro::ServerSubjectPatternError),
    #[error("team RPC registration failed")]
    Serve(#[from] grpc_nats_micro::ServeError),
}

/// Registers one tenant's membership endpoints on an ACL-enforced shared account.
pub async fn serve_team_rpc<S, P, D>(
    client: &async_nats::Client,
    tenant: TenantId,
    service: Arc<TeamService<S, P, D>>,
) -> Result<async_nats::service::Service, TeamRpcServeError>
where
    S: ScopedTeamStore + Send + Sync + 'static,
    P: TeamPolicy + Send + Sync + 'static,
    D: AgentDirectory + Send + Sync + 'static,
{
    let tenant = NatsToken::new(&tenant.value)?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(SERVICE))?,
        ServiceVersion::from_input(&ServiceVersionInput::new(env!("CARGO_PKG_VERSION")))?,
    )
    .with_description("Manages Agent membership in project teams");
    let mut endpoints = Vec::new();
    for method in Method::ALL {
        let terminal = method.terminal();
        endpoints.push(NamedAdmittedEndpoint {
            method_name: MethodName::from_input(&MethodNameInput::new(terminal))?,
            subject: ServerSubjectPattern::new(&format!("{tenant}.teams.v1.*.*.{SERVICE}.{terminal}"))?,
            metadata: DiscoveryMetadata::default(),
            admission: Box::new(Admission {
                tenant: tenant.clone(),
                method,
                service: service.clone(),
            }),
        });
    }

    let options = ServiceOptions {
        content_type: ContentType::CONTENT_TYPE_PROTOBUF.into(),
        ..Default::default()
    };
    Ok(serve_named_admitted(client, &descriptor, options, endpoints).await?)
}
