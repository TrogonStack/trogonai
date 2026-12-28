use crate::{Membership, handoff::Host};
use anyhow::Result;
use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use rand_core::{OsRng, RngCore};
use serde_json::json;
use std::{num::NonZeroU32, sync::Arc};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionStreamId, provision_agent_revision_history_stream,
    wire::agent, wire::agent::__buffa::oneof::agent_event::Event as RegistryChange,
};
use trogon_team::{
    Budget, CallerId, CapabilityId, ClaimWork, ClaimWorkParams, RoleId, TaskId, UnixMillis, WorkScope, WorkStreamId,
};
use trogon_team_nats::{WorkApi, WorkJetStreamStore, WorkStoreConfig};
use trogon_team_service::TeamCaller;
use trogonai_proto::teams::{
    AddMemberRequest, AgentId, CreateTeamRequest, GetActivityResponse, ProjectId, RemoveMemberRequest, TeamId,
    TeamScope, TenantId,
};

pub(super) struct Setup {
    pub js: jetstream::Context,
    pub membership: Arc<Membership>,
    pub roles: kv::Store,
    key: [u8; 32],
    registry: AgentRevisionHistoryConfig,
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

async fn provision(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig, agent: &str) -> Result<()> {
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
    append_stream(
        js,
        subject,
        Some(0),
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
        Self::with_agents(js, &["quinn", "remy"]).await
    }

    /// Opt-in three-agent fixture. Default [`Self::new`] stays two-agent.
    pub async fn with_sage(js: jetstream::Context) -> Result<Self> {
        Self::with_agents(js, &["quinn", "remy", "sage"]).await
    }

    async fn with_agents(js: jetstream::Context, agents: &[&str]) -> Result<Self> {
        let registry = AgentRevisionHistoryConfig::new("AGENTS", "test.registry", 1)?;
        provision_agent_revision_history_stream(&js, &registry).await?;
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
        for (index, name) in agents.iter().enumerate() {
            let revision = u64::try_from(index + 1)?;
            provision(&js, &registry, name).await?;
            hierarchy
                .put(format!("agents.64656d6f.{}", hex::encode(name)), "shop".into())
                .await?;
            let record = json!({
                "version":1, "tenant_id":"demo", "project_id":"shop","team_id":"checkout","agent_id":name,
                "session_id":format!("managed-{name}"), "agent_revision":1,"collaboration_ref":"checkout",
                "installation_id":format!("installation-{name}"),"native_session_id":format!("session-{name}"),"caller_id":name
            });
            sessions
                .put(
                    format!("64656d6f.{}", hex::encode(name)),
                    serde_json::to_vec(&record)?.into(),
                )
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

    pub async fn peer_store(&self) -> Result<trogon_peer_nats::peer::PeerJetStreamStore> {
        use trogon_peer_nats::{
            PeerTenant,
            peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig},
        };
        let config = PeerStoreConfig::new(
            PeerTenant::new(tenant().value)?,
            PeerStorageBudget::new(u64::from(self.capacity.get()))?,
        );
        Ok(PeerJetStreamStore::open(self.js.clone(), &config).await?)
    }

    pub async fn host(&self) -> Result<Arc<Host>> {
        Ok(Arc::new(
            Host::open(
                self.js.clone(),
                tenant(),
                project(),
                self.registry.clone(),
                self.capacity,
                self.key,
            )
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
}

impl Setup {
    pub async fn work_host(&self) -> Result<Arc<Host>> {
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
        Ok(Arc::new(
            host.with_work(self.js.clone(), self.registry.clone(), self.capacity)
                .await?,
        ))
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
        let config = WorkStoreConfig::new(tenant(), self.capacity)?;
        let history = WorkJetStreamStore::open(self.js.clone(), &config).await?;
        let scope = WorkScope::new("demo", "shop", "checkout", TaskId::new("task-1")?)?;
        let stream = WorkStreamId::try_from(scope)?;
        let events = history
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: &stream,
                    from: ReadFrom::Beginning,
                },
                4,
            )
            .await?;
        events
            .events
            .into_iter()
            .map(|row| {
                let field = |key| {
                    row.event
                        .headers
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
