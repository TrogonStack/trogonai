//! Running one tool call the model asked for.

use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_contracts::{AdmittedToolInvocation, ToolContext, ToolObservations, TurnEnding};
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_mcp::runtime::{
    Access, DynamicToolAdmission, DynamicToolCaller, DynamicToolDirectory, ValidationResult,
};
use trogonai_harness_mcp::{Progress, ProgressSink};
use trogonai_harness_text::clipped_label;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_tooling::dispatch::{DispatchOutcome, Dispatcher};
use trogonai_harness_tooling::mcp_features::is_input_required_failure;
use trogonai_harness_tooling::mcp_registry::{DynamicMcpTool, Resolution, resolve, unsupported_tool_message};
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_tooling::{ToolCallOutcome, TracedToolCall};
use trogonai_harness_types::script_tool::is_script_tool;
use trogonai_harness_types::{Message, ToolCall, ToolLifecycleId, ToolStatus};

use crate::file_mutation_execution;
use crate::interrupted_repeat::{changes_account_of, interrupted_runs_of, operation_of};
use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::{ToolCallValidation, ToolInquiryFailedError};
use crate::tool_contracts::{SelectedDynamicTool, ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus};

use crate::constants::{
    INVALID_COMMAND_AUTHORITY, INVALID_MUTATION_AUTHORITY, LIVE_AUTHORITY_UNAVAILABLE, MAX_MCP_PROGRESS_WIDTH,
};

/// Where a finished tool call is written down.
///
/// A session's `/trace` is the session's, so the place it is kept is handed in: two sessions in
/// one process each report what they did, rather than sharing one ring nobody owns.
pub trait ToolCallJournal: Send + Sync {
    /// Records one finished call.
    fn record(&self, call: TracedToolCall);
}

/// Where a running MCP call's progress is shown.
///
/// It only ever uses the second when there is no status row, and the text it publishes is the
/// same either way, so this is one seam that takes the row when there is one.
pub trait McpProgressSurface: Send + Sync {
    /// Shows one line of progress against the call it belongs to.
    fn show(&self, lifecycle: Option<&ToolLifecycleId>, text: &str);
}

/// What a progress report from an MCP server reads as.
///
/// A server that said something is quoted; one that only counted is counted for.
#[must_use]
pub fn mcp_progress_label(progress: &Progress) -> String {
    match (progress.message.as_deref(), progress.total) {
        (Some(message), _) => clipped_label(message, MAX_MCP_PROGRESS_WIDTH).into_owned(),
        (None, Some(total)) => format!("MCP progress {:.2}/{total:.2}", progress.progress),
        (None, None) => format!("MCP progress {:.2}", progress.progress),
    }
}

/// Puts an MCP server's progress reports in front of whoever is watching.
pub struct McpProgressPublisher<'a> {
    surface: &'a dyn McpProgressSurface,
    lifecycle: Option<ToolLifecycleId>,
}

impl<'a> McpProgressPublisher<'a> {
    /// Publishes to `surface`, against the status row `lifecycle`.
    #[must_use]
    pub const fn new(surface: &'a dyn McpProgressSurface, lifecycle: Option<ToolLifecycleId>) -> Self {
        Self { surface, lifecycle }
    }
}

impl ProgressSink for McpProgressPublisher<'_> {
    fn report(&self, update: &Progress) {
        self.surface.show(self.lifecycle.as_ref(), &mcp_progress_label(update));
    }
}

/// What a file change is carried out against.
///
/// Held apart from the rest of the machine because a host with no filesystem
/// still runs tools: `None` is not a degraded mutation path, it is a machine
/// that has no file-changing tools to reach it.
pub struct FileMutationMachine<'a> {
    /// The handles, entropy and clock a commit is made with.
    pub environment: ApplyEnvironment<'a>,
    /// Where the commit is traced.
    pub tracer: &'a Tracer,
}

/// Everything one tool call is run against.
#[derive(Clone, Copy)]
pub struct ToolMachine<'a> {
    /// The tools this session registered, under the gate that admits them.
    pub dispatcher: &'a Dispatcher,
    /// What one call is run against.
    pub context: &'a ToolContext,
    /// What times the call, for what is written down about it.
    pub clock: &'a dyn Clock,
    /// What runs a dynamic MCP tool, when the session has an MCP runtime.
    pub dynamic_tools: Option<&'a Arc<dyn DynamicToolCaller>>,
    /// What decides whether a dynamic MCP tool call is admitted, when the session has an MCP
    /// runtime to ask.
    pub admission: Option<&'a dyn DynamicToolAdmission>,
    /// What reads the MCP tool catalogue as data for a code-mode program, when
    /// the host offers that.
    ///
    /// Separate from `admission` because it answers what tools exist rather
    /// than whether one call may run, and from the meta-tools' catalogue
    /// because nothing it reads is selected for the model.
    pub directory: Option<&'a dyn DynamicToolDirectory>,
    /// Who decides whether a call a running tool makes in turn may run, when
    /// the turn has someone to ask; see [`crate::tool_contracts::NestedCallApprover`].
    pub approver: Option<crate::tool_contracts::NestedCallApprover<'a>>,
    /// What a file change is carried out against, when the host has one.
    pub mutations: Option<&'a FileMutationMachine<'a>>,
    /// Where a finished call is written down, when anywhere.
    pub journal: Option<&'a dyn ToolCallJournal>,
    /// Where a code-mode program's run is recorded so a rerun of its call
    /// replays it, when the session keeps a durable journal.
    pub script_replay: Option<&'a dyn crate::script_run::ScriptReplayJournal>,
    /// Where the number of the turn these calls run in came from.
    ///
    /// Whoever numbers the turn says it, and it is not worked out from what else the session
    /// keeps: see [`Self::restart_nonce`].
    pub turn_source: trogonai_harness_types::TurnSource,
    /// The child these calls belong to, when the machine is a subagent's.
    ///
    /// It travels with the machine here instead, because a [`ToolContext`] is shared by parent
    /// and child alike and carries no lifecycle scope to read.
    pub subagent: Option<ChildCalls<'a>>,
}

/// Which subagent child a machine's calls belong to.
#[derive(Clone, Copy, Debug)]
pub struct ChildCalls<'a> {
    /// The child's ordinal in this process.
    ///
    /// The same ordinal is on the child's [`trogonai_harness_contracts::Scope`], so a call in a
    /// `/trace` report and the child's hook firings in the trace log name the same `N`.
    pub ordinal: NonZeroU64,
    /// The child's own session, when the turn names its child.
    ///
    /// It goes into a dynamic MCP call's idempotency key: see
    /// [`trogonai_harness_tooling::mcp_registry::DynamicMcpTool::in_child`].
    pub session: Option<&'a trogonai_harness_types::SessionId>,
}

impl ToolMachine<'_> {
    /// What keeps an MCP call's idempotency key from repeating after a restart, when the turn
    /// it runs in is numbered by this process alone.
    ///
    /// A journaled turn keeps its turn and call ids across a restart, so a recovery's rerun
    /// must keep its key and gets none. A turn numbered by a counter that starts over with the
    /// process can repeat a turn id and call id, so the run goes into the key.
    pub(crate) fn restart_nonce(&self) -> Option<trogonai_harness_tooling::mcp_registry::RestartNonce> {
        match self.turn_source {
            trogonai_harness_types::TurnSource::Process => Some(
                trogonai_harness_tooling::mcp_registry::RestartNonce::of_process(self.clock),
            ),
            trogonai_harness_types::TurnSource::Durable => None,
        }
    }

    /// Scopes a dynamic MCP call's idempotency key to `turn`, the child the machine runs for,
    /// if any, and this process when the turn number does not outlive it.
    ///
    /// Every place that dispatches a dynamic MCP call goes through here, so none can leave the
    /// child out and share keys with its parent or a sibling turn.
    pub(crate) fn scope_mcp_call(
        &self,
        tool: trogonai_harness_tooling::mcp_registry::DynamicMcpTool,
        turn: Option<trogonai_harness_types::TurnId>,
    ) -> trogonai_harness_tooling::mcp_registry::DynamicMcpTool {
        tool.in_turn(turn)
            .in_child(self.subagent.and_then(|child| child.session).cloned())
            .across_restarts(self.restart_nonce())
    }
}

/// What the model is told about a call that names something registered here.
///
/// A dynamic MCP tool the model selected is checked against `machine.admission`, the same
/// [`trogonai_harness_mcp::runtime::DynamicToolAdmission`] a session's MCP runtime hands the
/// caller that built [`ToolMachine`].
///
/// A legacy machine with no `admission` follows its advertised-name fallback.
/// Child tools additionally require their original captured MCP authority.
///
/// # Errors
pub async fn validate_tool_call(
    machine: &ToolMachine<'_>,
    advertised_dynamic_tool_names: &[String],
    call: &ToolCall,
) -> Result<ToolCallValidation, ToolInquiryFailedError> {
    validate_tool_call_with_access(machine, advertised_dynamic_tool_names, call, Access::Unrestricted).await
}

/// Validates a tool against explicitly scoped MCP authority.
///
/// # Errors
///
/// Returns an inquiry failure if the live runtime cannot be read.
pub async fn validate_tool_call_with_access(
    machine: &ToolMachine<'_>,
    advertised_dynamic_tool_names: &[String],
    call: &ToolCall,
    access: Access<'_>,
) -> Result<ToolCallValidation, ToolInquiryFailedError> {
    let arguments = match serde_json::from_str::<serde_json::Value>(&call.arguments_json) {
        Ok(value) => value,
        Err(error) => {
            return Ok(ToolCallValidation::Failure(format!(
                "arguments were not valid JSON: {error}"
            )));
        }
    };
    if let Some(tool) = machine.dispatcher.registry().get(&call.name) {
        return Ok(match tool.validate(&arguments) {
            Ok(()) => ToolCallValidation::Valid,
            Err(reason) => ToolCallValidation::Failure(reason),
        });
    }
    let Some(admission) = machine.admission else {
        // Callers without admission retain the legacy advertised-name behavior.
        return Ok(match resolve_dynamic(machine, advertised_dynamic_tool_names, call) {
            Resolution::Registered(_) => ToolCallValidation::Valid,
            Resolution::NotSelected | Resolution::Unsupported => ToolCallValidation::NotRegistered,
        });
    };
    match admission
        .validate(call.name.as_str(), &call.arguments_json, access)
        .await
    {
        Ok(ValidationResult::Valid) => Ok(ToolCallValidation::Valid),
        Ok(ValidationResult::Invalid(reason)) => Ok(ToolCallValidation::Failure(reason)),
        Ok(ValidationResult::NotAvailable) => Ok(ToolCallValidation::NotRegistered),
        Err(error) => Err(ToolInquiryFailedError::new(error.to_string())),
    }
}

/// Why a call cannot run on this host right now, when it cannot.
///
/// A name nothing is registered under is not unavailable: it is answered by the prelude, which
/// can tell an unselected dynamic tool from one that does not exist.
#[must_use]
pub fn tool_availability(machine: &ToolMachine<'_>, call: &ToolCall) -> Option<String> {
    let tool = machine.dispatcher.registry().get(&call.name)?;
    (!tool.is_available(&machine.context.host)).then(|| tool.unavailable_reason(&machine.context.host))
}

/// What a name the model called turned out to be.
enum DispatchPrelude {
    /// Nothing ran, and this is what the model is told.
    Completed(Box<ToolExecutionResult>),
    /// A tool this session registered.
    RegisteredStatic,
    /// A dynamic MCP tool the model selected for this step.
    RegisteredDynamic(Box<DynamicMcpTool>),
}

fn resolve_dynamic(machine: &ToolMachine<'_>, advertised_dynamic_tool_names: &[String], call: &ToolCall) -> Resolution {
    let advertised: Vec<&str> = advertised_dynamic_tool_names.iter().map(String::as_str).collect();
    resolve(&advertised, machine.dynamic_tools, call.name.as_str())
}

/// Decides what, if anything, is going to run.
fn resolve_dispatch_prelude(
    machine: &ToolMachine<'_>,
    advertised_dynamic_tool_names: &[String],
    call: &ToolCall,
    classification_complete: bool,
) -> DispatchPrelude {
    if !classification_complete && let Some(reason) = tool_availability(machine, call) {
        return DispatchPrelude::Completed(Box::new(ToolExecutionResult::failure(reason)));
    }
    if machine.dispatcher.registry().get(&call.name).is_some() {
        return DispatchPrelude::RegisteredStatic;
    }
    match resolve_dynamic(machine, advertised_dynamic_tool_names, call) {
        Resolution::Registered(tool) => DispatchPrelude::RegisteredDynamic(tool),
        Resolution::NotSelected => DispatchPrelude::Completed(Box::new(ToolExecutionResult::failure(
            trogonai_harness_mcp::runtime::not_selected_output(call.name.as_str()),
        ))),
        Resolution::Unsupported => DispatchPrelude::Completed(Box::new(ToolExecutionResult::failure(
            unsupported_tool_message(call.name.as_str()),
        ))),
    }
}

/// What one dispatched call produced, as the turn reads it.
///
/// They are one function because they were never two decisions: everything a call reported is
/// read in one place, out of the one value the call reported it in.
fn execution_result_from_dispatch(outcome: DispatchOutcome) -> ToolExecutionResult {
    let DispatchOutcome {
        status,
        content,
        durable_text,
        images,
        output_fragments,
        memory,
        status_detail,
        observations,
        // Already copied into `memory`, which is where the turn reads them.
        touched_paths: _,
    } = outcome;
    let mut result = ToolExecutionResult {
        status: match status {
            ToolStatus::Success => ToolExecutionStatus::Success,
            _ => ToolExecutionStatus::Failure,
        },
        cancelled: matches!(status, ToolStatus::Cancelled),
        denied: matches!(status, ToolStatus::Denied),
        images,
        durable_text,
        output_fragments,
        tool_result_memory: Some(memory),
        status_detail,
        ..ToolExecutionResult::success(content)
    };

    let mut ends_the_turn = false;
    if let Some(observations) = observations {
        // No `..`: a report added to `ToolObservations` must be read here.
        let ToolObservations {
            usage,
            web_search,
            web_fetch,
            selected_dynamic_tool,
            context_notices,
            turn_ending,
            command_result_json,
            command_run,
            network_calls,
            model_content_kind,
            skill,
        } = *observations;
        result.command_result_json = command_result_json;
        result.command_run = command_run;
        result.inner_usage = usage;
        result.web_search_completion = web_search;
        result.web_fetch_completion = web_fetch;
        result.network_calls = network_calls;
        result.model_content_kind = model_content_kind;
        result.skill = skill;
        result.selected_dynamic_tool = selected_dynamic_tool.map(|selected| SelectedDynamicTool {
            name: selected.name.as_str().to_owned(),
            schema_json: selected.schema_json,
            mcp_binding: selected.binding,
        });
        result.context_notices = context_notices;
        ends_the_turn = turn_ending == Some(TurnEnding::McpInputRequired);
    }

    if ends_the_turn
        || (result.status == ToolExecutionStatus::Failure && is_input_required_failure(&result.model_output))
    {
        result.finish_turn = true;
        result.status_detail = Some(TurnEnding::McpInputRequired.detail().to_owned());
    }
    result
}

/// Runs one call against a set of tools and reports what it produced.
///
/// Here a tool holds what runs it, so there is nothing to hang and nothing to call back into.
async fn run_registered_tool(
    dispatcher: &Dispatcher,
    context: &ToolContext,
    call: &ToolCall,
    invocation: Option<AdmittedToolInvocation>,
) -> ToolExecutionResult {
    execution_result_from_dispatch(dispatcher.dispatch_with_invocation(call, context, invocation).await)
}

/// Runs a dynamic MCP tool under `access`: the scoped tool when access is
/// restricted, and otherwise a registry of one under the same dispatcher, so
/// the gate and output ceiling are the ones every other call meets.
///
/// `None` when the registry of one cannot be built.
pub(crate) async fn dispatch_dynamic(
    dispatcher: &Dispatcher,
    call: &ToolCall,
    context: &ToolContext,
    tool: DynamicMcpTool,
    access: Access<'_>,
    invocation: Option<AdmittedToolInvocation>,
) -> Option<DispatchOutcome> {
    if !matches!(access, Access::Unrestricted) {
        return Some(
            dispatcher
                .dispatch_tool_with_invocation(call, context, &tool.with_access(access), invocation)
                .await,
        );
    }
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Ruling 14: DynamicToolCaller is shared single-threaded through this Arc for the existing API"
    )]
    let registry = Registry::new().with(Arc::new(tool)).ok()?;
    Some(
        dispatcher
            .for_registry(registry)
            .dispatch_with_invocation(call, context, invocation)
            .await,
    )
}

/// Resolves the name and runs whatever it named.
#[expect(
    clippy::too_many_arguments,
    reason = "dispatch preserves the admitted command, invocation, and scoped MCP authority together"
)]
async fn execute_resolved_call(
    machine: &ToolMachine<'_>,
    advertised_dynamic_tool_names: &[String],
    call: &ToolCall,
    current_turn_messages: &[Message],
    classification_complete: bool,
    command_authority: Option<&trogonai_harness_tooling::command_admission::CommandExecutionAuthority>,
    invocation: Option<AdmittedToolInvocation>,
    access: Access<'_>,
    scoped_tool: Option<&dyn trogonai_harness_contracts::Tool>,
) -> ToolExecutionResult {
    // The turn goes into the MCP idempotency key: the call id alone repeats across turns.
    let turn = invocation.map(|invocation| invocation.turn_id);
    // Turns numbered by this process cannot rebuild an earlier run's key, so there is
    // nothing for a repeat to reuse.
    let operation = || {
        matches!(machine.turn_source, trogonai_harness_types::TurnSource::Durable)
            .then(|| operation_of(current_turn_messages, call))
    };
    match resolve_dispatch_prelude(machine, advertised_dynamic_tool_names, call, classification_complete) {
        DispatchPrelude::Completed(result) => *result,
        DispatchPrelude::RegisteredStatic => match command_authority {
            Some(authority) => {
                let Some(tool) = machine
                    .dispatcher
                    .registry()
                    .get(&call.name)
                    .and_then(|tool| tool.with_execution_authority(authority))
                else {
                    return ToolExecutionResult::failure(INVALID_COMMAND_AUTHORITY.to_owned());
                };
                let Ok(registry) = Registry::new().with(tool) else {
                    return ToolExecutionResult::failure(unsupported_tool_message(call.name.as_str()));
                };
                let dispatcher = machine.dispatcher.for_registry(registry);
                run_registered_tool(&dispatcher, machine.context, call, invocation).await
            }
            None => {
                if is_script_tool(call.name.as_str())
                    && let Some(registered) = machine.dispatcher.registry().get(&call.name)
                {
                    // A change is not a key a server can recognise, so whether this call repeats
                    // one matters however the turn is numbered.
                    let script = crate::script_run::ScriptRunTool::new(registered.as_ref(), machine, access)
                        .admitted_as(invocation)
                        .for_operation(operation())
                        .repeating(
                            interrupted_runs_of(current_turn_messages, call),
                            changes_account_of(current_turn_messages, call),
                        );
                    let mut result = execution_result_from_dispatch(
                        machine
                            .dispatcher
                            .dispatch_tool_with_invocation(call, machine.context, &script, invocation)
                            .await,
                    );
                    let aftermath = script.into_aftermath(&result.model_output);
                    result.script_refusals = aftermath.refusals;
                    result.script_changes = aftermath.changes;
                    if let Some(untold) = aftermath.untold {
                        result.model_output.push_str(&untold);
                    }
                    return result;
                }
                if let Some(tool) = scoped_tool {
                    return execution_result_from_dispatch(
                        machine
                            .dispatcher
                            .dispatch_tool_with_invocation(call, machine.context, tool, invocation)
                            .await,
                    );
                }
                run_registered_tool(machine.dispatcher, machine.context, call, invocation).await
            }
        },
        DispatchPrelude::RegisteredDynamic(tool) => {
            let tool = machine.scope_mcp_call(*tool, turn).for_operation(operation());
            match dispatch_dynamic(machine.dispatcher, call, machine.context, tool, access, invocation).await {
                Some(outcome) => execution_result_from_dispatch(outcome),
                None => ToolExecutionResult::failure(unsupported_tool_message(call.name.as_str())),
            }
        }
    }
}

/// Runs one call that was already admitted, on the authority it was admitted
/// under.
///
/// What is left is the check that the authority still covers this call at all, and the set of
/// dynamic tools it covers.
///
/// # Errors
///
/// Returns [`ToolRunError`] when the call produced no result at all: the
/// authority no longer covers it, the machine cannot carry out the change it
/// asks for, or the change could not be attempted.
pub async fn execute_authorized(
    machine: &ToolMachine<'_>,
    request: ToolExecutionRequest<'_>,
) -> Result<ToolExecutionResult, ToolRunError> {
    execute_authorized_with_access(machine, request, Access::Unrestricted).await
}

/// Executes a call with explicit MCP authority at the runtime precommit boundary.
///
/// # Errors
///
/// Returns the same failures as [`execute_authorized`].
pub async fn execute_authorized_with_access(
    machine: &ToolMachine<'_>,
    request: ToolExecutionRequest<'_>,
    access: Access<'_>,
) -> Result<ToolExecutionResult, ToolRunError> {
    execute_authorized_with_tool(machine, request, access, None).await
}

/// Runs a scoped borrowed tool through the existing invocation and journal boundaries.
///
/// # Errors
/// Returns the same failures as [`execute_authorized`].
pub async fn execute_authorized_with_tool(
    machine: &ToolMachine<'_>,
    mut request: ToolExecutionRequest<'_>,
    access: Access<'_>,
    scoped_tool: Option<&dyn trogonai_harness_contracts::Tool>,
) -> Result<ToolExecutionResult, ToolRunError> {
    let name = request.call.name.as_str();
    let advertised = match &request.live_authority {
        Some(authority) => {
            if !authority.tools.iter().any(|tool| tool == name)
                && !authority.integrations.iter().any(|tool| tool == name)
            {
                return Err(ToolRunError::Failed(LIVE_AUTHORITY_UNAVAILABLE.to_owned()));
            }
            authority.integrations.clone()
        }
        None => request.advertised_dynamic_tool_names.to_vec(),
    };

    let started_at = machine.clock.now();
    let started = machine.clock.elapsed();
    let outcome = run_request(machine, &mut request, &advertised, access, scoped_tool).await;
    let duration = machine.clock.elapsed().saturating_sub(started);

    match outcome {
        Err(error) => {
            journal(machine, &request, started_at, duration, false, "");
            Err(match error {
                ToolRunError::CancelledBeforeExecution => ToolRunError::Cancelled,
                other => other,
            })
        }
        Ok(result) => {
            let succeeded = result.status == ToolExecutionStatus::Success;
            journal(machine, &request, started_at, duration, succeeded, &result.model_output);
            Ok(result)
        }
    }
}

/// The registered tool's change committed through the lease it was prepared under.
///
/// It speaks for the tool it stands in for, declaration included, so the gate
/// judges the commit as the change that tool declares rather than by its name.
struct RetainedMutationTool<'a> {
    tool: &'a dyn trogonai_harness_contracts::Tool,
    retained: trogonai_harness_contracts::RetainedMutation,
    approver: trogonai_harness_contracts::MutationApprover,
}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for RetainedMutationTool<'_> {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        self.tool.spec()
    }
    fn file_mutation(&self) -> Option<&dyn trogonai_harness_contracts::FileMutationTool> {
        self.tool.file_mutation()
    }
    fn declared_file_change(&self) -> Option<trogonai_harness_contracts::FileChangeKind> {
        self.tool.declared_file_change()
    }
    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        Err(trogonai_harness_contracts::ToolError::Denied(
            "retained mutation requires admitted invocation".into(),
        ))
    }
    async fn call_admitted(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        invocation: AdmittedToolInvocation,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        let expected: serde_json::Value = serde_json::from_str(&self.retained.0.call().arguments_json)
            .map_err(|e| trogonai_harness_contracts::ToolError::Failed(e.to_string()))?;
        if context.call_id != self.retained.0.call().id
            || arguments != expected
            || &context.session_id != self.retained.0.session_id()
            || invocation != self.retained.0.invocation()
        {
            return Err(trogonai_harness_contracts::ToolError::Denied(
                "retained mutation call changed after admission".into(),
            ));
        }
        self.retained.0.commit(&self.approver, &context.cancel).await
    }
}

/// Runs one admitted call down whichever of the two paths it belongs on.
async fn run_request(
    machine: &ToolMachine<'_>,
    request: &mut ToolExecutionRequest<'_>,
    advertised: &[String],
    access: Access<'_>,
    scoped_tool: Option<&dyn trogonai_harness_contracts::Tool>,
) -> Result<ToolExecutionResult, ToolRunError> {
    let registered_tool = machine.dispatcher.registry().get(&request.call.name);
    let declares_file_mutation = registered_tool
        .as_ref()
        .is_some_and(|tool| tool.file_mutation().is_some());
    if matches!(request.authority, ToolExecutionAuthority::FileMutation(_)) && !declares_file_mutation {
        return Err(ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.into()));
    }
    let retained_tool = match &request.authority {
        ToolExecutionAuthority::FileMutation(authorization) => authorization
            .retained()
            .is_some()
            .then(|| {
                // A lease that no longer matches the call is refused, not
                // dropped onto the native path.
                let retained = authorization
                    .retained_for(&request.call)
                    .ok_or_else(|| ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.into()))?;
                // The host commits on the approval's say-so, so a change that
                // reached here without one recorded is refused rather than
                // credited to anyone.
                let approver = request
                    .mutation_approver
                    .take()
                    .ok_or_else(|| ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.into()))?;
                Ok(RetainedMutationTool {
                    tool: registered_tool
                        .map(|tool| &**tool)
                        .ok_or_else(|| ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.into()))?,
                    retained: retained.clone(),
                    approver,
                })
            })
            .transpose()?,
        _ => None,
    };
    let scoped_tool = retained_tool
        .as_ref()
        .map(|tool| tool as &dyn trogonai_harness_contracts::Tool)
        .or(scoped_tool);
    let changes_a_file = declares_file_mutation
        && registered_tool
            .as_ref()
            .is_some_and(|tool| tool.host_execution_policy().is_none());

    let Some(mutations) = machine.mutations.filter(|_| changes_a_file) else {
        if changes_a_file {
            return Err(ToolRunError::Failed(
                "native file mutation commit environment is unavailable".to_owned(),
            ));
        }
        let invocation = request.lifecycle_id.as_ref().and_then(|lifecycle| {
            let input_bytes =
                std::num::NonZeroU64::new(u64::try_from(request.call.arguments_json.len()).unwrap_or(u64::MAX));
            let max_result_bytes =
                std::num::NonZeroU64::new(u64::try_from(request.max_tool_result_bytes).unwrap_or(u64::MAX));
            match (lifecycle.call == request.call.id, input_bytes, max_result_bytes) {
                (true, Some(input_bytes), Some(max_result_bytes)) => Some(AdmittedToolInvocation {
                    turn_id: lifecycle.turn,
                    input_bytes,
                    max_result_bytes,
                    deadline: None,
                }),
                _ => None,
            }
        });
        let command_authority = match &request.authority {
            ToolExecutionAuthority::RunCommand(authority) => Some(authority),
            ToolExecutionAuthority::Ordinary
            | ToolExecutionAuthority::FileMutation(_)
            | ToolExecutionAuthority::VisionPaths(_)
            | ToolExecutionAuthority::ScopedRead(_) => None,
        };
        let read_tool = match &request.authority {
            ToolExecutionAuthority::ScopedRead(authority) => Some(
                machine
                    .dispatcher
                    .registry()
                    .get(&request.call.name)
                    .and_then(|tool| tool.with_execution_authority(authority))
                    .ok_or_else(|| {
                        ToolRunError::Failed("this tool cannot consume the admitted read scope".to_owned())
                    })?,
            ),
            _ => None,
        };
        let scoped_tool = read_tool.as_deref().or(scoped_tool);
        let result = execute_resolved_call(
            machine,
            advertised,
            &request.call,
            request.current_turn_messages,
            request.classification_complete,
            command_authority,
            invocation,
            access,
            scoped_tool,
        )
        .await;
        return Ok(match (&retained_tool, &request.authority) {
            (Some(retained), ToolExecutionAuthority::FileMutation(authorization)) => {
                file_mutation_execution::report_retained(
                    result,
                    retained.retained.0.as_ref(),
                    authorization.input().operation(),
                    authorization.policy_targets(),
                    trogonai_harness_types::UnixMillis::from_system_time(machine.clock.now())
                        .unwrap_or_else(|| trogonai_harness_types::UnixMillis::new(0)),
                    request.lifecycle_id.clone(),
                )
            }
            _ => result,
        });
    };

    if !matches!(request.authority, ToolExecutionAuthority::FileMutation(_)) {
        return Err(ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.to_owned()));
    }
    let taken = std::mem::replace(&mut request.authority, ToolExecutionAuthority::Ordinary);
    let ToolExecutionAuthority::FileMutation(authorization) = taken else {
        return Err(ToolRunError::Failed(INVALID_MUTATION_AUTHORITY.to_owned()));
    };
    file_mutation_execution::execute(
        &mutations.environment,
        mutations.tracer,
        &request.call,
        *authorization,
        request.lifecycle_id.clone(),
    )
    .await
    .map_err(|error| ToolRunError::Failed(error.to_string()))
}

/// Writes down what one finished call did.
fn journal(
    machine: &ToolMachine<'_>,
    request: &ToolExecutionRequest<'_>,
    started_at: std::time::SystemTime,
    duration: std::time::Duration,
    succeeded: bool,
    model_output: &str,
) {
    let Some(journal) = machine.journal else {
        return;
    };
    let record = TracedToolCall::finished(
        request.call.id.clone(),
        &request.call.name,
        started_at,
        duration,
        ToolCallOutcome::from_ok(succeeded),
        &request.call.arguments_json,
        model_output,
    );
    journal.record(match machine.subagent {
        Some(subagent) => record.by(subagent.ordinal),
        None => record,
    });
}

/// Runs one call on the ordinary authority, with nothing carried over.
///
/// # Errors
///
/// Returns [`ToolRunError`] for the reasons [`execute_authorized`] does.
pub async fn execute_tool_call(
    machine: &ToolMachine<'_>,
    advertised_dynamic_tool_names: &[String],
    session_grants: &trogonai_harness_permissions::SessionGrants,
    call: ToolCall,
    max_tool_result_bytes: usize,
) -> Result<ToolExecutionResult, ToolRunError> {
    execute_authorized(
        machine,
        ToolExecutionRequest::new(
            call,
            ToolExecutionAuthority::Ordinary,
            session_grants,
            advertised_dynamic_tool_names,
            max_tool_result_bytes,
        ),
    )
    .await
}

#[cfg(test)]
mod tests;
