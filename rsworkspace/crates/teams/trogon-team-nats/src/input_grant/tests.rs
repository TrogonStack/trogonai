use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use serde_json::json;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use super::{SessionInputGrants, TEAM_INPUT_GRANTS, grant_key};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn person(id: &str) -> Result<TeamCaller, Box<dyn std::error::Error>> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new(id)?),
    ))
}

fn workload(id: &str) -> Result<TeamCaller, Box<dyn std::error::Error>> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Service, PrincipalId::new(id)?),
    ))
}

fn agent(id: &str) -> Result<TeamCaller, Box<dyn std::error::Error>> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new(id)?),
    ))
}

fn now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn grant_json(expires_at: u64) -> serde_json::Value {
    json!({
        "version": 1,
        "tenant_id": "demo",
        "project_id": "shop",
        "team_id": "checkout",
        "agent_id": "sol",
        "person_id": "quinn",
        "purpose": "review_focus",
        "expires_at": expires_at,
    })
}

struct Fixture {
    _broker: JetStreamTestServer,
    grants: SessionInputGrants,
    bucket: kv::Store,
}

async fn open_grants() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let grants = SessionInputGrants::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        grants,
        bucket,
    })
}

async fn put_grant(
    bucket: &kv::Store,
    project: &str,
    team: &str,
    agent: &str,
    person: &str,
    body: &[u8],
) -> TestResult {
    bucket
        .put(grant_key(project, team, agent, person), body.to_vec().into())
        .await?;
    Ok(())
}

#[tokio::test]
async fn require_accepts_a_live_review_focus_grant() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()? + 60_000;
    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    fixture
        .grants
        .require(&person("quinn")?, "shop", "checkout", "sol")
        .await?;
    Ok(())
}

#[tokio::test]
async fn grants_stay_isolated_across_project_team_agent_and_person() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()? + 60_000;
    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;

    let denied = Err(TeamServiceError::Denied);
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "other", "checkout", "sol")
            .await,
        denied
    );
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "fulfillment", "sol")
            .await,
        denied
    );
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "kit")
            .await,
        denied
    );
    assert_eq!(
        fixture
            .grants
            .require(&person("remy")?, "shop", "checkout", "sol")
            .await,
        denied
    );
    fixture
        .grants
        .require(&person("quinn")?, "shop", "checkout", "sol")
        .await?;
    Ok(())
}

#[tokio::test]
async fn require_denies_when_no_grant_exists() -> TestResult {
    let fixture = open_grants().await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_after_revocation() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()? + 60_000;
    let key = grant_key("shop", "checkout", "sol", "quinn");
    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    fixture
        .grants
        .require(&person("quinn")?, "shop", "checkout", "sol")
        .await?;
    fixture.bucket.delete(&key).await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_rejects_malformed_and_mismatched_records() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()? + 60_000;
    let key = grant_key("shop", "checkout", "sol", "quinn");

    fixture.bucket.put(&key, b"{not-json".to_vec().into()).await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut wrong_purpose = grant_json(expires_at);
    wrong_purpose["purpose"] = json!("tool_approval");
    fixture
        .bucket
        .put(&key, serde_json::to_vec(&wrong_purpose)?.into())
        .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut with_secret = grant_json(expires_at);
    with_secret["secret"] = json!("leak");
    fixture
        .bucket
        .put(&key, serde_json::to_vec(&with_secret)?.into())
        .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut wrong_person = grant_json(expires_at);
    wrong_person["person_id"] = json!("remy");
    fixture
        .bucket
        .put(&key, serde_json::to_vec(&wrong_person)?.into())
        .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );

    let mut wildcard = grant_json(expires_at);
    wildcard["agent_id"] = json!("sol.*");
    fixture
        .bucket
        .put(
            grant_key("shop", "checkout", "sol.*", "quinn"),
            serde_json::to_vec(&wildcard)?.into(),
        )
        .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol.*")
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_an_expired_grant() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()?.saturating_sub(1).max(1);
    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );

    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(now_ms()?))?,
    )
    .await?;
    assert_eq!(
        fixture
            .grants
            .require(&person("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_workload_and_agent_principals() -> TestResult {
    let fixture = open_grants().await?;
    let expires_at = now_ms()? + 60_000;
    put_grant(
        &fixture.bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    assert_eq!(
        fixture
            .grants
            .require(&workload("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .grants
            .require(&agent("quinn")?, "shop", "checkout", "sol")
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_refuses_an_altered_input_grants_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let grants = SessionInputGrants::open(&js, tenant()).await?;
    let expires_at = now_ms()? + 60_000;
    put_grant(
        &bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        grants.require(&person("quinn")?, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn open_pins_tenant_and_rejects_empty() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    js.create_key_value(kv::Config {
        bucket: TEAM_INPUT_GRANTS.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    assert_eq!(
        SessionInputGrants::open(&js, TenantId { value: String::new() })
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );

    let grants = SessionInputGrants::open(&js, tenant()).await?;
    let expires_at = now_ms()? + 60_000;
    let bucket = js.get_key_value(TEAM_INPUT_GRANTS).await?;
    put_grant(
        &bucket,
        "shop",
        "checkout",
        "sol",
        "quinn",
        &serde_json::to_vec(&grant_json(expires_at))?,
    )
    .await?;
    let foreign = TeamCaller::new(
        TenantId { value: "other".into() },
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("quinn")?),
    );
    assert_eq!(
        grants.require(&foreign, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn grant_key_is_lowercase_hex_of_each_scope_part() {
    assert_eq!(
        grant_key("shop", "checkout", "sol", "quinn"),
        format!(
            "{}.{}.{}.{}",
            hex::encode("shop"),
            hex::encode("checkout"),
            hex::encode("sol"),
            hex::encode("quinn")
        )
    );
}
