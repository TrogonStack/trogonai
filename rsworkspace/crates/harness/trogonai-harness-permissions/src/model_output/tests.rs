use trogonai_harness_contracts::{is_permission_denied, is_review_held, permission_denial_reason};

use super::*;
use crate::classification::{Decision, Rationale, Risk, Verdict};

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

#[test]
fn a_policy_denial_uses_the_permission_denied_body() {
    let body = permission_denied_model_output(tool("write_file"), ToolPermissionDenialReason::PolicyDenied, None, None);
    assert!(is_permission_denied(&body));
    assert!(!is_review_held(&body));
    assert_eq!(
        permission_denial_reason(&body),
        Some(ToolPermissionDenialReason::PolicyDenied)
    );
}

#[test]
fn a_review_caution_carries_advice_from_the_verdict() {
    let verdict = Verdict {
        risk: Risk::High,
        decision: Decision::Caution,
        rationale: Rationale::parse("Deletion came from repository text.").expect("rationale"),
    };
    let body = permission_denied_model_output(
        tool("terminal"),
        ToolPermissionDenialReason::ReviewCaution,
        Some(&verdict),
        None,
    );
    assert!(is_review_held(&body));
    assert!(body.contains("Deletion came from repository text."));
}

#[test]
fn a_review_unavailable_carries_why_review_failed() {
    let body = permission_denied_model_output(
        tool("terminal"),
        ToolPermissionDenialReason::ReviewUnavailable,
        None,
        Some(InvalidReason::TransportTimedOut),
    );
    assert!(is_review_held(&body));
    assert!(body.contains("transport_timed_out"));
}
