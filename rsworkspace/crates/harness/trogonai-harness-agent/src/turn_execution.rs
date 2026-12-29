//! Running one queued prompt from open to close.
//!
//! # The order
//!
//! 1. [`crate::turn_opening::TurnOpening::open`] settles what the turn opens
//!    with, then [`crate::loop_state::TurnLoopState::begin`] settles the
//!    state that carries across every step, then a
//!    [`crate::finalization::TurnFinalizationGuard`] and a
//!    [`crate::finalization::PromptFinishTrace`] are opened so the turn has
//!    somewhere to end from its first step onward.
//! 2. Per step: [`crate::turn_loop::open_step`] opens it,
//!    [`crate::attempt_loop::run_attempt_loop`] asks the provider until it
//!    answers or the turn is over. An answer is sorted by
//!    [`crate::turn_loop::AnswerVerdict::of`]; a step that asked for nothing
//!    settles through [`crate::turn_loop::SilentStepEnding`], and a step that
//!    asked for calls runs them through [`crate::step_gate`] and
//!    [`crate::step_run`] a run at a time, sized by
//!    [`crate::step_gate::parallel_run_length`]. Either way the step closes
//!    through [`crate::step_epilogue::close_step_suffix`] and, where the
//!    provider had nothing more to send,
//!    [`crate::step_epilogue::settle_terminal_completion`], which says
//!    whether the turn takes another step or is done.
//! 3. Loop exit (the step limit, or a step that settled the turn) closes
//!    through [`crate::turn_driver::close_unrecorded_turn`] or
//!    [`crate::turn_driver::settle_abandoned_turn`], whichever the state that
//!    got there calls for.

use std::num::NonZeroU64;
use std::time::SystemTime;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::VerifiedAttachments;
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_gateway::capabilities::{Cancelled, CancelledError, CapabilityResolver};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{Clock, Timer, trace_event, trace_log};
use trogonai_harness_images::ImageIdError;
use trogonai_harness_permissions::review_calls::ReviewCalls;
use trogonai_harness_session::history_messages::append_execution_memory_messages_with_steering;
use trogonai_harness_tooling::{Registry, is_idle_search_tool};
use trogonai_harness_types::completion::{Disposition, ProviderCompletion};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{Attempt, FinishReason, StepId, ToolName, TurnId, TurnPresentationOutcome};
use trogonai_harness_types::{Message, ModelProfile, ProviderReplay, ProviderSelection};

use crate::answer_accepted::{AcceptedAnswerSeams, SettledCalls, accept_answer, settle_provider_calls};
use crate::assistant_stream::{
    SemanticPresentationSink, StreamChunkContext, StreamSurfaces, TurnProgressSink, emit_provider_length_notice,
};
use crate::attempt_loop::{
    AnsweredAttempt, AttemptLoopEnd, AttemptLoopError, AttemptLoopSeams, AttemptLoopTurn, ParentDelivery,
    TurnCredential, TurnProviders, run_attempt_loop_with_overflow,
};
use crate::context_overflow_retry::ContextOverflowRetry;
use crate::finalization::{
    AssistantTerminal, FailedTurnNotice, FinalizationError, PromptFinishTrace, PromptOutcome, TurnClosing,
    TurnFinalizationGuard, finish_assistant_terminal, finish_failed_turn_with_notice,
};
use crate::gateway_step::{TurnAccounting, UnusableAnswer};
use crate::http_error_ending::{HttpFailureSeams, RefusedRequest, end_on_http_refusal};
use crate::interruption::{InterruptedTurn, InterruptionRecord};
use crate::lifecycle::{LifecycleContext, TurnCancelledError};
use crate::loop_state::{
    AbandonedToolStart, CommonStopState, LastWord, StepRequestInput, TurnLoopStart, TurnLoopStartError, TurnLoopState,
};
use crate::model_call_hook::{AdoptedTranscripts, ModelCallHook, ModelCallLedger, ModelCallSeam, ModelStepReport};
use crate::parallel_execution::InnerToolUsageSink;
use crate::permission_recovery::{ExhaustedTurn, exhausted_turn};
use crate::prompt_queue::QueuedPrompt;
use crate::prompt_queue::SteeringBoundaryKind;
use crate::prompt_recovery::clear_recovery_checkpoint_on_user_cancel;
use crate::provider_calls::RemainingAnswer;
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::{RecoveryLine, terminal_auto_retry};
use crate::runtime_config::RuntimeConfig;
use crate::runtime_deps::{
    DiffMarkerStyles, FailedCallRecorder, FailedPromptRestorer, FullDetailRecordPublisher, HttpFailureSink, NoticeSink,
    ParentTurnDeliveryAck, PreparedParentTurnContext, RecoveryCheckpointStore, RejectedCallRecorder,
    RouteRecoveryAdvisor, RouteRecoverySink, SessionWriterCheck, SurfaceContext, TextEmitter, ToolActivityRecorder,
    UsageTally,
};
use crate::runtime_execution_memory::build_execution_memory;
use crate::steering_guidance::{
    SteeringBoundaryAction, SteeringBoundarySource, SteeringHandoffSeams, append_immediate_steering_after_cancel,
    append_pending_steering_after_assistant, finish_steering_handoff, observe_steering_boundary,
};
use crate::step_dispatch::{
    StepDispatch, StepDispatchError, StepDispatchSeams, StepDispatchState, ToolDispatchSeams, dispatch_step_calls,
};
use crate::step_epilogue::{
    CompletionSeams, SettledImages, StepEnding, TerminalCompletion, close_step_suffix, settle_terminal_completion,
    stop_for_repeated_validation,
};
use crate::step_run::SettledVisionAttempts;
use crate::telemetry::{StepLimitTrace, TurnSummaryAccumulator, trace_returned_tool_calls, trace_step_limit_reached};
use crate::tool_admission::RefusedCalls;
use crate::tool_batch::{BatchRecording, OutputPreparation, ReviewContinuation, StepBatch, TurnSuffix};
use crate::tool_presentation::{
    LifecycleDeliveryFailedError, StatusRowContext, ToolActionDescriber, ToolLifecycleSink,
};
use crate::tool_progress::ProgressEnding;
use crate::turn_driver::{AbandonedTurn, UnrecordedTurn, close_unrecorded_turn, settle_abandoned_turn};
use crate::turn_interrupted::{InterruptSeams, interrupt_turn};
use crate::turn_loop::{
    AnswerVerdict, LengthLimitedAnswer, LengthLimitedSeams, SilentStepEnding, StepOpeningSeams, StreamVisibility,
    answer_so_far, finish_length_limited_turn, observe_step, open_step, settle_presentation_group,
    trace_step_completion,
};
use crate::turn_opening::{TurnOpening, TurnOpeningRuntime};
use crate::turn_telemetry::TurnTelemetry;

use crate::constants::{AGENT_TRACE_SCOPE, PERMISSION_TRACE_SCOPE};
use trogonai_harness_contracts::ProviderReplayError;

/// What a last word that gave nothing ends the turn saying.
///
/// A report that fell due also names the files the turn changed, read from the
/// same execution record the turn keeps.
fn last_word_notice(last_word: LastWord, config: &RuntimeConfig, clock: &dyn Clock, messages: &[Message]) -> String {
    if matches!(last_word, LastWord::ReportDue)
        && let Ok(execution) = build_execution_memory(clock, messages)
    {
        return crate::permission_recovery::report_due_notice(&execution);
    }
    last_word.fallback(&config.steps).notice.to_owned()
}

/// Where the trace files a last word that called tools anyway, and what it
/// calls the event.
const fn rejected_tools_trace(last_word: LastWord) -> (&'static str, &'static str) {
    match last_word {
        LastWord::PermissionRecovery => (PERMISSION_TRACE_SCOPE, "permission_recovery_final_tool_rejected"),
        LastWord::StepLimitWrapUp => (AGENT_TRACE_SCOPE, "step_limit_wrap_up_tool_rejected"),
        LastWord::ReportDue => (AGENT_TRACE_SCOPE, "report_due_tool_rejected"),
    }
}

/// Why a turn could not be opened or run to an ending.
#[derive(Debug, thiserror::Error)]
pub enum TurnExecutionError {
    /// Host provider metadata contradicts the admitted request authorization.
    #[error("host provider binding contradicts the turn authorization")]
    InvalidHostProviderAuthority,
    /// A terminal execution boundary could not be made durable.
    #[error(transparent)]
    Checkpointing(#[from] crate::checkpoint::CheckpointNotWrittenError),
    /// A required persistence barrier failed before further work.
    #[error(transparent)]
    Persistence(#[from] crate::runtime_deps::CheckpointNotKeptError),
    /// The application composition could not assemble or enter the shared turn runtime.
    #[error("the application could not run the queued prompt: {0}")]
    Composition(String),
    /// The turn could not be opened: a person stopped it before it had
    /// anything to send.
    #[error(transparent)]
    Opening(#[from] Cancelled),
    /// The state that carries across a turn's steps could not be started.
    #[error(transparent)]
    Starting(#[from] TurnLoopStartError),
    /// A step's attempt loop could not settle the turn.
    #[error(transparent)]
    Attempting(#[from] AttemptLoopError),
    /// The turn could not be recorded as ended.
    #[error(transparent)]
    NotRecorded(#[from] FinalizationError),
    /// An accepted reply's usage could not be made durable.
    #[error(transparent)]
    UsagePersistence(#[from] crate::runtime_deps::UsagePersistenceError),
    /// The prompt was run before the queue had named its turn.
    #[error("the prompt was run before the queue named its turn")]
    Unnamed,
    /// The provider's answer cannot be used to take a step.
    #[error("the provider's answer cannot be used: {0:?}")]
    Unusable(UnusableAnswer),
    /// The calls the answer asked for will not be run.
    #[error("the calls the answer asked for will not be run: {0:?}")]
    RefusedCalls(RefusedCalls),
    /// A row an attempt opened could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
    /// A step's calls could not be run.
    #[error(transparent)]
    Dispatching(#[from] StepDispatchError),
    /// A step settled images the turn was never owed a look at.
    #[error(transparent)]
    Images(#[from] ImageIdError),
    /// Provider-owned response state cannot be retained safely.
    #[error(transparent)]
    Replay(#[from] trogonai_harness_contracts::ProviderReplayError),
}

/// Everything opening a turn needs before its first step can be asked for.
pub struct TurnExecutionSeams<'a> {
    /// What the turn opens against.
    pub opening: TurnOpeningRuntime<'a>,
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn Clock,
    /// The one thing allowed to end this turn.
    pub closing: &'a dyn TurnClosing,
    /// What a turn's own hooks fire against.
    pub lifecycle: LifecycleContext<'a>,
    /// Where a route recovery line goes, while the turn shows one.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where a turn that can be taken up again is kept, when there is anywhere.
    pub checkpoints: Option<&'a dyn RecoveryCheckpointStore>,
    /// Where a terminally failed turn's prompt is restored to the composer.
    pub failed_prompt_restorer: Option<&'a dyn FailedPromptRestorer>,
    /// Where the turn's own events are written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub context: TraceContext,
    /// Where the turn is reported as a span, when anything reports it.
    pub telemetry: Option<&'a TurnTelemetry>,
}

/// What a turn carries once it has been laid out, ready for its first step.
pub struct ReadyTurn<'a> {
    /// What the turn opens with.
    pub opening: TurnOpening,
    /// The state that carries across the turn's steps.
    pub state: TurnLoopState,
    /// The one thing allowed to end this turn.
    pub finalization: TurnFinalizationGuard<'a>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: PromptFinishTrace<'a>,
}

/// What opening a turn found: something to run, or nothing left to do.
pub enum TurnOpened<'a> {
    /// The turn is laid out and ready for its first step.
    Ready(Box<ReadyTurn<'a>>),
    /// A person stopped the turn before it had anything to send. Its ending
    /// is already recorded; there is nothing further for the caller to do.
    Interrupted,
}

/// Opens a turn: what it starts with, and the state it carries across steps.
///
/// Everything after this belongs to the step loop, not the opening.
///
/// The state that carries across steps is the one failure this function can reach on its own,
/// so it is the one place that `errdefer` is reproduced here; the step loop reproduces it again
/// for the failures reachable from there.
///
/// # Errors
///
/// Returns [`TurnExecutionError::Starting`] when the state that carries
/// across steps could not be started, or [`TurnExecutionError::NotRecorded`]
/// when a turn stopped before opening could not be written down.
pub async fn open_turn<'a>(
    seams: TurnExecutionSeams<'a>,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    context_enabled: bool,
) -> Result<TurnOpened<'a>, TurnExecutionError> {
    TurnLoopState::validate_recovery(job)?;
    let mut finalization = TurnFinalizationGuard::new(seams.closing, seams.tracer, job.turn_id, seams.lifecycle)
        .under_definition(config.preamble.definition);
    let mut finish_trace = PromptFinishTrace::new(seams.tracer, seams.context)
        .reporting_to(seams.closing)
        .with_telemetry(seams.telemetry);

    let mut opened = match TurnOpening::open(&seams.opening, config, job, seams.context).await {
        Ok(opened) => opened,
        Err(CancelledError) => {
            if let (Some(store), Some(recovery)) = (seams.checkpoints, &job.recovery) {
                let mut checkpoint = recovery.checkpoint.clone();
                checkpoint.disposition = trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly;
                store.set(checkpoint).await?;
            }
            let mut within_turn_suffix = Vec::new();
            if let Some(resuming) = &job.recovery {
                append_execution_memory_messages_with_steering(
                    &mut within_turn_suffix,
                    &resuming.checkpoint.execution,
                    crate::runtime_execution_memory::restored_steering_message,
                );
            }
            let user = job.user_turn();
            let mut recovery_line = RouteRecoveryLine::default();
            let mut record = InterruptionRecord::new();
            interrupt_turn(
                InterruptSeams {
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    recovery_line: &mut recovery_line,
                    statuses: seams.statuses,
                    finalization: &mut finalization,
                    finish_trace: &mut finish_trace,
                    record: &mut record,
                },
                InterruptedTurn {
                    user: &user,
                    partial_assistant: None,
                    active_tool_call: None,
                    completed_tool_names: &[],
                    current_turn_messages: &within_turn_suffix,
                    retained_candidate: None,
                },
            )
            .await?;
            clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
            return Ok(TurnOpened::Interrupted);
        }
    };

    let state = match TurnLoopState::begin(TurnLoopStart {
        config,
        job,
        context_enabled,
        turn_context: seams.context,
        stable_prefix: &opened.stable_prefix,
        history_messages: &opened.history_messages,
        project_notes: opened.project_notes.take(),
    }) {
        Ok(state) => state,
        Err(err) => {
            seams
                .opening
                .surface
                .return_unadmitted_context(&opened.claimed_context_notes);
            let outcome = if config.cancel.is_cancelled() {
                PromptOutcome::Cancelled
            } else {
                PromptOutcome::HttpError
            };
            finish_trace.finish(outcome);
            return Err(err.into());
        }
    };

    if context_enabled && let Some(telemetry) = seams.telemetry {
        telemetry.context_rules(
            &job.context_snapshot.rule_reports,
            trogonai_harness_telemetry::ContextRuleLoadReason::TurnStart,
            seams.context,
        );
    }

    Ok(TurnOpened::Ready(Box::new(ReadyTurn {
        opening: opened,
        state,
        finalization,
        finish_trace,
    })))
}

/// What a turn carries once it is open, for the loop to close when it ends.
pub struct OpenTurn<'a> {
    /// The turn's identity.
    pub turn_id: TurnId,
    /// Who asked for it.
    pub user: &'a UserTurn,
    /// What every step this turn takes writes its ending through.
    pub finalization: TurnFinalizationGuard<'a>,
    /// Where the turn's ending is traced.
    pub finish_trace: PromptFinishTrace<'a>,
    /// What a `Stop` handler has contributed, across every step so far.
    pub stop_state: CommonStopState,
    /// What the turn has spent trying to reach a route that answers it.
    pub recovery_line: RouteRecoveryLine,
    /// What a person stopping the turn mid-attempt is recorded as having seen.
    pub record: InterruptionRecord,
    /// What every step of the turn has counted so far.
    pub summary: TurnSummaryAccumulator,
    /// Whether a tool row this turn opened was left without a call to answer for.
    pub abandoned: AbandonedToolStart,
}

impl<'a> OpenTurn<'a> {
    /// Starts a turn's own bookkeeping once it is open and given an identity.
    #[must_use]
    pub fn begin(
        turn_id: NonZeroU64,
        user: &'a UserTurn,
        turn_started_at: SystemTime,
        submitted_prompt: &str,
        finalization: TurnFinalizationGuard<'a>,
        finish_trace: PromptFinishTrace<'a>,
    ) -> Self {
        Self {
            turn_id: TurnId::new(turn_id.get()),
            user,
            finalization,
            finish_trace,
            stop_state: CommonStopState::default(),
            recovery_line: RouteRecoveryLine::default(),
            record: InterruptionRecord::default(),
            summary: TurnSummaryAccumulator::new(turn_started_at, submitted_prompt),
            abandoned: AbandonedToolStart::default(),
        }
    }
}

/// What this turn's children have produced, for the step about to be sent.
///
/// It is a seam here because a turn with no children has nothing to prepare, and a turn run
/// outside a subagent has nowhere to prepare it from.
#[async_trait(?Send)]
pub trait ParentTurnContext {
    /// What a parent turn has for this step, when it has anything.
    async fn prepare(&self) -> Option<PreparedParentTurnContext>;

    /// Writes down that a request carrying these deliveries may have reached the model, so the
    /// next step and the next turn are not shown them again.
    async fn acknowledge(&self, acknowledgements: &[ParentTurnDeliveryAck]);
}

/// Everything one turn is run through, from opening it to closing it.
///
/// They are gathered here rather than threaded one at a time because the step loop hands six
/// different subsets of them to six different modules, and a subset assembled twice is a subset
/// that can be assembled differently.
pub struct TurnRunSeams<'a, 'acct> {
    /// What each model can do, for the turn to shape its requests against.
    pub capabilities: &'a dyn CapabilityResolver,
    /// What the surface has to say about the machine.
    pub surface: &'a dyn SurfaceContext,
    /// What this turn's children have produced, when it has children.
    pub parent: Option<&'a dyn ParentTurnContext>,
    /// Where the requests go out.
    pub providers: &'a dyn TurnProviders,
    /// The credential they go out with.
    pub credential: TurnCredential<'a>,
    /// The ledger every attempt of this turn is numbered in.
    pub accounting: &'a mut TurnAccounting<'acct>,
    /// Where a turn that can be taken up again is kept, when there is anywhere.
    pub checkpoints: Option<&'a dyn RecoveryCheckpointStore>,
    /// Where a terminally failed turn's prompt is restored to the composer.
    pub failed_prompt_restorer: Option<&'a dyn FailedPromptRestorer>,
    /// Whoever confirms this run still owns the session, when there is one.
    pub session_writer: Option<&'a dyn SessionWriterCheck>,
    /// Whoever decides whether a failed route is worth another one.
    pub advisor: Option<&'a dyn RouteRecoveryAdvisor>,
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn Clock,
    /// What a backoff is waited out on.
    pub timer: &'a dyn Timer,
    /// Where a person is handed the text of the turn.
    pub text: &'a dyn TextEmitter,
    /// Where the runtime's own lines go.
    pub notices: &'a dyn NoticeSink,
    /// Where a refusal from the gateway is shown.
    pub errors: &'a dyn HttpFailureSink,
    /// Where a route recovery line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where tool rows go.
    pub rows: &'a dyn ToolLifecycleSink,
    /// What those rows say.
    pub describer: &'a dyn ToolActionDescriber,
    /// What is known about the tools a row could name.
    pub registry: &'a Registry,
    /// The accents a change's counts are drawn in.
    pub diff_markers: &'a DiffMarkerStyles,
    /// Where turn progress goes, when anybody is watching.
    pub progress: Option<&'a dyn TurnProgressSink>,
    /// Where finished blocks go, when the surface can draw them.
    pub semantic: Option<&'a dyn SemanticPresentationSink>,
    /// Where the tokens the turn spent are counted, when anything counts them.
    pub usage: Option<&'a dyn UsageTally>,
    /// What the session has spent across all its turns, when anything keeps
    /// count. Each reply the turn accepts is added to it, and the session's
    /// ceiling is checked against it before each step, so a session may
    /// overshoot its ceiling by at most one reply.
    pub session_spent: Option<&'a crate::session_spend::SessionTokens>,
    /// The budget of the session that started this one, when it is a child:
    /// each reply is charged to it and every session above it as well, and
    /// the turn stops before its next model call once any of them reaches
    /// its ceiling.
    pub parent_budget: Option<&'a crate::session_spend::SessionBudget<'a>>,
    /// What notes a call the turn threw out, when anything notes one.
    pub rejected: Option<&'a dyn RejectedCallRecorder>,
    /// What notes a call that failed its own checks, when anything notes one.
    pub failed: Option<&'a dyn FailedCallRecorder>,
    /// Where full-only detail records go, when anything publishes them.
    pub full_detail: Option<&'a dyn FullDetailRecordPublisher>,
    /// What counts what a nested model call spent, when anything counts it.
    pub inner_usage: Option<&'a dyn InnerToolUsageSink>,
    /// What watches calls finish, when anything watches.
    pub activity: Option<&'a dyn ToolActivityRecorder>,
    /// How much of a result the transcript keeps.
    pub preparation: OutputPreparation,
    /// The one thing allowed to end this turn.
    pub closing: &'a dyn TurnClosing,
    /// What a turn's own hooks fire against.
    pub lifecycle: LifecycleContext<'a>,
    /// What the calls a step asks for are judged, decided and run against.
    pub tools: &'a ToolDispatchSeams<'a>,
    /// Where the turn's own events are written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub context: TraceContext,
    /// Where steering queued during the turn is consumed, when anything drives it.
    pub steering: Option<&'a mut dyn SteeringBoundarySource>,
    /// How live subagent status lines are rendered, when a surface supplies one.
    pub subagent_status_renderer: Option<&'a dyn trogonai_harness_types::SubagentStatusRenderer>,
    /// What runs around each model call of the turn, when anything does.
    pub model_call: Option<&'a dyn ModelCallHook>,
    /// Where the replacements that hook makes are kept once the provider accepts them, when the
    /// session keeps them.
    pub adoptions: Option<&'a dyn AdoptedTranscripts>,
    /// What compacts older history when this turn's strategy recovers overflow
    /// by compacting, or continues past a reply that crossed its reserve, when
    /// the session can summarize.
    pub history_recovery: Option<&'a dyn crate::history_recovery::HistoryRecovery>,
}

/// The prompt one run of this driver answers, and what it may send.
pub struct TurnRun<'a> {
    /// What this runtime was set up to do.
    pub config: &'a RuntimeConfig,
    /// The prompt being answered.
    pub job: &'a QueuedPrompt,
    /// Whether what was gathered for the turn is delivered to the model at all.
    pub context_enabled: bool,
    /// The bytes behind the conversation's image attachments, already verified.
    pub images: &'a VerifiedAttachments,
    /// Whether a Vision tool is registered at all.
    pub vision_tool_registered: bool,
    /// The tools every step of this turn advertises.
    pub offered_tools: Vec<ToolSpec>,
}

/// What one step decided about the loop it is in.
enum StepFlow {
    /// The turn takes another step.
    Again,
    /// The turn is over, and whatever ended it has already recorded that.
    Over,
}

/// The names a status row, and this step's tool seams, may resolve a dynamic
/// tool to, as this step sees them: the model's own spelling, and the
/// well-formed [`ToolName`]s among them.
///
/// A row context and the step's tool seams both borrow this for as long as the step runs, and
/// the step also hands the state it lives on to the attempt loop as `&mut`. The two cannot both
/// be live, so the step takes a copy. A name the turn resolved that is not a well-formed tool
/// name could never match a row or a classifier anyway, so dropping it from the second list
/// loses nothing either one would have used.
///
/// Takes only the accumulator, not the whole state, so a test exercising a
/// step's seams can hand this the accumulator it built by hand without
/// standing up a turn.
pub(crate) fn advertised_dynamic_tool_names(
    selected: &crate::gateway_step::SelectedDynamicTools,
) -> (Vec<String>, Vec<ToolName>) {
    let names: Vec<String> = selected
        .as_slice()
        .iter()
        .map(|selected| selected.name.clone())
        .collect();
    let tool_names: Vec<ToolName> = names
        .iter()
        .filter_map(|name| ToolName::new(name.as_str()).ok())
        .collect();
    (names, tool_names)
}

/// The definition each advertised MCP tool had when the model was shown it.
pub(crate) fn advertised_mcp_bindings(
    selected: &crate::gateway_step::SelectedDynamicTools,
) -> Vec<(String, trogonai_harness_types::McpToolBinding)> {
    selected
        .as_slice()
        .iter()
        .filter_map(|tool| Some((tool.name.clone(), tool.mcp_binding?)))
        .collect()
}

fn trace_unusable_answer(
    tracer: &Tracer,
    context: TraceContext,
    answer: &ProviderCompletion,
    unusable: UnusableAnswer,
    pending_images: usize,
) {
    let content_bytes = answer.content.as_deref().map_or(0, str::len);
    let tool_call_count = answer.tool_calls.len();
    let finish_reason = answer.finish_reason.map_or("none", FinishReason::label);
    match unusable {
        UnusableAnswer::Interrupted => trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "provider_finish_missing",
            context,
            "content_bytes={content_bytes} tool_call_count={tool_call_count}"
        ),
        UnusableAnswer::ProviderFailed { .. } => trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "provider_completion_failed",
            context,
            "finish_reason={finish_reason} content_bytes={content_bytes} tool_call_count={tool_call_count}"
        ),
        UnusableAnswer::InvalidToolFinish { rejected_calls: 0 } => trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "provider_tool_finish_missing_calls",
            context,
            "finish_reason={finish_reason}"
        ),
        UnusableAnswer::InvalidToolFinish { .. } => trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "provider_tool_calls_rejected",
            context,
            "finish_reason={finish_reason} tool_call_count={tool_call_count}"
        ),
        UnusableAnswer::MissingRequiredVisionCall => trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "required_vision_call_missing",
            context,
            "pending_images={pending_images}"
        ),
    }
}

/// Checks the project notes against the earlier sessions before a new
/// session's first turn reads them, when the `notes_review` setting asks for it.
///
/// It goes out through the provider the turn's own requests use. A review
/// that fails leaves the notes as they were and the turn goes on.
async fn review_notes(seams: &TurnRunSeams<'_, '_>, turn: &TurnRun<'_>) {
    let Some((notes, earlier)) = crate::notes_review::due(turn.config, turn.job) else {
        return;
    };
    let provider = seams.credential.provider(seams.providers);
    let step = crate::gateway_step::GatewayStep {
        clock: seams.clock,
        model: turn.job.route.model.as_str(),
        origin: seams.accounting.origin,
        cancel: &turn.config.cancel,
        interrupt: None,
        telemetry: None,
        purpose: crate::observation::ModelPurpose::Auxiliary,
        observation: seams.accounting.observation,
        network: seams.accounting.network,
        attempt: std::num::NonZeroU32::MIN,
    };
    crate::notes_review::review_before_first_turn(
        crate::notes_review::ReviewCall {
            provider: provider.as_ref(),
            step,
            tracer: seams.tracer,
            context: seams.context,
        },
        notes,
        earlier,
        turn.config,
        turn.job,
    )
    .await;
}

/// The dynamic tools earlier turns put in front of the model, in the order they did.
///
/// A call that selected one says so in its remembered observations; a call to an MCP tool
/// nothing had selected resolved it on the spot (`step_dispatch`), so its own name counts.
/// Read from history rather than held in memory, so a resumed session and every caller of
/// [`run_prompt`] see the same list.
pub(crate) fn earlier_dynamic_selection(registry: &Registry, history: &[Message]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for message in history {
        let Message::ToolResult { tool_name, memory, .. } = message else {
            continue;
        };
        let selected = memory
            .as_ref()
            .and_then(|memory| memory.observations())
            .and_then(|observations| observations.selected_dynamic_tool.clone());
        let name = selected.or_else(|| {
            crate::step_dispatch::names_an_unregistered_mcp_tool(registry, tool_name)
                .then(|| tool_name.as_str().to_owned())
        });
        if let Some(name) = name
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// Offers again the dynamic tools earlier turns selected, after the ones the host offers
/// up front, so a new prompt's first request sends the tool list the last one ended on.
///
/// Each is resolved against the catalog as it is now: a tool the catalog no longer serves is
/// left out, and one whose schema changed is offered as it reads now. Either changes the
/// tool list, which is the honest answer when the server itself changed.
async fn carry_earlier_selection(
    executor: &dyn crate::runtime_deps::ToolExecutor,
    registry: &Registry,
    history: &[Message],
    selected: &mut crate::gateway_step::SelectedDynamicTools,
) {
    for name in earlier_dynamic_selection(registry, history) {
        if selected.as_slice().iter().any(|held| held.name == name) {
            continue;
        }
        let Ok(tool_name) = ToolName::new(name.as_str()) else {
            continue;
        };
        let Ok(Some(resolved)) = executor.resolve_unselected_mcp_tool(&tool_name).await else {
            continue;
        };
        if resolved.name != name {
            continue;
        }
        // A schema the catalog renders wrong now stays behind search, as it would on a first turn.
        let _ = crate::gateway_step::record_selected_dynamic_tool(selected, &resolved);
    }
}

/// Drops the MCP search tools from `offered`, for a turn that already offers every MCP tool.
///
/// Their schemas are sent on every request, and with nothing left to find they buy nothing.
/// `capability_search` also finds skills, so it stays while the skills section left some out.
fn drop_idle_search(offered: &mut Vec<ToolSpec>, skills_omitted: bool) {
    offered.retain(|spec| !is_idle_search_tool(spec.name.as_str(), skills_omitted));
}

/// Runs one queued prompt from opening it to recording how it ended.
///
/// The turn is opened, its steps are run, and whichever way the loop leaves the turn it is
/// closed exactly once: a loop that returned normally has already recorded the turn's ending,
/// and a loop that failed has not, so a failure settles whatever the turn had produced before
/// the guard is closed against it.
///
/// # Errors
///
/// [`TurnExecutionError`] for a turn that could not be opened, could not be
/// run to an ending, or could not be recorded as having reached one. The turn
/// is closed either way; the error says what stopped it.
pub async fn run_prompt(mut seams: TurnRunSeams<'_, '_>, turn: TurnRun<'_>) -> Result<(), TurnExecutionError> {
    if !seams.credential.host_provider_is_consistent() {
        return Err(TurnExecutionError::InvalidHostProviderAuthority);
    }
    let Some(turn_id) = NonZeroU64::new(turn.job.turn_id.get()) else {
        return Err(TurnExecutionError::Unnamed);
    };
    // Before opening: opening can already close an interrupted turn, and that
    // close fires `PostTurnEnd`, which must have a start to pair with.
    crate::lifecycle::dispatch_turn_start_checkpoint(&seams.lifecycle, turn.job.turn_id).await;
    let prepared = crate::lifecycle::dispatch_prepare_request_checkpoint(
        &seams.lifecycle,
        turn.job.turn_id,
        turn.job.route.model.as_str(),
        turn.config,
    )
    .await;
    let mut turn = match &prepared {
        Some(config) => TurnRun { config, ..turn },
        None => turn,
    };
    let telemetry = seams.accounting.telemetry;
    if let Some(telemetry) = telemetry {
        // The route-aware profile: a slug that names no vendor still resolves
        // to the family its provider route fronts.
        let profile = ModelProfile::for_route(&turn.job.provider, &turn.job.route.model);
        telemetry.started(turn.config.preamble.definition, &profile);
    }
    review_notes(&seams, &turn).await;
    // Asked before the turn opens: reading the catalog connects the servers held back until
    // wanted, so what the opening tells the model about them already holds.
    let upfront = seams.tools.executor.upfront_mcp_tools().await;
    let opened = open_turn(
        TurnExecutionSeams {
            opening: TurnOpeningRuntime {
                capabilities: seams.capabilities,
                surface: seams.surface,
                tracer: seams.tracer,
            },
            cancel: &turn.config.cancel,
            clock: seams.clock,
            closing: seams.closing,
            lifecycle: seams.lifecycle,
            statuses: seams.statuses,
            checkpoints: seams.checkpoints,
            failed_prompt_restorer: seams.failed_prompt_restorer,
            tracer: seams.tracer,
            context: seams.context,
            telemetry,
        },
        turn.config,
        turn.job,
        turn.context_enabled,
    )
    .await?;
    let TurnOpened::Ready(ready) = opened else {
        return Ok(());
    };
    let ReadyTurn {
        mut opening,
        mut state,
        finalization,
        finish_trace,
    } = *ready;

    let mut recorded = 0;
    for tool in upfront.tools() {
        // A schema the catalog rendered wrong is left for search to offer, as it was before.
        if crate::gateway_step::record_selected_dynamic_tool(&mut state.selected_dynamic_tools, tool).is_ok() {
            recorded += 1;
        }
    }
    if upfront.complete_with(recorded) {
        drop_idle_search(&mut turn.offered_tools, turn.config.preamble.skills_omitted);
    }
    carry_earlier_selection(
        seams.tools.executor,
        seams.registry,
        &opening.history_messages,
        &mut state.selected_dynamic_tools,
    )
    .await;

    let user = turn.job.user_turn();
    let mut suffix = TurnSuffix::resuming(opening.within_turn_suffix.clone())
        .with_clock(seams.clock)
        .with_tool_progress(turn.config.tool_progress)
        .with_observation(seams.accounting.observation.cloned());
    let mut open = OpenTurn::begin(
        turn_id,
        &user,
        seams.clock.now(),
        &turn.job.prompt,
        finalization,
        finish_trace,
    );

    let ran = run_step_loop(&mut seams, &turn, &mut opening, &mut state, &mut open, &mut suffix).await;

    let Err(failed) = ran else {
        close_unrecorded_turn(&mut open.finalization, UnrecordedTurn::Completed).await?;
        return Ok(());
    };
    settle_abandoned_turn(
        &mut open.finalization,
        seams.clock,
        &mut open.stop_state,
        &open.summary,
        &mut open.finish_trace,
        AbandonedTurn {
            user: user.clone(),
            current_turn_messages: suffix.messages(),
        },
    )
    .await?;
    close_unrecorded_turn(&mut open.finalization, UnrecordedTurn::Failed).await?;
    // A failure the runtime could retry never gets here: what is left is a reply the
    // provider filtered or said would fail again, so its checkpoint goes the way a
    // refused request's does.
    if matches!(
        failed,
        TurnExecutionError::Attempting(AttemptLoopError::ProviderFailed(_))
    ) && let Some(store) = seams.checkpoints
    {
        store.clear().await?;
    }
    Err(failed)
}

fn completion_replay(
    answer: &ProviderCompletion,
    source: ProviderSelection,
) -> Result<Option<ProviderReplay>, trogonai_harness_contracts::ProviderReplayError> {
    let Some(parts_json) = answer.provider_state_json.as_ref() else {
        return Ok(None);
    };
    if parts_json.len() > ProviderReplay::MAX_BYTES {
        return Err(ProviderReplayError::ProviderStateTooLarge);
    }
    if source.model.as_str().len() > trogonai_harness_types::completion::MAX_CONVERSATION_IDENTITY_BYTES {
        return Err(ProviderReplayError::InvalidProviderState);
    }
    let replay = ProviderReplay {
        source,
        parts_json: parts_json.clone(),
    };
    match replay.source.provider {
        trogonai_harness_types::ProviderId::Configured(_) => {
            trogonai_harness_gateway::project_configured_replay(Some(&replay), &answer.tool_calls, true, true)
                .map_err(|_| ProviderReplayError::InvalidProviderState)
        }
        trogonai_harness_types::ProviderId::Gateway => {
            trogonai_harness_gateway::project_replay_for_route(Some(&replay), &answer.tool_calls, true, true)
        }
        trogonai_harness_types::ProviderId::Codex | trogonai_harness_types::ProviderId::Grok => {
            if !matches!(
                serde_json::from_str::<serde_json::Value>(parts_json),
                Ok(serde_json::Value::Array(_))
            ) {
                return Err(ProviderReplayError::InvalidProviderState);
            }
            Ok(Some(replay))
        }
    }
}

fn saved_final_reply(checkpoint: &trogonai_harness_session::RecoveryCheckpoint) -> Option<&str> {
    (checkpoint.action == trogonai_harness_types::ModelRecoveryAction::DeliveringResponse
        && checkpoint.tool_state == trogonai_harness_session::RecoveryToolState::None)
        .then(|| checkpoint.assistant_source.as_str())
        .flatten()
        .filter(|reply| !reply.is_empty())
}

fn live_checkpoint(
    job: &QueuedPrompt,
    config: &RuntimeConfig,
    state: &TurnLoopState,
    user: &UserTurn,
    suffix: &TurnSuffix<'_>,
    clock: &dyn Clock,
    credential: &TurnCredential<'_>,
) -> Result<trogonai_harness_session::RecoveryCheckpoint, TurnExecutionError> {
    let execution = build_execution_memory(clock, suffix.messages()).map_err(FinalizationError::from)?;
    let attempts = crate::checkpoint::RecoveryAttempts::new(state.recovery.attempt_limit, state.recovery.attempt)
        .durable()
        .ok_or_else(|| crate::runtime_deps::CheckpointNotKeptError::new("invalid live provider budget"))?;
    Ok(trogonai_harness_session::RecoveryCheckpoint {
        disposition: trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable,
        turn_id: std::num::NonZeroU64::new(job.turn_id.get()).ok_or(TurnExecutionError::Unnamed)?,
        user: user.clone(),
        assistant_source: trogonai_harness_session::DurableBytes::new(Vec::new()),
        execution,
        cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
        action: trogonai_harness_types::ModelRecoveryAction::Paused,
        tool_state: trogonai_harness_session::RecoveryToolState::None,
        authority: job.recovery.as_ref().map_or_else(
            || credential.authority(job.provider, job.route.model.clone()),
            |recovery| recovery.checkpoint.authority.clone(),
        ),
        requested_fast_mode: config.settings.fast_mode,
        fast_mode: state.recovery.route_fast_mode,
        attempts,
    })
}

/// Whether step `step` may start: it is within the step limit, the turn's
/// replies (`reply_tokens_spent`) have not used up its token budget, and
/// neither the session nor any session above it (`session`) has reached its
/// token ceiling.
///
/// Every check of whether another step follows asks this, so nothing prepared
/// for a next step (a resend, a nudge, queued steering) is spent on one that the
/// loop will not start.
fn may_start_step(
    config: &RuntimeConfig,
    step: usize,
    reply_tokens_spent: u64,
    session: Option<crate::session_spend::SessionBudget<'_>>,
) -> bool {
    config.steps.limit.allows_step(step)
        && config.turn_tokens.allows_more(reply_tokens_spent)
        && session.is_none_or(|budget| budget.allows_more())
}

/// Adds the host's status for a completed step to the turn, when a hook has one.
///
/// The note is runtime guidance, not a line shown to the host. A hook whose
/// [`ModelCallHook::after_step`] returns nothing leaves the suffix as it was.
async fn append_completed_step_status(
    hook: Option<&dyn ModelCallHook>,
    clock: &dyn Clock,
    kind: ContextNoteKind,
    ledger: &mut ModelCallLedger,
    suffix: &mut TurnSuffix<'_>,
) {
    let Some(hook) = hook else {
        let _ = ledger.take_answer();
        return;
    };
    let Some(answered) = ledger.take_answer() else {
        return;
    };
    hook.completed_messages(suffix.messages());
    if let Some(text) = hook
        .after_step(&ModelStepReport {
            call: answered.call,
            model: &answered.model,
            usage: answered.usage,
            context_window: answered.context_window,
            started_at: answered.started_at,
            completed_at: clock.now(),
        })
        .await
    {
        suffix.messages_mut().push(Message::ContextNote {
            note: ContextNote {
                kind,
                sources: Vec::new(),
                text,
            },
        });
    }
}

async fn interrupt_before_dispatch(
    seams: &TurnRunSeams<'_, '_>,
    turn: &TurnRun<'_>,
    state: &TurnLoopState,
    open: &mut OpenTurn<'_>,
    suffix: &TurnSuffix<'_>,
) -> Result<(), TurnExecutionError> {
    let model = turn.job.route.model.clone();
    let mut route = crate::checkpoint::RecoveryRoute::new(
        model.clone(),
        turn.config.settings.fast_mode,
        state.recovery.route_fast_mode,
    );
    route.authority = Some(seams.credential.authority(turn.job.provider, model));
    let saved_source = turn
        .job
        .recovery
        .as_ref()
        .filter(|_| state.recovery.restore_source)
        .and_then(|recovery| recovery.checkpoint.assistant_source.as_str())
        .unwrap_or_default();
    crate::checkpoint::persist_terminal_checkpoint(
        seams.checkpoints,
        seams.clock,
        crate::checkpoint::InterruptedTurn {
            turn_id: NonZeroU64::new(open.turn_id.get()).ok_or(TurnExecutionError::Unnamed)?,
            user: open.user.clone(),
            current_turn_messages: suffix.messages(),
        },
        crate::checkpoint::RecoveryDecision {
            cause: state.recovery.cause,
            strategy: Some(crate::recovery::Strategy::Stop),
            tool_state: state.recovery.tool_evidence,
            assistant_source: open.stop_state.checkpoint_assistant_source(saved_source).into_owned(),
            route,
            attempts: crate::checkpoint::RecoveryAttempts::new(state.recovery.attempt_limit, state.recovery.attempt)
                .settled(),
        },
        seams.tracer,
        state.last_step_context,
    )
    .await?;
    interrupt_turn(
        InterruptSeams {
            clock: seams.clock,
            tracer: seams.tracer,
            context: state.last_step_context,
            recovery_line: &mut open.recovery_line,
            statuses: seams.statuses,
            finalization: &mut open.finalization,
            finish_trace: &mut open.finish_trace,
            record: &mut open.record,
        },
        InterruptedTurn {
            user: open.user,
            partial_assistant: None,
            active_tool_call: None,
            completed_tool_names: suffix.completed_tool_names(),
            current_turn_messages: suffix.messages(),
            retained_candidate: open.stop_state.retained_candidate.as_deref(),
        },
    )
    .await?;
    clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
    Ok(())
}

/// Takes steps until one of them ends the turn or the turn runs out of them.
async fn run_step_loop(
    seams: &mut TurnRunSeams<'_, '_>,
    turn: &TurnRun<'_>,
    opening: &mut TurnOpening,
    state: &mut TurnLoopState,
    open: &mut OpenTurn<'_>,
    suffix: &mut TurnSuffix<'_>,
) -> Result<(), TurnExecutionError> {
    let config = turn.config;
    let mut completed_reply_count = 0_u64;
    let mut empty_replies = 0_u8;
    let mut last_input_tokens = None;
    let mut overflow = ContextOverflowRetry::keeping(opening.listing_in_history.clone()).under(config.history);
    // Only a turn with a hook replays what the session adopted; without one, every call carries
    // the turn's own layout as it always has.
    let mut model_calls = match (seams.model_call, seams.adoptions) {
        (Some(_), Some(adoptions)) => ModelCallLedger::resuming(
            adoptions
                .latest()
                .await
                .filter(|_| !overflow.trimmed_opening(&turn.job.history, &opening.capabilities)),
        ),
        _ => ModelCallLedger::default(),
    };
    let turn_id = NonZeroU64::new(open.turn_id.get()).ok_or(TurnExecutionError::Unnamed)?;
    // A subagent's accounting already names the parent turn its calls count
    // against; the child's own turn number means nothing in the parent's trace.
    seams.accounting.origin.turn = seams.accounting.origin.turn.or(Some(turn_id));
    let mut step = 0usize;
    while may_start_step(config, step, state.reply_tokens_spent, session_budget(seams, config)) {
        if step > 0
            && config.history.compact_before_call()
            && last_input_tokens.is_some_and(|tokens| config.history.summarizes_after(&opening.capabilities, tokens))
            && let Some(recovery) = seams.history_recovery
            && state
                .compacted
                .compact(
                    recovery,
                    config.history.keep_recent_tokens(),
                    suffix.messages(),
                    opening.listing_in_history.as_ref(),
                    ((config.history.includes_active_task() || recovery.summarizes_first_task())
                        && opening.history_messages.is_empty())
                    .then_some(&opening.current_user_message),
                )
                .await
        {
            state.invalidate_request_token_calibration();
            model_calls.history_changed();
        }
        last_input_tokens = None;
        state.length_resend.begin_step();
        let step_id = StepId::new(step as u64 + 1);
        // Every call this step makes, the loop's own, a review's or a tool's,
        // is placed at this step.
        seams.accounting.origin.step = NonZeroU64::new(step_id.get());
        let flow = 'step: {
            let mut steering_continued = false;
            if let Some(steering) = seams.steering.as_mut() {
                steering
                    .prepare_steering_boundary(open.turn_id.get(), SteeringBoundaryKind::Model)
                    .await;
                match observe_steering_boundary(
                    *steering,
                    suffix.messages_mut(),
                    open.turn_id.get(),
                    turn.config.authority.origin,
                    SteeringBoundaryKind::Model,
                ) {
                    SteeringBoundaryAction::Handoff => {
                        finish_steering_handoff(
                            SteeringHandoffSeams {
                                clock: seams.clock,
                                tracer: seams.tracer,
                                context: seams.context,
                                finalization: &mut open.finalization,
                                finish_trace: &mut open.finish_trace,
                                record: &mut open.record,
                            },
                            InterruptedTurn {
                                user: open.user,
                                partial_assistant: None,
                                active_tool_call: None,
                                completed_tool_names: suffix.completed_tool_names(),
                                current_turn_messages: suffix.messages(),
                                retained_candidate: open.stop_state.retained_candidate.as_deref(),
                            },
                            &open.stop_state,
                        )
                        .await?;
                        break 'step StepFlow::Over;
                    }
                    SteeringBoundaryAction::Continued => {
                        suffix.accept_progress_steering();
                        steering_continued = true;
                    }
                    SteeringBoundaryAction::None => {}
                }
            }
            if step == 0
                && !steering_continued
                && state.recovery.restore_source
                && let Some(resuming) = &turn.job.recovery
                && saved_final_reply(&resuming.checkpoint).is_some()
                && (!seams.lifecycle.view().has_stop() || open.stop_state.dispatched)
            {
                let reply = saved_final_reply(&resuming.checkpoint).unwrap_or_default().to_owned();
                let mut stream = StreamChunkContext::new(
                    StreamSurfaces {
                        text: seams.text,
                        lifecycle: seams.rows,
                        registry: seams.registry,
                        tracer: seams.tracer,
                        clock: seams.clock,
                        progress: seams.progress,
                        semantic: seams.semantic,
                    },
                    open.turn_id,
                )
                .at_step(step_id);
                stream
                    .restore_recovery_source(&reply, resuming.source_already_presented)
                    .await;
                if !resuming.source_already_presented {
                    stream.on_content_chunk("\n").await;
                }
                state.recovery.restore_source = false;
                let mut execution =
                    build_execution_memory(seams.clock, suffix.messages()).map_err(FinalizationError::from)?;
                suffix.apply_review_feedback(&mut execution);
                crate::finalization::finish_retained_assistant_terminal(
                    &mut open.finalization,
                    AssistantTerminal {
                        user: open.user.clone(),
                        provider_replay: None,
                        assistant_text: reply,
                        execution,
                        summary: Some(open.summary.finish(seams.clock)),
                        outcome: TurnPresentationOutcome::Completed,
                        disposition: None,
                        trace_outcome: PromptOutcome::Assistant,
                    },
                    None,
                    &mut open.finish_trace,
                )
                .await
                .map_err(FinalizationError::from)?;
                break 'step StepFlow::Over;
            }
            if let Some(store) = seams.checkpoints.filter(|store| store.journals_progress()) {
                store
                    .progress(live_checkpoint(
                        turn.job,
                        turn.config,
                        state,
                        open.user,
                        suffix,
                        seams.clock,
                        &seams.credential,
                    )?)
                    .await?;
            }
            if !config.cancel.is_cancelled()
                && let Some(ending) = suffix.tool_progress_ending()
            {
                let trace_outcome = match ending {
                    ProgressEnding::NoNewObservableEvidence => PromptOutcome::ToolProgressStalled,
                    ProgressEnding::LiveOperationWaitExceeded { .. } => PromptOutcome::LiveOperationWaitExceeded,
                };
                let notice = ending.notice();
                finish_failed_turn_with_notice(
                    &mut open.finalization,
                    seams.clock,
                    seams.text,
                    &mut open.stop_state,
                    &open.summary,
                    &mut open.finish_trace,
                    FailedTurnNotice {
                        user: open.user.clone(),
                        current_turn_messages: suffix.messages(),
                        notice: &notice,
                        trace_outcome,
                    },
                )
                .await?;
                if let Some(store) = seams.checkpoints {
                    store.clear().await?;
                }
                break 'step StepFlow::Over;
            }
            if let Some(warning) = suffix.warn_of_stalled_progress() {
                trace_event!(
                    seams.tracer,
                    AGENT_TRACE_SCOPE,
                    "tool_progress_warned",
                    seams.context,
                    "{warning}"
                );
            }
            let parent = match seams.parent {
                Some(parent) => parent.prepare().await,
                None => None,
            };
            // One reading serves the time note and the report-due check, so the
            // two cannot fall on opposite sides of the deadline.
            let now = seams.clock.elapsed();
            let opened = match open_step(
                StepOpeningSeams {
                    config,
                    tracer: seams.tracer,
                    surface: seams.surface,
                    contract_guidance: config.contract.current().as_deref().map(crate::contract_gate::guidance),
                    time_guidance: config.run_clock.and_then(|clock| {
                        let told_before = state.run_time_told;
                        let note = clock.step_guidance(&mut state.run_time_told, now)?;
                        // The notes are asked for once, with the wind-down's announcement, not
                        // with every reminder after it.
                        let enters_wind_down =
                            crate::run_clock::RunPhase::entered_wind_down(told_before, state.run_time_told);
                        let keeps_notes = state
                            .project_notes
                            .as_ref()
                            .is_some_and(crate::project_notes::NotesCheck::writable);
                        Some(if enters_wind_down && keeps_notes {
                            crate::project_notes::winding_down(note)
                        } else {
                            note
                        })
                    }),
                    step_guidance: config.steps.step_guidance(&mut state.steps_told, step),
                    report_due: config.run_clock.is_some_and(|clock| clock.report_due(now)),
                },
                state,
                open.turn_id,
                step,
                StepRequestInput {
                    stable_prefix: &opening.stable_prefix,
                    durable_history: overflow.durable_history(&opening.history_messages),
                    current_user_message: &opening.current_user_message,
                    within_turn_suffix: suffix.messages(),
                },
                parent,
            )
            .await
            {
                Ok(opened) => opened,
                Err(TurnCancelledError) => {
                    interrupt_before_dispatch(seams, turn, state, open, suffix).await?;
                    break 'step StepFlow::Over;
                }
            };
            let context = opened.opening.context;

            suffix.messages_mut().extend_from_slice(&opened.overlay.context_updates);

            let (advertised_names, advertised) = advertised_dynamic_tool_names(&state.selected_dynamic_tools);
            let bindings = advertised_mcp_bindings(&state.selected_dynamic_tools);
            let row_context = StatusRowContext {
                sink: seams.rows,
                describer: seams.describer,
                registry: seams.registry,
                turn: open.turn_id,
                advertised_dynamic_tool_names: &advertised,
                diff_markers: seams.diff_markers,
                subagent_status_renderer: seams.subagent_status_renderer,
            };
            let recording = BatchRecording {
                rows: &row_context,
                notices: seams.notices,
                rejected: seams.rejected,
                failed: seams.failed,
                inner_usage: seams.inner_usage,
                network: seams.accounting.journal(),
                activity: seams.activity,
                tracer: seams.tracer,
                trace_context: context,
                telemetry: seams.accounting.telemetry,
            };
            let mut stream = StreamChunkContext::new(
                StreamSurfaces {
                    text: seams.text,
                    lifecycle: seams.rows,
                    registry: seams.registry,
                    tracer: seams.tracer,
                    clock: seams.clock,
                    progress: seams.progress,
                    semantic: seams.semantic,
                },
                open.turn_id,
            )
            .at_step(step_id);
            stream
                .provisional_statuses_mut()
                .draw_in(Some(opened.opening.presentation_group));
            if state.recovery.restore_source
                && let Some(resuming) = &turn.job.recovery
                && let Some(source) = resuming.checkpoint.assistant_source.as_str()
            {
                stream
                    .restore_recovery_source(source, resuming.source_already_presented)
                    .await;
                stream.begin_recovery_attempt();
                state.recovery.restore_source = false;
            }

            let end = run_attempt_loop_with_overflow(
                AttemptLoopSeams {
                    usage: seams.usage,
                    session_spent: seams.session_spent,
                    parent_budget: seams.parent_budget,
                    completed_reply_count: &mut completed_reply_count,
                    step_id,
                    providers: seams.providers,
                    credential: TurnCredential {
                        active: state.authorization.clone(),
                        source: seams.credential.source,
                        account_id: seams.credential.account_id,
                        bound_host_provider: seams.credential.bound_host_provider.clone(),
                        refresher: seams.credential.refresher,
                    },
                    accounting: seams.accounting,
                    checkpoints: seams.checkpoints,
                    failed_prompt_restorer: seams.failed_prompt_restorer,
                    session_writer: seams.session_writer,
                    clock: seams.clock,
                    timer: seams.timer,
                    tracer: seams.tracer,
                    context,
                    pause: config.recovery_pause.as_ref(),
                    cancel: &config.cancel,
                    stream: &mut stream,
                    recovery_line: &mut open.recovery_line,
                    statuses: seams.statuses,
                    row_context: &row_context,
                    preparation: seams.preparation,
                    recording: &recording,
                    suffix: &mut *suffix,
                    advisor: seams.advisor,
                    finalization: &mut open.finalization,
                    finish_trace: &mut open.finish_trace,
                    record: &mut open.record,
                    stop_state: &mut open.stop_state,
                    summary: &mut open.summary,
                    abandoned: &mut open.abandoned,
                    state: &mut *state,
                    full_detail: seams.full_detail,
                    steering: seams
                        .steering
                        .as_deref_mut()
                        .map(|steering| steering as &mut dyn SteeringBoundarySource),
                    parent_delivery: seams.parent.map(|parent| ParentDelivery {
                        parent,
                        state: opened.parent_delivery,
                    }),
                    model_call: seams.model_call.map(|hook| ModelCallSeam {
                        hook,
                        ledger: &mut model_calls,
                        adoptions: seams.adoptions,
                    }),
                    history_recovery: seams.history_recovery,
                },
                AttemptLoopTurn {
                    config,
                    job: turn.job,
                    capabilities: &opening.capabilities,
                    opening: opened.opening,
                    turn_id,
                    user: open.user,
                    overlay: &opened.overlay,
                    stable_prefix: &opening.stable_prefix,
                    durable_history: &opening.history_messages,
                    listing_in_history: opening.listing_in_history.as_ref(),
                    current_user_message: &opening.current_user_message,
                    images: turn.images,
                    vision_tool_registered: turn.vision_tool_registered,
                    offered_tools: turn.offered_tools.clone(),
                },
                &mut overflow,
            )
            .await?;

            let answered = match end {
                AttemptLoopEnd::Over => break 'step StepFlow::Over,
                AttemptLoopEnd::Aborted => {
                    if config.cancel.is_cancelled() {
                        interrupt_before_dispatch(seams, turn, state, open, suffix).await?;
                    } else {
                        open.recovery_line.take_down(seams.statuses).await;
                        finish_exhausted_turn(seams, config, open, suffix, ExhaustedTurn::step_limit(&config.steps))
                            .await?;
                    }
                    break 'step StepFlow::Over;
                }
                // The loop head sees the spent budget and ends the turn on it.
                AttemptLoopEnd::TokenBudgetSpent => {
                    open.recovery_line.take_down(seams.statuses).await;
                    break 'step StepFlow::Again;
                }
                AttemptLoopEnd::Steered { partial_assistant } => {
                    if let Some(steering) = seams.steering.as_mut()
                        && append_immediate_steering_after_cancel(
                            *steering,
                            suffix.messages_mut(),
                            open.turn_id.get(),
                            &partial_assistant,
                        )
                    {
                        suffix.accept_progress_steering();
                    }
                    break 'step StepFlow::Again;
                }
                AttemptLoopEnd::Refused(refused) => {
                    open.recovery_line.take_down(seams.statuses).await;
                    end_on_http_refusal(
                        HttpFailureSeams {
                            clock: seams.clock,
                            errors: seams.errors,
                            finalization: &mut open.finalization,
                            stop_state: &mut open.stop_state,
                            summary: &open.summary,
                            finish_trace: &mut open.finish_trace,
                        },
                        RefusedRequest {
                            status: refused.refusal.status(),
                            body: refused.refusal.body(),
                            model: refused.request.model.as_str(),
                            capabilities: &opening.capabilities,
                            credential: seams.credential.source,
                            user: open.user.clone(),
                            current_turn_messages: suffix.messages(),
                            streamed_text: stream.raw_text(),
                            answer_content: None,
                        },
                    )
                    .await?;
                    // The provider would not serve this request, so resuming it could only
                    // send the same request again, and a later prompt would carry the refused
                    // input along as an interrupted turn. A refused credential is different:
                    // the request may be fine once the person signs in again, so that
                    // checkpoint stays for --continue-recovery.
                    if !refused.refusal.rejected_the_credential()
                        && let Some(store) = seams.checkpoints
                    {
                        store.clear().await?;
                    }
                    break 'step StepFlow::Over;
                }
                AttemptLoopEnd::Answered(answered) => *answered,
            };
            let AnsweredAttempt { request, settled } = answered;
            let mut answer = settled.completion;
            let streamed = stream.raw_text().to_owned();
            last_input_tokens = answer.usage.input_tokens.map(|tokens| {
                config
                    .history
                    .context_after_reply(tokens, answer_so_far(&streamed, &answer))
            });
            let mut provider_replay = completion_replay(
                &answer,
                ProviderSelection {
                    provider: turn.job.provider,
                    model: request.model.clone(),
                },
            )?;

            let SettledCalls { calls, remaining } = settle_provider_calls(
                suffix.messages(),
                &answer.tool_calls,
                answer.finish_reason,
                answer_so_far(&streamed, &answer),
                seams.tracer,
                context,
            );
            let kept = calls.into_owned();
            if kept.len() != answer.tool_calls.len() {
                provider_replay = if matches!(turn.job.provider, trogonai_harness_types::ProviderId::Configured(_)) {
                    trogonai_harness_gateway::project_configured_replay(provider_replay.as_ref(), &kept, true, true)
                        .map_err(|_| trogonai_harness_contracts::ProviderReplayError::InvalidProviderState)?
                } else {
                    trogonai_harness_gateway::project_replay_for_route(
                        provider_replay.as_ref(),
                        &kept,
                        answer.content.as_ref().is_some_and(|text| !text.is_empty()),
                        true,
                    )?
                };
            }
            answer.tool_calls = kept;
            match remaining {
                RemainingAnswer::AsSent => {}
                RemainingAnswer::TextAlone => answer.finish_reason = Some(FinishReason::Stop),
                RemainingAnswer::NothingNew => {
                    accept_answer(
                        AcceptedAnswerSeams {
                            turn: open.turn_id,
                            recovery_line: &mut open.recovery_line,
                            statuses: seams.statuses,
                            rows: stream.provisional_statuses_mut(),
                            lifecycle: seams.rows,
                            registry: seams.registry,
                        },
                        state,
                        AbandonedToolStart::default(),
                        &[],
                    )
                    .await?;
                    suffix.finish_tool_step(seams.clock);
                    break 'step StepFlow::Again;
                }
            }

            let verdict = AnswerVerdict::of(&answer, request.vision_mode, opened.opening.last_word);
            if let AnswerVerdict::Unusable(unusable) = verdict {
                if let Some(diagnostic) = unusable.diagnostic() {
                    let line = if request.is_recovery_continuation() {
                        RecoveryLine::Showing
                    } else {
                        RecoveryLine::Absent
                    };
                    let attempt = Attempt::new(state.recovery.attempt + 1, state.recovery.attempt_limit);
                    if let Some(status) = terminal_auto_retry(line, attempt, diagnostic) {
                        open.recovery_line.show(seams.statuses, status).await;
                    }
                }
                trace_unusable_answer(seams.tracer, context, &answer, unusable, state.pending_image_ids.len());
                open.finish_trace.finish(unusable.outcome());
                return Err(TurnExecutionError::Unusable(unusable));
            }

            accept_answer(
                AcceptedAnswerSeams {
                    turn: open.turn_id,
                    recovery_line: &mut open.recovery_line,
                    statuses: seams.statuses,
                    rows: stream.provisional_statuses_mut(),
                    lifecycle: seams.rows,
                    registry: seams.registry,
                },
                state,
                open.abandoned,
                &answer.tool_calls,
            )
            .await?;

            if let AnswerVerdict::LastWordCalledTools(last_word) = verdict {
                stream
                    .provisional_statuses_mut()
                    .finish_rejected_completions(&row_context, &answer.tool_calls)?;
                let tool_call_count = answer.tool_calls.len();
                let (scope, event) = rejected_tools_trace(last_word);
                trace_event!(seams.tracer, scope, event, context, "tool_call_count={tool_call_count}");
                finish_failed_turn_with_notice(
                    &mut open.finalization,
                    seams.clock,
                    seams.text,
                    &mut open.stop_state,
                    &open.summary,
                    &mut open.finish_trace,
                    FailedTurnNotice::ending(
                        open.user.clone(),
                        suffix.messages(),
                        crate::permission_recovery::ExhaustedTurn {
                            notice: &last_word_notice(last_word, config, seams.clock, suffix.messages()),
                            trace_outcome: last_word.trace_outcome(),
                        },
                    ),
                )
                .await?;
                break 'step StepFlow::Over;
            }

            if let AnswerVerdict::Refused(refused) = verdict {
                let fault = refused.fault();
                if refused.closes_rows_as_malformed_arguments() {
                    stream
                        .provisional_statuses_mut()
                        .finish_malformed_provider_tool_arguments(
                            seams.rows,
                            seams.registry,
                            open.turn_id,
                            &answer.tool_calls,
                        )?;
                    trace_event!(
                        seams.tracer,
                        AGENT_TRACE_SCOPE,
                        "provider_tool_arguments_rejected",
                        context,
                        "failure={fault} provenance=provider_executed"
                    );
                } else {
                    stream
                        .provisional_statuses_mut()
                        .finish_rejected_completions(&row_context, &answer.tool_calls)?;
                    match (refused.field(), refused.provenance()) {
                        (Some(field), _) => trace_event!(
                            seams.tracer,
                            AGENT_TRACE_SCOPE,
                            "authoritative_tool_admission_rejected",
                            context,
                            "field={field} failure={fault}"
                        ),
                        (None, Some(provenance)) => trace_event!(
                            seams.tracer,
                            AGENT_TRACE_SCOPE,
                            "authoritative_tool_admission_rejected",
                            context,
                            "failure={fault} provenance={provenance}"
                        ),
                        (None, None) => trace_event!(
                            seams.tracer,
                            AGENT_TRACE_SCOPE,
                            "authoritative_tool_admission_rejected",
                            context,
                            "failure={fault}"
                        ),
                    }
                }
                open.finish_trace.finish(refused.outcome());
                return Err(TurnExecutionError::RefusedCalls(refused));
            }

            trace_returned_tool_calls(seams.tracer, context, &answer.tool_calls);

            let canonical_calls: Vec<_> = answer
                .tool_calls
                .iter()
                .map(|call| seams.registry.canonical_call(call).unwrap_or_else(|| call.clone()))
                .collect();
            provider_replay = crate::execution_memory::unchanged_provider_replay(
                provider_replay.as_ref(),
                answer.content.as_deref(),
                answer.content.as_deref(),
                &answer.tool_calls,
                &canonical_calls,
            );
            answer.tool_calls = canonical_calls;

            let visibility = StreamVisibility::of(&stream);
            let observation = observe_step(seams.registry, visibility, &answer);
            settle_presentation_group(
                seams.tracer,
                context,
                &mut state.presentation_group,
                stream.provisional_statuses_mut(),
                open.turn_id,
                step_id,
                observation,
            );

            trace_step_completion(seams.tracer, context, step, &answer);
            let disposition = answer.disposition();
            // A completed empty call is charged and counted, but adds no history.
            let empty = disposition == Disposition::Completed
                && answer.tool_calls.is_empty()
                && answer_so_far(&streamed, &answer).trim().is_empty();
            if !empty {
                empty_replies = 0;
            }
            if empty && config.replies.empty_retries > 0 && opened.opening.last_word.is_none() {
                if empty_replies < config.replies.empty_retries {
                    empty_replies += 1;
                    if may_start_step(
                        config,
                        step + 1,
                        state.reply_tokens_spent,
                        session_budget(seams, config),
                    ) {
                        // The next step opens through the normal cancellation boundary.
                        let _ = crate::retry_delay::wait_for_recovery_delay(
                            seams.clock,
                            seams.timer,
                            &config.cancel,
                            config.replies.retry_delay,
                        )
                        .await;
                    }
                    break 'step StepFlow::Again;
                }
                finish_failed_turn_with_notice(
                    &mut open.finalization,
                    seams.clock,
                    seams.text,
                    &mut open.stop_state,
                    &open.summary,
                    &mut open.finish_trace,
                    FailedTurnNotice {
                        user: open.user.clone(),
                        current_turn_messages: suffix.messages(),
                        notice: "The provider returned no answer after repeated attempts.",
                        trace_outcome: PromptOutcome::EmptyResponse,
                    },
                )
                .await?;
                break 'step StepFlow::Over;
            }
            if config.replies.continue_cutoff
                && disposition == Disposition::LengthLimited
                && answer.tool_calls.is_empty()
                && opened.opening.last_word.is_none()
            {
                let partial = answer_so_far(&streamed, &answer);
                if !partial.is_empty() {
                    suffix.messages_mut().push(Message::Assistant {
                        content: Some(partial.to_owned()),
                        tool_calls: Vec::new(),
                        provider_replay: crate::execution_memory::unchanged_provider_replay(
                            provider_replay.as_ref(),
                            answer.content.as_deref(),
                            Some(partial),
                            &[],
                            &[],
                        ),
                        standalone_response: true,
                    });
                }
                let (kind, text) = seams.model_call.and_then(ModelCallHook::cutoff_notice).map_or(
                    (
                        ContextNoteKind::RuntimeGuidance,
                        "The model response was cut off at the output token limit. Continue from the partial answer.",
                    ),
                    |notice| (ContextNoteKind::StepStatus, notice),
                );
                suffix.messages_mut().push(Message::ContextNote {
                    note: ContextNote {
                        kind,
                        sources: Vec::new(),
                        text: text.into(),
                    },
                });
                append_completed_step_status(
                    seams.model_call,
                    seams.clock,
                    ContextNoteKind::StepStatus,
                    &mut model_calls,
                    suffix,
                )
                .await;
                break 'step StepFlow::Again;
            }
            let terminal_provider_completion =
                answer.is_terminal_provider_executed() && !answer_so_far(&streamed, &answer).trim().is_empty();
            let may_resend = disposition == Disposition::LengthLimited
                && !state.length_resend.is_active()
                && answer_so_far(&streamed, &answer).trim().is_empty()
                && !answer.tool_calls.iter().any(|call| {
                    matches!(
                        call.provenance,
                        trogonai_harness_types::chat::Provenance::ProviderExecuted { .. }
                    )
                })
                && may_start_step(
                    config,
                    step + 1,
                    state.reply_tokens_spent,
                    session_budget(seams, config),
                );
            let step_effort = state.length_resend.effort(&config.settings.effort);
            let lowered_effort = may_resend
                .then(|| crate::request_shape::length_resend_effort(&opening.capabilities, step_effort))
                .flatten();
            if let Some(effort) = lowered_effort {
                state.length_resend = crate::request_shape::LengthResend::Pending(effort);
                stream
                    .provisional_statuses_mut()
                    .finish_rejected_completions(&row_context, &answer.tool_calls)?;
                trace_event!(
                    seams.tracer,
                    AGENT_TRACE_SCOPE,
                    "length_limited_resend",
                    context,
                    "dropped_tool_calls={}",
                    answer.tool_calls.len()
                );
                seams
                    .text
                    .push_text(crate::runtime_deps::TextEmission::Operational(
                        "The reply ran out of output tokens before any text. Retrying with low effort.\n".to_owned(),
                    ))
                    .await;
                break 'step StepFlow::Again;
            }
            suffix.settle_provider_attempts();
            emit_provider_length_notice(seams.notices, disposition).await;

            if disposition == Disposition::LengthLimited && !answer.tool_calls.is_empty() {
                finish_length_limited_turn(
                    LengthLimitedSeams {
                        clock: seams.clock,
                        text: seams.text,
                        tracer: seams.tracer,
                        context,
                    },
                    &mut open.finalization,
                    &mut open.stop_state,
                    &open.summary,
                    &mut open.finish_trace,
                    LengthLimitedAnswer {
                        user: open.user.clone(),
                        answer: &answer,
                        streamed_text_len: streamed.len(),
                        current_turn_messages: suffix.messages(),
                    },
                )
                .await?;
                break 'step StepFlow::Over;
            }

            if !answer.tool_calls.is_empty() {
                let tool_calls = answer
                    .tool_calls
                    .iter()
                    .cloned()
                    .map(crate::lifecycle::replay_safe_call)
                    .collect::<Vec<_>>();
                let replay = if terminal_provider_completion {
                    trogonai_harness_gateway::project_replay_for_route(
                        provider_replay.as_ref(),
                        &tool_calls,
                        false,
                        true,
                    )?
                } else {
                    crate::execution_memory::unchanged_provider_replay(
                        provider_replay.as_ref(),
                        answer.content.as_deref(),
                        answer.content.as_deref(),
                        &answer.tool_calls,
                        &tool_calls,
                    )
                };
                suffix.messages_mut().push(Message::Assistant {
                    content: if terminal_provider_completion {
                        None
                    } else {
                        answer.content.clone()
                    },
                    tool_calls,
                    provider_replay: replay,
                    standalone_response: false,
                });
                if let Some(store) = seams.checkpoints.filter(|store| store.journals_progress()) {
                    store
                        .tool_intent(
                            live_checkpoint(
                                turn.job,
                                turn.config,
                                state,
                                open.user,
                                suffix,
                                seams.clock,
                                &seams.credential,
                            )?,
                            &answer.tool_calls,
                        )
                        .await?;
                }
                let notes_seen_after = match &state.project_notes {
                    Some(notes) => notes.begin_step(&answer.tool_calls).await,
                    None => false,
                };
                let mut batch = StepBatch::new();
                let mut settled_images: Vec<usize> = Vec::new();
                // The reviewer is shared by every turn on the connection, so the
                // turn hands it where this step's review calls are written down.
                let review_journal = seams.accounting.journal();
                let dispatched = dispatch_step_calls(
                    StepDispatchSeams {
                        tools: seams.tools,
                        advertised_dynamic_names: &advertised_names,
                        advertised_mcp_bindings: &bindings,
                        advertised_dynamic: &advertised,
                        lifecycle: &seams.lifecycle,
                        rows: &row_context,
                        recording: &recording,
                        notices: seams.notices,
                        registry: seams.registry,
                        tracer: seams.tracer,
                        trace_context: context,
                        output: seams.preparation,
                        turn: open.turn_id,
                        step: step_id,
                        permission_mode: turn.job.permission.mode,
                        context_enabled: turn.context_enabled,
                        review_root: crate::review_turn::ReviewRoot {
                            source: config.authority.source(),
                            current_prompt: &turn.job.prompt,
                            trusted_root_context: state.root_intent.as_ref().map_or("", |intent| intent.as_str()),
                            calls: review_journal
                                .as_ref()
                                .map_or(ReviewCalls::unrecorded(), |journal| ReviewCalls::recorded_in(journal)),
                        },
                    },
                    StepDispatchState {
                        statuses: stream.provisional_statuses_mut(),
                        suffix: &mut *suffix,
                        batch: &mut batch,
                        validation_retry: &mut state.terminal_validation_retry,
                        denials: &mut state.file_mutation_denials,
                        images: Some(SettledVisionAttempts {
                            settled: &mut settled_images,
                            catalog: turn.job.authorized_image_catalog.attachments(),
                        }),
                        delivery_state: &mut state.context_delivery,
                        stable_prefix: &mut opening.stable_prefix,
                        selected_dynamic_tools: &mut state.selected_dynamic_tools,
                        identical_failure_escalation: &mut state.identical_failure_escalation,
                    },
                    &request,
                    &answer.tool_calls,
                )
                .await
                .map_err(TurnExecutionError::Dispatching)?;
                if let StepDispatch::Finished(told) = dispatched {
                    crate::language_diagnostics::collect_step_diagnostics(
                        seams.tools.surfaces.language,
                        &mut batch,
                        &config.cancel,
                        seams.clock,
                        seams.tracer,
                        context,
                    )
                    .await;
                    close_step_suffix(
                        suffix,
                        &mut batch,
                        ReviewContinuation::enabled(config.review_enabled),
                        Some(SettledImages {
                            pending_ids: &mut state.pending_image_ids,
                            settled_ids: settled_images,
                        }),
                    )?;
                    append_completed_step_status(
                        seams.model_call,
                        seams.clock,
                        ContextNoteKind::StepStatus,
                        &mut model_calls,
                        suffix,
                    )
                    .await;
                    let mut execution =
                        build_execution_memory(seams.clock, suffix.messages()).map_err(FinalizationError::from)?;
                    suffix.apply_review_feedback(&mut execution);
                    finish_assistant_terminal(
                        &mut open.finalization,
                        AssistantTerminal {
                            user: open.user.clone(),
                            assistant_text: told,
                            provider_replay: None,
                            execution,
                            summary: Some(open.summary.finish(seams.clock)),
                            outcome: TurnPresentationOutcome::Completed,
                            disposition: None,
                            trace_outcome: PromptOutcome::Assistant,
                        },
                        &mut open.finish_trace,
                    )
                    .await
                    .map_err(FinalizationError::from)?;
                    break 'step StepFlow::Over;
                }
                if let StepDispatch::Stopped(stopped) = dispatched {
                    let model = turn.job.route.model.clone();
                    let mut route = crate::checkpoint::RecoveryRoute::new(
                        model.clone(),
                        config.settings.fast_mode,
                        state.recovery.route_fast_mode,
                    );
                    route.authority = Some(seams.credential.authority(turn.job.provider, model));
                    crate::checkpoint::persist_terminal_checkpoint(
                        seams.checkpoints,
                        seams.clock,
                        crate::checkpoint::InterruptedTurn {
                            turn_id: NonZeroU64::new(open.turn_id.get()).ok_or(TurnExecutionError::Unnamed)?,
                            user: open.user.clone(),
                            current_turn_messages: suffix.messages(),
                        },
                        crate::checkpoint::RecoveryDecision {
                            cause: state.recovery.cause,
                            strategy: Some(crate::recovery::Strategy::Stop),
                            tool_state: state.recovery.tool_evidence,
                            assistant_source: open
                                .stop_state
                                .checkpoint_assistant_source(answer.content.as_deref().unwrap_or_default())
                                .into_owned(),
                            route,
                            attempts: crate::checkpoint::RecoveryAttempts::new(
                                state.recovery.attempt_limit,
                                state.recovery.attempt,
                            )
                            .settled(),
                        },
                        seams.tracer,
                        context,
                    )
                    .await?;
                    interrupt_turn(
                        InterruptSeams {
                            clock: seams.clock,
                            tracer: seams.tracer,
                            context,
                            recovery_line: &mut open.recovery_line,
                            statuses: seams.statuses,
                            finalization: &mut open.finalization,
                            finish_trace: &mut open.finish_trace,
                            record: &mut open.record,
                        },
                        InterruptedTurn {
                            user: open.user,
                            partial_assistant: None,
                            active_tool_call: stopped.as_deref(),
                            completed_tool_names: suffix.completed_tool_names(),
                            current_turn_messages: suffix.messages(),
                            retained_candidate: open.stop_state.retained_candidate.as_deref(),
                        },
                    )
                    .await?;
                    clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
                    break 'step StepFlow::Over;
                }
                crate::language_diagnostics::collect_step_diagnostics(
                    seams.tools.surfaces.language,
                    &mut batch,
                    &config.cancel,
                    seams.clock,
                    seams.tracer,
                    context,
                )
                .await;
                close_step_suffix(
                    suffix,
                    &mut batch,
                    ReviewContinuation::enabled(config.review_enabled),
                    Some(SettledImages {
                        pending_ids: &mut state.pending_image_ids,
                        settled_ids: settled_images,
                    }),
                )?;
                state.finish_review.stepped(batch.had_writes());
                if let Some(notes) = &mut state.project_notes {
                    notes.stepped(batch.had_writes(), notes_seen_after).await;
                }
                if let Some(ended) = stop_for_repeated_validation(
                    &mut state.terminal_validation_retry,
                    seams.notices,
                    &mut open.stop_state,
                )
                .await
                {
                    append_completed_step_status(
                        seams.model_call,
                        seams.clock,
                        ContextNoteKind::StepStatus,
                        &mut model_calls,
                        suffix,
                    )
                    .await;
                    let mut execution =
                        build_execution_memory(seams.clock, suffix.messages()).map_err(FinalizationError::from)?;
                    suffix.apply_review_feedback(&mut execution);
                    crate::finalization::finish_retained_assistant_terminal(
                        &mut open.finalization,
                        AssistantTerminal {
                            user: open.user.clone(),
                            assistant_text: if open.stop_state.retained_candidate.is_some() {
                                open.stop_state.latest_partial.clone().unwrap_or_default()
                            } else {
                                ended.assistant_text
                            },
                            provider_replay: None,
                            execution,
                            summary: Some(open.summary.finish(seams.clock)),
                            outcome: TurnPresentationOutcome::Completed,
                            disposition: None,
                            trace_outcome: ended.outcome,
                        },
                        open.stop_state.retained_candidate.as_deref(),
                        &mut open.finish_trace,
                    )
                    .await
                    .map_err(FinalizationError::from)?;
                    break 'step StepFlow::Over;
                }
                if !terminal_provider_completion {
                    suffix.finish_tool_step(seams.clock);
                    append_completed_step_status(
                        seams.model_call,
                        seams.clock,
                        ContextNoteKind::StepStatus,
                        &mut model_calls,
                        suffix,
                    )
                    .await;
                    break 'step StepFlow::Again;
                }
            }

            let said = answer_so_far(&streamed, &answer).to_owned();
            if disposition == Disposition::Completed
                && said.trim().is_empty()
                && open
                    .stop_state
                    .retained_candidate
                    .as_deref()
                    .is_none_or(|candidate| candidate.trim().is_empty())
                && !suffix.messages().iter().any(|message| match message {
                    Message::Assistant {
                        content, tool_calls, ..
                    } => !tool_calls.is_empty() || content.as_deref().is_some_and(|text| !text.trim().is_empty()),
                    Message::ToolResult { .. } => true,
                    _ => false,
                })
            {
                finish_failed_turn_with_notice(
                    &mut open.finalization,
                    seams.clock,
                    seams.text,
                    &mut open.stop_state,
                    &open.summary,
                    &mut open.finish_trace,
                    FailedTurnNotice {
                        user: open.user.clone(),
                        current_turn_messages: suffix.messages(),
                        notice: "The provider returned no answer. Please retry the request.",
                        trace_outcome: PromptOutcome::EmptyResponse,
                    },
                )
                .await?;
                break 'step StepFlow::Over;
            }
            let final_replay = if terminal_provider_completion {
                let projected =
                    trogonai_harness_gateway::project_replay_for_route(provider_replay.as_ref(), &[], true, false)?;
                crate::execution_memory::unchanged_provider_replay(
                    projected.as_ref(),
                    answer.content.as_deref(),
                    Some(&said),
                    &[],
                    &[],
                )
            } else {
                crate::execution_memory::unchanged_provider_replay(
                    provider_replay.as_ref(),
                    answer.content.as_deref(),
                    Some(&said),
                    &answer.tool_calls,
                    &[],
                )
            };
            match SilentStepEnding::of(
                &mut state.silent_asks,
                &said,
                disposition,
                opened.opening.last_word,
                may_start_step(
                    config,
                    step + 1,
                    state.reply_tokens_spent,
                    session_budget(seams, config),
                ),
                suffix.ran_tools(),
            ) {
                SilentStepEnding::LastWordFellThrough(last_word) => {
                    finish_failed_turn_with_notice(
                        &mut open.finalization,
                        seams.clock,
                        seams.text,
                        &mut open.stop_state,
                        &open.summary,
                        &mut open.finish_trace,
                        FailedTurnNotice::ending(
                            open.user.clone(),
                            suffix.messages(),
                            crate::permission_recovery::ExhaustedTurn {
                                notice: &last_word_notice(last_word, config, seams.clock, suffix.messages()),
                                trace_outcome: last_word.trace_outcome(),
                            },
                        ),
                    )
                    .await?;
                    break 'step StepFlow::Over;
                }
                SilentStepEnding::LastWordAskedAgain(last_word) => {
                    trace_event!(
                        seams.tracer,
                        AGENT_TRACE_SCOPE,
                        "last_word_asked_again",
                        context,
                        "last_word={last_word:?}"
                    );
                    // The empty reply is not kept: some providers refuse an
                    // assistant message with neither text nor tool calls.
                    suffix.append_user_continuation(crate::constants::REPORT_DUE_SILENT_RETRY);
                    break 'step StepFlow::Again;
                }
                SilentStepEnding::AsksForAnAccount => {
                    trace_log!(
                        seams.tracer,
                        AGENT_TRACE_SCOPE,
                        "asking for an account of an empty answer after tool work"
                    );
                    // As above, the empty reply is not kept.
                    suffix.append_user_continuation(crate::constants::SUMMARIZE_WHAT_YOU_DID);
                    break 'step StepFlow::Again;
                }
                SilentStepEnding::Settles => {}
            }
            let stop_already_asked = open.stop_state.dispatched;
            let held_to = config.contract.current();
            let ending = settle_terminal_completion(
                CompletionSeams {
                    lifecycle: &seams.lifecycle,
                    cancel: &config.cancel,
                    recording: &recording,
                    text: seams.text,
                    contract: held_to.as_deref(),
                    // Once the run is told to wind down, a review would only
                    // start the changes that note just stopped.
                    finish_review: config
                        .finish_review
                        .as_deref()
                        .filter(|_| opened.opening.last_word.is_none() && !state.told_to_wind_down())
                        .map(|guidance| (guidance, &mut state.finish_review)),
                    project_notes: state
                        .project_notes
                        .as_mut()
                        .filter(|_| opened.opening.last_word.is_none()),
                },
                &mut open.stop_state,
                &mut *suffix,
                open.turn_id,
                TerminalCompletion {
                    raw_text: &said,
                    content: &said,
                    provider_replay: final_replay.as_ref(),
                    disposition,
                    can_continue: may_start_step(
                        config,
                        step + 1,
                        state.reply_tokens_spent,
                        session_budget(seams, config),
                    ),
                    stands_in_for_silence: true,
                    step: step_id,
                },
            )
            .await;
            match ending {
                StepEnding::NextStep => {
                    append_completed_step_status(
                        seams.model_call,
                        seams.clock,
                        ContextNoteKind::StepStatus,
                        &mut model_calls,
                        suffix,
                    )
                    .await;
                    StepFlow::Again
                }
                StepEnding::Stopped
                    if let Some(steering) = seams.steering.as_mut()
                        && append_immediate_steering_after_cancel(
                            *steering,
                            suffix.messages_mut(),
                            open.turn_id.get(),
                            "",
                        ) =>
                {
                    suffix.accept_progress_steering();
                    open.stop_state.retained_candidate = None;
                    open.stop_state.latest_partial = None;
                    StepFlow::Again
                }
                StepEnding::Stopped => {
                    let model = turn.job.route.model.clone();
                    let mut route = crate::checkpoint::RecoveryRoute::new(
                        model.clone(),
                        config.settings.fast_mode,
                        state.recovery.route_fast_mode,
                    );
                    route.authority = Some(seams.credential.authority(turn.job.provider, model));
                    crate::checkpoint::persist_terminal_checkpoint(
                        seams.checkpoints,
                        seams.clock,
                        crate::checkpoint::InterruptedTurn {
                            turn_id: NonZeroU64::new(open.turn_id.get()).ok_or(TurnExecutionError::Unnamed)?,
                            user: open.user.clone(),
                            current_turn_messages: suffix.messages(),
                        },
                        crate::checkpoint::RecoveryDecision {
                            cause: state.recovery.cause,
                            strategy: Some(crate::recovery::Strategy::Stop),
                            tool_state: state.recovery.tool_evidence,
                            assistant_source: open.stop_state.checkpoint_assistant_source("").into_owned(),
                            route,
                            attempts: crate::checkpoint::RecoveryAttempts::new(
                                state.recovery.attempt_limit,
                                state.recovery.attempt,
                            )
                            .settled(),
                        },
                        seams.tracer,
                        context,
                    )
                    .await?;
                    interrupt_turn(
                        InterruptSeams {
                            clock: seams.clock,
                            tracer: seams.tracer,
                            context,
                            recovery_line: &mut open.recovery_line,
                            statuses: seams.statuses,
                            finalization: &mut open.finalization,
                            finish_trace: &mut open.finish_trace,
                            record: &mut open.record,
                        },
                        InterruptedTurn {
                            user: open.user,
                            partial_assistant: Some(&said),
                            active_tool_call: None,
                            completed_tool_names: suffix.completed_tool_names(),
                            current_turn_messages: suffix.messages(),
                            retained_candidate: open.stop_state.retained_candidate.as_deref(),
                        },
                    )
                    .await?;
                    clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
                    StepFlow::Over
                }
                StepEnding::Finish(mut finished) => {
                    let may_continue = may_start_step(
                        config,
                        step + 1,
                        state.reply_tokens_spent,
                        session_budget(seams, config),
                    );
                    if may_continue && let Some(steering) = seams.steering.as_mut() {
                        steering
                            .prepare_steering_boundary(open.turn_id.get(), SteeringBoundaryKind::Finalizing)
                            .await;
                    }
                    if may_continue
                        && let Some(steering) = seams.steering.as_mut()
                        && append_pending_steering_after_assistant(
                            *steering,
                            suffix.messages_mut(),
                            open.turn_id.get(),
                            &finished.assistant_text,
                            crate::execution_memory::unchanged_provider_replay(
                                final_replay.as_ref(),
                                Some(&said),
                                Some(&finished.assistant_text),
                                &[],
                                &[],
                            ),
                            turn.config.authority.origin,
                            SteeringBoundaryKind::Finalizing,
                        )
                    {
                        suffix.accept_progress_steering();
                        if !stop_already_asked {
                            open.stop_state.retained_candidate = None;
                            open.stop_state.latest_partial = None;
                            open.stop_state.dispatched = false;
                        }
                        StepFlow::Again
                    } else {
                        append_completed_step_status(
                            seams.model_call,
                            seams.clock,
                            ContextNoteKind::AnswerStatus,
                            &mut model_calls,
                            suffix,
                        )
                        .await;
                        if let Some(mark) = opened.opening.last_word.and_then(LastWord::summary_mark) {
                            // Whoever delegated reads only the answer, and a
                            // summary reads like a finished job unless it says
                            // otherwise. The model was asked to say so, but a
                            // mark the runtime writes cannot be left out.
                            seams
                                .text
                                .push_text(crate::runtime_deps::TextEmission::Operational(format!("\n{mark}\n")))
                                .await;
                            let kept = finished.assistant_text.trim_end().len();
                            finished.assistant_text.truncate(kept);
                            finished.assistant_text.push_str("\n\n");
                            finished.assistant_text.push_str(mark);
                        }
                        if let Some(store) = seams.checkpoints.filter(|store| store.journals_progress())
                            && !finished.assistant_text.is_empty()
                        {
                            let mut saved = live_checkpoint(
                                turn.job,
                                turn.config,
                                state,
                                open.user,
                                suffix,
                                seams.clock,
                                &seams.credential,
                            )?;
                            saved.assistant_source = trogonai_harness_session::DurableBytes::new(
                                finished.assistant_text.clone().into_bytes(),
                            );
                            saved.action = trogonai_harness_types::ModelRecoveryAction::DeliveringResponse;
                            store.progress(saved).await?;
                        }
                        let mut execution =
                            build_execution_memory(seams.clock, suffix.messages()).map_err(FinalizationError::from)?;
                        suffix.apply_review_feedback(&mut execution);
                        let retained = open.stop_state.retained_candidate.as_deref().filter(|candidate| {
                            suffix.messages().iter().any(|message| {
                                matches!(
                                    message,
                                    Message::Assistant {
                                        content: Some(content),
                                        tool_calls,
                                        provider_replay: Some(_),
                                        standalone_response: true,
                                    } if content == candidate && tool_calls.is_empty()
                                )
                            })
                        });
                        crate::finalization::finish_retained_assistant_terminal(
                            &mut open.finalization,
                            AssistantTerminal {
                                user: open.user.clone(),
                                provider_replay: crate::execution_memory::unchanged_provider_replay(
                                    final_replay.as_ref(),
                                    Some(&said),
                                    Some(&finished.assistant_text),
                                    &[],
                                    &[],
                                ),
                                assistant_text: finished.assistant_text,
                                execution,
                                summary: Some(open.summary.finish(seams.clock)),
                                // A contract the model could not meet is not a completed
                                // turn, whatever the model said about it.
                                outcome: if finished.outcome == PromptOutcome::ContractUnmet {
                                    TurnPresentationOutcome::Failed
                                } else {
                                    TurnPresentationOutcome::Completed
                                },
                                disposition: (disposition == Disposition::LengthLimited)
                                    .then_some(Disposition::LengthLimited),
                                trace_outcome: finished.outcome,
                            },
                            retained,
                            &mut open.finish_trace,
                        )
                        .await
                        .map_err(FinalizationError::from)?;
                        StepFlow::Over
                    }
                }
            }
        };
        open.abandoned = AbandonedToolStart::default();
        match flow {
            StepFlow::Over => return Ok(()),
            StepFlow::Again => step += 1,
        }
    }

    let token_notice;
    let ceiling_reached = session_budget(seams, config).and_then(|budget| budget.reached());
    let exhausted = if !config.turn_tokens.allows_more(state.reply_tokens_spent) {
        token_notice = crate::constants::token_limit_notice(config.turn_tokens.count());
        ExhaustedTurn::token_limit(&token_notice)
    } else if let Some(reached) = ceiling_reached {
        token_notice = crate::constants::session_ceiling_notice(reached);
        ExhaustedTurn::token_limit(&token_notice)
    } else {
        trace_step_limit_reached(
            seams.tracer,
            StepLimitTrace {
                context: state.last_step_context,
                step_index: state.current_step_index,
                step_limit: step,
                gateway_message_count: state.last_gateway_message_count,
                completed_tool_names: suffix.completed_tool_names(),
                last_tool_call: state.last_tool_call.as_ref(),
            },
        );
        exhausted_turn(suffix.messages(), &config.steps, step)
    };
    finish_exhausted_turn(seams, config, open, suffix, exhausted).await
}

async fn finish_exhausted_turn(
    seams: &TurnRunSeams<'_, '_>,
    config: &RuntimeConfig,
    open: &mut OpenTurn<'_>,
    suffix: &TurnSuffix<'_>,
    exhausted: ExhaustedTurn<'_>,
) -> Result<(), TurnExecutionError> {
    if matches!(
        config.steps.on_limit,
        crate::runtime_config::StepLimitPolicy::ReturnNotice(_)
    ) && exhausted.trace_outcome == PromptOutcome::StepLimit
        && !config.cancel.is_cancelled()
        && config.contract.current().is_none()
    {
        let mut execution = build_execution_memory(seams.clock, suffix.messages()).map_err(FinalizationError::from)?;
        suffix.apply_review_feedback(&mut execution);
        seams
            .text
            .push_text(crate::runtime_deps::TextEmission::AssistantSource(
                exhausted.notice.to_owned(),
            ))
            .await;
        finish_assistant_terminal(
            &mut open.finalization,
            AssistantTerminal {
                user: open.user.clone(),
                assistant_text: exhausted.notice.to_owned(),
                provider_replay: None,
                execution,
                summary: Some(open.summary.finish(seams.clock)),
                outcome: TurnPresentationOutcome::Completed,
                disposition: None,
                trace_outcome: PromptOutcome::StepLimit,
            },
            &mut open.finish_trace,
        )
        .await
        .map_err(FinalizationError::from)?;
        return Ok(());
    }
    finish_failed_turn_with_notice(
        &mut open.finalization,
        seams.clock,
        seams.text,
        &mut open.stop_state,
        &open.summary,
        &mut open.finish_trace,
        FailedTurnNotice::ending(open.user.clone(), suffix.messages(), exhausted),
    )
    .await?;
    Ok(())
}

/// The session's budget under its ceiling and the budgets above it, when
/// anything keeps count of what it spent.
fn session_budget<'s>(
    seams: &TurnRunSeams<'s, '_>,
    config: &RuntimeConfig,
) -> Option<crate::session_spend::SessionBudget<'s>> {
    seams
        .session_spent
        .map(|tokens| crate::session_spend::SessionBudget::new(tokens, config.session_tokens, seams.parent_budget))
}

#[cfg(test)]
#[path = "turn_execution_suite_tests.rs"]
mod tests;
