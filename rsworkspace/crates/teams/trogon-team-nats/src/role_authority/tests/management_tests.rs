use super::*;

fn member() -> TestResult<TeamCaller> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("member")?),
    ))
}

#[tokio::test]
async fn management_get_returns_the_exact_grant_revision_for_an_administrator() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let revision = fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester", "reviewer"], 25, 5_000))
        .await?;
    let view = fixture.management().get(&admin()?, "checkout", "sol", 1).await?;
    assert_eq!(
        view,
        RoleGrantView {
            agent_id: "sol".into(),
            agent_revision: 1,
            revision,
            roles: vec!["reviewer".into(), "tester".into()],
            capabilities: vec!["verify-payment".into()],
            claim_capacity: 25,
            expires_at: 5_000,
        }
    );
    assert_eq!(
        fixture.management().get(&admin()?, "checkout", "sol", 99).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.management().get(&admin()?, "checkout", "missing", 1).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.management().get(&member()?, "checkout", "sol", 1).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn management_reduce_shrinks_within_the_live_ceiling_and_refuses_elevation() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let prior = grant(&["tester", "reviewer"], 25, 5_000);
    let revision = fixture.publisher.assign(&plan("sol"), &prior).await?;
    let reduced = fixture
        .management()
        .reduce(
            &admin()?,
            &ReduceRoleGrant {
                team_id: "checkout".into(),
                agent_id: "sol".into(),
                agent_revision: 1,
                expected_revision: revision,
                roles: vec!["tester".into()],
                capabilities: vec!["verify-payment".into()],
                claim_capacity: 10,
                expires_at: 4_000,
            },
        )
        .await?;
    assert_eq!(reduced.roles, vec!["tester".to_owned()]);
    assert_eq!(reduced.claim_capacity, 10);
    assert_eq!(reduced.expires_at, 4_000);
    assert!(reduced.revision > revision);
    assert!(
        fixture
            .access
            .authorize("checkout", "sol", "tester", 10, 1_000)
            .await
            .is_ok()
    );
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "reviewer", 1, 1_000).await,
        Err(TeamServiceError::Denied)
    );

    let same = ReduceRoleGrant {
        team_id: "checkout".into(),
        agent_id: "sol".into(),
        agent_revision: 1,
        expected_revision: reduced.revision,
        roles: reduced.roles,
        capabilities: reduced.capabilities,
        claim_capacity: 10,
        expires_at: 4_000,
    };
    for rejected in [
        ReduceRoleGrant {
            roles: vec!["tester".into(), "reviewer".into()],
            ..same.clone()
        },
        ReduceRoleGrant {
            roles: vec!["tester".into(), "tester".into()],
            claim_capacity: 9,
            ..same.clone()
        },
        ReduceRoleGrant {
            capabilities: vec!["verify-payment".into(), "ship".into()],
            ..same.clone()
        },
        ReduceRoleGrant {
            claim_capacity: 11,
            ..same.clone()
        },
        ReduceRoleGrant {
            expires_at: 4_001,
            ..same.clone()
        },
        same,
    ] {
        assert_eq!(
            fixture.management().reduce(&admin()?, &rejected).await,
            Err(TeamServiceError::Denied)
        );
    }
    Ok(())
}

#[tokio::test]
async fn management_revoke_preserves_the_tombstone_and_refuses_recreation() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let desired = grant(&["tester"], 10, 5_000);
    let revision = fixture.publisher.assign(&plan("sol"), &desired).await?;
    assert_eq!(
        fixture
            .management()
            .revoke(
                &admin()?,
                &RevokeRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                },
            )
            .await?,
        revision
    );
    assert!(
        fixture
            .grants
            .entry(key("sol"))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.publisher.assign(&plan("sol"), &desired).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .management()
            .revoke(
                &admin()?,
                &RevokeRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                },
            )
            .await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn management_fails_closed_when_live_evidence_is_unavailable() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let revision = fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester"], 10, 5_000))
        .await?;
    fixture
        .hierarchy
        .put(
            format!(
                "projects.{}.{}",
                hex::encode(tenant().value),
                hex::encode(project().value)
            ),
            "offline".into(),
        )
        .await?;
    assert_eq!(
        fixture.management().get(&admin()?, "checkout", "sol", 1).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .management()
            .reduce(
                &admin()?,
                &ReduceRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                    roles: vec!["tester".into()],
                    capabilities: vec!["verify-payment".into()],
                    claim_capacity: 5,
                    expires_at: 4_000,
                },
            )
            .await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .management()
            .revoke(
                &admin()?,
                &RevokeRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                },
            )
            .await,
        Err(TeamServiceError::Denied)
    );

    fixture
        .hierarchy
        .put(
            format!(
                "projects.{}.{}",
                hex::encode(tenant().value),
                hex::encode(project().value)
            ),
            "live".into(),
        )
        .await?;
    fixture.remove_sol().await?;
    assert_eq!(
        fixture
            .management()
            .reduce(
                &admin()?,
                &ReduceRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                    roles: vec!["tester".into()],
                    capabilities: vec!["verify-payment".into()],
                    claim_capacity: 5,
                    expires_at: 4_000,
                },
            )
            .await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .management()
            .revoke(
                &admin()?,
                &RevokeRoleGrant {
                    team_id: "checkout".into(),
                    agent_id: "sol".into(),
                    agent_revision: 1,
                    expected_revision: revision,
                },
            )
            .await?,
        revision
    );
    Ok(())
}
