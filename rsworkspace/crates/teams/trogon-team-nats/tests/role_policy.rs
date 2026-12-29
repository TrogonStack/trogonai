use std::collections::BTreeSet;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    AgentId, Budget, CapabilityId, GrantOperatorRole, GrantOperatorRoleParams, OperatorId, OperatorRoleGrant,
    PolicyIssuerId, PublishRoleCeiling, PublishRoleCeilingParams, ReduceOperatorRole, ReduceOperatorRoleParams,
    RevokeOperatorRole, RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams, RoleId, RolePolicyActor,
    RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyScope, RolePolicyStreamId, UnixMillis,
};
use trogon_team_nats::{
    RolePolicyApi, RolePolicyDispatchError, RolePolicyJetStreamStore, RolePolicyStoreConfig, RolePolicyView,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn stream() -> TestResult<RolePolicyStreamId> {
    Ok(RolePolicyStreamId::try_from(RolePolicyScope::new(
        "tenant",
        "shop",
        "checkout",
        AgentId::new("kit")?,
        3,
    )?)?)
}

fn other_revision() -> TestResult<RolePolicyStreamId> {
    Ok(RolePolicyStreamId::try_from(RolePolicyScope::new(
        "tenant",
        "shop",
        "checkout",
        AgentId::new("kit")?,
        4,
    )?)?)
}

fn config() -> TestResult<RolePolicyStoreConfig> {
    Ok(RolePolicyStoreConfig::new(
        trogonai_proto::teams::TenantId { value: "tenant".into() },
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

fn issuer() -> TestResult<PolicyIssuerId> {
    Ok(PolicyIssuerId::new("policy-owner")?)
}

fn operator() -> TestResult<OperatorId> {
    Ok(OperatorId::new("project-admin")?)
}

fn roles(values: &[&str]) -> TestResult<BTreeSet<RoleId>> {
    values.iter().map(|value| Ok(RoleId::new(*value)?)).collect()
}

fn caps(values: &[&str]) -> TestResult<BTreeSet<CapabilityId>> {
    values.iter().map(|value| Ok(CapabilityId::new(*value)?)).collect()
}

fn publish_cmd(id: RolePolicyStreamId) -> TestResult<PublishRoleCeiling> {
    Ok(PublishRoleCeiling::new(PublishRoleCeilingParams {
        stream: id,
        issuer: issuer()?,
        roles: roles(&["tester", "reviewer"])?,
        capabilities: caps(&["payments.test", "payments.review"])?,
        claim_capacity: Budget::new(10),
        now: UnixMillis::new(100),
        expires_at: UnixMillis::new(1_000),
    }))
}

fn grant_cmd(id: RolePolicyStreamId, revision: u64) -> TestResult<GrantOperatorRole> {
    Ok(GrantOperatorRole::new(GrantOperatorRoleParams {
        stream: id,
        expected_revision: NonZeroU64::new(revision).ok_or("zero revision")?,
        operator: operator()?,
        roles: roles(&["tester"])?,
        capabilities: caps(&["payments.test"])?,
        claim_capacity: Budget::new(5),
        now: UnixMillis::new(200),
        expires_at: UnixMillis::new(800),
    }))
}

fn reduce_cmd(id: RolePolicyStreamId, revision: u64) -> TestResult<ReduceOperatorRole> {
    Ok(ReduceOperatorRole::new(ReduceOperatorRoleParams {
        stream: id,
        expected_revision: NonZeroU64::new(revision).ok_or("zero revision")?,
        operator: operator()?,
        roles: roles(&["tester"])?,
        capabilities: caps(&["payments.test"])?,
        claim_capacity: Budget::new(2),
        now: UnixMillis::new(300),
        expires_at: UnixMillis::new(700),
    }))
}

fn assert_bound_grant(view: &RolePolicyView, revision: u64, claim_capacity: u64, expires_at: u64) -> TestResult {
    assert_eq!(view.revision(), Some(revision));
    let RolePolicyPhase::Bound {
        ceiling,
        grant: Some(grant),
    } = view.phase()
    else {
        return Err("expected bound grant".into());
    };
    assert_eq!(ceiling.issuer, issuer()?);
    assert_eq!(
        grant,
        &OperatorRoleGrant {
            operator: operator()?,
            roles: roles(&["tester"])?,
            capabilities: caps(&["payments.test"])?,
            claim_capacity: Budget::new(claim_capacity),
            expires_at: UnixMillis::new(expires_at),
        }
    );
    Ok(())
}

#[tokio::test]
async fn durable_ceiling_survives_reopen_and_fences_stale_grants() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(broker.jetstream().await, &config).await?);
    let id = stream()?;

    let published = api.publish(publish_cmd(id.clone())?).await?;
    assert_eq!(published.revision(), Some(1));
    assert!(matches!(published.phase(), RolePolicyPhase::Bound { grant: None, .. }));
    assert_eq!(
        api.publish(publish_cmd(id.clone())?).await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::AlreadyBound))
    );

    let granted = api.grant(grant_cmd(id.clone(), 1)?).await?;
    assert_bound_grant(&granted, 2, 5, 800)?;

    assert_eq!(
        api.grant(grant_cmd(id.clone(), 1)?).await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::StaleRevision))
    );
    assert_eq!(
        api.grant(grant_cmd(id.clone(), 2)?).await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::GrantPresent))
    );

    let reduced = api.reduce(reduce_cmd(id.clone(), 2)?).await?;
    assert_bound_grant(&reduced, 3, 2, 700)?;

    drop(api);
    let recovered = RolePolicyApi::new(RolePolicyJetStreamStore::open(broker.jetstream().await, &config).await?);
    let live = recovered.get(&id).await?;
    assert_bound_grant(&live, 3, 2, 700)?;
    assert!(recovered.active_grant(&id, UnixMillis::new(699)).await?.is_some());
    assert!(recovered.active_grant(&id, UnixMillis::new(700)).await?.is_none());

    let revoked = recovered
        .revoke_grant(RevokeOperatorRole::new(RevokeOperatorRoleParams {
            stream: id.clone(),
            expected_revision: NonZeroU64::new(3).ok_or("zero revision")?,
            actor: RolePolicyActor::Operator(operator()?),
            now: UnixMillis::new(400),
        }))
        .await?;
    assert_eq!(revoked.revision(), Some(4));
    assert!(matches!(revoked.phase(), RolePolicyPhase::Bound { grant: None, .. }));

    assert!(recovered.active_grant(&id, UnixMillis::new(401)).await?.is_none());
    assert_eq!(
        recovered.grant(grant_cmd(id.clone(), 1)?).await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::StaleRevision))
    );

    let closed = recovered
        .revoke_ceiling(RevokeRoleCeiling::new(RevokeRoleCeilingParams {
            stream: id.clone(),
            expected_revision: NonZeroU64::new(4).ok_or("zero revision")?,
            issuer: issuer()?,
            now: UnixMillis::new(500),
        }))
        .await?;
    assert!(matches!(closed.phase(), RolePolicyPhase::CeilingRevoked { .. }));
    let history = recovered.history(&id).await?;
    assert_eq!(
        history.iter().map(RolePolicyEvent::revision).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    let RolePolicyEvent::RoleRevoked(revocation) = &history[3] else {
        return Err("expected a grant revocation".into());
    };
    assert_eq!(revocation.actor, RolePolicyActor::Operator(operator()?));
    assert_eq!(revocation.issuer, issuer()?);
    assert_eq!(revocation.decided_at, UnixMillis::new(400));
    assert_eq!(
        recovered.grant(grant_cmd(id, 5)?).await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::CeilingRevoked))
    );
    Ok(())
}

#[tokio::test]
async fn exact_agent_revisions_stay_independent_and_reject_above_ceiling() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(broker.jetstream().await, &config).await?);
    let first = stream()?;
    let second = other_revision()?;

    api.publish(publish_cmd(first.clone())?).await?;
    api.publish(publish_cmd(second.clone())?).await?;
    api.grant(grant_cmd(first.clone(), 1)?).await?;

    let untouched = api.get(&second).await?;
    assert_eq!(untouched.revision(), Some(1));
    assert!(matches!(untouched.phase(), RolePolicyPhase::Bound { grant: None, .. }));

    assert_eq!(
        api.grant(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: second,
            expected_revision: NonZeroU64::new(1).ok_or("zero revision")?,
            operator: operator()?,
            roles: roles(&["reviewer"])?,
            capabilities: caps(&["payments.review"])?,
            claim_capacity: Budget::new(11),
            now: UnixMillis::new(200),
            expires_at: UnixMillis::new(800),
        }))
        .await,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::AboveCeiling))
    );
    let still_independent = api.get(&first).await?;
    assert_bound_grant(&still_independent, 2, 5, 800)?;
    Ok(())
}

#[tokio::test]
async fn concurrent_grants_at_the_same_revision_fence_one_writer() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = Arc::new(RolePolicyApi::new(
        RolePolicyJetStreamStore::open(broker.jetstream().await, &config).await?,
    ));
    let id = stream()?;
    api.publish(publish_cmd(id.clone())?).await?;

    let left = api.clone();
    let right = api.clone();
    let (first, second) = tokio::join!(
        left.grant(grant_cmd(id.clone(), 1)?),
        right.grant(GrantOperatorRole::new(GrantOperatorRoleParams {
            stream: id.clone(),
            expected_revision: NonZeroU64::new(1).ok_or("zero revision")?,
            operator: operator()?,
            roles: roles(&["reviewer"])?,
            capabilities: caps(&["payments.review"])?,
            claim_capacity: Budget::new(3),
            now: UnixMillis::new(210),
            expires_at: UnixMillis::new(750),
        }))
    );
    let mut outcomes = [first, second];
    outcomes.sort_by_key(|result| match result {
        Ok(_) => 0,
        Err(RolePolicyDispatchError::Conflict) => 1,
        Err(RolePolicyDispatchError::Decide(RolePolicyError::StaleRevision | RolePolicyError::GrantPresent)) => 1,
        Err(_) => 2,
    });
    let winner = outcomes[0].as_ref().map_err(|_| "one grant must win")?;
    assert_eq!(winner.revision(), Some(2));
    assert!(matches!(
        outcomes[1],
        Err(RolePolicyDispatchError::Conflict
            | RolePolicyDispatchError::Decide(RolePolicyError::StaleRevision | RolePolicyError::GrantPresent))
    ));

    let live = api.get(&id).await?;
    assert_eq!(live.revision(), Some(2));
    assert!(matches!(live.phase(), RolePolicyPhase::Bound { grant: Some(_), .. }));
    Ok(())
}

#[tokio::test]
async fn missing_histories_read_as_unbound_and_foreign_tenants_fail_closed() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(broker.jetstream().await, &config).await?);
    let id = stream()?;

    let missing = api.get(&id).await?;
    assert_eq!(missing.revision(), None);
    assert!(matches!(missing.phase(), RolePolicyPhase::Missing));

    let foreign = RolePolicyStreamId::try_from(RolePolicyScope::new(
        "other-tenant",
        "shop",
        "checkout",
        AgentId::new("kit")?,
        3,
    )?)?;
    assert_eq!(
        api.publish(publish_cmd(foreign)?).await,
        Err(RolePolicyDispatchError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn live_policy_rechecks_the_storage_profile_before_returning_a_grant() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let js = broker.jetstream().await;
    let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(js.clone(), &config).await?);
    let id = stream()?;
    api.publish(publish_cmd(id.clone())?).await?;
    api.grant(grant_cmd(id.clone(), 1)?).await?;
    let mut profile = js.get_stream(config.stream_name()).await?.get_info().await?.config;
    profile.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(profile).await?;
    assert_eq!(
        api.active_grant(&id, UnixMillis::new(250)).await,
        Err(RolePolicyDispatchError::Unavailable)
    );
    assert_eq!(api.history(&id).await, Err(RolePolicyDispatchError::Unavailable));
    Ok(())
}
