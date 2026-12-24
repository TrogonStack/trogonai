//! What a turn remembers about automatic review denials.

use sha2::{Digest, Sha256};
use trogonai_harness_contracts::failure::ToolPermissionDenialReason;
#[cfg(test)]
use trogonai_harness_types::ToolCallId;
#[cfg(test)]
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::ToolCall;

use crate::classification::{Decision, Rationale, Risk, Verdict};
use crate::review_response::InvalidReason;

mod constants;
pub use constants::{MAX_TURN_REVIEW_HOLDS, MAX_TURN_UNAVAILABLE_ATTEMPTS};

/// A stable identity for one permission action within a turn.
pub type PermissionActionId = [u8; 32];

/// What one cached review hold carries.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CachedHoldDetail {
    Caution { risk: Risk, rationale: String },
    EvidenceIncomplete,
}

/// One exact action whose review outcome is remembered for the rest of the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedReviewHold {
    exact_id: PermissionActionId,
    detail: CachedHoldDetail,
}

/// What a remembered review denial hands back to a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedReviewOutcome {
    /// Which review denial this is.
    pub denial: ToolPermissionDenialReason,
    /// The automatic review behind a caution hold, when one produced it.
    pub auto_review: Option<Verdict>,
}

/// What the turn decided to remember about one review-related refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewHoldSource {
    /// Which review denial this is.
    pub denial: ToolPermissionDenialReason,
    /// The automatic review behind the refusal, when one produced it.
    pub auto_review: Option<Verdict>,
    /// Why review was unavailable, when that is the denial.
    pub auto_review_failure: Option<InvalidReason>,
}

/// Exact actions a turn has already sent to automatic review.
#[derive(Debug, Default)]
pub struct TurnReviewCache {
    holds: Vec<CachedReviewHold>,
    unavailable_attempts: Vec<PermissionActionId>,
    unavailable_budget_exhausted: bool,
}

/// Hashes a tool name and arguments into one permission action identity.
#[must_use]
pub fn permission_action_id(call: &ToolCall) -> PermissionActionId {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.permission-action.v1\x00");
    hash.update(call.name.as_str().as_bytes());
    hash.update(b"\x00");
    hash.update(call.arguments_json.as_bytes());
    hash.finalize().into()
}

impl TurnReviewCache {
    /// A turn that has not remembered any review outcomes yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a review-related refusal for a tool call.
    pub fn remember(&mut self, call: &ToolCall, source: ReviewHoldSource) {
        match source.denial {
            ToolPermissionDenialReason::ReviewCaution | ToolPermissionDenialReason::ReviewEvidenceIncomplete => {}
            ToolPermissionDenialReason::ReviewUnavailable => {
                if source.auto_review_failure.is_none() {
                    return;
                }
                if self.unavailable_budget_exhausted {
                    return;
                }
                let exact_id = permission_action_id(call);
                if self.unavailable_attempts.iter().any(|entry| entry == &exact_id) {
                    return;
                }
                if self.unavailable_attempts.len() == MAX_TURN_UNAVAILABLE_ATTEMPTS {
                    return;
                }
                self.unavailable_attempts.push(exact_id);
                self.unavailable_budget_exhausted = self.unavailable_attempts.len() == MAX_TURN_UNAVAILABLE_ATTEMPTS;
                return;
            }
            ToolPermissionDenialReason::UserDenied
            | ToolPermissionDenialReason::AutoDenied
            | ToolPermissionDenialReason::PolicyDenied
            | ToolPermissionDenialReason::PermissionRequired => return,
        }

        let exact_id = permission_action_id(call);
        if self.holds.iter().any(|entry| entry.exact_id == exact_id) {
            return;
        }
        if self.holds.len() == MAX_TURN_REVIEW_HOLDS {
            return;
        }

        match source.denial {
            ToolPermissionDenialReason::ReviewCaution => {
                let Some(review) = source.auto_review else {
                    return;
                };
                if review.decision != Decision::Caution {
                    return;
                }
                self.holds.push(CachedReviewHold {
                    exact_id,
                    detail: CachedHoldDetail::Caution {
                        risk: review.risk,
                        rationale: review.rationale.as_str().to_owned(),
                    },
                });
            }
            ToolPermissionDenialReason::ReviewEvidenceIncomplete => {
                self.holds.push(CachedReviewHold {
                    exact_id,
                    detail: CachedHoldDetail::EvidenceIncomplete,
                });
            }
            ToolPermissionDenialReason::ReviewUnavailable
            | ToolPermissionDenialReason::UserDenied
            | ToolPermissionDenialReason::AutoDenied
            | ToolPermissionDenialReason::PolicyDenied
            | ToolPermissionDenialReason::PermissionRequired => {}
        }
    }

    /// Whether this exact action may spend another unavailable-review attempt.
    #[must_use]
    pub fn review_attempt_available(&self, call: &ToolCall) -> bool {
        if self.unavailable_budget_exhausted {
            return false;
        }
        let exact_id = permission_action_id(call);
        !self.unavailable_attempts.iter().any(|entry| entry == &exact_id)
    }

    /// The remembered review denial for this exact action, when one exists.
    #[must_use]
    pub fn cached(&self, call: &ToolCall) -> Option<CachedReviewOutcome> {
        let exact_id = permission_action_id(call);
        self.holds.iter().find_map(|entry| {
            if entry.exact_id != exact_id {
                return None;
            }
            Some(match &entry.detail {
                CachedHoldDetail::Caution { risk, rationale } => CachedReviewOutcome {
                    denial: ToolPermissionDenialReason::ReviewCaution,
                    auto_review: Some(Verdict {
                        risk: *risk,
                        decision: Decision::Caution,
                        rationale: Rationale::parse(rationale)
                            .expect("a stored caution rationale was validated on entry"),
                    }),
                },
                CachedHoldDetail::EvidenceIncomplete => CachedReviewOutcome {
                    denial: ToolPermissionDenialReason::ReviewEvidenceIncomplete,
                    auto_review: None,
                },
            })
        })
    }

    /// How many review holds are retained, for tests that pin the bound.
    #[must_use]
    pub fn hold_count(&self) -> usize {
        self.holds.len()
    }

    /// How many unavailable attempts are recorded, for tests that pin the bound.
    #[must_use]
    pub fn unavailable_attempt_count(&self) -> usize {
        self.unavailable_attempts.len()
    }
}

#[cfg(test)]
fn shell_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a test id"),
        const { ToolName::from_static("shell") },
        arguments_json.to_owned(),
    )
}

#[cfg(test)]
fn caution_verdict(risk: Risk, rationale: &str) -> Verdict {
    Verdict {
        risk,
        decision: Decision::Caution,
        rationale: Rationale::parse(rationale).expect("a test rationale"),
    }
}

#[cfg(test)]
mod tests;
