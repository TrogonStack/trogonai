mod management_tests;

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
    LiveTeamHierarchy, ManagedRoleAccess, ProjectAgentDirectory, ProjectTeamPolicy, ReduceRoleGrant, RevokeRoleGrant,
    RoleGrantView, TeamJetStreamStore, TeamRoleGrantApi, TeamRolePublisher, TeamStoreConfig, TrustedTeamRoleGrant,
    VerifiedTeamRolePlan,
    constants::{RESOURCE_HIERARCHY, TEAM_ROLE_ASSIGNMENTS, VALUE_LIMIT},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

#[derive(Clone)]
struct FixturePlan {
    project_id: &'static str,
    agent_id: &'static str,
    agent_revision: u64,
}

impl super::plan::sealed::Sealed for FixturePlan {}

impl VerifiedTeamRolePlan for FixturePlan {
    fn project_id(&self) -> &str {
        self.project_id
    }

    fn agent_id(&self) -> &str {
        self.agent_id
    }

    fn agent_revision(&self) -> u64 {
        self.agent_revision
    }
}

fn plan(agent: &'static str) -> FixturePlan {
    FixturePlan {
        project_id: "shop",
        agent_id: agent,
        agent_revision: 1,
    }
}

fn grant(roles: &[&str], capacity: u64, expires_at: u64) -> TrustedTeamRoleGrant {
    TrustedTeamRoleGrant {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        capabilities: vec!["verify-payment".into()],
        claim_capacity: capacity,
        expires_at,
    }
}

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

fn key(agent: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode("demo"),
        hex::encode("shop"),
        hex::encode("checkout"),
        hex::encode(agent)
    )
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

struct PublisherFixture {
    _broker: JetStreamTestServer,
    publisher: TeamRolePublisher,
    grants: kv::Store,
}

async fn open_publisher() -> TestResult<PublisherFixture> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let grants = bucket(&js, TEAM_ROLE_ASSIGNMENTS).await?;
    let publisher = TeamRolePublisher::open(&js).await?;
    Ok(PublisherFixture {
        _broker: broker,
        publisher,
        grants,
    })
}

struct AccessFixture {
    _broker: JetStreamTestServer,
    js: jetstream::Context,
    registry: AgentRevisionHistoryConfig,
    hierarchy: kv::Store,
    grants: kv::Store,
    publisher: TeamRolePublisher,
    access: ManagedRoleAccess,
    policy: ProjectTeamPolicy<LiveTeamHierarchy>,
}

impl AccessFixture {
    fn management(&self) -> TeamRoleGrantApi<'_, ProjectTeamPolicy<LiveTeamHierarchy>> {
        TeamRoleGrantApi::new(&self.access, &self.policy)
    }

    async fn open() -> TestResult<Self> {
        let broker = JetStreamTestServer::start_with_atomic_batches().await;
        let js = broker.jetstream().await;
        let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
        provision_agent_revision_history_stream(&js, &registry).await?;

        let hierarchy = bucket(&js, RESOURCE_HIERARCHY).await?;
        let grants = bucket(&js, TEAM_ROLE_ASSIGNMENTS).await?;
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

        let publisher = TeamRolePublisher::open(&js).await?;
        let access = ManagedRoleAccess::open(js.clone(), tenant(), project(), registry.clone(), capacity()).await?;
        let policy_hierarchy = LiveTeamHierarchy::open(&js, tenant(), project()).await?;
        let policy = ProjectTeamPolicy::open(tenant(), &js, policy_hierarchy).await?;
        Ok(Self {
            _broker: broker,
            js,
            registry,
            hierarchy,
            grants,
            publisher,
            access,
            policy,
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
async fn assign_writes_the_trusted_role_assignment_record() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(&["tester"], 10, 1_000);
    let revision = fixture.publisher.assign(&plan("sol"), &desired).await?;
    assert!(revision > 0);
    let entry = fixture.grants.entry(key("sol")).await?.ok_or("missing grant")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "agent_id": "sol",
            "agent_revision": 1,
            "roles": ["tester"],
            "capabilities": ["verify-payment"],
            "claim_capacity": 10,
            "expires_at": 1_000,
        })
    );
    assert_eq!(fixture.publisher.assign(&plan("sol"), &desired).await?, revision);
    Ok(())
}

#[tokio::test]
async fn assign_denies_rebinding_an_agent_to_different_roles() -> TestResult {
    let fixture = open_publisher().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester"], 10, 1_000))
        .await?;
    assert_eq!(
        fixture
            .publisher
            .assign(&plan("sol"), &grant(&["reviewer"], 10, 1_000))
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_publisher().await?;
    let desired = grant(&["tester"], 10, 1_000);
    let revision = fixture.publisher.assign(&plan("sol"), &desired).await?;
    assert_eq!(
        fixture.publisher.revoke(&plan("sol"), &desired, revision + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert!(fixture.grants.entry(key("sol")).await?.is_some());
    let mut stale = desired.clone();
    stale.claim_capacity = 1;
    assert_eq!(
        fixture.publisher.revoke(&plan("sol"), &stale, revision).await,
        Err(TeamServiceError::Conflict)
    );
    fixture.publisher.revoke(&plan("sol"), &desired, revision).await?;
    assert!(
        fixture
            .grants
            .entry(key("sol"))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture.publisher.revoke(&plan("sol"), &desired, revision).await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.publisher.assign(&plan("sol"), &desired).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn assign_refuses_an_altered_role_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let grants = bucket(&js, TEAM_ROLE_ASSIGNMENTS).await?;
    let publisher = TeamRolePublisher::open(&js).await?;
    let mut config = grants.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        publisher.assign(&plan("sol"), &grant(&["tester"], 10, 1_000)).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn oversized_grant_does_not_poison_the_authority_reader() -> TestResult {
    let fixture = open_publisher().await?;
    let mut invalid = grant(&["tester"], 10, 1_000);
    invalid.roles = vec!["x".repeat(VALUE_LIMIT)];
    assert_eq!(
        fixture.publisher.assign(&plan("sol"), &invalid).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn authorize_returns_the_live_grant_for_a_current_member() -> TestResult {
    let fixture = AccessFixture::open().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester", "reviewer"], 25, 5_000))
        .await?;
    let assignment = fixture.access.authorize("checkout", "sol", "tester", 20, 1_000).await?;
    assert_eq!(assignment.tenant_id, "demo");
    assert_eq!(assignment.project_id, "shop");
    assert_eq!(assignment.team_id, "checkout");
    assert_eq!(assignment.agent_id, "sol");
    assert_eq!(assignment.agent_revision, 1);
    assert_eq!(assignment.roles, vec!["reviewer", "tester"]);
    assert_eq!(assignment.capabilities, vec!["verify-payment"]);
    assert_eq!(assignment.claim_capacity, 25);
    assert_eq!(assignment.expires_at, 5_000);
    Ok(())
}

#[tokio::test]
async fn authorize_denies_missing_stale_wrong_scope_role_and_over_budget() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let denied = Err(TeamServiceError::Denied);
    let invalid = Err(TeamServiceError::InvalidInput);
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester"], 10, 5_000))
        .await?;

    assert_eq!(fixture.access.authorize("", "sol", "tester", 1, 1_000).await, invalid);
    assert_eq!(
        fixture.access.authorize("checkout", "", "tester", 1, 1_000).await,
        invalid
    );
    assert_eq!(fixture.access.authorize("checkout", "sol", "", 1, 1_000).await, invalid);
    assert_eq!(
        fixture
            .access
            .authorize("checkout", "missing", "tester", 1, 1_000)
            .await,
        denied
    );
    assert_eq!(
        fixture.access.authorize("other", "sol", "tester", 1, 1_000).await,
        denied
    );
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "reviewer", 1, 1_000).await,
        denied
    );
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 11, 1_000).await,
        denied
    );
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 1, 5_000).await,
        denied
    );

    fixture
        .hierarchy
        .put(
            format!("agents.{}.{}", hex::encode(tenant().value), hex::encode("sol")),
            "elsewhere".into(),
        )
        .await?;
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 1, 1_000).await,
        denied
    );
    fixture
        .hierarchy
        .put(
            format!("agents.{}.{}", hex::encode(tenant().value), hex::encode("sol")),
            project().value.clone().into(),
        )
        .await?;

    fixture.remove_sol().await?;
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 1, 1_000).await,
        denied
    );

    fixture
        .publisher
        .assign(&plan("kit"), &grant(&["tester"], 10, 5_000))
        .await?;
    assert!(
        fixture
            .access
            .authorize("checkout", "kit", "tester", 1, 1_000)
            .await
            .is_ok()
    );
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
    assert_eq!(
        fixture.access.authorize("checkout", "kit", "tester", 1, 1_000).await,
        denied
    );
    Ok(())
}

#[tokio::test]
async fn resolve_denies_a_stale_pinned_revision() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let mut stale = plan("sol");
    stale.agent_revision = 99;
    fixture.publisher.assign(&stale, &grant(&["tester"], 10, 5_000)).await?;
    assert_eq!(
        fixture.access.resolve("checkout", "sol", 1_000).await,
        Err(TeamServiceError::AgentUnavailable)
    );
    Ok(())
}

#[tokio::test]
async fn policy_rotation_requires_the_last_grant_and_cannot_revive_revocation() -> TestResult {
    let fixture = open_publisher().await?;
    let publisher = &fixture.publisher;
    let original = grant(&["tester"], 10, 1_000);
    let rotated = grant(&["reviewer"], 4, 2_000);
    let agent = plan("sol");
    let initial = publisher.assign(&agent, &original).await?;
    let later = publisher.replace(&agent, &original, &rotated, initial).await?;
    assert!(later > initial);
    assert_eq!(publisher.assign(&agent, &rotated).await?, later);
    for stale in [initial, later] {
        assert_eq!(
            publisher.replace(&agent, &original, &rotated, stale).await,
            Err(TeamServiceError::Conflict)
        );
    }
    publisher.revoke(&agent, &rotated, later).await?;
    assert_eq!(
        publisher.replace(&agent, &rotated, &original, later).await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}
