//! Runs the calls one step asked for.

use async_trait::async_trait;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::provider::VisionMode;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_tooling::mutation_call::PreparedFileMutationCall;
use trogonai_harness_tooling::saved_output_sources::{Exchange, SavedOutputSources};
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_tooling::{CallTargetError, Registry};
use trogonai_harness_types::{McpToolBinding, Message, ModelId, StepId, ToolCall, ToolLifecycleId, ToolName, TurnId};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::context_contract::{ContextScope, DeliveryState, Registry as ContextRegistry};
use crate::executed_call::{
    ExecutedCall, ExecutedCallFailedError, ExecutedFeedback, ExecutedSettlement, ExecutedStepSeams, ExecutedSurfaces,
    settle_executed_call,
};
use crate::gateway_step::SelectedDynamicTools;
use crate::lifecycle::{LifecycleContext, PreparedToolCall};
use crate::live_authority::{ActionAuthority, ExactApproval, ExecutionGrants, LiveAuthorityRequest};
use crate::loop_state::SettledAttempt;
use crate::parallel_execution::{ParallelGroupRunner, StepConditions};
use crate::provider_calls::provider_executed_result;
use crate::runtime_deps::{
    AuthorityUnreadableError, CommandOutputSink, CommittedFilePublisher, DeferredCompletionPublisher, DiffBlockSink,
    InteractiveNoticeSink, LiveToolAuthorityProvider, NoticeSink, PermissionFeedbackPublisher,
    ResolvedLiveToolAuthority, TextEmitter, ToolAvailability, ToolCallValidator, ToolExecutor,
};
use crate::skill_call_preparation::{SkillPrepareError, prepare_skill_call, skill_preparation_failure};
use crate::step_gate::{
    ContextGateError, StepCalls, StepContext, StepContextSeams, StepPreparationSeams, deliver_step_context,
    parallel_run_length, prepare_step_calls,
};
use crate::step_run::{
    AdmittedGroup, BlockedCallSeams, CallChange, CallFreshness, CallPermission, DeniedCallSeams, GroupAdmissionError,
    GroupAdmissionSeams, GroupDispatch, GroupDispatchError, GroupDispatchSeams, GroupRun, GroupRunSeams,
    LiveAuthorityGate, LiveAuthorityGateFailedError, LiveAuthoritySeams, RejectedCallSeams, Revalidated,
    RevalidationFailedError, RevalidationRequest, SettledVisionAttempts, StoppedStepSeams, TerminalCallSeams,
    admit_parallel_group, call_freshness, dispatchable_group, open_row_for_allowed_call, read_live_authority,
    revalidate_under_live_authority, run_admitted_call, run_admitted_group, settle_blocked_call, settle_denied_call,
    settle_rejected_call, settle_stopped_call, settle_stopped_step, settle_terminal_call, settle_undecided_call,
};
use crate::tool_admission::{
    PermissionRequestFailedError, PermissionTrace, SequentialRejection, TargetClass, TerminalValidationRetryState,
    TurnFileMutationDenials, classify_permission_target, defer_visible_lifecycle_until_after_permission,
    permission_error_message,
};
use crate::tool_batch::{
    BatchRecording, CommittedFileRecording, OutputPreparation, StepBatch, TurnSuffix, UnexecutedCall,
    append_provider_executed_result, append_unexecuted_result,
};
use crate::tool_contracts::{LivePermissionRevalidation, ToolExecutionRequest};
use crate::tool_preparation::{Preparation, PreparationConfig};
use crate::tool_presentation::{
    AuthoritativeStart, DeniedStatusLabel, LifecycleDeliveryFailedError, ProvisionalToolStatuses, StatusRowContext,
    file_mutation_display_path, start_tool_visible_lifecycle,
};
use crate::vision::{VisionRoute, append_authorized_vision_attempt_ids};
use trogonai_harness_skills::CallPreparation;
use trogonai_harness_tooling::command_admission::PermissionOutcome;

/// Everything a turn reaches the tools through.
///
/// The turn driver owns one of these for the whole turn: none of it changes between steps, and
/// a step that had to assemble it would be assembling the same thing every time.
pub struct ToolDispatchSeams<'a> {
    /// What a call is classified against, and whether the turn is still running.
    ///
    /// `advertised_dynamic` here is the turn's opening seed, not this step's
    /// list; read [`StepDispatchSeams::advertised_dynamic`] instead.
    pub preparation: &'a PreparationConfig<'a>,
    /// Who decides whether one call may run.
    pub permission: &'a dyn CallPermission,
    /// What the project has to say about the entries a call is about.
    pub context: &'a ContextRegistry,
    /// The scope those rules are read within.
    pub scope: ContextScope<'a>,
    /// What actually runs one of the turn's calls.
    ///
    /// The executor is the turn's, but the runner built over it is not: what a call is told
    /// about the turn, the messages so far and which of its peers were already classified, is
    /// true of one run of calls and not of the turn.
    pub executor: &'a dyn ToolExecutor,
    /// Who says whether the host knows the tool a call names.
    pub validator: Option<&'a dyn ToolCallValidator>,
    /// Who says whether that tool can be reached.
    pub availability: Option<&'a dyn ToolAvailability>,
    /// What every call of this step is told about the turn it belongs to.
    pub run: GroupRunContext<'a>,
    /// Where a call the step runs one at a time is shown.
    pub surfaces: SerialCallSurfaces<'a>,
    /// Who says what the turn may run, when something outside the runtime decides that.
    ///
    /// A turn that has one is decided per action against the reading taken for that action
    /// rather than against the admission the turn opened with.
    pub authority: Option<&'a dyn LiveToolAuthorityProvider>,
    /// Who selects a skill call before the skill tool reads it, when anyone can.
    ///
    /// Absence means skill calls fall through to the tool's own preparation path.
    pub skill_preparer: Option<&'a dyn crate::skill_call_preparation::SkillCallPreparer>,
}

/// What a run of calls is told about the turn that asked for them.
#[derive(Clone, Copy)]
pub struct GroupRunContext<'a> {
    /// What the person the turn is acting for originally asked for.
    pub root_user_intent: &'a str,
    /// What they have already allowed this session.
    pub session_grants: &'a SessionGrants,
    /// The dynamic tools the model was shown at the start of the turn.
    ///
    /// Always empty by the time a step reads it here; a step's own dynamic
    /// tools are [`StepDispatchSeams::advertised_dynamic_names`].
    pub advertised_dynamic_names: &'a [String],
    /// How much of a result the model is given.
    pub max_tool_result_bytes: usize,
}

/// Where a call the step runs on its own is shown, beyond the transcript.
///
/// They belong to the turn rather than the step: what draws a change or announces a command is
/// the same surface for every step of it.
pub struct SerialCallSurfaces<'a> {
    /// Where text the runtime itself is saying goes.
    pub text: &'a dyn TextEmitter,
    /// Where a change is shown, when a surface draws changes.
    pub diffs: Option<&'a dyn DiffBlockSink>,
    /// Where a command's last output is announced, when the call was one.
    pub commands: Option<&'a dyn CommandOutputSink>,
    /// Where a notice for the person watching goes, when a surface takes one.
    pub interactive: Option<&'a dyn InteractiveNoticeSink>,
    /// Where what a person said while approving a call is shown.
    pub feedback: &'a dyn PermissionFeedbackPublisher,
    /// Where a change that was committed before its call returned is shown.
    pub committed: &'a dyn CommittedFilePublisher,
    /// Where a result that arrived after its call had returned goes.
    pub deferred: Option<&'a dyn DeferredCompletionPublisher>,
    /// The language servers committed changes are reported to, when the
    /// session has any.
    pub language: Option<&'a crate::language_diagnostics::LanguageSurface<'a>>,
}

/// Everything running one step's calls needs besides what it may change.
pub struct StepDispatchSeams<'a, 'turn> {
    /// What the turn reaches the tools through.
    pub tools: &'a ToolDispatchSeams<'a>,
    /// The dynamic tool names resolved so far this turn, as the model reads
    /// them.
    pub advertised_dynamic_names: &'a [String],
    /// The definition each of those MCP tools had when the model was shown it.
    pub advertised_mcp_bindings: &'a [(String, McpToolBinding)],
    /// The same names, as well-formed [`ToolName`]s, for the preparation and
    /// admission seams that read a tool name rather than a call's argument
    /// text.
    ///
    /// Recomputed alongside `advertised_dynamic_names` for the same reason;
    /// `tools.preparation.advertised_dynamic` is likewise only the turn's
    /// opening seed.
    pub advertised_dynamic: &'a [ToolName],
    /// The handlers a call is offered to before it runs.
    pub lifecycle: &'a LifecycleContext<'a>,
    /// Where the step's rows go, and what they say.
    pub rows: &'a StatusRowContext<'turn>,
    /// Everywhere a settled call is written down besides the transcript.
    pub recording: &'a BatchRecording<'turn>,
    /// Where a notice about what was gathered goes.
    pub notices: &'a dyn NoticeSink,
    /// The tools this build has.
    pub registry: &'a Registry,
    /// Where the step's own account of itself goes.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub trace_context: TraceContext,
    /// How much of a result a closed row keeps.
    pub output: OutputPreparation,
    /// The turn the calls belong to.
    pub turn: TurnId,
    /// The step that asked for them.
    pub step: StepId,
    /// What the turn was told to ask about.
    pub permission_mode: PermissionMode,
    /// Whether this build gathers project context at all.
    pub context_enabled: bool,
    /// What an automatic reviewer weighs this turn's calls against.
    pub review_root: crate::review_turn::ReviewRoot<'a>,
}

/// Everything running one step's calls may change.
pub struct StepDispatchState<'a, 'clock> {
    /// The rows this step has open.
    pub statuses: &'a mut ProvisionalToolStatuses,
    /// What the model reads once the step is over.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// What the step has counted so far.
    pub batch: &'a mut StepBatch,
    /// What watches for the same correction coming back a second time.
    pub validation_retry: &'a mut TerminalValidationRetryState,
    /// The file changes a person has already refused this turn.
    pub denials: &'a mut TurnFileMutationDenials,
    /// Where the images this step settles are collected, when the route carries
    /// none of its own.
    pub images: Option<SettledVisionAttempts<'a>>,
    /// What context the model has already been shown.
    pub delivery_state: &'a mut DeliveryState,
    /// The conversation's opening, which delivered context is added to.
    pub stable_prefix: &'a mut Vec<Message>,
    /// The dynamic tools the turn has resolved so far.
    pub selected_dynamic_tools: &'a mut SelectedDynamicTools,
    /// Turn-scoped repeat-failure escalation for identical tool calls.
    pub identical_failure_escalation: &'a mut crate::tool_admission::IdenticalFailureEscalationState,
}

impl<'clock> StepDispatchState<'_, 'clock> {
    /// What a call this step refuses before running it is settled through.
    fn rejecting<'s, 'turn>(
        &'s mut self,
        seams: &'s StepDispatchSeams<'_, 'turn>,
        start: AuthoritativeStart,
    ) -> RejectedCallSeams<'s, 'turn, 'clock> {
        RejectedCallSeams {
            statuses: self.statuses,
            suffix: self.suffix,
            batch: self.batch,
            recording: seams.recording,
            output: seams.output,
            validation_retry: self.validation_retry,
            start,
            identical_failure_escalation: self.identical_failure_escalation,
        }
    }
}

/// Why a step's calls could not be run to the end.
#[derive(Debug, thiserror::Error)]
pub enum StepDispatchError {
    /// A row could not be opened or closed, leaving the rest standing.
    #[error(transparent)]
    Rows(#[from] LifecycleDeliveryFailedError),
    /// The step could not be told what its calls are about.
    #[error(transparent)]
    Context(#[from] ContextGateError),
    /// A run of calls could not be admitted.
    #[error(transparent)]
    Admission(#[from] GroupAdmissionError),
    /// A run of calls could not be sent to the tools.
    #[error(transparent)]
    Dispatch(#[from] GroupDispatchError),
    /// No decision came back about a call, and the model has nothing to read.
    #[error(transparent)]
    Permission(#[from] PermissionRequestFailedError),
    /// A call that ran could not be written down.
    #[error(transparent)]
    Executed(#[from] ExecutedCallFailedError),
    /// The authority in force for a call could not be read.
    #[error(transparent)]
    Authority(#[from] AuthorityUnreadableError),
}

impl From<LiveAuthorityGateFailedError> for StepDispatchError {
    fn from(failure: LiveAuthorityGateFailedError) -> Self {
        match failure {
            LiveAuthorityGateFailedError::Unreadable(unreadable) => Self::Authority(unreadable),
            LiveAuthorityGateFailedError::RowLeftStanding(rows) => Self::Rows(rows),
        }
    }
}

impl From<RevalidationFailedError> for StepDispatchError {
    fn from(failure: RevalidationFailedError) -> Self {
        match failure {
            RevalidationFailedError::Unreadable(unreadable) => Self::Authority(unreadable),
            RevalidationFailedError::Permission(permission) => Self::Permission(permission),
        }
    }
}

/// What became of a step's calls.
#[derive(Debug)]
pub enum StepDispatch {
    /// Every call the step asked for has been settled.
    Ran,
    /// A person stopped the turn, and this is the call it stopped on.
    ///
    /// Every row the step had open is closed by the time this comes back. The
    /// call is nothing when the stop landed after every call had already
    /// finished: a step that ran to the end has no interrupted call to name.
    Stopped(Option<Box<ToolCall>>),
    /// A call asked for the turn to end here, and this is what the model read.
    Finished(String),
}

/// Whether `name` is an MCP tool no registered tool answers to: one the model must have
/// selected, or that dispatch resolves against the catalog on the spot.
pub(crate) fn names_an_unregistered_mcp_tool(registry: &Registry, name: &ToolName) -> bool {
    name.as_str().starts_with("mcp_") && registry.get(name).is_none()
}

/// The calls with each read of saved output named after the call that saved it.
///
/// The newest result still in the conversation wins, and a source that was
/// compacted away leaves the generic wording.
fn name_saved_output_reads(registry: &Registry, messages: &[Message], calls: &[ToolCall]) -> Vec<ToolCall> {
    let mut sources = SavedOutputSources::new();
    sources.record_conversation(registry, "", messages.iter().filter_map(Exchange::of));
    calls
        .iter()
        .map(|call| match sources.resolve(call) {
            Some(target) => call.clone().displayed_as(target),
            None => call.clone(),
        })
        .collect()
}

/// Offers a step's calls to the hooks, tells the model what they are about, and
/// runs them.
///
/// # Errors
///
/// See [`StepDispatchError`]. A stopped turn is not one of them: it comes back
/// as [`StepDispatch::Stopped`], because the turn still has an ending to write.
pub async fn dispatch_step_calls(
    seams: StepDispatchSeams<'_, '_>,
    mut state: StepDispatchState<'_, '_>,
    attempt: &SettledAttempt,
    calls: &[ToolCall],
) -> Result<StepDispatch, StepDispatchError> {
    let mut advertised_names = seams.advertised_dynamic_names.to_vec();
    let mut advertised = seams.advertised_dynamic.to_vec();
    let mut bindings = seams.advertised_mcp_bindings.to_vec();
    for call in calls {
        if seams.tools.preparation.cancel.is_cancelled() {
            break;
        }
        if !matches!(call.provenance, trogonai_harness_types::Provenance::Local)
            || !names_an_unregistered_mcp_tool(seams.registry, &call.name)
            || advertised_names.iter().any(|name| name == call.name.as_str())
        {
            continue;
        }
        let Ok(Some(selected)) = seams.tools.executor.resolve_unselected_mcp_tool(&call.name).await else {
            continue;
        };
        if seams.tools.preparation.cancel.is_cancelled() {
            break;
        }
        if selected.name != call.name.as_str() {
            continue;
        }
        let Some(binding) = selected.mcp_binding else {
            continue;
        };
        if crate::gateway_step::record_selected_dynamic_tool(state.selected_dynamic_tools, &selected).is_err() {
            continue;
        }
        advertised_names.push(selected.name.clone());
        advertised.push(call.name.clone());
        bindings.push((selected.name, binding));
    }
    let seams = StepDispatchSeams {
        advertised_dynamic_names: &advertised_names,
        advertised_mcp_bindings: &bindings,
        advertised_dynamic: &advertised,
        ..seams
    };
    if attempt.vision_route != VisionRoute::TextOnly {
        state.images = None;
    }
    let named = name_saved_output_reads(seams.registry, &attempt.request_messages, calls);
    let calls = named.as_slice();
    let preparation = PreparationConfig {
        advertised_dynamic: seams.advertised_dynamic,
        ..*seams.tools.preparation
    };
    let prepared = match prepare_step_calls(
        StepPreparationSeams {
            lifecycle: seams.lifecycle,
            cancel: seams.tools.preparation.cancel,
            statuses: state.statuses,
            rows: seams.rows,
            output: seams.output,
            turn: seams.turn,
            step: seams.step,
        },
        attempt,
        calls,
    )
    .await?
    {
        StepCalls::Stopped(call) => return Ok(StepDispatch::Stopped(Some(call))),
        StepCalls::Prepared(prepared) => prepared,
    };

    let delivered = match deliver_step_context(
        StepContextSeams {
            enabled: seams.context_enabled,
            context: seams.tools.context,
            scope: seams.tools.scope,
            delivery_state: state.delivery_state,
            stable_prefix: state.stable_prefix,
            notices: seams.notices,
            statuses: state.statuses,
            rows: seams.rows,
            output: seams.output,
            tracer: seams.tracer,
            telemetry: seams.recording.telemetry,
            trace_context: seams.recording.trace_context,
        },
        &preparation,
        &prepared,
    )
    .await?
    {
        StepContext::Stopped(call) => return Ok(StepDispatch::Stopped(Some(call))),
        StepContext::Delivered(delivered) => delivered,
    };

    for note in state.delivery_state.pending_notes.drain(..) {
        state.suffix.messages_mut().push(Message::ContextNote { note });
    }

    let conditions = StepConditions {
        awaiting_vision: attempt.vision_mode == VisionMode::Required,
        context_delta: delivered.delivered_anything(),
        permission_mode: seams.permission_mode,
        live_authority: seams.tools.authority.is_some(),
    };
    let preparations = delivered.preparations();

    let mut index = 0usize;
    while index < prepared.len() {
        let run = parallel_run_length(conditions, preparations, calls, index, &preparation).await;
        if run > 1 {
            match run_group(
                &seams,
                &mut state,
                &attempt.model,
                preparations,
                index,
                &prepared[index..index + run],
            )
            .await?
            {
                Some(stopped) => return Ok(StepDispatch::Stopped(stopped)),
                None => {
                    index += run;
                    continue;
                }
            }
        }

        match &prepared[index] {
            PreparedToolCall::ProviderExecuted(call) => {
                #[expect(
                    clippy::expect_used,
                    reason = "a provider-executed preparation carries its result in its provenance"
                )]
                let execution =
                    provider_executed_result(call).expect("a provider-executed preparation carries its result");
                append_provider_executed_result(
                    state.suffix,
                    state.batch,
                    state.statuses,
                    seams.recording,
                    seams.output,
                    call,
                    &execution,
                )?;
            }
            PreparedToolCall::Blocked {
                call,
                kind,
                model_output,
            } => {
                settle_blocked_call(
                    BlockedCallSeams {
                        statuses: state.statuses,
                        suffix: state.suffix,
                        batch: state.batch,
                        recording: seams.recording,
                        output: seams.output,
                        identical_failure_escalation: state.identical_failure_escalation,
                    },
                    call,
                    *kind,
                    model_output.clone(),
                )
                .await?;
            }
            PreparedToolCall::Ready(call) if delivered.waits(index) => {
                append_unexecuted_result(
                    state.suffix,
                    state.batch,
                    state.statuses,
                    seams.recording,
                    call,
                    UnexecutedCall::ContextChanged,
                )?;
            }
            PreparedToolCall::Ready(call) => match preparations.get(index) {
                Some(Preparation::Terminal(terminal)) => {
                    settle_terminal_call(
                        TerminalCallSeams {
                            statuses: state.statuses,
                            suffix: state.suffix,
                            batch: state.batch,
                            recording: seams.recording,
                            output: seams.output,
                            validation_retry: state.validation_retry,
                            registry: seams.registry,
                            permission_mode: seams.permission_mode,
                            scope: seams.lifecycle.scope().kind(),
                            identical_failure_escalation: state.identical_failure_escalation,
                        },
                        call,
                        terminal,
                    )
                    .await?;
                }
                _ => {
                    match dispatch_one_call(&seams, &mut state, &attempt.model, preparations.get(index), call).await? {
                        SerialCall::Next => {}
                        SerialCall::Stopped => {
                            return Ok(StepDispatch::Stopped(Some(Box::new(call.clone()))));
                        }
                        SerialCall::Finished(told) => return Ok(StepDispatch::Finished(told)),
                    }
                }
            },
        }
        index += 1;
    }

    Ok(StepDispatch::Ran)
}

/// A call's arguments, as whatever asks about it reads them.
///
/// A call whose arguments are not json is asked about as a call with no
/// arguments rather than refused here: the ladder itself is what decides that a
/// call it cannot read is a call it will not admit, and every other reader on
/// this path already treats an unreadable body the same way.
fn call_arguments(call: &ToolCall) -> serde_json::Value {
    serde_json::from_str(&call.arguments_json).unwrap_or(serde_json::Value::Null)
}

/// What reading the authority in force for one call is about.
///
/// Resolving them once per call and handing out [`LiveAuthorityRequest`]s from them is the same
/// values with the recomputation removed, and it keeps the second reading in the revalidation
/// loop asking about exactly what the first one asked about.
struct CallSubject<'a> {
    /// Who takes the reading.
    provider: &'a dyn LiveToolAuthorityProvider,
    /// Who the rules are asked about, for this call.
    identity: CallPermissionIdentity,
    /// What the rules are matched against.
    target: String,
    /// The workspace the action is judged inside.
    workspace_root: &'a WorkspaceRoot,
}

impl<'a> CallSubject<'a> {
    /// What one call's readings are about, when anybody is taking one.
    ///
    /// Nothing at all for a turn nobody outside is deciding for.
    ///
    /// # Errors
    ///
    /// Returns the resolution failure when the call has no target that can be
    /// matched against a rule at all.
    async fn of(
        seams: &'a StepDispatchSeams<'_, '_>,
        call: &ToolCall,
        arguments: &serde_json::Value,
        prepared: Option<&PreparedFileMutationCall>,
    ) -> Result<Option<Self>, PermissionRequestFailedError> {
        let Some(provider) = seams.tools.authority else {
            return Ok(None);
        };
        let judgement = seams.tools.preparation.judgement;
        let target = match prepared {
            Some(prepared) => prepared.target_path().to_owned(),
            None => match judgement.live_authority_target(&call.name, arguments).await {
                Ok(target) => target.as_str().to_owned(),
                Err(CallTargetError::Target(failure)) => {
                    return Err(PermissionRequestFailedError::Target(failure));
                }
                Err(other) => return Err(PermissionRequestFailedError::Unavailable(other.to_string())),
            },
        };
        Ok(Some(Self {
            provider,
            identity: CallPermissionIdentity::of(judgement.registry, &call.name, arguments),
            target,
            workspace_root: judgement.command.workspace_root,
        }))
    }

    /// One reading's worth of what this call is about.
    const fn request<'call>(&'call self, call: &'call ToolCall) -> LiveAuthorityRequest<'call> {
        LiveAuthorityRequest {
            call,
            identity: &self.identity,
            workspace_root: self.workspace_root,
            target: self.target.as_str(),
        }
    }

    /// Takes the first reading, and settles the call when it is refused.
    async fn read(
        &self,
        seams: &StepDispatchSeams<'_, '_>,
        state: &mut StepDispatchState<'_, '_>,
        call: &ToolCall,
    ) -> Result<LiveAuthorityGate, StepDispatchError> {
        read_live_authority(
            LiveAuthoritySeams {
                statuses: state.statuses,
                suffix: state.suffix,
                batch: state.batch,
                recording: seams.recording,
            },
            self.provider,
            self.request(call),
        )
        .await
        .map_err(StepDispatchError::from)
    }
}

/// Asking the same decider again, under whatever authority is in force now.
///
/// This is that, over the seam the first asking used.
struct ReaskThroughPermission<'a, 'grant> {
    /// The decider the first asking went through.
    permission: &'grant dyn CallPermission,
    /// The call being asked about again.
    call: &'a ToolCall,
    /// The change it would make, and the file it is judged against.
    change: &'grant CallChange,
    /// The turn a reviewer would be shown it against.
    review: Option<ReviewTurnContext<'a>>,
}

#[async_trait(?Send)]
impl<'grant> RevalidationRequest<'grant> for ReaskThroughPermission<'_, 'grant> {
    async fn ask(
        &self,
        refreshed: &ResolvedLiveToolAuthority,
        authority: ToolExecutionAuthority<'grant>,
        approval: ExactApproval,
    ) -> Result<Option<PermissionOutcome<'grant>>, PermissionRequestFailedError> {
        let revalidation = LivePermissionRevalidation::Action {
            authority,
            human_approval: approval.provenance(),
        };
        self.permission
            .decide(
                self.call,
                self.change,
                Some(refreshed),
                Some(&revalidation),
                self.review,
            )
            .await
            .map(Some)
    }
}

/// What settling one call the step ran on its own came to.
enum SerialCall {
    /// The step goes on to whatever it asked for next.
    Next,
    /// A person stopped the turn during this call.
    Stopped,
    /// The call asked for the turn to end here, and this is what the model read.
    Finished(String),
}

/// Decides one call the step asked for, runs it, and writes it down.
///
/// The authority in force is then read for the action (`:5494`), and a call it refuses is
/// written down and never asked about. The reading is what the asking is judged under (`:5547`
/// and `:5551`), and after the answer comes back the reading is taken again and the answer
/// re-asked under it while the authority keeps moving (`:5729`).
///
/// A change to a file is decided about through its own hook, the way the
/// reference branches at `:5652`, and a change a person already refused this
/// turn is answered from what they said rather than asked about again
/// (`:5636`). A vision call the model made under a route that carries no images
/// settles those images whichever way it ends, on the refusal (`:5881`) and on
/// the run (`:6774`).
async fn dispatch_one_call(
    seams: &StepDispatchSeams<'_, '_>,
    state: &mut StepDispatchState<'_, '_>,
    model: &ModelId,
    preparation: Option<&Preparation>,
    call: &ToolCall,
) -> Result<SerialCall, StepDispatchError> {
    let cancel = seams.tools.preparation.cancel;
    let mut start = AuthoritativeStart::Withheld;
    if cancel.is_cancelled() {
        return stopped_serial_call(seams, state, start, call);
    }

    if let Some(preparer) = seams.tools.skill_preparer {
        let prepared = match prepare_skill_call(seams.registry, Some(preparer), call, None).await {
            Ok(prepared) => prepared,
            Err(SkillPrepareError::Cancelled) => {
                return stopped_serial_call(seams, state, start, call);
            }
        };
        if let Some(prepared) = prepared {
            match prepared {
                CallPreparation::Failure(output) => {
                    let execution = skill_preparation_failure(output);
                    settle_rejected_call(
                        state.rejecting(seams, start),
                        call,
                        &execution.model_output,
                        SequentialRejection::PermissionPreflightFailure,
                    )
                    .await?;
                    return Ok(SerialCall::Next);
                }
                CallPreparation::Selected(_) => {}
            }
        }
    }

    let prepared = match call_freshness(call, preparation, seams.tools.preparation).await {
        CallFreshness::Fresh(prepared) => prepared,
        CallFreshness::Stale => {
            append_unexecuted_result(
                state.suffix,
                state.batch,
                state.statuses,
                seams.recording,
                call,
                UnexecutedCall::ApplicableTargetsChanged,
            )?;
            return Ok(SerialCall::Next);
        }
        CallFreshness::Refused(failure) => {
            settle_rejected_call(
                state.rejecting(seams, start),
                call,
                &failure.to_string(),
                SequentialRejection::PermissionPreflightFailure,
            )
            .await?;
            return Ok(SerialCall::Next);
        }
    };

    let prepared = match prepared {
        Some(prepared) => {
            #[expect(
                clippy::expect_used,
                reason = "a prepared mutation was read from its JSON arguments, and JSON text is never empty"
            )]
            let input_bytes =
                std::num::NonZeroU64::new(call.arguments_json.len() as u64).expect("valid arguments are nonempty");
            #[expect(
                clippy::expect_used,
                reason = "the result budget is the default or a setting held to at least the configured minimum, never zero"
            )]
            let max_result_bytes = std::num::NonZeroU64::new(seams.tools.run.max_tool_result_bytes as u64)
                .expect("tool result budget is nonzero");
            let staged = match seams.registry.get(&call.name) {
                Some(tool) => {
                    tool.stage_file_mutation(
                        call,
                        seams.tools.preparation.judgement.context,
                        trogonai_harness_contracts::AdmittedToolInvocation {
                            turn_id: seams.turn,
                            input_bytes,
                            max_result_bytes,
                            deadline: None,
                        },
                    )
                    .await
                }
                None => Ok(None),
            };
            let prepared = staged.and_then(|retained| match retained {
                Some(retained) => prepared
                    .with_retained(retained)
                    .map(Box::new)
                    .map_err(|error| trogonai_harness_contracts::ToolError::Denied(error.to_string())),
                None => Ok(prepared),
            });
            match prepared {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    settle_rejected_call(
                        state.rejecting(seams, start),
                        call,
                        &error.to_string(),
                        SequentialRejection::PermissionPreflightFailure,
                    )
                    .await?;
                    return Ok(SerialCall::Next);
                }
            }
        }
        None => None,
    };
    let change = CallChange::of(prepared);
    let arguments = call_arguments(call);
    let subject = match CallSubject::of(seams, call, &arguments, change.prepared()).await {
        Ok(subject) => subject,
        Err(failure) => {
            // A target the model's own arguments made unreadable is the model's to fix, so it
            // reads why instead of losing the turn. Anything else is this host's fault.
            let target_class = match &failure {
                PermissionRequestFailedError::Target(error) => {
                    classify_permission_target(Err(error), seams.tools.scope.workspace_root)
                }
                _ => TargetClass::Unknown,
            };
            let trace = PermissionTrace {
                tracer: seams.tracer,
                trace_context: seams.trace_context,
                call,
                mode: seams.permission_mode,
                local_grant_count: seams.tools.run.session_grants.grants().len(),
                target_class,
            };
            let message = permission_error_message(&trace, failure)?;
            settle_rejected_call(
                state.rejecting(seams, start),
                call,
                &message,
                SequentialRejection::PermissionPreflightFailure,
            )
            .await?;
            return Ok(SerialCall::Next);
        }
    };
    let mut live = match &subject {
        None => None,
        Some(subject) => match subject.read(seams, state, call).await? {
            LiveAuthorityGate::Allowed(resolved) => Some(resolved),
            LiveAuthorityGate::Refused => return Ok(SerialCall::Next),
        },
    };

    if !defer_visible_lifecycle_until_after_permission(seams.registry, &call.name) {
        start = open_serial_row(seams, state, call)?;
    }

    let identity = change
        .prepared()
        .and_then(PreparedFileMutationCall::external_action_identity);
    let preserved = identity.and_then(|identity| state.denials.preserved_outcome(identity));
    // A reviewer is shown the call against the turn as it stands, which
    // already holds the assistant message that asked for it.
    let review = crate::review_turn::StepReviewTurn {
        root: seams.review_root,
        model,
        messages: state.suffix.messages(),
    }
    .for_call(call);
    let outcome = match preserved {
        Some(outcome) => outcome,
        None => {
            let decided = seams
                .tools
                .permission
                .decide(call, &change, live.as_deref(), None, review)
                .await;
            match decided {
                Ok(outcome) => outcome,
                Err(failure) if cancel.is_cancelled() => {
                    drop(failure);
                    return stopped_serial_call(seams, state, start, call);
                }
                Err(failure) => {
                    settle_undecided_call(seams.rows, state.statuses, start, call)?;
                    return Err(failure.into());
                }
            }
        }
    };
    if cancel.is_cancelled() {
        return stopped_serial_call(seams, state, start, call);
    }

    let (outcome, approval) = match &subject {
        None => {
            let approval = ExactApproval::of(outcome.human_approval());
            (outcome, approval)
        }
        Some(subject) => {
            let validated = live.as_deref().map_or(0, |resolved| resolved.authority.generation);
            let reask = ReaskThroughPermission {
                permission: seams.tools.permission,
                call,
                change: &change,
                review,
            };
            match revalidate_under_live_authority(
                seams.recording,
                Some(subject.provider),
                subject.request(call),
                &reask,
                outcome,
                validated,
                None,
            )
            .await?
            {
                Revalidated::Stopped => return stopped_serial_call(seams, state, start, call),
                Revalidated::Settled(settled) => {
                    let settled = *settled;
                    if let Some(refreshed) = settled.authority {
                        live = Some(refreshed);
                    }
                    (settled.outcome, settled.approval)
                }
            }
        }
    };
    if cancel.is_cancelled() {
        return stopped_serial_call(seams, state, start, call);
    }
    if let Some(identity) = identity {
        state.denials.remember_human_denial(identity, &outcome);
    }

    let (authority, said, mutation_approver) = match outcome {
        PermissionOutcome::Refused {
            tool_failure: Some(message),
            ..
        } => {
            settle_rejected_call(
                state.rejecting(seams, start),
                call,
                &message,
                SequentialRejection::PermissionPreflightFailure,
            )
            .await?;
            return Ok(SerialCall::Next);
        }
        PermissionOutcome::Refused {
            denial, feedback, rule, ..
        } => {
            settle_denied_call(
                DeniedCallSeams {
                    statuses: state.statuses,
                    suffix: state.suffix,
                    batch: state.batch,
                    recording: seams.recording,
                    feedback: seams.tools.surfaces.feedback,
                    start,
                    vision: state.images.as_mut().map(SettledVisionAttempts::borrowed),
                    identical_failure_escalation: state.identical_failure_escalation,
                },
                call,
                denial,
                rule,
                feedback.as_deref(),
            )
            .await?;
            return Ok(SerialCall::Next);
        }
        PermissionOutcome::Admitted {
            authority,
            feedback,
            human_approval,
            auto_review,
        } => {
            let approver = matches!(authority, ToolExecutionAuthority::FileMutation(_))
                .then(|| human_approval.mutation_approver(auto_review));
            (authority, feedback, approver)
        }
    };

    let shown = file_mutation_display_path(&authority).map(std::borrow::Cow::into_owned);
    start = open_row_for_allowed_call(seams.rows, state.statuses, start, call, &authority)?;
    let action = ActionAuthority::of(live.as_deref(), seams.permission_mode, seams.tools.run.session_grants);
    let execution_grants = ExecutionGrants::of(&action, &authority, approval.provenance());
    let messages: Vec<Message> = state.suffix.messages().to_vec();
    let lifecycle_id = ToolLifecycleId::new(seams.turn, call.id.clone());
    let mut execution = run_admitted_call(
        seams.tools.executor,
        cancel,
        seams.recording,
        ToolExecutionRequest {
            // The calls this one makes in turn are judged by the same approver,
            // under the live authority this call was admitted with.
            approver: Some(crate::tool_contracts::NestedCallApprover {
                permission: seams.tools.permission,
                authority: live.as_deref(),
            }),
            live_authority: live.as_ref().map(|resolved| resolved.authority.clone()),
            root_user_intent_context: seams.tools.run.root_user_intent,
            current_turn_messages: &messages,
            lifecycle_id: Some(lifecycle_id),
            advertised_mcp_bindings: seams.advertised_mcp_bindings,
            mutation_approver,
            ..ToolExecutionRequest::new(
                call.clone(),
                authority,
                execution_grants.grants(),
                seams.advertised_dynamic_names,
                seams.tools.run.max_tool_result_bytes,
            )
        },
    )
    .await;
    if execution.cancelled || cancel.is_cancelled() {
        // The call was dispatched, so it may already have taken effect.
        settle_stopped_call(
            seams.recording.rows,
            state.statuses,
            start,
            call,
            &DeniedStatusLabel::Unknown,
        )?;
        return Ok(SerialCall::Stopped);
    }
    state.selected_dynamic_tools.record(&execution);
    for refusal in &execution.script_refusals {
        state.validation_retry.observe_script_refusal(refusal);
    }
    if let Some(images) = state.images.as_mut() {
        append_authorized_vision_attempt_ids(images.settled, call, images.catalog);
    }

    let committed = CommittedFileRecording {
        rows: seams.rows,
        notices: seams.notices,
        publisher: seams.tools.surfaces.committed,
        deferred: seams.tools.surfaces.deferred,
        language: seams.tools.surfaces.language,
        tracer: seams.tracer,
        trace_context: seams.trace_context,
    };
    let settled = settle_executed_call(
        ExecutedStepSeams {
            statuses: state.statuses,
            suffix: state.suffix,
            batch: state.batch,
            recording: seams.recording,
            output: seams.output,
            capability: None,
            committed: &committed,
            identical_failure_escalation: state.identical_failure_escalation,
        },
        &ExecutedSurfaces {
            text: seams.tools.surfaces.text,
            diffs: seams.tools.surfaces.diffs,
            commands: seams.tools.surfaces.commands,
            interactive: seams.tools.surfaces.interactive,
            feedback: seams.tools.surfaces.feedback,
        },
        ExecutedCall {
            call,
            row_call: call,
            start,
            file_display_path: shown.as_deref(),
            lifecycle: None,
        },
        ExecutedFeedback {
            permission: said.as_deref(),
            widening: None,
        },
        None,
        &mut execution,
    )
    .await?;
    Ok(match settled {
        ExecutedSettlement::Continue => SerialCall::Next,
        ExecutedSettlement::FinishTurn(told) => SerialCall::Finished(told),
    })
}

/// Opens the row of a call nobody has been asked about yet.
fn open_serial_row(
    seams: &StepDispatchSeams<'_, '_>,
    state: &StepDispatchState<'_, '_>,
    call: &ToolCall,
) -> Result<AuthoritativeStart, LifecycleDeliveryFailedError> {
    let published = start_tool_visible_lifecycle(seams.rows, state.statuses.presentation_group(), call, None)?;
    Ok(if published {
        AuthoritativeStart::Published
    } else {
        AuthoritativeStart::Withheld
    })
}

/// Closes the one call a stop caught, and hands over what the person said.
///
/// The step has no run of queued calls to close behind it: a call the step runs
/// one at a time has nothing else already in flight.
fn stopped_serial_call(
    seams: &StepDispatchSeams<'_, '_>,
    state: &mut StepDispatchState<'_, '_>,
    start: AuthoritativeStart,
    call: &ToolCall,
) -> Result<SerialCall, StepDispatchError> {
    settle_stopped_step(
        StoppedStepSeams {
            statuses: state.statuses,
            suffix: state.suffix,
            batch: state.batch,
            recording: seams.recording,
            output: seams.output,
        },
        start,
        call,
        &[],
    )?;
    Ok(SerialCall::Stopped)
}

/// Runs one run of the step's leading read-only or subagent calls.
///
/// Answers the call a stop caught, when a person stopped the turn.
async fn run_group(
    seams: &StepDispatchSeams<'_, '_>,
    state: &mut StepDispatchState<'_, '_>,
    model: &ModelId,
    preparations: &crate::tool_preparation::PreparedCalls,
    from: usize,
    prepared: &[PreparedToolCall],
) -> Result<Option<Option<Box<ToolCall>>>, StepDispatchError> {
    let messages: Vec<Message> = state.suffix.messages().to_vec();
    let mut group = match admit_parallel_group(
        GroupAdmissionSeams {
            cancel: seams.tools.preparation.cancel,
            current_turn_messages: &messages,
            advertised_dynamic: seams.advertised_dynamic,
            validator: seams.tools.validator,
            availability: seams.tools.availability,
            statuses: state.statuses,
            rows: seams.rows,
            output: seams.output,
            tracer: seams.tracer,
            trace_context: seams.trace_context,
        },
        preparations,
        from,
        prepared,
    )
    .await?
    {
        AdmittedGroup::Stopped(call) => return Ok(Some(Some(call))),
        AdmittedGroup::Admitted(group) => group,
    };

    let ready = match dispatchable_group(
        GroupDispatchSeams {
            cancel: seams.tools.preparation.cancel,
            permission: seams.tools.permission,
            review: crate::review_turn::StepReviewTurn {
                root: seams.review_root,
                model,
                messages: &messages,
            },
            statuses: state.statuses,
            rows: seams.rows,
            output: seams.output,
            tracer: seams.tracer,
            trace_context: seams.trace_context,
            identical_failure_escalation: state.identical_failure_escalation,
            registry: seams.registry,
        },
        &mut group,
        preparations,
        from,
        prepared,
    )
    .await?
    {
        GroupDispatch::Stopped(call) => return Ok(Some(Some(call))),
        GroupDispatch::Ready(ready) => ready,
    };

    let classification_complete: Vec<bool> = ready.iter().map(|one| one.classification_complete).collect();
    let runner = ParallelGroupRunner {
        executor: seams.tools.executor,
        turn: seams.turn,
        root_user_intent_context: seams.tools.run.root_user_intent,
        current_turn_messages: &messages,
        session_grants: seams.tools.run.session_grants,
        advertised_dynamic_tool_names: seams.advertised_dynamic_names,
        advertised_mcp_bindings: seams.advertised_mcp_bindings,
        max_tool_result_bytes: seams.tools.run.max_tool_result_bytes,
        classification_complete: &classification_complete,
        telemetry: seams.recording.telemetry,
    };

    match run_admitted_group(
        GroupRunSeams {
            cancel: seams.tools.preparation.cancel,
            runner: &runner,
            statuses: state.statuses,
            suffix: state.suffix,
            batch: state.batch,
            recording: seams.recording,
            output: seams.output,
            selected_dynamic_tools: state.selected_dynamic_tools,
        },
        &group,
        prepared,
        &ready,
    )
    .await?
    {
        GroupRun::Stopped(call) => Ok(Some(call)),
        GroupRun::Ran => Ok(None),
    }
}

#[cfg(test)]
pub(crate) mod tests;
