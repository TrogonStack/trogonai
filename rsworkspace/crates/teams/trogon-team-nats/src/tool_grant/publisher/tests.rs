use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::tool_permission::{
    AgentId, AttachmentId, CallerId, ManagedSessionId, NativeSessionId, ToolCallId, ToolPermissionScope,
};
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use super::{SessionToolGrantPublisher, TrustedSessionToolGrant};
use crate::constants::TEAM_TOOL_GRANTS;
use crate::tool_grant::{SessionToolGrants, grant_key};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn scope() -> Result<ToolPermissionScope, Box<dyn std::error::Error>> {
    Ok(ToolPermissionScope {
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("sol")?,
        agent_revision: NonZeroU64::MIN.saturating_add(2),
        managed_session_id: ManagedSessionId::new("managed-1")?,
        caller_id: CallerId::new("caller-1")?,
        native_session_id: NativeSessionId::new("native-1")?,
        attachment_id: AttachmentId::new("attach-1")?,
        reserved_turn: NonZeroU64::MIN.saturating_add(6),
        tool_call_id: ToolCallId::new("tool-1")?,
        operation_digest: [0x11; 32],
        arguments_digest: [0x22; 32],
    })
}

fn grant(expires_at: u64) -> Result<TrustedSessionToolGrant, Box<dyn std::error::Error>> {
    Ok(TrustedSessionToolGrant {
        scope: scope()?,
        person_id: "quinn".into(),
        expires_at,
    })
}

fn person(id: &str) -> Result<TeamCaller, Box<dyn std::error::Error>> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new(id)?),
    ))
}

struct Fixture {
    _broker: JetStreamTestServer,
    js: async_nats::jetstream::Context,
    publisher: SessionToolGrantPublisher,
    bucket: kv::Store,
}

async fn open_publisher() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_TOOL_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = SessionToolGrantPublisher::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        js,
        publisher,
        bucket,
    })
}

#[tokio::test]
async fn issue_writes_a_live_tool_decision_grant_with_exact_receipt() -> TestResult {
    let fixture = open_publisher().await?;
    let expires_at = now_ms()? + 60_000;
    let desired = grant(expires_at)?;
    let receipt = fixture.publisher.issue(&desired).await?;
    assert!(receipt.revision() > 0);
    assert_eq!(receipt.expires_at(), expires_at);
    assert_eq!(receipt.tenant_id(), "demo");
    assert_eq!(receipt.project_id(), "shop");
    assert_eq!(receipt.team_id(), "checkout");
    assert_eq!(receipt.agent_id(), "sol");
    assert_eq!(receipt.person_id(), "quinn");
    assert_eq!(receipt.tool_call_id(), "tool-1");

    let entry = fixture
        .bucket
        .entry(grant_key(&desired.scope, "quinn")?)
        .await?
        .ok_or("missing grant")?;
    assert_eq!(entry.revision, receipt.revision());
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "agent_id": "sol",
            "agent_revision": 3,
            "managed_session_id": "managed-1",
            "caller_id": "caller-1",
            "native_session_id": "native-1",
            "attachment_id": "attach-1",
            "reserved_turn": 7,
            "tool_call_id": "tool-1",
            "operation_digest": hex::encode([0x11u8; 32]),
            "arguments_digest": hex::encode([0x22u8; 32]),
            "person_id": "quinn",
            "purpose": "tool_decision",
            "expires_at": expires_at,
        })
    );

    let grants = SessionToolGrants::open(&fixture.js, tenant()).await?;
    grants.require(&person("quinn")?, &receipt).await?;
    grants.require(&person("quinn")?, &receipt).await?;
    let entry = fixture
        .bucket
        .entry(grant_key(&desired.scope, "quinn")?)
        .await?
        .ok_or("grant must remain live after require")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.revision, receipt.revision());
    Ok(())
}

#[tokio::test]
async fn issue_refuses_an_existing_or_identical_live_grant() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000)?;
    fixture.publisher.issue(&desired).await?;
    assert_eq!(
        fixture.publisher.issue(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn issue_refuses_delete_recreate_aba_after_revocation() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000)?;
    let receipt = fixture.publisher.issue(&desired).await?;
    fixture.publisher.revoke(&receipt).await?;
    assert_eq!(
        fixture.publisher.issue(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );

    let mut other = desired.clone();
    other.scope.tool_call_id = ToolCallId::new("tool-2")?;
    let live = fixture.publisher.issue(&other).await?;
    let grants = SessionToolGrants::open(&fixture.js, tenant()).await?;
    grants.require(&person("quinn")?, &live).await?;
    fixture.publisher.revoke(&live).await?;
    assert_eq!(
        fixture.publisher.issue(&other).await.err(),
        Some(TeamServiceError::Conflict)
    );
    assert_eq!(
        grants.require(&person("quinn")?, &live).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_requires_the_exact_receipt_and_blocks_stale_replay() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000)?;
    let receipt = fixture.publisher.issue(&desired).await?;

    let key = grant_key(&desired.scope, "quinn")?;
    let mut renewed = desired.clone();
    renewed.expires_at = now_ms()? + 120_000;
    // Direct Put advances the live revision without a replace API.
    let next_revision = fixture
        .bucket
        .put(
            &key,
            serde_json::to_vec(&crate::tool_grant::ToolGrantRecord::from_trusted(&renewed)?)?.into(),
        )
        .await?;

    assert_eq!(
        fixture.publisher.revoke(&receipt).await,
        Err(TeamServiceError::Conflict)
    );
    let entry = fixture.bucket.entry(&key).await?.ok_or("grant should remain")?;
    assert_eq!(entry.revision, next_revision);

    let next = crate::tool_grant::SessionToolGrantReceipt {
        revision: next_revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: crate::tool_grant::ToolGrantRecord::from_trusted(&renewed)?,
    };
    fixture.publisher.revoke(&next).await?;
    assert!(
        fixture
            .bucket
            .entry(&key)
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(fixture.publisher.revoke(&next).await, Err(TeamServiceError::NotFound));
    Ok(())
}

#[tokio::test]
async fn publisher_fails_closed_on_malformed_existing_data() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000)?;
    let key = grant_key(&desired.scope, "quinn")?;
    fixture.bucket.put(&key, b"{not-json".to_vec().into()).await?;
    assert_eq!(
        fixture.publisher.issue(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn publisher_refuses_an_altered_tool_grants_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_TOOL_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = SessionToolGrantPublisher::open(&js, tenant()).await?;
    let desired = grant(now_ms()? + 60_000)?;
    let receipt = publisher.issue(&desired).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        publisher.revoke(&receipt).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn open_never_creates_the_tool_grants_bucket() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    assert_eq!(
        SessionToolGrantPublisher::open(&js, tenant()).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    js.create_key_value(kv::Config {
        bucket: TEAM_TOOL_GRANTS.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    SessionToolGrantPublisher::open(&js, tenant()).await?;
    js.delete_key_value(TEAM_TOOL_GRANTS).await?;
    assert_eq!(
        SessionToolGrantPublisher::open(&js, tenant()).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn issue_refuses_foreign_tenant_and_expired_deadlines() -> TestResult {
    let fixture = open_publisher().await?;
    let mut foreign = grant(now_ms()? + 60_000)?;
    foreign.scope.tenant_id = "other".into();
    assert_eq!(
        fixture.publisher.issue(&foreign).await.err(),
        Some(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .publisher
            .issue(&grant(now_ms()?.saturating_sub(1).max(1))?)
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );
    Ok(())
}
