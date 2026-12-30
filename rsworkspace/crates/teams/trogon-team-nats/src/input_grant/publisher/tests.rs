use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use super::{SessionInputGrantPublisher, TrustedSessionInputGrant};
use crate::input_grant::{SessionInputGrants, TEAM_INPUT_GRANTS, grant_key};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn now_ms() -> Result<u64, Box<dyn std::error::Error>> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn grant(expires_at: u64) -> TrustedSessionInputGrant {
    TrustedSessionInputGrant {
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: "sol".into(),
        person_id: "quinn".into(),
        expires_at,
    }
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
    publisher: SessionInputGrantPublisher,
    bucket: kv::Store,
}

async fn open_publisher() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = SessionInputGrantPublisher::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        js,
        publisher,
        bucket,
    })
}

#[tokio::test]
async fn issue_writes_a_live_review_focus_grant_with_exact_receipt() -> TestResult {
    let fixture = open_publisher().await?;
    let expires_at = now_ms()? + 60_000;
    let desired = grant(expires_at);
    let receipt = fixture.publisher.issue(&desired).await?;
    assert!(receipt.revision() > 0);
    assert_eq!(receipt.expires_at(), expires_at);
    assert_eq!(receipt.tenant_id(), "demo");
    assert_eq!(receipt.project_id(), "shop");
    assert_eq!(receipt.team_id(), "checkout");
    assert_eq!(receipt.agent_id(), "sol");
    assert_eq!(receipt.person_id(), "quinn");

    let entry = fixture
        .bucket
        .entry(grant_key("shop", "checkout", "sol", "quinn"))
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
            "person_id": "quinn",
            "purpose": "review_focus",
            "expires_at": expires_at,
        })
    );

    let grants = SessionInputGrants::open(&fixture.js, tenant()).await?;
    grants.require(&person("quinn")?, "shop", "checkout", "sol").await?;
    Ok(())
}

#[tokio::test]
async fn issue_refuses_an_existing_or_identical_live_grant() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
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
    let desired = grant(now_ms()? + 60_000);
    let receipt = fixture.publisher.issue(&desired).await?;
    fixture.publisher.revoke(&receipt).await?;
    assert_eq!(
        fixture.publisher.issue(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    let grants = SessionInputGrants::open(&fixture.js, tenant()).await?;
    assert_eq!(
        grants.require(&person("quinn")?, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn replace_renews_only_the_exact_receipt() -> TestResult {
    let fixture = open_publisher().await?;
    let first = grant(now_ms()? + 60_000);
    let receipt = fixture.publisher.issue(&first).await?;
    let renewed = grant(now_ms()? + 120_000);
    let saved = serde_json::to_vec(&receipt)?;
    let reopened = SessionInputGrantPublisher::open(&fixture.js, tenant()).await?;
    let next = reopened.replace(&serde_json::from_slice(&saved)?, &renewed).await?;
    assert!(next.revision() > receipt.revision());
    assert_eq!(next.expires_at(), renewed.expires_at);

    assert_eq!(
        fixture.publisher.replace(&receipt, &renewed).await.err(),
        Some(TeamServiceError::Conflict)
    );

    let mut foreign = renewed.clone();
    foreign.person_id = "remy".into();
    assert_eq!(
        fixture.publisher.replace(&next, &foreign).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    let grants = SessionInputGrants::open(&fixture.js, tenant()).await?;
    grants.require(&person("quinn")?, "shop", "checkout", "sol").await?;
    Ok(())
}

#[tokio::test]
async fn revoke_requires_the_exact_receipt_and_blocks_stale_attempts() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
    let receipt = fixture.publisher.issue(&desired).await?;
    let renewed = grant(now_ms()? + 120_000);
    let next = fixture.publisher.replace(&receipt, &renewed).await?;

    assert_eq!(
        fixture.publisher.revoke(&receipt).await,
        Err(TeamServiceError::Conflict)
    );
    let entry = fixture
        .bucket
        .entry(grant_key("shop", "checkout", "sol", "quinn"))
        .await?
        .ok_or("grant should remain")?;
    assert_eq!(entry.revision, next.revision());

    fixture.publisher.revoke(&next).await?;
    assert!(
        fixture
            .bucket
            .entry(grant_key("shop", "checkout", "sol", "quinn"))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(fixture.publisher.revoke(&next).await, Err(TeamServiceError::NotFound));
    Ok(())
}

#[tokio::test]
async fn publisher_fails_closed_on_malformed_existing_data() -> TestResult {
    let fixture = open_publisher().await?;
    let key = grant_key("shop", "checkout", "sol", "quinn");
    fixture.bucket.put(&key, b"{not-json".to_vec().into()).await?;
    let desired = grant(now_ms()? + 60_000);
    assert_eq!(
        fixture.publisher.issue(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );

    let forged = super::SessionInputGrantReceipt {
        revision: 1,
        bucket_created: fixture.publisher.bucket_created(),
        expected: crate::input_grant::InputGrantRecord {
            version: 1,
            tenant_id: "demo".into(),
            project_id: "shop".into(),
            team_id: "checkout".into(),
            agent_id: "sol".into(),
            person_id: "quinn".into(),
            purpose: "review_focus".into(),
            expires_at: desired.expires_at,
        },
    };
    assert_eq!(
        fixture.publisher.replace(&forged, &desired).await.err(),
        Some(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.publisher.revoke(&forged).await.err(),
        Some(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn publisher_refuses_an_altered_input_grants_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = SessionInputGrantPublisher::open(&js, tenant()).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        publisher.issue(&grant(now_ms()? + 60_000)).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn validation_rejects_wildcards_past_deadlines_and_zero_revision() -> TestResult {
    let fixture = open_publisher().await?;

    let mut wildcard = grant(now_ms()? + 60_000);
    wildcard.agent_id = "sol.*".into();
    assert_eq!(
        fixture.publisher.issue(&wildcard).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    let mut empty = grant(now_ms()? + 60_000);
    empty.person_id.clear();
    assert_eq!(
        fixture.publisher.issue(&empty).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    assert_eq!(
        grant(now_ms()?.saturating_sub(1).max(1)).validate().err(),
        Some(TeamServiceError::InvalidInput)
    );
    assert_eq!(grant(now_ms()?).validate().err(), Some(TeamServiceError::InvalidInput));

    let receipt = fixture.publisher.issue(&grant(now_ms()? + 60_000)).await?;
    let mut stale = receipt.clone();
    stale.revision = 0;
    assert_eq!(
        fixture
            .publisher
            .replace(&stale, &grant(now_ms()? + 120_000))
            .await
            .err(),
        Some(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.publisher.revoke(&stale).await.err(),
        Some(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn open_never_creates_the_input_grants_bucket() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    assert_eq!(
        SessionInputGrantPublisher::open(&js, tenant()).await.err(),
        Some(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn publisher_and_reader_refuse_identical_grants_after_bucket_replacement() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
    let old = fixture.publisher.issue(&desired).await?;
    let reader = SessionInputGrants::open(&fixture.js, tenant()).await?;
    fixture.js.delete_key_value(TEAM_INPUT_GRANTS).await?;
    fixture
        .js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let replacement = SessionInputGrantPublisher::open(&fixture.js, tenant()).await?;
    let new = replacement.issue(&desired).await?;
    assert_eq!(old.revision(), new.revision());
    assert_eq!(fixture.publisher.revoke(&old).await, Err(TeamServiceError::Unavailable));
    assert_eq!(
        reader.require(&person("quinn")?, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Unavailable)
    );
    assert_eq!(replacement.revoke(&old).await, Err(TeamServiceError::Conflict));
    assert_eq!(
        replacement.replace(&old, &desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    replacement.revoke(&new).await?;
    Ok(())
}

#[tokio::test]
async fn only_one_issuer_wins_and_foreign_tenants_cannot_write() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
    let other = SessionInputGrantPublisher::open(&fixture.js, TenantId { value: "other".into() }).await?;
    assert_eq!(other.issue(&desired).await.err(), Some(TeamServiceError::Denied));
    let publisher = &fixture.publisher;
    let (left, right) = tokio::join!(publisher.issue(&desired), publisher.issue(&desired));
    let receipt = match (left, right) {
        (Ok(winner), Err(TeamServiceError::Conflict)) | (Err(TeamServiceError::Conflict), Ok(winner)) => winner,
        _ => return Err("expected one winning receipt".into()),
    };
    assert_eq!(other.revoke(&receipt).await, Err(TeamServiceError::Conflict));
    publisher.revoke(&receipt).await?;
    Ok(())
}

#[tokio::test]
async fn check_recovers_the_exact_live_receipt_without_writing() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
    let issued = fixture.publisher.issue(&desired).await?;
    let before = fixture.bucket.stream.get_info().await?.state.last_sequence;

    let recovered = fixture.publisher.check(&desired).await?;
    assert_eq!(recovered, issued);
    assert_eq!(fixture.bucket.stream.get_info().await?.state.last_sequence, before);

    let mut stale = desired.clone();
    stale.expires_at = desired.expires_at.saturating_sub(1).max(1);
    assert_eq!(
        fixture.publisher.check(&stale).await.err(),
        Some(TeamServiceError::Conflict)
    );

    let mut mismatched = desired.clone();
    mismatched.person_id = "remy".into();
    assert_eq!(
        fixture.publisher.check(&mismatched).await.err(),
        Some(TeamServiceError::NotFound)
    );

    let mut foreign = desired.clone();
    foreign.tenant_id = "other".into();
    assert_eq!(
        fixture.publisher.check(&foreign).await.err(),
        Some(TeamServiceError::Denied)
    );

    let other = SessionInputGrantPublisher::open(&fixture.js, TenantId { value: "other".into() }).await?;
    assert_eq!(other.check(&desired).await.err(), Some(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn check_refuses_malformed_revoked_and_mismatched_inputs() -> TestResult {
    let fixture = open_publisher().await?;
    let key = grant_key("shop", "checkout", "sol", "quinn");
    let desired = grant(now_ms()? + 60_000);

    assert_eq!(
        fixture.publisher.check(&desired).await.err(),
        Some(TeamServiceError::NotFound)
    );

    fixture.bucket.put(&key, b"{not-json".to_vec().into()).await?;
    assert_eq!(
        fixture.publisher.check(&desired).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    let mut wildcard = desired.clone();
    wildcard.agent_id = "sol.*".into();
    assert_eq!(
        fixture.publisher.check(&wildcard).await.err(),
        Some(TeamServiceError::InvalidInput)
    );

    let revoked = open_publisher().await?;
    let receipt = revoked.publisher.issue(&desired).await?;
    revoked.publisher.revoke(&receipt).await?;
    assert_eq!(
        revoked.publisher.check(&desired).await.err(),
        Some(TeamServiceError::NotFound)
    );

    let live = open_publisher().await?;
    let issued = live.publisher.issue(&desired).await?;
    let renewed = grant(now_ms()? + 120_000);
    let next = live.publisher.replace(&issued, &renewed).await?;
    assert_eq!(
        live.publisher.check(&desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    assert_eq!(live.publisher.check(&renewed).await?, next);
    Ok(())
}

#[tokio::test]
async fn check_recovers_expired_grants_for_mutations_but_not_readers() -> TestResult {
    let fixture = open_publisher().await?;
    let expires_at = now_ms()?.saturating_sub(1).max(1);
    let expired = grant(expires_at);
    let key = grant_key("shop", "checkout", "sol", "quinn");
    let record = crate::input_grant::InputGrantRecord::from_trusted(&expired)?;
    let revision = fixture.bucket.put(&key, record.encode()?.into()).await?;

    let grants = SessionInputGrants::open(&fixture.js, tenant()).await?;
    assert_eq!(
        grants.require(&person("quinn")?, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Denied)
    );

    let recovered = fixture.publisher.check(&expired).await?;
    assert_eq!(recovered.revision(), revision);
    assert_eq!(recovered.expires_at(), expires_at);

    let renewed = grant(now_ms()? + 60_000);
    let next = fixture.publisher.replace(&recovered, &renewed).await?;
    grants.require(&person("quinn")?, "shop", "checkout", "sol").await?;
    assert_eq!(
        fixture.publisher.check(&expired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    assert_eq!(fixture.publisher.check(&renewed).await?, next);

    fixture.publisher.revoke(&next).await?;
    assert_eq!(
        grants.require(&person("quinn")?, "shop", "checkout", "sol").await,
        Err(TeamServiceError::Denied)
    );

    let again = fixture.bucket.put(&key, record.encode()?.into()).await?;
    let for_revoke = fixture.publisher.check(&expired).await?;
    assert_eq!(for_revoke.revision(), again);
    fixture.publisher.revoke(&for_revoke).await?;
    assert_eq!(
        fixture.publisher.check(&expired).await.err(),
        Some(TeamServiceError::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn check_preserves_bucket_creation_so_old_receipts_stay_invalid() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(now_ms()? + 60_000);
    let old = fixture.publisher.issue(&desired).await?;
    assert_eq!(fixture.publisher.check(&desired).await?, old);

    fixture.js.delete_key_value(TEAM_INPUT_GRANTS).await?;
    fixture
        .js
        .create_key_value(kv::Config {
            bucket: TEAM_INPUT_GRANTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let replacement = SessionInputGrantPublisher::open(&fixture.js, tenant()).await?;
    let new = replacement.issue(&desired).await?;
    assert_eq!(replacement.check(&desired).await?, new);
    assert_eq!(old.revision(), new.revision());
    assert_eq!(
        replacement.replace(&old, &desired).await.err(),
        Some(TeamServiceError::Conflict)
    );
    assert_eq!(replacement.revoke(&old).await, Err(TeamServiceError::Conflict));
    replacement.revoke(&new).await?;
    Ok(())
}
