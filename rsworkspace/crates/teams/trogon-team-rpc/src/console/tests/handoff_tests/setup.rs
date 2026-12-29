mod tool_runtime;
use crate::{Membership, handoff::Host};
use anyhow::Result;
use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageField};
use rand_core::{OsRng, RngCore};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{num::NonZeroU32, sync::Arc};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_peer_nats::{
    PeerTenant,
    peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig},
};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{
    AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter, AgentRegistryEvent,
    AgentRevisionHistoryConfig, AgentRevisionStreamId, provision_agent_configuration_artifact_stream,
    provision_agent_revision_history_stream, wire::agent,
    wire::agent::__buffa::oneof::agent_event::Event as RegistryChange,
};
use trogon_team::{
    AgentId as PolicyAgentId, Budget, CallerId, CapabilityId, ClaimWork, ClaimWorkParams, PolicyIssuerId,
    PublishRoleCeiling, PublishRoleCeilingParams, RoleId, RolePolicyEvent, RolePolicyScope, RolePolicyStreamId, TaskId,
    UnixMillis, WorkScope, WorkStreamId,
};
use trogon_team_nats::{
    RolePolicyApi, RolePolicyJetStreamStore, RolePolicyStoreConfig, WorkApi, WorkJetStreamStore, WorkStoreConfig,
};
use trogon_team_service::TeamCaller;
use trogonai_proto::teams::{
    AddMemberRequest, AgentId, CreateTeamRequest, GetActivityResponse, ProjectId, RemoveMemberRequest, TeamId,
    TeamScope, TenantId,
};

/// Capability keys trusted role grants use across handoff work fixtures.
const OFFERED_SKILL_KEYS: &[&str] = &["verify", "other", "author"];
pub(super) const ARTIFACT_STREAM: &str = "AGENT_CONFIGS";
const ARTIFACT_PREFIX: &str = "test.configurations";

pub(super) struct Setup {
    pub js: jetstream::Context,
    pub membership: Arc<Membership>,
    pub roles: kv::Store,
    key: [u8; 32],
    registry: AgentRevisionHistoryConfig,
    artifacts: AgentConfigurationArtifactStoreConfig,
    admin: TeamCaller,
    capacity: NonZeroU32,
}
pub(super) fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}
pub(super) fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}
pub(super) fn team() -> TeamId {
    TeamId {
        value: Some("checkout".into()),
    }
}

fn offered_skills() -> Vec<agent::OfferedSkill> {
    OFFERED_SKILL_KEYS
        .iter()
        .map(|skill_key| agent::OfferedSkill {
            skill_key: (*skill_key).into(),
            display_name: (*skill_key).into(),
            description: format!("Perform {skill_key}"),
            ..Default::default()
        })
        .collect()
}

fn stored_configuration(seed: u8) -> agent::StoredAgentConfiguration {
    let configuration_bytes = agent::AgentConfiguration {
        contract_version: 1,
        description: format!("handoff fixture configuration {seed}"),
        interface: agent::AgentInterface {
            offered_skills: offered_skills(),
            default_input_media_types: vec!["text/plain".into()],
            default_output_media_types: vec!["text/plain".into()],
            interaction: agent::InteractionCapabilities::default().into(),
        }
        .into(),
        ..Default::default()
    }
    .encode_to_vec();
    agent::StoredAgentConfiguration {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&configuration_bytes).to_vec(),
        }
        .into(),
        configuration_bytes,
    }
}

pub(super) fn configuration_ref(seed: u8) -> agent::AgentConfigurationRef {
    agent::AgentConfigurationRef {
        configuration_digest: stored_configuration(seed).configuration_digest,
    }
}

fn revision_ref(agent: &str, revision: u64, seed: u8) -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: agent.into(),
        revision_number: revision,
        configuration: configuration_ref(seed).into(),
    }
}

async fn record(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    agent: &str,
    change: RegistryChange,
) -> Result<()> {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new(agent)?))?;
    let previous = if matches!(change, RegistryChange::AgentProvisioned(_)) {
        0
    } else {
        js.get_stream(registry.stream_name())
            .await?
            .get_last_raw_message_by_subject(subject.as_str())
            .await?
            .sequence
    };
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(previous),
        &[Event {
            id: uuid::Uuid::new_v4().simple().to_string().parse()?,
            r#type: event.event_type()?.to_owned(),
            content: event.encode()?,
            headers: Headers::empty(),
        }],
    )
    .await?;
    Ok(())
}

async fn provision_configuration(
    js: &jetstream::Context,
    artifacts: &AgentConfigurationArtifactStoreConfig,
    seed: u8,
) -> Result<agent::AgentConfigurationRef> {
    let artifact = stored_configuration(seed);
    let reference = agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest.clone(),
    };
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone()).await?;
    writer.store_once(&artifact).await?;
    Ok(reference)
}

async fn provision(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    configuration: &agent::AgentConfigurationRef,
    agent: &str,
) -> Result<()> {
    record(
        js,
        registry,
        agent,
        RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: agent.into(),
            parent: "shop".into(),
            revision: 1,
            configuration_ref: configuration.clone().into(),
            public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
            ..Default::default()
        })),
    )
    .await
}

async fn bucket(js: &jetstream::Context, name: &str) -> Result<kv::Store> {
    Ok(js
        .create_key_value(kv::Config {
            bucket: name.into(),
            history: 5,
            ..Default::default()
        })
        .await?)
}

impl Setup {
    pub async fn new(js: jetstream::Context) -> Result<Self> {
        Self::with_callers(js, &[("quinn", "quinn"), ("remy", "remy")]).await
    }

    /// Opt-in three-agent fixture. Default [`Self::new`] stays two-agent.
    pub async fn with_sage(js: jetstream::Context) -> Result<Self> {
        Self::with_callers(js, &[("quinn", "quinn"), ("remy", "remy"), ("sage", "sage")]).await
    }

    /// Each pair maps a broker Session caller to a stable Agent ID.
    pub async fn with_callers(js: jetstream::Context, agents: &[(&str, &str)]) -> Result<Self> {
        let registry = AgentRevisionHistoryConfig::new("AGENTS", "test.registry", 1)?;
        provision_agent_revision_history_stream(&js, &registry).await?;
        let artifacts = AgentConfigurationArtifactStoreConfig::new(ARTIFACT_STREAM, ARTIFACT_PREFIX, 1)?;
        provision_agent_configuration_artifact_stream(&js, &artifacts).await?;
        let configuration = provision_configuration(&js, &artifacts, 1).await?;
        let roles = bucket(&js, PROJECT_MEMBERSHIP_BUCKET).await?;
        let hierarchy = bucket(&js, "RESOURCE_HIERARCHY").await?;
        let sessions = bucket(&js, "TEAM_SESSIONS").await?;
        hierarchy.put("projects.64656d6f.73686f70", "live".into()).await?;
        roles
            .put(
                membership_key_for("shop", "admin"),
                ProjectRole::Administrator.as_str().into(),
            )
            .await?;
        let admin = TeamCaller::new(
            tenant(),
            CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("admin")?),
        );
        let capacity = NonZeroU32::new(16_777_216).ok_or_else(|| anyhow::anyhow!("capacity"))?;
        let membership = crate::open(js.clone(), tenant(), project(), registry.clone(), capacity).await?;
        membership
            .create_team(
                &admin,
                CreateTeamRequest {
                    project_id: project().into(),
                    team_id: team().into(),
                },
            )
            .await?;
        let mut members = std::collections::BTreeSet::new();
        for (caller, name) in agents {
            let record = json!({
                "version":1, "tenant_id":"demo", "project_id":"shop","team_id":"checkout","agent_id":name,
                "session_id":format!("managed-{caller}"), "agent_revision":1,"collaboration_ref":"checkout",
                "installation_id":format!("installation-{caller}"),"native_session_id":format!("session-{caller}"),"caller_id":caller
            });
            sessions
                .put(
                    format!("64656d6f.{}", hex::encode(caller)),
                    serde_json::to_vec(&record)?.into(),
                )
                .await?;
            // Multiple Session callers can share one Agent revision.
            if !members.insert(*name) {
                continue;
            }
            let revision = u64::try_from(members.len())?;
            provision(&js, &registry, &configuration, name).await?;
            hierarchy
                .put(format!("agents.64656d6f.{}", hex::encode(name)), "shop".into())
                .await?;
            membership
                .add_member(
                    &admin,
                    AddMemberRequest {
                        project_id: project().into(),
                        team_id: team().into(),
                        expected_revision: Some(revision),
                        agent_id: MessageField::some(AgentId { value: (*name).into() }),
                    },
                )
                .await?;
        }
        let mut key = [0; 32];
        OsRng.fill_bytes(&mut key);
        Ok(Self {
            js,
            membership,
            roles,
            key,
            registry,
            artifacts,
            admin,
            capacity,
        })
    }

    pub async fn reopen(self, js: jetstream::Context) -> Result<Self> {
        let membership = crate::open(js.clone(), tenant(), project(), self.registry.clone(), self.capacity).await?;
        let roles = js.get_key_value(PROJECT_MEMBERSHIP_BUCKET).await?;
        Ok(Self {
            js,
            membership,
            roles,
            ..self
        })
    }

    pub async fn pending_roles(&self) -> Result<trogon_team_nats::PendingRoleRequests> {
        Ok(trogon_team_nats::PendingRoleRequests::open(self.js.clone(), &tenant().value, self.capacity).await?)
    }

    pub async fn peer_store(&self) -> Result<PeerJetStreamStore> {
        let config = PeerStoreConfig::new(
            PeerTenant::new(tenant().value)?,
            PeerStorageBudget::new(u64::from(self.capacity.get()))?,
        );
        Ok(PeerJetStreamStore::open(self.js.clone(), &config).await?)
    }

    pub fn configure_host(&self, command: &mut tokio::process::Command) {
        command
            .env("TROGONAI_PEER_VAULT_KEY_HEX", hex::encode(self.key))
            .args([
                "--tenant",
                "demo",
                "--project",
                "shop",
                "--managed-peers",
                "--agent-stream",
                "AGENTS",
                "--agent-prefix",
                "test.registry",
                "--agent-minimum-replicas",
                "1",
                "--max-bytes",
            ])
            .arg(self.capacity.to_string());
    }

    async fn open_host(&self) -> Result<Host> {
        Host::open(
            self.js.clone(),
            tenant(),
            project(),
            self.registry.clone(),
            self.capacity,
            self.key,
        )
        .await
    }

    pub async fn host(&self) -> Result<Arc<Host>> {
        Ok(Arc::new(self.open_host().await?))
    }

    pub async fn input_host(&self) -> Result<Arc<Host>> {
        Ok(Arc::new(
            self.open_host()
                .await?
                .with_session_input(self.js.clone(), self.capacity)
                .await?,
        ))
    }

    pub async fn tool_permission_host(&self) -> Result<Arc<Host>> {
        self.provision_tool_runtime().await?;
        Ok(Arc::new(
            self.open_host()
                .await?
                .with_required_runtime_inventory()
                .await?
                .with_tool_permissions(self.js.clone(), self.capacity)
                .await?,
        ))
    }

    pub async fn activity(&self, host: &Host) -> Result<GetActivityResponse> {
        Ok(host
            .activity(
                &self.admin,
                &TeamScope {
                    tenant_id: tenant().into(),
                    project_id: project().into(),
                    team_id: team().into(),
                },
                None,
            )
            .await?)
    }

    pub async fn remove_remy(&self) -> Result<()> {
        self.membership
            .remove_member(
                &self.admin,
                RemoveMemberRequest {
                    project_id: project().into(),
                    team_id: team().into(),
                    expected_revision: Some(3),
                    agent_id: MessageField::some(AgentId { value: "remy".into() }),
                },
            )
            .await?;
        Ok(())
    }

    /// Append a newer active registry revision. Existing TEAM_SESSIONS pins stay unchanged.
    pub async fn activate_revision(&self, agent: &str, revision: u64) -> Result<()> {
        let previous_revision = revision
            .checked_sub(1)
            .ok_or_else(|| anyhow::anyhow!("revision must follow a prior pin"))?;
        let seed = u8::try_from(revision)?;
        // Distinct digest per revision while keeping the same offered skill ceiling.
        provision_configuration(&self.js, &self.artifacts, seed).await?;
        let change = RegistryChange::AgentRevisionActivated(Box::new(agent::AgentRevisionActivated {
            previous_revision: revision_ref(agent, previous_revision, u8::try_from(previous_revision)?).into(),
            revision: agent::AgentRevision {
                reference: revision_ref(agent, revision, seed).into(),
                source: Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(format!(
                    "proposal-{agent}-{revision}"
                ))),
                fork_origin: None,
            }
            .into(),
        }));
        record(&self.js, &self.registry, agent, change).await
    }

    /// Archive an Agent in the live registry without rewriting Session ownership.
    pub async fn archive_agent(&self, agent: &str) -> Result<()> {
        record(
            &self.js,
            &self.registry,
            agent,
            RegistryChange::AgentArchived(Box::new(agent::AgentArchived { agent_id: agent.into() })),
        )
        .await
    }
}

impl Setup {
    pub async fn provision_work_limits(&self) -> Result<trogon_team_nats::WorkLimits> {
        bucket(&self.js, "TEAM_WORK_LIMITS").await?;
        Ok(trogon_team_nats::WorkLimits::open(&self.js, tenant(), project()).await?)
    }

    pub async fn direct_host(&self) -> Result<Arc<Host>> {
        let host = Arc::into_inner(self.configured_work_host(true).await?)
            .ok_or_else(|| anyhow::anyhow!("work host still shared"))?
            .with_work_limits(self.js.clone())
            .await?
            .with_direct_limits()?;
        Ok(Arc::new(host))
    }

    pub async fn handoff_host(&self) -> Result<Arc<Host>> {
        let host = Arc::into_inner(self.direct_host().await?)
            .ok_or_else(|| anyhow::anyhow!("direct host still shared"))?
            .with_handoff_limits()?;
        Ok(Arc::new(host))
    }

    pub async fn work_host(&self) -> Result<Arc<Host>> {
        self.configured_work_host(false).await
    }

    pub async fn configured_work_host(&self, manage_roles: bool) -> Result<Arc<Host>> {
        self.work_host_options(manage_roles, false).await
    }

    /// Role administration with an independent role-policy ceiling store.
    pub async fn role_policy_host(&self, manage_roles: bool) -> Result<Arc<Host>> {
        let host = Arc::into_inner(self.configured_work_host(manage_roles).await?)
            .ok_or_else(|| anyhow::anyhow!("work host still shared"))?
            .with_role_policy(self.js.clone(), self.capacity)
            .await?;
        Ok(Arc::new(host))
    }

    pub async fn work_host_options(&self, manage_roles: bool, automatic_offers: bool) -> Result<Arc<Host>> {
        bucket(&self.js, "TEAM_ROLE_ASSIGNMENTS").await?;
        let host = Host::open(
            self.js.clone(),
            tenant(),
            project(),
            self.registry.clone(),
            self.capacity,
            self.key,
        )
        .await?;
        let host = host
            .with_work(
                self.js.clone(),
                self.registry.clone(),
                self.artifacts.clone(),
                self.capacity,
                manage_roles,
            )
            .await?;
        Ok(Arc::new(if automatic_offers {
            bucket(&self.js, "TEAM_PRIVATE_OFFER_POLICIES").await?;
            host.with_private_offers(&self.js).await?
        } else {
            host
        }))
    }

    /// Publish an independent ceiling. Use the signed principal ID to test separation of duties.
    pub async fn publish_role_ceiling(
        &self,
        agent: &str,
        agent_revision: u64,
        roles: &[&str],
        capabilities: &[&str],
        claim_capacity: u64,
        issuer: &str,
    ) -> Result<u64> {
        let config = RolePolicyStoreConfig::new(tenant(), self.capacity)?;
        let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(self.js.clone(), &config).await?);
        let stream = RolePolicyStreamId::try_from(RolePolicyScope::new(
            tenant().value,
            project().value,
            "checkout",
            PolicyAgentId::new(agent)?,
            agent_revision,
        )?)?;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
        let expires_at = now + 300_000;
        let view = api
            .publish(PublishRoleCeiling::new(PublishRoleCeilingParams {
                stream,
                issuer: PolicyIssuerId::new(issuer)?,
                roles: roles
                    .iter()
                    .map(|role| Ok(RoleId::new(*role)?))
                    .collect::<Result<_>>()?,
                capabilities: capabilities
                    .iter()
                    .map(|capability| Ok(CapabilityId::new(*capability)?))
                    .collect::<Result<_>>()?,
                claim_capacity: Budget::new(claim_capacity),
                now: UnixMillis::new(now),
                expires_at: UnixMillis::new(expires_at),
            }))
            .await?;
        view.revision()
            .ok_or_else(|| anyhow::anyhow!("missing ceiling revision"))
    }

    /// Ordered audit facts for one Agent revision's independent role policy.
    pub async fn role_policy_history(&self, agent: &str, agent_revision: u64) -> Result<Vec<RolePolicyEvent>> {
        let config = RolePolicyStoreConfig::new(tenant(), self.capacity)?;
        let api = RolePolicyApi::new(RolePolicyJetStreamStore::open(self.js.clone(), &config).await?);
        let stream = RolePolicyStreamId::try_from(RolePolicyScope::new(
            tenant().value,
            project().value,
            "checkout",
            PolicyAgentId::new(agent)?,
            agent_revision,
        )?)?;
        Ok(api.history(&stream).await?)
    }

    pub async fn grant(&self, agent: &str) -> Result<()> {
        self.set_grant(agent, &["verify"], 3, 300_000).await
    }

    pub async fn set_grant(&self, agent: &str, capabilities: &[&str], capacity: u64, ttl_ms: i64) -> Result<()> {
        self.set_role_grant(agent, "reviewer", capabilities, capacity, ttl_ms)
            .await
    }

    pub async fn set_role_grant(
        &self,
        agent: &str,
        role: &str,
        capabilities: &[&str],
        capacity: u64,
        ttl_ms: i64,
    ) -> Result<()> {
        let key = ["demo", "shop", "checkout", agent].map(hex::encode).join(".");
        let record = json!({
          "version":1,"tenant_id":"demo","project_id":"shop","team_id":"checkout","agent_id":agent,
          "agent_revision":1,"roles":[role],"capabilities":capabilities,"claim_capacity":capacity,
          "expires_at":chrono::Utc::now().timestamp_millis()+ttl_ms
        });
        self.js
            .get_key_value("TEAM_ROLE_ASSIGNMENTS")
            .await?
            .put(key, serde_json::to_vec(&record)?.into())
            .await?;
        Ok(())
    }
}

impl Setup {
    pub async fn work_actors(&self) -> Result<Vec<(String, String)>> {
        self.task_actors("task-1").await
    }

    pub async fn task_policy_revision(&self, task: &str) -> Result<u64> {
        self.task_headers(task)
            .await?
            .first()
            .and_then(|headers| headers.get_str("policy-revision"))
            .ok_or_else(|| anyhow::anyhow!("missing policy revision"))?
            .parse()
            .map_err(Into::into)
    }

    async fn task_headers(&self, task: &str) -> Result<Vec<Headers>> {
        let config = WorkStoreConfig::new(tenant(), self.capacity)?;
        let history = WorkJetStreamStore::open(self.js.clone(), &config).await?;
        let scope = WorkScope::new("demo", "shop", "checkout", TaskId::new(task)?)?;
        let stream = WorkStreamId::try_from(scope)?;
        let events = history
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: &stream,
                    from: ReadFrom::Beginning,
                },
                trogon_team::WORK_HISTORY_LIMIT.get(),
            )
            .await?;
        Ok(events.events.into_iter().map(|row| row.event.headers).collect())
    }

    pub async fn task_actors(&self, task: &str) -> Result<Vec<(String, String)>> {
        self.task_headers(task)
            .await?
            .into_iter()
            .map(|headers| {
                let field = |key| {
                    headers
                        .get_str(key)
                        .map(str::to_owned)
                        .ok_or_else(|| anyhow::anyhow!("missing audit field {key}"))
                };
                Ok((field("actor-kind")?, field("actor-id")?))
            })
            .collect()
    }

    /// Restore a previously committed claim whose deadline has already passed.
    pub async fn expired_claim(&self) -> Result<()> {
        let config = WorkStoreConfig::new(tenant(), self.capacity)?;
        let history = WorkApi::new(WorkJetStreamStore::open(self.js.clone(), &config).await?);
        let scope = WorkScope::new("demo", "shop", "checkout", TaskId::new("task-1")?)?;
        history
            .claim(ClaimWork::new(ClaimWorkParams {
                stream: WorkStreamId::try_from(scope)?,
                expected_revision: std::num::NonZeroU64::MIN,
                caller: CallerId::new("remy")?,
                role: RoleId::new("reviewer")?,
                live_roles: [RoleId::new("reviewer")?].into(),
                capabilities: [CapabilityId::new("verify")?].into(),
                capacity: Budget::new(3),
                budget: Budget::new(3),
                now: UnixMillis::new(100),
                expires_at: UnixMillis::new(200),
            }))
            .await?;
        Ok(())
    }
}
