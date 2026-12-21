//! Admitting a run of calls the step will make at once.

use crate::gateway_step::SelectedDynamicTools;
use crate::live_authority::{
    AuthorityRevalidation, ExactApproval, LiveAuthorityRefusal, LiveAuthorityRequest, reject_for_live_authority,
    resolve_live_authority,
};
use crate::runtime_deps::{
    AuthorityUnreadableError, LiveToolAuthorityProvider, PermissionFeedbackPublisher, ResolvedLiveToolAuthority,
    ToolActivityPhase, ToolActivityRecorder, ToolAvailability, ToolCallValidator, ToolInquiryFailedError,
};
use crate::vision::append_authorized_vision_attempt_ids;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_tools::result_store::PreparedResult;
use trogonai_harness_types::{ArgumentIntegrity, Message, ToolCall, ToolName, ToolResultMemory};

use async_trait::async_trait;
use trogonai_harness_contracts::{DenialReason, DenyingRule, PermissionMode, ScopeKind, is_failure};
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::command_admission::{PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::dispatch::trace_denied_web_search;
use trogonai_harness_tooling::mutation_call::{
    MutationCallFailure, PreparedFileMutationCall, prepare_file_mutation_call,
};
use trogonai_harness_tooling::mutation_permission::HeldChange;
use trogonai_harness_types::{ImageAttachment, PersistedToolStatus, ToolPresentationGroupId};

use crate::cancelled_rows::finish_pending_parallel_cancelled;
use crate::lifecycle::{BlockedSettlement, PreparedToolBlockKind, PreparedToolCall};
use crate::parallel_execution::ToolRunError;
use crate::parallel_execution::{
    ParallelAttemptObserver, ParallelRun, ParallelToolAttempt, ParallelToolRunner, run_parallel_read_only_calls,
    run_sequential_read_only_calls,
};
use crate::runtime_deps::ToolExecutor;
use crate::runtime_execution_memory::{local_result_status, prepare_tool_model_output};
use crate::runtime_preparation::{
    ClassifiedOutcome, file_mutation_target_matches, preparation_targets_fresh, prepared_terminal_model_output,
};
use crate::telemetry::trace_cancel_observed;
use crate::tool_admission::{
    PermissionRequestFailedError, SequentialRejection, TerminalValidationRetryState,
    defer_visible_lifecycle_until_after_permission, permission_denied_status_label, registered_tool_validation_failure,
    repeated_dynamic_mcp_failure, tool_availability_failure, tool_row_opens_now,
};
use crate::tool_batch::{
    BatchCall, BatchRecording, OutputPreparation, StepBatch, ToolResultAccounting, TurnSuffix,
    append_permission_feedback_after_tool_result, append_unexecuted_result, assemble_parallel_tool_results,
};
use crate::tool_contracts::{LivePermissionRevalidation, ToolExecutionRequest, ToolExecutionResult, ToolFailureKind};
use crate::tool_preparation::{
    Preparation, PreparationConfig, PreparedCalls, RowOpening, Terminal, TerminalClose, TerminalMemory,
    TerminalSettlement, ToolStatus,
};
use crate::tool_presentation::{
    AuthoritativeStart, DeniedStatusLabel, ExecutedRow, LifecycleDeliveryFailedError, ProvisionalToolStatuses,
    StatusRowContext, file_mutation_display_path, publish_subagent_completion_preview, start_tool_visible_lifecycle,
};
use crate::turn_telemetry::record_refused_call;
use trogonai_harness_permissions::SessionGrant;

use crate::constants::{PREFLIGHT_FAILED, STEP_RUN_TRACE_SCOPE, SUBAGENT_TRACE_SCOPE};

/// What a run of calls made at once has settled about each of its members.
///
/// A member is in one of three states, and the run's ending needs all three: it has a result
/// nothing has to run for, its row is open, and its row is closed.
#[derive(Debug, Default)]
pub struct ParallelGroup {
    results: Vec<Option<ToolExecutionResult>>,
    started: Vec<AuthoritativeStart>,
    settled: Vec<bool>,
}

impl ParallelGroup {
    /// A run of this many calls, none of them settled yet.
    #[must_use]
    pub fn of(len: usize) -> Self {
        Self {
            results: (0..len).map(|_| None).collect(),
            started: vec![AuthoritativeStart::Withheld; len],
            settled: vec![false; len],
        }
    }

    /// How many calls the run carries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.results.len()
    }

    /// Whether the run carries no calls at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    /// The result one member already has, for a member nothing has to run.
    #[must_use]
    pub fn precomputed(&self, index: usize) -> Option<&ToolExecutionResult> {
        self.results.get(index).and_then(Option::as_ref)
    }

    /// Whether one member is still owed a run.
    #[must_use]
    pub fn runs(&self, index: usize) -> bool {
        self.precomputed(index).is_none()
    }

    /// Settles one member without running it.
    pub fn precompute(&mut self, index: usize, result: ToolExecutionResult) {
        self.results[index] = Some(result);
    }

    /// Records whether one member's row was opened under its own identity.
    pub fn opened(&mut self, index: usize, start: AuthoritativeStart) {
        self.started[index] = start;
    }

    /// Whether one member's row was opened under its own identity.
    #[must_use]
    pub fn start(&self, index: usize) -> AuthoritativeStart {
        self.started.get(index).copied().unwrap_or(AuthoritativeStart::Withheld)
    }

    /// Records that one member's row has been closed.
    pub fn closed(&mut self, index: usize) {
        self.settled[index] = true;
    }

    /// The run as the rows it left standing, for an ending to close.
    #[must_use]
    pub fn rows<'run>(&'run self, prepared: &'run [PreparedToolCall]) -> Vec<BatchCall<'run>> {
        prepared
            .iter()
            .enumerate()
            .map(|(index, one)| BatchCall {
                call: one.call(),
                precomputed: self.precomputed(index),
                start: self.start(index),
                settled: self.settled.get(index).copied().unwrap_or(false),
            })
            .collect()
    }
}

/// Everything admitting a run of calls needs.
pub struct GroupAdmissionSeams<'a, 'turn> {
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// What the model has already been told this turn.
    pub current_turn_messages: &'a [Message],
    /// The tools an MCP server said it has.
    pub advertised_dynamic: &'a [ToolName],
    /// Who says whether the host knows the tool a call names.
    pub validator: Option<&'a dyn ToolCallValidator>,
    /// Who says whether that tool can be reached.
    pub availability: Option<&'a dyn ToolAvailability>,
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// Where those rows go, and what they say.
    pub rows: &'a StatusRowContext<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// Where each call the run reaches is written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub trace_context: TraceContext,
}

/// Why a run of calls could not be admitted.
#[derive(Debug, thiserror::Error)]
pub enum GroupAdmissionError {
    /// The host could not say whether a call's tool is known or reachable.
    #[error(transparent)]
    Inquiry(#[from] ToolInquiryFailedError),
    /// A row of a stopped run could not be closed.
    #[error(transparent)]
    Rows(#[from] LifecycleDeliveryFailedError),
}

/// What became of a run of calls on its way to being dispatched.
#[derive(Debug)]
pub enum AdmittedGroup {
    /// The run may go ahead, with these members already settled.
    Admitted(ParallelGroup),
    /// A person stopped the turn, and this is the call it stopped on.
    ///
    /// Every row the run had open is closed by the time this comes back.
    Stopped(Box<ToolCall>),
}

/// Settles every member of a run that needs no dispatching.
///
/// A member the provider already ran is never one of these: a run is made of the step's leading
/// read-only calls, and a call whose result is already in hand is not one of them.
///
/// # Errors
///
/// Returns [`GroupAdmissionError`] when the host could not answer what a call
/// needs, or when a row of a stopped run would not close. A stopped turn is not
/// an error: it comes back as [`AdmittedGroup::Stopped`], because the turn
/// still has an ending to write.
pub async fn admit_parallel_group(
    seams: GroupAdmissionSeams<'_, '_>,
    preparations: &PreparedCalls,
    from: usize,
    prepared: &[PreparedToolCall],
) -> Result<AdmittedGroup, GroupAdmissionError> {
    let mut group = ParallelGroup::of(prepared.len());
    for (index, one) in prepared.iter().enumerate() {
        let call = one.call();
        trogonai_harness_host::trace_event!(
            seams.tracer,
            STEP_RUN_TRACE_SCOPE,
            "tool_call",
            seams.trace_context,
            "call_id={} name={}",
            call.id.as_str(),
            call.name.as_str()
        );
        match one {
            PreparedToolCall::Blocked { model_output, .. } => {
                group.precompute(index, ToolExecutionResult::failure(model_output.clone()));
                continue;
            }
            PreparedToolCall::ProviderExecuted(_) => continue,
            PreparedToolCall::Ready(_) => {}
        }
        if seams.cancel.is_cancelled() {
            return stopped(seams, prepared, &group, call.clone());
        }
        if let Some(failure) = repeated_dynamic_mcp_failure(seams.current_turn_messages, call, seams.advertised_dynamic)
        {
            group.precompute(index, failure);
            continue;
        }
        match ClassifiedOutcome::of(call, preparations.get(from + index)) {
            ClassifiedOutcome::Over(result) => {
                group.precompute(index, *result);
                continue;
            }
            ClassifiedOutcome::RunsUnasked => continue,
            ClassifiedOutcome::RunsAfterAsking => {}
        }
        if let Some(failure) = registered_tool_validation_failure(seams.validator, call).await? {
            group.precompute(index, failure);
            continue;
        }
        if let Some(failure) = tool_availability_failure(seams.availability, call).await? {
            group.precompute(index, failure);
        }
    }
    Ok(AdmittedGroup::Admitted(group))
}

/// Who decides whether one call of a step may run.
///
/// `?Send` on purpose, and not an oversight to be tidied away. Asking is a
/// composition over `trogonai_harness_tooling`'s `CallJudgement`, which reaches a
/// `DynamicToolCatalog` and through it `trogonai_harness_mcp`'s `LiveViewProvider`,
/// deliberately declared `?Send` there. Nothing on this path crosses a thread
/// to earn the bound back: this crate has no tokio, it builds for
/// `wasm32-unknown-unknown` where `thread::spawn` does not exist, and the one
/// concurrent site, `parallel_execution`'s `join_all`, polls its futures in
/// place. Requiring `Send` here would push a bound through three crates to
/// buy nothing.
#[async_trait(?Send)]
pub trait CallPermission {
    /// What may be done about this call, having written the asking down.
    ///
    /// `authority` is the reading taken for this action, when something outside the runtime decides what
    /// the turn may run. `None` is a turn nobody outside is deciding for, which is every turn
    /// without a [`crate::runtime_deps::LiveToolAuthorityProvider`].
    ///
    /// `change` is what the call would write, when it is a change to a file. It is lent rather
    /// than handed over because the decision reads the file, and what an admitted change
    /// carries is a borrow of that read.
    ///
    /// `revalidation` is what a person already answered, when this asking is the second or
    /// later one about the same action.
    ///
    /// `review` is the model turn the call came from, which an automatic reviewer judges it
    /// against. `None` leaves a call only a reviewer could settle for a person instead.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionRequestFailedError`] when no decision came back and the
    /// model has nothing to be told about why.
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        authority: Option<&ResolvedLiveToolAuthority>,
        revalidation: Option<&LivePermissionRevalidation<'grant>>,
        review: Option<ReviewTurnContext<'_>>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError>;

    /// What may be done about a call a running tool makes in turn, such as
    /// one of a code-mode program's, having written the asking down.
    ///
    /// The model never selected the MCP tool it names, so whether that tool
    /// exists is `existence`'s answer rather than the step's selection. With
    /// nothing better to judge by, this is [`Self::decide`], which admits an
    /// unselected tool without anyone answering and so leaves the dispatcher's
    /// gate to decide alone.
    ///
    /// # Errors
    ///
    /// As [`Self::decide`].
    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant CallChange,
        _existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&ResolvedLiveToolAuthority>,
    ) -> Result<PermissionOutcome<'grant>, PermissionRequestFailedError> {
        self.decide(call, change, authority, None, None).await
    }
}

/// One member of a run that will be dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutableCall {
    /// Where in the run it sits.
    pub index: usize,
    /// Whether its classification already answered what dispatch would ask.
    pub classification_complete: bool,
}

/// Why a run of calls could not be sent to the tools.
#[derive(Debug, thiserror::Error)]
pub enum GroupDispatchError {
    /// No decision came back about a call, and the model has nothing to read.
    #[error(transparent)]
    Permission(#[from] PermissionRequestFailedError),
    /// A call in a parallel run was admitted under an authority it cannot use.
    ///
    /// An admitted call always carries one here, so only the second can happen.
    #[error("a call in a parallel run was admitted under an authority it cannot use")]
    UnexpectedAuthority,
    /// A row of the run could not be opened or closed.
    #[error(transparent)]
    Rows(#[from] LifecycleDeliveryFailedError),
}

/// What became of a run of calls on its way from admitted to dispatched.
#[derive(Debug)]
pub enum GroupDispatch {
    /// These members of the run are to be dispatched.
    Ready(Vec<ExecutableCall>),
    /// A person stopped the turn, and this is the call it stopped on.
    ///
    /// Every row the run had open is closed by the time this comes back.
    Stopped(Box<ToolCall>),
}

/// Everything asking about a run of calls needs.
pub struct GroupDispatchSeams<'a, 'turn> {
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// Who says whether a call may run.
    pub permission: &'a dyn CallPermission,
    /// The turn a reviewer would be shown each call against.
    pub review: crate::review_turn::StepReviewTurn<'a>,
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// Where those rows go, and what they say.
    pub rows: &'a StatusRowContext<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// Where each decision is written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub trace_context: TraceContext,
    /// How often each stored rule has refused a call this turn.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
    /// The tools this build has, which say which calls change a file.
    pub registry: &'a Registry,
}

/// Asks about every member of a run that still needs running.
///
/// A member whose row is opened before the asking is opened here; one whose row
/// is the question a person answers is opened after, so a person is not shown a
/// call running while they are being asked whether it may. Either way the run
/// remembers which rows it opened, because a stop has to close them.
///
/// The seam here has no cancellation of its own, so a failure arriving after a person stopped
/// the turn reads as the stop it followed.
///
/// Nothing outside the runtime is deciding for a run that reaches here, so every call in
/// it is asked about with no live authority. That is an invariant rather than a
/// simplification: [`crate::parallel_execution::ParallelAdmission::of`] refuses
/// a run outright when [`crate::parallel_execution::StepConditions::live_authority`]
/// is set, so a step whose turn holds a
/// [`crate::runtime_deps::LiveToolAuthorityProvider`] never forms a run at all
/// and takes the serial ladder instead, where the reading is taken per call.
///
/// # Errors
///
/// Returns [`GroupDispatchError`] when no decision came back about a call, when
/// one was admitted under an authority a parallel run cannot use, or when a
/// row would not open or close. A stopped turn is not an error: it comes back
/// as [`GroupDispatch::Stopped`], because the turn still has an ending to
/// write.
pub async fn dispatchable_group(
    mut seams: GroupDispatchSeams<'_, '_>,
    group: &mut ParallelGroup,
    preparations: &PreparedCalls,
    from: usize,
    prepared: &[PreparedToolCall],
) -> Result<GroupDispatch, GroupDispatchError> {
    let mut ready: Vec<ExecutableCall> = Vec::new();
    let unchanged = CallChange::none();
    for (index, one) in prepared.iter().enumerate() {
        if !group.runs(index) {
            continue;
        }
        let call = one.call();
        if seams.cancel.is_cancelled() {
            return stopped_dispatch(&mut seams, prepared, group, call);
        }
        if !defer_visible_lifecycle_until_after_permission(seams.registry, &call.name) {
            open_row(&mut seams, group, index, call)?;
        }
        let review = seams.review.for_call(call);
        let outcome = match seams.permission.decide(call, &unchanged, None, None, review).await {
            Ok(outcome) => outcome,
            Err(failure) if seams.cancel.is_cancelled() => {
                drop(failure);
                return stopped_dispatch(&mut seams, prepared, group, call);
            }
            Err(failure) => return undecided_dispatch(&mut seams, prepared, group, index, call, failure),
        };
        if seams.cancel.is_cancelled() {
            return stopped_dispatch(&mut seams, prepared, group, call);
        }
        match outcome {
            PermissionOutcome::Refused {
                tool_failure: Some(message),
                ..
            } => {
                group.precompute(index, preflight_failure(message));
            }
            PermissionOutcome::Refused { denial, rule, .. } => {
                refuse(&mut seams, group, index, call, denial, rule)?;
            }
            PermissionOutcome::Admitted { authority, .. } => {
                if !matches!(authority, ToolExecutionAuthority::Ordinary) {
                    return Err(GroupDispatchError::UnexpectedAuthority);
                }
                open_row(&mut seams, group, index, call)?;
                ready.push(ExecutableCall {
                    index,
                    classification_complete: matches!(
                        ClassifiedOutcome::of(call, preparations.get(from + index)),
                        ClassifiedOutcome::RunsUnasked
                    ),
                });
            }
        }
    }
    Ok(GroupDispatch::Ready(ready))
}

/// Everything running an admitted run of calls needs.
pub struct GroupRunSeams<'a, 'turn, 'clock> {
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// What runs one member of the run.
    pub runner: &'a dyn ParallelToolRunner,
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// The dynamic tools the turn has resolved so far.
    pub selected_dynamic_tools: &'a mut SelectedDynamicTools,
}

/// What became of a run of calls the step dispatched.
#[derive(Debug)]
pub enum GroupRun {
    /// Every member that had a tool to reach has reached it.
    Ran,
    /// A person stopped the turn.
    ///
    /// Carries the call the turn reports as having been in flight, which is
    /// nothing when the stop came after every member had already finished.
    Stopped(Option<Box<ToolCall>>),
}

/// Runs the members of an admitted run and writes down what they produced.
///
/// A stopped turn is not an error: it comes back as [`GroupRun::Stopped`] with the run's rows
/// already closed, because the turn still has an ending to write.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when a row's ending could not be
/// published, leaving the rest of the run's rows standing: the turn is over
/// either way.
pub async fn run_admitted_group(
    mut seams: GroupRunSeams<'_, '_, '_>,
    group: &ParallelGroup,
    prepared: &[PreparedToolCall],
    ready: &[ExecutableCall],
) -> Result<GroupRun, LifecycleDeliveryFailedError> {
    let calls: Vec<ToolCall> = ready.iter().map(|one| prepared[one.index].call().clone()).collect();
    let mut run: Option<ParallelRun> = None;
    if let Some(first) = calls.first() {
        if seams.cancel.is_cancelled() {
            return stopped_run(&mut seams, prepared, group, first.clone());
        }
        for call in &calls {
            announce(&seams, call).await;
        }
        let count = calls.len();
        trogonai_harness_host::trace_event!(
            seams.recording.tracer,
            STEP_RUN_TRACE_SCOPE,
            "parallel_read_only_start",
            seams.recording.trace_context,
            "count={count}"
        );
        let previews = SubagentCompletionPreviews {
            recording: seams.recording,
        };
        let observer: Option<&dyn ParallelAttemptObserver> = Some(&previews);
        run = Some(if cfg!(target_arch = "wasm32") {
            run_sequential_read_only_calls(&calls, seams.runner, Some(seams.cancel), observer).await
        } else {
            run_parallel_read_only_calls(&calls, seams.runner, Some(seams.cancel), observer).await
        });
    }
    note_settled_without_running(&seams, group, prepared).await;
    let attempts: &[ParallelToolAttempt] = run.as_ref().map_or(&[], ParallelRun::attempts);
    let cancelled_call = assemble_parallel_tool_results(
        seams.suffix,
        seams.batch,
        seams.statuses,
        seams.recording,
        seams.output,
        &group.rows(prepared),
        attempts,
    )
    .await?;
    // In call order, so what the next step offers does not depend on which call finished first.
    for result in attempts.iter().filter_map(ParallelToolAttempt::completed) {
        seams.selected_dynamic_tools.record(&result.execution);
    }
    let count = attempts.len();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "parallel_read_only_finish",
        seams.recording.trace_context,
        "count={count}"
    );
    if seams.cancel.is_cancelled() {
        return Ok(GroupRun::Stopped(cancelled_call.map(Box::new)));
    }
    Ok(GroupRun::Ran)
}

/// Refreshes a subagent's row the moment it finishes, ahead of its siblings.
struct SubagentCompletionPreviews<'a, 'turn> {
    recording: &'a BatchRecording<'turn>,
}

impl ParallelAttemptObserver for SubagentCompletionPreviews<'_, '_> {
    fn observe(&self, call: &ToolCall, attempt: &ParallelToolAttempt, _index: usize) {
        let Some(result) = attempt.completed() else {
            return;
        };
        if publish_subagent_completion_preview(self.recording.rows, call, &result.execution).is_err() {
            let call_id = call.id.as_str();
            trogonai_harness_host::trace_event!(
                self.recording.tracer,
                SUBAGENT_TRACE_SCOPE,
                "parallel_completion_preview_failed",
                self.recording.trace_context,
                "call_id={call_id}"
            );
        }
    }
}

/// Says a member of the run is about to reach its tool.
async fn announce(seams: &GroupRunSeams<'_, '_, '_>, call: &ToolCall) {
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "before_tool_execution",
        seams.recording.trace_context,
        "call_id={call_id} name={name}"
    );
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_start",
        seams.recording.trace_context,
        "call_id={call_id} name={name}"
    );
    if let Some(telemetry) = seams.recording.telemetry {
        let _ = telemetry.tool_started(call);
    }
    if let Some(activity) = seams.recording.activity {
        let phase = ToolActivityPhase::Started;
        if let Err(error) = activity.record(&call.id, &call.name, phase).await {
            trogonai_harness_host::trace_event!(
                seams.recording.tracer,
                SUBAGENT_TRACE_SCOPE,
                "tool_activity_projection_lag",
                seams.recording.trace_context,
                "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
            );
        }
    }
}

/// Notes every member the run answered for without reaching a tool.
///
/// A call whose arguments were never a document is left out: writing the batch
/// down notes that one itself, when it tells the model its arguments were the
/// trouble, and a call noted twice is a call that looks like two.
async fn note_settled_without_running(
    seams: &GroupRunSeams<'_, '_, '_>,
    group: &ParallelGroup,
    prepared: &[PreparedToolCall],
) {
    for (index, one) in prepared.iter().enumerate() {
        if group.precomputed(index).is_some() && one.call().argument_integrity() != ArgumentIntegrity::MalformedJson {
            record_refused_call(seams.recording.telemetry, one.call(), seams.recording.trace_context);
        }
    }
    let Some(rejected) = seams.recording.rejected else {
        return;
    };
    for (index, one) in prepared.iter().enumerate() {
        let Some(execution) = group.precomputed(index) else {
            continue;
        };
        if one.call().argument_integrity() == ArgumentIntegrity::MalformedJson {
            continue;
        }
        match execution.failure_kind {
            ToolFailureKind::Preflight | ToolFailureKind::Apply => {
                if let Some(failed) = seams.recording.failed {
                    failed.record(one.call(), &execution.model_output, None).await;
                }
            }
            ToolFailureKind::None => {
                rejected.record(one.call(), &execution.model_output, None).await;
            }
            ToolFailureKind::Denied => {
                rejected.record_denied(one.call(), &execution.model_output, None).await;
            }
        }
    }
}

/// Closes the rows of a run a person stopped before its members ran.
fn stopped_run(
    seams: &mut GroupRunSeams<'_, '_, '_>,
    prepared: &[PreparedToolCall],
    group: &ParallelGroup,
    call: ToolCall,
) -> Result<GroupRun, LifecycleDeliveryFailedError> {
    let rows = group.rows(prepared);
    finish_pending_parallel_cancelled(seams.statuses, seams.recording.rows, seams.output, &rows)?;
    Ok(GroupRun::Stopped(Some(Box::new(call))))
}

/// Everything writing down a call the lifecycle refused needs.
pub struct BlockedCallSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

/// Writes down a single call the lifecycle refused, which no tool will run.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row's ending could not be
/// published.
pub async fn settle_blocked_call(
    seams: BlockedCallSeams<'_, '_, '_>,
    call: &ToolCall,
    kind: PreparedToolBlockKind,
    model_output: String,
) -> Result<(), LifecycleDeliveryFailedError> {
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let settlement = kind.settlement();
    let event = kind.trace_event();
    let tracer = seams.recording.tracer;
    let context = seams.recording.trace_context;
    if settlement == BlockedSettlement::MalformedArguments {
        seams.statuses.finish_malformed_tool_arguments(
            seams.recording.rows.sink,
            seams.recording.rows.registry,
            seams.recording.rows.turn,
            call,
        )?;
        trogonai_harness_host::trace_event!(
            tracer,
            STEP_RUN_TRACE_SCOPE,
            event,
            context,
            "call_id={call_id} name={name} failure=malformed_json provenance=trogonai_local"
        );
    } else if settlement == BlockedSettlement::ShownAsFailed {
        let label = kind.label();
        trogonai_harness_host::trace_event!(
            tracer,
            STEP_RUN_TRACE_SCOPE,
            event,
            context,
            "call_id={call_id} name={name} kind={label}"
        );
    } else {
        trogonai_harness_host::trace_event!(
            tracer,
            STEP_RUN_TRACE_SCOPE,
            event,
            context,
            "call_id={call_id} name={name}"
        );
    }

    let execution = ToolExecutionResult::failure(model_output);
    let prepared = prepare_tool_model_output(
        seams.output.store_available,
        seams.output.limit,
        call,
        &execution.model_output,
    );
    let safe_output = prepared.model_output();
    if settlement == BlockedSettlement::ShownAsFailed {
        seams.statuses.finish_executed_call(
            seams.recording.rows,
            call,
            AuthoritativeStart::Withheld,
            None,
            ExecutedRow {
                result: &execution,
                safe_result: safe_output,
                result_memory: prepared.memory().clone(),
                diff_entry: None,
            },
        )?;
    }
    record_refused_call(seams.recording.telemetry, call, seams.recording.trace_context);
    if let Some(rejected) = seams.recording.rejected {
        rejected.record(call, safe_output, None).await;
    }
    let output_bytes = safe_output.len();
    let result_kind = kind.label();
    trogonai_harness_host::trace_event!(
        tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_result",
        context,
        "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
    );
    seams.suffix.append_tool_result(
        seams.batch,
        call,
        safe_output,
        Some(prepared.memory().clone()),
        ToolResultAccounting {
            counts_as_error: true,
            ..ToolResultAccounting::default()
        },
        Some(seams.identical_failure_escalation),
    );
    Ok(())
}

/// Everything writing down a call its classification already ended needs.
pub struct TerminalCallSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// What watches for the same correction coming back a second time.
    pub validation_retry: &'a mut TerminalValidationRetryState,
    /// The tools this build has.
    pub registry: &'a Registry,
    /// What the turn was told to ask about.
    pub permission_mode: PermissionMode,
    /// Who the turn is answering to.
    pub scope: ScopeKind,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

/// Writes down a call its classification ended before anything could run it.
///
/// The arms also disagree about when a refusal is recorded against the tool, some before the
/// result is written down and some after; they are two different places, so the order between
/// them is not something the model or the person can observe.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row's ending could not be
/// published.
pub async fn settle_terminal_call(
    mut seams: TerminalCallSeams<'_, '_, '_>,
    call: &ToolCall,
    terminal: &Terminal,
) -> Result<(), LifecycleDeliveryFailedError> {
    let settlement = TerminalSettlement::of(terminal.kind);
    let model_output = prepared_terminal_model_output(call, terminal);
    let prepared = prepare_tool_model_output(seams.output.store_available, seams.output.limit, call, &model_output);
    let safe_output = prepared.model_output();

    if settlement.observes_validation {
        seams.validation_retry.observe(call, &model_output);
    }

    let start = terminal_row_start(&mut seams, call, settlement.opening)?;
    match settlement.close.denial_label() {
        Some(label) => {
            seams.statuses.finish_denied_call(
                seams.recording.rows,
                call,
                start,
                None,
                &DeniedStatusLabel::Denied(label.to_owned()),
            )?;
        }
        None => {
            let succeeded = settlement.close == TerminalClose::AsRun && terminal.status == ToolStatus::Success;
            let execution = ToolExecutionResult {
                status_detail: settlement.status_detail.map(str::to_owned),
                ..if succeeded {
                    ToolExecutionResult::success(safe_output)
                } else {
                    ToolExecutionResult::failure(safe_output)
                }
            };
            seams.statuses.finish_executed_call(
                seams.recording.rows,
                call,
                start,
                None,
                ExecutedRow {
                    result: &execution,
                    safe_result: safe_output,
                    result_memory: prepared.memory().clone(),
                    diff_entry: None,
                },
            )?;
        }
    }

    if settlement.records_rejection {
        record_refused_call(seams.recording.telemetry, call, seams.recording.trace_context);
    }
    if settlement.records_rejection
        && let Some(rejected) = seams.recording.rejected
    {
        rejected.record(call, safe_output, None).await;
    }

    let (records_completion, status) = match settlement.memory {
        TerminalMemory::Unrecorded => (false, None),
        TerminalMemory::Recorded => (true, None),
        TerminalMemory::RecordedAsTheBodyReads => (true, Some(local_result_status(false, safe_output))),
    };
    seams.suffix.append_tool_result(
        seams.batch,
        call,
        safe_output,
        terminal_result_memory(settlement.close, &prepared),
        ToolResultAccounting {
            counts_as_error: settlement.counts_as_error(terminal.status, is_failure(safe_output)),
            records_completion,
            status,
            ..ToolResultAccounting::default()
        },
        Some(seams.identical_failure_escalation),
    );

    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let result_kind = terminal.kind.label();
    let output_bytes = safe_output.len();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_result",
        seams.recording.trace_context,
        "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
    );
    Ok(())
}

/// What the transcript stops saying about a call the classification ended.
///
/// A call a rule refused outright has nothing to stop saying: it never ran, so
/// there is no output for the transcript to forget later.
fn terminal_result_memory(close: TerminalClose, prepared: &PreparedResult) -> Option<ToolResultMemory> {
    match close {
        TerminalClose::AsBlocked => None,
        TerminalClose::AsRun | TerminalClose::AsFailed => Some(prepared.memory().clone()),
    }
}

/// Shows a call the classification ended, when its ending is shown at all.
fn terminal_row_start(
    seams: &mut TerminalCallSeams<'_, '_, '_>,
    call: &ToolCall,
    opening: RowOpening,
) -> Result<AuthoritativeStart, LifecycleDeliveryFailedError> {
    let opens = match opening {
        RowOpening::Never => return Ok(AuthoritativeStart::Withheld),
        RowOpening::Always => true,
        RowOpening::UnlessHeldBack => {
            let arguments =
                serde_json::from_str::<serde_json::Value>(&call.arguments_json).unwrap_or(serde_json::Value::Null);
            tool_row_opens_now(
                seams.registry,
                &call.name,
                &arguments,
                seams.permission_mode,
                seams.scope,
            )
        }
    };
    if !opens {
        return Ok(AuthoritativeStart::Withheld);
    }
    let published =
        start_tool_visible_lifecycle(seams.recording.rows, seams.statuses.presentation_group(), call, None)?;
    Ok(if published {
        AuthoritativeStart::Published
    } else {
        AuthoritativeStart::Withheld
    })
}

/// What the model reads about a call its own tool refused before it ran.
fn preflight_failure(message: String) -> ToolExecutionResult {
    ToolExecutionResult {
        status_detail: Some(PREFLIGHT_FAILED.to_owned()),
        ..ToolExecutionResult::failure(message)
    }
}

/// Opens one member's row, unless the run already opened it.
fn open_row(
    seams: &mut GroupDispatchSeams<'_, '_>,
    group: &mut ParallelGroup,
    index: usize,
    call: &ToolCall,
) -> Result<(), LifecycleDeliveryFailedError> {
    if group.start(index) == AuthoritativeStart::Published {
        return Ok(());
    }
    let published = start_tool_visible_lifecycle(seams.rows, seams.statuses.presentation_group(), call, None)?;
    if published {
        group.opened(index, AuthoritativeStart::Published);
    }
    Ok(())
}

/// Closes one member's row against the decision that refused it.
fn refuse(
    seams: &mut GroupDispatchSeams<'_, '_>,
    group: &mut ParallelGroup,
    index: usize,
    call: &ToolCall,
    denial: DenialReason,
    rule: Option<DenyingRule>,
) -> Result<(), LifecycleDeliveryFailedError> {
    let model_output = crate::tool_admission::denied_output(call, denial, rule, seams.identical_failure_escalation);
    let closed = seams.statuses.finish_denied_call(
        seams.rows,
        call,
        group.start(index),
        None,
        &DeniedStatusLabel::Denied(permission_denied_status_label(denial).to_owned()),
    )?;
    if closed {
        group.closed(index);
    }
    trace_denied_web_search(seams.tracer, seams.trace_context, call, denial);
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let reason = denial.tag_name();
    let bytes = model_output.len();
    trogonai_harness_host::trace_event!(
        seams.tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_result",
        seams.trace_context,
        "call_id={call_id} name={name} result_kind=permission_denied reason={reason} model_output_bytes={bytes}"
    );
    group.precompute(index, ToolExecutionResult::denied(model_output));
    Ok(())
}

/// Closes the rows of a run a person stopped while it was being asked about.
fn stopped_dispatch(
    seams: &mut GroupDispatchSeams<'_, '_>,
    prepared: &[PreparedToolCall],
    group: &ParallelGroup,
    call: &ToolCall,
) -> Result<GroupDispatch, GroupDispatchError> {
    let rows = group.rows(prepared);
    finish_pending_parallel_cancelled(seams.statuses, seams.rows, seams.output, &rows)?;
    Ok(GroupDispatch::Stopped(Box::new(call.clone())))
}

/// Closes the rows a run had opened when a decision about one member never
/// came back, then hands the failure on.
///
/// The turn ends on that failure, so nothing later closes them: a row left open
/// here is a call shown as started that never finishes. The member being asked
/// about ends as refused for want of permission, the rest as never run. A row
/// never opened stays shut, so nothing new is shown.
fn undecided_dispatch(
    seams: &mut GroupDispatchSeams<'_, '_>,
    prepared: &[PreparedToolCall],
    group: &mut ParallelGroup,
    index: usize,
    call: &ToolCall,
    failure: PermissionRequestFailedError,
) -> Result<GroupDispatch, GroupDispatchError> {
    if settle_undecided_call(seams.rows, seams.statuses, group.start(index), call)? {
        group.closed(index);
    }
    let opened: Vec<BatchCall<'_>> = group.rows(prepared).into_iter().filter(was_opened).collect();
    finish_pending_parallel_cancelled(seams.statuses, seams.rows, seams.output, &opened)?;
    Err(failure.into())
}

/// Whether a member's row was shown as started.
fn was_opened(row: &BatchCall<'_>) -> bool {
    row.start == AuthoritativeStart::Published
}

/// Closes the rows of a run a person stopped before it was dispatched.
fn stopped(
    seams: GroupAdmissionSeams<'_, '_>,
    prepared: &[PreparedToolCall],
    group: &ParallelGroup,
    call: ToolCall,
) -> Result<AdmittedGroup, GroupAdmissionError> {
    let rows = group.rows(prepared);
    finish_pending_parallel_cancelled(seams.statuses, seams.rows, seams.output, &rows)?;
    Ok(AdmittedGroup::Stopped(Box::new(call)))
}

/// Everything writing down a call a question refused before it ran needs.
pub struct RejectedCallSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// What the step has seen a tool refuse the same way twice.
    pub validation_retry: &'a mut TerminalValidationRetryState,
    /// Whether the call's own row was ever opened.
    pub start: AuthoritativeStart,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

/// Writes down a single call one of the questions asked beforehand refused.
///
/// The row is closed as one that failed: nothing ran, because the call reached
/// a question it could not get past.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row's ending could not be
/// published.
pub async fn settle_rejected_call(
    seams: RejectedCallSeams<'_, '_, '_>,
    call: &ToolCall,
    model_output: &str,
    rejection: SequentialRejection,
) -> Result<(), LifecycleDeliveryFailedError> {
    if rejection.observes_validation() {
        seams.validation_retry.observe(call, model_output);
    }
    let execution = ToolExecutionResult {
        status_detail: rejection.status_detail().map(str::to_owned),
        ..ToolExecutionResult::failure(model_output)
    };
    let prepared = prepare_tool_model_output(seams.output.store_available, seams.output.limit, call, model_output);
    let safe_output = prepared.model_output();
    seams.statuses.finish_executed_call(
        seams.recording.rows,
        call,
        seams.start,
        None,
        ExecutedRow {
            result: &execution,
            safe_result: safe_output,
            result_memory: prepared.memory().clone(),
            diff_entry: None,
        },
    )?;
    record_refused_call(seams.recording.telemetry, call, seams.recording.trace_context);
    if let Some(rejected) = seams.recording.rejected {
        rejected.record(call, safe_output, None).await;
    }
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let result_kind = rejection.label();
    let output_bytes = safe_output.len();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_result",
        seams.recording.trace_context,
        "call_id={call_id} name={name} result_kind={result_kind} model_output_bytes={output_bytes}"
    );
    seams.suffix.append_tool_result(
        seams.batch,
        call,
        safe_output,
        Some(prepared.memory().clone()),
        ToolResultAccounting {
            counts_as_error: true,
            ..ToolResultAccounting::default()
        },
        Some(seams.identical_failure_escalation),
    );
    Ok(())
}

/// The change one call would make, and where the file it is judged against is
/// kept.
///
/// Deciding about a change to a file means reading the file, and what the read
/// produces has to outlive the decision that borrows it. The caller that owns
/// the call owns this, and lends it to whoever decides, which is what lets an
/// admitted change carry a borrow of the file all the way to the tool that
/// commits it.
///
/// A call that is not a change to a file has one of these too, holding nothing.
#[derive(Debug, Default)]
pub struct CallChange {
    /// What the call was prepared as, when it is a change to a file.
    prepared: Option<PreparedFileMutationCall>,
    /// Where the file it is judged against is read to.
    held: HeldChange,
}

impl CallChange {
    /// Nothing prepared, for a call that is not a change to a file.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The change a call was prepared as.
    #[must_use]
    pub fn of(prepared: Option<Box<PreparedFileMutationCall>>) -> Self {
        Self {
            prepared: prepared.map(|prepared| *prepared),
            held: HeldChange::new(),
        }
    }

    /// What the call was prepared as, when it is a change to a file.
    #[must_use]
    pub const fn prepared(&self) -> Option<&PreparedFileMutationCall> {
        self.prepared.as_ref()
    }

    /// Where the file it is judged against is read to.
    #[must_use]
    pub const fn held(&self) -> &HeldChange {
        &self.held
    }
}

/// Whether one call about to run is still about what it was prepared with.
#[derive(Debug)]
pub enum CallFreshness {
    /// The call still names the entries its classification gathered.
    ///
    /// Carries the change the call would make, when the call is a change to a
    /// file: whoever runs it needs the same proof the freshness was judged
    /// against, and preparing it twice is asking the filesystem twice.
    Fresh(Option<Box<PreparedFileMutationCall>>),
    /// The entries the call was prepared with are no longer the ones it names.
    Stale,
    /// The change to a file could not be prepared and nothing was gathered for
    /// it earlier, so the model is told why instead of being told it went stale.
    Refused(MutationCallFailure),
}

/// Judges one call about to run against what its classification was gathered
/// for.
///
/// A change to a file always carries a prepared target proof, even when context
/// delivery is disabled. When classification gathered a target, the change must
/// still land on that entry. Other calls only compare the targets classification
/// gathered for them.
///
/// A refusal of a change nothing was gathered for keeps its reason, because no earlier
/// preparation told the model why the change cannot be made.
pub async fn call_freshness(
    call: &ToolCall,
    preparation: Option<&Preparation>,
    config: &PreparationConfig<'_>,
) -> CallFreshness {
    if config.judgement.registry.declares_file_mutation(&call.name) {
        let prepared = match prepare_file_mutation_call(
            config.judgement.registry,
            config.mutations,
            config.judgement.command.workspace_root,
            call,
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(failure) if preparation.is_none() => return CallFreshness::Refused(failure),
            Err(_) => return CallFreshness::Stale,
        };
        if preparation.is_some() && !file_mutation_target_matches(preparation, &prepared) {
            return CallFreshness::Stale;
        }
        return CallFreshness::Fresh(Some(Box::new(prepared)));
    }
    if preparation_targets_fresh(call, preparation, config).await {
        CallFreshness::Fresh(None)
    } else {
        CallFreshness::Stale
    }
}

/// Everything reading the authority in force for one call needs.
pub struct LiveAuthoritySeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
}

/// What reading the authority in force left one call with.
#[derive(Debug)]
pub enum LiveAuthorityGate {
    /// The authority lets the call go on to be decided.
    Allowed(Box<ResolvedLiveToolAuthority>),
    /// The authority refused, and the call is already written down.
    Refused,
}

/// Why reading the authority in force for one call did not settle it.
///
/// A reading that could not be taken is kept apart from a row that could not be closed, because
/// only the second leaves the surface holding a row nobody will end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LiveAuthorityGateFailedError {
    /// The authority in force could not be read.
    #[error(transparent)]
    Unreadable(#[from] AuthorityUnreadableError),
    /// The refusal's row could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
}

/// Former name of [`LiveAuthorityGateFailedError`].
pub type LiveAuthorityGateFailed = LiveAuthorityGateFailedError;

/// Why checking an answer against the authority in force did not finish.
///
/// A reading that could not be taken and a question that came back with nothing are different
/// endings: the first says the host stopped answering, the second says the person was never
/// asked.
#[derive(Debug, thiserror::Error)]
pub enum RevalidationFailedError {
    /// The authority in force could not be read again.
    #[error(transparent)]
    Unreadable(#[from] AuthorityUnreadableError),
    /// The question was asked again and no decision came back.
    #[error(transparent)]
    Permission(#[from] PermissionRequestFailedError),
}

/// Former name of [`RevalidationFailedError`].
pub type RevalidationFailed = RevalidationFailedError;

/// Reads the authority in force for one call, and settles the call when it
/// refuses.
///
/// A refusal is not a denial the person answered: nobody was asked. The row is
/// closed as one the step decided not to run, which is what the model is told.
///
/// # Errors
///
/// See [`LiveAuthorityGateFailedError`].
pub async fn read_live_authority(
    seams: LiveAuthoritySeams<'_, '_, '_>,
    provider: &dyn LiveToolAuthorityProvider,
    request: LiveAuthorityRequest<'_>,
) -> Result<LiveAuthorityGate, LiveAuthorityGateFailedError> {
    let call = request.call;
    let resolved = resolve_live_authority(provider, request).await?;
    let Some(refusal) = LiveAuthorityRefusal::of(&resolved) else {
        return Ok(LiveAuthorityGate::Allowed(Box::new(resolved)));
    };
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let generation = resolved.authority.generation;
    let outcome = refusal.outcome();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        SUBAGENT_TRACE_SCOPE,
        "live_authority_rejected",
        seams.recording.trace_context,
        "call_id={call_id} tool_name={name} generation={generation} outcome={outcome}"
    );
    record_refused_call(seams.recording.telemetry, call, seams.recording.trace_context);
    if let Some(activity) = seams.recording.activity {
        let phase = ToolActivityPhase::Denied;
        if let Err(error) = activity.record(&call.id, &call.name, phase).await {
            trogonai_harness_host::trace_event!(
                seams.recording.tracer,
                SUBAGENT_TRACE_SCOPE,
                "tool_activity_projection_lag",
                seams.recording.trace_context,
                "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
            );
        }
    }
    append_unexecuted_result(
        seams.suffix,
        seams.batch,
        seams.statuses,
        seams.recording,
        call,
        refusal.not_executed(),
    )?;
    Ok(LiveAuthorityGate::Refused)
}

/// Asking a permission question again, under whatever authority is in force now.
///
/// One asks about the action itself and the other about widening a sandbox around it, and
/// nothing else about the two loops differs.
#[async_trait(?Send)]
pub trait RevalidationRequest<'mutation> {
    /// Asks the question again, carrying what a person already answered.
    ///
    /// Answers `None` when the turn was stopped while the question was out.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionRequestFailedError`] when no decision came back and the turn was not
    /// stopped.
    async fn ask(
        &self,
        refreshed: &ResolvedLiveToolAuthority,
        authority: ToolExecutionAuthority<'mutation>,
        approval: ExactApproval,
    ) -> Result<Option<PermissionOutcome<'mutation>>, PermissionRequestFailedError>;
}

/// An answer that has been checked against the authority in force.
pub struct Revalidation<'mutation> {
    /// The answer that stands.
    pub outcome: PermissionOutcome<'mutation>,
    /// The freshest reading of the authority, when one was taken.
    pub authority: Option<Box<ResolvedLiveToolAuthority>>,
    /// What the person gave, carried across every asking.
    pub approval: ExactApproval,
}

/// What checking an answer against the authority in force came to.
pub enum Revalidated<'mutation> {
    /// The answer was checked, and this is what it settled as.
    Settled(Box<Revalidation<'mutation>>),
    /// The turn was stopped while the question was out.
    Stopped,
}

/// Keeps asking until the answer in hand was given under the authority in force.
///
/// A person's answer is only good for the authority that was in force when they gave it: if
/// that authority has moved on by the time the answer comes back, the question is asked again
/// under the new one, and if it has gone away entirely the action is refused. An answer of
/// "just this once" survives every re-asking, because the re-asking asks nobody.
///
/// An admitted answer here always holds one, so there is nothing to raise about.
///
/// `denials` is where a refusal is projected.
pub async fn revalidate_under_live_authority<'mutation>(
    recording: &BatchRecording<'_>,
    provider: Option<&dyn LiveToolAuthorityProvider>,
    request: LiveAuthorityRequest<'_>,
    ask: &dyn RevalidationRequest<'mutation>,
    answer: PermissionOutcome<'mutation>,
    generation: u64,
    denials: Option<&dyn ToolActivityRecorder>,
) -> Result<Revalidated<'mutation>, RevalidationFailedError> {
    let call = request.call;
    let mut outcome = answer;
    let mut approval = ExactApproval::of(outcome.human_approval());
    let mut validated = generation;
    let mut authority = None;

    while let Some(provider) = provider {
        if !matches!(outcome, PermissionOutcome::Admitted { .. }) {
            break;
        }
        let refreshed = resolve_live_authority(provider, request).await?;
        let generation = refreshed.authority.generation;
        let asked_again = AuthorityRevalidation::of(&refreshed, validated);
        let refreshed = &**authority.insert(Box::new(refreshed));

        match asked_again {
            AuthorityRevalidation::Stands => break,
            AuthorityRevalidation::Refused => {
                let call_id = call.id.as_str();
                let name = call.name.as_str();
                let refusal = LiveAuthorityRefusal::Unavailable.outcome();
                trogonai_harness_host::trace_event!(
                    recording.tracer,
                    SUBAGENT_TRACE_SCOPE,
                    "live_authority_rejected",
                    recording.trace_context,
                    "call_id={call_id} tool_name={name} generation={generation} outcome={refusal}"
                );
                record_refused_call(recording.telemetry, call, recording.trace_context);
                if let Some(denials) = denials {
                    let phase = ToolActivityPhase::Denied;
                    if let Err(error) = denials.record(&call.id, &call.name, phase).await {
                        trogonai_harness_host::trace_event!(
                            recording.tracer,
                            SUBAGENT_TRACE_SCOPE,
                            "tool_activity_projection_lag",
                            recording.trace_context,
                            "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
                        );
                    }
                }
                outcome = reject_for_live_authority(outcome);
                break;
            }
            AuthorityRevalidation::AskAgain => {
                validated = generation;
                let PermissionOutcome::Admitted {
                    authority: prepared, ..
                } = outcome
                else {
                    break;
                };
                let Some(next) = ask.ask(refreshed, prepared, approval).await? else {
                    return Ok(Revalidated::Stopped);
                };
                outcome = next;
                approval.revalidated(outcome.human_approval());
            }
        }
    }

    Ok(Revalidated::Settled(Box::new(Revalidation {
        outcome,
        authority,
        approval,
    })))
}

/// What a settled call answers about the images the turn is still owed.
///
/// Present only when the route was text only: a vision call the model made
/// anyway is answered here, whether by a refusal or by running, and the turn
/// stops waiting on the images it named.
pub struct SettledVisionAttempts<'a> {
    /// The image ids the turn has already settled.
    pub settled: &'a mut Vec<usize>,
    /// The images a person authorised.
    pub catalog: &'a [ImageAttachment],
}

impl SettledVisionAttempts<'_> {
    /// The same accumulator, lent for one call rather than for the step.
    #[must_use]
    pub fn borrowed(&mut self) -> SettledVisionAttempts<'_> {
        SettledVisionAttempts {
            settled: self.settled,
            catalog: self.catalog,
        }
    }
}

/// Everything writing down a call a person or a rule refused needs.
pub struct DeniedCallSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// Where what a person typed beside their answer is shown.
    pub feedback: &'a dyn PermissionFeedbackPublisher,
    /// Whether the call's own row was ever opened.
    pub start: AuthoritativeStart,
    /// The vision attempts this refusal settles, when the route carried none.
    pub vision: Option<SettledVisionAttempts<'a>>,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

/// Writes down a single call the permission answer refused.
///
/// The result does not count as one more thing the step tried, because the
/// reference does not count it either: a refusal is the person's answer, not
/// the step failing at something. It does read as a failure to the model.
///
/// Nothing does that here, because closing a call the runtime admitted already opens the row its ending
/// needs, under the same block and naming the same file. The guard decided only whether the row
/// was opened twice.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row's ending could not be
/// published.
pub async fn settle_denied_call(
    mut seams: DeniedCallSeams<'_, '_, '_>,
    call: &ToolCall,
    denial: DenialReason,
    rule: Option<DenyingRule>,
    said: Option<&str>,
) -> Result<(), LifecycleDeliveryFailedError> {
    if let Some(vision) = seams.vision.as_mut() {
        append_authorized_vision_attempt_ids(vision.settled, call, vision.catalog);
    }
    let denied_output = crate::tool_admission::denied_output(call, denial, rule, seams.identical_failure_escalation);
    seams.statuses.finish_denied_call(
        seams.recording.rows,
        call,
        seams.start,
        None,
        &DeniedStatusLabel::Denied(permission_denied_status_label(denial).to_owned()),
    )?;
    trace_denied_web_search(seams.recording.tracer, seams.recording.trace_context, call, denial);
    let call_id = call.id.as_str();
    let name = call.name.as_str();
    let reason = denial.tag_name();
    let output_bytes = denied_output.len();
    trogonai_harness_host::trace_event!(
        seams.recording.tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_result",
        seams.recording.trace_context,
        "call_id={call_id} name={name} result_kind=permission_denied reason={reason} model_output_bytes={output_bytes}"
    );
    seams.suffix.append_tool_result(
        seams.batch,
        call,
        &denied_output,
        None,
        ToolResultAccounting {
            counts_toward_total: false,
            status: Some(PersistedToolStatus::Denied),
            live_status: Some(trogonai_harness_types::ToolStatus::Denied),
            review_feedback: said.is_some(),
            ..ToolResultAccounting::default()
        },
        Some(seams.identical_failure_escalation),
    );
    if let Some(said) = said {
        append_permission_feedback_after_tool_result(seams.batch, seams.feedback, &call.id, &[said]).await;
    }
    record_refused_call(seams.recording.telemetry, call, seams.recording.trace_context);
    if let Some(rejected) = seams.recording.rejected {
        rejected.record_denied(call, &denied_output, None).await;
    }
    if let Some(activity) = seams.recording.activity {
        let phase = ToolActivityPhase::Denied;
        if let Err(error) = activity.record(&call.id, &call.name, phase).await {
            trogonai_harness_host::trace_event!(
                seams.recording.tracer,
                SUBAGENT_TRACE_SCOPE,
                "tool_activity_projection_lag",
                seams.recording.trace_context,
                "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
            );
        }
    }
    Ok(())
}

/// Opens the row of a call nothing has refused yet, when it is still shut.
///
/// A change names the file it is about, and the row says so, which is why the authority is read
/// here rather than the call: only the authority knows which entry a prepared change lands on.
///
/// # Errors
///
/// Fails when the row cannot be delivered.
pub fn open_row_for_allowed_call(
    rows: &StatusRowContext<'_>,
    statuses: &ProvisionalToolStatuses,
    start: AuthoritativeStart,
    call: &ToolCall,
    authority: &ToolExecutionAuthority<'_>,
) -> Result<AuthoritativeStart, LifecycleDeliveryFailedError> {
    let shown = file_mutation_display_path(authority);
    open_row_once(rows, statuses.presentation_group(), start, call, shown.as_deref())
}

/// Opens a row that is still shut, and leaves an open one alone.
fn open_row_once(
    rows: &StatusRowContext<'_>,
    group: Option<ToolPresentationGroupId>,
    start: AuthoritativeStart,
    call: &ToolCall,
    file_display_path: Option<&str>,
) -> Result<AuthoritativeStart, LifecycleDeliveryFailedError> {
    if start == AuthoritativeStart::Published {
        return Ok(start);
    }
    let published = start_tool_visible_lifecycle(rows, group, call, file_display_path)?;
    Ok(if published {
        AuthoritativeStart::Published
    } else {
        AuthoritativeStart::Withheld
    })
}

/// A change allowed for every later call carries no approval to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a change was allowed for every later call without an approval to keep")]
pub struct NoApprovalToKeepError;

/// What a person's "always" answer covers.
///
/// This names it instead, because resolving a call to a target takes a filesystem and the
/// caller is already holding one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeptAnswer<'a> {
    /// The approval the change was already frozen with.
    Frozen(&'a [SessionGrant]),
    /// The files the call may read, each answered for on its own.
    Paths(Vec<&'a str>),
    /// The one target the call named, which only the caller can resolve.
    CallTarget,
}

impl<'a> KeptAnswer<'a> {
    /// What an "always" about a call admitted this way covers.
    ///
    /// # Errors
    ///
    /// Fails when a change was allowed for every later call and carries no
    /// approval to keep.
    pub fn of(authority: &'a ToolExecutionAuthority<'_>) -> Result<Self, NoApprovalToKeepError> {
        match authority {
            ToolExecutionAuthority::FileMutation(mutation) => mutation
                .grant_offer()
                .map(|offer| Self::Frozen(offer.grants()))
                .ok_or(NoApprovalToKeepError),
            ToolExecutionAuthority::VisionPaths(vision) => Ok(Self::Paths(
                vision
                    .targets
                    .iter()
                    .map(|target| target.canonical_path.as_str())
                    .collect(),
            )),
            ToolExecutionAuthority::ScopedRead(read) => Ok(Self::Paths(vec![
                read.canonical_path().to_str().ok_or(NoApprovalToKeepError)?,
            ])),
            ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::RunCommand(_) => Ok(Self::CallTarget),
        }
    }
}

/// Closes the row of the call a person stopped the turn during.
///
/// `label` says how it ended: [`DeniedStatusLabel::Cancelled`] for a call that
/// never ran, [`DeniedStatusLabel::Unknown`] for one stopped after it was
/// dispatched, which may already have taken effect.
///
/// All three are the step's record here: the ending goes on to persist that record, so a row it
/// never wrote down would go missing, and a row without its block is drawn outside the run it
/// was part of.
///
/// All three also open a still-shut row first, guarded by `!status_started and
/// (is_file_mutation or defer_auto_command_lifecycle)`. Nothing does that here,
/// because closing a call the runtime admitted already opens the row its ending needs.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the ending could not be published.
pub fn settle_stopped_call(
    rows: &StatusRowContext<'_>,
    statuses: &mut ProvisionalToolStatuses,
    start: AuthoritativeStart,
    call: &ToolCall,
    label: &DeniedStatusLabel,
) -> Result<(), LifecycleDeliveryFailedError> {
    statuses.finish_denied_call(rows, call, start, None, label)?;
    Ok(())
}

/// Closes the row of a call no permission decision came back about.
///
/// The turn ends on that failure instead of settling the call, so nothing else
/// closes the row: one opened before the asking would stay started with no
/// ending. It closes as refused for want of permission, because the call never
/// got one. A row never opened stays shut.
///
/// Returns whether a row was closed.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the ending could not be published.
pub fn settle_undecided_call(
    rows: &StatusRowContext<'_>,
    statuses: &mut ProvisionalToolStatuses,
    start: AuthoritativeStart,
    call: &ToolCall,
) -> Result<bool, LifecycleDeliveryFailedError> {
    match start {
        AuthoritativeStart::Published => statuses.finish_denied_call(
            rows,
            call,
            start,
            None,
            &DeniedStatusLabel::Denied(permission_denied_status_label(DenialReason::PermissionRequired).to_owned()),
        ),
        AuthoritativeStart::Withheld => Ok(false),
    }
}

/// Everything a step closes when the turn is stopped between two calls.
pub struct StoppedStepSeams<'a, 'turn, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has written down.
    pub batch: &'a mut StepBatch,
    /// Where the step's account of itself goes.
    pub recording: &'a BatchRecording<'turn>,
    /// How much of a stopped call's result the model may be shown.
    pub output: OutputPreparation,
}

/// Closes a step the turn was stopped in the middle of.
///
/// The call the step was about to run is closed as one nobody ran, as is everything still
/// queued behind it, and what a person typed during the step joins the messages the model
/// reads, because a stopped turn is still persisted and what they said is part of it.
///
/// That is the step's caller here: this closes what the step itself owns, and the turn's own
/// record is written once, by whoever ends the turn.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when an ending could not be published.
pub fn settle_stopped_step(
    seams: StoppedStepSeams<'_, '_, '_>,
    start: AuthoritativeStart,
    call: &ToolCall,
    queued: &[BatchCall<'_>],
) -> Result<(), LifecycleDeliveryFailedError> {
    trace_cancel_observed(seams.recording.tracer, seams.recording.trace_context, true);
    settle_stopped_call(
        seams.recording.rows,
        seams.statuses,
        start,
        call,
        &DeniedStatusLabel::Cancelled,
    )?;
    finish_pending_parallel_cancelled(seams.statuses, seams.recording.rows, seams.output, queued)?;
    seams.suffix.drain_pending_feedback(seams.batch);
    Ok(())
}

/// Runs one call the step admitted, and says what came of it.
///
/// A stop reaching the executor while the turn is stopping is the stop itself, not the call
/// going wrong; anything else the executor could not do is reported in the executor's own
/// words.
pub async fn run_admitted_call(
    executor: &dyn ToolExecutor,
    cancel: &CancelToken,
    recording: &BatchRecording<'_>,
    mut request: ToolExecutionRequest<'_>,
) -> ToolExecutionResult {
    let tracer = recording.tracer;
    let context = recording.trace_context;
    let call_id = request.call.id.as_str().to_owned();
    let name = request.call.name.clone();
    trogonai_harness_host::trace_event!(
        tracer,
        STEP_RUN_TRACE_SCOPE,
        "before_tool_execution",
        context,
        "call_id={call_id} name={name}"
    );
    trogonai_harness_host::trace_event!(
        tracer,
        STEP_RUN_TRACE_SCOPE,
        "execution_start",
        context,
        "call_id={call_id} name={name}"
    );
    if let Some(telemetry) = recording.telemetry {
        request.trace_parent = Some(telemetry.tool_started(&request.call));
    }
    if let Some(activity) = recording.activity {
        let phase = ToolActivityPhase::Started;
        if let Err(error) = activity.record(&request.call.id, &request.call.name, phase).await {
            trogonai_harness_host::trace_event!(
                tracer,
                SUBAGENT_TRACE_SCOPE,
                "tool_activity_projection_lag",
                context,
                "call_id={call_id} tool_name={name} phase={phase:?} outcome={error:?}"
            );
        }
    }
    match executor.execute(request).await {
        Ok(execution) => execution,
        Err(ToolRunError::Cancelled) if cancel.is_cancelled() => ToolExecutionResult::cancelled(),
        Err(error) => {
            let label = error.label().to_owned();
            for event in ["after_tool_execution", "execution_result"] {
                trogonai_harness_host::trace_event!(
                    tracer,
                    STEP_RUN_TRACE_SCOPE,
                    event,
                    context,
                    "call_id={call_id} name={name} result_kind=error err={label}"
                );
            }
            ToolExecutionResult::failure(executor.format_error(&name, &error))
        }
    }
}

#[cfg(test)]
mod tests;
