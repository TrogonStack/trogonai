use trogonai_harness_contracts::{PermissionMode, ToolRisk};
use trogonai_harness_types::ToolName;

use super::{ApprovalContext, ApprovalDecisionPolicy, ApprovalOrigin, ApprovalPolicyDecision};

struct Defaults;

impl ApprovalDecisionPolicy for Defaults {}

struct Inspect;

impl ApprovalDecisionPolicy for Inspect {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.tool_risk == Some(ToolRisk::Irreversible)
            && context.origin == ApprovalOrigin::RememberedDecision
            && !context.revalidated
        {
            ApprovalPolicyDecision::Revalidate
        } else {
            ApprovalPolicyDecision::Accept
        }
    }
}

#[test]
fn the_default_policy_accepts_an_admitted_decision() {
    let tool = ToolName::new("write_file").expect("a tool name");
    let context = ApprovalContext {
        tool_name: &tool,
        tool_risk: Some(ToolRisk::Irreversible),
        origin: ApprovalOrigin::RememberedDecision,
        mode: PermissionMode::Auto,
        review: None,
        revalidated: false,
    };

    assert_eq!(Defaults.decide(&context), ApprovalPolicyDecision::Accept);
}

#[test]
fn a_policy_sees_risk_origin_mode_and_revalidation_state() {
    let tool = ToolName::new("write_file").expect("a tool name");
    let mut context = ApprovalContext {
        tool_name: &tool,
        tool_risk: Some(ToolRisk::Irreversible),
        origin: ApprovalOrigin::RememberedDecision,
        mode: PermissionMode::Auto,
        review: None,
        revalidated: false,
    };

    assert_eq!(Inspect.decide(&context), ApprovalPolicyDecision::Revalidate);
    context.revalidated = true;
    assert_eq!(Inspect.decide(&context), ApprovalPolicyDecision::Accept);
}
