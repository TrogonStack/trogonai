use trogonai_harness_contracts::{MutationApprover, Rationale, Risk};
use trogonai_harness_permissions::classification::{Decision, Verdict};

use super::HumanApprovalProvenance;

fn verdict(decision: Decision) -> Verdict {
    Verdict {
        risk: Risk::Medium,
        decision,
        rationale: Rationale::parse("edits a file inside the workspace").expect("rationale"),
    }
}

#[test]
fn a_persons_answer_is_who_approved_even_beside_a_verdict() {
    assert_eq!(
        HumanApprovalProvenance::Once.mutation_approver(Some(verdict(Decision::Caution))),
        MutationApprover::PersonOnce
    );
    assert_eq!(
        HumanApprovalProvenance::Always.mutation_approver(None),
        MutationApprover::PersonAlways
    );
}

#[test]
fn a_clear_verdict_with_no_person_is_the_reviewers_approval() {
    assert_eq!(
        HumanApprovalProvenance::None.mutation_approver(Some(verdict(Decision::Clear))),
        MutationApprover::Reviewer {
            risk: Risk::Medium,
            rationale: Rationale::parse("edits a file inside the workspace").expect("rationale"),
        }
    );
}

#[test]
fn nobody_asked_is_a_rule_never_a_person_or_a_cautious_reviewer() {
    assert_eq!(
        HumanApprovalProvenance::None.mutation_approver(None),
        MutationApprover::Rule
    );
    assert_eq!(
        HumanApprovalProvenance::None.mutation_approver(Some(verdict(Decision::Caution))),
        MutationApprover::Rule
    );
}
