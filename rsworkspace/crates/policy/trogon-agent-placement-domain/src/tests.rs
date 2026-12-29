use trogon_decider::{Evolve, TestCase};
use trogonai_proto::hierarchy_agent_placements::v1alpha1;

use crate::*;

fn tenant() -> TenantId {
    TenantId::parse("tenant_demo").unwrap()
}

fn other_tenant() -> TenantId {
    TenantId::parse("tenant_other").unwrap()
}

fn agent() -> AgentId {
    AgentId::parse("agent_sol").unwrap()
}

fn other_agent() -> AgentId {
    AgentId::parse("agent_other").unwrap()
}

fn shop() -> ProjectId {
    ProjectId::parse("proj_shop").unwrap()
}

fn labs() -> ProjectId {
    ProjectId::parse("proj_labs").unwrap()
}

fn stream() -> PlacementStreamId {
    PlacementStreamId::new(tenant(), agent())
}

fn wrap(
    payload: impl Into<trogonai_proto::hierarchy_agent_placements::AgentPlacementEventCase>,
) -> v1alpha1::AgentPlacementEvent {
    v1alpha1::AgentPlacementEvent {
        event: Some(payload.into()),
    }
}

fn placed(project: ProjectId) -> v1alpha1::AgentPlacementEvent {
    wrap(v1alpha1::AgentPlaced {
        tenant: tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        project_id: project.to_proto().into(),
    })
}

fn moved(from: ProjectId, to: ProjectId) -> v1alpha1::AgentPlacementEvent {
    wrap(v1alpha1::AgentMoved {
        tenant: tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        source_project_id: from.to_proto().into(),
        project_id: to.to_proto().into(),
    })
}

fn removed(project: ProjectId) -> v1alpha1::AgentPlacementEvent {
    wrap(v1alpha1::AgentRemoved {
        tenant: tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        source_project_id: project.to_proto().into(),
    })
}

fn place(project: ProjectId) -> PlaceAgent {
    PlaceAgent::new(stream(), project)
}

fn move_to(from: ProjectId, to: ProjectId) -> MoveAgent {
    MoveAgent::new(stream(), from, to)
}

fn remove(from: ProjectId) -> RemoveAgent {
    RemoveAgent::new(stream(), from)
}

fn replay(events: &[v1alpha1::AgentPlacementEvent]) -> Result<AgentPlacementStateView, EvolveError> {
    events
        .iter()
        .try_fold(AgentPlacementStateView::default(), |state, event| state.evolve(event))
}

#[test]
fn place_establishes_current_project_affiliation() {
    TestCase::<PlaceAgent>::new()
        .given_no_history()
        .when(place(shop()))
        .then([placed(shop())]);
}

#[test]
fn place_refuses_an_identical_live_placement() {
    TestCase::<PlaceAgent>::new()
        .given([placed(shop())])
        .when(place(shop()))
        .then_error(PlaceAgentError::AlreadyPlaced {
            agent: agent().to_string(),
        });
}

#[test]
fn place_refuses_a_different_project_without_move() {
    TestCase::<PlaceAgent>::new()
        .given([placed(shop())])
        .when(place(labs()))
        .then_error(PlaceAgentError::AlreadyPlaced {
            agent: agent().to_string(),
        });
}

#[test]
fn place_after_remove_reestablishes_affiliation() {
    TestCase::<PlaceAgent>::new()
        .given([placed(shop()), removed(shop())])
        .when(place(labs()))
        .then([placed(labs())]);
}

#[test]
fn place_refuses_a_foreign_tenant_on_a_placed_stream() {
    TestCase::<PlaceAgent>::new()
        .given([placed(shop())])
        .when(PlaceAgent::new(PlacementStreamId::new(other_tenant(), agent()), labs()))
        .then_error(PlaceAgentError::IdentityMismatch {
            agent: agent().to_string(),
        });
}

#[test]
fn move_changes_current_project() {
    TestCase::<MoveAgent>::new()
        .given([placed(shop())])
        .when(move_to(shop(), labs()))
        .then([moved(shop(), labs())]);
}

#[test]
fn move_before_place_is_refused() {
    TestCase::<MoveAgent>::new()
        .given_no_history()
        .when(move_to(shop(), labs()))
        .then_error(MoveAgentError::NotPlaced {
            agent: agent().to_string(),
        });
}

#[test]
fn move_with_wrong_source_is_refused() {
    TestCase::<MoveAgent>::new()
        .given([placed(shop())])
        .when(move_to(labs(), shop()))
        .then_error(MoveAgentError::SourceMismatch {
            agent: agent().to_string(),
        });
}

#[test]
fn move_to_the_current_project_confirms_without_an_event() {
    let state = replay(&[placed(shop())]).unwrap();
    let decision = MoveAgent::decide_placement(&state, &move_to(shop(), shop())).unwrap();
    assert!(decision.is_confirm());
}

#[test]
fn move_refuses_foreign_agent_identity() {
    TestCase::<MoveAgent>::new()
        .given([placed(shop())])
        .when(MoveAgent::new(
            PlacementStreamId::new(tenant(), other_agent()),
            shop(),
            labs(),
        ))
        .then_error(MoveAgentError::IdentityMismatch {
            agent: other_agent().to_string(),
        });
}

#[test]
fn remove_clears_current_project() {
    TestCase::<RemoveAgent>::new()
        .given([placed(shop())])
        .when(remove(shop()))
        .then([removed(shop())]);
}

#[test]
fn remove_before_place_confirms_without_an_event() {
    let state = AgentPlacementStateView::default();
    let decision = RemoveAgent::decide_placement(&state, &remove(shop())).unwrap();
    assert!(decision.is_confirm());
}

#[test]
fn remove_after_remove_confirms_without_an_event() {
    let state = replay(&[placed(shop()), removed(shop())]).unwrap();
    let decision = RemoveAgent::decide_placement(&state, &remove(shop())).unwrap();
    assert!(decision.is_confirm());
}

#[test]
fn remove_with_wrong_source_is_refused() {
    TestCase::<RemoveAgent>::new()
        .given([placed(shop())])
        .when(remove(labs()))
        .then_error(RemoveAgentError::SourceMismatch {
            agent: agent().to_string(),
        });
}

#[test]
fn replayed_history_keeps_current_project_and_clears_on_remove() {
    let after_place = replay(&[placed(shop())]).unwrap();
    assert!(after_place.is_placed());
    assert_eq!(after_place.project_id(), Some(shop()));
    assert_eq!(after_place.tenant(), Some(tenant()));
    assert_eq!(after_place.agent_id(), Some(agent()));

    let after_move = replay(&[placed(shop()), moved(shop(), labs())]).unwrap();
    assert_eq!(after_move.project_id(), Some(labs()));

    let after_remove = replay(&[placed(shop()), moved(shop(), labs()), removed(labs())]).unwrap();
    assert!(!after_remove.is_placed());
    assert_eq!(after_remove.project_id(), None);
    assert_eq!(after_remove.agent_id(), None);
}

#[test]
fn replay_rejects_move_without_place() {
    assert_eq!(replay(&[moved(shop(), labs())]).err(), Some(EvolveError::NotPlaced));
}

#[test]
fn replay_rejects_place_while_already_placed() {
    assert_eq!(
        replay(&[placed(shop()), placed(labs())]).err(),
        Some(EvolveError::AlreadyPlaced)
    );
}

#[test]
fn replay_rejects_move_from_the_wrong_project() {
    assert_eq!(
        replay(&[placed(shop()), moved(labs(), shop())]).err(),
        Some(EvolveError::SourceMismatch)
    );
}

#[test]
fn replay_rejects_same_project_move() {
    let same = wrap(v1alpha1::AgentMoved {
        tenant: tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        source_project_id: shop().to_proto().into(),
        project_id: shop().to_proto().into(),
    });
    assert_eq!(replay(&[placed(shop()), same]).err(), Some(EvolveError::SameProject));
}

#[test]
fn replay_rejects_foreign_tenant_on_move() {
    let foreign = wrap(v1alpha1::AgentMoved {
        tenant: other_tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        source_project_id: shop().to_proto().into(),
        project_id: labs().to_proto().into(),
    });
    assert_eq!(
        replay(&[placed(shop()), foreign]).err(),
        Some(EvolveError::IdentityMismatch)
    );
}

#[test]
fn replay_rejects_foreign_agent_on_remove() {
    let foreign = wrap(v1alpha1::AgentRemoved {
        tenant: tenant().to_proto().into(),
        agent_id: other_agent().to_proto().into(),
        source_project_id: shop().to_proto().into(),
    });
    assert_eq!(
        replay(&[placed(shop()), foreign]).err(),
        Some(EvolveError::IdentityMismatch)
    );
}

#[test]
fn genesis_parent_is_not_modeled_as_placement_evidence() {
    let state = AgentPlacementStateView::default();
    assert!(!state.is_placed());
    assert_eq!(
        MoveAgent::decide_placement(&state, &move_to(shop(), labs())).unwrap_err(),
        MoveAgentError::NotPlaced {
            agent: agent().to_string(),
        }
    );
}

#[test]
fn ids_are_exact() {
    assert!(TenantId::parse("").is_err());
    assert!(TenantId::parse(" a").is_err());
    assert!(TenantId::parse("a".repeat(129)).is_err());
    assert!(TenantId::parse("a\nb").is_err());
    assert!(TenantId::parse("a*b").is_err());
    assert!(TenantId::parse("a>b").is_err());
}

#[test]
fn stream_subject_tokens_are_hex_pairs() {
    let id = stream();
    assert_eq!(
        id.subject_token(),
        format!(
            "{}.{}",
            PlacementStreamId::hex_token("tenant_demo"),
            PlacementStreamId::hex_token("agent_sol")
        )
    );
}

#[test]
fn reason_codes_match_fault_catalog() {
    assert_eq!(
        PlaceAgentError::AlreadyPlaced {
            agent: agent().to_string()
        }
        .reason_code(),
        "AGENT_ALREADY_PLACED"
    );
    assert_eq!(
        MoveAgentError::SourceMismatch {
            agent: agent().to_string()
        }
        .reason_code(),
        "AGENT_PLACEMENT_SOURCE_MISMATCH"
    );
    assert_eq!(AGENT_PLACEMENT_ERROR_DOMAIN, "hierarchy.agent_placements");
}

#[test]
fn malformed_ids_cannot_become_missing_placement_on_replay() {
    for (tenant_value, agent_value, project_value) in [
        ("*", "agent", "project"),
        ("tenant", " agent", "project"),
        ("tenant", "agent", ""),
    ] {
        let event = wrap(v1alpha1::AgentPlaced {
            tenant: trogonai_proto::hierarchy_agent_placements::hierarchy_v1alpha1::NodeId {
                value: tenant_value.into(),
            }
            .into(),
            agent_id: trogonai_proto::hierarchy_agent_placements::agents_v1alpha1::AgentId {
                value: agent_value.into(),
            }
            .into(),
            project_id: trogonai_proto::hierarchy_agent_placements::projects_v1alpha1::ProjectId {
                value: project_value.into(),
            }
            .into(),
        });
        assert!(replay(&[event]).is_err());
    }
    let event = wrap(v1alpha1::AgentMoved {
        tenant: tenant().to_proto().into(),
        agent_id: agent().to_proto().into(),
        source_project_id: shop().to_proto().into(),
        project_id: trogonai_proto::hierarchy_agent_placements::projects_v1alpha1::ProjectId { value: "é".repeat(65) }
            .into(),
    });
    assert!(replay(&[placed(shop()), event]).is_err());
}
