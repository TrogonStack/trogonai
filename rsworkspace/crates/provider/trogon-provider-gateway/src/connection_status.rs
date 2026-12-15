//! One read-only workload with access to protected connection history.
//! It never needs the custody inventory, release service, or validation receipts.
use std::path::{Path, PathBuf};

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_identity_types::SubjectPrincipal;
use trogon_provider_gateway::provider_connection::commands::domain::ProviderConnectionId;
use trogon_provider_gateway::provider_connection::management::ProviderConnectionManagement;
use trogon_secrets_client::TenantAccount;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_connections::{
    state::v1alpha1::state::State, v1alpha1::ProviderConnectionLifecycle as Lifecycle,
};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    GetConnectionStatusRequest as Query, GetConnectionStatusResponse as View,
};

use crate::settings_reader::{self, Caller, ReaderError, fault, unavailable};

pub(crate) const METHOD: &str = "GetConnectionStatus";
pub(crate) const STREAM: &str = "PROVIDER_CONNECTIONS";
pub(crate) const PREFIX: &str = "model-access.events.provider-connections";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    connections: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    tenant: String,
    person: String,
    project: String,
    connection_id: String,
}

pub(crate) fn valid_scope(project: &str, connection: &str) -> bool {
    (1..=256).contains(&project.len())
        && (1..=256).contains(&connection.len())
        && !connection.contains(['.', '*', '>'])
        && !connection.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

pub(crate) fn matches(query: &Query, view: &View) -> bool {
    view.parent_node_id == query.parent_node_id
        && view.connection_id == query.connection_id
        && view.revision > 0
        && matches!(
            view.lifecycle.as_known(),
            Some(Lifecycle::Pending | Lifecycle::Active | Lifecycle::Revoked)
        )
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, ReaderError> {
        let policy: Self = settings_reader::load_policy(path).await?;
        for row in &policy.connections {
            TenantAccount::parse(&row.tenant).map_err(|_| ReaderError::Policy)?;
            SubjectPrincipal::from_tokens("person", &row.person).map_err(|_| ReaderError::Policy)?;
            if !valid_scope(&row.project, &row.connection_id) {
                return Err(ReaderError::Policy);
            }
        }
        Ok(policy)
    }
}

struct Status {
    access: PathBuf,
    management: ProviderConnectionManagement,
}

impl Status {
    async fn authorize(&self, caller: &Caller, request: &Query) -> Result<(), ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        if !policy.connections.iter().any(|row| {
            row.tenant == caller.tenant.as_str()
                && row.person == caller.person.id().as_str()
                && row.project == request.parent_node_id
                && row.connection_id == request.connection_id
        }) {
            return Err(fault(Code::PERMISSION_DENIED, "connection status access denied"));
        }
        Ok(())
    }
}

impl settings_reader::Reader for Status {
    const SERVICE: &'static str = "ProviderConnectionStatusService";
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Reads provider connection status for Provider Settings";

    async fn read(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid connection status scope");
        let request: Query = encoding.decode(bytes).map_err(|_| invalid())?;
        if !valid_scope(&request.parent_node_id, &request.connection_id) {
            return Err(invalid());
        }
        let id = ProviderConnectionId::parse(&request.connection_id).map_err(|_| invalid())?;
        self.authorize(caller, &request).await?;
        let snapshot = self
            .management
            .read(&caller.tenant, &id)
            .await
            .map_err(|_| unavailable())?;
        self.authorize(caller, &request).await?;
        // A stale grant for a different parent must look the same as an absent connection.
        let missing = || fault(Code::NOT_FOUND, "connection unavailable in this project");
        let Some(State::Present(connection)) = snapshot.state.state.as_ref() else {
            return Err(missing());
        };
        if connection.configuration.parent.value != request.parent_node_id {
            return Err(missing());
        }
        let view = View {
            parent_node_id: connection.configuration.parent.value.clone(),
            connection_id: connection.id.value.clone(),
            lifecycle: connection.lifecycle,
            revision: snapshot.revision.ok_or_else(unavailable)?.as_u64(),
        };
        if !matches(&request, &view) {
            return Err(unavailable());
        }
        encoding.encode(&view).map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, ReaderError> {
    Policy::load(&access).await?;
    let management = ProviderConnectionManagement::open(async_nats::jetstream::new(client.clone()), STREAM, PREFIX)
        .await
        .map_err(|_| ReaderError::History)?;
    settings_reader::serve(client, Status { access, management }).await
}
