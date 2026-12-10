//! Closing one step, and deciding whether the turn goes round again.

use trogonai_harness_contracts::hook::{StopAction, continuation_message, join_visible_segments};
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::{Disposition, Message, ProviderReplay, StepId, TurnId};

use crate::assistant_stream::{history_text_for_completed_stream, normalize_assistant_text_for_display};
use crate::constants::AGENT_TRACE_SCOPE;
use crate::contract_gate::{ActiveContract, ClaimJudgement, ClaimSeams, judge_claim};
use crate::failure_diagnostic::{REPEATED_SCRIPT_REFUSAL_NOTICE, REPEATED_TERMINAL_VALIDATION_NOTICE};
use crate::finalization::PromptOutcome;
use crate::lifecycle::{LifecycleContext, StopCheckpoint, dispatch_stop_checkpoint};
use crate::loop_state::{AnswerHandover, CommonStopState, FinishReview};
use crate::project_notes::{NotesCheck, update_note};
use crate::runtime_deps::{NoticeSink, TextEmission, TextEmitter};
use crate::telemetry::trace_cancel_observed;
use crate::tool_admission::{RepeatedValidation, TerminalValidationRetryState};
use crate::tool_batch::{BatchRecording, ReviewContinuation, StepBatch, TurnSuffix};
use crate::vision::VisionRoute;
use crate::vision::pending::{VisionAttempt, transition_pending_images};
use trogonai_harness_host::trace_event;
use trogonai_harness_images::ImageIdError;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

/// The turn ending a step settled on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantEnding {
    /// What the history keeps as the model's answer.
    pub assistant_text: String,
    /// How the trace names where the ending came from.
    pub outcome: PromptOutcome,
}

/// What a step decided the turn should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepEnding {
    /// The turn takes another step.
    NextStep,
    /// The turn ends on what the model said.
    Finish(Box<AssistantEnding>),
    /// The turn was stopped while a `Stop` handler was deciding.
    Stopped,
}

/// The images a step may have settled, when the route carries none of its own.
pub struct SettledImages<'a> {
    /// Which images the turn is still owed a look at.
    pub pending_ids: &'a mut Vec<usize>,
    /// Which images this step settled.
    pub settled_ids: Vec<usize>,
}

/// What the model wrote, once the provider had nothing more to send.
pub struct TerminalCompletion<'a> {
    /// What the model wrote, as it wrote it.
    pub raw_text: &'a str,
    /// What the provider called the whole of it.
    pub content: &'a str,
    /// Provider-owned parts whose text spans refer to the unmodified source.
    pub provider_replay: Option<&'a ProviderReplay>,
    /// How the provider settled the attempt.
    pub disposition: Disposition,
    /// Whether the turn is allowed a step after this one.
    pub can_continue: bool,
    /// Whether a person who was shown nothing is told the turn is done.
    ///
    /// A step that ended without asking for anything is the last thing a person sees of the
    /// turn, so a model that wrote nothing still leaves a line behind.
    pub stands_in_for_silence: bool,
    /// Which step this was.
    pub step: StepId,
}

use crate::constants::NOTHING_WRITTEN;

/// What settling a step the provider had finished with goes through.
pub struct CompletionSeams<'a, 'turn> {
    /// The handler set a `Stop` question dispatches through.
    pub lifecycle: &'a LifecycleContext<'a>,
    /// What says the turn was stopped.
    pub cancel: &'a CancelToken,
    /// Where the step's account of itself goes.
    pub recording: &'a BatchRecording<'turn>,
    /// Where a person is handed the text of the turn.
    pub text: &'a dyn TextEmitter,
    /// The task contract a completion claim is judged against, when the run has one.
    pub contract: Option<&'a ActiveContract>,
    /// What the answer is sent back with and the reviews it may still be sent
    /// back for, when the run asks for them and the step is not a last word.
    pub finish_review: Option<(&'a str, &'a mut FinishReview)>,
    /// The check of the agent's notes, when it keeps any and the step is not a
    /// last word.
    pub project_notes: Option<&'a mut NotesCheck>,
}

/// Leaves the step's own reading matter for the model.
///
/// # Errors
///
/// Returns [`ImageIdError`] when either set of image ids is not a list of
/// distinct catalog ids.
pub fn close_step_suffix(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    review: ReviewContinuation,
    images: Option<SettledImages<'_>>,
) -> Result<(), ImageIdError> {
    suffix.drain_pending_feedback(batch);
    suffix.drain_step_diagnostics(batch);
    if let Some(images) = images
        && !images.settled_ids.is_empty()
    {
        let transition = transition_pending_images(
            VisionRoute::TextOnly,
            images.pending_ids,
            &VisionAttempt::Valid(images.settled_ids),
        )?;
        *images.pending_ids = transition.pending_ids;
    }
    suffix.append_review_continuation(review, batch);
    Ok(())
}

/// Ends the turn when the same terminal call, or the same call inside a
/// code-mode program, was rejected two batches running.
///
/// Answers nothing when the step may go on.
pub async fn stop_for_repeated_validation(
    retry: &mut TerminalValidationRetryState,
    notices: &dyn NoticeSink,
    stop_state: &mut CommonStopState,
) -> Option<AssistantEnding> {
    let notice = match retry.finish_batch()? {
        RepeatedValidation::TerminalCorrection => REPEATED_TERMINAL_VALIDATION_NOTICE,
        RepeatedValidation::ScriptCall => REPEATED_SCRIPT_REFUSAL_NOTICE,
    };
    notices.push_system(notice).await;
    let assistant_text = stop_state.ended_on_retained();
    stop_state.terminal_materializing = true;
    Some(AssistantEnding {
        assistant_text,
        outcome: PromptOutcome::TerminalValidationRetry,
    })
}

/// Settles a step the provider had nothing more to send after.
///
/// The answer is normalized for a person to read and kept raw for the history when it holds a
/// fenced block; then either the turn ends on it, or a `Stop` handler that has not seen it is
/// asked, and what the handler says decides between ending here and taking one more step with
/// the handler's own words appended.
///
/// Both hand over the history form. The handler is still shown the flattened form, which is
/// what the checkpoint carries.
pub async fn settle_terminal_completion(
    seams: CompletionSeams<'_, '_>,
    stop_state: &mut CommonStopState,
    suffix: &mut TurnSuffix<'_>,
    turn: TurnId,
    completion: TerminalCompletion<'_>,
) -> StepEnding {
    let CompletionSeams {
        lifecycle,
        cancel,
        recording,
        text,
        contract,
        finish_review,
        project_notes,
    } = seams;
    let finish_review = finish_review.filter(|_| completion.disposition == Disposition::Completed);
    let project_notes = project_notes.filter(|_| completion.disposition == Disposition::Completed);
    let normalized = normalize_assistant_text_for_display(completion.content);
    let normalized_was_empty = normalized.is_empty();
    let rendered = if normalized_was_empty {
        if completion.disposition == Disposition::LengthLimited {
            "The reply ran out of output tokens before any text.".to_owned()
        } else {
            NOTHING_WRITTEN.to_owned()
        }
    } else {
        normalized
    };
    let history = if normalized_was_empty && completion.disposition == Disposition::LengthLimited {
        rendered.as_str()
    } else if completion.provider_replay.is_some() {
        completion.raw_text
    } else {
        history_text_for_completed_stream(completion.raw_text, &rendered)
    }
    .to_owned();

    let retained_as_step = stop_state.retained_candidate.as_deref().is_some_and(|candidate| {
        suffix.messages().iter().any(|message| {
            matches!(message, Message::Assistant {
                    content: Some(content), tool_calls, standalone_response: true, ..
                } if content == candidate && tool_calls.is_empty())
        })
    });
    let stop_may_still_be_asked = lifecycle.view().has_stop() && !stop_state.dispatched;
    let handover = stop_state.hand_over(stop_may_still_be_asked, &history);
    let ends_here = matches!(handover, AnswerHandover::Ends(_));
    if ends_here && completion.stands_in_for_silence && normalized_was_empty {
        text.push_text(TextEmission::Operational(rendered.clone())).await;
    }
    text.push_text(TextEmission::AssistantRendered("\n".to_owned())).await;

    if let AnswerHandover::Ends(assistant_text) = handover {
        let assistant_text = if retained_as_step {
            history.clone()
        } else {
            assistant_text
        };
        return hold_to_contract(
            ContractClaim {
                contract,
                finish_review,
                project_notes,
                cancel,
                recording,
                can_continue: completion.can_continue,
                step: completion.step,
            },
            stop_state,
            suffix,
            ClaimedAnswer {
                assistant_text,
                history,
                rendered,
                provider_replay: completion.provider_replay,
            },
        )
        .await;
    }

    let asked = dispatch_stop_checkpoint(
        lifecycle,
        cancel,
        StopCheckpoint {
            turn,
            step: completion.step,
            assistant_text: rendered.clone(),
            provider_disposition: completion.disposition,
            can_continue: completion.can_continue,
        },
    )
    .await;
    let Ok(action) = asked else {
        trace_cancel_observed(recording.tracer, recording.trace_context, false);
        return StepEnding::Stopped;
    };
    stop_state.stop_answered(&action);

    match action {
        StopAction::Allow => {
            let assistant_text = if completion.provider_replay.is_some() {
                history.clone()
            } else {
                rendered.clone()
            };
            hold_to_contract(
                ContractClaim {
                    contract,
                    finish_review,
                    project_notes,
                    cancel,
                    recording,
                    can_continue: completion.can_continue,
                    step: completion.step,
                },
                stop_state,
                suffix,
                ClaimedAnswer {
                    assistant_text,
                    history,
                    rendered,
                    provider_replay: completion.provider_replay,
                },
            )
            .await
        }
        StopAction::ContinueOnce { context } => {
            keep_answer_as_step(suffix, completion.provider_replay, history, rendered);
            suffix.append_user_continuation(&continuation_message(&context));
            StepEnding::NextStep
        }
    }
}

/// Leaves the answer in the turn's own history so the step after it reads it.
fn keep_answer_as_step(
    suffix: &mut TurnSuffix<'_>,
    provider_replay: Option<&ProviderReplay>,
    history: String,
    rendered: String,
) {
    if let Some(replay) = provider_replay {
        suffix.messages_mut().push(Message::Assistant {
            content: Some(history),
            tool_calls: Vec::new(),
            provider_replay: Some(replay.clone()),
            standalone_response: true,
        });
    } else {
        suffix.append_assistant_step(Some(rendered), Vec::new());
    }
}

/// What judging a completion claim reaches.
struct ContractClaim<'a, 'turn> {
    contract: Option<&'a ActiveContract>,
    finish_review: Option<(&'a str, &'a mut FinishReview)>,
    project_notes: Option<&'a mut NotesCheck>,
    cancel: &'a CancelToken,
    recording: &'a BatchRecording<'turn>,
    can_continue: bool,
    /// The step the answer ends, which says how long the turn has run.
    step: StepId,
}

/// The answer a step would end the turn on, in each form a continuation needs.
struct ClaimedAnswer<'a> {
    assistant_text: String,
    history: String,
    rendered: String,
    provider_replay: Option<&'a ProviderReplay>,
}

/// Ends the turn on `answer` unless the run's task contract, its finish
/// review, or the agent's notes say otherwise.
///
/// A run without a contract finishes, unless its finish review sends the answer
/// back once more for a check against the request. An answer that would finish
/// goes back once more when the turn changed files but left the agent's notes
/// as it found them, or when the notes changed outside the turn after it last
/// saw them. With a contract, the answer is
/// a claim: met, it finishes; unmet with room to try again, the answer stays in
/// history and the report follows it as the next message; unmet without room,
/// or tampered, the turn finishes unmet with the report after the answer.
async fn hold_to_contract(
    claim: ContractClaim<'_, '_>,
    stop_state: &mut CommonStopState,
    suffix: &mut TurnSuffix<'_>,
    answer: ClaimedAnswer<'_>,
) -> StepEnding {
    let finished = |assistant_text, outcome| {
        StepEnding::Finish(Box::new(AssistantEnding {
            assistant_text,
            outcome,
        }))
    };
    // A held contract runs the run's own checks, so it alone judges the
    // answer; the finish review only stands in when there is none.
    let Some(contract) = claim.contract else {
        if claim.can_continue
            && let Some((guidance, review)) = claim.finish_review
            && review.asks(steps_before(claim.step))
        {
            trace_event!(
                claim.recording.tracer,
                AGENT_TRACE_SCOPE,
                "finish_review_requested",
                claim.recording.trace_context,
                "review={}",
                review.asked()
            );
            return continue_from_answer(stop_state, suffix, answer, &guidance_note(guidance));
        }
        if let Some(note) = notes_send_back(claim.project_notes, claim.can_continue, claim.recording).await {
            return continue_from_answer(stop_state, suffix, answer, &guidance_note(&note));
        }
        return finished(answer.assistant_text, PromptOutcome::Assistant);
    };
    let judgement = judge_claim(
        contract,
        ClaimSeams {
            cancel: claim.cancel,
            tracer: claim.recording.tracer,
            context: claim.recording.trace_context,
            can_continue: claim.can_continue,
        },
    )
    .await;
    match judgement {
        ClaimJudgement::Accepted => {
            if let Some(note) = notes_send_back(claim.project_notes, claim.can_continue, claim.recording).await {
                return continue_from_answer(stop_state, suffix, answer, &guidance_note(&note));
            }
            finished(answer.assistant_text, PromptOutcome::Assistant)
        }
        ClaimJudgement::Retry { continuation } => continue_from_answer(stop_state, suffix, answer, &continuation),
        ClaimJudgement::Unmet { report } => {
            claim.recording.notices.push_system(&report).await;
            finished(
                join_visible_segments(Some(&answer.assistant_text), Some(&report)),
                PromptOutcome::ContractUnmet,
            )
        }
        ClaimJudgement::Stopped => {
            trace_cancel_observed(claim.recording.tracer, claim.recording.trace_context, false);
            StepEnding::Stopped
        }
    }
}

/// Keeps `answer` in history and asks the model to go on from it with `continuation`.
fn continue_from_answer(
    stop_state: &mut CommonStopState,
    suffix: &mut TurnSuffix<'_>,
    answer: ClaimedAnswer<'_>,
    continuation: &str,
) -> StepEnding {
    keep_answer_as_step(suffix, answer.provider_replay, answer.history, answer.rendered);
    suffix.append_user_continuation(continuation);
    // The answer is already in history; carrying it as a candidate too would
    // print it twice when the turn finally ends.
    stop_state.retained_candidate = None;
    stop_state.latest_partial = None;
    StepEnding::NextStep
}

/// How many steps the turn took before the one numbered `step`.
fn steps_before(step: StepId) -> usize {
    usize::try_from(step.get().saturating_sub(1)).unwrap_or(usize::MAX)
}

/// What sends a finishing answer back for the agent's notes: first a change
/// made to them outside the turn since it last saw them, then notes the turn
/// changed files without updating.
async fn notes_send_back(
    notes: Option<&mut NotesCheck>,
    can_continue: bool,
    recording: &BatchRecording<'_>,
) -> Option<String> {
    let notes = notes.filter(|_| can_continue)?;
    let (event, note) = if let Some(change) = notes.changed_elsewhere().await {
        ("project_notes_changed_elsewhere", change)
    } else if notes.asks().await {
        ("project_notes_update_requested", update_note())
    } else {
        return None;
    };
    trace_event!(recording.tracer, AGENT_TRACE_SCOPE, event, recording.trace_context, "");
    Some(note)
}

/// The note that sends a final answer back with `text` for the model.
fn guidance_note(text: &str) -> String {
    ContextNote {
        kind: ContextNoteKind::RuntimeGuidance,
        sources: Vec::new(),
        text: text.to_owned(),
    }
    .render()
}

#[cfg(test)]
mod tests;
