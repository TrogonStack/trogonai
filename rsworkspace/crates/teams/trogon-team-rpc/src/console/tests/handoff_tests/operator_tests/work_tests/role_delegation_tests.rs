use super::*;
use crate::console::constants::DELEGATION;
use std::time::Duration;
use trogon_team::{OperatorId, RolePolicyActor, RolePolicyEvent};

fn get(agent: &str) -> GetDelegationRequest {
    GetDelegationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: agent.into() }.into(),
        agent_revision: Some(1),
    }
}

async fn read_delegation(app: &Router, operator: &Operator, agent: &str) -> Result<GetDelegationResponse> {
    let wire = send(app, operator, DELEGATION, "GetDelegation", &get(agent), StatusCode::OK).await?;
    Ok(GetDelegationResponse::decode_from_slice(&wire)?)
}

fn expires_at_ms(ttl_ms: i64) -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp_millis() + ttl_ms)?)
}

fn required_revision(value: Option<u64>) -> Result<u64> {
    value.ok_or_else(|| anyhow::anyhow!("missing policy revision"))
}

#[tokio::test]
async fn signed_admin_grants_reduces_and_revokes_within_an_independent_ceiling() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;

    let ordinary = setup.configured_work_host(true).await?;
    send(
        &operator.router(&setup, &ordinary),
        &operator,
        DELEGATION,
        "GetDelegation",
        &get("remy"),
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert_eq!(
        operator.activity(&setup, &ordinary).await?.can_manage_delegations,
        Some(false)
    );
    drop(ordinary);
    let read_only = setup.role_policy_host(false).await?;
    assert_eq!(
        operator.activity(&setup, &read_only).await?.can_manage_delegations,
        Some(false)
    );
    send(
        &operator.router(&setup, &read_only),
        &operator,
        DELEGATION,
        "GetDelegation",
        &get("remy"),
        StatusCode::NOT_FOUND,
    )
    .await?;
    drop(read_only);

    let host = setup.role_policy_host(true).await?;
    let app = operator.router(&setup, &host);
    assert_eq!(
        operator.activity(&setup, &host).await?.can_manage_delegations,
        Some(true)
    );
    setup.set_grant("remy", &["verify"], 3, 300_000).await?;
    let ceiling = setup
        .publish_role_ceiling("remy", 1, &["reviewer"], &["verify", "other"], 10, "policy-owner")
        .await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let remy = broker.work("remy").await?;
    assert!(remy.list_eligible_work(&list()).await.is_err_and(denied));

    let empty = read_delegation(&app, &operator, "remy").await?;
    assert_eq!(empty.policy_revision, Some(ceiling));
    assert!(empty.grant.as_option().is_none());
    assert_eq!(empty.closed, Some(false));
    assert_eq!(empty.can_modify_grant, Some(true));
    let ceiling_bound = empty
        .ceiling
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("missing ceiling"))?;
    assert_eq!(ceiling_bound.roles, ["reviewer"]);
    assert_eq!(ceiling_bound.claim_capacity, Some(10));

    let mut foreign = get("remy");
    foreign.project_id = ProjectId { value: "other".into() }.into();
    send(
        &app,
        &operator,
        DELEGATION,
        "GetDelegation",
        &foreign,
        StatusCode::FORBIDDEN,
    )
    .await?;

    let grant = GrantDelegationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
        expected_revision: Some(ceiling),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(5),
        expires_at_ms: Some(expires_at_ms(120_000)?),
    };
    let mut incomplete = grant.clone();
    incomplete.claim_capacity = None;
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &incomplete,
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let mut duplicate = grant.clone();
    duplicate.roles.push("reviewer".into());
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &duplicate,
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let mut elevated = grant.clone();
    elevated.claim_capacity = Some(20);
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &elevated,
        StatusCode::FORBIDDEN,
    )
    .await?;
    let granted = send(&app, &operator, DELEGATION, "GrantDelegation", &grant, StatusCode::OK).await?;
    let granted = GrantDelegationResponse::decode_from_slice(&granted)?;
    let granted_revision = required_revision(granted.policy_revision)?;
    assert!(granted_revision > ceiling);
    let live = granted
        .grant
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("missing grant"))?;
    assert_eq!(live.roles, ["reviewer"]);
    assert_eq!(live.capabilities, ["verify"]);
    assert_eq!(live.claim_capacity, Some(5));
    assert_eq!(remy.list_eligible_work(&list()).await?, expected_offers(1));

    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &grant,
        StatusCode::CONFLICT,
    )
    .await?;

    let mut stale = get("remy");
    stale.agent_revision = Some(2);
    let other = send(&app, &operator, DELEGATION, "GetDelegation", &stale, StatusCode::OK).await?;
    let missing_pin = GetDelegationResponse::decode_from_slice(&other)?;
    assert_eq!(missing_pin.policy_revision, Some(0));
    assert!(missing_pin.grant.as_option().is_none());
    assert!(missing_pin.ceiling.as_option().is_none());

    let mut reduce = ReduceDelegationRequest {
        project_id: grant.project_id.clone(),
        team_id: grant.team_id.clone(),
        agent_id: grant.agent_id.clone(),
        agent_revision: grant.agent_revision,
        expected_revision: Some(granted_revision),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(6),
        expires_at_ms: live.expires_at_ms,
    };
    send(
        &app,
        &operator,
        DELEGATION,
        "ReduceDelegation",
        &reduce,
        StatusCode::FORBIDDEN,
    )
    .await?;
    reduce.claim_capacity = Some(2);
    reduce.expires_at_ms = Some(expires_at_ms(60_000)?);
    let cut = send(&app, &operator, DELEGATION, "ReduceDelegation", &reduce, StatusCode::OK).await?;
    let cut = ReduceDelegationResponse::decode_from_slice(&cut)?;
    let cut_revision = required_revision(cut.policy_revision)?;
    assert!(cut_revision > granted_revision);
    assert!(remy.list_eligible_work(&list()).await?.offers.is_empty());
    assert_eq!(
        cut.grant
            .as_option()
            .ok_or_else(|| anyhow::anyhow!("missing reduced grant"))?
            .claim_capacity,
        Some(2)
    );

    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    send(
        &app,
        &operator,
        DELEGATION,
        "GetDelegation",
        &get("remy"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    send(
        &app,
        &operator,
        DELEGATION,
        "ReduceDelegation",
        &reduce,
        StatusCode::FORBIDDEN,
    )
    .await?;
    operator.activity(&setup, &host).await?;

    let mut revoke = RevokeDelegationRequest {
        project_id: grant.project_id.clone(),
        team_id: grant.team_id.clone(),
        agent_id: grant.agent_id.clone(),
        agent_revision: grant.agent_revision,
        expected_revision: Some(granted_revision),
    };
    send(
        &app,
        &operator,
        DELEGATION,
        "RevokeDelegation",
        &revoke,
        StatusCode::CONFLICT,
    )
    .await?;
    revoke.expected_revision = Some(cut_revision);
    let cleared = send(&app, &operator, DELEGATION, "RevokeDelegation", &revoke, StatusCode::OK).await?;
    let cleared = RevokeDelegationResponse::decode_from_slice(&cleared)?;
    assert!(cleared.grant.as_option().is_none());
    let cleared_revision = required_revision(cleared.policy_revision)?;
    assert!(cleared_revision > cut_revision);

    let after = read_delegation(&app, &operator, "remy").await?;
    assert!(after.grant.as_option().is_none());
    assert!(
        after.ceiling.as_option().is_some(),
        "independent ceiling stays current after revoke"
    );
    assert_eq!(after.can_modify_grant, Some(true));
    assert_eq!(after.policy_revision, Some(cleared_revision));
    assert!(remy.list_eligible_work(&list()).await.is_err_and(denied));

    let actor = operator
        .proxy
        .authenticate(&operator.headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    let operator_id = OperatorId::new(actor.principal_id().as_str())?;

    // Stale operator revision cannot restore the grant under the live ceiling.
    let mut restore = grant.clone();
    restore.expected_revision = Some(cut_revision);
    restore.expires_at_ms = Some(expires_at_ms(120_000)?);
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &restore,
        StatusCode::CONFLICT,
    )
    .await?;

    // A lost ceiling (other Agent revision) cannot authorize restoration.
    let mut lost = restore.clone();
    lost.agent_revision = Some(2);
    lost.expected_revision = Some(cleared_revision);
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &lost,
        StatusCode::FORBIDDEN,
    )
    .await?;
    let mut other_pin = get("remy");
    other_pin.agent_revision = Some(2);
    let missing_ceiling = GetDelegationResponse::decode_from_slice(
        &send(&app, &operator, DELEGATION, "GetDelegation", &other_pin, StatusCode::OK).await?,
    )?;
    assert!(missing_ceiling.ceiling.as_option().is_none());
    assert!(missing_ceiling.grant.as_option().is_none());
    assert_eq!(missing_ceiling.closed, Some(false));

    // Regrant under the current independent ceiling restores Work eligibility.
    restore.expected_revision = Some(cleared_revision);
    let restored = send(&app, &operator, DELEGATION, "GrantDelegation", &restore, StatusCode::OK).await?;
    let restored = GrantDelegationResponse::decode_from_slice(&restored)?;
    let restored_revision = required_revision(restored.policy_revision)?;
    assert!(restored_revision > cleared_revision);
    let live = restored
        .grant
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("missing restored grant"))?;
    assert_eq!(live.roles, ["reviewer"]);
    assert_eq!(live.capabilities, ["verify"]);
    assert_eq!(live.claim_capacity, Some(5));
    assert_eq!(remy.list_eligible_work(&list()).await?, expected_offers(1));

    // Revocation and regrant retain the signed operator on the audit trail.
    let history = setup.role_policy_history("remy", 1).await?;
    assert_eq!(
        history.iter().map(RolePolicyEvent::revision).collect::<Vec<_>>(),
        [
            ceiling,
            granted_revision,
            cut_revision,
            cleared_revision,
            restored_revision
        ]
    );
    let RolePolicyEvent::RoleRevoked(revocation) = &history[3] else {
        return Err(anyhow::anyhow!("expected grant revocation audit fact"));
    };
    assert_eq!(revocation.actor, RolePolicyActor::Operator(operator_id.clone()));
    assert_eq!(revocation.operator, operator_id);
    assert_eq!(revocation.issuer.as_str(), "policy-owner");
    let RolePolicyEvent::RoleGranted(regrant) = history.last().ok_or_else(|| anyhow::anyhow!("empty history"))? else {
        return Err(anyhow::anyhow!("expected restored grant audit fact"));
    };
    assert_eq!(regrant.operator, operator_id);
    assert_eq!(regrant.issuer.as_str(), "policy-owner");
    assert_eq!(regrant.claim_capacity.get(), 5);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn expired_grants_stay_visible_block_reduce_and_require_revoke_before_regrant() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;
    let host = setup.role_policy_host(true).await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    setup.set_grant("remy", &["verify"], 3, 300_000).await?;
    let ceiling = setup
        .publish_role_ceiling("remy", 1, &["reviewer"], &["verify"], 10, "policy-owner")
        .await?;

    let grant = GrantDelegationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
        expected_revision: Some(ceiling),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(4),
        expires_at_ms: Some(expires_at_ms(2_000)?),
    };
    let granted = send(&app, &operator, DELEGATION, "GrantDelegation", &grant, StatusCode::OK).await?;
    let granted = GrantDelegationResponse::decode_from_slice(&granted)?;
    let granted_revision = required_revision(granted.policy_revision)?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let expired = read_delegation(&app, &operator, "remy").await?;
    let stored = expired
        .grant
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("stored expired grant"))?;
    let observed = expired
        .observed_at_ms
        .ok_or_else(|| anyhow::anyhow!("missing observation"))?;
    let expiry = stored.expires_at_ms.ok_or_else(|| anyhow::anyhow!("missing expiry"))?;
    assert!(expiry <= observed);
    assert_eq!(expired.can_modify_grant, Some(true));

    let reduce = ReduceDelegationRequest {
        project_id: grant.project_id.clone(),
        team_id: grant.team_id.clone(),
        agent_id: grant.agent_id.clone(),
        agent_revision: grant.agent_revision,
        expected_revision: Some(granted_revision),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(2),
        expires_at_ms: Some(expires_at_ms(60_000)?),
    };
    send(
        &app,
        &operator,
        DELEGATION,
        "ReduceDelegation",
        &reduce,
        StatusCode::BAD_REQUEST,
    )
    .await?;

    let mut regrant = grant.clone();
    regrant.expected_revision = Some(granted_revision);
    regrant.expires_at_ms = Some(expires_at_ms(60_000)?);
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &regrant,
        StatusCode::CONFLICT,
    )
    .await?;

    let (requester, approver) = Operator::pair().await?;
    requester.activity(&setup, &host).await?;
    approver.activity(&setup, &host).await?;
    let foreign_app = approver.router(&setup, &host);
    let revoke = RevokeDelegationRequest {
        project_id: grant.project_id.clone(),
        team_id: grant.team_id.clone(),
        agent_id: grant.agent_id.clone(),
        agent_revision: grant.agent_revision,
        expected_revision: Some(granted_revision),
    };
    // A different Project admin cannot revoke the original operator's grant.
    send(
        &foreign_app,
        &approver,
        DELEGATION,
        "RevokeDelegation",
        &revoke,
        StatusCode::FORBIDDEN,
    )
    .await?;

    let cleared = send(
        &operator.router(&setup, &host),
        &operator,
        DELEGATION,
        "RevokeDelegation",
        &revoke,
        StatusCode::OK,
    )
    .await?;
    let cleared = RevokeDelegationResponse::decode_from_slice(&cleared)?;
    assert!(cleared.grant.as_option().is_none());
    regrant.expected_revision = Some(required_revision(cleared.policy_revision)?);
    send(
        &operator.router(&setup, &host),
        &operator,
        DELEGATION,
        "GrantDelegation",
        &regrant,
        StatusCode::OK,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn stale_raw_assignments_cannot_be_unlocked_by_a_policy_grant() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;
    let host = setup.role_policy_host(true).await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    setup.set_grant("remy", &["obsolete", "verify"], 3, 300_000).await?;
    let ceiling = setup
        .publish_role_ceiling("remy", 1, &["reviewer"], &["verify", "obsolete"], 10, "policy-owner")
        .await?;
    let grant = GrantDelegationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
        expected_revision: Some(ceiling),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(3),
        expires_at_ms: Some(expires_at_ms(120_000)?),
    };
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &grant,
        StatusCode::FORBIDDEN,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn ceiling_issuer_cannot_grant_their_own_delegation() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let operator = Operator::new().await?;
    let host = setup.role_policy_host(true).await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    let actor = operator
        .proxy
        .authenticate(&operator.headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    let revision = setup
        .publish_role_ceiling("remy", 1, &["reviewer"], &["verify"], 10, actor.principal_id().as_str())
        .await?;
    let view = read_delegation(&app, &operator, "remy").await?;
    assert_eq!(view.can_modify_grant, Some(false));
    let grant = GrantDelegationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
        expected_revision: Some(revision),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: Some(1),
        expires_at_ms: Some(expires_at_ms(120_000)?),
    };
    send(
        &app,
        &operator,
        DELEGATION,
        "GrantDelegation",
        &grant,
        StatusCode::FORBIDDEN,
    )
    .await?;
    let after = read_delegation(&app, &operator, "remy").await?;
    assert_eq!(after.policy_revision, Some(revision));
    assert!(after.grant.as_option().is_none());
    Ok(())
}
