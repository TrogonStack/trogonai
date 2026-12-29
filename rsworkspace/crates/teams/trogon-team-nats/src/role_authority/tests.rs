mod management_tests;

use std::collections::BTreeSet;
use std::num::{NonZeroU32, NonZeroU64};

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageField};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_nats::{
    NatsAuth,
    test_support::{JetStreamTestServer, TlsTestServer},
};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{
    AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter, AgentRegistryEvent,
    AgentRevisionHistoryConfig, AgentRevisionReader, AgentRevisionStreamId,
    provision_agent_configuration_artifact_stream, provision_agent_revision_history_stream, wire::agent,
    wire::agent::__buffa::oneof::agent_event::Event as RegistryChange,
};
use trogon_team::{
    AgentId as PolicyAgentId, Budget, CapabilityId, GrantOperatorRole, GrantOperatorRoleParams, OperatorId,
    PolicyIssuerId, PublishRoleCeiling, PublishRoleCeilingParams, RevokeOperatorRole, RevokeOperatorRoleParams, RoleId,
    RolePolicyActor, RolePolicyScope, RolePolicyStreamId, UnixMillis,
};
use trogon_team_service::{TeamCaller, TeamService, TeamServiceError};
use trogonai_proto::teams::{
    AddMemberRequest, AgentId, CreateTeamRequest, ProjectId, RemoveMemberRequest, TeamId, TenantId,
};

use crate::{
    LiveTeamHierarchy, ManagedRoleAccess, ProjectAgentDirectory, ProjectTeamPolicy, ReduceRoleGrant, RevokeRoleGrant,
    RoleGrantView, RolePolicyApi, RolePolicyJetStreamStore, RolePolicyStoreConfig, TeamJetStreamStore,
    TeamRoleGrantApi, TeamRolePublisher, TeamStoreConfig, TrustedTeamRoleGrant, VerifiedTeamRolePlan,
    constants::{RESOURCE_HIERARCHY, TEAM_ROLE_ASSIGNMENTS, VALUE_LIMIT},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

#[derive(Clone)]
struct FixturePlan {
    project_id: &'static str,
    agent_id: &'static str,
    agent_revision: u64,
    digest: [u8; 32],
}

impl super::plan::sealed::Sealed for FixturePlan {
    fn ready_configuration_digest(&self) -> Option<[u8; 32]> {
        Some(self.digest)
    }
}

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
        digest: Sha256::digest(configuration_bytes(agent)).into(),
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

fn configuration_bytes(agent: &str) -> Vec<u8> {
    agent::AgentConfiguration {
        contract_version: 1,
        description: format!("Configuration for {agent}"),
        interface: agent::AgentInterface {
            offered_skills: vec![agent::OfferedSkill {
                skill_key: "verify-payment".into(),
                display_name: "Verify".into(),
                description: "Verify a payment".into(),
                ..Default::default()
            }],
            default_input_media_types: vec!["text/plain".into()],
            default_output_media_types: vec!["text/plain".into()],
            interaction: agent::InteractionCapabilities::default().into(),
        }
        .into(),
        ..Default::default()
    }
    .encode_to_vec()
}

async fn store_configuration(
    js: &jetstream::Context,
    artifacts: &AgentConfigurationArtifactStoreConfig,
    agent: &str,
) -> TestResult<agent::AgentConfigurationRef> {
    let configuration_bytes = configuration_bytes(agent);
    let artifact = agent::StoredAgentConfiguration {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&configuration_bytes).to_vec(),
        }
        .into(),
        configuration_bytes,
    };
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone()).await?;
    writer.store_once(&artifact).await?;
    Ok(agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest,
    })
}

async fn provision_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    artifacts: &AgentConfigurationArtifactStoreConfig,
    agent: &str,
) -> TestResult {
    let configuration_ref = store_configuration(js, artifacts, agent).await?;
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new(agent)?))?;
    let change = RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
        agent_id: agent.into(),
        parent: "shop".into(),
        revision: 1,
        configuration_ref: configuration_ref.into(),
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

async fn open_streams(
    js: &jetstream::Context,
) -> TestResult<(AgentRevisionHistoryConfig, AgentConfigurationArtifactStoreConfig)> {
    let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
    let artifacts = AgentConfigurationArtifactStoreConfig::new("TEAM_AGENT_CONFIG", "fixture.team.configurations", 1)?;
    provision_agent_revision_history_stream(js, &registry).await?;
    provision_agent_configuration_artifact_stream(js, &artifacts).await?;
    Ok((registry, artifacts))
}

struct PublisherFixture {
    _broker: JetStreamTestServer,
    js: jetstream::Context,
    publisher: TeamRolePublisher,
    grants: kv::Store,
}

async fn open_publisher() -> TestResult<PublisherFixture> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let (registry, artifacts) = open_streams(&js).await?;
    let grants = bucket(&js, TEAM_ROLE_ASSIGNMENTS).await?;
    provision_agent(&js, &registry, &artifacts, "sol").await?;
    let publisher = TeamRolePublisher::open(&js, registry, artifacts).await?;
    Ok(PublisherFixture {
        _broker: broker,
        js,
        publisher,
        grants,
    })
}

#[allow(dead_code)] // retains the broker for the fixture lifetime
enum BrokerHold {
    Plain(JetStreamTestServer),
    Tls(TlsTestServer),
}

struct AccessFixture {
    _broker: BrokerHold,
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
        Self::build(BrokerHold::Plain(broker), js).await
    }

    async fn open_over_tls() -> TestResult<Self> {
        let server = TlsTestServer::start_with_configuration("jetstream {store_dir: \"/data\"}").await;
        let client = server
            .connect_options(NatsAuth::None)
            .await?
            .connect(server.address())
            .await?;
        assert!(client.server_info().tls_required);
        let js = jetstream::new(client);
        Self::build(BrokerHold::Tls(server), js).await
    }

    async fn build(_broker: BrokerHold, js: jetstream::Context) -> TestResult<Self> {
        let (registry, artifacts) = open_streams(&js).await?;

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
            provision_agent(&js, &registry, &artifacts, agent).await?;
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

        let publisher = TeamRolePublisher::open(&js, registry.clone(), artifacts.clone()).await?;
        let access =
            ManagedRoleAccess::open(js.clone(), tenant(), project(), registry.clone(), artifacts, capacity()).await?;
        let policy_hierarchy = LiveTeamHierarchy::open(&js, tenant(), project()).await?;
        let policy = ProjectTeamPolicy::open(tenant(), &js, policy_hierarchy).await?;
        Ok(Self {
            _broker,
            js,
            registry,
            hierarchy,
            grants,
            publisher,
            access,
            policy,
        })
    }

    async fn require_role_policy(&mut self) -> TestResult {
        self.access.require_role_policy(&self.js, capacity()).await?;
        Ok(())
    }

    async fn role_policy(&self) -> TestResult<RolePolicyApi<RolePolicyJetStreamStore>> {
        let config = RolePolicyStoreConfig::new(tenant(), capacity())?;
        Ok(RolePolicyApi::new(
            RolePolicyJetStreamStore::open(self.js.clone(), &config).await?,
        ))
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

fn policy_stream(agent: &str, revision: u64) -> TestResult<RolePolicyStreamId> {
    Ok(RolePolicyStreamId::try_from(RolePolicyScope::new(
        tenant().value,
        project().value,
        "checkout",
        PolicyAgentId::new(agent)?,
        revision,
    )?)?)
}

fn policy_roles(values: &[&str]) -> TestResult<BTreeSet<RoleId>> {
    values.iter().map(|value| Ok(RoleId::new(*value)?)).collect()
}

fn policy_caps(values: &[&str]) -> TestResult<BTreeSet<CapabilityId>> {
    values.iter().map(|value| Ok(CapabilityId::new(*value)?)).collect()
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
    let fixture = open_publisher().await?;
    let mut config = fixture.grants.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    fixture.js.update_stream(config).await?;
    assert_eq!(
        fixture
            .publisher
            .assign(&plan("sol"), &grant(&["tester"], 10, 1_000))
            .await,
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
async fn missing_pinned_artifact_denies_only_the_candidate_while_store_loss_stops_selection() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let grant = grant(&["tester"], 10, 5_000);
    fixture.publisher.assign(&plan("sol"), &grant).await?;
    fixture.publisher.assign(&plan("kit"), &grant).await?;
    let config = fixture.publisher.artifacts.config();
    fixture.js.delete_stream(config.stream_name()).await?;
    let resolve = || fixture.access.resolve("checkout", "sol", 1_000);
    assert_eq!(resolve().await, Err(TeamServiceError::Unavailable));

    provision_agent_configuration_artifact_stream(&fixture.js, config).await?;
    store_configuration(&fixture.js, config, "kit").await?;
    assert_eq!(resolve().await, Err(TeamServiceError::Unavailable));
    assert_eq!(
        fixture.access.resolve("checkout", "kit", 1_000).await,
        Err(TeamServiceError::Unavailable)
    );

    let reopened = ManagedRoleAccess::open(
        fixture.js.clone(),
        tenant(),
        project(),
        fixture.registry.clone(),
        config.clone(),
        capacity(),
    )
    .await?;
    let resolve = || reopened.resolve("checkout", "sol", 1_000);
    assert_eq!(resolve().await, Err(TeamServiceError::Denied));
    assert_eq!(
        reopened.resolve("checkout", "kit", 1_000).await?.capabilities,
        grant.capabilities
    );
    store_configuration(&fixture.js, config, "sol").await?;
    assert_eq!(resolve().await?.capabilities, grant.capabilities);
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
    assert_eq!(
        fixture.publisher.assign(&stale, &grant(&["tester"], 10, 5_000)).await,
        Err(TeamServiceError::AgentUnavailable)
    );
    fixture
        .grants
        .put(
            key("sol"),
            super::RoleAssignmentRecord::from_verified(&stale, &grant(&["tester"], 10, 5_000))?
                .encode()?
                .into(),
        )
        .await?;
    assert_eq!(
        fixture.access.resolve("checkout", "sol", 1_000).await,
        Err(TeamServiceError::AgentUnavailable)
    );
    Ok(())
}

#[tokio::test]
async fn assign_and_replace_deny_unoffered_capabilities_without_writing() -> TestResult {
    let fixture = open_publisher().await?;
    let agent = plan("sol");
    let mut other_plan = agent.clone();
    other_plan.digest[0] ^= 1;
    let offered = grant(&["tester"], 10, 1_000);
    assert_eq!(
        fixture.publisher.assign(&other_plan, &offered).await,
        Err(TeamServiceError::Denied)
    );
    let mut unoffered = grant(&["tester"], 10, 1_000);
    unoffered.capabilities = vec!["forged-skill".into()];
    assert_eq!(
        fixture.publisher.assign(&agent, &unoffered).await,
        Err(TeamServiceError::Denied)
    );
    assert!(fixture.grants.entry(key("sol")).await?.is_none());

    let revision = fixture.publisher.assign(&agent, &offered).await?;
    assert_eq!(
        fixture
            .publisher
            .replace(&other_plan, &offered, &offered, revision)
            .await,
        Err(TeamServiceError::Denied)
    );
    let mut next = offered.clone();
    next.capabilities = vec!["forged-skill".into()];
    assert_eq!(
        fixture.publisher.replace(&agent, &offered, &next, revision).await,
        Err(TeamServiceError::Denied)
    );
    let entry = fixture.grants.entry(key("sol")).await?.ok_or("missing grant")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(record["capabilities"], json!(["verify-payment"]));
    Ok(())
}

#[tokio::test]
async fn authorize_denies_injected_unoffered_capabilities_while_revoke_still_works() -> TestResult {
    let fixture = AccessFixture::open().await?;
    let mut mismatched = grant(&["tester"], 10, 5_000);
    mismatched.capabilities = vec!["forged-skill".into()];
    let revision = fixture
        .grants
        .put(
            key("sol"),
            super::RoleAssignmentRecord::from_verified(&plan("sol"), &mismatched)?
                .encode()?
                .into(),
        )
        .await?;
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 1, 1_000).await,
        Err(TeamServiceError::Denied)
    );
    fixture.publisher.revoke(&plan("sol"), &mismatched, revision).await?;
    assert!(
        fixture
            .grants
            .entry(key("sol"))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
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

#[tokio::test]
async fn default_resolve_ignores_independent_role_policy() -> TestResult {
    let fixture = AccessFixture::open().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester", "reviewer"], 25, 5_000))
        .await?;
    let assignment = fixture.access.resolve("checkout", "sol", 1_000).await?;
    assert_eq!(assignment.roles, vec!["reviewer", "tester"]);
    assert_eq!(assignment.claim_capacity, 25);
    assert_eq!(assignment.expires_at, 5_000);
    Ok(())
}

async fn delegate_tester(fixture: &AccessFixture, capabilities: &[&str]) -> TestResult {
    let api = fixture.role_policy().await?;
    let stream = policy_stream("sol", 1)?;
    api.publish(PublishRoleCeiling::new(PublishRoleCeilingParams {
        stream: stream.clone(),
        issuer: PolicyIssuerId::new("policy-owner")?,
        roles: policy_roles(&["tester", "reviewer"])?,
        capabilities: policy_caps(&["verify-payment", "other"])?,
        claim_capacity: Budget::new(10),
        now: UnixMillis::new(100),
        expires_at: UnixMillis::new(4_000),
    }))
    .await?;
    api.grant(GrantOperatorRole::new(GrantOperatorRoleParams {
        stream: stream.clone(),
        expected_revision: NonZeroU64::new(1).ok_or("zero revision")?,
        operator: OperatorId::new("project-admin")?,
        roles: policy_roles(&["tester"])?,
        capabilities: policy_caps(capabilities)?,
        claim_capacity: Budget::new(5),
        now: UnixMillis::new(200),
        expires_at: UnixMillis::new(3_000),
    }))
    .await?;

    Ok(())
}

#[tokio::test]
async fn required_role_policy_denies_disjoint_roles() -> TestResult {
    let mut fixture = AccessFixture::open().await?;
    fixture.require_role_policy().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["reviewer"], 25, 5_000))
        .await?;
    delegate_tester(&fixture, &["verify-payment"]).await?;
    assert_eq!(
        fixture.access.resolve("checkout", "sol", 1_000).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn a_broader_delegation_cannot_extend_the_underlying_assignment() -> TestResult {
    let mut fixture = AccessFixture::open().await?;
    fixture.require_role_policy().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester"], 2, 2_000))
        .await?;
    delegate_tester(&fixture, &["other"]).await?;
    let assignment = fixture.access.resolve("checkout", "sol", 1_000).await?;
    assert!(assignment.capabilities.is_empty());
    assert_eq!(assignment.claim_capacity, 2);
    assert_eq!(assignment.expires_at, 2_000);
    Ok(())
}

#[tokio::test]
async fn required_role_policy_withholds_activates_and_revokes_over_tls() -> TestResult {
    let mut fixture = AccessFixture::open_over_tls().await?;
    fixture.require_role_policy().await?;
    fixture
        .publisher
        .assign(&plan("sol"), &grant(&["tester", "reviewer"], 25, 5_000))
        .await?;

    assert_eq!(
        fixture.access.resolve("checkout", "sol", 1_000).await,
        Err(TeamServiceError::Denied)
    );
    let withheld = fixture.management().get(&admin()?, "checkout", "sol", 1).await?;
    assert_eq!(withheld.roles, vec!["reviewer", "tester"]);

    delegate_tester(&fixture, &["verify-payment"]).await?;
    let active = fixture.access.authorize("checkout", "sol", "tester", 3, 1_000).await?;
    assert_eq!(active.roles, vec!["tester"]);
    assert_eq!(active.capabilities, vec!["verify-payment"]);
    assert_eq!(active.claim_capacity, 5);
    assert_eq!(active.expires_at, 3_000);
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "tester", 6, 1_000).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.access.resolve("checkout", "sol", 3_000).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.access.authorize("checkout", "sol", "reviewer", 1, 1_000).await,
        Err(TeamServiceError::Denied)
    );

    let api = fixture.role_policy().await?;
    let stream = policy_stream("sol", 1)?;
    api.revoke_grant(RevokeOperatorRole::new(RevokeOperatorRoleParams {
        stream,
        expected_revision: NonZeroU64::new(2).ok_or("zero revision")?,
        actor: RolePolicyActor::Operator(OperatorId::new("project-admin")?),
        now: UnixMillis::new(1_100),
    }))
    .await?;
    assert_eq!(
        fixture.access.resolve("checkout", "sol", 1_200).await,
        Err(TeamServiceError::Denied)
    );
    let after = fixture.management().get(&admin()?, "checkout", "sol", 1).await?;
    assert_eq!(after.revision, withheld.revision);
    assert_eq!(after.roles, withheld.roles);
    fixture
        .management()
        .revoke(
            &admin()?,
            &RevokeRoleGrant {
                team_id: "checkout".into(),
                agent_id: "sol".into(),
                agent_revision: 1,
                expected_revision: after.revision,
            },
        )
        .await?;
    assert_eq!(
        fixture.management().get(&admin()?, "checkout", "sol", 1).await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}
