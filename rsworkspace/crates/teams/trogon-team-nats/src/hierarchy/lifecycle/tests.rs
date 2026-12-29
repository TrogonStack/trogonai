use std::time::Duration;

use async_nats::jetstream::{self, kv, stream};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::require_protected_history;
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

use super::{ProjectHistoryConfig, ProjectLifecycle, ProjectLifecyclePublisher};
use crate::{LiveTeamHierarchy, TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const EVENTS: &str = "PROJECT_HISTORY";
const SNAPSHOTS: &str = "PROJECT_HISTORY_SNAPSHOTS";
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
    publisher: ProjectLifecyclePublisher,
    history: trogon_decider_nats::JetStreamStore<super::ProjectSubjects>,
}

async fn open_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    provision_history(&js).await?;
    js.create_key_value(kv::Config {
        bucket: RESOURCE_HIERARCHY.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    let publisher = ProjectLifecyclePublisher::open(&js, tenant(), history_config()).await?;
    let events = js.get_stream(EVENTS).await?;
    let snapshots = js.get_key_value(SNAPSHOTS).await?;
    let scope = trogon_decider_nats::SubjectScope::new(PREFIX)?;
    let history = trogon_decider_nats::JetStreamStore::builder(js.clone(), events, snapshots)
        .with_subject_resolver(super::ProjectSubjects(scope));
    Ok(Fixture {
        _broker: broker,
        js,
        publisher,
        history,
    })
}

async fn provision_history(js: &jetstream::Context) -> TestResult {
    let config = stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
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
    require_protected_history(&config)?;
    js.create_stream(config).await?;
    js.create_key_value(kv::Config {
        bucket: SNAPSHOTS.into(),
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
    // Birth placement only: apply must never treat this as current hierarchy position.
    event.parent.get_or_insert_default().value = "workspace-node".into();
    Event::ProjectCreated(Box::new(event))
}

async fn append(
    history: &trogon_decider_nats::JetStreamStore<super::ProjectSubjects>,
    project: &ProjectId,
    event: Event,
    tip: Option<StreamPosition>,
) -> Result<StreamPosition, Box<dyn std::error::Error>> {
    let stream_id = format!(
        "{}.{}",
        hex::encode(tenant().value.as_bytes()),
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

#[tokio::test]
async fn create_archive_unarchive_fence_hierarchy_with_exact_revisions() -> TestResult {
    let fixture = open_fixture().await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert_eq!(
        fixture.publisher.standing(&project()).await,
        Err(TeamServiceError::NotFound)
    );
    assert!(!reader.project_is_live(&tenant(), &project()).await?);

    let mut tip = Some(append(&fixture.history, &project(), created(&project()), None).await?);
    assert_eq!(fixture.publisher.standing(&project()).await?, ProjectLifecycle::Active);
    let live = fixture.publisher.apply(&project()).await?;
    assert!(live > 0);
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(fixture.publisher.apply(&project()).await?, live);

    tip = Some(
        append(
            &fixture.history,
            &project(),
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project()).into(),
            })),
            tip,
        )
        .await?,
    );
    assert_eq!(
        fixture.publisher.standing(&project()).await?,
        ProjectLifecycle::Archived
    );
    let closed = fixture.publisher.apply(&project()).await?;
    assert!(closed > live);
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(fixture.publisher.apply(&project()).await?, closed);

    // Revision-zero create cannot resurrect a retained delete marker.
    assert_eq!(
        fixture.publisher.projection.publish_live_project(&project(), 0).await,
        Err(TeamServiceError::Conflict)
    );

    append(
        &fixture.history,
        &project(),
        Event::ProjectUnarchived(Box::new(ProjectUnarchived {
            project_id: Some(project()).into(),
        })),
        tip,
    )
    .await?;
    assert_eq!(fixture.publisher.standing(&project()).await?, ProjectLifecycle::Active);
    let restored = fixture.publisher.apply(&project()).await?;
    assert!(restored > closed);
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(fixture.publisher.apply(&project()).await?, restored);
    Ok(())
}

#[tokio::test]
async fn stale_and_foreign_revision_checks_fail_closed() -> TestResult {
    let fixture = open_fixture().await?;
    let mut tip = Some(append(&fixture.history, &project(), created(&project()), None).await?);
    let live = fixture.publisher.apply(&project()).await?;

    tip = Some(
        append(
            &fixture.history,
            &project(),
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project()).into(),
            })),
            tip,
        )
        .await?,
    );
    let closed = fixture.publisher.apply(&project()).await?;
    assert!(closed > live);

    // Stale close revision after the key is already a Delete marker.
    assert_eq!(
        fixture.publisher.projection.close_project(&project(), live).await,
        Err(TeamServiceError::NotFound)
    );

    append(
        &fixture.history,
        &project(),
        Event::ProjectUnarchived(Box::new(ProjectUnarchived {
            project_id: Some(project()).into(),
        })),
        tip,
    )
    .await?;
    // Stale reinstate against a revision older than the Delete marker.
    assert_eq!(
        super::reinstate_at(
            fixture.publisher.projection.store.bucket(),
            &super::super::project_key(&tenant(), &project()),
            live,
        )
        .await,
        Err(TeamServiceError::Conflict)
    );
    let restored = fixture.publisher.apply(&project()).await?;
    assert!(restored > closed);

    let foreign =
        ProjectLifecyclePublisher::open(&fixture.js, TenantId { value: "other".into() }, history_config()).await?;
    assert_eq!(foreign.standing(&project()).await, Err(TeamServiceError::NotFound));
    assert_eq!(foreign.apply(&project()).await, Err(TeamServiceError::NotFound));
    Ok(())
}

#[tokio::test]
async fn parent_at_birth_never_makes_a_project_live_by_itself() -> TestResult {
    let fixture = open_fixture().await?;
    append(&fixture.history, &project(), created(&project()), None).await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert_eq!(fixture.publisher.standing(&project()).await?, ProjectLifecycle::Active);
    // Standing is Active from the Project stream, but hierarchy stays dark until apply.
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    fixture.publisher.apply(&project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn delayed_active_apply_cannot_overwrite_a_newer_tombstone() -> TestResult {
    let fixture = open_fixture().await?;
    let mut tip = Some(append(&fixture.history, &project(), created(&project()), None).await?);
    let live = fixture.publisher.apply(&project()).await?;
    let gate = fixture.publisher.arm_after_observation();
    let target = project();

    let (stale_active, closed) = tokio::join!(fixture.publisher.apply(&target), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "active apply never reached the observation gate")?;
        tip = Some(
            append(
                &fixture.history,
                &target,
                Event::ProjectArchived(Box::new(ProjectArchived {
                    project_id: Some(target.clone()).into(),
                })),
                tip,
            )
            .await?,
        );
        let closed = fixture.publisher.apply(&target).await?;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(closed)
    });

    let closed = closed?;
    assert!(closed > live);
    assert_eq!(stale_active, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::project_key(&tenant(), &project()))
        .await?
        .ok_or("missing tombstone")?;
    assert_eq!(entry.operation, kv::Operation::Delete);
    assert_eq!(entry.revision, closed);
    let _ = tip;
    Ok(())
}

#[tokio::test]
async fn delayed_archived_noop_cannot_confirm_after_reinstate() -> TestResult {
    let fixture = open_fixture().await?;
    let mut tip = Some(append(&fixture.history, &project(), created(&project()), None).await?);
    let live = fixture.publisher.apply(&project()).await?;
    tip = Some(
        append(
            &fixture.history,
            &project(),
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project()).into(),
            })),
            tip,
        )
        .await?,
    );
    let closed = fixture.publisher.apply(&project()).await?;
    assert!(closed > live);

    let gate = fixture.publisher.arm_after_observation();
    let target = project();
    let (stale_archived, restored) = tokio::join!(fixture.publisher.apply(&target), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "archived apply never reached the observation gate")?;
        tip = Some(
            append(
                &fixture.history,
                &target,
                Event::ProjectUnarchived(Box::new(ProjectUnarchived {
                    project_id: Some(target.clone()).into(),
                })),
                tip,
            )
            .await?,
        );
        let restored = fixture.publisher.apply(&target).await?;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(restored)
    });

    let restored = restored?;
    assert!(restored > closed);
    assert_eq!(stale_archived, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::project_key(&tenant(), &project()))
        .await?
        .ok_or("missing live put")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.value.as_ref(), b"live");
    assert_eq!(entry.revision, restored);
    let _ = tip;
    Ok(())
}

#[tokio::test]
async fn changing_history_head_refuses_stale_active_confirm() -> TestResult {
    let fixture = open_fixture().await?;
    let tip = Some(append(&fixture.history, &project(), created(&project()), None).await?);
    let live = fixture.publisher.apply(&project()).await?;
    let gate = fixture.publisher.arm_after_observation();
    let target = project();

    let (stale_confirm, advanced) = tokio::join!(fixture.publisher.apply(&target), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "confirm never reached the observation gate")?;
        append(
            &fixture.history,
            &target,
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(target.clone()).into(),
            })),
            tip,
        )
        .await?;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(())
    });

    advanced?;
    assert_eq!(stale_confirm, Err(TeamServiceError::Conflict));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    // History advanced, but the delayed Active confirm must not mutate hierarchy.
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::project_key(&tenant(), &project()))
        .await?
        .ok_or("missing live put")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.revision, live);
    Ok(())
}

#[tokio::test]
async fn first_projection_of_an_archived_project_fences_late_create() -> TestResult {
    let fixture = open_fixture().await?;
    let tip = append(&fixture.history, &project(), created(&project()), None).await?;
    append(
        &fixture.history,
        &project(),
        Event::ProjectArchived(Box::new(ProjectArchived {
            project_id: Some(project()).into(),
        })),
        Some(tip),
    )
    .await?;
    let closed = fixture.publisher.apply(&project()).await?;
    assert!(closed > 0);
    assert_eq!(fixture.publisher.apply(&project()).await?, closed);
    assert_eq!(
        fixture.publisher.projection.publish_live_project(&project(), 0).await,
        Err(TeamServiceError::Conflict)
    );
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn replaced_history_at_same_head_cannot_reauthorize_a_project() -> TestResult {
    let fixture = open_fixture().await?;
    let tip = append(&fixture.history, &project(), created(&project()), None).await?;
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
    .with_subject_resolver(super::ProjectSubjects(trogon_decider_nats::SubjectScope::new(PREFIX)?));
    assert_eq!(append(&replacement, &project(), created(&project()), None).await?, tip);
    assert_eq!(
        fixture.publisher.apply(&project()).await,
        Err(TeamServiceError::Unavailable)
    );
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    Ok(())
}

#[tokio::test]
async fn archived_project_blocks_current_administrator_until_reinstated() -> TestResult {
    use crate::ProjectTeamPolicy;
    use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
    use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
    use trogon_team_service::{TeamOperation, TeamPolicy};
    use trogonai_proto::teams::{AgentId, TeamScope};

    let fixture = open_fixture().await?;
    let members = fixture
        .js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            ..Default::default()
        })
        .await?;
    let target = project();
    let account = tenant();
    members
        .put(
            membership_key_for(&target.value, "quinn"),
            ProjectRole::Administrator.as_str().into(),
        )
        .await?;
    let actor = CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("quinn")?);
    let scope = TeamScope {
        tenant_id: Some(account.clone()).into(),
        project_id: Some(target.clone()).into(),
        ..Default::default()
    };
    let reader = LiveTeamHierarchy::open(&fixture.js, account.clone(), target.clone()).await?;
    let policy = ProjectTeamPolicy::open(account, &fixture.js, reader).await?;
    let agent = AgentId {
        value: "reviewer".into(),
    };
    let add = || policy.authorize(&actor, &scope, TeamOperation::Add(&agent));
    let created_at = append(&fixture.history, &target, created(&target), None).await?;
    fixture.publisher.apply(&target).await?;
    assert_eq!(add().await, Err(TeamServiceError::Denied));
    let placed = fixture.publisher.projection.place_agent(&agent, &target).await?;
    add().await?;

    let archived_at = append(
        &fixture.history,
        &target,
        Event::ProjectArchived(Box::new(ProjectArchived {
            project_id: Some(target.clone()).into(),
        })),
        Some(created_at),
    )
    .await?;
    fixture.publisher.apply(&target).await?;
    assert_eq!(
        policy.authorize(&actor, &scope, TeamOperation::Get).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(add().await, Err(TeamServiceError::Denied));

    append(
        &fixture.history,
        &target,
        Event::ProjectUnarchived(Box::new(ProjectUnarchived {
            project_id: Some(target.clone()).into(),
        })),
        Some(archived_at),
    )
    .await?;
    fixture.publisher.apply(&target).await?;
    add().await?;
    fixture.publisher.projection.remove_agent(&agent, placed).await?;
    assert_eq!(add().await, Err(TeamServiceError::Denied));
    Ok(())
}
