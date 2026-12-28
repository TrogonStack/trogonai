use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use crate::{
    PrivateOfferPolicies, PrivateOfferPolicy, PrivateOfferScope,
    constants::{TEAM_PRIVATE_OFFER_POLICIES, VALUE_LIMIT},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn scope() -> PrivateOfferScope {
    PrivateOfferScope {
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        sender_agent_id: "sol".into(),
        recipient_agent_id: "kit".into(),
        role_id: "reviewer".into(),
    }
}

fn policy() -> PrivateOfferPolicy {
    PrivateOfferPolicy {
        scope: scope(),
        sender_revision: 1,
        recipient_revision: 2,
        max_budget: 10,
        required_capabilities: vec!["payments.test".into(), "verify".into()],
        valid_from_ms: 100,
        expires_at_ms: 1_000,
    }
}

fn key(scope: &PrivateOfferScope) -> String {
    format!(
        "{}.{}.{}.{}.{}.{}",
        hex::encode(&scope.tenant_id),
        hex::encode(&scope.project_id),
        hex::encode(&scope.team_id),
        hex::encode(&scope.sender_agent_id),
        hex::encode(&scope.recipient_agent_id),
        hex::encode(&scope.role_id)
    )
}

struct Fixture {
    _broker: JetStreamTestServer,
    policies: PrivateOfferPolicies,
    bucket: kv::Store,
}

async fn open_policies() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_PRIVATE_OFFER_POLICIES.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let policies = PrivateOfferPolicies::open(&js).await?;
    Ok(Fixture {
        _broker: broker,
        policies,
        bucket,
    })
}

#[tokio::test]
async fn publish_writes_the_trusted_private_offer_policy() -> TestResult {
    let fixture = open_policies().await?;
    let desired = policy();
    let revision = fixture.policies.publish(&desired).await?;
    assert!(revision > 0);
    let entry = fixture
        .bucket
        .entry(key(&desired.scope))
        .await?
        .ok_or("missing policy")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 1,
            "scope": {
                "tenant_id": "demo",
                "project_id": "shop",
                "team_id": "checkout",
                "sender_agent_id": "sol",
                "recipient_agent_id": "kit",
                "role_id": "reviewer",
            },
            "sender_revision": 1,
            "recipient_revision": 2,
            "max_budget": 10,
            "required_capabilities": ["payments.test", "verify"],
            "valid_from_ms": 100,
            "expires_at_ms": 1_000,
        })
    );
    assert_eq!(fixture.policies.publish(&desired).await?, revision);
    assert_eq!(fixture.policies.get(&desired.scope).await?, Some((revision, desired)));
    Ok(())
}

#[tokio::test]
async fn publish_denies_overwriting_a_different_policy_for_the_same_scope() -> TestResult {
    let fixture = open_policies().await?;
    fixture.policies.publish(&policy()).await?;
    let mut altered = policy();
    altered.max_budget = 11;
    assert_eq!(fixture.policies.publish(&altered).await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn scopes_stay_isolated_across_agents_and_roles() -> TestResult {
    let fixture = open_policies().await?;
    let reviewer = policy();
    let mut tester = policy();
    tester.scope.role_id = "tester".into();
    tester.required_capabilities = vec!["verify".into()];
    let mut other_recipient = policy();
    other_recipient.scope.recipient_agent_id = "remy".into();
    other_recipient.recipient_revision = 3;

    let reviewer_revision = fixture.policies.publish(&reviewer).await?;
    let tester_revision = fixture.policies.publish(&tester).await?;
    let remy_revision = fixture.policies.publish(&other_recipient).await?;
    assert_ne!(key(&reviewer.scope), key(&tester.scope));
    assert_ne!(key(&reviewer.scope), key(&other_recipient.scope));
    assert_eq!(
        fixture.policies.get(&reviewer.scope).await?,
        Some((reviewer_revision, reviewer.clone()))
    );
    assert_eq!(
        fixture.policies.get(&tester.scope).await?,
        Some((tester_revision, tester.clone()))
    );
    assert_eq!(
        fixture.policies.get(&other_recipient.scope).await?,
        Some((remy_revision, other_recipient))
    );

    fixture.policies.revoke(&reviewer, reviewer_revision).await?;
    assert_eq!(fixture.policies.get(&reviewer.scope).await?, None);
    assert!(fixture.policies.get(&tester.scope).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_policies().await?;
    let desired = policy();
    let revision = fixture.policies.publish(&desired).await?;
    assert_eq!(
        fixture.policies.revoke(&desired, revision + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.bucket.entry(key(&desired.scope)).await?.is_some());
    let mut stale = desired.clone();
    stale.max_budget = 1;
    assert_eq!(
        fixture.policies.revoke(&stale, revision).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.bucket.entry(key(&desired.scope)).await?.is_some());
    fixture.policies.revoke(&desired, revision).await?;
    assert!(
        fixture
            .bucket
            .entry(key(&desired.scope))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.policies.revoke(&desired, revision).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(fixture.policies.get(&desired.scope).await?, None);
    assert_eq!(fixture.policies.publish(&desired).await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn publish_refuses_an_altered_private_offer_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_PRIVATE_OFFER_POLICIES.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let policies = PrivateOfferPolicies::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(policies.publish(&policy()).await, Err(TeamServiceError::Unavailable));
    Ok(())
}

#[tokio::test]
async fn validation_rejects_wildcards_unsorted_capabilities_and_invalid_windows() -> TestResult {
    let fixture = open_policies().await?;

    let mut wildcard_role = policy();
    wildcard_role.scope.role_id = "*".into();
    assert_eq!(
        fixture.policies.publish(&wildcard_role).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.policies.get(&wildcard_role.scope).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut wildcard_recipient = policy();
    wildcard_recipient.scope.recipient_agent_id = "kit.>".into();
    assert_eq!(
        fixture.policies.publish(&wildcard_recipient).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut unsorted = policy();
    unsorted.required_capabilities = vec!["verify".into(), "payments.test".into()];
    assert_eq!(
        fixture.policies.publish(&unsorted).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut duplicate = policy();
    duplicate.required_capabilities = vec!["verify".into(), "verify".into()];
    assert_eq!(
        fixture.policies.publish(&duplicate).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut expired = policy();
    expired.expires_at_ms = expired.valid_from_ms;
    assert_eq!(
        fixture.policies.publish(&expired).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut zero_revision = policy();
    zero_revision.sender_revision = 0;
    assert_eq!(
        fixture.policies.publish(&zero_revision).await,
        Err(TeamServiceError::InvalidInput)
    );

    assert_eq!(
        fixture.policies.revoke(&policy(), 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn oversized_policy_does_not_poison_the_authority_reader() -> TestResult {
    let fixture = open_policies().await?;
    let mut invalid = policy();
    invalid.scope.team_id = "x".repeat(VALUE_LIMIT);
    assert_eq!(
        fixture.policies.publish(&invalid).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

fn rotated_policy() -> PrivateOfferPolicy {
    let mut next = policy();
    next.max_budget = 20;
    next.required_capabilities = vec!["verify".into()];
    next.valid_from_ms = 200;
    next.expires_at_ms = 2_000;
    next
}

#[tokio::test]
async fn rotate_replaces_the_live_policy_and_rejects_stale_update_and_revoke() -> TestResult {
    let fixture = open_policies().await?;
    let original = policy();
    let next = rotated_policy();
    let initial = fixture.policies.publish(&original).await?;
    let published = fixture
        .bucket
        .entry(key(&original.scope))
        .await?
        .ok_or("missing policy")?;
    let accepted = std::time::SystemTime::from(published.created);
    assert_eq!(
        fixture.policies.for_request(&original.scope, accepted).await?,
        Some((initial, original.clone()))
    );
    let later = fixture.policies.rotate(&original, initial, &next).await?;
    assert!(later > initial);
    // Both configured windows start before the actual writes. The broker
    // timestamp prevents the second policy from covering the first request.
    assert_eq!(fixture.policies.for_request(&next.scope, accepted).await?, None);
    assert_eq!(
        fixture.policies.get(&original.scope).await?,
        Some((later, next.clone()))
    );
    assert_eq!(fixture.policies.publish(&next).await?, later);
    assert_eq!(fixture.policies.publish(&original).await, Err(TeamServiceError::Denied));

    let mut further = next.clone();
    further.max_budget = 30;
    further.valid_from_ms = 300;
    further.expires_at_ms = 3_000;
    assert_eq!(
        fixture.policies.rotate(&original, initial, &further).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.policies.rotate(&next, initial, &further).await,
        Err(TeamServiceError::Conflict)
    );
    let mut stale = next.clone();
    stale.max_budget = 1;
    assert_eq!(
        fixture.policies.rotate(&stale, later, &further).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.policies.revoke(&original, later).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.policies.revoke(&next, initial).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.policies.get(&original.scope).await?,
        Some((later, next.clone()))
    );

    fixture.policies.revoke(&next, later).await?;
    assert_eq!(fixture.policies.get(&original.scope).await?, None);
    Ok(())
}

#[tokio::test]
async fn concurrent_policy_changes_cannot_both_replace_a_revision() -> TestResult {
    let fixture = open_policies().await?;
    let original = policy();
    let first = rotated_policy();
    let mut second = first.clone();
    second.max_budget = 1;
    let policies = &fixture.policies;
    let revision = policies.publish(&original).await?;
    let results = tokio::join!(
        policies.rotate(&original, revision, &first),
        policies.rotate(&original, revision, &second)
    );
    let winner = match results {
        (Ok(version), Err(TeamServiceError::Conflict)) => (version, first),
        (Err(TeamServiceError::Conflict), Ok(version)) => (version, second),
        _ => return Err("expected exactly one accepted replacement".into()),
    };
    assert_eq!(policies.get(&original.scope).await?, Some(winner));
    Ok(())
}

#[tokio::test]
async fn rotate_refuses_a_revoked_key_and_invalid_replacements() -> TestResult {
    let fixture = open_policies().await?;
    let original = policy();
    let next = rotated_policy();
    let revision = fixture.policies.publish(&original).await?;

    assert_eq!(
        fixture.policies.rotate(&original, 0, &next).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut same_window = next.clone();
    same_window.valid_from_ms = original.valid_from_ms;
    same_window.expires_at_ms = original.expires_at_ms + 1;
    assert_eq!(
        fixture.policies.rotate(&original, revision, &same_window).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut backdated = next.clone();
    backdated.valid_from_ms = original.valid_from_ms.saturating_sub(1);
    backdated.expires_at_ms = original.expires_at_ms;
    assert_eq!(
        fixture.policies.rotate(&original, revision, &backdated).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut other_scope = next.clone();
    other_scope.scope.role_id = "tester".into();
    assert_eq!(
        fixture.policies.rotate(&original, revision, &other_scope).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut invalid = next.clone();
    invalid.sender_revision = 0;
    assert_eq!(
        fixture.policies.rotate(&original, revision, &invalid).await,
        Err(TeamServiceError::InvalidInput)
    );

    fixture.policies.revoke(&original, revision).await?;
    assert_eq!(fixture.policies.get(&original.scope).await?, None);
    assert_eq!(
        fixture.policies.rotate(&original, revision, &next).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(fixture.policies.publish(&original).await, Err(TeamServiceError::Denied));
    Ok(())
}
