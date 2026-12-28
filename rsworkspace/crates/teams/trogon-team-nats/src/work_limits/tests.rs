use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{ProjectId, TenantId};

use super::{WorkCeilings, WorkLimit, WorkLimits, policy_key};
use crate::constants::TEAM_WORK_LIMITS;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn ceilings(team_units: u64, team_claims: u64, cumulative_units: u64) -> WorkCeilings {
    WorkCeilings {
        team_units,
        team_claims,
        cumulative_units,
        delegations_per_agent: 4,
    }
}

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}

struct Fixture {
    _broker: JetStreamTestServer,
    js: async_nats::jetstream::Context,
    limits: WorkLimits,
    bucket: kv::Store,
}

async fn open_limits() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_WORK_LIMITS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let limits = WorkLimits::open(&js, tenant(), project()).await?;
    Ok(Fixture {
        _broker: broker,
        js,
        limits,
        bucket,
    })
}

#[tokio::test]
async fn publish_writes_the_trusted_work_limit_policy() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish("checkout", ceilings(10, 4, 100), 1_000, 0)
        .await?;
    assert!(revision > 0);
    let entry = fixture
        .bucket
        .entry(policy_key("shop", "checkout"))
        .await?
        .ok_or("missing policy")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "team_units": 10,
            "team_claims": 4,
            "cumulative_units": 100,
            "delegations_per_agent":4,
            "expires_at": 1_000,
        })
    );
    assert_eq!(
        fixture.limits.resolve("checkout", 999).await?,
        WorkLimit {
            team_units: 10,
            team_claims: 4,
            cumulative_units: 100,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision,
            expires_at: 1_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn publish_creates_only_at_revision_zero_and_conflicts_on_reuse() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish("checkout", ceilings(10, 4, 100), 1_000, 0)
        .await?;
    assert_eq!(
        fixture.limits.publish("checkout", ceilings(11, 5, 110), 2_000, 0).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture
            .limits
            .publish("checkout", ceilings(11, 5, 110), 2_000, revision + 1)
            .await,
        Err(TeamServiceError::Conflict)
    );
    let next = fixture
        .limits
        .publish("checkout", ceilings(11, 5, 110), 2_000, revision)
        .await?;
    assert!(next > revision);
    assert_eq!(
        fixture.limits.resolve("checkout", 1_500).await?,
        WorkLimit {
            team_units: 11,
            team_claims: 5,
            cumulative_units: 110,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: next,
            expires_at: 2_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn publish_replaces_an_expired_policy_at_the_exact_revision() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture.limits.publish("checkout", ceilings(10, 4, 100), 100, 0).await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 100).await,
        Err(TeamServiceError::Denied)
    );
    let renewed = fixture
        .limits
        .publish("checkout", ceilings(3, 1, 30), 2_000, revision)
        .await?;
    assert!(renewed > revision);
    assert_eq!(
        fixture.limits.resolve("checkout", 1_000).await?,
        WorkLimit {
            team_units: 3,
            team_claims: 1,
            cumulative_units: 30,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: renewed,
            expires_at: 2_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_publishes_cannot_both_reuse_the_same_revision() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish("checkout", ceilings(10, 4, 100), 1_000, 0)
        .await?;
    let limits = &fixture.limits;
    let results = tokio::join!(
        limits.publish("checkout", ceilings(11, 5, 110), 2_000, revision),
        limits.publish("checkout", ceilings(12, 6, 120), 3_000, revision),
    );
    let winner = match results {
        (Ok(version), Err(TeamServiceError::Conflict)) => (version, 11, 5, 110, 2_000),
        (Err(TeamServiceError::Conflict), Ok(version)) => (version, 12, 6, 120, 3_000),
        _ => return Err("expected exactly one accepted replacement".into()),
    };
    assert_eq!(
        limits.resolve("checkout", 500).await?,
        WorkLimit {
            team_units: winner.1,
            team_claims: winner.2,
            cumulative_units: winner.3,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: winner.0,
            expires_at: winner.4,
        }
    );
    Ok(())
}

#[tokio::test]
async fn zero_units_or_claims_resolve_and_freeze_admissions() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture.limits.publish("checkout", ceilings(0, 0, 0), 1_000, 0).await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await?,
        WorkLimit {
            team_units: 0,
            team_claims: 0,
            cumulative_units: 0,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision,
            expires_at: 1_000,
        }
    );
    let next = fixture
        .limits
        .publish("checkout", ceilings(0, 4, 0), 2_000, revision)
        .await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await?,
        WorkLimit {
            team_units: 0,
            team_claims: 4,
            cumulative_units: 0,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: next,
            expires_at: 2_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn resolve_denies_missing_expired_and_mismatched_policies() -> TestResult {
    let fixture = open_limits().await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await,
        Err(TeamServiceError::Denied)
    );

    let revision = fixture.limits.publish("checkout", ceilings(10, 4, 100), 100, 0).await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 100).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(fixture.limits.resolve("other", 1).await, Err(TeamServiceError::Denied));

    let key = policy_key("shop", "checkout");
    let mut record: Value = serde_json::from_slice(&fixture.bucket.get(&key).await?.ok_or("missing policy")?)?;
    let mut current = revision;
    for (field, foreign) in [
        ("tenant_id", "other"),
        ("project_id", "elsewhere"),
        ("team_id", "fulfillment"),
    ] {
        let original = record[field].take();
        record[field] = json!(foreign);
        current = fixture
            .bucket
            .update(&key, serde_json::to_vec(&record)?.into(), current)
            .await?;
        assert_eq!(
            fixture.limits.resolve("checkout", 1).await,
            Err(TeamServiceError::Denied)
        );
        assert_eq!(
            fixture
                .limits
                .publish("checkout", ceilings(10, 4, 100), 1_000, current)
                .await,
            Err(TeamServiceError::Denied)
        );
        assert_eq!(
            fixture
                .limits
                .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 1_000, current)
                .await,
            Err(TeamServiceError::Denied)
        );
        record[field] = original;
    }
    let foreign_project = WorkLimits::open(
        &fixture.js,
        tenant(),
        ProjectId {
            value: "elsewhere".into(),
        },
    )
    .await?;
    assert_eq!(
        foreign_project.resolve("checkout", 1).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn scopes_stay_isolated_across_teams() -> TestResult {
    let fixture = open_limits().await?;
    let checkout = fixture
        .limits
        .publish("checkout", ceilings(10, 4, 100), 1_000, 0)
        .await?;
    let fulfillment = fixture
        .limits
        .publish("fulfillment", ceilings(2, 1, 20), 2_000, 0)
        .await?;
    assert_ne!(policy_key("shop", "checkout"), policy_key("shop", "fulfillment"));
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await?,
        WorkLimit {
            team_units: 10,
            team_claims: 4,
            cumulative_units: 100,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: checkout,
            expires_at: 1_000,
        }
    );
    assert_eq!(
        fixture.limits.resolve("fulfillment", 1).await?,
        WorkLimit {
            team_units: 2,
            team_claims: 1,
            cumulative_units: 20,
            delegations_per_agent: 4,
            direct_messages_per_agent: None,
            revision: fulfillment,
            expires_at: 2_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn validation_rejects_wildcards_empty_expiry_and_unknown_fields() -> TestResult {
    let fixture = open_limits().await?;
    assert_eq!(
        fixture.limits.publish("*", ceilings(10, 4, 100), 1_000, 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .limits
            .publish("check>out", ceilings(10, 4, 100), 1_000, 0)
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.limits.resolve("*", 1).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.limits.publish("checkout", ceilings(10, 4, 100), 0, 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .limits
            .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 0, 0)
            .await,
        Err(TeamServiceError::InvalidInput)
    );

    let key = policy_key("shop", "checkout");
    fixture
        .limits
        .publish("checkout", ceilings(10, 4, 100), 1_000, 0)
        .await?;
    let original: Value = serde_json::from_slice(&fixture.bucket.get(&key).await?.ok_or("missing policy")?)?;
    for (field, replacement) in [
        ("extra", Some(json!(true))),
        ("version", Some(json!(3))),
        ("cumulative_units", None),
        ("delegations_per_agent", None),
        ("direct_messages_per_agent", Some(json!(1))),
        ("direct_messages_per_agent", Some(json!(null))),
    ] {
        let mut record = original.clone();
        if let Some(value) = replacement {
            record[field] = value;
        } else {
            record.as_object_mut().ok_or("expected object")?.remove(field);
        }
        fixture.bucket.put(&key, serde_json::to_vec(&record)?.into()).await?;
        assert_eq!(
            fixture.limits.resolve("checkout", 1).await,
            Err(TeamServiceError::InvalidInput)
        );
    }
    Ok(())
}

#[tokio::test]
async fn open_pins_tenant_and_project_and_never_creates_the_bucket() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    assert_eq!(
        WorkLimits::open(&js, tenant(), project()).await.err(),
        Some(TeamServiceError::Denied)
    );
    js.create_key_value(kv::Config {
        bucket: TEAM_WORK_LIMITS.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    assert_eq!(
        WorkLimits::open(&js, TenantId { value: String::new() }, project())
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        WorkLimits::open(&js, tenant(), ProjectId { value: String::new() })
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        WorkLimits::open(&js, TenantId { value: "demo.>".into() }, project())
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );
    WorkLimits::open(&js, tenant(), project()).await?;
    Ok(())
}

#[tokio::test]
async fn resolve_and_publish_refuse_an_altered_work_limits_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_WORK_LIMITS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let limits = WorkLimits::open(&js, tenant(), project()).await?;
    let revision = limits.publish("checkout", ceilings(10, 4, 100), 1_000, 0).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(limits.resolve("checkout", 1).await, Err(TeamServiceError::Unavailable));
    assert_eq!(
        limits.publish("checkout", ceilings(11, 5, 110), 2_000, revision).await,
        Err(TeamServiceError::Unavailable)
    );
    assert_eq!(
        limits
            .publish_with_direct_limit("checkout", ceilings(11, 5, 110), 2, 2_000, revision)
            .await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn publish_refuses_replacement_when_the_key_is_missing() -> TestResult {
    let fixture = open_limits().await?;
    assert_eq!(
        fixture.limits.publish("checkout", ceilings(10, 4, 100), 1_000, 7).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture
            .limits
            .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 1_000, 7)
            .await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn publish_with_direct_limit_writes_exact_v2_json() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 1_000, 0)
        .await?;
    assert!(revision > 0);
    let entry = fixture
        .bucket
        .entry(policy_key("shop", "checkout"))
        .await?
        .ok_or("missing policy")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 2,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "team_units": 10,
            "team_claims": 4,
            "cumulative_units": 100,
            "delegations_per_agent": 4,
            "direct_messages_per_agent": 2,
            "expires_at": 1_000,
        })
    );
    assert_eq!(
        fixture.limits.resolve("checkout", 999).await?,
        WorkLimit {
            team_units: 10,
            team_claims: 4,
            cumulative_units: 100,
            delegations_per_agent: 4,
            direct_messages_per_agent: Some(2),
            revision,
            expires_at: 1_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn publish_with_direct_limit_upgrades_v1_and_replaces_v2_including_expiry() -> TestResult {
    let fixture = open_limits().await?;
    let v1 = fixture.limits.publish("checkout", ceilings(10, 4, 100), 100, 0).await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 100).await,
        Err(TeamServiceError::Denied)
    );
    let upgraded = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(9, 3, 90), 1, 2_000, v1)
        .await?;
    assert!(upgraded > v1);
    assert_eq!(
        fixture.limits.resolve("checkout", 1_000).await?,
        WorkLimit {
            team_units: 9,
            team_claims: 3,
            cumulative_units: 90,
            delegations_per_agent: 4,
            direct_messages_per_agent: Some(1),
            revision: upgraded,
            expires_at: 2_000,
        }
    );

    let expired_v2 = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(8, 2, 80), 0, 50, upgraded)
        .await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 50).await,
        Err(TeamServiceError::Denied)
    );
    let renewed = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(7, 1, 70), 3, 3_000, expired_v2)
        .await?;
    assert!(renewed > expired_v2);
    assert_eq!(
        fixture.limits.resolve("checkout", 100).await?,
        WorkLimit {
            team_units: 7,
            team_claims: 1,
            cumulative_units: 70,
            delegations_per_agent: 4,
            direct_messages_per_agent: Some(3),
            revision: renewed,
            expires_at: 3_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn publish_refuses_to_downgrade_a_live_v2_policy() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 1_000, 0)
        .await?;
    assert_eq!(
        fixture
            .limits
            .publish("checkout", ceilings(11, 5, 110), 2_000, revision)
            .await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await?,
        WorkLimit {
            team_units: 10,
            team_claims: 4,
            cumulative_units: 100,
            delegations_per_agent: 4,
            direct_messages_per_agent: Some(2),
            revision,
            expires_at: 1_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn zero_direct_messages_resolve_and_freeze_new_directs() -> TestResult {
    let fixture = open_limits().await?;
    let revision = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 0, 1_000, 0)
        .await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await?,
        WorkLimit {
            team_units: 10,
            team_claims: 4,
            cumulative_units: 100,
            delegations_per_agent: 4,
            direct_messages_per_agent: Some(0),
            revision,
            expires_at: 1_000,
        }
    );
    Ok(())
}

#[tokio::test]
async fn v2_rejects_missing_or_null_direct_messages_field() -> TestResult {
    let fixture = open_limits().await?;
    let key = policy_key("shop", "checkout");
    let revision = fixture
        .limits
        .publish_with_direct_limit("checkout", ceilings(10, 4, 100), 2, 1_000, 0)
        .await?;
    let original: Value = serde_json::from_slice(&fixture.bucket.get(&key).await?.ok_or("missing policy")?)?;

    let mut missing = original.clone();
    missing
        .as_object_mut()
        .ok_or("expected object")?
        .remove("direct_messages_per_agent");
    fixture
        .bucket
        .update(&key, serde_json::to_vec(&missing)?.into(), revision)
        .await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut null_field = original;
    null_field["direct_messages_per_agent"] = json!(null);
    fixture
        .bucket
        .put(&key, serde_json::to_vec(&null_field)?.into())
        .await?;
    assert_eq!(
        fixture.limits.resolve("checkout", 1).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}
