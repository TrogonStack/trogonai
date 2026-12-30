use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use super::{AcpSessionInventory, ProvisionedAcpSession, TEAM_ACP_SESSIONS, owner_key};
use crate::constants::VALUE_LIMIT;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn session() -> Result<ProvisionedAcpSession, Box<dyn std::error::Error>> {
    Ok(ProvisionedAcpSession {
        broker_account: "broker".into(),
        agent_revision: 1,
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        agent_id: "sol".into(),
        namespace: "acp".into(),
        session_id: "provider-session".into(),
        installation_id: "installation-sol".into(),
        native_session_id: "native-sol".into(),
        caller_id: "sol".into(),
        collaboration_ref: "checkout".into(),
        expires_at_ms: now_ms()? + 60_000,
    })
}

struct Fixture {
    _broker: JetStreamTestServer,
    inventory: AcpSessionInventory,
    bucket: kv::Store,
}

async fn open_inventory() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_ACP_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let inventory = AcpSessionInventory::open(&js).await?;
    Ok(Fixture {
        _broker: broker,
        inventory,
        bucket,
    })
}

#[tokio::test]
async fn provision_writes_the_trusted_acp_session_owner() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = session()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert!(revision > 0);
    let entry = fixture
        .bucket
        .entry(owner_key(&desired.tenant_id, &desired.caller_id))
        .await?
        .ok_or("missing owner")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(record, json!({"version": 1, "session": desired}));
    assert_eq!(fixture.inventory.provision(&desired).await?, revision);
    assert_eq!(
        fixture
            .inventory
            .resolve(&desired.tenant_id, &desired.caller_id)
            .await?,
        (desired, revision)
    );
    Ok(())
}

#[tokio::test]
async fn provision_denies_overwriting_a_different_owner_for_the_same_caller() -> TestResult {
    let fixture = open_inventory().await?;
    fixture.inventory.provision(&session()?).await?;
    let mut altered = session()?;
    altered.project_id = "elsewhere".into();
    assert_eq!(
        fixture.inventory.provision(&altered).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn resolve_denies_scope_tamper_and_foreign_lookup() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = session()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert_eq!(
        fixture.inventory.resolve("other", &desired.caller_id).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.inventory.resolve(&desired.tenant_id, "remy").await,
        Err(TeamServiceError::Denied)
    );

    let key = owner_key(&desired.tenant_id, &desired.caller_id);
    let mut record: Value = serde_json::from_slice(&fixture.bucket.get(&key).await?.ok_or("missing owner")?)?;
    let mut current = revision;
    for (field, foreign) in [("tenant_id", "other"), ("caller_id", "remy")] {
        let original = record["session"][field].take();
        record["session"][field] = json!(foreign);
        current = fixture
            .bucket
            .update(&key, serde_json::to_vec(&record)?.into(), current)
            .await?;
        assert_eq!(
            fixture.inventory.resolve(&desired.tenant_id, &desired.caller_id).await,
            Err(TeamServiceError::Denied)
        );
        assert_eq!(
            fixture.inventory.provision(&desired).await,
            Err(TeamServiceError::Denied)
        );
        record["session"][field] = original;
    }

    let original_project = record["session"]["project_id"].take();
    record["session"]["project_id"] = json!("elsewhere");
    current = fixture
        .bucket
        .update(&key, serde_json::to_vec(&record)?.into(), current)
        .await?;
    assert_eq!(
        fixture.inventory.provision(&desired).await,
        Err(TeamServiceError::Denied)
    );
    record["session"]["project_id"] = original_project;
    current = fixture
        .bucket
        .update(&key, serde_json::to_vec(&record)?.into(), current)
        .await?;
    assert_eq!(
        fixture
            .inventory
            .resolve(&desired.tenant_id, &desired.caller_id)
            .await?,
        (desired, current)
    );
    Ok(())
}

#[tokio::test]
async fn resolve_and_provision_deny_expired_owners() -> TestResult {
    let fixture = open_inventory().await?;
    let mut expired = session()?;
    expired.expires_at_ms = now_ms()?.saturating_sub(1).max(1);
    assert_eq!(
        fixture.inventory.provision(&expired).await,
        Err(TeamServiceError::Denied)
    );

    let key = owner_key(&expired.tenant_id, &expired.caller_id);
    fixture
        .bucket
        .put(
            &key,
            serde_json::to_vec(&json!({"version": 1, "session": expired}))?.into(),
        )
        .await?;
    assert_eq!(
        fixture.inventory.resolve(&expired.tenant_id, &expired.caller_id).await,
        Err(TeamServiceError::Denied)
    );

    let mut boundary = session()?;
    boundary.expires_at_ms = now_ms()?;
    fixture
        .bucket
        .put(
            &key,
            serde_json::to_vec(&json!({"version": 1, "session": boundary}))?.into(),
        )
        .await?;
    assert_eq!(
        fixture
            .inventory
            .resolve(&boundary.tenant_id, &boundary.caller_id)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = session()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert_eq!(
        fixture.inventory.revoke(&desired, revision + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(
        fixture
            .bucket
            .entry(owner_key(&desired.tenant_id, &desired.caller_id))
            .await?
            .is_some()
    );
    let mut stale = desired.clone();
    stale.project_id = "elsewhere".into();
    assert_eq!(
        fixture.inventory.revoke(&stale, revision).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(
        fixture
            .bucket
            .entry(owner_key(&desired.tenant_id, &desired.caller_id))
            .await?
            .is_some()
    );
    fixture.inventory.revoke(&desired, revision).await?;
    assert!(
        fixture
            .bucket
            .entry(owner_key(&desired.tenant_id, &desired.caller_id))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.inventory.revoke(&desired, revision).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.inventory.resolve(&desired.tenant_id, &desired.caller_id).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.inventory.provision(&desired).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoking_one_caller_preserves_the_other() -> TestResult {
    let fixture = open_inventory().await?;
    let sol = session()?;
    let mut remy = session()?;
    remy.caller_id = "remy".into();
    remy.agent_id = "remy".into();
    remy.installation_id = "installation-remy".into();
    remy.native_session_id = "native-remy".into();
    remy.session_id = "provider-remy".into();

    let sol_revision = fixture.inventory.provision(&sol).await?;
    let remy_revision = fixture.inventory.provision(&remy).await?;
    assert_ne!(
        owner_key(&sol.tenant_id, &sol.caller_id),
        owner_key(&remy.tenant_id, &remy.caller_id)
    );
    assert_eq!(
        fixture.inventory.resolve(&sol.tenant_id, &sol.caller_id).await?,
        (sol.clone(), sol_revision)
    );
    assert_eq!(
        fixture.inventory.resolve(&remy.tenant_id, &remy.caller_id).await?,
        (remy.clone(), remy_revision)
    );

    fixture.inventory.revoke(&sol, sol_revision).await?;
    assert_eq!(
        fixture.inventory.resolve(&sol.tenant_id, &sol.caller_id).await,
        Err(TeamServiceError::Denied)
    );
    assert!(fixture.inventory.resolve(&remy.tenant_id, &remy.caller_id).await?.0 == remy);
    Ok(())
}

#[tokio::test]
async fn validation_rejects_empty_wildcards_invalid_caller_tokens_and_extra_fields() -> TestResult {
    let fixture = open_inventory().await?;

    let mut empty_project = session()?;
    empty_project.project_id.clear();
    assert_eq!(
        fixture.inventory.provision(&empty_project).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut wildcard_agent = session()?;
    wildcard_agent.agent_id = "sol.*".into();
    assert_eq!(
        fixture.inventory.provision(&wildcard_agent).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut dotted_caller = session()?;
    dotted_caller.caller_id = "sol.worker".into();
    assert_eq!(
        fixture.inventory.provision(&dotted_caller).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.inventory.resolve("demo", "sol.worker").await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut zero_expiry = session()?;
    zero_expiry.expires_at_ms = 0;
    assert_eq!(
        fixture.inventory.provision(&zero_expiry).await,
        Err(TeamServiceError::InvalidInput)
    );

    assert_eq!(
        fixture.inventory.revoke(&session()?, 0).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut data = json!({"version":1,"session":session()?});
    data["session"]["team_id"] = json!("checkout");
    fixture
        .bucket
        .put(owner_key("demo", "sol"), serde_json::to_vec(&data)?.into())
        .await?;
    assert_eq!(
        fixture.inventory.resolve("demo", "sol").await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut oversized = session()?;
    oversized.collaboration_ref = "x".repeat(VALUE_LIMIT);
    assert_eq!(
        fixture.inventory.provision(&oversized).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn provision_refuses_an_altered_acp_sessions_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_ACP_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let inventory = AcpSessionInventory::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        inventory.provision(&session()?).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn refuse_eviction_that_would_reopen_a_retired_caller() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_ACP_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let active = AcpSessionInventory::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_messages = 5;
    config.discard = async_nats::jetstream::stream::DiscardPolicy::Old;
    js.update_stream(config).await?;
    assert!(AcpSessionInventory::open(&js).await.is_err());
    assert_eq!(active.provision(&session()?).await, Err(TeamServiceError::Unavailable));
    Ok(())
}

#[test]
fn require_named_fields_in_the_envelope_and_native_session() -> TestResult {
    let session = session()?;
    let record = json!({"version": 1, "session": session});
    let positional = json!([
        session.broker_account,
        session.tenant_id,
        session.project_id,
        session.agent_id,
        session.agent_revision,
        session.namespace,
        session.session_id,
        session.installation_id,
        session.native_session_id,
        session.caller_id,
        session.collaboration_ref,
        session.expires_at_ms
    ]);
    let invalid = [json!([1, session]), json!({"version":1, "session": positional})];
    assert!(super::AcpSessionRecord::parse(&serde_json::to_vec(&record)?).is_ok());
    for value in invalid {
        assert_eq!(
            super::AcpSessionRecord::parse(&serde_json::to_vec(&value)?),
            Err(TeamServiceError::InvalidInput)
        );
    }
    Ok(())
}
