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

use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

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
pub(crate) struct Grant {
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

impl Grant {
    pub(crate) fn validate(&self) -> Result<(), SettingsError> {
        TenantAccount::parse(&self.tenant).map_err(|_| SettingsError::Policy)?;
        SubjectPrincipal::from_tokens("person", &self.person).map_err(|_| SettingsError::Policy)?;
        if !valid_scope(&self.project, &self.connection_id) {
            return Err(SettingsError::Policy);
        }
        Ok(())
    }

    pub(crate) fn allows(&self, caller: &Caller, project: &str, connection: &str) -> bool {
        self.tenant == caller.tenant.as_str()
            && self.person == caller.person.id().as_str()
            && self.project == project
            && self.connection_id == connection
    }
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        for grant in &policy.connections {
            grant.validate()?;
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
        if !policy
            .connections
            .iter()
            .any(|row| row.allows(caller, &request.parent_node_id, &request.connection_id))
        {
            return Err(fault(Code::PERMISSION_DENIED, "connection status access denied"));
        }
        Ok(())
    }
}

impl settings_rpc::Operation for Status {
    const SERVICE: &'static str = "ProviderConnectionStatusService";
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Reads provider connection status for Provider Settings";

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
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
) -> Result<async_nats::service::Service, SettingsError> {
    Policy::load(&access).await?;
    let management = ProviderConnectionManagement::open(async_nats::jetstream::new(client.clone()), STREAM, PREFIX)
        .await
        .map_err(|_| SettingsError::History)?;
    settings_rpc::serve(client, Status { access, management }).await
}
