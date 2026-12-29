use super::*;
use crate::console::constants::ROLE;

#[tokio::test]
async fn signed_admin_reduces_then_revokes_a_live_grant_without_elevating_a_worker() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;
    let get = GetRoleGrantRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
    };
    let ordinary = setup.work_host().await?;
    assert_ne!(operator.activity(&setup, &ordinary).await?.can_manage_roles, Some(true));
    send(
        &operator.router(&setup, &ordinary),
        &operator,
        ROLE,
        "GetRoleGrant",
        &get,
        StatusCode::NOT_FOUND,
    )
    .await?;
    drop(ordinary);
    let host = setup.configured_work_host(true).await?;
    let app = operator.router(&setup, &host);
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    assert_eq!(operator.activity(&setup, &host).await?.can_manage_roles, Some(true));
    let remy = broker.rpc("remy").await?;
    remy.enroll(&enrollment("remy", "one")).await?;
    setup.set_grant("remy", &["obsolete", "verify"], 3, 300_000).await?;
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    let live = broker.work("remy").await?;
    assert!(live.list_eligible_work(&list()).await.is_err_and(denied));
    let obsolete = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(obsolete.grant.capabilities, ["obsolete", "verify"]);
    assert!(obsolete.reserved_claim_budget.is_none());
    let repair = ReduceRoleGrantRequest {
        project_id: get.project_id.clone(),
        team_id: get.team_id.clone(),
        agent_id: get.agent_id.clone(),
        agent_revision: get.agent_revision,
        expected_revision: obsolete.grant.revision,
        roles: obsolete.grant.roles.clone(),
        capabilities: vec!["verify".into()],
        claim_capacity: obsolete.grant.claim_capacity,
        expires_at_ms: obsolete.grant.expires_at_ms,
    };
    send(&app, &operator, ROLE, "ReduceRoleGrant", &repair, StatusCode::OK).await?;
    assert_eq!(live.list_eligible_work(&list()).await?, expected_offers(1));

    let mut foreign = get.clone();
    foreign.project_id = ProjectId { value: "other".into() }.into();
    send(&app, &operator, ROLE, "GetRoleGrant", &foreign, StatusCode::FORBIDDEN).await?;
    let read = send(&app, &operator, ROLE, "GetRoleGrant", &get, StatusCode::OK).await?;
    let grant = GetRoleGrantResponse::decode_from_slice(&read)?.grant;
    assert_eq!(grant.agent_id, get.agent_id);
    assert_eq!(grant.agent_revision, Some(1));
    assert_eq!(grant.claim_capacity, Some(3));
    assert_eq!(grant.capabilities, ["verify"]);
    let mut reduce = ReduceRoleGrantRequest {
        project_id: get.project_id.clone(),
        team_id: get.team_id.clone(),
        agent_id: get.agent_id.clone(),
        agent_revision: get.agent_revision,
        expected_revision: grant.revision,
        roles: grant.roles.clone(),
        capabilities: grant.capabilities.clone(),
        claim_capacity: Some(4),
        expires_at_ms: grant.expires_at_ms,
    };
    send(&app, &operator, ROLE, "ReduceRoleGrant", &reduce, StatusCode::FORBIDDEN).await?;
    reduce.claim_capacity = Some(2);
    let mut expired = reduce.clone();
    expired.expires_at_ms = Some(1);
    send(
        &app,
        &operator,
        ROLE,
        "ReduceRoleGrant",
        &expired,
        StatusCode::BAD_REQUEST,
    )
    .await?;

    let mut stale = get.clone();
    stale.agent_revision = Some(2);
    send(&app, &operator, ROLE, "GetRoleGrant", &stale, StatusCode::CONFLICT).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    send(&app, &operator, ROLE, "GetRoleGrant", &get, StatusCode::FORBIDDEN).await?;
    send(&app, &operator, ROLE, "ReduceRoleGrant", &reduce, StatusCode::FORBIDDEN).await?;
    operator.activity(&setup, &host).await?;
    let reply = send(&app, &operator, ROLE, "ReduceRoleGrant", &reduce, StatusCode::OK).await?;
    let cut = ReduceRoleGrantResponse::decode_from_slice(&reply)?.grant;
    assert!(cut.revision > grant.revision);
    assert_eq!(cut.claim_capacity, Some(2));
    assert!(live.list_eligible_work(&list()).await?.offers.is_empty());
    // A missing configuration blocks Work but must not strand a grant.
    setup.js.delete_stream(setup::ARTIFACT_STREAM).await?;
    assert!(live.list_eligible_work(&list()).await.is_err());
    let unavailable = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(unavailable.grant.revision, cut.revision);
    assert!(unavailable.reserved_claim_budget.is_none());
    assert!(unavailable.work_usage.as_option().is_none());
    let mut revoke = RevokeRoleGrantRequest {
        project_id: get.project_id.clone(),
        team_id: get.team_id.clone(),
        agent_id: get.agent_id.clone(),
        agent_revision: get.agent_revision,
        expected_revision: grant.revision,
    };
    send(&app, &operator, ROLE, "RevokeRoleGrant", &revoke, StatusCode::CONFLICT).await?;
    revoke.expected_revision = cut.revision;
    let receipt = send(&app, &operator, ROLE, "RevokeRoleGrant", &revoke, StatusCode::OK).await?;
    assert_eq!(
        RevokeRoleGrantResponse::decode_from_slice(&receipt)?.revision,
        cut.revision
    );
    assert!(live.list_eligible_work(&list()).await.is_err());
    send(&app, &operator, ROLE, "ReduceRoleGrant", &reduce, StatusCode::NOT_FOUND).await?;
    assert!(live.list_eligible_work(&list()).await.is_err());
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn expired_or_archived_agent_grants_are_hidden_from_signed_reads() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;
    let host = setup.configured_work_host(true).await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    let get = GetRoleGrantRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
    };
    setup.set_grant("remy", &["verify"], 3, -1).await?;
    send(&app, &operator, ROLE, "GetRoleGrant", &get, StatusCode::NOT_FOUND).await?;
    setup.grant("remy").await?;
    send(&app, &operator, ROLE, "GetRoleGrant", &get, StatusCode::OK).await?;
    setup.archive_agent("remy").await?;
    send(&app, &operator, ROLE, "GetRoleGrant", &get, StatusCode::FORBIDDEN).await?;
    Ok(())
}
