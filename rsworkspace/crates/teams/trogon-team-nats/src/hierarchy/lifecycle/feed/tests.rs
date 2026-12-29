use async_nats::{HeaderMap, jetstream};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::{TROGON_EVENT_TYPE, require_protected_history};
use trogon_decider_runtime::{
    AppendStreamRequest, Event as StreamEvent, EventId, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;
use trogonai_proto::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectArchived, ProjectCreated, ProjectEvent, ProjectUnarchived, project_event::Event,
};
use trogonai_proto::teams::{ProjectId, TenantId};
use uuid::Uuid;

use super::super::{ProjectHistoryConfig, ProjectSubjects};
use super::{CheckpointError, ProjectLifecycleFeed};
use crate::{LiveTeamHierarchy, TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const EVENTS: &str = "PROJECT_HISTORY";
const SNAPSHOTS: &str = "PROJECT_HISTORY_SNAPSHOTS";
const CHECKPOINTS: &str = "HIERARCHY_LIFECYCLE_CHECKPOINTS";
const PREFIX: &str = "project-history";

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}

fn history_config() -> ProjectHistoryConfig {
    ProjectHistoryConfig {
        events_stream: EVENTS.into(),
        snapshots_bucket: SNAPSHOTS.into(),
        subject_prefix: PREFIX.into(),
    }
}

struct Fixture {
    _broker: JetStreamTestServer,
    js: jetstream::Context,
    feed: ProjectLifecycleFeed,
    history: trogon_decider_nats::JetStreamStore<ProjectSubjects>,
}

async fn open_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    provision(&js).await?;
    let feed = ProjectLifecycleFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await?;
    let events = js.get_stream(EVENTS).await?;
    let snapshots = js.get_key_value(SNAPSHOTS).await?;
    let scope = trogon_decider_nats::SubjectScope::new(PREFIX)?;
    let history = trogon_decider_nats::JetStreamStore::builder(js.clone(), events, snapshots)
        .with_subject_resolver(ProjectSubjects(scope));
    Ok(Fixture {
        _broker: broker,
        js,
        feed,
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

fn created(project: &ProjectId) -> Event {
    let mut event = ProjectCreated {
        display_name: "Shop".into(),
        goal: String::new(),
        initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
        ..Default::default()
    };
    event.project_id.get_or_insert_default().value = project.value.clone();
    event.parent.get_or_insert_default().value = "workspace-node".into();
    Event::ProjectCreated(Box::new(event))
}

async fn append(
    history: &trogon_decider_nats::JetStreamStore<ProjectSubjects>,
    tenant: &TenantId,
    project: &ProjectId,
    event: Event,
    tip: Option<StreamPosition>,
) -> Result<StreamPosition, Box<dyn std::error::Error>> {
    let stream_id = format!(
        "{}.{}",
        hex::encode(tenant.value.as_bytes()),
        hex::encode(project.value.as_bytes()),
    );
    Ok(history
        .append_stream(AppendStreamRequest {
            stream_id: &stream_id,
            stream_write_precondition: StreamWritePrecondition::from(tip),
            events: vec![StreamEvent {
                id: EventId::new(Uuid::now_v7()),
                r#type: ProjectEvent::FULL_NAME.to_owned(),
                content: ProjectEvent { event: Some(event) }.encode_to_vec(),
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
        "hierarchy.{}.{}.{}",
        hex::encode(EVENTS.as_bytes()),
        hex::encode(PREFIX.as_bytes()),
        hex::encode(tenant.value.as_bytes()),
    );
    let entry = bucket.entry(key).await?.ok_or("missing checkpoint")?;
    Ok(String::from_utf8(entry.value.to_vec())?)
}

#[tokio::test]
async fn catch_up_projects_create_archive_and_unarchive_into_hierarchy() -> TestResult {
    let mut fixture = open_fixture().await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);

    let mut tip = Some(append(&fixture.history, &tenant(), &project(), created(&project()), None).await?);
    let created = fixture.feed.catch_up().await?;
    assert_eq!(created.events_applied, 1);
    assert!(created.reached_target);
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 0);

    tip = Some(
        append(
            &fixture.history,
            &tenant(),
            &project(),
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project()).into(),
            })),
            tip,
        )
        .await?,
    );
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);
    assert!(!reader.project_is_live(&tenant(), &project()).await?);

    append(
        &fixture.history,
        &tenant(),
        &project(),
        Event::ProjectUnarchived(Box::new(ProjectUnarchived {
            project_id: Some(project()).into(),
        })),
        tip,
    )
    .await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn restart_resumes_from_the_durable_checkpoint() -> TestResult {
    let mut fixture = open_fixture().await?;
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);

    let mut resumed = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert_eq!(resumed.catch_up().await?.events_applied, 0);

    let other = ProjectId { value: "labs".into() };
    append(&fixture.history, &tenant(), &other, created(&other), None).await?;
    assert_eq!(resumed.catch_up().await?.events_applied, 1);

    let shop = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other.clone()).await?;
    assert!(shop.project_is_live(&tenant(), &project()).await?);
    assert!(labs.project_is_live(&tenant(), &other).await?);
    Ok(())
}

#[tokio::test]
async fn archived_before_first_projection_records_a_tombstone() -> TestResult {
    let mut fixture = open_fixture().await?;
    let mut tip = Some(append(&fixture.history, &tenant(), &project(), created(&project()), None).await?);
    tip = Some(
        append(
            &fixture.history,
            &tenant(),
            &project(),
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project()).into(),
            })),
            tip,
        )
        .await?,
    );
    let _ = tip;

    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.events_applied, 2);
    assert!(outcome.reached_target);

    let key = format!(
        "projects.{}.{}",
        hex::encode(tenant().value.as_bytes()),
        hex::encode(project().value.as_bytes()),
    );
    let entry = fixture
        .js
        .get_key_value(RESOURCE_HIERARCHY)
        .await?
        .entry(key)
        .await?
        .ok_or("missing hierarchy entry")?;
    assert_eq!(entry.operation, jetstream::kv::Operation::Delete);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 0);
    Ok(())
}

#[tokio::test]
async fn foreign_tenant_records_do_not_wedge_the_checkpoint() -> TestResult {
    let mut fixture = open_fixture().await?;
    let foreign = TenantId { value: "other".into() };
    append(&fixture.history, &foreign, &project(), created(&project()), None).await?;
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;

    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.events_applied, 2);
    assert_eq!(outcome.checkpoint.as_u64(), 2);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);

    let foreign_reader = LiveTeamHierarchy::open(&fixture.js, foreign.clone(), project()).await?;
    assert!(!foreign_reader.project_is_live(&foreign, &project()).await?);
    Ok(())
}

#[tokio::test]
async fn invalid_records_fail_closed_without_advancing_past_them() -> TestResult {
    let mut fixture = open_fixture().await?;
    let subject = format!(
        "{PREFIX}.{}.{}",
        hex::encode(tenant().value.as_bytes()),
        hex::encode(project().value.as_bytes()),
    );
    let mut mismatched = ProjectCreated {
        display_name: "Shop".into(),
        goal: String::new(),
        initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
        ..Default::default()
    };
    mismatched.project_id.get_or_insert_default().value = "other-project".into();
    mismatched.parent.get_or_insert_default().value = "workspace-node".into();
    publish_raw(
        &fixture.js,
        &subject,
        ProjectEvent::FULL_NAME,
        ProjectEvent {
            event: Some(Event::ProjectCreated(Box::new(mismatched))),
        }
        .encode_to_vec(),
    )
    .await?;

    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::Apply {
            source: super::ApplyError::InvalidRecord,
            ..
        })
    ));

    // Poisoned sequence must not be skipped on restart.
    let mut resumed = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(resumed.catch_up().await.is_err());

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn unknown_event_types_on_exact_project_subjects_fail_closed() -> TestResult {
    let mut fixture = open_fixture().await?;
    let subject = format!(
        "{PREFIX}.{}.{}",
        hex::encode(tenant().value.as_bytes()),
        hex::encode(project().value.as_bytes()),
    );
    publish_raw(&fixture.js, &subject, "foreign.event", b"owned elsewhere".to_vec()).await?;

    assert!(matches!(
        fixture.feed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::Apply {
            source: super::ApplyError::InvalidRecord,
            ..
        })
    ));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn open_refuses_missing_or_unprotected_history_and_keeps_hosts_read_only() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    assert!(matches!(
        ProjectLifecycleFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await,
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
        ProjectLifecycleFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await,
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
    let _feed = ProjectLifecycleFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await?;

    // Team hosts only open the read adapter; the feed never hands them a writer.
    let reader = LiveTeamHierarchy::open(&js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn replaced_history_without_sequence_growth_refuses_catch_up() -> TestResult {
    let mut fixture = open_fixture().await?;
    let tip = append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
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
    .with_subject_resolver(ProjectSubjects(trogon_decider_nats::SubjectScope::new(PREFIX)?));
    assert_eq!(
        append(&replacement, &tenant(), &project(), created(&project()), None).await?,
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

    // A feed opened against the replacement must not resume the old sequence.
    let mut replaced = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        replaced.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn competing_feeds_keep_checkpoints_monotonic() -> TestResult {
    let mut fixture = open_fixture().await?;
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
    let mut peer = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;

    let (first, second) = tokio::join!(fixture.feed.catch_up(), peer.catch_up());
    let first = first?;
    let second = second?;
    assert!(first.events_applied + second.events_applied >= 1);
    assert_eq!(first.checkpoint.as_u64().max(second.checkpoint.as_u64()), 1);

    let noop = fixture.feed.catch_up().await?;
    assert_eq!(noop.events_applied, 0);
    assert_eq!(noop.checkpoint.as_u64(), 1);

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);

    let value = checkpoint_value(&fixture.js, &tenant()).await?;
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
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
    assert_eq!(fixture.feed.catch_up().await?.events_applied, 1);

    let bucket = fixture.js.get_key_value(CHECKPOINTS).await?;
    let key = format!(
        "hierarchy.{}.{}.{}",
        hex::encode(EVENTS.as_bytes()),
        hex::encode(PREFIX.as_bytes()),
        hex::encode(tenant().value.as_bytes()),
    );
    bucket.put(key.as_str(), b"not-a-checkpoint".as_slice().into()).await?;
    let mut resumed = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        resumed.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::Malformed
        ))
    ));

    bucket
        .put(
            key.as_str(),
            "project-lifecycle-hierarchy/v1\nold-events\nold-hierarchy\n1".into(),
        )
        .await?;
    let mut wrong = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        wrong.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    Ok(())
}

#[tokio::test]
async fn catch_up_crosses_a_page_and_preserves_the_last_project_on_restart() -> TestResult {
    let mut fixture = open_fixture().await?;
    let foreign = TenantId { value: "other".into() };
    for index in 0..super::PAGE_SIZE {
        let id = ProjectId {
            value: format!("shop-{index}"),
        };
        append(&fixture.history, &foreign, &id, created(&id), None).await?;
    }
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
    let outcome = fixture.feed.catch_up().await?;
    assert_eq!(outcome.checkpoint.as_u64(), super::PAGE_SIZE + 1);
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    let mut resumed = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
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
        .put(&key, checkpoint.record(super::CheckpointSequence::new(2)).encode())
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
    append(&fixture.history, &tenant(), &project(), created(&project()), None).await?;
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
    let mut resumed = ProjectLifecycleFeed::open(&fixture.js, tenant(), history_config(), CHECKPOINTS).await?;
    assert!(matches!(
        resumed.catch_up().await,
        Err(trogon_decider_nats::CatchUpError::LoadCheckpoint(
            CheckpointError::WrongMetadata
        ))
    ));
    Ok(())
}
