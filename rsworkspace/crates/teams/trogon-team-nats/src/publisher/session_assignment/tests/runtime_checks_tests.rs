use std::num::NonZeroU64;

use super::*;
use crate::{
    AcpSessionInventory, ProvisionedAcpSession, TeamDirectory, TeamRuntimeInventory,
    constants::{TEAM_ACP_SESSIONS, TEAM_DIRECTORY},
};

fn provisioned(expires_at_ms: u64) -> ProvisionedAcpSession {
    ProvisionedAcpSession {
        broker_account: "ACCOUNTABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
        agent_revision: 1,
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        agent_id: "quinn".into(),
        namespace: "acp".into(),
        session_id: "managed-quinn".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "caller-quinn".into(),
        collaboration_ref: "checkout".into(),
        expires_at_ms,
    }
}

async fn open_runtime_fixture(
    session: &ProvisionedAcpSession,
) -> Result<(Fixture, TeamRuntimeInventory, NonZeroU64), Box<dyn std::error::Error>> {
    let fixture = open_fixture().await?;
    let js = fixture.broker.jetstream().await;
    for name in [TEAM_DIRECTORY, TEAM_ACP_SESSIONS] {
        js.create_key_value(kv::Config {
            bucket: name.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    }
    AcpSessionInventory::open(&js).await?.provision(session).await?;
    TeamDirectory::open(&js)
        .await?
        .register("demo", "shop", "checkout", "checkout")
        .await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    Ok((
        fixture,
        TeamRuntimeInventory::open(&js).await?,
        NonZeroU64::new(revision).ok_or("zero revision")?,
    ))
}

#[tokio::test]
async fn check_nonexclusive_matches_live_runtime_without_writing() -> TestResult {
    let (fixture, inventory, revision) = open_runtime_fixture(&provisioned(EXPIRES_AT_MS)).await?;
    let (plan, broker, launch) = (plan(), broker()?, launch()?);
    let check = async |expected| {
        inventory
            .check_nonexclusive(&plan, &broker, &launch, &fixture.assignments, expected)
            .await
    };
    let issued = check(revision).await?;
    assert_eq!(issued.runtime(), &runtime());
    assert_eq!(issued.revision(), revision.get());
    assert_eq!(issued.expires_at_ms, EXPIRES_AT_MS);
    assert_eq!(check(revision.saturating_add(1)).await, Err(TeamServiceError::Denied));
    assert_eq!(
        fixture.assignment_bucket.stream.get_info().await?.state.last_sequence,
        revision.get()
    );
    assert_eq!(fixture.session_bucket.stream.get_info().await?.state.last_sequence, 0);

    let js = fixture.broker.jetstream().await;
    let directory = TeamDirectory::open(&js).await?;
    let (_, current) = directory.resolve("demo", "shop", "checkout").await?;
    directory
        .revoke("demo", "shop", "checkout", "checkout", current)
        .await?;
    assert_eq!(check(revision).await, Err(TeamServiceError::NotFound));
    fixture
        .assignments
        .revoke(&plan, &broker, &launch, &runtime(), revision.get())
        .await?;
    assert_eq!(check(revision).await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn check_nonexclusive_denies_mismatched_or_shorter_acp_session() -> TestResult {
    let mut wrong = provisioned(EXPIRES_AT_MS);
    wrong.installation_id = "different".into();
    for session in [wrong, provisioned(EXPIRES_AT_MS - 1)] {
        let (fixture, inventory, revision) = open_runtime_fixture(&session).await?;
        assert_eq!(
            inventory
                .check_nonexclusive(&plan(), &broker()?, &launch()?, &fixture.assignments, revision)
                .await,
            Err(TeamServiceError::Denied)
        );
    }
    Ok(())
}
