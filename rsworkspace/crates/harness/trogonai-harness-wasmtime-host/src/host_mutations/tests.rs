//! Unit tests.

use super::*;

#[test]
fn a_reviewer_approval_needs_a_bounded_reason() {
    let review = |rationale: String| {
        wit::Approval::Reviewer(wit::Review {
            risk: wit::ReviewRisk::Low,
            rationale,
        })
    };
    assert!(matches!(
        approver_from_wit(review(String::new())),
        Err(ToolError::InvalidRequest)
    ));
    assert!(matches!(
        approver_from_wit(review("x".repeat(trogonai_harness_contracts::MAX_RATIONALE_BYTES + 1))),
        Err(ToolError::InvalidRequest)
    ));
    assert_eq!(
        approver_from_wit(review("writes inside the workspace".to_owned())).unwrap(),
        MutationApprover::Reviewer {
            risk: Risk::Low,
            rationale: Rationale::parse("writes inside the workspace").unwrap(),
        }
    );
    assert_eq!(approver_from_wit(wit::Approval::Rule).unwrap(), MutationApprover::Rule);
}

#[test]
fn every_refusal_keeps_its_wire_spelling_through_the_shared_service() {
    for error in [
        ToolError::Unavailable,
        ToolError::InvalidRequest,
        ToolError::Denied,
        ToolError::Cancelled,
        ToolError::Deadline,
        ToolError::Failed,
    ] {
        assert_eq!(tool_error(staged_error(error)), error);
    }
}
