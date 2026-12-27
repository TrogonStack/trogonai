//! What one step of tool work adds to the turn.
//!
//! Two things are being accumulated here and they do not have the same
//! lifetime. The messages and the names of the calls that finished belong to
//! the turn and outlive every step in it; the counts of how the batch went are
//! reset at the top of each step. They are two types for that reason: a step
//! that resets its own counts cannot reset the turn along with them.

use trogonai_harness_contracts::is_failure;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_tooling::{OutputLimit, Registry, is_provider_search_alias};
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, ToolCall, ToolStatus};
use trogonai_harness_types::result::ToolDeferral;
use trogonai_harness_types::{
    PersistedToolStatus, ProviderCompletion, ToolActivityKind, ToolAdmission, ToolCallId, ToolName, ToolResultMemory,
};

use crate::checkpoint::AGENT_TRACE_SCOPE;
use crate::observation::{Event, Observation};
use crate::parallel_execution::{InnerToolUsageSink, ParallelToolAttempt, report_inner_tool_usage};
use crate::provider_calls::{has_tool_result, provider_executed_result};
use crate::runtime_deps::{
    CommittedFilePublisher, DeferredCompletionPublisher, FailedCallRecorder, NoticeSink, PermissionFeedbackPublisher,
    RejectedCallRecorder, ToolActivityPhase, ToolActivityRecorder,
};
use crate::runtime_execution_memory::{
    capture_committed_file_presentation, local_result_status, merge_execution_result_memory, prepare_tool_model_output,
};
use crate::telemetry::tool_execution_result_kind;
use crate::tool_admission::{IdenticalFailureEscalationState, append_identical_failure_escalation};
use crate::tool_contracts::{
    SecondaryPublicationReport, ToolExecutionResult, ToolExecutionStatus, TransportPublicationOutcome,
};
use crate::tool_presentation::{
    AuthoritativeStart, DeniedStatusLabel, ExecutedRow, LifecycleDeliveryFailedError, ProvisionalToolStatuses,
    StatusRowContext, VisibleRow, finish_committed_file_status, finish_executed_tool_status,
    start_tool_visible_lifecycle,
};
use crate::tool_progress::{ProgressEnding, StallWarning, ToolObservation, ToolProgress, ToolProgressPolicy};
use crate::turn_telemetry::{TurnTelemetry, ran_outcome};

use crate::constants::{DEGRADED_REPORTING_NOTICE, REVIEW_PROMPT, SUBAGENT_TRACE_SCOPE, TOOL_TRACE_SCOPE};

/// Whether a step that wrote something asks the model to read it back.
///
/// It is a setting rather than a fact about the batch, and the call site reads no better for
/// saying `true`, so it travels as its own two-valued type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewContinuation {
    /// The model is asked to review what it just changed.
    Requested,
    /// It is not.
    NotRequested,
}

impl ReviewContinuation {
    /// Reads the setting as the runtime config states it.
    #[must_use]
    pub const fn enabled(enabled: bool) -> Self {
        if enabled { Self::Requested } else { Self::NotRequested }
    }
}

/// How one result counts toward the step it belongs to.
///
/// [`Self::default`] is written out rather than derived because a result counts
/// toward the step total unless the caller says otherwise, and a derived
/// `Default` would silently say the opposite.
#[derive(Debug, Clone, Copy)]
pub struct ToolResultAccounting {
    /// Whether this result is one of the calls the step is judged on.
    pub counts_toward_total: bool,
    /// Whether it is one of the calls that failed.
    pub counts_as_error: bool,
    /// Whether the call is remembered by name as one that finished.
    pub records_completion: bool,
    /// Whether the call changed a file, which is what a review continuation
    /// waits for.
    pub marks_write: bool,
    /// The outcome to persist, when the caller knows better than the error
    /// count does.
    pub status: Option<PersistedToolStatus>,
    /// The live provider outcome when more specific than the durable outcome.
    pub live_status: Option<ToolStatus>,
    /// Host review feedback retained for the agent, not security evidence.
    pub review_feedback: bool,
}

impl Default for ToolResultAccounting {
    fn default() -> Self {
        Self {
            counts_toward_total: true,
            counts_as_error: false,
            records_completion: false,
            marks_write: false,
            status: None,
            live_status: None,
            review_feedback: false,
        }
    }
}

/// The default live outcome when only a durable outcome is available.
const fn message_status(status: PersistedToolStatus) -> ToolStatus {
    match status {
        PersistedToolStatus::Success => ToolStatus::Success,
        PersistedToolStatus::Failure => ToolStatus::Error,
        PersistedToolStatus::Denied => ToolStatus::Denied,
    }
}

fn execution_status(execution: &ToolExecutionResult, model_output: &str) -> PersistedToolStatus {
    if execution.was_denied() {
        PersistedToolStatus::Denied
    } else {
        local_result_status(execution.status == ToolExecutionStatus::Success, model_output)
    }
}

/// How one step's batch of calls went.
///
/// Reset at the top of every step, which is why it holds nothing the turn needs
/// afterwards.
#[derive(Debug, Default)]
pub struct StepBatch {
    error_count: usize,
    total_count: usize,
    had_writes: bool,
    pending_feedback: Vec<Message>,
    written_paths: Vec<std::path::PathBuf>,
    diagnostics: Option<Message>,
}

impl StepBatch {
    /// A step that has run nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            error_count: 0,
            total_count: 0,
            had_writes: false,
            pending_feedback: Vec::new(),
            written_paths: Vec::new(),
            diagnostics: None,
        }
    }

    /// Remembers a file this step committed, once however often it was written.
    pub fn record_written(&mut self, path: std::path::PathBuf) {
        if !self.written_paths.contains(&path) {
            self.written_paths.push(path);
        }
    }

    /// The files this step committed, handed over once.
    pub fn take_written_paths(&mut self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.written_paths)
    }

    /// Holds what the language servers said about this step's files.
    ///
    /// Held rather than appended for the same reason as permission feedback:
    /// it follows every result of the step, never sits between two.
    pub fn hold_diagnostics(&mut self, message: Message) {
        self.diagnostics = Some(message);
    }

    /// How many of this step's calls failed.
    #[must_use]
    pub const fn error_count(&self) -> usize {
        self.error_count
    }

    /// How many of them there were.
    #[must_use]
    pub const fn total_count(&self) -> usize {
        self.total_count
    }

    /// Whether any of them changed a file.
    #[must_use]
    pub const fn had_writes(&self) -> bool {
        self.had_writes
    }

    /// What the person said while approving these calls, not yet handed over.
    #[must_use]
    pub fn pending_feedback(&self) -> &[Message] {
        &self.pending_feedback
    }

    /// Whether the step ran calls and every one of them failed.
    ///
    /// A step that ran nothing has not failed everything: the caller uses this
    /// to decide the turn is going nowhere, and no calls is not that.
    #[must_use]
    pub const fn all_tool_results_failed(&self) -> bool {
        self.total_count > 0 && self.error_count == self.total_count
    }

    /// Holds what the person said while approving one call.
    ///
    /// Held rather than appended because it is a user message, and a user message between two
    /// tool results is a transcript the provider rejects.
    pub fn append_permission_feedback<S: AsRef<str>>(&mut self, source_tool_call_id: &ToolCallId, feedback: &[S]) {
        for text in feedback {
            let text = text.as_ref();
            if text.is_empty() {
                continue;
            }
            self.pending_feedback
                .push(Message::permission_feedback(text).about_call(source_tool_call_id.clone()));
        }
    }
}

/// Holds what the person said, and lets the surface show it too.
///
/// The step keeps its own copy because the model has to be told, in an order
/// the provider accepts; the surface is told separately because a person
/// scrolling back should see what they said where they said it, not only after
/// the step that carried it has finished.
pub async fn append_permission_feedback_after_tool_result<S: AsRef<str>>(
    batch: &mut StepBatch,
    publisher: &dyn PermissionFeedbackPublisher,
    source_tool_call_id: &ToolCallId,
    feedback: &[S],
) {
    batch.append_permission_feedback(source_tool_call_id, feedback);
    for text in feedback {
        let text = text.as_ref();
        if text.is_empty() {
            continue;
        }
        publisher.push_user_feedback(text).await;
    }
}

/// What this turn has added since the model last saw it.
///
/// Lives for the whole turn: a step appends to it and then resets its own
/// [`StepBatch`], leaving this untouched.
#[derive(Default)]
pub struct TurnSuffix<'clock> {
    clock: Option<&'clock dyn trogonai_harness_host::Clock>,
    messages: Vec<Message>,
    /// What the provider ran for attempts of the step in progress, whose answers broke off.
    attempted_provider_calls: Vec<ToolCall>,
    completed_tool_names: Vec<ToolName>,
    review_feedback_calls: Vec<ToolCallId>,
    progress: ToolProgress,
    observation: Option<Observation>,
}

impl std::fmt::Debug for TurnSuffix<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TurnSuffix")
            .field("messages", &self.messages)
            .field("attempted_provider_calls", &self.attempted_provider_calls)
            .field("completed_tool_names", &self.completed_tool_names)
            .field("review_feedback_calls", &self.review_feedback_calls)
            .field("progress", &self.progress)
            .field("observation", &self.observation)
            .finish_non_exhaustive()
    }
}

impl<'clock> TurnSuffix<'clock> {
    /// A turn that has added nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            messages: Vec::new(),
            attempted_provider_calls: Vec::new(),
            completed_tool_names: Vec::new(),
            review_feedback_calls: Vec::new(),
            progress: ToolProgress::new(ToolProgressPolicy::DEFAULT),
            observation: None,
            clock: None,
        }
    }

    /// A turn picking up what a recovered checkpoint had already added.
    ///
    /// Completed tool names start empty on a resume because they name what this run of the turn
    /// has finished, not what an earlier run did.
    #[must_use]
    pub const fn resuming(messages: Vec<Message>) -> Self {
        Self {
            messages,
            attempted_provider_calls: Vec::new(),
            completed_tool_names: Vec::new(),
            review_feedback_calls: Vec::new(),
            progress: ToolProgress::new(ToolProgressPolicy::DEFAULT),
            observation: None,
            clock: None,
        }
    }

    /// Stamps newly accepted results with the injected host clock.
    #[must_use]
    pub fn with_clock(mut self, clock: &'clock dyn trogonai_harness_host::Clock) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Tells `observation` about each result this turn accepts.
    #[must_use]
    pub fn with_observation(mut self, observation: Option<Observation>) -> Self {
        self.observation = observation;
        self
    }

    pub(crate) fn with_tool_progress(mut self, policy: ToolProgressPolicy) -> Self {
        self.progress = ToolProgress::new(policy);
        self
    }

    pub(crate) fn finish_tool_step(&mut self, clock: &dyn trogonai_harness_host::Clock) {
        self.progress.finish_step(clock);
    }

    pub(crate) fn tool_progress_ending(&self) -> Option<ProgressEnding> {
        self.progress.ending()
    }

    /// Tells the model once that its steps keep repeating, while it can still
    /// change course.
    ///
    /// It rides in a user message, because a model that ignores the same text
    /// among its standing instructions acts on it beside the request.
    pub(crate) fn warn_of_stalled_progress(&mut self) -> Option<StallWarning> {
        let warning = self.progress.take_warning()?;
        let mut called = Vec::new();
        for message in self.messages.iter().rev() {
            match message {
                Message::ToolResult { tool_name, .. } if !called.contains(&tool_name) => called.push(tool_name),
                Message::Assistant { .. } => break,
                _ => {}
            }
        }
        let note = warning.note(&called).render();
        self.append_user_continuation(&note);
        Some(warning)
    }

    pub(crate) fn accept_progress_steering(&mut self) {
        self.progress.accept_steering();
    }

    /// What the next request carries beyond the conversation so far.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The calls the provider ran for earlier attempts of the step in progress.
    ///
    /// The next attempt may ask for them again, and they must not be written down twice. A resumed
    /// turn starts without them, so there a repeat is recognised only by its result as well.
    #[must_use]
    pub fn attempted_provider_calls(&self) -> &[ToolCall] {
        &self.attempted_provider_calls
    }

    /// Ends the step those attempts belong to, because an answer to it was accepted.
    pub(crate) fn settle_provider_attempts(&mut self) {
        self.attempted_provider_calls.clear();
    }

    /// Whether this turn has asked for or run a tool so far.
    #[must_use]
    pub fn ran_tools(&self) -> bool {
        self.messages.iter().any(|message| match message {
            Message::Assistant { tool_calls, .. } => !tool_calls.is_empty(),
            Message::ToolResult { .. } => true,
            _ => false,
        })
    }

    /// The same messages, for a caller that appends steering guidance to them.
    pub fn messages_mut(&mut self) -> &mut Vec<Message> {
        &mut self.messages
    }

    /// The calls that finished, in the order they did.
    ///
    /// A turn stopped partway through is written down with these, which is what
    /// tells the next turn what already happened.
    #[must_use]
    pub fn completed_tool_names(&self) -> &[ToolName] {
        &self.completed_tool_names
    }

    /// Hands the accumulated messages to a caller that is done with the turn.
    #[must_use]
    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }

    /// Records the model asking for a batch of calls.
    pub fn append_assistant_step(&mut self, content: Option<String>, tool_calls: Vec<ToolCall>) {
        self.messages.push(Message::assistant(content, tool_calls));
    }

    /// Records what one call produced, and counts it toward the step.
    pub fn append_tool_result(
        &mut self,
        batch: &mut StepBatch,
        tool_call: &ToolCall,
        model_output: impl Into<String>,
        memory: Option<ToolResultMemory>,
        accounting: ToolResultAccounting,
        identical_failure_escalation: Option<&mut IdenticalFailureEscalationState>,
    ) {
        self.append_observed_tool_result(
            batch,
            tool_call,
            model_output,
            memory,
            accounting,
            identical_failure_escalation,
            None,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "retains original evidence beside the existing result projection"
    )]
    fn append_observed_tool_result(
        &mut self,
        batch: &mut StepBatch,
        tool_call: &ToolCall,
        model_output: impl Into<String>,
        memory: Option<ToolResultMemory>,
        accounting: ToolResultAccounting,
        identical_failure_escalation: Option<&mut IdenticalFailureEscalationState>,
        execution_evidence: Option<ToolObservation>,
    ) {
        let created_at = self
            .clock
            .and_then(|clock| trogonai_harness_types::UnixMillis::from_system_time(clock.now()));
        let persisted = accounting.status.unwrap_or(if accounting.counts_as_error {
            PersistedToolStatus::Failure
        } else {
            PersistedToolStatus::Success
        });
        let mut content = model_output.into();
        self.progress.observe(
            execution_evidence
                .unwrap_or_else(|| ToolObservation::of(tool_call, !persisted.succeeded(), &content, memory.as_ref())),
        );
        if accounting.counts_toward_total {
            batch.total_count += 1;
        }
        if accounting.counts_as_error {
            batch.error_count += 1;
        }
        if accounting.marks_write {
            batch.had_writes = true;
        }
        if tool_call.argument_integrity() == ArgumentIntegrity::Valid
            && let Some(escalation) = identical_failure_escalation
        {
            let failure_count = escalation.observe(tool_call, accounting.counts_as_error);
            if failure_count >= 2 {
                content = append_identical_failure_escalation(&content, failure_count);
            }
        }
        if let Some(observation) = &self.observation {
            observation.emit(Event::ToolResult {
                call_id: tool_call.id.clone(),
                tool_name: tool_call.name.clone(),
                status: persisted,
                output: content.clone(),
            });
        }
        self.messages.push(Message::ToolResult {
            tool_call_id: tool_call.id.clone(),
            tool_name: tool_call.name.clone(),
            content,
            status: accounting.live_status.unwrap_or_else(|| message_status(persisted)),
            memory,
            created_at,
        });
        if accounting.review_feedback {
            self.review_feedback_calls.push(tool_call.id.clone());
        }
        if accounting.records_completion {
            self.completed_tool_names.push(tool_call.name.clone());
        }
    }

    /// Marks persisted results that carried host review feedback.
    pub fn apply_review_feedback(&self, execution: &mut trogonai_harness_types::execution::ExecutionMemory) {
        if self.review_feedback_calls.is_empty() {
            return;
        }
        for step in &mut execution.tool_steps {
            for result in &mut step.tool_results {
                if self.review_feedback_calls.contains(&result.call) {
                    result.review_feedback = true;
                }
            }
        }
    }

    /// Records a call the runtime ran itself, reading the accounting off the result.
    ///
    /// A tool that reports its failure in its own output rather than in its
    /// status is still one of the step's failures, which is why the output is
    /// consulted beside the status.
    #[expect(clippy::too_many_arguments, reason = "Retained for the owning runtime integration.")]
    pub fn append_ordinary_executed_result(
        &mut self,
        tool_registry: &Registry,
        batch: &mut StepBatch,
        tool_call: &ToolCall,
        model_output: &str,
        memory: ToolResultMemory,
        execution: &ToolExecutionResult,
        identical_failure_escalation: Option<&mut IdenticalFailureEscalationState>,
    ) {
        let activity = tool_registry.activity_kind_for_call(tool_call);
        let succeeded = execution.status == ToolExecutionStatus::Success;
        let evidence = ToolObservation::of(
            tool_call,
            !succeeded || is_failure(&execution.model_output),
            &execution.model_output,
            Some(&memory),
        );
        self.append_observed_tool_result(
            batch,
            tool_call,
            model_output,
            Some(memory),
            ToolResultAccounting {
                counts_as_error: !succeeded || is_failure(model_output),
                records_completion: true,
                marks_write: matches!(activity, ToolActivityKind::Write | ToolActivityKind::Edit)
                    || execution.script_changes.wrote_files(),
                status: Some(execution_status(execution, model_output)),
                ..ToolResultAccounting::default()
            },
            identical_failure_escalation,
            Some(evidence),
        );
    }

    /// Asks the model to go on, in the words a `Stop` handler gave.
    pub fn append_user_continuation(&mut self, text: &str) {
        self.messages.push(Message::user(text));
    }

    /// Carries one of the runtime's own lines back to the model with the step's results.
    ///
    /// The session's own notices go to the model as well as to the transcript,
    /// because a notice is often the only account of something the model would
    /// otherwise read as having silently not happened.
    pub fn append_system_notice(&mut self, notice: &str) {
        self.messages.push(Message::system(notice));
    }

    /// Hands over everything the person said while the step was being approved.
    ///
    /// Called once the last result of the step is in, so the feedback follows
    /// all of them rather than landing between two.
    pub fn drain_pending_feedback(&mut self, batch: &mut StepBatch) {
        self.messages.append(&mut batch.pending_feedback);
    }

    /// Hands over what the language servers said about the step's files.
    ///
    /// After the person's feedback and before any review request, so the model
    /// reads the errors its edits introduced before it is asked to look again.
    pub fn drain_step_diagnostics(&mut self, batch: &mut StepBatch) {
        if let Some(message) = batch.diagnostics.take() {
            self.messages.push(message);
        }
    }

    /// Asks the model to read back what it just changed.
    ///
    /// Only after a step that wrote something: there is nothing to review
    /// otherwise, and asking anyway costs a whole extra round trip.
    pub fn append_review_continuation(&mut self, review: ReviewContinuation, batch: &StepBatch) {
        if review == ReviewContinuation::Requested && batch.had_writes {
            self.messages.push(Message::user(REVIEW_PROMPT));
        }
    }
}

/// How much of a result the transcript keeps.
///
/// They are one decision, made once per step and never separately, so they travel as one value.
#[derive(Debug, Clone, Copy)]
pub struct OutputPreparation {
    /// Whether there is anywhere to file a result too large to keep.
    pub store_available: bool,
    /// How much of a result is kept in the transcript.
    pub limit: OutputLimit,
}

/// Where a settled batch of calls is written down, besides the transcript.
pub struct BatchRecording<'batch> {
    /// Where the rows go, and what they say.
    pub rows: &'batch StatusRowContext<'batch>,
    /// Where notices go.
    pub notices: &'batch dyn NoticeSink,
    /// What notes a call the turn threw out, when anything notes one.
    pub rejected: Option<&'batch dyn RejectedCallRecorder>,
    /// What notes a call that failed its own checks, when anything notes one.
    pub failed: Option<&'batch dyn FailedCallRecorder>,
    /// What counts what a nested model call spent, when anything counts it.
    pub inner_usage: Option<&'batch dyn InnerToolUsageSink>,
    /// Where the network calls a tool made on its own are written down, when
    /// anything reads them back.
    pub network: Option<crate::step_journal::StepJournal<'batch>>,
    /// What watches calls finish, when anything watches.
    pub activity: Option<&'batch dyn ToolActivityRecorder>,
    /// Where the runtime's own account of the batch goes.
    pub tracer: &'batch Tracer,
    /// Which turn and step the batch belongs to.
    pub trace_context: TraceContext,
    /// Where each call is reported as a span, when the turn reports anything.
    pub telemetry: Option<&'batch TurnTelemetry>,
}

/// One call of a batch that has finished running, as the step left it.
///
/// Here the four that describe a call travel together, so a caller cannot hand over lists of
/// different lengths.
pub struct BatchCall<'batch> {
    /// The call the model asked for.
    pub call: &'batch ToolCall,
    /// The result the step already had, for a call it did not have to run.
    pub precomputed: Option<&'batch ToolExecutionResult>,
    /// Whether the runtime opened this call's row under the call's own identity.
    pub start: AuthoritativeStart,
    /// Whether the step has already closed this call's row.
    pub settled: bool,
}

/// Writes down everything one settled batch of parallel calls produced.
///
/// Answers with the first call that was stopped rather than run, which is what
/// tells the caller the turn ended here.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when a row's ending could not be
/// published, leaving the batch half written down: the caller is ending the
/// turn either way.
pub async fn assemble_parallel_tool_results(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    statuses: &mut ProvisionalToolStatuses,
    recording: &BatchRecording<'_>,
    preparation: OutputPreparation,
    calls: &[BatchCall<'_>],
    attempts: &[ParallelToolAttempt],
) -> Result<Option<ToolCall>, LifecycleDeliveryFailedError> {
    let mut attempt_index = 0;
    let mut cancelled_call: Option<ToolCall> = None;
    for entry in calls {
        let call = entry.call;
        let execution = match entry.precomputed {
            Some(execution) => execution,
            None => {
                let attempt = attempts.get(attempt_index);
                attempt_index += 1;
                match attempt {
                    Some(ParallelToolAttempt::Completed(result)) => &result.execution,
                    other => {
                        if cancelled_call.is_none() {
                            cancelled_call = Some(call.clone());
                        }
                        // A call stopped after it was dispatched may already have taken effect.
                        let label = match other {
                            Some(ParallelToolAttempt::Cancelled { dispatched: true }) => DeniedStatusLabel::Unknown,
                            _ => DeniedStatusLabel::Cancelled,
                        };
                        statuses.finish_denied_call(recording.rows, call, entry.start, None, &label)?;
                        continue;
                    }
                }
            }
        };

        let prepared = prepare_tool_model_output(
            preparation.store_available,
            preparation.limit,
            call,
            &execution.model_output,
        );
        let memory = merge_execution_result_memory(prepared.memory().clone(), execution);
        let safe_output = prepared.model_output();
        let succeeded = execution.status == ToolExecutionStatus::Success;
        let call_id = call.id.as_str();
        let name = call.name.as_str();
        let result_kind = tool_execution_result_kind(execution);
        let output_bytes = safe_output.len();

        if entry.precomputed.is_none() {
            report_inner_tool_usage(recording.inner_usage, &call.name, execution);
            if let Some(journal) = recording.network {
                journal.record_tool_calls(&call.id, execution);
            }
            statuses.finish_executed_call(
                recording.rows,
                call,
                entry.start,
                None,
                ExecutedRow {
                    result: execution,
                    safe_result: safe_output,
                    result_memory: memory.clone(),
                    diff_entry: None,
                },
            )?;
            trace_event!(
                recording.tracer,
                TOOL_TRACE_SCOPE,
                "after_tool_execution",
                recording.trace_context,
                "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
            );
            if let Some(telemetry) = recording.telemetry {
                telemetry.tool_finished(
                    call,
                    ran_outcome(succeeded),
                    execution.skill.as_ref(),
                    recording.trace_context,
                );
            }
            if let Some(recorder) = recording.activity {
                let phase = if succeeded {
                    ToolActivityPhase::Succeeded
                } else {
                    ToolActivityPhase::Failed
                };
                if let Err(error) = recorder.record(&call.id, &call.name, phase).await {
                    trace_event!(
                        recording.tracer,
                        SUBAGENT_TRACE_SCOPE,
                        "tool_activity_projection_lag",
                        recording.trace_context,
                        "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
                    );
                }
            }
        } else if call.argument_integrity() == ArgumentIntegrity::MalformedJson {
            statuses.finish_malformed_tool_arguments(
                recording.rows.sink,
                recording.rows.registry,
                recording.rows.turn,
                call,
            )?;
            trace_event!(
                recording.tracer,
                TOOL_TRACE_SCOPE,
                "argument_integrity_rejected",
                recording.trace_context,
                "call_id={call_id} name={name} failure=malformed_json provenance=trogonai_local"
            );
            if let Some(recorder) = recording.rejected {
                recorder.record(call, safe_output, None).await;
            }
        } else if !entry.settled {
            statuses.finish_executed_call(
                recording.rows,
                call,
                entry.start,
                None,
                ExecutedRow {
                    result: execution,
                    safe_result: safe_output,
                    result_memory: memory.clone(),
                    diff_entry: None,
                },
            )?;
        }

        for notice in &execution.context_notices {
            recording.notices.push_context(notice).await;
        }
        trace_event!(
            recording.tracer,
            TOOL_TRACE_SCOPE,
            "execution_result",
            recording.trace_context,
            "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
        );
        let evidence = ToolObservation::of(
            call,
            !succeeded || is_failure(&execution.model_output),
            &execution.model_output,
            Some(&memory),
        );
        suffix.append_observed_tool_result(
            batch,
            call,
            safe_output,
            Some(memory),
            ToolResultAccounting {
                counts_as_error: !succeeded || is_failure(safe_output),
                records_completion: succeeded,
                status: Some(execution_status(execution, safe_output)),
                ..ToolResultAccounting::default()
            },
            None,
            Some(evidence),
        );
    }
    Ok(cancelled_call)
}

/// Why a call the model asked for was written down without being run.
///
/// Naming the four reasons keeps those two choices together: each reason already knows both
/// what the model is told and what the step's account of itself says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnexecutedCall {
    /// The entries the call was classified against are not the entries it names
    /// any more.
    ApplicableTargetsChanged,
    /// The authority in force for the call said no.
    LiveAuthorityDenied,
    /// Nobody could say what the call was allowed to do.
    LiveAuthorityUnavailable,
    /// Project instructions arrived before it ran, so the model has to reissue
    /// it.
    ContextChanged,
}

impl UnexecutedCall {
    /// What the model is told about the call.
    #[must_use]
    pub const fn deferral(self) -> ToolDeferral {
        match self {
            Self::ContextChanged => ToolDeferral::ContextChanged,
            Self::ApplicableTargetsChanged | Self::LiveAuthorityDenied | Self::LiveAuthorityUnavailable => {
                ToolDeferral::NotExecuted
            }
        }
    }

    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ApplicableTargetsChanged => "applicable_targets_changed",
            Self::LiveAuthorityDenied => "live_authority_denied",
            Self::LiveAuthorityUnavailable => "live_authority_unavailable",
            Self::ContextChanged => "context_deferred",
        }
    }
}

/// Writes down one call that the step decided not to run.
///
/// The result does not count toward the step, because the step is judged on the calls it
/// actually tried.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row's ending could not be
/// published, leaving the result unwritten so the caller ends the turn rather
/// than telling the model something the person never saw.
pub fn append_unexecuted_result(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    statuses: &mut ProvisionalToolStatuses,
    recording: &BatchRecording<'_>,
    call: &ToolCall,
    reason: UnexecutedCall,
) -> Result<(), LifecycleDeliveryFailedError> {
    let deferral = reason.deferral();
    let model_output = deferral.output();
    match deferral {
        ToolDeferral::NotExecuted => {
            statuses.settle_admitted_call(
                recording.rows,
                call,
                &DeniedStatusLabel::Denied(model_output.to_owned()),
            )?;
        }
        ToolDeferral::ContextChanged => {
            statuses.settle_deferred_call(recording.rows, call)?;
        }
    }
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let result_kind = reason.label();
    let output_bytes = model_output.len();
    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "execution_result",
        recording.trace_context,
        "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
    );
    suffix.append_tool_result(
        batch,
        call,
        model_output,
        None,
        ToolResultAccounting {
            counts_toward_total: false,
            status: Some(PersistedToolStatus::Failure),
            ..ToolResultAccounting::default()
        },
        None,
    );
    Ok(())
}

/// The row a provider-executed call is shown in, and under which identity.
struct ProviderRow {
    call: ToolCall,
    row: VisibleRow,
}

/// Finds the row a provider-executed call belongs to, opening one where the
/// call is a search the person is watching for and nothing opened one yet.
fn provider_executed_row(
    statuses: &ProvisionalToolStatuses,
    rows: &StatusRowContext<'_>,
    call: &ToolCall,
) -> Result<Option<ProviderRow>, LifecycleDeliveryFailedError> {
    if let Some(id) = statuses.visible_id(call) {
        let mut shown = call.clone();
        shown.id = id.clone();
        return Ok(Some(ProviderRow {
            call: shown,
            row: VisibleRow::Open,
        }));
    }
    if !is_provider_search_alias(call.name.as_str()) {
        return Ok(None);
    }
    let started = start_tool_visible_lifecycle(rows, statuses.presentation_group(), call, None)?;
    Ok(Some(ProviderRow {
        call: call.clone(),
        row: if started { VisibleRow::Open } else { VisibleRow::Never },
    }))
}

/// Writes down one call the provider ran before it reached trogonai.
///
/// The result came back with the call, so there is nothing to dispatch and
/// nothing to wait for: the turn caps what the provider said, writes it into the
/// transcript, and shows it wherever the call was already being shown.
///
/// Here the result is what the caller was handed by
/// [`crate::provider_calls::provider_executed_result`], which is the only thing that produces
/// one, so the call cannot arrive without it.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row could not be opened or
/// closed.
pub fn append_provider_executed_result(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    statuses: &ProvisionalToolStatuses,
    recording: &BatchRecording<'_>,
    preparation: OutputPreparation,
    call: &ToolCall,
    execution: &ToolExecutionResult,
) -> Result<(), LifecycleDeliveryFailedError> {
    let prepared = prepare_tool_model_output(
        preparation.store_available,
        preparation.limit,
        call,
        &execution.model_output,
    );
    let safe_output = prepared.model_output();
    let memory = prepared.memory().clone();
    let shown = provider_executed_row(statuses, recording.rows, call)?;
    let succeeded = execution.status == ToolExecutionStatus::Success;
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let output_bytes = safe_output.len();
    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "execution_result",
        recording.trace_context,
        "call_id={call_id} name={name} result_kind=provider_executed model_output_bytes={output_bytes}"
    );
    let evidence = ToolObservation::of(call, !succeeded, &execution.model_output, Some(&memory));
    suffix.append_observed_tool_result(
        batch,
        call,
        safe_output,
        Some(memory.clone()),
        ToolResultAccounting {
            counts_as_error: !succeeded,
            records_completion: succeeded,
            status: Some(if succeeded {
                PersistedToolStatus::Success
            } else {
                PersistedToolStatus::Failure
            }),
            ..ToolResultAccounting::default()
        },
        None,
        Some(evidence),
    );
    if let Some(shown) = shown {
        finish_executed_tool_status(
            recording.rows,
            &shown.call,
            shown.row,
            None,
            ExecutedRow {
                result: execution,
                safe_result: safe_output,
                result_memory: memory,
                diff_entry: None,
            },
        )?;
    }
    Ok(())
}

/// Writes down the provider's own tool work that a recovered turn never saw.
///
/// A turn resumed after its stream broke can be holding a completion whose
/// provider-executed calls are already answered but were never written into the
/// transcript. Those results are the provider's, not the runtime's, so there is nothing
/// left to run: they only have to be recorded, in the order a provider will
/// accept them back, before the turn goes on.
///
/// Only a completion the runtime would have dispatched is materialized. One the payload
/// decoder rejected is not a completion the turn may act on, and writing its
/// results down would be treating a rejected answer as an answer.
///
/// The counts belong to nothing.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when a row could not be opened or closed.
pub fn materialize_confirmed_provider_tools(
    suffix: &mut TurnSuffix<'_>,
    statuses: &ProvisionalToolStatuses,
    recording: &BatchRecording<'_>,
    preparation: OutputPreparation,
    completion: &ProviderCompletion,
) -> Result<(), LifecycleDeliveryFailedError> {
    if completion.tool_admission() != ToolAdmission::Admitted {
        return Ok(());
    }
    let novel: Vec<(ToolCall, ToolExecutionResult)> = completion
        .tool_calls
        .iter()
        .filter(|call| !has_tool_result(suffix.messages(), &call.id))
        .filter_map(|call| provider_executed_result(call).map(|result| (call.clone(), result)))
        .collect();
    if novel.is_empty() {
        return Ok(());
    }

    let calls: Vec<ToolCall> = novel.iter().map(|(call, _)| call.clone()).collect();
    suffix.attempted_provider_calls.extend_from_slice(&calls);
    suffix.append_assistant_step(None, calls);
    let mut batch = StepBatch::new();
    for (call, execution) in &novel {
        append_provider_executed_result(suffix, &mut batch, statuses, recording, preparation, call, execution)?;
    }
    let tool_call_count = novel.len();
    trace_event!(
        recording.tracer,
        AGENT_TRACE_SCOPE,
        "provider_tool_recovery_materialized",
        recording.trace_context,
        "tool_call_count={tool_call_count}"
    );
    Ok(())
}

/// Where a committed file change is written down, besides the transcript.
pub struct CommittedFileRecording<'commit> {
    /// Where the row goes, and what it says.
    pub rows: &'commit StatusRowContext<'commit>,
    /// Where notices go.
    pub notices: &'commit dyn NoticeSink,
    /// Where the change is shown beyond the transcript.
    pub publisher: &'commit dyn CommittedFilePublisher,
    /// Where a result that arrived late is published, when anywhere.
    pub deferred: Option<&'commit dyn DeferredCompletionPublisher>,
    /// The language servers told about the change, when the session has any.
    pub language: Option<&'commit crate::language_diagnostics::LanguageSurface<'commit>>,
    /// Where the runtime's own account of the commit goes.
    pub tracer: &'commit Tracer,
    /// Which turn and step the commit belongs to.
    pub trace_context: TraceContext,
}

/// The one call whose file change was committed.
///
/// Here the handoff is what makes this a committed call, so neither the flag nor the two
/// contract violations it guards can be written.
pub struct CommittedCall<'commit> {
    /// The call, as the transcript records it.
    pub call: &'commit ToolCall,
    /// The call, as the row was opened for it.
    pub row_call: &'commit ToolCall,
    /// What the call produced.
    pub execution: &'commit ToolExecutionResult,
    /// The change that was committed.
    pub handoff: &'commit CommittedFileHandoff,
    /// Whether this call has a row to close.
    pub row: VisibleRow,
    /// The path the row shows.
    pub file_display_path: Option<&'commit str>,
}

/// Hands one committed change to everything besides the transcript that has to
/// know the file is different: the language servers, the surface that draws
/// changes, and the change tracker.
async fn publish_committed_file(
    recording: &CommittedFileRecording<'_>,
    batch: &mut StepBatch,
    call: &ToolCall,
    handoff: &CommittedFileHandoff,
) -> SecondaryPublicationReport {
    if let Some(language) = recording.language {
        crate::language_diagnostics::record_committed(language, batch, handoff).await;
    }

    let publication = recording.publisher.publish(handoff).await;
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let diff = publication.diff.label();
    let tracker = publication.tracker.label();
    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "committed_secondary_publication",
        recording.trace_context,
        "call_id={call_id} name={name} diff={diff} tracker={tracker}"
    );
    publication
}

/// Publishes every change a code-mode program committed, as each would have
/// been had the model made it directly.
///
/// The program's own result is what the transcript holds, so nothing is
/// appended here.
pub(crate) async fn publish_script_changes(
    recording: &CommittedFileRecording<'_>,
    batch: &mut StepBatch,
    call: &ToolCall,
    changes: &crate::script_run::ScriptChanges,
) {
    let mut degraded = false;
    for handoff in &changes.committed {
        degraded |= publish_committed_file(recording, batch, call, handoff).await.degraded();
    }
    if degraded {
        recording.notices.push_system(DEGRADED_REPORTING_NOTICE).await;
    }
}

/// Writes down a call whose file change was committed before it returned.
///
/// Everything past the transcript is best effort, and a person is told once at
/// the end if any of it failed: the change is on disk either way, and a turn
/// that stopped because a preview could not be drawn would be a worse outcome
/// than a turn that says so.
pub async fn process_committed_file_result(
    suffix: &mut TurnSuffix<'_>,
    batch: &mut StepBatch,
    recording: &CommittedFileRecording<'_>,
    committed: CommittedCall<'_>,
) {
    let CommittedCall {
        call,
        row_call,
        execution,
        handoff,
        row,
        file_display_path,
    } = committed;
    let summary = handoff.preview.summary();
    let call_id = call.id.as_str();
    let name = call.name.as_str();

    let succeeded = execution.status == ToolExecutionStatus::Success;
    let degraded_contract = !succeeded
        || execution.prepared_result_memory.is_none()
        || execution.diff_entry.is_some()
        || execution.finish_turn;
    if degraded_contract {
        let status = execution.status.label();
        let memory = execution.prepared_result_memory.is_some();
        let diff = execution.diff_entry.is_some();
        let finish_turn = execution.finish_turn;
        trace_event!(
            recording.tracer,
            TOOL_TRACE_SCOPE,
            "committed_result_contract_degraded",
            recording.trace_context,
            "call_id={call_id} name={name} status={status} memory={memory} diff={diff} finish_turn={finish_turn}"
        );
    }

    let output_bytes = execution.model_output.len();
    let memory = merge_execution_result_memory(
        execution
            .prepared_result_memory
            .clone()
            .unwrap_or_else(|| ToolResultMemory::inline(output_bytes, output_bytes, false)),
        execution,
    )
    .committing(capture_committed_file_presentation(handoff));
    suffix.append_tool_result(
        batch,
        call,
        execution.model_output.as_str(),
        Some(memory),
        ToolResultAccounting {
            records_completion: true,
            marks_write: true,
            status: Some(execution_status(execution, &execution.model_output)),
            ..ToolResultAccounting::default()
        },
        None,
    );
    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "committed_result_appended",
        recording.trace_context,
        "call_id={call_id} name={name} model_output_bytes={output_bytes}"
    );

    let publication = publish_committed_file(recording, batch, call, handoff).await;

    let mut reporting_degraded = publication.degraded() || degraded_contract;
    if finish_committed_file_status(recording.rows, row_call, row, file_display_path, summary).is_err() {
        reporting_degraded = true;
        trace_event!(
            recording.tracer,
            TOOL_TRACE_SCOPE,
            "committed_status_publication_failed",
            recording.trace_context,
            "call_id={call_id} name={name}"
        );
    }

    if let Some(completion) = &execution.deferred_tool_completion {
        let outcome = match recording.deferred {
            Some(publisher) => publisher.publish(completion).await.label(),
            None => "missing_publisher",
        };
        if outcome != TransportPublicationOutcome::Published.label() {
            reporting_degraded = true;
        }
        trace_event!(
            recording.tracer,
            TOOL_TRACE_SCOPE,
            "deferred_tool_completion_publication",
            recording.trace_context,
            "call_id={call_id} name={name} outcome={outcome}"
        );
    }

    if reporting_degraded {
        recording.notices.push_system(DEGRADED_REPORTING_NOTICE).await;
    }

    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "after_tool_execution",
        recording.trace_context,
        "call_id={call_id} name={name} result_kind=committed_file model_output_bytes={output_bytes}"
    );
    trace_event!(
        recording.tracer,
        TOOL_TRACE_SCOPE,
        "execution_result",
        recording.trace_context,
        "call_id={call_id} name={name} result_kind=committed_file model_output_bytes={output_bytes}"
    );
}

#[cfg(test)]
pub(crate) mod tests;
