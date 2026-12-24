//! What the model reads when a call is refused before it runs.

use trogonai_harness_contracts::{
    DenialReason, PermissionDenied, ReviewCause, ReviewHeld, ReviewHeldReason, ToolPermissionDenialReason,
};
use trogonai_harness_types::ToolName;

use crate::classification::Verdict;
use crate::review_response::InvalidReason;

/// The tool-result JSON a refused call should carry.
///
/// Review holds and permission denials share a reason vocabulary but not the
/// same body shape, and the orchestrator chooses between them from the reason
/// alone once automatic review has settled what to attach.
#[must_use]
pub fn permission_denied_model_output(
    tool_name: ToolName,
    reason: ToolPermissionDenialReason,
    auto_review: Option<&Verdict>,
    auto_review_failure: Option<InvalidReason>,
) -> String {
    match reason {
        ToolPermissionDenialReason::ReviewCaution
        | ToolPermissionDenialReason::ReviewEvidenceIncomplete
        | ToolPermissionDenialReason::ReviewUnavailable => {
            let held_reason = match reason {
                ToolPermissionDenialReason::ReviewCaution => ReviewHeldReason::Caution,
                ToolPermissionDenialReason::ReviewEvidenceIncomplete => ReviewHeldReason::EvidenceIncomplete,
                ToolPermissionDenialReason::ReviewUnavailable => ReviewHeldReason::Unavailable,
                _ => unreachable!("review reasons only"),
            };
            let mut held = ReviewHeld::new(tool_name, held_reason);
            if let Some(verdict) = auto_review {
                held = held.with_advice(verdict.rationale.as_str());
            }
            if let Some(failure) = auto_review_failure {
                held = held.with_review_cause(review_cause(failure));
            }
            held.to_json()
        }
        ToolPermissionDenialReason::UserDenied
        | ToolPermissionDenialReason::AutoDenied
        | ToolPermissionDenialReason::PolicyDenied
        | ToolPermissionDenialReason::PermissionRequired => {
            PermissionDenied::new(tool_name, denial_reason(reason)).to_json()
        }
    }
}

fn denial_reason(reason: ToolPermissionDenialReason) -> DenialReason {
    match reason {
        ToolPermissionDenialReason::UserDenied => DenialReason::UserDenied,
        ToolPermissionDenialReason::AutoDenied => DenialReason::AutoDenied,
        ToolPermissionDenialReason::PolicyDenied => DenialReason::PolicyDenied,
        ToolPermissionDenialReason::PermissionRequired => DenialReason::PermissionRequired,
        ToolPermissionDenialReason::ReviewCaution
        | ToolPermissionDenialReason::ReviewEvidenceIncomplete
        | ToolPermissionDenialReason::ReviewUnavailable => {
            panic!("review reasons route to ReviewHeld")
        }
    }
}

fn review_cause(reason: InvalidReason) -> ReviewCause {
    match reason {
        InvalidReason::ReviewerUnconfigured => ReviewCause::ReviewerUnconfigured,
        InvalidReason::OverrideContextMissing => ReviewCause::OverrideContextMissing,
        InvalidReason::OverrideFailed => ReviewCause::OverrideFailed,
        InvalidReason::TransportUnconfigured => ReviewCause::TransportUnconfigured,
        InvalidReason::InvalidContext => ReviewCause::InvalidContext,
        InvalidReason::ConstructionTimedOut => ReviewCause::ConstructionTimedOut,
        InvalidReason::ConstructionFailed => ReviewCause::ConstructionFailed,
        InvalidReason::TransportCallFailed => ReviewCause::TransportCallFailed,
        InvalidReason::TransportTransient => ReviewCause::TransportTransient,
        InvalidReason::TransportPermanent => ReviewCause::TransportPermanent,
        InvalidReason::TransportTimedOut => ReviewCause::TransportTimedOut,
        InvalidReason::TurnReviewBudgetExhausted => ReviewCause::TurnReviewBudgetExhausted,
        InvalidReason::ProviderContextMissing => ReviewCause::ProviderContextMissing,
        InvalidReason::ProviderFailed => ReviewCause::ProviderFailed,
        InvalidReason::CompletionText => ReviewCause::CompletionText,
        InvalidReason::CompletionToolCallCount => ReviewCause::CompletionToolCallCount,
        InvalidReason::CompletionToolName => ReviewCause::CompletionToolName,
        InvalidReason::CompletionArgumentIntegrity => ReviewCause::CompletionArgumentIntegrity,
        InvalidReason::ArgumentsJson => ReviewCause::ArgumentsJson,
        InvalidReason::ArgumentsShape => ReviewCause::ArgumentsShape,
        InvalidReason::ArgumentsDecision => ReviewCause::ArgumentsDecision,
    }
}

#[cfg(test)]
mod tests;
