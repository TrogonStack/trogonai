mod activity;
mod channel;
mod channel_rpc;
mod constants;
mod coordination;
#[cfg(test)]
pub(crate) use coordination::automatic_task_id;
mod directory;
mod job;
mod presence;
mod routes;
mod rpc;
mod runtime;
mod scheduler;
mod session_input;
mod tool_permission;
mod work;

use std::{num::NonZeroU32, sync::Arc};

use async_nats::jetstream;
use trogon_peer_nats::{
    PeerAccount, PeerRpcApplication, PeerTenant, PeerVault,
    peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig},
    serve_peer_rpc,
};
use trogon_peer_service::{ManagedPeerPolicy, PeerApplication, PeerService};
use trogon_session_plan::AgentRevisionHistoryConfig;
use trogon_team_nats::{HandoffControls, LiveTeamHierarchy, ManagedTeamAccess, ProjectTeamPolicy, TeamRoutes};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error};
use trogonai_proto::teams::{ProjectId, TeamScope, TenantId};

use runtime::Runtime;
pub(crate) use runtime::vault_key;

type Application = PeerRpcApplication<
    PeerJetStreamStore,
    ManagedPeerPolicy,
    Runtime,
    PeerVault,
    PeerVault,
    Runtime,
    ManagedPeerPolicy,
>;

pub(crate) struct Host {
    tenant: PeerTenant,
    project: ProjectId,
    store: PeerJetStreamStore,
    access: ManagedTeamAccess,
    vault: PeerVault,
    controls: HandoffControls,
    require_turn_retry_approval: bool,
    routes: TeamRoutes,
    inputs: Option<session_input::Inputs>,
    tools: Option<Box<tool_permission::Tools>>,
    coordination: Option<coordination::Coordination>,
    channels: channel::Channels,
    // One active host per tenant. Serialize operator decisions with the
    // check and append of each preparation. Authority lives in JetStream.
    preparation: tokio::sync::RwLock<()>,
    administrators: ProjectTeamPolicy<LiveTeamHierarchy>,
}

impl Host {
    pub(crate) fn with_turn_retry_approval(mut self) -> Self {
        self.require_turn_retry_approval = true;
        self
    }

    pub(crate) fn session_input_enabled(&self) -> bool {
        self.inputs.is_some()
    }

    pub(crate) async fn open(
        js: jetstream::Context,
        tenant: TenantId,
        project: ProjectId,
        registry: AgentRevisionHistoryConfig,
        capacity: NonZeroU32,
        key: [u8; 32],
    ) -> anyhow::Result<Self> {
        let account = PeerTenant::new(&tenant.value)?;
        let config = PeerStoreConfig::new(account.clone(), PeerStorageBudget::new(u64::from(capacity.get()))?);
        let store = PeerJetStreamStore::open(js.clone(), &config).await?;
        let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
        let administrators = ProjectTeamPolicy::open(tenant.clone(), &js, hierarchy).await?;
        let access = ManagedTeamAccess::open(js.clone(), tenant.clone(), project.clone(), registry, capacity).await?;
        let vault = PeerVault::open(js.clone(), &tenant.value, key, capacity).await?;
        let channels = channel::Channels::open(js.clone(), &tenant, capacity, key).await?;
        let routes = TeamRoutes::open(js.clone(), &tenant.value, capacity).await?;
        let controls = HandoffControls::open(js, &tenant.value, capacity).await?;
        Ok(Self {
            tenant: account,
            project,
            store,
            access,
            vault,
            controls,
            require_turn_retry_approval: false,
            routes,
            inputs: None,
            tools: None,
            coordination: None,
            channels,
            preparation: tokio::sync::RwLock::new(()),
            administrators,
        })
    }

    /// Deny unpinned legacy v1 Session owners during managed Session resolve.
    pub(crate) fn with_required_session_assignments(mut self) -> Self {
        self.access = self.access.with_required_session_assignments();
        self
    }

    pub(crate) async fn with_required_runtime_inventory(mut self) -> anyhow::Result<Self> {
        self.access = self.access.with_required_runtime_inventory().await?;
        Ok(self)
    }

    pub(crate) async fn register(
        self: &Arc<Self>,
        client: &async_nats::Client,
    ) -> anyhow::Result<async_nats::service::Service> {
        let account = PeerAccount::TenantAccount {
            tenant: self.tenant.clone(),
        };
        Ok(serve_peer_rpc(client, account, self.clone()).await?)
    }

    async fn admin(&self, caller: &TeamCaller, scope: &TeamScope) -> Result<(), Error> {
        self.administrators
            .authorize(caller.principal(), scope, TeamOperation::ManageHandoffs)
            .await
    }

    fn application(&self, policy: ManagedPeerPolicy) -> Application {
        PeerRpcApplication::new(
            PeerService::new(self.store.clone(), policy.clone(), Runtime),
            PeerApplication::new(
                self.store.clone(),
                policy.clone(),
                Runtime,
                self.vault.clone(),
                self.vault.clone(),
                Runtime,
                policy,
            )
            .single_message_batches(),
        )
    }
}

fn opaque(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && value.len() <= 128 && !value.chars().any(char::is_control)
}
