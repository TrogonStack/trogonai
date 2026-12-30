//! Provision the two owner records separately from the packaged Team host.

use async_nats::jetstream::Context;
use trogon_session_plan::ManagedReadyPlanIdentity;
use trogon_team_nats::{
    AcpSessionInventory, ProvisionedAcpSession, TeamDirectory, TeamRuntimeInventory, TrustedTeamSessionRuntime,
    VerifiedBrokerAccount,
};

use super::{Broker, bucket, mapping};

pub(super) fn host(broker: &Broker) -> tokio::process::Command {
    let mut command = broker.host();
    command.arg("--require-runtime-inventory");
    command
}

pub(super) async fn provision(
    js: &Context,
    account: &str,
    lead: &ManagedReadyPlanIdentity,
    review: &ManagedReadyPlanIdentity,
) -> (TrustedTeamSessionRuntime, TrustedTeamSessionRuntime) {
    for name in ["TEAM_DIRECTORY", "TEAM_ACP_SESSIONS"] {
        js.create_key_value(bucket(name)).await.unwrap();
    }
    let broker = VerifiedBrokerAccount::from_verified(account).unwrap();
    let directory = TeamDirectory::open(js).await.unwrap();
    directory
        .register("demo", &lead.project_id().value, "checkout", "checkout")
        .await
        .unwrap();
    let sessions = AcpSessionInventory::open(js).await.unwrap();
    let runtime = TeamRuntimeInventory::open(js).await.unwrap();
    let issue = async |caller: &str, plan: &ManagedReadyPlanIdentity| {
        let fixture = mapping(caller);
        sessions
            .provision(&ProvisionedAcpSession {
                broker_account: account.into(),
                agent_revision: plan.agent_revision().revision_number,
                tenant_id: fixture.tenant_id,
                project_id: plan.project_id().value.clone(),
                agent_id: plan.agent_revision().agent_id.clone(),
                namespace: plan.session_key().namespace().as_str().into(),
                session_id: plan.session_key().session_id().into(),
                caller_id: fixture.caller_id,
                installation_id: fixture.installation_id,
                native_session_id: fixture.native_session_id,
                collaboration_ref: fixture.collaboration_ref,
                expires_at_ms: u64::MAX,
            })
            .await
            .unwrap();
    };
    issue("quinn", lead).await;
    issue("remy", review).await;
    let other = VerifiedBrokerAccount::from_verified("another-broker").unwrap();
    assert!(runtime.resolve(lead, &other, "demo", "quinn", u64::MAX).await.is_err());
    assert!(runtime.resolve(lead, &broker, "demo", "remy", u64::MAX).await.is_err());
    (
        runtime.resolve(lead, &broker, "demo", "quinn", u64::MAX).await.unwrap(),
        runtime
            .resolve(review, &broker, "demo", "remy", u64::MAX)
            .await
            .unwrap(),
    )
}
