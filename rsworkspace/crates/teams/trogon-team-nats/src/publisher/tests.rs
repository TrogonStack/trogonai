use async_nats::jetstream::kv;
use serde_json::Value;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use crate::{TeamSessionPublisher, TrustedTeamSessionRuntime, VerifiedTeamSessionPlan, constants::TEAM_SESSIONS};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone)]
struct FixturePlan {
    session_id: &'static str,
    project_id: &'static str,
    agent_id: &'static str,
    agent_revision: u64,
}

impl super::plan::sealed::Sealed for FixturePlan {}

impl VerifiedTeamSessionPlan for FixturePlan {
    fn session_id(&self) -> &str {
        self.session_id
    }

    fn namespace(&self) -> &str {
        "demo"
    }

    fn project_id(&self) -> &str {
        self.project_id
    }

    fn agent_id(&self) -> &str {
        self.agent_id
    }

    fn agent_revision(&self) -> u64 {
        self.agent_revision
    }

    fn plan_digest(&self) -> &[u8; 32] {
        &[0x11; 32]
    }

    fn configuration_digest(&self) -> &[u8; 32] {
        &[0x22; 32]
    }
}

fn plan() -> FixturePlan {
    FixturePlan {
        session_id: "managed-quinn",
        project_id: "shop",
        agent_id: "quinn",
        agent_revision: 1,
    }
}

fn runtime() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "quinn".into(),
        collaboration_ref: "checkout".into(),
    }
}

fn key() -> String {
    format!("{}.{}", hex::encode("demo"), hex::encode("quinn"))
}

struct Fixture {
    _broker: JetStreamTestServer,
    publisher: TeamSessionPublisher,
    sessions: kv::Store,
}

async fn open_publisher() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let sessions = js
        .create_key_value(kv::Config {
            bucket: TEAM_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = TeamSessionPublisher::open(&js).await?;
    Ok(Fixture {
        _broker: broker,
        publisher,
        sessions,
    })
}

#[tokio::test]
async fn publish_writes_the_trusted_session_owner_record() -> TestResult {
    let fixture = open_publisher().await?;
    let revision = fixture.publisher.publish(&plan(), &runtime()).await?;
    assert!(revision > 0);
    let entry = fixture.sessions.entry(key()).await?.ok_or("missing binding")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        serde_json::json!({
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "agent_id": "quinn",
            "session_id": "managed-quinn",
            "agent_revision": 1,
            "collaboration_ref": "checkout",
            "installation_id": "installation-quinn",
            "native_session_id": "session-quinn",
            "caller_id": "quinn",
        })
    );
    assert_eq!(fixture.publisher.publish(&plan(), &runtime()).await?, revision);
    Ok(())
}

#[tokio::test]
async fn publish_denies_rebinding_a_caller_and_native_session_to_another_agent() -> TestResult {
    let fixture = open_publisher().await?;
    fixture.publisher.publish(&plan(), &runtime()).await?;
    let mut rebound = plan();
    rebound.agent_id = "remy";
    rebound.session_id = "managed-remy";
    assert_eq!(
        fixture.publisher.publish(&rebound, &runtime()).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_publisher().await?;
    let revision = fixture.publisher.publish(&plan(), &runtime()).await?;
    assert_eq!(
        fixture.publisher.revoke(&plan(), &runtime(), revision + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.sessions.entry(key()).await?.is_some());
    let mut stale_runtime = runtime();
    stale_runtime.installation_id = "installation-stale".into();
    assert_eq!(
        fixture.publisher.revoke(&plan(), &stale_runtime, revision).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.sessions.entry(key()).await?.is_some());
    fixture.publisher.revoke(&plan(), &runtime(), revision).await?;
    assert!(
        fixture
            .sessions
            .entry(key())
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.publisher.revoke(&plan(), &runtime(), revision).await,
        Err(TeamServiceError::NotFound)
    );

    let mut rebound = plan();
    rebound.agent_id = "remy";
    assert_eq!(
        fixture.publisher.publish(&rebound, &runtime()).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.publisher.publish(&plan(), &runtime()).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn publish_refuses_an_altered_sessions_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let sessions = js
        .create_key_value(kv::Config {
            bucket: TEAM_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let publisher = TeamSessionPublisher::open(&js).await?;
    let mut config = sessions.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        publisher.publish(&plan(), &runtime()).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn oversized_binding_does_not_poison_the_authority_reader() -> TestResult {
    let fixture = open_publisher().await?;
    let mut invalid = runtime();
    invalid.installation_id = "x".repeat(super::VALUE_LIMIT);
    assert_eq!(
        fixture.publisher.publish(&plan(), &invalid).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert!(fixture.sessions.entry(key()).await?.is_none());
    Ok(())
}
