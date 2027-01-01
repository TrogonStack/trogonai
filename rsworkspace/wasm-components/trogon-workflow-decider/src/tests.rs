//! Host-side unit tests for the workflow decision component.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::disallowed_methods,
    reason = "tests call the decider and panic on expectation failures by design"
)]

use trogon_workflow_domain::{AdvanceWorkflow, NodeKind, WorkflowState};

#[test]
fn the_workflow_domain_decider_is_wired() {
    let state = WorkflowState::default();
    let command = AdvanceWorkflow::Enter {
        node: NodeKind::Step {
            id: "draft".into(),
            agent: "writer".into(),
            prompt: "draft it".into(),
            model: None,
            effort: None,
        },
    };
    let decision = trogon_decider_testing::evaluate_decision::<AdvanceWorkflow>(state, &command);
    assert!(
        decision.is_ok(),
        "the workflow decider is callable through the shared contract"
    );
}
