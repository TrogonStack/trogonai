use trogonai_harness_types::SessionId;

use super::{FailureCode, ParentEdge, TargetAuthorizationDecision, target_authorization_decision, validate_ancestry};

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn edge(child_id: &str, parent_id: Option<&str>) -> ParentEdge {
    ParentEdge {
        child_id: session(child_id),
        parent_id: parent_id.map(session),
    }
}

#[test]
fn target_authorization_distinguishes_incomplete_graphs_from_detached_targets() {
    let incomplete = [edge("target", Some("new-parent"))];
    assert_eq!(
        target_authorization_decision(&incomplete, &session("target"), &session("actor"), &session("root")),
        TargetAuthorizationDecision::GraphChanged
    );

    let attached = [
        edge("target", Some("new-parent")),
        edge("new-parent", Some("actor")),
        edge("actor", Some("root")),
        edge("root", None),
    ];
    assert_eq!(
        target_authorization_decision(&attached, &session("target"), &session("actor"), &session("root")),
        TargetAuthorizationDecision::Authorized
    );

    let detached = [edge("target", None)];
    assert_eq!(
        target_authorization_decision(&detached, &session("target"), &session("actor"), &session("root")),
        TargetAuthorizationDecision::Unauthorized
    );
}

#[test]
fn ancestry_accepts_trees_and_rejects_cycles_and_stale_read_sets() {
    let edges = [
        edge("child-a", Some("child-b")),
        edge("child-b", None),
        edge("new-child", None),
    ];

    assert_eq!(
        validate_ancestry(&edges, &session("new-child"), &session("child-a")),
        None
    );
    assert_eq!(
        validate_ancestry(&edges, &session("child-b"), &session("child-a")),
        Some(FailureCode::RelationshipCycle)
    );
    assert_eq!(
        validate_ancestry(&edges, &session("new-child"), &session("missing-parent")),
        Some(FailureCode::GraphChanged)
    );
}
