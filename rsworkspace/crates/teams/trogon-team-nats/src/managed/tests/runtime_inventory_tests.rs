use super::*;
use crate::{AcpSessionInventory, ProvisionedAcpSession, TeamDirectory};

const EXPIRY: u64 = 4_102_444_800_000;

fn provisioned() -> ProvisionedAcpSession {
    ProvisionedAcpSession {
        broker_account: "broker".into(),
        agent_revision: 1,
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        agent_id: "sol".into(),
        namespace: "acp".into(),
        session_id: "managed-sol".into(),
        installation_id: "installation-sol".into(),
        native_session_id: "session-sol".into(),
        caller_id: "sol".into(),
        collaboration_ref: "checkout".into(),
        expires_at_ms: EXPIRY,
    }
}

async fn setup() -> TestResult<(Fixture, AcpSessionInventory, TeamDirectory)> {
    let mut fixture = Fixture::open().await?;
    for name in ["TEAM_DIRECTORY", "TEAM_ACP_SESSIONS"] {
        bucket(&fixture.js, name).await?;
    }
    pin_assignment(&fixture.js, &fixture.sessions).await?;
    let acp = AcpSessionInventory::open(&fixture.js).await?;
    let directory = TeamDirectory::open(&fixture.js).await?;
    fixture.access = fixture.access.with_required_runtime_inventory().await?;
    Ok((fixture, acp, directory))
}

#[tokio::test]
async fn either_owner_can_end_access_while_assignment_and_membership_stay_live() -> TestResult {
    for revoke_session in [true, false] {
        let (f, acp, directory) = setup().await?;
        assert!(f.access.resolve("sol").await.is_err());
        let session = provisioned();
        let revision = acp.provision(&session).await?;
        assert!(f.access.resolve("sol").await.is_err());
        let mapping = directory.register("demo", "shop", "checkout", "checkout").await?;
        assert_eq!(f.access.resolve("sol").await?.agent_id, "sol");
        assert_eq!(f.access.resolve("kit").await, Err(TeamServiceError::Denied));
        if revoke_session {
            acp.revoke(&session, revision).await?;
        } else {
            directory
                .revoke("demo", "shop", "checkout", "checkout", mapping)
                .await?;
        }
        assert!(f.access.resolve("sol").await.is_err());
        let replacement = ManagedTeamAccess::open(f.js.clone(), tenant(), project(), f.registry.clone(), capacity())
            .await?
            .with_required_runtime_inventory()
            .await?;
        assert!(replacement.resolve("sol").await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn independent_inventory_must_match_the_assignment_and_cover_its_deadline() -> TestResult {
    for session in [
        ProvisionedAcpSession {
            broker_account: "other".into(),
            ..provisioned()
        },
        ProvisionedAcpSession {
            agent_revision: 2,
            ..provisioned()
        },
        ProvisionedAcpSession {
            native_session_id: "different".into(),
            ..provisioned()
        },
        ProvisionedAcpSession {
            namespace: "other".into(),
            ..provisioned()
        },
        ProvisionedAcpSession {
            expires_at_ms: EXPIRY - 1,
            ..provisioned()
        },
        ProvisionedAcpSession {
            agent_id: "kit".into(),
            ..provisioned()
        },
    ] {
        let (f, acp, directory) = setup().await?;
        acp.provision(&session).await?;
        directory.register("demo", "shop", "checkout", "checkout").await?;
        assert_eq!(f.access.resolve("sol").await, Err(TeamServiceError::Denied));
    }
    Ok(())
}
