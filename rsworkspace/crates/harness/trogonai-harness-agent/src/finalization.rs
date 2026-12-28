//! The one place a turn is allowed to end.

use async_trait::async_trait;
use trogonai_harness_contracts::hook::join_visible_segments;
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{trace_event, trace_log};
use trogonai_harness_types::chat::{Message, ProviderReplay};
use trogonai_harness_types::context_note::ContextNoteKind;
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{ContentHash, Disposition, TurnId, TurnPresentationOutcome, TurnSummary};

use crate::execution_memory::ExecutionMemoryError;
use crate::lifecycle::{LifecycleContext, PostTurnEndCheckpoint, dispatch_post_turn_end_checkpoint};
use crate::loop_state::CommonStopState;
use crate::runtime_deps::{TextEmission, TextEmitter};
use crate::runtime_execution_memory::build_execution_memory;
use crate::telemetry::TurnSummaryAccumulator;
use crate::turn_telemetry::TurnTelemetry;

use crate::constants::{AGENT_TRACE_SCOPE, TRIMMED};

/// How a turn ended, as the trace names it.
///
/// It is a closed set: a spelling nothing recognises is a turn nobody can account for later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptOutcome {
    /// The turn ended on what the model wrote.
    Assistant,
    /// The turn left its work running in the background.
    Background,
    /// The caller stopped it.
    Cancelled,
    /// The provider stopped the answer on its own content rules.
    ContentFilter,
    /// The model asked for the same call twice in one step.
    DuplicateToolIdentity,
    /// The provider completed without an answer or current-turn work.
    EmptyResponse,
    /// Tool rounds stopped adding observable evidence.
    ToolProgressStalled,
    /// A running operation was observed without new output for longer than the turn may wait.
    LiveOperationWaitExceeded,
    /// It failed for a reason with no better name.
    Error,
    /// The gateway answered with a status the turn could not go on from.
    HttpError,
    /// A person interrupted it.
    Interrupted,
    /// The model finished on tool calls it had not made.
    InvalidToolFinish,
    /// A provider-executed result did not read back.
    MalformedProviderResult,
    /// A tool call's arguments were not one complete JSON document.
    MalformedProviderToolArguments,
    /// A tool call named itself with something unusable.
    MalformedToolIdentity,
    /// The turn fell back to a local route after a permission recovery.
    PermissionRecoveryFallback,
    /// The provider reported a failure of its own.
    ProviderError,
    /// The provider may have processed the request before the response was lost.
    ProviderOutcomeUnknown,
    /// The answer hit the provider's own length ceiling.
    ProviderLength,
    /// A recovery is waiting on a person.
    RecoveryPaused,
    /// Recovery stopped because the exchange kept failing at the same point.
    RecoveryStalled,
    /// The model owed a Vision call and did not make one.
    RequiredVisionCallMissing,
    /// A route recovery gave up.
    RouteRecoveryStopped,
    /// The turn ran out of steps.
    StepLimit,
    /// The turn's replies used every token its budget allows.
    TokenLimit,
    /// A subagent's report fell due and it gave none.
    ReportDue,
    /// The answer stopped arriving partway through.
    StreamInterrupted,
    /// The same terminal call was corrected and rejected again.
    TerminalValidationRetry,
    /// Queued steering could not join the active turn and runs as its own turn.
    SteeringHandoff,
    /// A tool call named itself at a length no conversation record could hold.
    UnstorableToolIdentity,
    /// The model claimed completion and the task contract did not hold.
    ContractUnmet,
}

impl PromptOutcome {
    /// The word the trace records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Background => "background",
            Self::Cancelled => "cancelled",
            Self::ContentFilter => "content_filter",
            Self::DuplicateToolIdentity => "duplicate_tool_identity",
            Self::EmptyResponse => "empty_response",
            Self::ToolProgressStalled => "tool_progress_stalled",
            Self::LiveOperationWaitExceeded => "live_operation_wait_exceeded",
            Self::Error => "error",
            Self::HttpError => "http_error",
            Self::Interrupted => "interrupted",
            Self::InvalidToolFinish => "invalid_tool_finish",
            Self::MalformedProviderResult => "malformed_provider_result",
            Self::MalformedProviderToolArguments => "malformed_provider_tool_arguments",
            Self::MalformedToolIdentity => "malformed_tool_identity",
            Self::PermissionRecoveryFallback => "permission_recovery_fallback",
            Self::ProviderError => "provider_error",
            Self::ProviderOutcomeUnknown => "provider_outcome_unknown",
            Self::ProviderLength => "provider_length",
            Self::RecoveryPaused => "recovery_paused",
            Self::RecoveryStalled => "recovery_stalled",
            Self::RequiredVisionCallMissing => "required_vision_call_missing",
            Self::RouteRecoveryStopped => "route_recovery_stopped",
            Self::ReportDue => "report_due",
            Self::StepLimit => "step_limit",
            Self::TokenLimit => "token_limit",
            Self::StreamInterrupted => "stream_interrupted",
            Self::TerminalValidationRetry => "terminal_validation_retry",
            Self::SteeringHandoff => "steering_handoff",
            Self::UnstorableToolIdentity => "unstorable_tool_identity",
            Self::ContractUnmet => "contract_unmet",
        }
    }
}

/// The one line a turn writes about how it ended.
///
/// Several paths out of the turn loop reach for it, and the first one to arrive
/// is the one that was true: a later path is describing the state the first one
/// left, not a second ending.
pub struct PromptFinishTrace<'a> {
    tracer: &'a Tracer,
    context: TraceContext,
    emitted: bool,
    closing: Option<&'a dyn TurnClosing>,
    telemetry: Option<&'a TurnTelemetry>,
}

impl<'a> PromptFinishTrace<'a> {
    /// Opens the account for a turn whose ending is traced under `context`.
    #[must_use]
    pub const fn new(tracer: &'a Tracer, context: TraceContext) -> Self {
        Self {
            tracer,
            context,
            emitted: false,
            closing: None,
            telemetry: None,
        }
    }

    /// Also tells `closing` how the turn ended, through
    /// [`TurnClosing::record_stop`], the one time the trace is written.
    #[must_use]
    pub const fn reporting_to(mut self, closing: &'a dyn TurnClosing) -> Self {
        self.closing = Some(closing);
        self
    }

    /// Also reports the ending as the close of the turn's span, the one time
    /// the trace is written.
    #[must_use]
    pub const fn with_telemetry(mut self, telemetry: Option<&'a TurnTelemetry>) -> Self {
        self.telemetry = telemetry;
        self
    }

    /// Records how the turn ended, the first time anybody says.
    pub fn finish(&mut self, outcome: PromptOutcome) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        if let Some(closing) = self.closing {
            closing.record_stop(outcome);
        }
        if let Some(telemetry) = self.telemetry {
            telemetry.finished(outcome);
        }
        let outcome_kind = outcome.label();
        trace_event!(
            self.tracer,
            AGENT_TRACE_SCOPE,
            "prompt_finish",
            self.context,
            "outcome_kind={outcome_kind}"
        );
    }

    /// Whether the turn has already said how it ended.
    #[must_use]
    pub const fn emitted(&self) -> bool {
        self.emitted
    }
}

/// Where a turn goes once it has ended.
///
/// Only these three end a turn, and a caller that can end a turn should not thereby be able to
/// run a tool.
#[async_trait(?Send)]
pub trait TurnClosing {
    /// Hears why the turn stopped, once, as its trace records it.
    ///
    /// [`TurnPresentationOutcome`] says only that a turn failed; a caller
    /// that must tell a step cap from a provider error reads this instead.
    /// Nothing about ending the turn depends on it, so the default ignores it.
    fn record_stop(&self, _outcome: PromptOutcome) {}

    /// Records that this turn is over.
    ///
    /// # Errors
    ///
    /// [`TurnClosingError`] when the turn could not be recorded as ended, which
    /// is fatal to the turn: nothing further may be published about it.
    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError>;

    /// Hears how the turn is about to end, before the history is offered it.
    ///
    /// For a caller that stores the ending with the turn. The turn is not
    /// over until [`Self::finalize_turn`], so the default ignores it.
    fn note_ending(&self, _outcome: TurnPresentationOutcome, _disposition: Option<Disposition>) {}

    /// Offers the ended turn to the history.
    ///
    /// # Errors
    ///
    /// [`TurnClosingError`] when the history would not take it.
    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError>;

    /// Publishes the ended turn to whoever is watching.
    ///
    /// # Errors
    ///
    /// [`TurnClosingError`] when it could not be published.
    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError>;

    /// Notes why a turn is about to end as failed, when its outcome alone does not say.
    fn record_failed_turn_cause(&self, cause: FailedTurnCause) {
        let _ = cause;
    }
}

/// Why a failed turn stopped, for a caller that must tell the reasons apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedTurnCause {
    /// Its tool steps kept producing evidence it had already seen.
    ToolProgressStalled,
    /// It waited on a running operation that reported nothing new for too long.
    LiveOperationWaitExceeded,
    /// It spent every step its budget allows without finishing.
    StepLimitReached,
    /// Its replies used every token its budget or a session ceiling allows.
    TokenLimitReached,
    /// Its report fell due and it gave none.
    ReportDue,
}

impl FailedTurnCause {
    /// The cause a failed turn ending as `outcome` reports, when that outcome is one a caller
    /// must tell apart.
    ///
    /// It is derived rather than carried beside the outcome so the two cannot disagree.
    #[must_use]
    pub const fn from_outcome(outcome: PromptOutcome) -> Option<Self> {
        match outcome {
            PromptOutcome::ToolProgressStalled => Some(Self::ToolProgressStalled),
            PromptOutcome::LiveOperationWaitExceeded => Some(Self::LiveOperationWaitExceeded),
            PromptOutcome::StepLimit => Some(Self::StepLimitReached),
            PromptOutcome::TokenLimit => Some(Self::TokenLimitReached),
            PromptOutcome::ReportDue => Some(Self::ReportDue),
            _ => None,
        }
    }
}

/// Why a turn could not be closed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TurnClosingError(String);

impl TurnClosingError {
    /// Says why.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// Why a turn could not be brought to an end.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FinalizationError {
    /// The turn could not be closed.
    #[error(transparent)]
    Closing(#[from] TurnClosingError),
    /// What the turn did could not be read back into a record.
    #[error(transparent)]
    Execution(#[from] ExecutionMemoryError),
}

/// How far a turn has got towards ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizationState {
    /// It has not ended yet.
    Open,
    /// It ended, and was recorded as ended.
    Emitted,
    /// It tried to end and could not, so nothing more may be said about it.
    Fatal,
}

impl FinalizationState {
    const fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Emitted => "emitted",
            Self::Fatal => "fatal",
        }
    }
}

/// Where a turn returns terminal leases it tracked.
#[async_trait(?Send)]
pub trait AgentTerminalLeaseReleaser {
    /// Releases one session lease the turn held.
    ///
    /// # Errors
    ///
    /// [`TurnClosingError`] when the lease could not be released. A failure is
    /// traced and does not stop the turn from ending.
    async fn release_agent_terminal_lease(&self, session_id: &str) -> Result<(), TurnClosingError>;
}

/// What a stopped turn shows versus what the history keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalText {
    /// What the history records.
    pub history: String,
    /// What the person was shown, when it differs from history.
    pub presentation: Option<String>,
}

/// Joins what the turn had settled on with what arrived after it for display.
///
/// The candidate is already retained as an original response. History borrows
/// only the current partial; the caller owns the joined presentation.
#[must_use]
pub fn stop_terminal_text(candidate: Option<&str>, current: Option<&str>) -> TerminalText {
    TerminalText {
        history: current.unwrap_or("").to_owned(),
        presentation: candidate.map(|_| join_visible_segments(candidate, current)),
    }
}

/// Ends a turn once.
pub struct TurnFinalizationGuard<'a> {
    closing: &'a dyn TurnClosing,
    tracer: &'a Tracer,
    turn: TurnId,
    lifecycle: LifecycleContext<'a>,
    state: FinalizationState,
    lease_releaser: Option<&'a dyn AgentTerminalLeaseReleaser>,
    agent_terminal_leases: Vec<String>,
    definition: Option<ContentHash>,
}

impl<'a> TurnFinalizationGuard<'a> {
    /// Takes charge of ending `turn`.
    #[must_use]
    pub const fn new(
        closing: &'a dyn TurnClosing,
        tracer: &'a Tracer,
        turn: TurnId,
        lifecycle: LifecycleContext<'a>,
    ) -> Self {
        Self {
            closing,
            tracer,
            turn,
            lifecycle,
            state: FinalizationState::Open,
            lease_releaser: None,
            agent_terminal_leases: Vec::new(),
            definition: None,
        }
    }

    /// Records `definition` on the history turn this guard ends the turn with.
    #[must_use]
    pub const fn under_definition(mut self, definition: Option<ContentHash>) -> Self {
        self.definition = definition;
        self
    }

    /// The definition the turn ran under, as its history turn records it.
    #[must_use]
    pub const fn definition(&self) -> Option<ContentHash> {
        self.definition
    }

    /// Releases terminal leases through `releaser` when the turn ends.
    #[must_use]
    pub const fn with_terminal_leases(mut self, releaser: &'a dyn AgentTerminalLeaseReleaser) -> Self {
        self.lease_releaser = Some(releaser);
        self
    }

    /// Remembers one session lease to release when the turn ends.
    pub fn track_agent_terminal_lease(&mut self, session_id: &str) {
        if self.agent_terminal_leases.iter().any(|tracked| tracked == session_id) {
            return;
        }
        self.agent_terminal_leases.push(session_id.to_owned());
    }

    /// Drops a session lease before the turn ends, without releasing it.
    pub fn remove_agent_terminal_lease(&mut self, session_id: &str) {
        if let Some(index) = self
            .agent_terminal_leases
            .iter()
            .position(|tracked| tracked == session_id)
        {
            self.agent_terminal_leases.swap_remove(index);
        }
    }

    async fn cleanup_agent_terminal_leases(&self) {
        let Some(releaser) = self.lease_releaser else {
            return;
        };
        for session_id in &self.agent_terminal_leases {
            if let Err(error) = releaser.release_agent_terminal_lease(session_id).await {
                let turn_id = self.turn.get();
                trace_log!(
                    self.tracer,
                    "terminal",
                    "turn lease cleanup failed turn_id={turn_id} session_id={session_id} err={error}"
                );
            }
        }
    }

    /// How far this turn has got towards ending.
    #[must_use]
    pub const fn state(&self) -> FinalizationState {
        self.state
    }

    /// Where this turn goes once it has ended.
    #[must_use]
    pub const fn closing(&self) -> &'a dyn TurnClosing {
        self.closing
    }

    /// Ends the turn, if it has not ended already.
    ///
    /// A second call is a trace line and nothing else. The `PostTurnEnd` hook
    /// fires after the turn is published and whether or not publishing worked,
    /// because by then the turn has ended either way.
    ///
    /// # Errors
    ///
    /// [`TurnClosingError`] when the turn could not be recorded as ended, or
    /// when the ended turn could not be published.
    pub async fn finish(
        &mut self,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
        finished: Option<FinishedPrompt>,
    ) -> Result<(), TurnClosingError> {
        if self.state != FinalizationState::Open {
            let turn_id = self.turn.get();
            let state = self.state.label();
            trace_log!(
                self.tracer,
                AGENT_TRACE_SCOPE,
                "duplicate turn finalization ignored turn_id={turn_id} state={state}"
            );
            return Ok(());
        }

        self.cleanup_agent_terminal_leases().await;

        if let Err(error) = self.closing.finalize_turn(self.turn, outcome, disposition).await {
            self.state = FinalizationState::Fatal;
            return Err(error);
        }
        self.state = FinalizationState::Emitted;

        let published = match finished {
            Some(mut finished) => {
                finished.terminal_outcome = Some(outcome);
                self.closing.publish_finished_prompt(finished).await
            }
            None => Ok(()),
        };
        dispatch_post_turn_end_checkpoint(
            &self.lifecycle,
            PostTurnEndCheckpoint {
                turn: self.turn,
                outcome,
                provider_disposition: disposition,
            },
        )
        .await;
        published
    }
}

/// Ends a turn that has stopped retrying and is waiting on a person.
///
/// A paused turn is over as far as the loop is concerned, so it ends here
/// rather than being left open for a resumption that may never come. The line
/// saying why is the caller's to push, which is what keeps this to the ending
/// itself.
///
/// # Errors
///
/// [`TurnClosingError`] when the turn could not be recorded as ended.
pub async fn finish_recovery_paused(
    finalization: &mut TurnFinalizationGuard<'_>,
    finish_trace: &mut PromptFinishTrace<'_>,
) -> Result<(), TurnClosingError> {
    finalization.finish(TurnPresentationOutcome::Paused, None, None).await?;
    finish_trace.finish(PromptOutcome::RecoveryPaused);
    Ok(())
}

/// A turn ending on what the model said and what the turn did.
pub struct AssistantTerminal {
    /// What the user asked, which the history keeps beside the answer.
    pub user: UserTurn,
    /// What the model said, which is empty when it said nothing.
    pub assistant_text: String,
    /// Provider-owned response parts for this exact assistant text.
    pub provider_replay: Option<ProviderReplay>,
    /// What the turn did on the way.
    pub execution: ExecutionMemory,
    /// What the turn cost, when it was measured.
    pub summary: Option<TurnSummary>,
    /// How it ended, as a surface would say it.
    pub outcome: TurnPresentationOutcome,
    /// How the provider settled it, when a provider was involved.
    pub disposition: Option<Disposition>,
    /// How the trace names the ending.
    pub trace_outcome: PromptOutcome,
}

/// Ends a turn on an assistant answer, offering it to the history first.
///
/// The history is offered the turn before the turn is closed, so that a history
/// that will not take it is still a turn that ended: the failure comes back
/// after the ending rather than instead of it.
///
/// # Errors
///
/// [`TurnClosingError`] from closing the turn, or from the history refusing it.
pub async fn finish_assistant_terminal(
    finalization: &mut TurnFinalizationGuard<'_>,
    terminal: AssistantTerminal,
    finish_trace: &mut PromptFinishTrace<'_>,
) -> Result<(), TurnClosingError> {
    finish_assistant_terminal_with_presentation(finalization, terminal, None, finish_trace).await
}

/// Ends a turn without replaying a retained Stop candidate a second time.
///
/// # Errors
///
/// [`TurnClosingError`] from closing the turn, or from the history refusing it.
pub async fn finish_retained_assistant_terminal(
    finalization: &mut TurnFinalizationGuard<'_>,
    mut terminal: AssistantTerminal,
    candidate: Option<&str>,
    finish_trace: &mut PromptFinishTrace<'_>,
) -> Result<(), TurnClosingError> {
    let retained = candidate.is_some_and(|candidate| {
        terminal.execution.tool_steps.iter().any(|step| {
            step.tool_calls.is_empty() && step.provider_replay.is_some() && step.assistant.as_deref() == Some(candidate)
        })
    });
    let presentation = if retained {
        Some(join_visible_segments(candidate, Some(&terminal.assistant_text)))
    } else {
        terminal.assistant_text = join_visible_segments(candidate, Some(&terminal.assistant_text));
        None
    };
    finish_assistant_terminal_with_presentation(finalization, terminal, presentation, finish_trace).await
}

async fn finish_assistant_terminal_with_presentation(
    finalization: &mut TurnFinalizationGuard<'_>,
    terminal: AssistantTerminal,
    presentation: Option<String>,
    finish_trace: &mut PromptFinishTrace<'_>,
) -> Result<(), TurnClosingError> {
    let AssistantTerminal {
        user,
        assistant_text,
        provider_replay,
        execution,
        summary,
        outcome,
        disposition,
        trace_outcome,
    } = terminal;
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: finalization.definition(),
        user,
        assistant: assistant_text,
        execution,
        provider_replay,
    }));
    finish_on_history_turn(
        finalization,
        TerminalTurn {
            turn,
            presentation,
            summary,
            outcome,
            disposition,
            trace_outcome,
        },
        finish_trace,
    )
    .await
}

struct TerminalTurn {
    turn: HistoryTurn,
    presentation: Option<String>,
    summary: Option<TurnSummary>,
    outcome: TurnPresentationOutcome,
    disposition: Option<Disposition>,
    trace_outcome: PromptOutcome,
}

/// Says how a turn ended, offers it to the history, and ends it.
///
/// The order is the whole of it, so both kinds of ending share one copy. The
/// closer hears why the turn stopped before the history keeps the turn, so
/// what it keeps answers a retried prompt the way the first one was answered.
/// A history that will not take the turn must not be the reason the turn
/// stays open, so the refusal is carried past the ending and returned after it.
async fn finish_on_history_turn(
    finalization: &mut TurnFinalizationGuard<'_>,
    terminal: TerminalTurn,
    finish_trace: &mut PromptFinishTrace<'_>,
) -> Result<(), TurnClosingError> {
    let TerminalTurn {
        turn,
        presentation,
        summary,
        outcome,
        disposition,
        trace_outcome,
    } = terminal;
    let finished = FinishedPrompt {
        summary,
        presentation_text: presentation,
        ..FinishedPrompt::new(turn.clone())
    };

    finish_trace.finish(trace_outcome);
    finalization.closing().note_ending(outcome, disposition);
    let propagated = finalization.closing().propagate_history_turn(turn).await;
    finalization.finish(outcome, disposition, Some(finished)).await?;
    propagated
}

/// Ends a turn that had nothing to say but did do something.
///
/// A turn that ran tools and then failed is not an empty turn: what it did is
/// the part a later turn is checked against. A turn that did nothing at all is
/// left for the caller to end its own way, which is what the [`false`] says.
/// Every caller reaches here having found nothing to show, so the answer they
/// hand over is the empty one.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn finish_execution_only_failure_if_needed(
    finalization: &mut TurnFinalizationGuard<'_>,
    clock: &dyn Clock,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    failed: FailedAnswer<'_>,
) -> Result<bool, FinalizationError> {
    let execution = build_execution_memory(clock, failed.current_turn_messages)?;
    // Initial context and runtime guidance describe admission, not work the turn
    // performed. Every turn is admitted with guidance, so counting it would keep
    // the input of a turn whose only request was refused.
    if execution.tool_steps.is_empty()
        && execution.files.is_empty()
        && execution.steering.is_empty()
        && execution
            .context_notes
            .iter()
            .all(|persisted| persisted.note.kind == ContextNoteKind::RuntimeGuidance)
        && execution.external_observations.is_empty()
    {
        return Ok(false);
    }
    stop.terminal_materializing = true;
    finish_retained_assistant_terminal(
        finalization,
        AssistantTerminal {
            user: failed.user,
            assistant_text: failed.assistant_text,
            provider_replay: None,
            execution,
            summary: Some(summary.finish(clock)),
            outcome: TurnPresentationOutcome::Failed,
            disposition: None,
            trace_outcome: failed.trace_outcome,
        },
        stop.retained_candidate.as_deref(),
        finish_trace,
    )
    .await?;
    Ok(true)
}

/// The answer a turn that failed is left ending on.
pub struct FailedAnswer<'a> {
    /// What the user asked, which the history keeps beside the answer.
    pub user: UserTurn,
    /// What followed the retained Stop candidate, which may be nothing.
    pub assistant_text: String,
    /// The turn so far, which is where the record of what ran comes from.
    pub current_turn_messages: &'a [Message],
    /// How the trace names the ending.
    pub trace_outcome: PromptOutcome,
}

/// Ends a failed turn on the answer it is left with.
///
/// Both of those are arguments here, so the ending itself is written once.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn finish_failed_answer(
    finalization: &mut TurnFinalizationGuard<'_>,
    clock: &dyn Clock,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    failed: FailedAnswer<'_>,
) -> Result<(), FinalizationError> {
    stop.terminal_materializing = true;
    let execution = build_execution_memory(clock, failed.current_turn_messages)?;
    finish_retained_assistant_terminal(
        finalization,
        AssistantTerminal {
            user: failed.user,
            assistant_text: failed.assistant_text,
            provider_replay: None,
            execution,
            summary: Some(summary.finish(clock)),
            outcome: TurnPresentationOutcome::Failed,
            disposition: None,
            trace_outcome: failed.trace_outcome,
        },
        stop.retained_candidate.as_deref(),
        finish_trace,
    )
    .await
    .map_err(FinalizationError::from)
}

/// Ends a failed turn on whatever answer had already been shown.
///
/// A turn that failed after the model had written something visible ends on that
/// text rather than on nothing, so the history holds what the person read. The
/// reference passes the two pieces of that text and the flag saying an answer is
/// being built as three separate arguments, all three read off the same record;
/// the record is the argument here.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn finalize_retained_candidate_failure(
    finalization: &mut TurnFinalizationGuard<'_>,
    clock: &dyn Clock,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    user: UserTurn,
    current_turn_messages: &[Message],
) -> Result<(), FinalizationError> {
    let assistant_text = stop.latest_partial.clone().unwrap_or_default();
    finish_failed_answer(
        finalization,
        clock,
        stop,
        summary,
        finish_trace,
        FailedAnswer {
            user,
            assistant_text,
            current_turn_messages,
            trace_outcome: PromptOutcome::Error,
        },
    )
    .await
}

/// A failed turn's last word, and what the person is told about it.
pub struct FailedTurnNotice<'a> {
    /// What the user asked.
    pub user: UserTurn,
    /// What the turn had said and done by the time it failed.
    pub current_turn_messages: &'a [Message],
    /// The line saying why it stopped.
    pub notice: &'a str,
    /// How the trace names the ending.
    pub trace_outcome: PromptOutcome,
}

impl<'a> FailedTurnNotice<'a> {
    /// The notice for a turn that ended as `ending` says.
    #[must_use]
    pub fn ending(
        user: UserTurn,
        current_turn_messages: &'a [Message],
        ending: crate::permission_recovery::ExhaustedTurn<'a>,
    ) -> Self {
        Self {
            user,
            current_turn_messages,
            notice: ending.notice,
            trace_outcome: ending.trace_outcome,
        }
    }
}

/// Ends a failed turn on the line that says why it failed.
///
/// The person reads the line and the history keeps it, because a turn that ends
/// without a word is one nobody can account for later. Whatever the turn had
/// already shown stays in front of it: the notice explains an answer that was
/// cut short rather than replacing it.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn finish_failed_turn_with_notice(
    finalization: &mut TurnFinalizationGuard<'_>,
    clock: &dyn Clock,
    emitter: &dyn TextEmitter,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    failed: FailedTurnNotice<'_>,
) -> Result<(), FinalizationError> {
    if let Some(cause) = FailedTurnCause::from_outcome(failed.trace_outcome) {
        finalization.closing().record_failed_turn_cause(cause);
    }
    emitter
        .push_text(TextEmission::Operational(format!("{}\n", failed.notice)))
        .await;
    if stop.retained_candidate.is_some() {
        stop.terminal_materializing = true;
    }
    let execution = build_execution_memory(clock, failed.current_turn_messages)?;
    finish_retained_assistant_terminal(
        finalization,
        AssistantTerminal {
            user: failed.user,
            assistant_text: failed.notice.to_owned(),
            provider_replay: None,
            execution,
            summary: Some(summary.finish(clock)),
            outcome: TurnPresentationOutcome::Failed,
            disposition: None,
            trace_outcome: failed.trace_outcome,
        },
        stop.retained_candidate.as_deref(),
        finish_trace,
    )
    .await?;
    Ok(())
}

/// What the person had already been shown when the turn failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetainedAnswer<'a> {
    /// The last answer the turn had settled on.
    pub candidate: Option<&'a str>,
    /// Whatever had arrived since, still unfinished.
    pub latest_partial: Option<&'a str>,
}

/// Everything a turn had put in front of the person before it failed.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShownAnswer<'a> {
    /// The answer the turn had settled on, if it had settled on one.
    pub retained_candidate: Option<&'a str>,
    /// Whatever had arrived since that answer was settled.
    pub latest_partial: Option<&'a str>,
    /// The text the attempt that failed had streamed.
    pub streamed_text: &'a str,
    /// The text the failed answer itself carried, when it carried any.
    pub answer_content: Option<&'a str>,
}

/// What a failed turn is left ending on.
///
/// That is one question asked once, so it is answered here and the caller acts on the answer
/// rather than re-deriving it at every failure site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedTurnEnding<'a> {
    /// On the answer the turn had settled on, together with what followed it.
    Retained(RetainedAnswer<'a>),
    /// On the unfinished text the failed attempt had shown.
    Partial(&'a str),
    /// On what the turn did, because it never said anything worth keeping.
    WhatItDid,
}

impl<'a> FailedTurnEnding<'a> {
    /// What the turn ends on, given everything it had shown.
    #[must_use]
    pub fn of(shown: ShownAnswer<'a>) -> Self {
        if let Some(candidate) = shown.retained_candidate {
            return Self::Retained(RetainedAnswer {
                candidate: Some(candidate),
                latest_partial: shown.latest_partial,
            });
        }
        let partial = if shown.streamed_text.is_empty() {
            shown.answer_content.unwrap_or_default()
        } else {
            shown.streamed_text
        };
        if partial.trim_matches(TRIMMED).is_empty() {
            return Self::WhatItDid;
        }
        Self::Partial(partial)
    }

    /// The text the turn ends on, when it ends on any.
    ///
    /// The two endings that show something differ only in where the text comes
    /// from, so what a caller does with them is the same and is written once.
    #[must_use]
    pub fn assistant_text(self) -> Option<String> {
        match self {
            Self::Retained(shown) => Some(join_visible_segments(shown.candidate, shown.latest_partial)),
            Self::Partial(partial) => Some(partial.to_owned()),
            Self::WhatItDid => None,
        }
    }

    /// Whether this ending is an answer the turn materializes.
    ///
    /// An ending that shows nothing leaves the stop path free to record the turn
    /// its own way; one that shows something has already spoken for it.
    #[must_use]
    pub const fn materializes(&self) -> bool {
        !matches!(self, Self::WhatItDid)
    }
}

#[cfg(test)]
mod tests;
