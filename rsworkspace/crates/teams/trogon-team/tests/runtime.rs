#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use buffa::MessageField;
use trogon_decider_runtime::{CommandError, DeciderRuntime, DecisionError, InMemoryStore, Native};
use trogon_team::{AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamStreamId};
use trogonai_teams_proto::{AgentId, ProjectId, TeamId, TeamScope, TeamStateSnapshot, TenantId};

fn team(tenant: &str, project: &str) -> TeamStreamId {
    TeamStreamId::try_from(TeamScope {
        tenant_id: MessageField::some(TenantId { value: tenant.into() }),
        project_id: MessageField::some(ProjectId { value: project.into() }),
        team_id: MessageField::some(TeamId {
            value: Some("checkout".into()),
        }),
    })
    .unwrap()
}

fn agent(value: &str) -> MemberId {
    MemberId::try_from(AgentId { value: value.into() }).unwrap()
}

#[tokio::test]
async fn a_delayed_removal_cannot_revoke_a_new_membership() {
    let store = InMemoryStore::new();
    let id = team("tenant", "project");
    let create = CreateTeam::new(id.clone());
    let runtime = DeciderRuntime::new(&store, Native);
    runtime.execute(&create).await.unwrap();
    let add = AddMember::new(id.clone(), NonZeroU64::MIN, agent("sol"));
    runtime.execute(&add).await.unwrap();
    let remove = RemoveMember::new(id.clone(), NonZeroU64::new(2).unwrap(), agent("sol"));
    runtime.execute(&remove).await.unwrap();
    let rejoin = AddMember::new(id.clone(), NonZeroU64::new(3).unwrap(), agent("sol"));
    runtime.execute(&rejoin).await.unwrap();
    assert!(matches!(
        runtime.execute(&remove).await,
        Err(CommandError::Decision(DecisionError::Rejected(
            TeamError::StaleRevision
        )))
    ));

    let add_peer = AddMember::new(id, NonZeroU64::new(4).unwrap(), agent("ada"));
    let result = runtime.execute(&add_peer).await.unwrap();
    let snapshot: &TeamStateSnapshot = result.state.as_ref();
    assert_eq!(snapshot.revision, Some(5));
    assert_eq!(
        snapshot.member_ids,
        [AgentId { value: "ada".into() }, AgentId { value: "sol".into() }]
    );
}

#[tokio::test]
async fn opaque_scope_segments_keep_same_named_teams_independent() {
    let store = InMemoryStore::new();
    let runtime = DeciderRuntime::new(&store, Native);
    for (tenant, project) in [("a:b", "c"), ("a", "b:c"), ("a", "c")] {
        let id = team(tenant, project);
        let create = CreateTeam::new(id.clone());
        runtime.execute(&create).await.unwrap();
        let add = AddMember::new(id, NonZeroU64::MIN, agent("ada"));
        let result = runtime.execute(&add).await.unwrap();
        let snapshot: &TeamStateSnapshot = result.state.as_ref();
        assert_eq!(snapshot.scope.tenant_id.value, tenant);
        assert_eq!(snapshot.scope.project_id.value, project);
        assert_eq!(snapshot.member_ids.len(), 1);
    }
}
