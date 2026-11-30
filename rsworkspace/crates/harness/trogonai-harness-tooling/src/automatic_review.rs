//! Putting an escalated call to an automatic reviewer.

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace_log;
use trogonai_harness_permissions::classification::{Action, Decision, ReviewRequest, ReviewTurnContext, Verdict};
use trogonai_harness_types::ToolCall;

pub use crate::admission_context::AutomaticReview;
use crate::admission_context::OrdinaryAdmission;
use crate::command_admission::{
    HumanApprovalProvenance, PermissionOutcome, ShellAuthorizationSource, ToolExecutionAuthority,
};
use crate::permission_outcome::outcome_for_decision;

mod constants;
use constants::TRACE_SCOPE;

/// The name a trace line records an action kind under.
const fn action_kind(action: &Action<'_>) -> &'static str {
    match action {
        Action::Command(_) => "command",
        Action::ShellInput(_) => "shell_input",
        Action::FileMutation(_) => "file_mutation",
        Action::Tool(_) => "tool",
    }
}

impl AutomaticReview<'_> {
    /// The verdict, or nothing when review is off or produced no answer.
    ///
    /// Both the elapsed time and the line it sits on are read from the tracer's
    /// clock, so the duration belongs to the same timeline as the line.
    pub async fn verdict(&self, call: &ToolCall, request: &ReviewRequest<'_>, cancel: &CancelToken) -> Option<Verdict> {
        let reviewer = self.reviewer?;
        if cancel.is_cancelled() {
            return None;
        }
        let started = self.tracer.clock().elapsed();
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "event=auto_review_start tool_name={} action_kind={} call_id={}",
            call.name,
            action_kind(&request.action),
            call.id
        );
        let answer = reviewer.review(request);
        let cancelled = cancel.cancelled();
        futures_util::pin_mut!(answer, cancelled);
        let review = match futures_util::future::select(answer, cancelled).await {
            futures_util::future::Either::Left((review, _)) if !cancel.is_cancelled() => review,
            _ => None,
        };
        let elapsed = self.tracer.clock().elapsed().saturating_sub(started).as_millis();
        match &review {
            Some(verdict) => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "event=auto_review_result tool_name={} decision={} fallback_reason=none elapsed_ms={elapsed} execution_started=false call_id={}",
                call.name,
                verdict.decision.as_str(),
                call.id
            ),
            None => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "event=auto_review_result tool_name={} decision=deny denial_reason=auto_denied fallback_reason=invalid_or_unavailable recovery=agent_replan elapsed_ms={elapsed} execution_started=false call_id={}",
                call.name,
                call.id
            ),
        }
        review
    }

    /// The turn a call can be put to the reviewer against, when there is both
    /// a reviewer to ask and a turn to show it.
    #[must_use]
    pub fn turn_for<'t>(&self, review_turn: Option<ReviewTurnContext<'t>>) -> Option<ReviewTurnContext<'t>> {
        review_turn.filter(|_| self.reviewer.is_some())
    }

    /// The recoverable denial a call with no reviewer to ask ends as.
    pub fn unavailable<'mutation>(&self, call: &ToolCall) -> PermissionOutcome<'mutation> {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "event=auto_review_result tool_name={} decision=deny reason=reviewer_unavailable fallback=agent_replan call_id={}",
            call.name,
            call.id
        );
        PermissionOutcome::refused(DenialReason::AutoDenied)
    }

    /// The verdict a review allowed with, or the refusal that stands instead.
    ///
    /// Every way a review fails to allow is the same recoverable denial, so the caller that
    /// would have stamped the verdict onto its own admission gets the refusal already built.
    ///
    /// # Errors
    ///
    /// Returns the refusal when review is off, when no answer came back, and
    /// when the answer says a person has to be asked.
    ///
    /// The refusal is boxed because it is the exceptional path: every other
    /// rung in this crate returns [`PermissionOutcome`] as its `Ok`, sized for
    /// that case, and this is the one place it is returned as an `Err` too.
    pub async fn allowing<'mutation>(
        &self,
        call: &ToolCall,
        request: &ReviewRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<Verdict, Box<PermissionOutcome<'mutation>>> {
        if self.reviewer.is_none() {
            return Err(Box::new(self.unavailable(call)));
        }
        let Some(verdict) = self.verdict(call, request, cancel).await else {
            return Err(Box::new(PermissionOutcome::refused(DenialReason::AutoDenied)));
        };
        if verdict.decision == Decision::Caution {
            return Err(Box::new(PermissionOutcome::Refused {
                denial: DenialReason::AutoDenied,
                requirement: None,
                tool_failure: None,
                feedback: None,
                auto_review: Some(verdict),
                rule: None,
            }));
        }
        Ok(verdict)
    }

    /// What an escalated call is admitted or refused as.
    ///
    /// `admitted` is what the call may do once a review allows it, and is a
    /// value rather than a rule because a file mutation is admitted as the
    /// change already prepared for it, while everything else has to be settled
    /// from its arguments.
    pub async fn outcome<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        request: &ReviewRequest<'_>,
        admission: &OrdinaryAdmission<'_>,
        admitted: Option<ToolExecutionAuthority<'mutation>>,
        cancel: &CancelToken,
    ) -> PermissionOutcome<'mutation> {
        let verdict = match self.allowing(call, request, cancel).await {
            Ok(verdict) => verdict,
            Err(blocked) => return *blocked,
        };
        let mut outcome = match admitted {
            Some(authority) => PermissionOutcome::admitted(authority),
            None => {
                outcome_for_decision(
                    admission.registry,
                    &call.name,
                    arguments,
                    admission.host,
                    HumanApprovalProvenance::None,
                    ShellAuthorizationSource::AutoClassifier,
                )
                .await
            }
        };
        let (PermissionOutcome::Admitted { auto_review, .. } | PermissionOutcome::Refused { auto_review, .. }) =
            &mut outcome;
        *auto_review = Some(verdict);
        outcome
    }
}
