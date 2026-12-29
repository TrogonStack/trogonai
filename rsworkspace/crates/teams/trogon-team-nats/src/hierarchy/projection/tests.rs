use std::time::Duration;

use async_nats::jetstream::kv;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use super::super::{agent_key, project_key};
use crate::{LiveTeamHierarchy, ResourceHierarchyProjection, TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult = Result<(), Box<dyn std::error::Error>>;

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

struct Fixture {
    _broker: JetStreamTestServer,
    js: async_nats::jetstream::Context,
    owner: ResourceHierarchyProjection,
    bucket: kv::Store,
}

async fn open_owner() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: RESOURCE_HIERARCHY.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let owner = ResourceHierarchyProjection::open(&js, tenant()).await?;
    Ok(Fixture {
        _broker: broker,
        js,
        owner,
        bucket,
    })
}

#[tokio::test]
async fn owner_writes_are_consumed_by_live_team_hierarchy() -> TestResult {
    let fixture = open_owner().await?;
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);

    let project_revision = fixture.owner.publish_live_project(&project(), 0).await?;
    assert!(project_revision > 0);
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    assert!(!labs.project_is_live(&tenant(), &other_project()).await?);

    let labs_revision = fixture.owner.publish_live_project(&other_project(), 0).await?;
    assert!(labs.project_is_live(&tenant(), &other_project()).await?);

    let placed = fixture.owner.place_agent(&agent(), &project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );

    let moved = fixture.owner.move_agent(&agent(), &other_project(), placed).await?;
    assert!(moved > placed);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(
        labs.agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );

    fixture.owner.remove_agent(&agent(), moved).await?;
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );

    fixture.owner.close_project(&project(), project_revision).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    assert!(labs.project_is_live(&tenant(), &other_project()).await?);

    fixture.owner.close_project(&other_project(), labs_revision).await?;
    assert!(!labs.project_is_live(&tenant(), &other_project()).await?);
    Ok(())
}

#[tokio::test]
async fn publish_live_uses_revision_fencing_and_refuses_resurrection() -> TestResult {
    let fixture = open_owner().await?;
    let revision = fixture.owner.publish_live_project(&project(), 0).await?;
    assert_eq!(
        fixture.owner.publish_live_project(&project(), 0).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.owner.publish_live_project(&project(), revision).await?,
        revision
    );
    fixture.owner.close_project(&project(), revision).await?;
    assert_eq!(
        fixture.owner.publish_live_project(&project(), 0).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.owner.close_project(&project(), revision).await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn place_requires_live_project_and_refuses_foreign_or_unknown_ownership() -> TestResult {
    let fixture = open_owner().await?;
    assert_eq!(
        fixture.owner.place_agent(&agent(), &project()).await,
        Err(TeamServiceError::Denied)
    );
    fixture.owner.publish_live_project(&project(), 0).await?;
    fixture.owner.publish_live_project(&other_project(), 0).await?;
    let placed = fixture.owner.place_agent(&agent(), &project()).await?;
    assert_eq!(
        fixture.owner.place_agent(&agent(), &other_project()).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(fixture.owner.place_agent(&agent(), &project()).await?, placed);

    let foreign = ResourceHierarchyProjection::open(&fixture.js, TenantId { value: "other".into() }).await?;
    assert_eq!(foreign.publish_live_project(&project(), 0).await.map(|_| ()), Ok(()));
    // Foreign tenant keys stay isolated: the demo reader never sees them.
    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(reader.project_is_live(&tenant(), &project()).await?);
    assert_eq!(foreign.place_agent(&agent(), &project()).await.map(|_| ()), Ok(()));
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert_ne!(
        project_key(&tenant(), &project()),
        project_key(&TenantId { value: "other".into() }, &project())
    );
    Ok(())
}

#[tokio::test]
async fn move_and_remove_reject_stale_revisions_and_unknown_payloads() -> TestResult {
    let fixture = open_owner().await?;
    fixture.owner.publish_live_project(&project(), 0).await?;
    fixture.owner.publish_live_project(&other_project(), 0).await?;
    let placed = fixture.owner.place_agent(&agent(), &project()).await?;
    assert_eq!(
        fixture.owner.move_agent(&agent(), &other_project(), placed + 1).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.owner.remove_agent(&agent(), placed + 1).await,
        Err(TeamServiceError::Conflict)
    );

    let moving = agent();
    let destination = other_project();
    let results = tokio::join!(
        fixture.owner.move_agent(&moving, &destination, placed),
        fixture.owner.move_agent(&moving, &destination, placed),
    );
    let moved = match results {
        (Ok(revision), Err(TeamServiceError::Conflict)) | (Err(TeamServiceError::Conflict), Ok(revision)) => {
            let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;
            assert!(
                reader
                    .agent_belongs_to_project(&tenant(), &other_project(), &agent())
                    .await?
            );
            assert!(revision > placed);
            revision
        }
        _ => return Err("expected exactly one accepted move".into()),
    };

    let key = agent_key(&tenant(), &agent());
    fixture.bucket.put(&key, b"not-a-valid\nid".as_slice().into()).await?;
    let corrupted = fixture.bucket.entry(&key).await?.ok_or("missing")?;
    assert!(corrupted.revision > moved);
    assert_eq!(
        fixture.owner.move_agent(&agent(), &project(), corrupted.revision).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.owner.remove_agent(&agent(), corrupted.revision).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn place_fails_when_project_closes_between_observation_and_write() -> TestResult {
    let fixture = open_owner().await?;
    let project_revision = fixture.owner.publish_live_project(&project(), 0).await?;
    let gate = fixture.owner.arm_after_observation();
    let placing = agent();
    let destination = project();

    let (placed, closed) = tokio::join!(fixture.owner.place_agent(&placing, &destination), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "place never reached the observation gate")?;
        let closed = fixture.owner.close_project(&destination, project_revision).await;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(closed?)
    });

    closed?;
    assert_eq!(placed, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    assert!(!reader.project_is_live(&tenant(), &project()).await?);
    assert!(!reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(fixture.bucket.entry(&agent_key(&tenant(), &agent())).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn move_fails_when_destination_closes_between_observation_and_write() -> TestResult {
    let fixture = open_owner().await?;
    fixture.owner.publish_live_project(&project(), 0).await?;
    let labs_revision = fixture.owner.publish_live_project(&other_project(), 0).await?;
    let placed = fixture.owner.place_agent(&agent(), &project()).await?;
    let gate = fixture.owner.arm_after_observation();
    let moving = agent();
    let destination = other_project();

    let (moved, closed) = tokio::join!(fixture.owner.move_agent(&moving, &destination, placed), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "move never reached the observation gate")?;
        let closed = fixture.owner.close_project(&destination, labs_revision).await;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(closed?)
    });

    closed?;
    assert_eq!(moved, Err(TeamServiceError::Conflict));

    let reader = LiveTeamHierarchy::open(&fixture.js, tenant(), project()).await?;
    let labs = LiveTeamHierarchy::open(&fixture.js, tenant(), other_project()).await?;
    assert!(reader.agent_belongs_to_project(&tenant(), &project(), &agent()).await?);
    assert!(
        !labs
            .agent_belongs_to_project(&tenant(), &other_project(), &agent())
            .await?
    );
    assert!(!labs.project_is_live(&tenant(), &other_project()).await?);
    Ok(())
}

#[tokio::test]
async fn wildcards_and_cross_scope_inputs_are_rejected() -> TestResult {
    let fixture = open_owner().await?;
    assert_eq!(
        ResourceHierarchyProjection::open(&fixture.js, TenantId { value: "a.>".into() })
            .await
            .map(|_| ()),
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .owner
            .publish_live_project(&ProjectId { value: "p*".into() }, 0)
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.owner.close_project(&project(), 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    fixture.owner.publish_live_project(&project(), 0).await?;
    assert_eq!(
        fixture
            .owner
            .place_agent(&AgentId { value: "a.>".into() }, &project())
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.owner.remove_agent(&agent(), 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn altered_bucket_profile_cannot_continue_publishing() -> TestResult {
    let fixture = open_owner().await?;
    let mut config = fixture.bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    fixture.js.update_stream(config).await?;
    assert_eq!(
        fixture.owner.publish_live_project(&project(), 0).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn confirming_an_existing_placement_requires_the_destination_to_stay_live() -> TestResult {
    let fixture = open_owner().await?;
    let destination = project();
    let placed = agent();
    let revision = fixture.owner.publish_live_project(&destination, 0).await?;
    fixture.owner.place_agent(&placed, &destination).await?;
    let gate = fixture.owner.arm_after_observation();
    let (confirmed, closed) = tokio::join!(fixture.owner.place_agent(&placed, &destination), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "confirmation never reached the observation gate")?;
        let closed = fixture.owner.close_project(&destination, revision).await;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(closed?)
    });
    closed?;
    assert_eq!(confirmed, Err(TeamServiceError::Conflict));
    Ok(())
}
