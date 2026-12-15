//! The separately deployed revocation worker has no custody or validator access.
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_provider_gateway::provider_connection::commands::{RevokeProviderConnection, domain::ProviderConnectionId};
use trogon_provider_gateway::provider_connection::management::{
    ProviderConnectionManagement, ProviderConnectionManagementError as Error,
};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_connections::state::v1alpha1::state::State;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    RevokeConnectionRequest as Request, RevokeConnectionResponse as Confirmation,
};

use crate::connection_status::{Grant, PREFIX, STREAM, valid_scope};
use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

pub(crate) const METHOD: &str = "RevokeConnection";

// A status access file must never double as a write grant.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    revocations: Vec<Grant>,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        for grant in &policy.revocations {
            grant.validate()?;
        }
        Ok(policy)
    }
}

struct Revocations {
    access: PathBuf,
    management: ProviderConnectionManagement,
}

fn denied() -> ServiceFault {
    fault(Code::PERMISSION_DENIED, "connection revocation denied")
}

fn failed(error: Error) -> ServiceFault {
    match error {
        Error::Denied => denied(),
        Error::CommandConflict | Error::RevisionConflict { .. } => fault(Code::ABORTED, "refresh connection status"),
        Error::Revoke(_) => fault(Code::FAILED_PRECONDITION, "connection cannot be revoked"),
        _ => unavailable(),
    }
}

pub(crate) fn parse(request: &Request) -> Option<(CommandId, StreamPosition)> {
    let id = request.command_id.parse::<CommandId>().ok()?;
    if id.as_uuid().is_nil()
        || id.to_string() != request.command_id
        || !valid_scope(&request.parent_node_id, &request.connection_id)
    {
        return None;
    }
    Some((id, StreamPosition::new(NonZeroU64::new(request.expected_revision)?)))
}

pub(crate) fn matches(request: &Request, confirmation: &Confirmation) -> bool {
    confirmation.command_id == request.command_id
        && confirmation.connection_id == request.connection_id
        && confirmation.parent_node_id == request.parent_node_id
        && confirmation.revision > request.expected_revision
}

impl Revocations {
    async fn authorize(&self, caller: &Caller, request: &Request) -> Result<(), ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        if !policy
            .revocations
            .iter()
            .any(|grant| grant.allows(caller, &request.parent_node_id, &request.connection_id))
        {
            return Err(denied());
        }
        Ok(())
    }
}

impl settings_rpc::Operation for Revocations {
    const SERVICE: &'static str = "ProviderRevocationService";
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Permanently revokes provider connections";
    const TIMEOUT: Duration = Duration::from_secs(30);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid revocation command");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let (command_id, expected) = parse(&request).ok_or_else(invalid)?;
        let connection = ProviderConnectionId::parse(&request.connection_id).map_err(|_| invalid())?;
        self.authorize(caller, &request).await?;
        let recheck = self.authorize(caller, &request);
        let result = self
            .management
            .revoke_checked(
                &caller.tenant,
                command_id,
                expected,
                RevokeProviderConnection::new(connection),
                |state| {
                    let in_scope = matches!(state.state.as_ref(), Some(State::Present(current))
                    if current.configuration.parent.value == request.parent_node_id);
                    async move { in_scope && recheck.await.is_ok() }
                },
            )
            .await;
        // Losing access after dispatch cannot undo an already committed event.
        self.authorize(caller, &request).await?;
        let revision = result.map_err(failed)?.as_u64();
        encoding
            .encode(&Confirmation {
                parent_node_id: request.parent_node_id,
                connection_id: request.connection_id,
                command_id: request.command_id,
                revision,
            })
            .map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, SettingsError> {
    Policy::load(&access).await?;
    let management = ProviderConnectionManagement::open(async_nats::jetstream::new(client.clone()), STREAM, PREFIX)
        .await
        .map_err(|_| SettingsError::History)?;
    settings_rpc::serve(client, Revocations { access, management }).await
}
