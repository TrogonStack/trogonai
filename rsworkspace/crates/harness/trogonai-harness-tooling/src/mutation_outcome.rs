//! What a settled change to a file may then do, and who is left to ask.
//!
//! [`crate::mutation_admission`] settles everything the rules alone settle.
//! What is left is the unattended half: a session running with nobody watching
//! either lets an ordinary write through, or puts it to a reviewer, and only
//! what neither covers is still something a person has to answer.
//!
//! The reviewer's answer is never widened past the change it was given. The
//! authorization handed to the reviewer is the one that comes back admitted, so
//! an allow cannot end up covering a different write than the one described.

use trogonai_harness_contracts::{DenialReason, PermissionMode};
use trogonai_harness_permissions::classification::{
    Action, FileMutationAction, Preimage, ProvenBindings, ReviewRequest, ReviewTurnContext,
};
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_types::ToolCall;

use crate::auto_review::{
    file_mutation_permission_targets, may_bypass_auto_review, may_use_auto_review, targets_contain_configured_ask,
};
use crate::command_admission::{
    HumanApprovalProvenance, PermissionOutcome, PermissionRequirement, ToolExecutionAuthority,
};
use crate::mutation::FileExecutionAuthorization;
use crate::mutation_admission::FileMutationPreflight;
use crate::resolved_admission::ResolvedAdmission;
use crate::review_request::ReviewSubject;

/// How far a change to a file got before a person is the only one left.
#[derive(Debug)]
pub enum FileMutationVerdict<'c> {
    /// Nobody has to be asked; this is what the change may do.
    Settled(PermissionOutcome<'c>),
    /// A person has to answer, and this is what they answer about.
    Prompt(FileExecutionAuthorization<'c>),
}

/// The change, admitted as itself.
fn admitted<'c>(authorization: FileExecutionAuthorization<'c>) -> PermissionOutcome<'c> {
    PermissionOutcome::admitted(ToolExecutionAuthority::FileMutation(Box::new(authorization)))
}

/// What is left to decide about a change the rules did not settle.
#[expect(
    clippy::expect_used,
    reason = "a change a reviewer may be asked about is prepared or retained"
)]
pub async fn settle_file_mutation<'c>(
    preflight: FileMutationPreflight<'c>,
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    review_turn: Option<ReviewTurnContext<'_>>,
) -> FileMutationVerdict<'c> {
    let authorization = match preflight {
        FileMutationPreflight::Denied(rule) => {
            return FileMutationVerdict::Settled(PermissionOutcome::refused_by_rule(rule));
        }
        FileMutationPreflight::Allowed(authorization) => {
            return FileMutationVerdict::Settled(admitted(authorization));
        }
        FileMutationPreflight::Prompt(authorization) | FileMutationPreflight::PermissionRequired(authorization) => {
            authorization
        }
    };

    if admission.mode != PermissionMode::Auto {
        return FileMutationVerdict::Prompt(authorization);
    }
    if may_bypass_auto_review(admission.scope, &authorization) {
        return FileMutationVerdict::Settled(admitted(authorization));
    }
    if !may_use_auto_review(&authorization) {
        return FileMutationVerdict::Prompt(authorization);
    }
    let Some(review_turn) = admission.review.turn_for(review_turn) else {
        return FileMutationVerdict::Settled(admission.review.unavailable(call));
    };

    // The review outlives the action that borrows it.
    let review;
    let action = if let Some(prepared) = authorization.prepared() {
        ReviewSubject::FileMutation
            .action(call, Some(prepared))
            .expect("a change a reviewer may be asked about is already prepared")
    } else {
        // A change the host staged is known by the preview the host made of it;
        // the guest never held the file. A preview that left anything out is
        // not something a reviewer can judge, so a person is asked instead.
        let retained = authorization
            .retained()
            .expect("a change a reviewer may be asked about is prepared or retained");
        let preview = retained.0.preview();
        let Some(from_preview) = trogonai_harness_text::FileReview::from_preview(preview) else {
            return FileMutationVerdict::Prompt(authorization);
        };
        review = from_preview;
        Action::FileMutation(FileMutationAction {
            tool_name: &call.name,
            display_path: preview.path().as_str(),
            preimage: if retained.0.before_hash().is_some() {
                Preimage::Present
            } else {
                Preimage::Absent
            },
            review: &review,
        })
    };
    let targets = file_mutation_permission_targets(authorization.policy_targets());
    let request = ReviewRequest {
        review_turn,
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets,
        action,
    };
    let judged = admission
        .review
        .allowing(call, &request, &admission.judgement.context.cancel)
        .await;
    // A reviewer that did not allow the change, by its verdict or by giving
    // none, leaves it for a person rather than refusing it outright.
    match judged {
        Err(_) => FileMutationVerdict::Prompt(authorization),
        Ok(verdict) => FileMutationVerdict::Settled(PermissionOutcome::Admitted {
            authority: ToolExecutionAuthority::FileMutation(Box::new(authorization)),
            human_approval: HumanApprovalProvenance::None,
            feedback: None,
            auto_review: Some(verdict),
        }),
    }
}

/// What a change nobody can be asked about is refused as.
#[must_use]
pub fn file_mutation_outcome<'c>(verdict: FileMutationVerdict<'c>) -> PermissionOutcome<'c> {
    match verdict {
        FileMutationVerdict::Settled(outcome) => outcome,
        FileMutationVerdict::Prompt(authorization) => PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(if targets_contain_configured_ask(authorization.policy_targets()) {
                PermissionRequirement::ConfiguredRule
            } else {
                PermissionRequirement::ApprovalRequired
            }),
            tool_failure: None,
            feedback: None,
            auto_review: None,
            rule: None,
        },
    }
}

/// What a prepared change may do, all the way down.
pub async fn prepared_file_mutation_outcome<'c>(
    preflight: FileMutationPreflight<'c>,
    admission: &ResolvedAdmission<'_>,
    call: &ToolCall,
    review_turn: Option<ReviewTurnContext<'_>>,
) -> PermissionOutcome<'c> {
    file_mutation_outcome(settle_file_mutation(preflight, admission, call, review_turn).await)
}
