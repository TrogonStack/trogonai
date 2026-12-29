use super::*;
use crate::{AgentPlacementFeed, AgentPlacementOwner, PlacementHistoryConfig, ResourceHierarchyProjection};
use async_nats::jetstream::stream;
use std::time::Duration;
use trogon_decider_nats::require_protected_history;
use trogon_nats::{NatsAuth, test_support::TlsTestServer};
use trogonai_proto::teams::GetTeamRequest;

const EVENTS: &str = "AGENT_PLACEMENT_HISTORY";
const SNAPSHOTS: &str = "AGENT_PLACEMENT_SNAPSHOTS";
const CHECKPOINTS: &str = "HIERARCHY_PLACEMENT_CHECKPOINTS";
const PREFIX: &str = "agent-placement";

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

fn member() -> TestResult<TeamCaller> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("remy")?),
    ))
}

fn outsider() -> TestResult<TeamCaller> {
    Ok(TeamCaller::new(
        tenant(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("intruder")?),
    ))
}

fn get() -> GetTeamRequest {
    GetTeamRequest {
        project_id: MessageField::some(project()),
        team_id: MessageField::some(team()),
    }
}

fn add(revision: u64) -> AddMemberRequest {
    AddMemberRequest {
        project_id: MessageField::some(project()),
        team_id: MessageField::some(team()),
        agent_id: MessageField::some(agent()),
        expected_revision: Some(revision),
    }
}

async fn provision_protected_placement(js: &jetstream::Context) -> TestResult {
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
    js.create_key_value(kv::Config {
        bucket: CHECKPOINTS.into(),
        ..Default::default()
    })
    .await?;
    Ok(())
}

async fn open_access(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
) -> Result<ManagedTeamAccess, TeamServiceError> {
    ManagedTeamAccess::open(js.clone(), tenant(), project(), registry.clone(), capacity()).await
}

#[tokio::test]
async fn placement_feed_move_and_removal_deny_enrolled_team_ops_after_reopen() -> TestResult {
    let server = TlsTestServer::start_with_configuration("jetstream {store_dir: \"/data\"}").await;
    let client = server
        .connect_options(NatsAuth::None)
        .await?
        .connect(server.address())
        .await?;
    assert!(client.server_info().tls_required);
    let js = jetstream::new(client);

    provision_protected_placement(&js).await?;
    bucket(&js, RESOURCE_HIERARCHY).await?;
    let sessions = bucket(&js, TEAM_SESSIONS).await?;
    let roles = bucket(&js, PROJECT_MEMBERSHIP_BUCKET).await?;
    roles
        .put(
            membership_key_for("shop", "admin"),
            ProjectRole::Administrator.as_str().into(),
        )
        .await?;
    roles
        .put(membership_key_for("shop", "remy"), ProjectRole::Member.as_str().into())
        .await?;

    let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
    provision_agent_revision_history_stream(&js, &registry).await?;
    provision_agent(&js, &registry, "sol").await?;

    let projection = ResourceHierarchyProjection::open(&js, tenant()).await?;
    projection.publish_live_project(&project(), 0).await?;
    projection.publish_live_project(&other_project(), 0).await?;

    let owner = AgentPlacementOwner::open(&js, tenant(), history_config()).await?;
    let mut feed = AgentPlacementFeed::open(&js, tenant(), history_config(), CHECKPOINTS).await?;
    let placed = owner.place(&agent(), &project(), None).await?;
    assert_eq!(feed.catch_up().await?.events_applied, 1);

    let service = membership(&js, &registry).await?;
    service
        .create_team(
            &admin()?,
            CreateTeamRequest {
                project_id: MessageField::some(project()),
                team_id: MessageField::some(team()),
            },
        )
        .await?;
    let enrolled = service.add_member(&admin()?, add(1)).await?.team;
    assert_eq!(enrolled.member_ids, [agent()]);
    assert_eq!(enrolled.revision, Some(2));

    sessions
        .put(session_key("sol"), serde_json::to_vec(&session_record("sol"))?.into())
        .await?;
    let access = open_access(&js, &registry).await?;
    assert_eq!(access.resolve("sol").await?.agent_id, "sol");
    // Person membership still authorizes Team reads while the Agent is placed.
    assert_eq!(service.get_team(&admin()?, get()).await?.team, enrolled);
    assert_eq!(service.get_team(&member()?, get()).await?.team, enrolled);
    assert_eq!(
        service.get_team(&outsider()?, get()).await,
        Err(TeamServiceError::Denied)
    );

    let moved = owner
        .move_agent(
            &agent(),
            &project(),
            &other_project(),
            placed.revision.ok_or("placed revision")?,
        )
        .await?;
    assert_eq!(feed.catch_up().await?.events_applied, 1);
    assert_eq!(access.resolve("sol").await, Err(TeamServiceError::Denied));
    assert_eq!(
        service.add_member(&admin()?, add(2)).await,
        Err(TeamServiceError::Denied)
    );
    // Existing person membership and identity rules are unchanged by the move.
    assert_eq!(service.get_team(&admin()?, get()).await?.team, enrolled);
    assert_eq!(service.get_team(&member()?, get()).await?.team, enrolled);
    assert_eq!(
        service.get_team(&outsider()?, get()).await,
        Err(TeamServiceError::Denied)
    );

    drop(access);
    drop(service);
    // Reopening the Team host and hierarchy reader must not restore original-Project access.
    let reopened_host = membership(&js, &registry).await?;
    let reopened_access = open_access(&js, &registry).await?;
    assert_eq!(reopened_access.resolve("sol").await, Err(TeamServiceError::Denied));
    assert_eq!(
        reopened_host.add_member(&admin()?, add(2)).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(reopened_host.get_team(&admin()?, get()).await?.team, enrolled);

    // Restore placement before removing it so a stale projection would still grant access.
    let restored = owner
        .move_agent(
            &agent(),
            &other_project(),
            &project(),
            moved.revision.ok_or("moved revision")?,
        )
        .await?;
    assert_eq!(feed.catch_up().await?.events_applied, 1);
    assert_eq!(reopened_access.resolve("sol").await?.agent_id, "sol");
    owner
        .remove(&agent(), &project(), restored.revision.ok_or("restored revision")?)
        .await?;
    assert_eq!(feed.catch_up().await?.events_applied, 1);
    assert_eq!(reopened_access.resolve("sol").await, Err(TeamServiceError::Denied));
    assert_eq!(
        reopened_host.add_member(&admin()?, add(2)).await,
        Err(TeamServiceError::Denied)
    );

    drop(reopened_access);
    drop(reopened_host);
    let final_host = membership(&js, &registry).await?;
    let final_access = open_access(&js, &registry).await?;
    assert_eq!(final_access.resolve("sol").await, Err(TeamServiceError::Denied));
    assert_eq!(
        final_host.add_member(&admin()?, add(2)).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(final_host.get_team(&admin()?, get()).await?.team, enrolled);
    assert_eq!(final_host.get_team(&member()?, get()).await?.team, enrolled);
    assert_eq!(
        final_host.get_team(&outsider()?, get()).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}
