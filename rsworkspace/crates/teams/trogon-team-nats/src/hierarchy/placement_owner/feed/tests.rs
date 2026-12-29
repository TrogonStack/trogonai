use async_nats::{HeaderMap, jetstream};
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_agent_placement_domain::{AgentId as PlacementAgentId, PlacementStreamId, TenantId as PlacementTenantId};
use trogon_decider_nats::{TROGON_EVENT_TYPE, require_protected_history};
use trogon_decider_runtime::{
    AppendStreamRequest, Event as StreamEvent, EventId, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;
use trogonai_proto::hierarchy_agent_placements::{
    agents_v1alpha1, hierarchy_v1alpha1, projects_v1alpha1,
    v1alpha1::{AgentMoved, AgentPlaced, AgentPlacementEvent, AgentRemoved},
};
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};
use uuid::Uuid;

use trogon_decider_nats::projector::CheckpointSequence;

use super::super::super::{LiveTeamHierarchy, ResourceHierarchyProjection, agent_key, exact_id};
use super::super::{AgentPlacementOwner, PlacementHistoryConfig, subjects::PlacementSubjects};
use super::{AgentPlacementFeed, ApplyError, CheckpointError, PAGE_SIZE};
use crate::{TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const EVENTS: &str = "AGENT_PLACEMENT_HISTORY";
const SNAPSHOTS: &str = "AGENT_PLACEMENT_SNAPSHOTS";
const CHECKPOINTS: &str = "HIERARCHY_PLACEMENT_CHECKPOINTS";
const PREFIX: &str = "agent-placement";

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}

fn other_project() -> ProjectId {
    ProjectId { value: "labs".into() }
}

fn agent() -> AgentId {
    AgentId { value: "sol".into() }
}

fn history_config() -> PlacementHistoryConfig {
    PlacementHistoryConfig {
        events_stream: EVENTS.into(),
        snapshots_bucket: SNAPSHOTS.into(),
        subject_prefix: PREFIX.into(),
    }
}

struct Fixture {
    _broker: JetStreamTestServer,
    js: jetstream::Context,
    feed: AgentPlacementFeed,
    owner: AgentPlacementOwner,
    projection: ResourceHierarchyProjection,
    history: trogon_decider_nats::JetStreamStore<PlacementSubjects>,
}

async fn open_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    provision(&js).await?;
    let feed = AgentPlacementFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await?;
    let owner = AgentPlacementOwner::open(&js, tenant(), history_config()).await?;
    let projection = ResourceHierarchyProjection::open(&js, tenant()).await?;
    let events = js.get_stream(EVENTS).await?;
    let snapshots = js.get_key_value(SNAPSHOTS).await?;
    let scope = trogon_decider_nats::SubjectScope::new(PREFIX)?;
    let history = trogon_decider_nats::JetStreamStore::builder(js.clone(), events, snapshots).with_subject_resolver(
        PlacementSubjects {
            tenant: tenant().value,
            scope,
        },
    );
    Ok(Fixture {
        _broker: broker,
        js,
        feed,
        owner,
        projection,
        history,
    })
}

async fn provision(js: &jetstream::Context) -> TestResult {
    let config = jetstream::stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        storage: jetstream::stream::StorageType::File,
        persist_mode: Some(jetstream::stream::PersistenceMode::Default),
        retention: jetstream::stream::RetentionPolicy::Limits,
        discard: jetstream::stream::DiscardPolicy::New,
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
    require_protected_history(&config)?;
    js.create_stream(config).await?;
    js.create_key_value(jetstream::kv::Config {
        bucket: SNAPSHOTS.into(),
        ..Default::default()
    })
    .await?;
    js.create_key_value(jetstream::kv::Config {
        bucket: CHECKPOINTS.into(),
        ..Default::default()
    })
    .await?;
    js.create_key_value(jetstream::kv::Config {
        bucket: RESOURCE_HIERARCHY.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    Ok(())
}

fn stream_for(tenant_value: &str, agent_value: &str) -> Result<PlacementStreamId, Box<dyn std::error::Error>> {
    Ok(PlacementStreamId::new(
        PlacementTenantId::parse(tenant_value.to_owned())?,
        PlacementAgentId::parse(agent_value.to_owned())?,
    ))
}

fn placed_event(tenant_value: &str, agent_value: &str, project: &ProjectId) -> AgentPlacementEvent {
    AgentPlacementEvent {
        event: Some(
            AgentPlaced {
                tenant: MessageField::some(hierarchy_v1alpha1::NodeId {
                    value: tenant_value.into(),
                }),
                agent_id: MessageField::some(agents_v1alpha1::AgentId {
                    value: agent_value.into(),
                }),
                project_id: MessageField::some(projects_v1alpha1::ProjectId {
                    value: project.value.clone(),
                }),
            }
            .into(),
        ),
    }
}

fn moved_event(
    tenant_value: &str,
    agent_value: &str,
    source: &ProjectId,
    destination: &ProjectId,
) -> AgentPlacementEvent {
    AgentPlacementEvent {
        event: Some(
            AgentMoved {
                tenant: MessageField::some(hierarchy_v1alpha1::NodeId {
                    value: tenant_value.into(),
                }),
                agent_id: MessageField::some(agents_v1alpha1::AgentId {
                    value: agent_value.into(),
                }),
                source_project_id: MessageField::some(projects_v1alpha1::ProjectId {
                    value: source.value.clone(),
                }),
                project_id: MessageField::some(projects_v1alpha1::ProjectId {
                    value: destination.value.clone(),
                }),
            }
            .into(),
        ),
    }
}

fn removed_event(tenant_value: &str, agent_value: &str, source: &ProjectId) -> AgentPlacementEvent {
    AgentPlacementEvent {
        event: Some(
            AgentRemoved {
                tenant: MessageField::some(hierarchy_v1alpha1::NodeId {
                    value: tenant_value.into(),
                }),
                agent_id: MessageField::some(agents_v1alpha1::AgentId {
                    value: agent_value.into(),
                }),
                source_project_id: MessageField::some(projects_v1alpha1::ProjectId {
                    value: source.value.clone(),
                }),
            }
            .into(),
        ),
    }
}

async fn append(
    history: &trogon_decider_nats::JetStreamStore<PlacementSubjects>,
    stream: &PlacementStreamId,
    event: AgentPlacementEvent,
    tip: Option<StreamPosition>,
) -> Result<StreamPosition, Box<dyn std::error::Error>> {
    Ok(history
        .append_stream(AppendStreamRequest {
            stream_id: stream,
            stream_write_precondition: StreamWritePrecondition::from(tip),
            events: vec![StreamEvent {
                id: EventId::new(Uuid::now_v7()),
                r#type: AgentPlacementEvent::FULL_NAME.to_owned(),
                content: event.encode_to_vec(),
                headers: Headers::empty(),
            }],
        })
        .await?
        .stream_position)
}

async fn publish_raw(js: &jetstream::Context, subject: &str, event_type: &str, payload: Vec<u8>) -> TestResult {
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Msg-Id", Uuid::now_v7().to_string());
    headers.insert(TROGON_EVENT_TYPE, event_type);
    js.publish_with_headers(subject.to_owned(), headers, payload.into())
        .await?
        .await?;
    Ok(())
}

async fn checkpoint_value(js: &jetstream::Context, tenant: &TenantId) -> Result<String, Box<dyn std::error::Error>> {
    let bucket = js.get_key_value(CHECKPOINTS).await?;
    let key = format!(
        "hierarchy.placement.{}.{}.{}",
        hex::encode(EVENTS.as_bytes()),
        hex::encode(PREFIX.as_bytes()),
        hex::encode(tenant.value.as_bytes()),
    );
    let entry = bucket.entry(key).await?.ok_or("missing checkpoint")?;
    Ok(String::from_utf8(entry.value.to_vec())?)
}

#[tokio::test]
async fn catch_up_projects_place_move_and_remove_into_hierarchy() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.projection.publish_live_project(&other_project(), 0).await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    let initial = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.feed.catch_up().await?;
    assert_eq!(placed.events_applied, 1);
    assert!(placed.reached_target);
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 0);

    let moved = fixture
        .owner
        .move_agent(
            &agent(),
            &project(),
            &other_project(),
            initial.revision.ok_or("missing placed revision")?,
        )
        .await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(
        labs.agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );

    fixture
        .owner
        .remove(
            &agent(),
            &other_project(),
            moved.revision.ok_or("missing moved revision")?,
        )
        .await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn restart_resumes_from_the_durable_checkpoint() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.owner.place(&agent(), &project(), None).await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);

    let mut resumed = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert_eq!(resumed.catch_up().await?.events_applied, 0);

    let other = AgentId { value: "mira".into() };
    fixture.owner.place(&other, &project(), None).await?;
    assert_eq!(resumed.catch_up().await?.events_applied, 1);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &other).await?);
    Ok(())
}

#[tokio::test]
async fn virgin_history_never_removes_a_preexisting_hierarchy_agent() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    // Pre-existing hierarchy Agent with no placement history for that Agent.
    fixture.projection.place_agent(&agent(), &project()).await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    let other = AgentId { value: "mira".into() };
    fixture.owner.place(&other, &project(), None).await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);

    // Catch-up projected mira and must leave the virgin Agent untouched.
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &other).await?);
    assert!(exact_id(&agent().value));
    Ok(())
}

#[tokio::test]
async fn foreign_tenant_records_do_not_wedge_the_checkpoint() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let foreign = TenantId { value: "other".into() };
    let foreign_history = trogon_decider_nats::JetStreamStore::builder(
        fixture.js.clone(),
        fixture.js.get_stream(EVENTS).await?,
        fixture.js.get_key_value(SNAPSHOTS).await?,
    )
    .with_subject_resolver(PlacementSubjects {
        tenant: foreign.value.clone(),
        scope: trogon_decider_nats::SubjectScope::new(PREFIX)?,
    });
    let foreign_stream = stream_for(&foreign.value, &agent().value)?;
    append(
        &foreign_history,
        &foreign_stream,
        placed_event(&foreign.value, &agent().value, &project()),
        None,
    )
    .await?;
    fixture.owner.place(&agent(), &project(), None).await?;

    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.events_applied, 2);
    assert_eq!(outcome.checkpoint.as_u64(), 2);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    let foreign_reader = LiveTeamHierarchy::open(&fixture.js, foreign.clone(), project()).await?;
    assert!(
        !foreign_reader
            .agent_belongs_to_project(&foreign, &project(), &agent())
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn invalid_records_fail_closed_without_advancing_past_them() -> TestResult {
    let mut fixture = open_fixture().await?;
    let subject = format!(
        "{PREFIX}.{}.{}",
        hex::encode(tenant().value.as_bytes()),
        hex::encode(agent().value.as_bytes()),
    );
    let mismatched = placed_event(&tenant().value, "other-agent", &project());
    publish_raw(
        &fixture.js,
        &subject,
        AgentPlacementEvent::FULL_NAME,
        mismatched.encode_to_vec(),
    )
    .await?;

    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::Apply {
            source: ApplyError::InvalidRecord,
            ..
        })
    ));

    let mut resumed = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(resumed.catch_up().await.is_err());

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    Ok(())
}

#[tokio::test]
async fn unknown_event_types_on_exact_agent_subjects_fail_closed() -> TestResult {
    let mut fixture = open_fixture().await?;
    let subject = format!(
        "{PREFIX}.{}.{}",
        hex::encode(tenant().value.as_bytes()),
        hex::encode(agent().value.as_bytes()),
    );
    publish_raw(&fixture.js, &subject, "foreign.event", b"owned elsewhere".to_vec()).await?;

    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::Apply {
            source: ApplyError::InvalidRecord,
            ..
        })
    ));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    Ok(())
}

#[tokio::test]
async fn open_refuses_missing_or_unprotected_history_and_keeps_hosts_read_only() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    assert!(matches!(
        AgentPlacementFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await,
        Err(TeamServiceError::Unavailable)
    ));

    js.create_key_value(jetstream::kv::Config {
        bucket: SNAPSHOTS.into(),
        ..Default::default()
    })
    .await?;
    js.create_key_value(jetstream::kv::Config {
        bucket: CHECKPOINTS.into(),
        ..Default::default()
    })
    .await?;
    js.create_key_value(jetstream::kv::Config {
        bucket: RESOURCE_HIERARCHY.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    js.create_stream(jetstream::stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        deny_delete: false,
        deny_purge: true,
        allow_atomic_publish: true,
        ..Default::default()
    })
    .await?;
    assert!(matches!(
        AgentPlacementFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await,
        Err(TeamServiceError::Unavailable)
    ));

    js.update_stream(jetstream::stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        ..Default::default()
    })
    .await?;
    let _feed = AgentPlacementFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await?;

    let reader = LiveTeamHierarchy::open(&js, tenant(), project()).await?;
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    Ok(())
}

#[tokio::test]
async fn replaced_history_without_sequence_growth_refuses_catch_up() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let stream = stream_for(&tenant().value, &agent().value)?;
    let tip = append(
        &fixture.history,
        &stream,
        placed_event(&tenant().value, &agent().value, &project()),
        None,
    )
    .await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);
    let before = checkpoint_value(&fixture.js, &tenant()).await?;

    fixture.js.delete_stream(EVENTS).await?;
    let events = fixture
        .js
        .create_stream(fixture.history.events_stream().cached_info().config.clone())
        .await?;
    let replacement = trogon_decider_nats::JetStreamStore::builder(
        fixture.js.clone(),
        events,
        fixture.js.get_key_value(SNAPSHOTS).await?,
    )
    .with_subject_resolver(PlacementSubjects {
        tenant: tenant().value,
        scope: trogon_decider_nats::SubjectScope::new(PREFIX)?,
    });
    assert_eq!(
        append(
            &replacement,
            &stream,
            placed_event(&tenant().value, &agent().value, &project()),
            None,
        )
        .await?,
        tip
    );

    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::Replaced
        )) | Err(trogon_decider_nats::projector::CatchUpError::SaveCheckpoint(
            CheckpointError::Replaced
        ))
    ));
    assert_eq!(checkpoint_value(&fixture.js, &tenant()).await?, before);

    let mut replaced = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        replaced.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    Ok(())
}

#[tokio::test]
async fn competing_feeds_keep_checkpoints_monotonic() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.owner.place(&agent(), &project(), None).await?;
    let mut peer = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;

    let (first, second) = tokio::join!(fixture.feed.catch_up(), peer.catch_up());
    let first = first?;
    let second = second?;
    assert!(first.events_applied + second.events_applied >= 1);
    assert_eq!(first.checkpoint.as_u64().max(second.checkpoint.as_u64()), 1);

    let noop = fixture.feed.catch_up().await?;
    assert_eq!(noop.events_applied, 0);
    assert_eq!(noop.checkpoint.as_u64(), 1);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    let value = checkpoint_value(&fixture.js, &tenant()).await?;
    assert!(value.starts_with("agent-placement-hierarchy/v1\n"));
    let sequence = value
        .lines()
        .nth(3)
        .ok_or("missing checkpoint sequence")?
        .parse::<u64>()?;
    assert_eq!(sequence, 1);
    Ok(())
}

#[tokio::test]
async fn malformed_and_wrong_checkpoint_metadata_are_refused() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.owner.place(&agent(), &project(), None).await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);

    let bucket = fixture.js.get_key_value(CHECKPOINTS).await?;
    let key = format!(
        "hierarchy.placement.{}.{}.{}",
        hex::encode(EVENTS.as_bytes()),
        hex::encode(PREFIX.as_bytes()),
        hex::encode(tenant().value.as_bytes()),
    );
    bucket.put(key.as_str(), b"not-a-checkpoint".as_slice().into()).await?;
    let mut resumed = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        resumed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::Malformed
        ))
    ));

    bucket
        .put(
            key.as_str(),
            "agent-placement-hierarchy/v1\nold-events\nold-hierarchy\n1".into(),
        )
        .await?;
    let mut wrong = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        wrong.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    Ok(())
}

#[tokio::test]
async fn catch_up_crosses_a_page_and_preserves_the_last_agent_on_restart() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let foreign = TenantId { value: "other".into() };
    let foreign_history = trogon_decider_nats::JetStreamStore::builder(
        fixture.js.clone(),
        fixture.js.get_stream(EVENTS).await?,
        fixture.js.get_key_value(SNAPSHOTS).await?,
    )
    .with_subject_resolver(PlacementSubjects {
        tenant: foreign.value.clone(),
        scope: trogon_decider_nats::SubjectScope::new(PREFIX)?,
    });
    for index in 0..PAGE_SIZE {
        let id = format!("agent-{index}");
        let stream = stream_for(&foreign.value, &id)?;
        append(
            &foreign_history,
            &stream,
            placed_event(&foreign.value, &id, &project()),
            None,
        )
        .await?;
    }
    fixture.owner.place(&agent(), &project(), None).await?;
    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.checkpoint.as_u64(), PAGE_SIZE + 1);
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    let mut resumed = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert_eq!(resumed.catch_up().await?.events_applied, 0);
    Ok(())
}

#[tokio::test]
async fn refuse_checkpoint_past_tail_and_deleted_checkpoint() -> TestResult {
    let mut fixture = open_fixture().await?;
    let bucket = fixture.js.get_key_value(CHECKPOINTS).await?;
    let checkpoint = &fixture.feed.checkpoint;
    let key = checkpoint.key.clone();
    bucket
        .put(&key, checkpoint.encode_record(CheckpointSequence::new(2)))
        .await?;
    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::CatchUpError::LoadCheckpoint(
            CheckpointError::Range
        ))
    ));
    bucket.delete(&key).await?;
    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::CatchUpError::LoadCheckpoint(
            CheckpointError::Malformed
        ))
    ));
    Ok(())
}

#[tokio::test]
async fn replacing_hierarchy_refuses_noop_and_old_checkpoint_on_reopen() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.owner.place(&agent(), &project(), None).await?;
    fixture.feed.catch_up().await?;
    fixture.js.delete_key_value(RESOURCE_HIERARCHY).await?;
    fixture
        .js
        .create_key_value(jetstream::kv::Config {
            bucket: RESOURCE_HIERARCHY.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    assert!(fixture.feed.catch_up().await.is_err());
    let mut resumed = AgentPlacementFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        resumed.catch_up().await,
        Err(trogon_decider_nats::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    let _ = agent_key(&tenant(), &agent());
    Ok(())
}

#[tokio::test]
async fn latest_committed_placement_is_projected_after_multiple_appends() -> TestResult {
    let mut fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.projection.publish_live_project(&other_project(), 0).await?;
    let stream = stream_for(&tenant().value, &agent().value)?;
    let mut tip = Some(
        append(
            &fixture.history,
            &stream,
            placed_event(&tenant().value, &agent().value, &project()),
            None,
        )
        .await?,
    );
    tip = Some(
        append(
            &fixture.history,
            &stream,
            moved_event(&tenant().value, &agent().value, &project(), &other_project()),
            tip,
        )
        .await?,
    );
    append(
        &fixture.history,
        &stream,
        removed_event(&tenant().value, &agent().value, &other_project()),
        tip,
    )
    .await?;

    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.events_applied, 3);
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );
    let key = agent_key(&tenant(), &agent());
    let entry = fixture
        .js
        .get_key_value(RESOURCE_HIERARCHY)
        .await?
        .entry(key)
        .await?
        .ok_or("missing hierarchy entry")?;
    assert_eq!(entry.operation, jetstream::kv::Operation::Delete);
    Ok(())
}
