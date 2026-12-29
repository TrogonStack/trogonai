use super::super::operator_tests::provision_assigned_owner;
use super::{Setup, bucket};
use anyhow::Result;
use trogon_team_nats::{AcpSessionInventory, ProvisionedAcpSession, TeamDirectory};

const EXPIRY: u64 = 4_102_444_800_000;

impl Setup {
    pub(super) async fn provision_tool_runtime(&self) -> Result<()> {
        for name in [
            "TEAM_ACP_SESSIONS",
            "TEAM_DIRECTORY",
            "TEAM_TOOL_OPERATIONS",
            "TEAM_TOOL_GRANTS",
        ] {
            bucket(&self.js, name).await?;
        }
        let assignments = bucket(&self.js, "TEAM_SESSION_ASSIGNMENTS").await?;
        let sessions = self.js.get_key_value("TEAM_SESSIONS").await?;
        TeamDirectory::open(&self.js)
            .await?
            .register("demo", "shop", "checkout", "checkout")
            .await?;
        let acp = AcpSessionInventory::open(&self.js).await?;
        for caller in ["quinn", "remy"] {
            provision_assigned_owner(&sessions, &assignments, caller).await?;
            let managed = format!("managed-{caller}");
            acp.provision(&ProvisionedAcpSession {
                broker_account: "demo-broker".into(),
                agent_revision: 1,
                tenant_id: "demo".into(),
                project_id: "shop".into(),
                agent_id: caller.into(),
                namespace: "acp".into(),
                session_id: managed,
                installation_id: format!("installation-{caller}"),
                native_session_id: format!("session-{caller}"),
                caller_id: caller.into(),
                collaboration_ref: "checkout".into(),
                expires_at_ms: EXPIRY,
            })
            .await?;
        }
        Ok(())
    }
}
