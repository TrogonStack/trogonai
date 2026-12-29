//! Team roster fixture for assignment checks against an existing JetStream.

use std::num::NonZeroU32;

use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{
    AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter, AgentRegistryEvent,
    AgentRevisionHistoryConfig, AgentRevisionReader, AgentRevisionStreamId, ManagedReadyPlanIdentity,
    provision_agent_configuration_artifact_stream, provision_agent_revision_history_stream, wire::agent,
    wire::agent::__buffa::oneof::agent_event::Event as RegistryChange,
};
use trogon_team_nats::{
    LiveTeamHierarchy, ManagedRoleAccess, ManagedTeamAccess, ProjectAgentDirectory, ProjectTeamPolicy,
    TeamJetStreamStore, TeamRolePublisher, TeamStoreConfig,
};
use trogon_team_service::{TeamCaller, TeamService};
use trogonai_proto::teams::{AddMemberRequest, AgentId, CreateTeamRequest, ProjectId, TeamId, TenantId};

type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

const RESOURCE_HIERARCHY: &str = "RESOURCE_HIERARCHY";
const TEAM_ROLE_ASSIGNMENTS: &str = "TEAM_ROLE_ASSIGNMENTS";
const TENANT: &str = "demo";
const TEAM: &str = "checkout";
const ADMIN: &str = "admin";

fn tenant() -> TenantId {
    TenantId { value: TENANT.into() }
}

fn team() -> TeamId {
    TeamId {
        value: Some(TEAM.into()),
    }
}

fn capacity() -> NonZeroU32 {
    NonZeroU32::new(16_777_216).unwrap_or(NonZeroU32::MIN)
}

fn project_from(plan: &ManagedReadyPlanIdentity) -> ProjectId {
    ProjectId {
        value: plan.project_id().value.clone(),
    }
}

fn agent_from(plan: &ManagedReadyPlanIdentity) -> AgentId {
    AgentId {
        value: plan.agent_revision().agent_id.clone(),
    }
}

fn admin() -> TeamCaller {
    TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new(ADMIN).unwrap()),
    )
}

async fn bucket(js: &jetstream::Context, name: &str) -> kv::Store {
    js.create_key_value(kv::Config {
        bucket: name.into(),
        history: 5,
        ..Default::default()
    })
    .await
    .unwrap()
}

async fn provision_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    plan: &ManagedReadyPlanIdentity,
    digest: &[u8; 32],
) {
    let agent = &plan.agent_revision().agent_id;
    let subject =
        StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new(agent.as_str()).unwrap())).unwrap();
    let change = RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
        agent_id: agent.clone(),
        parent: plan.project_id().value.clone(),
        revision: plan.agent_revision().revision_number,
        configuration_ref: agent::AgentConfigurationRef {
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: digest.to_vec(),
            }
            .into(),
        }
        .into(),
        public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
        ..Default::default()
    }));
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(0),
        &[Event {
            id: uuid::Uuid::new_v4().into(),
            r#type: event.event_type().unwrap().to_owned(),
            content: event.encode().unwrap(),
            headers: Headers::empty(),
        }],
    )
    .await
    .unwrap();
}

async fn membership(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig, project: ProjectId) -> Membership {
    let reader = AgentRevisionReader::open(js.clone(), registry.clone()).await.unwrap();
    let directory = ProjectAgentDirectory::new(tenant(), project.clone(), reader).unwrap();
    let hierarchy = LiveTeamHierarchy::open(js, tenant(), project).await.unwrap();
    let policy = ProjectTeamPolicy::open(tenant(), js, hierarchy).await.unwrap();
    let store = TeamJetStreamStore::open(js.clone(), &TeamStoreConfig::new(tenant(), capacity()).unwrap())
        .await
        .unwrap();
    TeamService::new(store, policy, directory)
}

/// Seeds live project placement, admin membership, registry pins and a checkout
/// Team for `plans`.
///
/// Caller must already create an empty `TEAM_SESSIONS` bucket. This helper never
/// writes session bindings or assignment inventory.
async fn seed_team_roster(
    js: &jetstream::Context,
    plans: &[&ManagedReadyPlanIdentity],
) -> (AgentRevisionHistoryConfig, ProjectId) {
    assert!(!plans.is_empty());
    let project = project_from(plans[0]);
    let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1).unwrap();
    provision_agent_revision_history_stream(js, &registry).await.unwrap();

    let hierarchy = bucket(js, RESOURCE_HIERARCHY).await;
    let roles = bucket(js, PROJECT_MEMBERSHIP_BUCKET).await;
    hierarchy
        .put(
            format!(
                "projects.{}.{}",
                hex::encode(tenant().value),
                hex::encode(&project.value)
            ),
            "live".into(),
        )
        .await
        .unwrap();
    roles
        .put(
            membership_key_for(&project.value, ADMIN),
            ProjectRole::Administrator.as_str().into(),
        )
        .await
        .unwrap();

    for plan in plans {
        assert_eq!(plan.project_id().value, project.value);
        let agent = agent_from(plan);
        hierarchy
            .put(
                format!("agents.{}.{}", hex::encode(tenant().value), hex::encode(&agent.value)),
                project.value.clone().into(),
            )
            .await
            .unwrap();
        provision_agent(js, &registry, plan, plan.configuration_digest()).await;
    }

    let service = membership(js, &registry, project.clone()).await;
    let admin = admin();
    service
        .create_team(
            &admin,
            CreateTeamRequest {
                project_id: MessageField::some(project.clone()),
                team_id: MessageField::some(team()),
            },
        )
        .await
        .unwrap();
    for (revision, plan) in (1_u64..).zip(plans) {
        service
            .add_member(
                &admin,
                AddMemberRequest {
                    project_id: MessageField::some(project.clone()),
                    team_id: MessageField::some(team()),
                    agent_id: MessageField::some(agent_from(plan)),
                    expected_revision: Some(revision),
                },
            )
            .await
            .unwrap();
    }

    (registry, project)
}

/// Seeds live project placement, admin membership and a checkout Team for `plan`.
///
/// Caller must already create an empty `TEAM_SESSIONS` bucket. This helper never
/// writes session bindings or assignment inventory.
pub(super) async fn team_access(js: &jetstream::Context, plan: &ManagedReadyPlanIdentity) -> ManagedTeamAccess {
    let (registry, project) = seed_team_roster(js, &[plan]).await;
    ManagedTeamAccess::open(js.clone(), tenant(), project, registry, capacity())
        .await
        .unwrap()
}

/// Seeds one checkout Team for two distinct Agents on the same Project.
///
/// Uses the same tenant (`demo`) and Team (`checkout`) as `fixture_runtime`.
/// Always enables strict Session assignment admission. Never writes session
/// bindings or assignment inventory.
pub(super) async fn paired_team_access(
    js: &jetstream::Context,
    first: &ManagedReadyPlanIdentity,
    second: &ManagedReadyPlanIdentity,
) -> (ManagedTeamAccess, AgentRevisionHistoryConfig) {
    assert_ne!(first.agent_revision().agent_id, second.agent_revision().agent_id);
    let (registry, project) = seed_team_roster(js, &[first, second]).await;
    let access = ManagedTeamAccess::open(js.clone(), tenant(), project, registry.clone(), capacity())
        .await
        .unwrap()
        .with_required_session_assignments();
    (access, registry)
}

/// Publish the exact configuration bytes used to attest each Ready Session.
pub(super) async fn paired_role_access(
    js: &jetstream::Context,
    registry: AgentRevisionHistoryConfig,
    plans: [(&ManagedReadyPlanIdentity, &[u8]); 2],
) -> (TeamRolePublisher, ManagedRoleAccess) {
    let project = project_from(plans[0].0);
    let artifacts =
        AgentConfigurationArtifactStoreConfig::new("TEAM_AGENT_CONFIG", "fixture.team.configurations", 1).unwrap();
    provision_agent_configuration_artifact_stream(js, &artifacts)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone())
        .await
        .unwrap();
    for (plan, bytes) in plans {
        assert_eq!(Sha256::digest(bytes).as_slice(), plan.configuration_digest().as_slice());
        let artifact = agent::StoredAgentConfiguration {
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: plan.configuration_digest().to_vec(),
            }
            .into(),
            configuration_bytes: bytes.to_vec(),
        };
        writer.store_once(&artifact).await.unwrap();
    }
    bucket(js, TEAM_ROLE_ASSIGNMENTS).await;
    let publisher = TeamRolePublisher::open(js, registry.clone(), artifacts.clone())
        .await
        .unwrap();
    let roles = ManagedRoleAccess::open(js.clone(), tenant(), project, registry, artifacts, capacity())
        .await
        .unwrap();
    (publisher, roles)
}

/// The same Agent and revision in a registry with different configuration.
pub(super) async fn mismatched_registry(js: &jetstream::Context, plan: &ManagedReadyPlanIdentity) -> ManagedTeamAccess {
    let registry = AgentRevisionHistoryConfig::new("OTHER_AGENT_REGISTRY", "fixture.other.registry", 1).unwrap();
    provision_agent_revision_history_stream(js, &registry).await.unwrap();
    let mut digest = *plan.configuration_digest();
    digest[0] ^= 1;
    provision_agent(js, &registry, plan, &digest).await;
    ManagedTeamAccess::open(js.clone(), tenant(), project_from(plan), registry, capacity())
        .await
        .unwrap()
}
