//! Routing and committing input for the approval surface.

use async_trait::async_trait;
use trogonai_harness_input::{Action as InputAction, MouseWheel};
use trogonai_harness_permissions::approval::{Action as DecisionAction, DraftEdit, Event as DecisionEvent};
use trogonai_harness_permissions::approval_prompt::ApprovalPrompt;
use trogonai_harness_permissions::{ApplyStatus, ConfirmedRuleEvent, PromptAnswer, PromptResponse};
use trogonai_harness_types::{MenuStep, NoticeTone, SemanticNotice};

/// Presentation effect required after approval input changes visible state.
pub trait ApprovalFrameRequester {
    /// Requests a frame for whichever approval surface currently owns input.
    fn request_approval_frame(&mut self);
}

/// Requests presentation of approval state without naming a renderer.
pub fn request_active_surface_frame(requester: &mut impl ApprovalFrameRequester) {
    requester.request_approval_frame();
}

/// What a byte-oriented input loop observes after one decision action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalInputOutcome {
    /// The approval did not consume the action.
    Ignored,
    /// The approval consumed the action.
    Consumed,
    /// An amendment would exceed the configured input ceiling.
    LimitExceeded,
}

/// What the worker did with an ordinary approval response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionSubmission {
    /// The response answered the pending request.
    Accepted,
    /// A different request is pending now.
    Stale,
    /// No request is pending now.
    NoPending,
}

/// Stable identity of a child approval mirrored onto the main surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentApprovalBinding {
    /// Child session that owns the approval.
    pub child_id: String,
    /// Stable approval operation identity.
    pub approval_id: String,
}

/// What became of an answer routed to a child approval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubagentResolution {
    /// The durable answer committed and woke the waiting child.
    Accepted,
    /// Another surface committed the first answer.
    Rejected,
    /// The route no longer names a live request.
    Stale,
    /// A non-staleness failure left the approval open for retry.
    Failed,
}

/// State needed to decide whether a wheel action may scroll the committed view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApprovalWheelState {
    /// Request currently being answered.
    pub request_id: u64,
    /// Request represented by the last committed approval frame.
    pub committed_request_id: u64,
    /// Whether current content requires the full approval screen.
    pub needs_screen: bool,
    /// Whether that committed document has hidden rows.
    pub document_scrollable: bool,
}

/// Application effects invoked by [`ApprovalRuntime`].
///
/// A composition that does not own saved sessions or subagents cannot accidentally claim it
/// handled those routes.
#[async_trait(?Send)]
pub trait ApprovalRuntimeHandler: ApprovalFrameRequester {
    /// Error returned by an application side effect.
    type Error;

    /// Active approval prompt.
    fn approval_prompt(&self) -> &ApprovalPrompt<'_>;
    /// Applies an action to the approval decision.
    fn apply_decision_action(&mut self, action: DecisionAction, max_len: Option<usize>) -> DecisionEvent;
    /// Clears the prompt and records why unsent feedback was discarded.
    fn clear_approval_prompt(&mut self, reason: &str);
    /// Clears the prompt after its selected response was accepted.
    fn clear_approval_prompt_after_submission(&mut self);

    /// Clears composer vertical-navigation history.
    fn reset_vertical_navigation(&mut self);
    /// Clears a previous input-limit rejection.
    fn clear_input_limit_rejection(&mut self);
    /// Clears full-screen approval interaction state.
    fn clear_approval_screen(&mut self);

    /// Returns committed wheel-routing state, when a frame was committed.
    fn approval_wheel_state(&self) -> Option<ApprovalWheelState> {
        None
    }
    /// Moves the committed approval document.
    fn scroll_approval_document(&mut self, _direction: MouseWheel) {}

    /// Admits a resize signal waiting in front of file confirmation.
    fn admit_pending_approval_resize(&mut self) {}
    /// Whether settled file-approval geometry exposes affirmative controls.
    fn file_approval_affirmative_ready(&self) -> bool {
        false
    }
    /// Test and host hook immediately before the resize interlock claim.
    fn before_approval_affirmative_claim(&mut self) {}
    /// Atomically claims affirmative submission against a resize.
    fn claim_approval_affirmative(&mut self) -> bool {
        false
    }
    /// Releases an affirmative resize-interlock claim.
    fn release_approval_affirmative(&mut self) {}

    /// Submits a response to the active session's worker.
    fn submit_permission_response(&mut self, request_id: u64, response: PromptResponse) -> PermissionSubmission;

    /// Applies and persists a confirmed saved-session rule change.
    fn commit_rule_management(&mut self, _event: &ConfirmedRuleEvent) -> Result<ApplyStatus, Self::Error> {
        Ok(ApplyStatus::Invalid)
    }
    /// Writes one application-domain notice.
    fn write_domain_notice(&mut self, notice: SemanticNotice, persist: bool) -> Result<(), Self::Error>;

    /// Finds a presented child approval represented by `prompt_id`.
    fn subagent_approval_binding(&self, _prompt_id: u64) -> Option<SubagentApprovalBinding> {
        None
    }
    /// Resolves one child approval through its durable registry.
    async fn resolve_subagent_approval(
        &mut self,
        _binding: &SubagentApprovalBinding,
        _response: PromptResponse,
    ) -> SubagentResolution {
        SubagentResolution::Failed
    }
    /// Records whether a child approval remains presented on the main surface.
    fn mark_main_approval_presented(&mut self, _presented: bool) {}
    /// Refreshes the manager projection after registry state changes.
    fn refresh_subagent_manager_projection(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Hides a dismissed main-surface child approval.
    fn dismiss_main_approval(&mut self) {}

    /// Whether cancellation was already requested.
    fn is_cancel_requested(&self) -> bool;
    /// Number of prompts queued behind the active turn.
    fn queued_prompt_count(&self) -> usize;
    /// Records an approval-specific interrupt request.
    fn trace_approval_interrupt_requested(&mut self) {}
    /// Pauses queued prompts and opens review after modal cancellation.
    fn pause_queue_after_modal_cancel(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    /// Denies the pending approval and cancels its turn.
    fn cancel_approval_turn(&mut self);
    /// Whether assistant output is currently streaming.
    fn stream_active(&self) -> bool;
    /// Drops paced assistant output.
    fn clear_pacer(&mut self);
    /// Stops the active stream.
    fn stop_stream(&mut self);
}

/// Ordering-sensitive approval input coordinator.
#[derive(Clone, Copy, Debug, Default)]
pub struct ApprovalRuntime;

impl ApprovalRuntime {
    /// Applies one decision action and commits an answer when it produces one.
    pub async fn handle_permission_action<H: ApprovalRuntimeHandler>(
        handler: &mut H,
        action: DecisionAction,
    ) -> Result<bool, H::Error> {
        Ok(Self::handle_permission_action_bounded(handler, action, None).await? == ApprovalInputOutcome::Consumed)
    }

    /// Applies one decision action under an optional amendment byte ceiling.
    pub async fn handle_permission_action_bounded<H: ApprovalRuntimeHandler>(
        handler: &mut H,
        action: DecisionAction,
        max_len: Option<usize>,
    ) -> Result<ApprovalInputOutcome, H::Error> {
        let event = apply_decision_action(handler, action, max_len);
        match event {
            DecisionEvent::Nothing => Ok(ApprovalInputOutcome::Ignored),
            DecisionEvent::Redraw => {
                request_active_surface_frame(handler);
                Ok(ApprovalInputOutcome::Consumed)
            }
            DecisionEvent::Answered(answer) => {
                submit_permission_choice(handler, answer).await?;
                Ok(ApprovalInputOutcome::Consumed)
            }
            DecisionEvent::LimitExceeded => Ok(ApprovalInputOutcome::LimitExceeded),
        }
    }

    /// Routes a decoded escape action while the approval surface owns input.
    pub fn route_approval_escape_action<H: ApprovalRuntimeHandler>(
        handler: &mut H,
        action: InputAction,
        focused_edit: Option<DraftEdit>,
    ) {
        handler.reset_vertical_navigation();
        handler.clear_input_limit_rejection();
        let amending = handler.approval_prompt().decision().is_amending();
        if amending && let Some(edit) = focused_edit {
            apply_decision_action(handler, DecisionAction::EditDraft(edit), None);
            request_active_surface_frame(handler);
            return;
        }

        let move_choice = match action {
            InputAction::CursorLeft | InputAction::WordLeft if !amending => Some(MenuStep::Previous),
            InputAction::CursorRight | InputAction::WordRight if !amending => Some(MenuStep::Next),
            InputAction::HistoryUp | InputAction::CursorUp => Some(MenuStep::Previous),
            InputAction::HistoryDown | InputAction::CursorDown => Some(MenuStep::Next),
            InputAction::MouseWheel(direction) => {
                route_approval_wheel(handler, direction);
                None
            }
            _ => None,
        };
        if let Some(step) = move_choice {
            apply_decision_action(handler, DecisionAction::MoveChoice(step), None);
            request_active_surface_frame(handler);
        }
    }

    /// Cancels the approval operation or dismisses a mirrored child approval.
    pub fn cancel_approval_operation<H: ApprovalRuntimeHandler>(handler: &mut H) -> Result<(), H::Error> {
        if let Some(request_id) = handler
            .approval_prompt()
            .request()
            .map(trogonai_harness_permissions::PermissionRequest::id)
            && handler.subagent_approval_binding(request_id).is_some()
        {
            clear_approval_prompt(handler, "subagent_approval_dismissed");
            handler.dismiss_main_approval();
            request_active_surface_frame(handler);
            return Ok(());
        }

        let already_cancelled = handler.is_cancel_requested();
        if !already_cancelled {
            let _ = handler.queued_prompt_count();
            handler.trace_approval_interrupt_requested();
        }
        handler.pause_queue_after_modal_cancel()?;
        handler.cancel_approval_turn();
        clear_approval_prompt(handler, "cancelled");
        handler.clear_input_limit_rejection();
        if !already_cancelled && handler.stream_active() {
            handler.clear_pacer();
            handler.stop_stream();
        }
        request_active_surface_frame(handler);
        Ok(())
    }
}

fn apply_decision_action<H: ApprovalRuntimeHandler>(
    handler: &mut H,
    action: DecisionAction,
    max_len: Option<usize>,
) -> DecisionEvent {
    handler.apply_decision_action(action, max_len)
}

fn route_approval_wheel(handler: &mut impl ApprovalRuntimeHandler, direction: MouseWheel) {
    let Some(state) = handler.approval_wheel_state() else {
        return;
    };
    if !state.needs_screen || state.committed_request_id != state.request_id || !state.document_scrollable {
        return;
    }
    handler.scroll_approval_document(direction);
    request_active_surface_frame(handler);
}

async fn submit_permission_choice<H: ApprovalRuntimeHandler>(
    handler: &mut H,
    answer: PromptAnswer,
) -> Result<(), H::Error> {
    if handler.approval_prompt().rule_management().is_some() {
        return submit_rule_management_choice(handler, answer);
    }
    if submit_subagent_permission_choice(handler, answer).await? {
        return Ok(());
    }

    let file_affirmative = !answer.is_denied()
        && handler
            .approval_prompt()
            .request()
            .is_some_and(|request| request.file().is_some());
    let mut claimed = false;
    if file_affirmative {
        handler.admit_pending_approval_resize();
        if !handler.file_approval_affirmative_ready() {
            request_active_surface_frame(handler);
            return Ok(());
        }
        handler.before_approval_affirmative_claim();
        if !handler.claim_approval_affirmative() {
            return Ok(());
        }
        claimed = true;
    }

    let request_id = handler
        .approval_prompt()
        .request()
        .expect("an answered approval has a request")
        .id();
    let response = handler.approval_prompt().decision().response(answer);
    let result = handler.submit_permission_response(request_id, response);
    if claimed {
        handler.release_approval_affirmative();
    }
    if result == PermissionSubmission::Accepted {
        clear_approval_prompt_after_submission(handler);
        handler.clear_input_limit_rejection();
        request_active_surface_frame(handler);
    }
    Ok(())
}

fn submit_rule_management_choice<H: ApprovalRuntimeHandler>(
    handler: &mut H,
    answer: PromptAnswer,
) -> Result<(), H::Error> {
    if answer.is_denied() {
        clear_approval_prompt_after_submission(handler);
        handler.write_domain_notice(
            permission_notice(NoticeTone::Neutral, "saved-session permission change cancelled"),
            true,
        )?;
        request_active_surface_frame(handler);
        return Ok(());
    }
    let event = handler
        .approval_prompt()
        .rule_management()
        .expect("rule-management route was selected")
        .clone();
    let status = handler.commit_rule_management(&event)?;
    match status {
        ApplyStatus::Applied => {
            clear_approval_prompt_after_submission(handler);
            handler.write_domain_notice(
                permission_notice(NoticeTone::Neutral, "saved-session permission rule updated"),
                true,
            )?;
        }
        ApplyStatus::Stale => {
            clear_approval_prompt(handler, "rule_management_stale");
            handler.write_domain_notice(
                permission_notice(
                    NoticeTone::Warning,
                    "saved-session permission rule changed before confirmation",
                ),
                true,
            )?;
        }
        ApplyStatus::Full => {
            clear_approval_prompt(handler, "rule_management_full");
            handler.write_domain_notice(
                permission_notice(NoticeTone::Warning, "saved-session permission rule capacity reached"),
                true,
            )?;
        }
        ApplyStatus::Invalid => {
            clear_approval_prompt(handler, "rule_management_invalid");
            handler.write_domain_notice(
                permission_notice(NoticeTone::Error, "saved-session permission rule is invalid"),
                true,
            )?;
        }
    }
    request_active_surface_frame(handler);
    Ok(())
}

async fn submit_subagent_permission_choice<H: ApprovalRuntimeHandler>(
    handler: &mut H,
    answer: PromptAnswer,
) -> Result<bool, H::Error> {
    let Some(request_id) = handler
        .approval_prompt()
        .request()
        .map(trogonai_harness_permissions::PermissionRequest::id)
    else {
        return Ok(false);
    };
    let Some(binding) = handler.subagent_approval_binding(request_id) else {
        return Ok(false);
    };
    let response = handler.approval_prompt().decision().response(answer);
    match handler.resolve_subagent_approval(&binding, response).await {
        SubagentResolution::Accepted => {
            clear_approval_prompt_after_submission(handler);
            handler.mark_main_approval_presented(false);
            handler.refresh_subagent_manager_projection()?;
            request_active_surface_frame(handler);
        }
        SubagentResolution::Rejected => {
            clear_approval_prompt(handler, "subagent_approval_first_response_won");
            handler.mark_main_approval_presented(false);
            request_active_surface_frame(handler);
        }
        SubagentResolution::Stale => {
            clear_approval_prompt(handler, "subagent_approval_stale");
            handler.mark_main_approval_presented(false);
            handler.refresh_subagent_manager_projection()?;
            request_active_surface_frame(handler);
        }
        SubagentResolution::Failed => {}
    }
    Ok(true)
}

fn clear_approval_prompt(handler: &mut impl ApprovalRuntimeHandler, reason: &str) {
    handler.clear_approval_prompt(reason);
    handler.clear_approval_screen();
}

fn clear_approval_prompt_after_submission(handler: &mut impl ApprovalRuntimeHandler) {
    handler.clear_approval_prompt_after_submission();
    handler.clear_approval_screen();
}

fn permission_notice(tone: NoticeTone, body: &'static str) -> SemanticNotice {
    SemanticNotice::new("permissions", tone, body)
}

#[cfg(test)]
mod tests;
