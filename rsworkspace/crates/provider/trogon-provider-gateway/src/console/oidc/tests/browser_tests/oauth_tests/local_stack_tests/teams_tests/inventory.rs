use async_nats::jetstream::{self, kv, stream};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::{StreamSubject, append_stream, require_protected_history};
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType, Headers};
use trogon_session_plan::wire::agent::__buffa::oneof::agent_event::Event as RegistryChange;
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionStreamId, provision_agent_revision_history_stream,
    wire::agent,
};
use trogon_team_nats::{
    AgentPlacementFeed, AgentPlacementOwner, PlacementHistoryConfig, ProjectHistoryConfig, ProjectLifecycleFeed,
};
use trogonai_proto::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectArchived, ProjectCreated, ProjectEvent, ProjectUnarchived,
    project_event::Event as ProjectChange,
};
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

const PROJECT_EVENTS: &str = "PROJECT_HISTORY";
const PROJECT_SNAPSHOTS: &str = "PROJECT_HISTORY_SNAPSHOTS";
const PROJECT_CHECKPOINTS: &str = "HIERARCHY_LIFECYCLE_CHECKPOINTS";
const PROJECT_PREFIX: &str = "project-history";

const PLACEMENT_EVENTS: &str = "AGENT_PLACEMENT_HISTORY";
const PLACEMENT_SNAPSHOTS: &str = "AGENT_PLACEMENT_SNAPSHOTS";
const PLACEMENT_CHECKPOINTS: &str = "HIERARCHY_PLACEMENT_CHECKPOINTS";
const PLACEMENT_PREFIX: &str = "agent-placement";

async fn record_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    previous: u64,
    change: RegistryChange,
) {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new("sol").unwrap())).unwrap();
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(previous),
        &[Event {
            id: EventId::new(uuid::Uuid::now_v7()),
            r#type: event.event_type().unwrap().to_owned(),
            content: event.encode().unwrap(),
            headers: Headers::empty(),
        }],
    )
    .await
    .unwrap();
}

async fn provision_sol(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig) {
    provision_agent_revision_history_stream(js, registry).await.unwrap();
    record_agent(
        js,
        registry,
        0,
        RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: "sol".into(),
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
        })),
    )
    .await;
}

async fn provision_protected_history(js: &jetstream::Context, events: &str, prefix: &str, snapshots: &str) {
    let config = stream::Config {
        name: events.into(),
        subjects: vec![format!("{prefix}.>")],
        storage: stream::StorageType::File,
        persist_mode: Some(stream::PersistenceMode::Default),
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::New,
        max_age: std::time::Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        ..Default::default()
    };
    require_protected_history(&config).unwrap();
    js.create_stream(config).await.unwrap();
    create_bucket(js, snapshots, 1).await;
}

async fn create_bucket(js: &jetstream::Context, bucket: &str, history: i64) {
    js.create_key_value(kv::Config {
        bucket: bucket.into(),
        history,
        ..Default::default()
    })
    .await
    .unwrap();
}

fn project_history() -> ProjectHistoryConfig {
    ProjectHistoryConfig {
        events_stream: PROJECT_EVENTS.into(),
        snapshots_bucket: PROJECT_SNAPSHOTS.into(),
        subject_prefix: PROJECT_PREFIX.into(),
    }
}

fn placement_history() -> PlacementHistoryConfig {
    PlacementHistoryConfig {
        events_stream: PLACEMENT_EVENTS.into(),
        snapshots_bucket: PLACEMENT_SNAPSHOTS.into(),
        subject_prefix: PLACEMENT_PREFIX.into(),
    }
}

pub(super) struct Shop {
    tenant: TenantId,
    project: ProjectId,
    head: u64,
}

impl Shop {
    async fn create(js: &jetstream::Context, tenant: TenantId, project: ProjectId) -> Self {
        let mut created = ProjectCreated {
            display_name: "Shop".into(),
            goal: String::new(),
            initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
            ..Default::default()
        };
        created.project_id.get_or_insert_default().value = project.value.clone();
        created.parent.get_or_insert_default().value = "workspace-node".into();
        let mut shop = Self {
            tenant,
            project,
            head: 0,
        };
        shop.publish(js, ProjectChange::ProjectCreated(Box::new(created))).await;
        shop
    }

    pub(super) async fn archive(&mut self, js: &jetstream::Context) {
        self.publish(
            js,
            ProjectChange::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(self.project.clone()).into(),
            })),
        )
        .await;
    }

    pub(super) async fn reopen(&mut self, js: &jetstream::Context) {
        self.publish(
            js,
            ProjectChange::ProjectUnarchived(Box::new(ProjectUnarchived {
                project_id: Some(self.project.clone()).into(),
            })),
        )
        .await;
    }

    async fn publish(&mut self, js: &jetstream::Context, change: ProjectChange) {
        let subject = StreamSubject::new(format!(
            "{PROJECT_PREFIX}.{}.{}",
            hex::encode(&self.tenant.value),
            hex::encode(&self.project.value),
        ))
        .unwrap();
        self.head = append_stream(
            js,
            subject,
            Some(self.head),
            &[Event {
                id: EventId::new(uuid::Uuid::now_v7()),
                r#type: ProjectEvent::FULL_NAME.to_owned(),
                content: ProjectEvent { event: Some(change) }.encode_to_vec(),
                headers: Headers::empty(),
            }],
        )
        .await
        .unwrap()
        .as_u64();
        // Reopen on each change to exercise the durable checkpoint.
        let mut lifecycle = ProjectLifecycleFeed::open(js, self.tenant.clone(), project_history(), PROJECT_CHECKPOINTS)
            .await
            .unwrap();
        let applied = lifecycle.catch_up().await.unwrap();
        assert_eq!(applied.events_applied, 1);
        assert!(applied.reached_target);
    }
}

pub(super) async fn provision(js: &jetstream::Context, tenant: &str) -> Shop {
    let registry = AgentRevisionHistoryConfig::new("REGISTRY", "fixture.registry", 1).unwrap();
    provision_sol(js, &registry).await;
    create_bucket(js, "TEAM_SESSIONS", 1).await;

    provision_protected_history(js, PROJECT_EVENTS, PROJECT_PREFIX, PROJECT_SNAPSHOTS).await;
    create_bucket(js, PROJECT_CHECKPOINTS, 1).await;
    create_bucket(js, "RESOURCE_HIERARCHY", 5).await;

    let tenant = TenantId { value: tenant.into() };
    let project = ProjectId { value: "shop".into() };
    let agent = AgentId { value: "sol".into() };

    let shop = Shop::create(js, tenant.clone(), project.clone()).await;

    provision_protected_history(js, PLACEMENT_EVENTS, PLACEMENT_PREFIX, PLACEMENT_SNAPSHOTS).await;
    create_bucket(js, PLACEMENT_CHECKPOINTS, 1).await;
    let owner = AgentPlacementOwner::open(js, tenant.clone(), placement_history())
        .await
        .unwrap();
    owner.place(&agent, &project, None).await.unwrap();
    let mut placement = AgentPlacementFeed::open(js, tenant, placement_history(), PLACEMENT_CHECKPOINTS)
        .await
        .unwrap();
    assert_eq!(placement.catch_up().await.unwrap().events_applied, 1);
    shop
}
