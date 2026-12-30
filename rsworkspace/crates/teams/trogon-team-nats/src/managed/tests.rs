use std::num::NonZeroU32;

use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use serde_json::{Value, json};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionReader, AgentRevisionStreamId,
    provision_agent_revision_history_stream, wire::agent,
    wire::agent::__buffa::oneof::agent_event::Event as RegistryChange,
};
use trogon_team_service::{TeamCaller, TeamService, TeamServiceError};
use trogonai_proto::teams::{
    AddMemberRequest, AgentId, CreateTeamRequest, ProjectId, RemoveMemberRequest, TeamId, TenantId,
};

use crate::{
    LiveTeamHierarchy, ManagedTeamAccess, ProjectAgentDirectory, ProjectTeamPolicy, TeamJetStreamStore,
    TeamStoreConfig,
    constants::{RESOURCE_HIERARCHY, TEAM_SESSION_ASSIGNMENTS, TEAM_SESSIONS},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}

fn team() -> TeamId {
    TeamId {
        value: Some("checkout".into()),
    }
}

fn capacity() -> NonZeroU32 {
    NonZeroU32::new(1_048_576).unwrap_or(NonZeroU32::MIN)
}

fn session_record(agent: &str) -> Value {
    json!({
        "version": 1,
        "tenant_id": "demo",
        "project_id": "shop",
        "team_id": "checkout",
        "agent_id": agent,
        "session_id": format!("managed-{agent}"),
        "agent_revision": 1,
        "collaboration_ref": "checkout",
        "installation_id": format!("installation-{agent}"),
        "native_session_id": format!("session-{agent}"),
        "caller_id": agent,
    })
}

fn session_key(caller: &str) -> String {
    format!("{}.{}", hex::encode(tenant().value), hex::encode(caller))
}

async fn bucket(js: &jetstream::Context, name: &str) -> TestResult<kv::Store> {
    Ok(js
        .create_key_value(kv::Config {
            bucket: name.into(),
            history: 5,
            ..Default::default()
        })
        .await?)
}

async fn provision_agent(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig, agent: &str) -> TestResult {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new(agent)?))?;
    let change = RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
        agent_id: agent.into(),
        parent: "shop".into(),
        revision: 1,
        configuration_ref: agent::AgentConfigurationRef {
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: vec![1; 32],
            }
            .into(),
        }
        .into(),
        public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
        ..Default::default()
    }));
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    // Event ids must be unique across the shared registry stream, not only per subject.
    let mut id = [0u8; 16];
    let len = agent.len().min(id.len());
    id[..len].copy_from_slice(&agent.as_bytes()[..len]);
    append_stream(
        js,
        subject,
        Some(0),
        &[Event {
            id: hex::encode(id).parse()?,
            r#type: event.event_type()?.to_owned(),
            content: event.encode()?,
            headers: Headers::empty(),
        }],
    )
    .await?;
    Ok(())
}

async fn membership(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig) -> TestResult<Membership> {
    let reader = AgentRevisionReader::open(js.clone(), registry.clone()).await?;
    let directory = ProjectAgentDirectory::new(tenant(), project(), reader)?;
    let hierarchy = LiveTeamHierarchy::open(js, tenant(), project()).await?;
    let policy = ProjectTeamPolicy::open(tenant(), js, hierarchy).await?;
    let store = TeamJetStreamStore::open(js.clone(), &TeamStoreConfig::new(tenant(), capacity())?).await?;
    Ok(TeamService::new(store, policy, directory))
}

fn admin() -> TestResult<TeamCaller> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("admin")?),
    ))
}

struct Fixture {
    _broker: JetStreamTestServer,
    js: jetstream::Context,
    registry: AgentRevisionHistoryConfig,
    hierarchy: kv::Store,
    sessions: kv::Store,
    access: ManagedTeamAccess,
}

impl Fixture {
    async fn open() -> TestResult<Self> {
        let broker = JetStreamTestServer::start_with_atomic_batches().await;
        let js = broker.jetstream().await;
        let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
        provision_agent_revision_history_stream(&js, &registry).await?;

        let hierarchy = bucket(&js, RESOURCE_HIERARCHY).await?;
        let sessions = bucket(&js, TEAM_SESSIONS).await?;
        let roles = bucket(&js, PROJECT_MEMBERSHIP_BUCKET).await?;
        hierarchy
            .put(
                format!(
                    "projects.{}.{}",
                    hex::encode(tenant().value),
                    hex::encode(project().value)
                ),
                "live".into(),
            )
            .await?;
        roles
            .put(
                membership_key_for("shop", "admin"),
                ProjectRole::Administrator.as_str().into(),
            )
            .await?;

        let service = membership(&js, &registry).await?;
        let admin = admin()?;
        service
            .create_team(
                &admin,
                CreateTeamRequest {
                    project_id: MessageField::some(project()),
                    team_id: MessageField::some(team()),
                },
            )
            .await?;
        for (revision, agent) in [(1u64, "sol"), (2, "kit")] {
            provision_agent(&js, &registry, agent).await?;
            hierarchy
                .put(
                    format!("agents.{}.{}", hex::encode(tenant().value), hex::encode(agent)),
                    project().value.clone().into(),
                )
                .await?;
            sessions
                .put(session_key(agent), serde_json::to_vec(&session_record(agent))?.into())
                .await?;
            service
                .add_member(
                    &admin,
                    AddMemberRequest {
                        project_id: MessageField::some(project()),
                        team_id: MessageField::some(team()),
                        agent_id: MessageField::some(AgentId { value: agent.into() }),
                        expected_revision: Some(revision),
                    },
                )
                .await?;
        }

        let access = ManagedTeamAccess::open(js.clone(), tenant(), project(), registry.clone(), capacity()).await?;
        Ok(Self {
            _broker: broker,
            js,
            registry,
            hierarchy,
            sessions,
            access,
        })
    }

    async fn remove_sol(&self) -> TestResult {
        let service = membership(&self.js, &self.registry).await?;
        service
            .remove_member(
                &admin()?,
                RemoveMemberRequest {
                    project_id: MessageField::some(project()),
                    team_id: MessageField::some(team()),
                    agent_id: MessageField::some(AgentId { value: "sol".into() }),
                    expected_revision: Some(3),
                },
            )
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn resolve_returns_the_trusted_session_for_a_current_member() -> TestResult {
    let fixture = Fixture::open().await?;
    let session = fixture.access.resolve("sol").await?;
    assert_eq!(session.caller_id, "sol");
    assert_eq!(session.tenant_id, "demo");
    assert_eq!(session.project_id, "shop");
    assert_eq!(session.team_id, "checkout");
    assert_eq!(session.agent_id, "sol");
    assert_eq!(session.session_id, "managed-sol");
    assert_eq!(session.agent_revision, 1);
    assert_eq!(session.collaboration_ref, "checkout");
    assert_eq!(session.installation_id, "installation-sol");
    assert_eq!(session.native_session_id, "session-sol");
    Ok(())
}

#[tokio::test]
async fn resolve_denies_removed_moved_spoofed_cross_scope_and_invalid_records() -> TestResult {
    let fixture = Fixture::open().await?;
    let denied = Err(TeamServiceError::Denied);
    let invalid = Err(TeamServiceError::InvalidInput);

    assert_eq!(fixture.access.resolve("").await, invalid);
    assert_eq!(fixture.access.resolve("missing").await, denied);

    // Keyed for intruder, but the trusted owner still names sol as caller.
    fixture
        .sessions
        .put(
            session_key("intruder"),
            serde_json::to_vec(&session_record("sol"))?.into(),
        )
        .await?;
    assert_eq!(fixture.access.resolve("intruder").await, denied);

    let mut foreign = session_record("sol");
    foreign["tenant_id"] = json!("other");
    fixture
        .sessions
        .put(session_key("sol"), serde_json::to_vec(&foreign)?.into())
        .await?;
    assert_eq!(fixture.access.resolve("sol").await, denied);
    fixture
        .sessions
        .put(session_key("sol"), serde_json::to_vec(&session_record("sol"))?.into())
        .await?;

    fixture
        .hierarchy
        .put(
            format!("agents.{}.{}", hex::encode(tenant().value), hex::encode("sol")),
            "elsewhere".into(),
        )
        .await?;
    assert_eq!(fixture.access.resolve("sol").await, denied);
    fixture
        .hierarchy
        .put(
            format!("agents.{}.{}", hex::encode(tenant().value), hex::encode("sol")),
            project().value.clone().into(),
        )
        .await?;

    fixture.remove_sol().await?;
    assert_eq!(fixture.access.resolve("sol").await, denied);
    assert!(fixture.access.resolve("kit").await.is_ok());

    fixture
        .hierarchy
        .put(
            format!(
                "projects.{}.{}",
                hex::encode(tenant().value),
                hex::encode(project().value)
            ),
            "offline".into(),
        )
        .await?;
    assert_eq!(fixture.access.resolve("kit").await, denied);

    fixture
        .hierarchy
        .put(
            format!(
                "projects.{}.{}",
                hex::encode(tenant().value),
                hex::encode(project().value)
            ),
            "live".into(),
        )
        .await?;
    fixture
        .sessions
        .put(session_key("kit"), br#"{"version":2}"#.as_slice().into())
        .await?;
    assert_eq!(fixture.access.resolve("kit").await, invalid);
    Ok(())
}

#[tokio::test]
async fn strict_mode_denies_unpinned_v1_owners_even_without_an_assignment_bucket() -> TestResult {
    let fixture = Fixture::open().await?;
    // Default still admits legacy v1 owners when TEAM_SESSION_ASSIGNMENTS is absent.
    assert!(fixture.access.resolve("sol").await.is_ok());
    let access = fixture.access.with_required_session_assignments();
    assert_eq!(access.resolve("sol").await, Err(TeamServiceError::Denied));
    assert_eq!(access.resolve("kit").await, Err(TeamServiceError::Denied));
    Ok(())
}

#[tokio::test]
async fn assignment_bucket_replacement_cannot_restore_a_revoked_session() -> TestResult {
    let fixture = Fixture::open().await?;
    let access = fixture.access.with_required_session_assignments();
    let (assignments, key, value, revision) = pin_assignment(&fixture.js, &fixture.sessions).await?;
    assert_eq!(access.resolve("sol").await?.agent_id, "sol");
    assignments.delete(&key).await?;
    assert_eq!(access.resolve("sol").await, Err(TeamServiceError::Denied));

    fixture.js.delete_key_value(TEAM_SESSION_ASSIGNMENTS).await?;
    let replacement = bucket(&fixture.js, TEAM_SESSION_ASSIGNMENTS).await?;
    assert_eq!(replacement.create(&key, value.into()).await?, revision);
    assert_eq!(access.resolve("sol").await, Err(TeamServiceError::Unavailable));
    Ok(())
}

#[tokio::test]
async fn resolve_denies_a_stale_pinned_revision() -> TestResult {
    let fixture = Fixture::open().await?;
    let mut stale = session_record("sol");
    stale["agent_revision"] = json!(99);
    fixture
        .sessions
        .put(session_key("sol"), serde_json::to_vec(&stale)?.into())
        .await?;
    assert_eq!(
        fixture.access.resolve("sol").await,
        Err(TeamServiceError::AgentUnavailable)
    );
    Ok(())
}

#[tokio::test]
async fn archived_agent_loses_access_even_when_pinned_revision_still_exists() -> TestResult {
    let fixture = Fixture::open().await?;
    let subject = StreamSubject::new(fixture.registry.subject_for(&AgentRevisionStreamId::new("sol")?))?;
    let event = AgentRegistryEvent(agent::AgentEvent {
        event: Some(RegistryChange::AgentArchived(Box::new(agent::AgentArchived {
            agent_id: "sol".into(),
        }))),
    });
    append_stream(
        &fixture.js,
        subject,
        Some(1),
        &[Event {
            id: format!("{:032x}", 3).parse()?,
            r#type: event.event_type()?.to_owned(),
            content: event.encode()?,
            headers: Headers::empty(),
        }],
    )
    .await?;
    assert_eq!(
        fixture.access.resolve("sol").await,
        Err(TeamServiceError::AgentUnavailable)
    );
    assert!(fixture.access.resolve("kit").await.is_ok());
    Ok(())
}

mod placement_feed_tests;

async fn pin_assignment(
    js: &jetstream::Context,
    sessions: &kv::Store,
) -> TestResult<(kv::Store, String, Vec<u8>, u64)> {
    let assignments = bucket(js, TEAM_SESSION_ASSIGNMENTS).await?;
    let mut owner = session_record("sol");
    let mut pin = json!({
        "broker_account": "broker", "namespace": "acp", "attempt_id": "first",
        "start_digest": "33".repeat(32), "plan_digest": "11".repeat(32),
        "configuration_digest": "01".repeat(32), "expires_at_ms": 4_102_444_800_000_u64
    });
    let key = ["broker", "acp", "managed-sol", "first"].map(hex::encode).join(".");
    let mut record = owner.clone();
    record
        .as_object_mut()
        .ok_or("owner")?
        .extend(pin.as_object().ok_or("pin")?.clone());
    let value = serde_json::to_vec(&record)?;
    let revision = assignments.create(&key, value.clone().into()).await?;
    pin["revision"] = json!(revision);
    owner["version"] = json!(2);
    owner["assignment"] = pin;
    sessions
        .put(session_key("sol"), serde_json::to_vec(&owner)?.into())
        .await?;
    Ok((assignments, key, value, revision))
}

mod runtime_inventory_tests;
