use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use serde_json::json;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::tool_permission::{
    AgentId, AttachmentId, CallerId, ManagedSessionId, NativeSessionId, ToolCallId, ToolPermissionScope,
};
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use super::{
    SessionToolGrantPublisher, SessionToolGrantReceipt, SessionToolGrants, ToolGrantRecord, TrustedSessionToolGrant,
    grant_key,
};
use crate::constants::{PURPOSE_TOOL_DECISION, TEAM_TOOL_GRANTS, TOOL_GRANT_VERSION, VALUE_LIMIT};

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

fn record(expires_at: u64) -> ToolGrantRecord {
    ToolGrantRecord {
        version: TOOL_GRANT_VERSION,
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: "sol".into(),
        agent_revision: 3,
        managed_session_id: "managed-1".into(),
        caller_id: "caller-1".into(),
        native_session_id: "native-1".into(),
        attachment_id: "attach-1".into(),
        reserved_turn: 7,
        tool_call_id: "tool-1".into(),
        operation_digest: hex::encode([0x11u8; 32]),
        arguments_digest: hex::encode([0x22u8; 32]),
        person_id: "quinn".into(),
        purpose: PURPOSE_TOOL_DECISION.into(),
        expires_at,
    }
}

struct Fixture {
    _broker: JetStreamTestServer,
    publisher: SessionToolGrantPublisher,
    grants: SessionToolGrants,
    bucket: kv::Store,
}

async fn open_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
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
    let grants = SessionToolGrants::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        publisher,
        grants,
        bucket,
    })
}

#[tokio::test]
async fn resolve_and_require_accept_a_live_tool_decision_grant_without_consuming() -> TestResult {
    let fixture = open_fixture().await?;
    let issued = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    let receipt = fixture.grants.resolve(&person("quinn")?, &scope()?).await?;
    assert_eq!(receipt, issued);
    fixture.grants.require(&person("quinn")?, &receipt).await?;
    fixture.grants.require(&person("quinn")?, &receipt).await?;

    let key = grant_key(&scope()?, "quinn")?;
    let entry = fixture.bucket.entry(&key).await?.ok_or("grant should remain live")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.revision, receipt.revision());
    Ok(())
}

#[tokio::test]
async fn revoke_between_resolve_and_require_denies_without_resurrecting() -> TestResult {
    let fixture = open_fixture().await?;
    let receipt = fixture.grants.resolve(&person("quinn")?, &scope()?).await.err();
    assert_eq!(receipt, Some(TeamServiceError::Denied));

    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    let resolved = fixture.grants.resolve(&person("quinn")?, &scope()?).await?;
    assert_eq!(resolved, receipt);
    fixture.publisher.revoke(&receipt).await?;
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &resolved).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.grants.resolve(&person("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );

    let key = grant_key(&scope()?, "quinn")?;
    assert!(
        fixture
            .bucket
            .entry(&key)
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await.err(),
        Some(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn grants_stay_isolated_across_scope_substitutions_and_person() -> TestResult {
    let fixture = open_fixture().await?;
    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;

    assert_eq!(
        fixture.grants.require(&person("remy")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.grants.resolve(&person("remy")?, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );

    let mut foreign_scope = scope()?;
    foreign_scope.project_id = "other".into();
    let other = fixture
        .publisher
        .issue(&TrustedSessionToolGrant {
            scope: foreign_scope.clone(),
            person_id: "quinn".into(),
            expires_at: now_ms()? + 60_000,
        })
        .await?;

    fixture.grants.require(&person("quinn")?, &receipt).await?;
    fixture.grants.require(&person("quinn")?, &other).await?;
    assert_eq!(fixture.grants.resolve(&person("quinn")?, &foreign_scope).await?, other);
    Ok(())
}

#[tokio::test]
async fn require_denies_when_no_grant_exists() -> TestResult {
    let fixture = open_fixture().await?;
    let desired = grant(now_ms()? + 60_000)?;
    let forged = SessionToolGrantReceipt {
        revision: 1,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: ToolGrantRecord::from_trusted(&desired)?,
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &forged).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.grants.resolve(&person("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_after_revocation() -> TestResult {
    let fixture = open_fixture().await?;
    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    fixture.publisher.revoke(&receipt).await?;
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_an_expired_grant() -> TestResult {
    let fixture = open_fixture().await?;
    let expires_at = now_ms()?.saturating_sub(1).max(1);
    let expected = record(expires_at);
    let key = grant_key(&scope()?, "quinn")?;
    let revision = fixture.bucket.put(&key, serde_json::to_vec(&expected)?.into()).await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected,
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.grants.resolve(&person("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );

    let boundary = record(now_ms()?);
    let revision = fixture.bucket.put(&key, serde_json::to_vec(&boundary)?.into()).await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: boundary,
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_rejects_unknown_positional_oversized_and_malformed_records() -> TestResult {
    let fixture = open_fixture().await?;
    let key = grant_key(&scope()?, "quinn")?;
    let expires_at = now_ms()? + 60_000;

    let revision = fixture.bucket.put(&key, b"{not-json".to_vec().into()).await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: record(expires_at),
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::InvalidInput)
    );

    let revision = fixture.bucket.put(&key, b"[1,2,3]".to_vec().into()).await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: record(expires_at),
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.grants.resolve(&person("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    let mut wrong_purpose = record(expires_at);
    wrong_purpose.purpose = "review_focus".into();
    let revision = fixture
        .bucket
        .put(&key, serde_json::to_vec(&wrong_purpose)?.into())
        .await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: wrong_purpose,
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::InvalidInput)
    );

    let mut with_secret = serde_json::to_value(record(expires_at))?;
    with_secret["secret"] = json!("leak");
    let revision = fixture
        .bucket
        .put(&key, serde_json::to_vec(&with_secret)?.into())
        .await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: record(expires_at),
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::InvalidInput)
    );

    let oversized = vec![b'x'; VALUE_LIMIT + 1];
    let revision = fixture.bucket.put(&key, oversized.into()).await?;
    let receipt = SessionToolGrantReceipt {
        revision,
        bucket_created: fixture.bucket.stream.cached_info().created.to_string(),
        expected: record(expires_at),
    };
    // Strict KV rejects oversize before parse; parse also bounds VALUE_LIMIT.
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Unavailable)
    );
    assert_eq!(
        ToolGrantRecord::parse(&vec![b'x'; VALUE_LIMIT + 1]),
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn require_rejects_revision_zero_and_preserves_tombstones() -> TestResult {
    let fixture = open_fixture().await?;
    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    fixture.publisher.revoke(&receipt).await?;

    let zero = SessionToolGrantReceipt {
        revision: 0,
        bucket_created: receipt.bucket_created.clone(),
        expected: receipt.expected.clone(),
    };
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &zero).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );

    let key = grant_key(&scope()?, "quinn")?;
    let tombstone = fixture.bucket.entry(&key).await?;
    assert!(tombstone.is_none_or(|entry| entry.operation != kv::Operation::Put));
    assert_eq!(
        fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await.err(),
        Some(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn require_denies_workload_principals() -> TestResult {
    let fixture = open_fixture().await?;
    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    assert_eq!(
        fixture.grants.require(&workload("quinn")?, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.grants.resolve(&workload("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn require_refuses_an_altered_tool_grants_bucket_profile() -> TestResult {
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
    let grants = SessionToolGrants::open(&js, tenant()).await?;
    let receipt = publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        grants.require(&person("quinn")?, &receipt).await,
        Err(TeamServiceError::Unavailable)
    );
    assert_eq!(
        grants.resolve(&person("quinn")?, &scope()?).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn open_pins_tenant_and_rejects_empty() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    js.create_key_value(kv::Config {
        bucket: TEAM_TOOL_GRANTS.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    assert_eq!(
        SessionToolGrants::open(&js, TenantId { value: String::new() })
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );

    let publisher = SessionToolGrantPublisher::open(&js, tenant()).await?;
    let grants = SessionToolGrants::open(&js, tenant()).await?;
    let receipt = publisher.issue(&grant(now_ms()? + 60_000)?).await?;
    let foreign = TeamCaller::new(
        TenantId { value: "other".into() },
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("quinn")?),
    );
    assert_eq!(grants.require(&foreign, &receipt).await, Err(TeamServiceError::Denied));
    assert_eq!(
        grants.resolve(&foreign, &scope()?).await.err(),
        Some(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn grant_key_is_stable_sha256_of_stream_and_person() -> TestResult {
    let first = grant_key(&scope()?, "quinn")?;
    let second = grant_key(&scope()?, "quinn")?;
    assert_eq!(first, second);
    assert_eq!(first.len(), 64);
    assert_ne!(grant_key(&scope()?, "remy")?, first);

    let mut other = scope()?;
    other.tool_call_id = ToolCallId::new("tool-2")?;
    assert_ne!(grant_key(&other, "quinn")?, first);
    Ok(())
}

#[test]
fn grant_requires_names_even_with_every_positional_value_present() -> TestResult {
    let r = record(now_ms()? + 60_000);
    let values = serde_json::json!([
        r.version,
        r.tenant_id,
        r.project_id,
        r.team_id,
        r.agent_id,
        r.agent_revision,
        r.managed_session_id,
        r.caller_id,
        r.native_session_id,
        r.attachment_id,
        r.reserved_turn,
        r.tool_call_id,
        r.operation_digest,
        r.arguments_digest,
        r.person_id,
        r.purpose,
        r.expires_at,
    ]);
    assert_eq!(
        ToolGrantRecord::parse(&serde_json::to_vec(&values)?),
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}
