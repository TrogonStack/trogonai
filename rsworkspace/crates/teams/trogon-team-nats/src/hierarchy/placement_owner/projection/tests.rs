use std::time::Duration;

use async_nats::jetstream::{self, kv, stream};
use trogon_decider_nats::require_protected_history;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use super::super::{AgentPlacementOwner, PlacementHistoryConfig};
use super::AgentPlacementProjection;
use crate::{LiveTeamHierarchy, ResourceHierarchyProjection, TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const EVENTS: &str = "AGENT_PLACEMENT_HISTORY";
const SNAPSHOTS: &str = "AGENT_PLACEMENT_SNAPSHOTS";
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
    owner: AgentPlacementOwner,
    publisher: AgentPlacementProjection,
    projection: ResourceHierarchyProjection,
}

async fn open_fixture() -> TestResult<Fixture> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    provision_history(&js).await?;
    js.create_key_value(kv::Config {
        bucket: RESOURCE_HIERARCHY.into(),
        history: 5,
        ..Default::default()
    })
    .await?;
    let owner = AgentPlacementOwner::open(&js, tenant(), history_config()).await?;
    let publisher = AgentPlacementProjection::open(&js, tenant(), history_config()).await?;
    let projection = ResourceHierarchyProjection::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        js,
        owner,
        publisher,
        projection,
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
        max_age: Duration::ZERO,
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

#[tokio::test]
async fn place_move_remove_reconcile_with_exact_revisions() -> TestResult {
    let fixture = open_fixture().await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;

    assert_eq!(fixture.publisher.apply(&agent()).await?, 0);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.projection.publish_live_project(&other_project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    assert!(placed > 0);
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert_eq!(fixture.publisher.apply(&agent()).await?, placed);

    let history_moved = fixture
        .owner
        .move_agent(
            &agent(),
            &project(),
            &other_project(),
            history_placed.revision.ok_or("placed revision")?,
        )
        .await?;
    let moved = fixture.publisher.apply(&agent()).await?;
    assert!(moved > placed);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(
        labs.agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );
    assert_eq!(fixture.publisher.apply(&agent()).await?, moved);

    fixture
        .owner
        .remove(
            &agent(),
            &other_project(),
            history_moved.revision.ok_or("moved revision")?,
        )
        .await?;
    let removed = fixture.publisher.apply(&agent()).await?;
    assert!(removed > moved);
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );
    assert_eq!(fixture.publisher.apply(&agent()).await?, removed);
    Ok(())
}

#[tokio::test]
async fn re_place_after_retained_deletion_uses_exact_cas() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    let history_removed = fixture
        .owner
        .remove(&agent(), &project(), history_placed.revision.ok_or("placed revision")?)
        .await?;
    let removed = fixture.publisher.apply(&agent()).await?;
    assert!(removed > placed);

    // Revision-zero create cannot resurrect the retained Delete marker.
    assert_eq!(
        fixture.projection.place_agent(&agent(), &project()).await,
        Err(TeamServiceError::Conflict)
    );

    fixture
        .owner
        .place(
            &agent(),
            &project(),
            Some(history_removed.revision.ok_or("removed revision")?),
        )
        .await?;
    let restored = fixture.publisher.apply(&agent()).await?;
    assert!(restored > removed);
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert_eq!(fixture.publisher.apply(&agent()).await?, restored);
    Ok(())
}

#[tokio::test]
async fn live_destination_and_foreign_tenants_fail_closed() -> TestResult {
    let fixture = open_fixture().await?;
    let live = fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.owner.place(&agent(), &project(), None).await?;
    fixture.projection.close_project(&project(), live).await?;
    assert_eq!(fixture.publisher.apply(&agent()).await, Err(TeamServiceError::Denied));

    // Reinstate Project at the retained Delete, then reconcile committed placement.
    let closed = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::super::project_key(&tenant(), &project()))
        .await?
        .ok_or("missing project tombstone")?;
    assert_eq!(closed.operation, kv::Operation::Delete);
    trogon_nats::jetstream::JetStreamKeyValueUpdate::update(
        fixture.publisher.projection.store.bucket(),
        &super::super::super::project_key(&tenant(), &project()),
        bytes::Bytes::from_static(b"live"),
        closed.revision,
    )
    .await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    assert!(placed > 0);

    let foreign =
        AgentPlacementProjection::open(&fixture.js, TenantId { value: "other".into() }, history_config()).await?;
    assert_eq!(foreign.apply(&agent()).await?, 0);
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    assert_eq!(
        AgentPlacementProjection::open(&fixture.js, TenantId { value: "a.>".into() }, history_config())
            .await
            .map(|_| ()),
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.publisher.apply(&AgentId { value: "a*".into() }).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn delayed_place_cannot_overwrite_a_newer_tombstone() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    let gate = fixture.publisher.arm_after_observation();
    let target = agent();
    let placed_revision = history_placed.revision.ok_or("placed revision")?;

    let (stale_place, removed) = tokio::try_join!(
        async { Ok::<_, Box<dyn std::error::Error>>(fixture.publisher.apply(&target).await) },
        async {
            tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
                .await
                .map_err(|_| "place apply never reached the observation gate")?;
            fixture.owner.remove(&target, &project(), placed_revision).await?;
            let removed = fixture.publisher.apply(&target).await?;
            gate.release();
            Ok::<_, Box<dyn std::error::Error>>(removed)
        }
    )?;
    assert!(removed > placed);
    assert_eq!(stale_place, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::super::agent_key(&tenant(), &agent()))
        .await?
        .ok_or("missing tombstone")?;
    assert_eq!(entry.operation, kv::Operation::Delete);
    assert_eq!(entry.revision, removed);
    Ok(())
}

#[tokio::test]
async fn delayed_removal_confirm_cannot_succeed_after_re_place() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    let history_removed = fixture
        .owner
        .remove(&agent(), &project(), history_placed.revision.ok_or("placed revision")?)
        .await?;
    let removed = fixture.publisher.apply(&agent()).await?;
    assert!(removed > placed);

    let gate = fixture.publisher.arm_after_observation();
    let target = agent();
    let removed_revision = history_removed.revision.ok_or("removed revision")?;
    let (stale_removed, restored) = tokio::try_join!(
        async { Ok::<_, Box<dyn std::error::Error>>(fixture.publisher.apply(&target).await) },
        async {
            tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
                .await
                .map_err(|_| "removal confirm never reached the observation gate")?;
            fixture.owner.place(&target, &project(), Some(removed_revision)).await?;
            let restored = fixture.publisher.apply(&target).await?;
            gate.release();
            Ok::<_, Box<dyn std::error::Error>>(restored)
        }
    )?;
    assert!(restored > removed);
    assert_eq!(stale_removed, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::super::agent_key(&tenant(), &agent()))
        .await?
        .ok_or("missing live put")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.value.as_ref(), project().value.as_bytes());
    assert_eq!(entry.revision, restored);
    Ok(())
}

#[tokio::test]
async fn changing_history_head_refuses_stale_confirm() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.projection.publish_live_project(&other_project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    let gate = fixture.publisher.arm_after_observation();
    let target = agent();
    let placed_revision = history_placed.revision.ok_or("placed revision")?;

    let (stale_confirm, ()) = tokio::try_join!(
        async { Ok::<_, Box<dyn std::error::Error>>(fixture.publisher.apply(&target).await) },
        async {
            tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
                .await
                .map_err(|_| "confirm never reached the observation gate")?;
            fixture
                .owner
                .move_agent(&target, &project(), &other_project(), placed_revision)
                .await?;
            gate.release();
            Ok::<_, Box<dyn std::error::Error>>(())
        }
    )?;
    assert_eq!(stale_confirm, Err(TeamServiceError::Conflict));
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    // History advanced, but the delayed confirm must not mutate hierarchy.
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    let entry = fixture
        .publisher
        .projection
        .store
        .read_revision(&super::super::super::agent_key(&tenant(), &agent()))
        .await?
        .ok_or("missing live put")?;
    assert_eq!(entry.operation, kv::Operation::Put);
    assert_eq!(entry.revision, placed);
    Ok(())
}

#[tokio::test]
async fn missing_authority_and_unsafe_history_fail_closed() -> TestResult {
    let fixture = open_fixture().await?;
    let live = fixture.projection.publish_live_project(&project(), 0).await?;
    let history_placed = fixture.owner.place(&agent(), &project(), None).await?;
    let placed = fixture.publisher.apply(&agent()).await?;
    assert!(placed > 0);
    fixture.projection.close_project(&project(), live).await?;
    assert_eq!(fixture.publisher.apply(&agent()).await, Err(TeamServiceError::Denied));

    // History removal does not need live Project authority; KV delete still applies.
    fixture
        .owner
        .remove(&agent(), &project(), history_placed.revision.ok_or("placed revision")?)
        .await?;
    let removed = fixture.publisher.apply(&agent()).await?;
    assert!(removed > placed);

    fixture.js.delete_stream(EVENTS).await?;
    let config = stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        storage: stream::StorageType::File,
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::Old,
        deny_delete: false,
        deny_purge: false,
        allow_atomic_publish: true,
        ..Default::default()
    };
    fixture.js.create_stream(config).await?;
    assert_eq!(
        AgentPlacementProjection::open(&fixture.js, tenant(), history_config())
            .await
            .map(|_| ()),
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn missing_history_cannot_remove_a_preexisting_placement() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    fixture.projection.place_agent(&agent(), &project()).await?;
    assert_eq!(
        fixture.publisher.apply(&agent()).await,
        Err(TeamServiceError::Unavailable)
    );
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    Ok(())
}

#[tokio::test]
async fn first_projection_after_removal_records_a_tombstone() -> TestResult {
    let fixture = open_fixture().await?;
    fixture.projection.publish_live_project(&project(), 0).await?;
    let placed = fixture.owner.place(&agent(), &project(), None).await?;
    fixture
        .owner
        .remove(&agent(), &project(), placed.revision.ok_or("missing placement")?)
        .await?;
    let tombstone = fixture.publisher.apply(&agent()).await?;
    assert!(tombstone > 0);
    assert_eq!(fixture.publisher.apply(&agent()).await?, tombstone);
    assert_eq!(
        fixture.projection.place_agent(&agent(), &project()).await,
        Err(TeamServiceError::Conflict)
    );
    Ok(())
}
