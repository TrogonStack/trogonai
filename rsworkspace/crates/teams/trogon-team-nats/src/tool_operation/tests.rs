use async_nats::jetstream::kv;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use super::{ProvisionedToolOperation, TEAM_TOOL_OPERATIONS, ToolOperationInventory};
use crate::constants::VALUE_LIMIT;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn digest(label: &str) -> String {
    hex::encode(Sha256::digest(label.as_bytes()))
}

fn operation() -> Result<ProvisionedToolOperation, Box<dyn std::error::Error>> {
    Ok(ProvisionedToolOperation {
        broker_account: "broker".into(),
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: "sol".into(),
        agent_revision: 1,
        managed_session_id: "managed-sol".into(),
        native_session_id: "native-sol".into(),
        installation_id: "installation-sol".into(),
        caller_id: "sol".into(),
        peer_id: "peer-sol".into(),
        connector_id: "connector-sol".into(),
        generation: 3,
        handoff_id: "handoff-1".into(),
        attachment_id: "attachment-1".into(),
        reserved_turn: 2,
        tool_call_id: "tool-call-1".into(),
        operation_name: "shell".into(),
        operation_digest: digest("operation"),
        arguments_digest: digest("arguments"),
        expires_at_ms: now_ms()? + 60_000,
    })
}

struct Fixture {
    _broker: JetStreamTestServer,
    inventory: ToolOperationInventory,
    bucket: kv::Store,
}

async fn open_inventory() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_TOOL_OPERATIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let inventory = ToolOperationInventory::open(&js).await?;
    Ok(Fixture {
        _broker: broker,
        inventory,
        bucket,
    })
}

#[tokio::test]
async fn provision_writes_the_trusted_tool_operation() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = operation()?;
    let operation_id = desired.operation_id()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert!(revision > 0);
    let entry = fixture.bucket.entry(&operation_id).await?.ok_or("missing owner")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(record, json!({"version": 1, "operation": desired}));
    assert_eq!(fixture.inventory.provision(&desired).await?, revision);
    assert_eq!(fixture.inventory.resolve(&operation_id).await?, (desired, revision));
    Ok(())
}

#[tokio::test]
async fn operation_id_ignores_name_and_digests_but_tracks_identity() -> TestResult {
    let base = operation()?;
    let mut renamed = base.clone();
    renamed.operation_name = "read".into();
    renamed.operation_digest = digest("other-operation");
    renamed.arguments_digest = digest("other-arguments");
    assert_eq!(base.operation_id()?, renamed.operation_id()?);

    let mut other_call = base.clone();
    other_call.tool_call_id = "tool-call-2".into();
    assert_ne!(base.operation_id()?, other_call.operation_id()?);

    let mut other_turn = base.clone();
    other_turn.reserved_turn = 9;
    assert_ne!(base.operation_id()?, other_turn.operation_id()?);
    Ok(())
}

#[tokio::test]
async fn provision_denies_overwriting_a_different_owner_for_the_same_id() -> TestResult {
    let fixture = open_inventory().await?;
    fixture.inventory.provision(&operation()?).await?;
    let mut altered = operation()?;
    altered.operation_name = "read".into();
    altered.operation_digest = digest("other-operation");
    assert_eq!(
        fixture.inventory.provision(&altered).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn resolve_denies_unknown_ids_and_scope_tamper() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = operation()?;
    let operation_id = desired.operation_id()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert_eq!(
        fixture.inventory.resolve(&digest("missing")).await,
        Err(TeamServiceError::Denied)
    );

    let mut record: Value = serde_json::from_slice(&fixture.bucket.get(&operation_id).await?.ok_or("missing owner")?)?;
    let mut current = revision;
    for (field, foreign) in [
        ("tenant_id", "other"),
        ("caller_id", "remy"),
        ("handoff_id", "handoff-2"),
    ] {
        let original = record["operation"][field].take();
        record["operation"][field] = json!(foreign);
        current = fixture
            .bucket
            .update(&operation_id, serde_json::to_vec(&record)?.into(), current)
            .await?;
        assert_eq!(
            fixture.inventory.resolve(&operation_id).await,
            Err(TeamServiceError::Denied)
        );
        assert_eq!(
            fixture.inventory.provision(&desired).await,
            Err(TeamServiceError::Denied)
        );
        record["operation"][field] = original;
    }

    let original_project = record["operation"]["project_id"].take();
    record["operation"]["project_id"] = json!("elsewhere");
    current = fixture
        .bucket
        .update(&operation_id, serde_json::to_vec(&record)?.into(), current)
        .await?;
    assert_eq!(
        fixture.inventory.provision(&desired).await,
        Err(TeamServiceError::Denied)
    );
    record["operation"]["project_id"] = original_project;
    current = fixture
        .bucket
        .update(&operation_id, serde_json::to_vec(&record)?.into(), current)
        .await?;
    assert_eq!(fixture.inventory.resolve(&operation_id).await?, (desired, current));
    Ok(())
}

#[tokio::test]
async fn resolve_and_provision_deny_expired_owners() -> TestResult {
    let fixture = open_inventory().await?;
    let mut expired = operation()?;
    expired.expires_at_ms = now_ms()?.saturating_sub(1).max(1);
    assert_eq!(
        fixture.inventory.provision(&expired).await,
        Err(TeamServiceError::Denied)
    );

    let key = expired.operation_id()?;
    fixture
        .bucket
        .put(
            &key,
            serde_json::to_vec(&json!({"version": 1, "operation": expired}))?.into(),
        )
        .await?;
    assert_eq!(fixture.inventory.resolve(&key).await, Err(TeamServiceError::Denied));

    let mut boundary = operation()?;
    boundary.expires_at_ms = now_ms()?;
    fixture
        .bucket
        .put(
            &key,
            serde_json::to_vec(&json!({"version": 1, "operation": boundary}))?.into(),
        )
        .await?;
    assert_eq!(fixture.inventory.resolve(&key).await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_inventory().await?;
    let desired = operation()?;
    let operation_id = desired.operation_id()?;
    let revision = fixture.inventory.provision(&desired).await?;
    assert_eq!(
        fixture.inventory.revoke(&desired, revision + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.bucket.entry(&operation_id).await?.is_some());
    let mut stale = desired.clone();
    // Peer is bound in the record but outside the opaque operation_id identity.
    stale.peer_id = "peer-elsewhere".into();
    assert_eq!(
        fixture.inventory.revoke(&stale, revision).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.bucket.entry(&operation_id).await?.is_some());
    fixture.inventory.revoke(&desired, revision).await?;
    assert!(
        fixture
            .bucket
            .entry(&operation_id)
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.inventory.revoke(&desired, revision).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.inventory.resolve(&operation_id).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.inventory.provision(&desired).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoking_one_operation_preserves_the_other() -> TestResult {
    let fixture = open_inventory().await?;
    let first = operation()?;
    let mut second = operation()?;
    second.tool_call_id = "tool-call-2".into();
    second.operation_name = "read".into();
    second.operation_digest = digest("read-operation");

    let first_revision = fixture.inventory.provision(&first).await?;
    let second_revision = fixture.inventory.provision(&second).await?;
    let first_id = first.operation_id()?;
    let second_id = second.operation_id()?;
    assert_ne!(first_id, second_id);
    assert_eq!(
        fixture.inventory.resolve(&first_id).await?,
        (first.clone(), first_revision)
    );
    assert_eq!(
        fixture.inventory.resolve(&second_id).await?,
        (second.clone(), second_revision)
    );

    fixture.inventory.revoke(&first, first_revision).await?;
    assert_eq!(
        fixture.inventory.resolve(&first_id).await,
        Err(TeamServiceError::Denied)
    );
    assert!(fixture.inventory.resolve(&second_id).await?.0 == second);
    Ok(())
}

#[tokio::test]
async fn validation_rejects_empty_wildcards_invalid_tokens_and_extra_fields() -> TestResult {
    let fixture = open_inventory().await?;

    let mut empty_project = operation()?;
    empty_project.project_id.clear();
    assert_eq!(
        fixture.inventory.provision(&empty_project).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut wildcard_agent = operation()?;
    wildcard_agent.agent_id = "sol.*".into();
    assert_eq!(
        fixture.inventory.provision(&wildcard_agent).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut dotted_caller = operation()?;
    dotted_caller.caller_id = "sol.worker".into();
    assert_eq!(
        fixture.inventory.provision(&dotted_caller).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut zero_generation = operation()?;
    zero_generation.generation = 0;
    assert_eq!(
        fixture.inventory.provision(&zero_generation).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut bad_digest = operation()?;
    bad_digest.operation_digest = "not-a-digest".into();
    assert_eq!(
        fixture.inventory.provision(&bad_digest).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut zero_expiry = operation()?;
    zero_expiry.expires_at_ms = 0;
    assert_eq!(
        fixture.inventory.provision(&zero_expiry).await,
        Err(TeamServiceError::InvalidInput)
    );

    assert_eq!(
        fixture.inventory.revoke(&operation()?, 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.inventory.resolve("short").await,
        Err(TeamServiceError::InvalidInput)
    );

    let desired = operation()?;
    let mut data = json!({"version":1,"operation":desired.clone()});
    data["operation"]["prompt"] = json!("do not store prompts");
    fixture
        .bucket
        .put(desired.operation_id()?, serde_json::to_vec(&data)?.into())
        .await?;
    assert_eq!(
        fixture.inventory.resolve(&desired.operation_id()?).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut oversized = operation()?;
    oversized.operation_name = "x".repeat(VALUE_LIMIT);
    assert_eq!(
        fixture.inventory.provision(&oversized).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn provision_refuses_an_altered_tool_operations_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_TOOL_OPERATIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let inventory = ToolOperationInventory::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        inventory.provision(&operation()?).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn refuse_eviction_that_would_reopen_a_retired_operation() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_TOOL_OPERATIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let active = ToolOperationInventory::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_messages = 5;
    config.discard = async_nats::jetstream::stream::DiscardPolicy::Old;
    js.update_stream(config).await?;
    assert!(ToolOperationInventory::open(&js).await.is_err());
    assert_eq!(
        active.provision(&operation()?).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[test]
fn require_named_fields_in_the_envelope_and_operation() -> TestResult {
    let operation = operation()?;
    let record = json!({"version": 1, "operation": operation});
    let positional = json!([
        operation.broker_account,
        operation.tenant_id,
        operation.project_id,
        operation.team_id,
        operation.agent_id,
        operation.agent_revision,
        operation.managed_session_id,
        operation.native_session_id,
        operation.installation_id,
        operation.caller_id,
        operation.peer_id,
        operation.connector_id,
        operation.generation,
        operation.handoff_id,
        operation.attachment_id,
        operation.reserved_turn,
        operation.tool_call_id,
        operation.operation_name,
        operation.operation_digest,
        operation.arguments_digest,
        operation.expires_at_ms
    ]);
    let invalid = [json!([1, operation]), json!({"version":1, "operation": positional})];
    assert!(super::ToolOperationRecord::parse(&serde_json::to_vec(&record)?).is_ok());
    for value in invalid {
        assert_eq!(
            super::ToolOperationRecord::parse(&serde_json::to_vec(&value)?),
            Err(TeamServiceError::InvalidInput)
        );
    }
    Ok(())
}

#[test]
fn grant_scope_separates_handoffs_and_binds_both_digests() -> TestResult {
    let original = operation()?;
    let pinned = original.permission_scope()?;
    assert_eq!(hex::encode(pinned.operation_digest), original.operation_digest);
    assert_eq!(hex::encode(pinned.arguments_digest), original.arguments_digest);
    let mut different = original.clone();
    different.handoff_id.push('2');
    assert_ne!(different.permission_scope()?, pinned);
    let mut changed = original.clone();
    changed.arguments_digest = digest("different");
    assert_eq!(changed.operation_id()?, original.operation_id()?);
    assert_ne!(changed.permission_scope()?, pinned);
    let mut invalid = original;
    invalid.operation_name = "free form text".into();
    assert_eq!(invalid.permission_scope(), Err(TeamServiceError::InvalidInput));
    Ok(())
}
