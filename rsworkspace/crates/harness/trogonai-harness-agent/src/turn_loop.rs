//! Opening one step of the turn loop.

use trogonai_harness_contracts::provider::VisionMode;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::{Clock, Tracer, trace_event, trace_log};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::completion::{Disposition, ProviderCompletion};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{
    ModelFailureDiagnostic, StepId, ToolActivityKind, ToolPresentationGroupId, TurnPresentationOutcome,
};

use crate::assistant_stream::{StreamChunkContext, finish_length_limited_tool_call_completion};
use crate::checkpoint::{InterruptedTurn, RecoveryAttempts, RecoveryRoute, paused_required_action};
use crate::finalization::{
    AssistantTerminal, FinalizationError, PromptFinishTrace, PromptOutcome, TurnFinalizationGuard,
    finish_retained_assistant_terminal,
};
use crate::gateway_step::UnusableAnswer;
use crate::lifecycle::TurnCancelledError;
use crate::loop_state::{
    CommonStopState, LastWord, ParentTurnDeliveryState, SilentAsks, StepOpening, StepRequestInput, TurnLoopState,
    TurnRecoveryPlan,
};
use crate::prompt_context::{GatewayRequestMessages, StepOverlay, step_overlay};
use crate::recovery::{FailureCause, Strategy};
use crate::route_status::default_recovery_diagnostic;
use crate::runtime_config::RuntimeConfig;
use crate::runtime_deps::TextEmitter;
use crate::runtime_deps::{PreparedParentTurnContext, SurfaceContext};
use crate::runtime_execution_memory::build_execution_memory;
use crate::telemetry::TurnSummaryAccumulator;
use crate::telemetry::trace_cancel_observed;
use crate::tool_admission::RefusedCalls;
use crate::tool_presentation::{
    ProvisionalToolStatuses, ToolPresentationGroupObservation, activity_kind_for_call, transition_presentation_group,
};
use crate::turn_pause::{PauseFailedError, PauseSeams, PausedTurn, pause_turn};
use trogonai_harness_types::TurnId;

use crate::constants::{AGENT_TRACE_SCOPE, TRIMMED};

/// What opening a step reaches.
pub struct StepOpeningSeams<'a> {
    /// What this runtime was set up to do.
    pub config: &'a RuntimeConfig,
    /// Where the step's account of itself goes.
    pub tracer: &'a Tracer,
    /// The surface that says what the machine is doing now.
    pub surface: &'a dyn SurfaceContext,
    /// What the model is reminded of about its task contract, when it has one.
    pub contract_guidance: Option<String>,
    /// What the model is told about the run's time, when the run has a limit.
    pub time_guidance: Option<String>,
    /// What the model is told about the steps left, when the turn has a limit.
    pub step_guidance: Option<String>,
    /// Whether this subagent's report fell due before this step opened.
    pub report_due: bool,
}

/// A step that opened, and everything settled the moment it did.
#[derive(Debug)]
pub struct OpenedStep {
    /// The trace position, drawing group, and recovery room this step has.
    pub opening: StepOpening,
    /// What this step re-sends because it may have changed since the last one.
    pub overlay: StepOverlay,
    /// The request this step will send.
    pub request: GatewayRequestMessages,
    /// The child deliveries that request carries.
    pub parent_delivery: ParentTurnDeliveryState,
}

/// Opens step `step` of the turn, counting from zero.
///
/// # Errors
///
/// [`TurnCancelledError`] when the person stopped the turn before this step began.
/// The stop is written down here and the turn is left for the caller to record,
/// because the caller is what owns the turn's one ending.
pub async fn open_step(
    seams: StepOpeningSeams<'_>,
    state: &mut TurnLoopState,
    turn: TurnId,
    step: usize,
    input: StepRequestInput<'_>,
    parent_turn: Option<PreparedParentTurnContext>,
) -> Result<OpenedStep, TurnCancelledError> {
    let StepOpeningSeams {
        config,
        tracer,
        surface,
        contract_guidance,
        time_guidance,
        step_guidance,
        report_due,
    } = seams;
    let opening = state.begin_step(config, turn, step, report_due, input.within_turn_suffix, tracer);
    if config.cancel.is_cancelled() {
        trace_cancel_observed(tracer, opening.context, false);
        return Err(TurnCancelledError);
    }
    let mut overlay = step_overlay(&config.preamble, opening.last_word, surface, parent_turn).await;
    let parent_delivery = overlay.take_parent_turn_delivery();
    // A last word carries everything the model is told about why it is the
    // last, so the time and step notes it would repeat are left off.
    let pacing = opening.last_word.is_none();
    let time_guidance = time_guidance.filter(|_| pacing);
    let step_guidance = step_guidance.filter(|_| pacing);
    for guidance in [contract_guidance, time_guidance, step_guidance].into_iter().flatten() {
        overlay.append_guidance(guidance);
    }
    let captured = input.within_turn_suffix.iter().rev().find_map(|message| match message {
        Message::ContextNote { note } => match &note.kind {
            trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(snapshot) => Some(snapshot.clone()),
            _ => None,
        },
        Message::ContextSnapshot { snapshot } => Some(snapshot.clone()),
        _ => None,
    });
    let mut suffix = input.within_turn_suffix.to_vec();
    if let Some(mut observed) = captured {
        let runtime: Vec<_> = overlay.messages.drain(overlay.runtime_range.clone()).collect();
        let current = runtime
            .iter()
            .filter_map(|message| match message {
                Message::System { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        if observed.current != current {
            observed.current = current;
            overlay.context_updates.push(Message::ContextNote {
                note: trogonai_harness_types::context_note::ContextNote {
                    kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(observed),
                    sources: Vec::new(),
                    text: String::new(),
                },
            });
        }
        overlay.context_updates.extend(
            runtime
                .into_iter()
                .filter(|message| matches!(message, Message::ContextNote { .. })),
        );
    }
    overlay.messages.retain(|message| {
        if matches!(message, Message::ContextNote { .. }) {
            overlay.context_updates.push(message.clone());
            false
        } else {
            true
        }
    });
    suffix.extend_from_slice(&overlay.context_updates);
    let request = state.open_request(
        config,
        &overlay,
        StepRequestInput {
            within_turn_suffix: &suffix,
            ..input
        },
        tracer,
    );
    Ok(OpenedStep {
        opening,
        overlay,
        request,
        parent_delivery,
    })
}

/// What a step does with the answer its request came back with.
///
/// Each one ends the turn on a different word, and none of them can be answered from what the
/// next one looks at, so the whole decision is settled once, here, and acted on where the
/// turn's ending is owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerVerdict {
    /// The answer is one the step can act on.
    Usable,
    /// The answer itself cannot be used, whatever it asked for.
    Unusable(UnusableAnswer),
    /// A last word arrived asking for the tools it was told to skip.
    LastWordCalledTools(LastWord),
    /// The calls the answer asked for will not be run.
    Refused(RefusedCalls),
}

impl AnswerVerdict {
    /// Reads an answer against everything that would stop a step using it.
    ///
    /// `turn_messages` is the turn so far, which the answer's calls must not
    /// reuse an identity from.
    #[must_use]
    pub fn of(
        answer: &ProviderCompletion,
        turn_messages: &[Message],
        vision: VisionMode,
        last_word: Option<LastWord>,
    ) -> Self {
        if let Some(unusable) = UnusableAnswer::of(answer, vision) {
            return Self::Unusable(unusable);
        }
        if let Some(last_word) = last_word
            && !answer.tool_calls.is_empty()
        {
            return Self::LastWordCalledTools(last_word);
        }
        if let Some(refused) = RefusedCalls::of(answer, turn_messages) {
            return Self::Refused(refused);
        }
        Self::Usable
    }

    /// How the turn's one finish line names this ending, when it ends the turn.
    #[must_use]
    pub const fn outcome(self) -> Option<PromptOutcome> {
        match self {
            Self::Usable => None,
            Self::Unusable(unusable) => Some(unusable.outcome()),
            Self::LastWordCalledTools(last_word) => Some(last_word.trace_outcome()),
            Self::Refused(refused) => Some(refused.outcome()),
        }
    }
}

/// What a step's own stream put in front of a person while it ran.
///
/// They travel together and are only ever read together, so they are one value here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamVisibility {
    /// Anything the person could see arrived.
    pub saw_visible_text: bool,
    /// The model began naming a call.
    pub saw_tool_start: bool,
    /// Something visible arrived after that call was named.
    pub saw_visible_text_after_tool_start: bool,
}

impl StreamVisibility {
    /// What this stream showed.
    #[must_use]
    pub const fn of(stream: &StreamChunkContext<'_>) -> Self {
        Self {
            saw_visible_text: stream.saw_visible_text(),
            saw_tool_start: stream.saw_tool_start(),
            saw_visible_text_after_tool_start: stream.saw_visible_text_after_tool_start(),
        }
    }
}

/// What a step showed, in the terms the drawing blocks are decided in.
///
/// A step counts as having said something when it streamed something visible or
/// when the answer carries text that is not only blank space, and as having
/// asked for something visible when any of its calls is a tool the person sees
/// rather than a question put to them.
#[must_use]
pub fn observe_step(
    registry: &Registry,
    visibility: StreamVisibility,
    answer: &ProviderCompletion,
) -> ToolPresentationGroupObservation {
    let has_visible_tool_calls = answer
        .tool_calls
        .iter()
        .any(|call| activity_kind_for_call(registry, call) != ToolActivityKind::Ask);
    let has_visible_text = visibility.saw_visible_text
        || answer
            .content
            .as_deref()
            .is_some_and(|content| !content.trim_matches(TRIMMED).is_empty());
    ToolPresentationGroupObservation {
        has_visible_tool_calls,
        has_visible_text,
        saw_tool_start: visibility.saw_tool_start,
        saw_visible_text_after_tool_start: visibility.saw_visible_text_after_tool_start,
    }
}

/// Settles which block this step's tool rows are drawn in.
///
/// Both the rows this step opens and the block the next step continues into
/// come out of one decision, so both are written here rather than left to two
/// callers to keep in step with each other.
pub fn settle_presentation_group(
    tracer: &Tracer,
    context: TraceContext,
    active_group: &mut Option<ToolPresentationGroupId>,
    statuses: &mut ProvisionalToolStatuses,
    turn: TurnId,
    step: StepId,
    observation: ToolPresentationGroupObservation,
) {
    let transition =
        transition_presentation_group(*active_group, statuses.presentation_group(), turn, step, observation);
    statuses.draw_in(transition.tool_group);
    *active_group = transition.active_group;
    trace_event!(
        tracer,
        AGENT_TRACE_SCOPE,
        "tool_presentation_group",
        context,
        "anchor_step_id={} visible_tool_calls={} saw_tool_start={} visible_text={} saw_visible_text_after_tool_start={}",
        active_group.map_or(0, |group| group.anchor_step.get()),
        observation.has_visible_tool_calls,
        observation.saw_tool_start,
        observation.has_visible_text,
        observation.saw_visible_text_after_tool_start,
    );
}

/// Records what the model sent back, before anything is done about it.
pub fn trace_step_completion(tracer: &Tracer, context: TraceContext, step: usize, answer: &ProviderCompletion) {
    let Some(finish_reason) = answer.finish_reason else {
        return;
    };
    let content_bytes = answer.content.as_deref().map_or(0, str::len);
    trace_log!(
        tracer,
        AGENT_TRACE_SCOPE,
        "step completion step={} content_bytes={} tool_calls={} finish_reason={}",
        step + 1,
        content_bytes,
        answer.tool_calls.len(),
        finish_reason.label(),
    );
    trace_event!(
        tracer,
        AGENT_TRACE_SCOPE,
        "assistant_completion",
        context,
        "content_bytes={} tool_call_count={} finish_reason={}",
        content_bytes,
        answer.tool_calls.len(),
        finish_reason.label(),
    );
}

/// What ending a turn on the provider's length limit reaches.
pub struct LengthLimitedSeams<'a> {
    /// What the turn's record is timed against.
    pub clock: &'a dyn Clock,
    /// Where a person is handed the text of the turn.
    pub text: &'a dyn TextEmitter,
    /// Where the ending's account of itself goes.
    pub tracer: &'a Tracer,
    /// Which turn and step the ending belongs to.
    pub context: TraceContext,
}

/// The answer a step was left with when the provider stopped mid-call.
pub struct LengthLimitedAnswer<'a> {
    /// What the user asked, which the history keeps beside the answer.
    pub user: UserTurn,
    /// What came back, calls and all.
    pub answer: &'a ProviderCompletion,
    /// How much of the answer the person had already been shown.
    pub streamed_text_len: usize,
    /// What the turn had said and done by the time the limit landed.
    pub current_turn_messages: &'a [Message],
}

/// Ends a turn whose answer ran out of room in the middle of asking for tools.
///
/// The calls cannot be run: the provider stopped writing them, so what arrived
/// is an unfinished request rather than a request. The person is shown how far
/// the answer got and why it stopped, and the turn ends on both together.
///
/// It is written once here, because joining an absent earlier answer to the blocked text is the
/// blocked text.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn finish_length_limited_turn(
    seams: LengthLimitedSeams<'_>,
    finalization: &mut TurnFinalizationGuard<'_>,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    blocked: LengthLimitedAnswer<'_>,
) -> Result<(), FinalizationError> {
    let blocked_text =
        finish_length_limited_tool_call_completion(seams.text, blocked.answer, blocked.streamed_text_len).await;
    if let Some(finish_reason) = blocked.answer.finish_reason {
        trace_event!(
            seams.tracer,
            AGENT_TRACE_SCOPE,
            "provider_completion_blocked",
            seams.context,
            "finish_reason={} tool_calls={}",
            finish_reason.label(),
            blocked.answer.tool_calls.len(),
        );
    }
    if stop.retained_candidate.is_some() {
        stop.terminal_materializing = true;
    }
    let execution = build_execution_memory(seams.clock, blocked.current_turn_messages)?;
    finish_retained_assistant_terminal(
        finalization,
        AssistantTerminal {
            user: blocked.user,
            assistant_text: blocked_text,
            provider_replay: None,
            execution,
            summary: Some(summary.finish(seams.clock)),
            outcome: TurnPresentationOutcome::Failed,
            disposition: Some(Disposition::LengthLimited),
            trace_outcome: PromptOutcome::ProviderLength,
        },
        stop.retained_candidate.as_deref(),
        finish_trace,
    )
    .await?;
    Ok(())
}

/// How far the answer got, as far as anyone watching could tell.
///
/// What a step is judged on is the text the model streamed; a step that
/// streamed nothing is judged on whatever the answer itself came back holding.
#[must_use]
pub fn answer_so_far<'a>(streamed_text: &'a str, answer: &'a ProviderCompletion) -> &'a str {
    if streamed_text.is_empty() {
        answer.content.as_deref().unwrap_or_default()
    } else {
        streamed_text
    }
}

/// What a step that asked for no tools does with itself.
///
/// Each is about a step that said nothing, and is settled before the turn is allowed to end on
/// it, so they are answered together here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilentStepEnding {
    /// A last word said nothing, which ends the turn on that last word's
    /// fallback: the block for recovery, the step limit for a wrap-up.
    LastWordFellThrough(LastWord),
    /// A last word said nothing, and is asked for once more.
    LastWordAskedAgain(LastWord),
    /// The model is asked to say what it did, because it ran tools and then ended without a word.
    AsksForAnAccount,
    /// The turn ends on what the model wrote.
    Settles,
}

impl SilentStepEnding {
    /// What this step does, given how far its answer got.
    ///
    /// A turn asks for an account, or for a silent last word again, at most once each, and only
    /// when `can_continue`: with no step left, a last word's ask would end the turn on the step
    /// limit instead of its own fallback, and an account's ask would fail a turn that otherwise
    /// completes.
    pub fn of(
        silent: &mut SilentAsks,
        said: &str,
        disposition: Disposition,
        last_word: Option<LastWord>,
        can_continue: bool,
        ran_tools: bool,
    ) -> Self {
        let spoke = !said.trim_matches(TRIMMED).is_empty();
        if let Some(last_word) = last_word
            && !spoke
        {
            return if can_continue && silent.reasks(last_word) {
                Self::LastWordAskedAgain(last_word)
            } else {
                Self::LastWordFellThrough(last_word)
            };
        }
        if can_continue && silent.asks_for_a_summary(disposition == Disposition::Completed, spoke, ran_tools) {
            return Self::AsksForAnAccount;
        }
        Self::Settles
    }
}

/// Why a turn holds where it is rather than spending another request.
///
/// Both write the same record and end the turn the same way, and differ only in what the record
/// says went wrong, so they are one ending named by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptHold {
    /// A person asked the turn to hold.
    Asked,
    /// The turn has spent every request it was allowed.
    OutOfRequests,
}

impl AttemptHold {
    /// Whether this attempt goes out at all.
    ///
    /// A person who asked the turn to hold is answered before the budget is
    /// even looked at, because holding is what they asked for.
    #[must_use]
    pub const fn of(pause_requested: bool, plan: &TurnRecoveryPlan) -> Option<Self> {
        if pause_requested {
            return Some(Self::Asked);
        }
        if plan.attempt >= plan.attempt_limit {
            return Some(Self::OutOfRequests);
        }
        None
    }
}

/// What a turn holding before an attempt has to show for itself.
pub struct HeldTurn {
    /// Why it is holding.
    pub hold: AttemptHold,
    /// What the turn had said before it stopped.
    pub assistant_source: String,
    /// The route its requests were going out on.
    pub route: RecoveryRoute,
    /// What a person was last told went wrong, when anything said so.
    pub latest_diagnostic: Option<ModelFailureDiagnostic>,
}

/// Holds the turn before an attempt goes out, for a person to take up later.
///
/// The plan is moved to say the turn is holding before the record is written,
/// so that what a person resumes into is the turn as it actually stands rather
/// than the turn as it was before it gave up.
///
/// # Errors
///
/// [`PauseFailedError`] when the record could not be kept, or when the turn could
/// not be recorded as ended.
pub async fn hold_before_attempt(
    seams: PauseSeams<'_, '_, '_>,
    plan: &mut TurnRecoveryPlan,
    turn: InterruptedTurn<'_>,
    held: HeldTurn,
) -> Result<(), PauseFailedError> {
    plan.strategy = Some(Strategy::Pause);
    let diagnostic = match held.hold {
        AttemptHold::Asked => held.latest_diagnostic,
        AttemptHold::OutOfRequests => {
            plan.cause = FailureCause::RequestLimitReached;
            Some(default_recovery_diagnostic(FailureCause::RequestLimitReached))
        }
    };
    pause_turn(
        seams,
        turn,
        PausedTurn {
            cause: plan.cause,
            tool_state: plan.tool_evidence,
            assistant_source: held.assistant_source,
            route: held.route,
            attempts: RecoveryAttempts::new(plan.attempt_limit, plan.attempt),
            required_action: paused_required_action(plan.tool_evidence),
            diagnostic,
        },
    )
    .await
}

#[cfg(test)]
mod tests;
