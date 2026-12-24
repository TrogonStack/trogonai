//! Coordinating question-prompt input with the worker and application surface.

use trogonai_harness_input::Action as InputAction;

use crate::input_interrupt_runtime::{InterruptTarget, trace_interrupt_requested};
use crate::question_prompt::{Action as QuestionAction, ChoiceDirection, Event as QuestionEvent, QuestionPrompt};
use crate::worker_state::QuestionPromptSource;

/// What became of a question action at the application-input boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionActionResult {
    /// The prompt handled the action.
    Consumed,
    /// The prompt did not handle the action.
    Ignored,
    /// The action would exceed the question freeform byte limit.
    LimitExceeded,
}

/// A direction through visually wrapped freeform text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeformVerticalDirection {
    /// Move to the visual row above.
    Up,
    /// Move to the visual row below.
    Down,
}

/// Application behavior the question-input coordinator needs.
pub trait QuestionTarget: InterruptTarget {
    /// The question prompt currently presented by the surface.
    fn question_prompt(&self) -> &QuestionPrompt;

    /// The question prompt currently presented by the surface.
    fn question_prompt_mut(&mut self) -> &mut QuestionPrompt;

    /// Discards the prompt and traces abandoned draft text.
    fn discard_question_prompt(&mut self, reason: &str);

    /// Clears a submitted prompt and traces any unsubmitted draft text.
    fn reset_question_prompt_after_submission(&mut self);

    /// Who supplied the pending question batch.
    fn pending_question_batch_source(&self) -> QuestionPromptSource;

    /// Sends the ordered answers to the worker, or declines the batch.
    ///
    /// # Errors
    ///
    /// Returns a worker handoff failure.
    fn submit_question_batch_answer(&mut self, answers: Option<Vec<String>>) -> Result<(), Self::Error>;

    /// Composes the transcript block for the current question prompt.
    ///
    /// Composition normally delegates this to
    /// `trogonai_harness_render::question_ui::compose_question_resolutions`.
    ///
    /// # Errors
    ///
    /// Returns a presentation failure.
    fn compose_question_resolutions(&self, cancelled: bool) -> Result<String, Self::Error>;

    /// Appends a composed question-resolution block to the transcript.
    ///
    /// # Errors
    ///
    /// Returns a transcript append failure.
    fn append_question_resolution(&mut self, body: &str, cancelled: bool) -> Result<(), Self::Error>;

    /// Moves the cursor through visually wrapped freeform text.
    ///
    /// Composition normally delegates this to
    /// `trogonai_harness_render::question_freeform_layout`.
    fn move_freeform_cursor_vertical(&mut self, direction: FreeformVerticalDirection) -> bool;

    /// Clears the composer's remembered vertical-navigation column.
    fn reset_vertical_navigation(&mut self);

    /// Clears the one-shot input-limit rejection notice.
    fn clear_input_limit_rejection(&mut self);

    /// Takes down the armed Escape-to-clear gesture.
    fn disarm_escape_clear(&mut self);

    /// Marks the question modal dirty.
    fn request_question_redraw(&mut self);
}

/// Applies one question action without a byte ceiling.
///
/// # Errors
///
/// Returns a target failure while submitting, cancelling, or redrawing.
pub fn handle_question_action<T: QuestionTarget>(target: &mut T, action: QuestionAction) -> Result<bool, T::Error> {
    match handle_question_action_with_limit(target, action, None)? {
        QuestionActionResult::Consumed => Ok(true),
        QuestionActionResult::Ignored => Ok(false),
        QuestionActionResult::LimitExceeded => {
            unreachable!("an unbounded question action cannot exceed its limit")
        }
    }
}

/// Applies one question action with a freeform byte ceiling.
///
/// # Errors
///
/// Returns a target failure while submitting, cancelling, or redrawing.
pub fn handle_question_action_bounded<T: QuestionTarget>(
    target: &mut T,
    action: QuestionAction,
    max_len: usize,
) -> Result<QuestionActionResult, T::Error> {
    handle_question_action_with_limit(target, action, Some(max_len))
}

fn handle_question_action_with_limit<T: QuestionTarget>(
    target: &mut T,
    action: QuestionAction,
    max_len: Option<usize>,
) -> Result<QuestionActionResult, T::Error> {
    let event = match max_len {
        Some(limit) => target.question_prompt_mut().apply_within(action, limit),
        None => target.question_prompt_mut().apply(action),
    };
    match event {
        QuestionEvent::Nothing => {
            if question_action_consumes_noop(action) {
                Ok(QuestionActionResult::Consumed)
            } else {
                Ok(QuestionActionResult::Ignored)
            }
        }
        QuestionEvent::Redraw | QuestionEvent::Answered(_) => {
            rerender_question_block(target);
            Ok(QuestionActionResult::Consumed)
        }
        QuestionEvent::AllDecided => {
            submit_question_batch(target)?;
            Ok(QuestionActionResult::Consumed)
        }
        QuestionEvent::Cancelled => {
            cancel_question_prompt(target)?;
            Ok(QuestionActionResult::Consumed)
        }
        QuestionEvent::LimitExceeded => Ok(QuestionActionResult::LimitExceeded),
    }
}

/// Cancels the question batch and the associated operation when appropriate.
///
/// Route-recovery questions stay local. MCP elicitation cancels its worker
/// question without writing an agent-question transcript resolution.
///
/// # Errors
///
/// Returns a target failure from transcript finalization or the worker handoff.
pub fn cancel_question_prompt<T: QuestionTarget>(target: &mut T) -> Result<(), T::Error> {
    let source = target.pending_question_batch_source();
    let route_recovery = source == QuestionPromptSource::RouteRecovery;
    let mcp_elicitation = source == QuestionPromptSource::McpElicitation;

    trace_interrupt_requested(target, "input_question");
    if !route_recovery {
        target.request_cancel();
    }
    target.clear_pacer();
    if !route_recovery && !mcp_elicitation {
        finalize_question_transcript(target, true)?;
    }
    target.submit_question_batch_answer(None)?;
    target.discard_question_prompt("cancelled");
    target.clear_input_limit_rejection();
    target.disarm_escape_clear();
    target.clear_stream();
    target.request_question_redraw();
    Ok(())
}

/// Sends every question answer in entry order and closes the prompt.
///
/// # Errors
///
/// Returns a target failure from transcript finalization or the worker handoff.
#[expect(
    clippy::expect_used,
    reason = "this runs only once the prompt reports every question decided, so each has an answer"
)]
pub fn submit_question_batch<T: QuestionTarget>(target: &mut T) -> Result<(), T::Error> {
    let source = target.pending_question_batch_source();
    if source != QuestionPromptSource::RouteRecovery && source != QuestionPromptSource::McpElicitation {
        finalize_question_transcript(target, false)?;
    }

    let answers = target
        .question_prompt()
        .answers()
        .expect("all-decided question batches have one answer per entry")
        .into_iter()
        .map(str::to_owned)
        .collect();
    target.submit_question_batch_answer(Some(answers))?;
    target.reset_question_prompt_after_submission();
    target.clear_input_limit_rejection();
    target.request_question_redraw();
    Ok(())
}

/// Marks the question block dirty.
pub fn rerender_question_block<T: QuestionTarget>(target: &mut T) {
    target.request_question_redraw();
}

fn finalize_question_transcript<T: QuestionTarget>(target: &mut T, cancelled: bool) -> Result<(), T::Error> {
    let text = target.compose_question_resolutions(cancelled)?;
    target.append_question_resolution(&text, cancelled)?;
    target.request_question_redraw();
    Ok(())
}

/// Routes a decoded input action while the question modal owns focus.
///
/// # Errors
///
/// Returns a target failure while handling a typed question action.
pub fn route_question_escape_action<T: QuestionTarget>(
    target: &mut T,
    action: InputAction,
    question_action: Option<QuestionAction>,
) -> Result<(), T::Error> {
    target.reset_vertical_navigation();
    target.clear_input_limit_rejection();
    if let Some(typed) = question_action
        && handle_question_action(target, typed)?
    {
        return Ok(());
    }

    if target.question_prompt().is_freeform_selected() {
        match action {
            InputAction::CursorUp => {
                if !target.move_freeform_cursor_vertical(FreeformVerticalDirection::Up) {
                    target.question_prompt_mut().move_choice(ChoiceDirection::Previous);
                }
                rerender_question_block(target);
                return Ok(());
            }
            InputAction::CursorDown => {
                if !target.move_freeform_cursor_vertical(FreeformVerticalDirection::Down) {
                    target.question_prompt_mut().move_choice(ChoiceDirection::Next);
                }
                rerender_question_block(target);
                return Ok(());
            }
            InputAction::HistoryUp => {
                target.question_prompt_mut().move_choice(ChoiceDirection::Previous);
                rerender_question_block(target);
                return Ok(());
            }
            InputAction::HistoryDown => {
                target.question_prompt_mut().move_choice(ChoiceDirection::Next);
                rerender_question_block(target);
                return Ok(());
            }
            InputAction::CursorLeft
            | InputAction::CursorRight
            | InputAction::WordLeft
            | InputAction::WordRight
            | InputAction::Home
            | InputAction::End
            | InputAction::PageUp
            | InputAction::PageDown
            | InputAction::MouseWheel(_)
            | InputAction::MousePointer(_)
            | InputAction::DeleteNext
            | InputAction::DeleteWordLeft
            | InputAction::DeleteWordRight
            | InputAction::DeleteToLineStart
            | InputAction::DeleteToLineEnd
            | InputAction::ClearLine
            | InputAction::ToggleFullTranscript
            | InputAction::TogglePermissionMode
            | InputAction::OpenAllSessions
            | InputAction::OpenModelCatalog
            | InputAction::InsertNewline
            | InputAction::PasteStart
            | InputAction::PasteEnd
            | InputAction::ComposerShortcut(_)
            | InputAction::RemappedByte(_)
            | InputAction::Escape
            | InputAction::Ignore => {}
        }
    }

    match action {
        InputAction::HistoryUp | InputAction::CursorUp => {
            target.question_prompt_mut().move_choice(ChoiceDirection::Previous);
            rerender_question_block(target);
        }
        InputAction::HistoryDown | InputAction::CursorDown => {
            target.question_prompt_mut().move_choice(ChoiceDirection::Next);
            rerender_question_block(target);
        }
        InputAction::CursorLeft | InputAction::WordLeft => {
            if target.question_prompt_mut().retreat() == QuestionEvent::Redraw {
                rerender_question_block(target);
            }
        }
        InputAction::CursorRight
        | InputAction::WordRight
        | InputAction::Home
        | InputAction::End
        | InputAction::PageUp
        | InputAction::PageDown
        | InputAction::MouseWheel(_)
        | InputAction::MousePointer(_)
        | InputAction::DeleteNext
        | InputAction::DeleteWordLeft
        | InputAction::DeleteWordRight
        | InputAction::DeleteToLineStart
        | InputAction::DeleteToLineEnd
        | InputAction::ClearLine
        | InputAction::ToggleFullTranscript
        | InputAction::TogglePermissionMode
        | InputAction::OpenAllSessions
        | InputAction::OpenModelCatalog
        | InputAction::InsertNewline
        | InputAction::PasteStart
        | InputAction::PasteEnd
        | InputAction::ComposerShortcut(_)
        | InputAction::RemappedByte(_)
        | InputAction::Escape
        | InputAction::Ignore => {}
    }
    Ok(())
}

const fn question_action_consumes_noop(action: QuestionAction) -> bool {
    match action {
        QuestionAction::Insert(_) | QuestionAction::EditFreeform(_) => true,
        QuestionAction::Cancel
        | QuestionAction::Submit
        | QuestionAction::NextEntry
        | QuestionAction::SelectOrdinal(_)
        | QuestionAction::MoveChoice(_) => false,
    }
}

#[cfg(test)]
mod tests;
