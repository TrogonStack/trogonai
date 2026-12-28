use async_nats::jetstream::kv;
use buffa::MessageField;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_team_service::{TeamOperation, TeamPolicy, TeamServiceError};
use trogonai_proto::teams::{AgentId, ProjectId, TeamScope, TenantId};

use crate::{LiveTeamHierarchy, ProjectTeamPolicy, TeamHierarchy, constants::RESOURCE_HIERARCHY};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn current_placement_controls_admission_even_when_the_administrator_keeps_their_role() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let tenant = TenantId { value: "t".into() };
    let project = ProjectId { value: "p".into() };
    let agent = AgentId { value: "a.>".into() };
    assert!(matches!(
        LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await,
        Err(TeamServiceError::Unavailable)
    ));
    let placements = js
        .create_key_value(kv::Config {
            bucket: RESOURCE_HIERARCHY.into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    let members = js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    members
        .put(
            membership_key_for("p", "quinn"),
            ProjectRole::Administrator.as_str().into(),
        )
        .await?;
    let actor = CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("quinn")?);
    let scope = TeamScope {
        tenant_id: MessageField::some(tenant.clone()),
        project_id: MessageField::some(project.clone()),
        ..Default::default()
    };
    let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    assert!(!hierarchy.project_is_live(&tenant, &project).await?);
    placements.put("projects.74.70", "live".into()).await?;
    placements.put("projects.75.70", "live".into()).await?;
    placements.put("projects.74.71", "live".into()).await?;
    placements.put("agents.75.612e3e", "p".into()).await?;
    let foreign = TenantId { value: "u".into() };
    assert!(!hierarchy.project_is_live(&foreign, &project).await?);
    assert!(
        !hierarchy
            .project_is_live(&tenant, &ProjectId { value: "q".into() })
            .await?
    );
    assert!(!hierarchy.agent_belongs_to_project(&foreign, &project, &agent).await?);

    let policy = ProjectTeamPolicy::open(tenant, &js, hierarchy).await?;
    let add = || policy.authorize(&actor, &scope, TeamOperation::Add(&agent));
    let denied = Err(TeamServiceError::Denied);
    assert_eq!(add().await, denied);
    placements.put("agents.74.612e3e", "p".into()).await?;
    add().await?;
    placements.put("agents.74.612e3e", "q".into()).await?;
    assert_eq!(add().await, denied);
    policy.authorize(&actor, &scope, TeamOperation::Remove(&agent)).await?;
    placements.put("agents.74.612e3e", "p".into()).await?;
    add().await?;
    placements.delete("agents.74.612e3e").await?;
    assert_eq!(add().await, denied);
    placements.put("projects.74.70", "unexpected".into()).await?;
    assert_eq!(policy.authorize(&actor, &scope, TeamOperation::Get).await, denied);
    placements.delete("projects.74.70").await?;
    assert_eq!(policy.authorize(&actor, &scope, TeamOperation::Get).await, denied);
    Ok(())
}

#[tokio::test]
async fn altered_or_missing_hierarchy_cannot_continue_authorizing_reads() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: RESOURCE_HIERARCHY.into(),
            ..Default::default()
        })
        .await?;
    let tenant = TenantId { value: "t".into() };
    let project = ProjectId { value: "p".into() };
    let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    bucket.put("projects.74.70", "live".into()).await?;
    assert!(hierarchy.project_is_live(&tenant, &project).await?);
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        hierarchy.project_is_live(&tenant, &project).await,
        Err(TeamServiceError::Unavailable)
    );
    js.delete_key_value(RESOURCE_HIERARCHY).await?;
    assert_eq!(
        hierarchy.project_is_live(&tenant, &project).await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}
