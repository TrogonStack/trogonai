use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use super::{ReadyAttemptPin, TeamSessionAssignmentPublisher, VerifiedBrokerAccount, assignment_key};
use crate::publisher::SessionOwnerRecord;
use crate::{
    TeamSessionPublisher, TrustedTeamSessionRuntime, VerifiedTeamSessionPlan,
    constants::{TEAM_SESSION_ASSIGNMENTS, TEAM_SESSIONS},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const EXPIRES_AT_MS: u64 = 4_102_444_800_000;

#[derive(Clone)]
struct FixturePlan {
    session_id: &'static str,
    namespace: &'static str,
    project_id: &'static str,
    agent_id: &'static str,
    agent_revision: u64,
    plan_digest: [u8; 32],
    configuration_digest: [u8; 32],
}

impl crate::publisher::plan::sealed::Sealed for FixturePlan {}

impl VerifiedTeamSessionPlan for FixturePlan {
    fn session_id(&self) -> &str {
        self.session_id
    }

    fn namespace(&self) -> &str {
        self.namespace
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
        &self.plan_digest
    }

    fn configuration_digest(&self) -> &[u8; 32] {
        &self.configuration_digest
    }
}

fn plan() -> FixturePlan {
    FixturePlan {
        session_id: "managed-quinn",
        namespace: "acp",
        project_id: "shop",
        agent_id: "quinn",
        agent_revision: 1,
        plan_digest: [0x11; 32],
        configuration_digest: [0x22; 32],
    }
}

fn runtime() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "caller-quinn".into(),
        collaboration_ref: "checkout".into(),
    }
}

fn broker() -> Result<VerifiedBrokerAccount, TeamServiceError> {
    VerifiedBrokerAccount::from_verified("ACCOUNTABCDEFGHIJKLMNOPQRSTUVWXYZ")
}

fn launch() -> Result<ReadyAttemptPin, TeamServiceError> {
    ReadyAttemptPin::new("attempt-1", [0x33; 32])
}

fn key() -> String {
    assignment_key("ACCOUNTABCDEFGHIJKLMNOPQRSTUVWXYZ", "acp", "managed-quinn", "attempt-1")
}

struct Fixture {
    broker: JetStreamTestServer,
    assignments: TeamSessionAssignmentPublisher,
    sessions: TeamSessionPublisher,
    assignment_bucket: kv::Store,
    session_bucket: kv::Store,
}

async fn open_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let assignment_bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_SESSION_ASSIGNMENTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let session_bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_SESSIONS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    Ok(Fixture {
        assignments: TeamSessionAssignmentPublisher::open(&js).await?,
        sessions: TeamSessionPublisher::open(&js).await?,
        assignment_bucket,
        session_bucket,
        broker,
    })
}

#[test]
fn ready_attempt_pin_and_broker_reject_empty_values() {
    assert_eq!(ReadyAttemptPin::new("", [0; 32]), Err(TeamServiceError::InvalidInput));
    assert_eq!(
        VerifiedBrokerAccount::from_verified(""),
        Err(TeamServiceError::InvalidInput)
    );
}

#[test]
fn assignment_record_requires_sha256_hex_digests_and_expiry() -> TestResult {
    let mut invalid = json!({
        "version": 1,
        "broker_account": "acct",
        "namespace": "acp",
        "session_id": "managed-quinn",
        "attempt_id": "attempt-1",
        "start_digest": "aa".repeat(32),
        "plan_digest": "bb".repeat(32),
        "configuration_digest": "cc".repeat(32),
        "project_id": "shop",
        "agent_id": "quinn",
        "agent_revision": 1,
        "expires_at_ms": 0,
        "tenant_id": "demo",
        "team_id": "checkout",
        "installation_id": "installation-quinn",
        "native_session_id": "session-quinn",
        "caller_id": "caller-quinn",
        "collaboration_ref": "checkout",
    });
    let parse = |value: &Value| super::SessionAssignmentRecord::parse(value.to_string().as_bytes());
    assert_eq!(parse(&invalid), Err(TeamServiceError::InvalidInput));
    invalid["expires_at_ms"] = json!(EXPIRES_AT_MS);
    let record = parse(&invalid)?;
    assert!(!record.is_expired(EXPIRES_AT_MS - 1));
    assert!(record.is_expired(EXPIRES_AT_MS));
    invalid["plan_digest"] = json!("xx".repeat(32));
    assert_eq!(parse(&invalid), Err(TeamServiceError::InvalidInput));
    Ok(())
}

#[tokio::test]
async fn create_writes_immutable_assignment_and_confirms_exact_retry() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_at(&plan(), &broker()?, &launch()?, &fixture.assignments, revision)
            .await,
        Err(TeamServiceError::Denied)
    );
    assert!(revision > 0);
    let entry = fixture.assignment_bucket.entry(key()).await?.ok_or("missing")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(record["version"], 1);
    assert_eq!(record["broker_account"], broker()?.as_str());
    assert_eq!(record["namespace"], "acp");
    assert_eq!(record["session_id"], "managed-quinn");
    assert_eq!(record["attempt_id"], "attempt-1");
    assert_eq!(record["start_digest"], hex::encode([0x33u8; 32]));
    assert_eq!(record["plan_digest"], hex::encode([0x11u8; 32]));
    assert_eq!(record["configuration_digest"], hex::encode([0x22u8; 32]));
    assert_eq!(record["expires_at_ms"], EXPIRES_AT_MS);
    assert_eq!(record["project_id"], "shop");
    assert_eq!(record["agent_id"], "quinn");
    assert_eq!(record["agent_revision"], 1);
    assert_eq!(record["tenant_id"], "demo");
    assert_eq!(record["caller_id"], "caller-quinn");
    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await?,
        revision
    );
    Ok(())
}

#[tokio::test]
async fn create_exclusive_conflicts_on_existing_byte_identical_assignment() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create_exclusive(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    assert!(revision > 0);
    assert_eq!(
        fixture
            .assignments
            .create_exclusive(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );
    let entry = fixture.assignment_bucket.entry(key()).await?.ok_or("missing")?;
    assert_eq!(entry.revision, revision);
    assert_eq!(serde_json::from_slice::<Value>(&entry.value)?["version"], 2);
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );
    let receipt = fixture
        .sessions
        .publish_assigned_at(&plan(), &broker()?, &launch()?, &fixture.assignments, revision)
        .await?;
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_at(&plan(), &broker()?, &launch()?, &fixture.assignments, revision)
            .await,
        Err(TeamServiceError::Conflict)
    );
    fixture.sessions.check_assigned(&fixture.assignments, &receipt).await?;
    Ok(())
}

#[tokio::test]
async fn create_exclusive_simultaneous_starts_have_one_owner() -> TestResult {
    let fixture = open_fixture().await?;
    let plan = plan();
    let broker = broker()?;
    let launch = launch()?;
    let runtime = runtime();
    let assignments = &fixture.assignments;
    let results = tokio::join!(
        assignments.create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS),
        assignments.create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS),
    );
    let owner = match results {
        (Ok(revision), Err(TeamServiceError::Conflict)) | (Err(TeamServiceError::Conflict), Ok(revision)) => revision,
        _ => return Err("expected exactly one exclusive owner".into()),
    };
    assert!(owner > 0);
    let entry = fixture.assignment_bucket.entry(key()).await?.ok_or("missing")?;
    assert_eq!(entry.revision, owner);
    assert_eq!(
        assignments
            .create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn create_exclusive_loser_cannot_resurrect_a_deleted_key() -> TestResult {
    let fixture = open_fixture().await?;
    let plan = plan();
    let broker = broker()?;
    let launch = launch()?;
    let runtime = runtime();
    let revision = fixture
        .assignments
        .create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS)
        .await?;
    fixture
        .assignments
        .revoke(&plan, &broker, &launch, &runtime, revision)
        .await?;
    let assignments = &fixture.assignments;
    let results = tokio::join!(
        assignments.create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS),
        assignments.create_exclusive(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS),
    );
    assert_eq!(results.0, Err(TeamServiceError::Conflict));
    assert_eq!(results.1, Err(TeamServiceError::Conflict));
    assert!(
        fixture
            .assignment_bucket
            .entry(key())
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        assignments
            .create(&plan, &broker, &launch, &runtime, EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn create_denies_substitution_of_plan_runtime_or_expiry_pins() -> TestResult {
    let fixture = open_fixture().await?;
    fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;

    let mut rebound = plan();
    rebound.agent_id = "remy";
    assert_eq!(
        fixture
            .assignments
            .create(&rebound, &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );

    let mut other_config = plan();
    other_config.configuration_digest = [0x99; 32];
    assert_eq!(
        fixture
            .assignments
            .create(&other_config, &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );

    let mut other_runtime = runtime();
    other_runtime.caller_id = "intruder".into();
    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &other_runtime, EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );

    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS + 1)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_blocks_tombstone_resurrection_and_stale_attempts() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    assert_eq!(
        fixture
            .assignments
            .revoke(&plan(), &broker()?, &launch()?, &runtime(), revision + 1)
            .await,
        Err(TeamServiceError::Conflict)
    );
    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), revision)
        .await?;
    assert_eq!(
        fixture.assignments.resolve(&plan(), &broker()?, &launch()?).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn publish_assigned_pins_assignment_and_confirms_exact_retry() -> TestResult {
    let fixture = open_fixture().await?;
    let assignment_revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
        .await?;
    assert_eq!(
        receipt.expected.assignment.as_ref().ok_or("missing pin")?.revision,
        assignment_revision
    );
    assert_eq!(receipt.expected.tenant_id, "demo");
    assert_eq!(receipt.expected.caller_id, "caller-quinn");
    let binding_key = format!("{}.{}", hex::encode("demo"), hex::encode("caller-quinn"));
    let entry = fixture.session_bucket.entry(binding_key).await?.ok_or("missing")?;
    assert_eq!(entry.revision, receipt.binding_revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(record["version"], 2);
    assert_eq!(record["assignment"]["revision"], assignment_revision);
    assert_eq!(record["assignment"]["configuration_digest"], hex::encode([0x22u8; 32]));
    assert_eq!(record["assignment"]["plan_digest"], hex::encode([0x11u8; 32]));
    assert_eq!(record["assignment"]["start_digest"], hex::encode([0x33u8; 32]));
    assert_eq!(record["assignment"]["expires_at_ms"], EXPIRES_AT_MS);

    let retry = fixture
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
        .await?;
    assert_eq!(retry, receipt);

    assert_eq!(
        fixture.sessions.publish(&plan(), &runtime()).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn expired_assignment_cannot_bind_but_can_still_be_torn_down() -> TestResult {
    let fixture = open_fixture().await?;
    let expired = 1;
    let record = super::SessionAssignmentRecord::from_verified(&plan(), &broker()?, &launch()?, &runtime(), expired)?;
    let revision = fixture.assignment_bucket.put(key(), record.encode()?.into()).await?;
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );
    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), revision)
        .await?;
    Ok(())
}

#[tokio::test]
async fn publish_assigned_denies_stale_or_rotated_assignment() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
        .await?;

    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), revision)
        .await?;
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );

    let rotated = ReadyAttemptPin::new("attempt-2", [0x44; 32])?;
    let rotated_revision = fixture
        .assignments
        .create(&plan(), &broker()?, &rotated, &runtime(), EXPIRES_AT_MS)
        .await?;
    assert_ne!(rotated_revision, revision);
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );

    // Existing caller already holds a v2 binding for the revoked attempt; a
    // different attempt cannot silently overwrite or confirm it.
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &rotated, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );

    assert_eq!(
        fixture.sessions.check_assigned(&fixture.assignments, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    fixture.sessions.revoke_assigned(&receipt).await?;
    Ok(())
}

#[tokio::test]
async fn revoke_assigned_requires_exact_receipt() -> TestResult {
    let fixture = open_fixture().await?;
    let assignment_revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
        .await?;

    let mut stale = receipt.clone();
    stale.binding_revision += 1;
    assert_eq!(
        fixture.sessions.revoke_assigned(&stale).await,
        Err(TeamServiceError::Conflict)
    );

    fixture.sessions.revoke_assigned(&receipt).await?;
    let binding_key = format!("{}.{}", hex::encode("demo"), hex::encode("caller-quinn"));
    assert!(
        fixture
            .session_bucket
            .entry(binding_key)
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );

    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), assignment_revision)
        .await?;
    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn resolve_and_publish_fail_closed_when_assignment_bucket_is_altered() -> TestResult {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let assignments = js
        .create_key_value(kv::Config {
            bucket: TEAM_SESSION_ASSIGNMENTS.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    js.create_key_value(kv::Config {
        bucket: TEAM_SESSIONS.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    let publisher = TeamSessionAssignmentPublisher::open(&js).await?;
    let sessions = TeamSessionPublisher::open(&js).await?;
    publisher
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;

    let mut config = assignments.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;

    assert_eq!(
        publisher.resolve(&plan(), &broker()?, &launch()?).await,
        Err(TeamServiceError::Unavailable)
    );
    assert_eq!(
        sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &publisher)
            .await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn publication_requires_the_assigned_account_start_and_plan() -> TestResult {
    let f = open_fixture().await?;
    f.assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let other_plan = FixturePlan {
        plan_digest: [0x44; 32],
        ..plan()
    };
    for (identity, account, attempt) in [
        (
            plan(),
            VerifiedBrokerAccount::from_verified("other-account")?,
            launch()?,
        ),
        (plan(), broker()?, ReadyAttemptPin::new("attempt-1", [0x55; 32])?),
        (other_plan, broker()?, launch()?),
    ] {
        assert_eq!(
            f.sessions
                .publish_assigned(&identity, &account, &attempt, &f.assignments)
                .await,
            Err(TeamServiceError::Denied)
        );
    }
    let caller = crate::publisher::binding_key("demo", "caller-quinn");
    assert!(f.session_bucket.entry(caller).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn rewriting_identical_inventory_invalidates_the_old_binding() -> TestResult {
    let f = open_fixture().await?;
    f.assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let receipt = f
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &f.assignments)
        .await?;
    let entry = f.assignment_bucket.entry(key()).await?.ok_or("missing")?;
    let replaced = f.assignment_bucket.put(key(), entry.value).await?;
    assert_ne!(replaced, entry.revision);
    assert_eq!(
        f.sessions.check_assigned(&f.assignments, &receipt).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        f.sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &f.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );
    f.sessions.revoke_assigned(&receipt).await?;
    Ok(())
}

#[test]
fn malformed_binding_pins_are_rejected_before_inventory_lookup() -> TestResult {
    let assignment =
        super::SessionAssignmentRecord::from_verified(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)?;
    let binding = SessionOwnerRecord::from_assignment(&plan(), &assignment, 1)?;
    for (field, value) in [
        ("start_digest", json!("")),
        ("plan_digest", json!("x".repeat(64))),
        ("configuration_digest", json!("00")),
        ("expires_at_ms", json!(0)),
    ] {
        let mut invalid = serde_json::to_value(&binding)?;
        invalid["assignment"][field] = value;
        assert_eq!(
            SessionOwnerRecord::parse(&serde_json::to_vec(&invalid)?),
            Err(TeamServiceError::InvalidInput)
        );
    }
    Ok(())
}

#[tokio::test]
async fn owned_publication_refuses_replacement_before_creating_a_binding() -> TestResult {
    let f = open_fixture().await?;
    let revision = f
        .assignments
        .create_exclusive(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let entry = f.assignment_bucket.entry(key()).await?.ok_or("missing assignment")?;
    let mut record: Value = serde_json::from_slice(&entry.value)?;
    record["caller_id"] = json!("other-caller");
    f.assignment_bucket
        .put(key(), serde_json::to_vec(&record)?.into())
        .await?;
    assert_eq!(
        f.sessions
            .publish_assigned_at(&plan(), &broker()?, &launch()?, &f.assignments, revision)
            .await,
        Err(TeamServiceError::Conflict)
    );
    for caller in ["caller-quinn", "other-caller"] {
        let key = crate::publisher::binding_key("demo", caller);
        assert!(f.session_bucket.entry(key).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn read_nonexclusive_returns_runtime_revision_and_expiry() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let issued = fixture
        .assignments
        .read_nonexclusive(&plan(), &broker()?, &launch()?)
        .await?;
    assert_eq!(issued.runtime, runtime());
    assert_eq!(issued.revision, revision);
    assert_eq!(issued.expires_at_ms, EXPIRES_AT_MS);
    Ok(())
}

#[tokio::test]
async fn read_nonexclusive_denies_missing_tombstoned_mismatched_expired_and_exclusive() -> TestResult {
    let fixture = open_fixture().await?;
    assert_eq!(
        fixture
            .assignments
            .read_nonexclusive(&plan(), &broker()?, &launch()?)
            .await,
        Err(TeamServiceError::Denied)
    );

    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), revision)
        .await?;
    assert_eq!(
        fixture
            .assignments
            .read_nonexclusive(&plan(), &broker()?, &launch()?)
            .await,
        Err(TeamServiceError::Denied)
    );

    assert_eq!(
        fixture
            .assignments
            .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
            .await,
        Err(TeamServiceError::Denied)
    );
    let fresh = ReadyAttemptPin::new("attempt-2", [0x33; 32])?;
    fixture
        .assignments
        .create(&plan(), &broker()?, &fresh, &runtime(), EXPIRES_AT_MS)
        .await?;
    let mut other_plan = plan();
    other_plan.plan_digest = [0x44; 32];
    assert_eq!(
        fixture
            .assignments
            .read_nonexclusive(&other_plan, &broker()?, &fresh)
            .await,
        Err(TeamServiceError::Denied)
    );

    let expired_key = assignment_key(
        "ACCOUNTABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "acp",
        "managed-quinn",
        "attempt-expired",
    );
    let expired_launch = ReadyAttemptPin::new("attempt-expired", [0x33; 32])?;
    let expired = super::SessionAssignmentRecord::from_verified(&plan(), &broker()?, &expired_launch, &runtime(), 1)?;
    fixture
        .assignment_bucket
        .put(expired_key, expired.encode()?.into())
        .await?;
    assert_eq!(
        fixture
            .assignments
            .read_nonexclusive(&plan(), &broker()?, &expired_launch)
            .await,
        Err(TeamServiceError::Denied)
    );

    let exclusive = ReadyAttemptPin::new("attempt-exclusive", [0x55; 32])?;
    fixture
        .assignments
        .create_exclusive(&plan(), &broker()?, &exclusive, &runtime(), EXPIRES_AT_MS)
        .await?;
    assert_eq!(
        fixture
            .assignments
            .read_nonexclusive(&plan(), &broker()?, &exclusive)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn publish_assigned_once_claims_exact_nonexclusive_revision_exclusively() -> TestResult {
    let fixture = open_fixture().await?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let issued = fixture
        .assignments
        .read_nonexclusive(&plan(), &broker()?, &launch()?)
        .await?;
    assert_eq!(issued.revision, revision);

    let receipt = fixture
        .sessions
        .publish_assigned_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
        .await?;
    assert_eq!(
        receipt.expected.assignment.as_ref().ok_or("missing pin")?.revision,
        revision
    );
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
            .await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture
            .sessions
            .publish_assigned(&plan(), &broker()?, &launch()?, &fixture.assignments)
            .await,
        Err(TeamServiceError::Denied)
    );
    fixture.sessions.check_assigned(&fixture.assignments, &receipt).await?;
    Ok(())
}

#[tokio::test]
async fn publish_assigned_once_denies_exclusive_inventory_and_stale_revision() -> TestResult {
    let fixture = open_fixture().await?;
    let exclusive_revision = fixture
        .assignments
        .create_exclusive(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let mut issued = super::PreissuedTeamSessionAssignment {
        runtime: runtime(),
        revision: exclusive_revision,
        expires_at_ms: EXPIRES_AT_MS,
    };
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
            .await,
        Err(TeamServiceError::Denied)
    );
    let exclusive = fixture
        .sessions
        .publish_assigned_at(
            &plan(),
            &broker()?,
            &launch()?,
            &fixture.assignments,
            exclusive_revision,
        )
        .await?;
    fixture.sessions.revoke_assigned(&exclusive).await?;
    fixture
        .assignments
        .revoke(&plan(), &broker()?, &launch()?, &runtime(), exclusive_revision)
        .await?;

    let rotated = ReadyAttemptPin::new("attempt-2", [0x66; 32])?;
    let revision = fixture
        .assignments
        .create(&plan(), &broker()?, &rotated, &runtime(), EXPIRES_AT_MS)
        .await?;
    issued.revision = revision + 1;
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_once(&plan(), &broker()?, &rotated, &fixture.assignments, &issued)
            .await,
        Err(TeamServiceError::Conflict)
    );
    issued.revision = revision;
    issued.runtime.caller_id = "different".into();
    assert_eq!(
        fixture
            .sessions
            .publish_assigned_once(&plan(), &broker()?, &rotated, &fixture.assignments, &issued)
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn check_claimed_once_attests_matching_v3_without_changing_revisions() -> TestResult {
    let fixture = open_fixture().await?;
    let assignment_revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let issued = fixture
        .assignments
        .read_nonexclusive(&plan(), &broker()?, &launch()?)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
        .await?;
    let binding_key = crate::publisher::binding_key("demo", "caller-quinn");
    let before_binding = fixture
        .session_bucket
        .entry(&binding_key)
        .await?
        .ok_or("missing binding")?;
    let before_assignment = fixture
        .assignment_bucket
        .entry(key())
        .await?
        .ok_or("missing assignment")?;
    assert_eq!(before_binding.revision, receipt.binding_revision);
    assert_eq!(before_assignment.revision, assignment_revision);

    fixture
        .sessions
        .check_claimed_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
        .await?;

    let after_binding = fixture
        .session_bucket
        .entry(&binding_key)
        .await?
        .ok_or("missing binding")?;
    let after_assignment = fixture
        .assignment_bucket
        .entry(key())
        .await?
        .ok_or("missing assignment")?;
    assert_eq!(after_binding.revision, before_binding.revision);
    assert_eq!(after_assignment.revision, before_assignment.revision);
    assert_eq!(after_binding.value, before_binding.value);
    assert_eq!(after_assignment.value, before_assignment.value);
    Ok(())
}

#[tokio::test]
async fn check_claimed_once_denies_missing_legacy_stale_revoked_and_retained() -> TestResult {
    let missing = open_fixture().await?;
    let missing_revision = missing
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let missing_issued = missing
        .assignments
        .read_nonexclusive(&plan(), &broker()?, &launch()?)
        .await?;
    assert_eq!(missing_issued.revision, missing_revision);
    assert_eq!(
        missing
            .sessions
            .check_claimed_once(&plan(), &broker()?, &launch()?, &missing.assignments, &missing_issued)
            .await,
        Err(TeamServiceError::Denied)
    );

    let legacy = missing
        .sessions
        .publish_assigned(&plan(), &broker()?, &launch()?, &missing.assignments)
        .await?;
    assert_eq!(legacy.expected.version, 2);
    assert_eq!(
        missing
            .sessions
            .check_claimed_once(&plan(), &broker()?, &launch()?, &missing.assignments, &missing_issued)
            .await,
        Err(TeamServiceError::Denied)
    );

    let fixture = open_fixture().await?;
    let assignment_revision = fixture
        .assignments
        .create(&plan(), &broker()?, &launch()?, &runtime(), EXPIRES_AT_MS)
        .await?;
    let issued = fixture
        .assignments
        .read_nonexclusive(&plan(), &broker()?, &launch()?)
        .await?;
    let receipt = fixture
        .sessions
        .publish_assigned_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
        .await?;
    let binding_key = crate::publisher::binding_key("demo", "caller-quinn");
    let mut stale = issued.clone();
    stale.revision = assignment_revision + 1;
    assert_eq!(
        fixture
            .sessions
            .check_claimed_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &stale)
            .await,
        Err(TeamServiceError::Conflict)
    );
    stale.revision = assignment_revision;
    stale.runtime.caller_id = "different".into();
    assert_eq!(
        fixture
            .sessions
            .check_claimed_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &stale)
            .await,
        Err(TeamServiceError::Denied)
    );

    let before_assignment = fixture
        .assignment_bucket
        .entry(key())
        .await?
        .ok_or("missing assignment")?;
    let before_binding = fixture
        .session_bucket
        .entry(&binding_key)
        .await?
        .ok_or("missing binding")?;
    fixture.sessions.revoke_assigned(&receipt).await?;
    assert_eq!(
        fixture
            .sessions
            .check_claimed_once(&plan(), &broker()?, &launch()?, &fixture.assignments, &issued)
            .await,
        Err(TeamServiceError::Denied)
    );
    let retained = fixture.session_bucket.entry(&binding_key).await?;
    assert!(retained.is_none_or(|entry| entry.operation != kv::Operation::Put));
    let after_assignment = fixture
        .assignment_bucket
        .entry(key())
        .await?
        .ok_or("missing assignment")?;
    assert_eq!(after_assignment.revision, before_assignment.revision);
    assert_eq!(after_assignment.value, before_assignment.value);
    assert_ne!(
        fixture
            .session_bucket
            .entry(&binding_key)
            .await?
            .map(|entry| entry.revision),
        Some(before_binding.revision)
    );
    Ok(())
}
mod exclusive_tests;
mod runtime_checks_tests;
