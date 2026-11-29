//! The one question on screen, and everything shown beside it.
//!
//! Consistency is the whole job. A review computed for one request must not be
//! drawn beside the next one, so a review is remembered together with the id of
//! the request it was computed for and disowned the moment that changes. The
//! reference does this with a raw pointer and an id compared on every read; the
//! id comparison is kept, because a borrow that outlives its request is exactly
//! what it catches and lifetimes alone do not.

use trogonai_harness_host::Tracer;
use trogonai_harness_text::FileReview;

use crate::amendment::AmendedChoice;
use crate::approval::{AmendmentPolicy, ApprovalDecision, OfferedAnswers};
use crate::request::PermissionRequest;
use crate::session_state::ConfirmedRuleEvent;

/// Why a request cannot stand in for a rule-management confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RuleManagementRefusedError {
    /// The request offers a remembered answer, so it is asking to run something
    /// rather than confirming a rule.
    #[error("a rule management prompt only confirms")]
    NotConfirmationOnly,
    /// The request is about a file change, which is not what a rule prompt
    /// confirms.
    #[error("a rule management prompt is not about a file")]
    AboutAFile,
}

/// The former name of [`RuleManagementRefusedError`].
pub type RuleManagementRefused = RuleManagementRefusedError;

/// The question, the keyboard state and the diff, as one consistent read.
///
/// Here it is what says that these three values belong to each other: a caller holding one
/// cannot mutate the prompt while it does.
#[derive(Debug, Clone, Copy)]
pub struct Projection<'p, 'r> {
    request: &'p PermissionRequest,
    decision: &'p ApprovalDecision,
    review: Option<&'r FileReview<'r>>,
}

impl<'p, 'r> Projection<'p, 'r> {
    /// What is being asked.
    #[must_use]
    pub const fn request(&self) -> &'p PermissionRequest {
        self.request
    }

    /// Which answer is highlighted and what has been typed onto it.
    #[must_use]
    pub const fn decision(&self) -> &'p ApprovalDecision {
        self.decision
    }

    /// The diff to draw beside the question, if there is one for it.
    #[must_use]
    pub const fn review(&self) -> Option<&'r FileReview<'r>> {
        self.review
    }

    /// Whether the highlighted answer takes a note.
    #[must_use]
    pub fn can_amend_selected(&self) -> bool {
        self.decision.can_amend(policy_for(Some(self.request)))
    }

    /// The note typed onto one of the answers.
    #[must_use]
    pub fn note_for(&self, choice: AmendedChoice) -> &'p str {
        self.decision.amendment().draft(choice).text()
    }

    /// Where the cursor sits in the note typed onto one of the answers.
    #[must_use]
    pub fn cursor_for(&self, choice: AmendedChoice) -> usize {
        self.decision.amendment().draft(choice).cursor()
    }
}

/// The prompt somebody is looking at, or nothing if nothing is being asked.
///
/// `'r` is how long the diff being shown lives. The prompt borrows it rather
/// than owning it, because the change was computed to answer this question and
/// whoever computed it outlives the answer.
#[derive(Debug, Clone, Default)]
pub struct ApprovalPrompt<'r> {
    request: Option<PermissionRequest>,
    decision: ApprovalDecision,
    review: Option<&'r FileReview<'r>>,
    review_request_id: u64,
    rule_management: Option<ConfirmedRuleEvent>,
}

impl<'r> ApprovalPrompt<'r> {
    /// A prompt with nothing on it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether something is being asked.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.request.is_some()
    }

    /// What is being asked, if anything.
    #[must_use]
    pub const fn request(&self) -> Option<&PermissionRequest> {
        self.request.as_ref()
    }

    /// Which answer is highlighted and what has been typed onto it.
    #[must_use]
    pub const fn decision(&self) -> &ApprovalDecision {
        &self.decision
    }

    /// The same, to drive with a keystroke.
    pub const fn decision_mut(&mut self) -> &mut ApprovalDecision {
        &mut self.decision
    }

    /// The rule this prompt is confirming, if that is what it is doing.
    #[must_use]
    pub const fn rule_management(&self) -> Option<&ConfirmedRuleEvent> {
        self.rule_management.as_ref()
    }

    /// Whether the request being answered takes a note, and whether there is one.
    #[must_use]
    pub fn amendment_policy(&self) -> AmendmentPolicy {
        policy_for(self.request.as_ref())
    }

    /// Whether the highlighted answer takes a note.
    #[must_use]
    pub fn can_amend_selected(&self) -> bool {
        self.decision.can_amend(self.amendment_policy())
    }

    /// The question and everything shown beside it, as one read.
    #[must_use]
    pub fn projection(&self) -> Option<Projection<'_, 'r>> {
        Some(Projection {
            request: self.request.as_ref()?,
            decision: &self.decision,
            review: self.current_review(),
        })
    }

    /// The diff computed for the request currently up, if there is one.
    ///
    /// A review left over from a previous request is not returned even though it
    /// is still held, which is what the stored id is for.
    #[must_use]
    pub fn current_review(&self) -> Option<&'r FileReview<'r>> {
        let request = self.request.as_ref()?;
        if request.file().is_none() || self.review_request_id != request.id() {
            return None;
        }
        self.review
    }

    /// Puts a question up, replaces the one up, or takes it down.
    ///
    /// Answers whether anything changed, so a caller redraws only when it did.
    /// Asking the same question again is not a change: the note somebody is part
    /// way through typing survives it.
    pub fn sync_request(&mut self, tracer: &Tracer, request: Option<PermissionRequest>) -> bool {
        let Some(request) = request else {
            if self.request.is_none() {
                return false;
            }
            self.clear_with_reason(tracer, "request_cleared");
            return true;
        };

        if self.request.as_ref() == Some(&request) {
            return false;
        }
        let reason = if self.request.is_some() {
            "request_replaced"
        } else {
            "request_started"
        };
        self.clear_with_reason(tracer, reason);
        self.decision.set_offered(offered_for(&request));
        self.request = Some(request);
        true
    }

    /// Puts up a confirmation of a rule the person is about to write.
    ///
    /// Refused rather than adapted when the request does not describe one, so a
    /// request that would also run something cannot be answered as though it only
    /// confirmed a rule.
    pub fn sync_rule_management(
        &mut self,
        tracer: &Tracer,
        request: PermissionRequest,
        event: ConfirmedRuleEvent,
    ) -> Result<(), RuleManagementRefusedError> {
        if !request.confirmation_only() {
            return Err(RuleManagementRefusedError::NotConfirmationOnly);
        }
        if request.file().is_some() {
            return Err(RuleManagementRefusedError::AboutAFile);
        }
        self.clear_with_reason(tracer, "rule_management_started");
        self.decision.set_offered(OfferedAnswers::WithoutRemembering);
        self.request = Some(request);
        self.rule_management = Some(event);
        Ok(())
    }

    /// Shows a diff beside the question, or stops showing one.
    ///
    /// Answers whether anything changed. A review offered while no request is up,
    /// or while the request up is not about a file, is dropped rather than held:
    /// there is nothing it could be a review of.
    pub fn sync_review(&mut self, review: Option<&'r FileReview<'r>>) -> bool {
        let Some(request) = self.request.as_ref() else {
            return self.clear_review();
        };
        if request.file().is_none() {
            return self.clear_review();
        }

        let id = if review.is_some() { request.id() } else { 0 };
        let same = match (self.review, review) {
            (None, None) => true,
            (Some(held), Some(offered)) => core::ptr::eq(held, offered),
            _ => false,
        };
        if same && self.review_request_id == id {
            return false;
        }
        self.review = review;
        self.review_request_id = id;
        true
    }

    /// Takes the question down.
    pub fn clear(&mut self, tracer: &Tracer) {
        self.clear_with_reason(tracer, "cleared");
    }

    /// Takes the question down, saying why for the trace.
    pub fn clear_with_reason(&mut self, tracer: &Tracer, reason: &str) {
        self.request = None;
        self.rule_management = None;
        self.decision.reset(tracer, reason);
        self.clear_review();
    }

    /// Takes the question down once its answer has been sent.
    ///
    /// Distinct from [`ApprovalPrompt::clear`] only in what becomes of the note:
    /// the one that was sent is kept for the next prompt to start from, which is
    /// what makes a refusal explained once not need explaining again.
    pub fn clear_after_accepted_submission(&mut self, tracer: &Tracer) {
        self.request = None;
        self.rule_management = None;
        self.decision.reset_after_submission(tracer);
        self.clear_review();
    }

    fn clear_review(&mut self) -> bool {
        let changed = self.review.is_some() || self.review_request_id != 0;
        self.review = None;
        self.review_request_id = 0;
        changed
    }
}

fn policy_for(request: Option<&PermissionRequest>) -> AmendmentPolicy {
    match request {
        None => AmendmentPolicy::NoRequest,
        Some(request) if request.amendment_allowed() => AmendmentPolicy::Allowed,
        Some(_) => AmendmentPolicy::Refused,
    }
}

fn offered_for(request: &PermissionRequest) -> OfferedAnswers {
    if request.confirmation_only() {
        OfferedAnswers::WithoutRemembering
    } else {
        OfferedAnswers::Every
    }
}

#[cfg(test)]
mod tests;
