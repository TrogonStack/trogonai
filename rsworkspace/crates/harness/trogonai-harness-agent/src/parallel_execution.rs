//! Running the leading group of read-only calls at once.
//!
//! Order is preserved whatever the calls do. The results are matched back to
//! the calls by position, so a fast call finishing first does not move ahead of
//! a slow one in what the model is shown.

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::{HostToolConcurrency, HostToolEffect, ToolConcurrencyCapacity};
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::tokens::ToolUsage;
use trogonai_harness_types::{McpToolBinding, ToolActivityKind, ToolCall, ToolCallId, ToolName};

use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{ToolLifecycleId, TurnId};

use crate::runtime_deps::ToolExecutor;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;

use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};

use crate::constants::UNSUPPORTED_SIDE_EFFECT;

/// Why a call in a parallel group did not produce a result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolRunError {
    /// The call was stopped rather than finished.
    #[error("Cancelled")]
    Cancelled,
    /// The turn was stopped before the call ever started running.
    ///
    /// Only a broader sandbox retry ever sees this: everywhere else the runtime
    /// reports it as an ordinary cancellation, because whether a call that never
    /// ran was stopped early or late makes no difference to anything but a retry
    /// deciding whether its second attempt happened.
    #[error("CancelledBeforeExecution")]
    CancelledBeforeExecution,
    /// It failed, under the name the runner reports it by.
    #[error("{0}")]
    Failed(String),
}

impl ToolRunError {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::CancelledBeforeExecution => "CancelledBeforeExecution",
            Self::Failed(name) => name,
        }
    }
}

/// Whatever runs one call of a parallel group.
#[async_trait(?Send)]
pub trait ParallelToolRunner {
    /// Runs the call at `index` of the group.
    ///
    /// # Errors
    ///
    /// Returns [`ToolRunError`] when the call could not produce a result at
    /// all, which the group turns into a failed result rather than a hole.
    async fn execute(&self, call: &ToolCall, index: usize) -> Result<ToolExecutionResult, ToolRunError>;

    /// What the model is told about a call that could not run.
    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String;
}

/// What one call of a parallel group produced.
#[derive(Debug)]
pub struct ParallelToolResult {
    /// The call this answers.
    pub call_id: ToolCallId,
    /// The tool that ran.
    pub tool_name: ToolName,
    /// What it produced.
    pub execution: ToolExecutionResult,
}

/// How one call of a parallel group ended.
#[derive(Debug)]
pub enum ParallelToolAttempt {
    /// It ran, whether it succeeded or not.
    Completed(Box<ParallelToolResult>),
    /// It was stopped rather than finished.
    Cancelled {
        /// Whether it had been dispatched, so it may already have taken effect.
        dispatched: bool,
    },
}

impl ParallelToolAttempt {
    /// Whether the call was stopped rather than finished, before or after it started.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled { .. })
    }

    /// What the call produced, for a call that ran.
    #[must_use]
    pub fn completed(&self) -> Option<&ParallelToolResult> {
        match self {
            Self::Completed(result) => Some(result.as_ref()),
            Self::Cancelled { .. } => None,
        }
    }
}

/// How a whole group went.
#[derive(Debug)]
pub struct ParallelRun {
    attempts: Vec<ParallelToolAttempt>,
    first_cancelled_index: Option<usize>,
}

impl ParallelRun {
    /// One attempt per call, in the order the calls were asked for.
    #[must_use]
    pub fn attempts(&self) -> &[ParallelToolAttempt] {
        &self.attempts
    }

    /// The first call the stop caught, which is the one the turn reports as
    /// having been in flight.
    ///
    /// [`None`] when nothing was stopped, including when a stop was asked for
    /// after every call had already finished: a group that ran to the end has
    /// no interrupted call to name.
    #[must_use]
    pub const fn first_cancelled_index(&self) -> Option<usize> {
        self.first_cancelled_index
    }

    fn from_attempts(attempts: Vec<ParallelToolAttempt>) -> Self {
        let first_cancelled_index = attempts.iter().position(ParallelToolAttempt::is_cancelled);
        Self {
            attempts,
            first_cancelled_index,
        }
    }
}

/// What a step is doing that decides whether it may run calls at once.
#[derive(Debug, Clone, Copy)]
pub struct StepConditions {
    /// Whether the turn is still waiting for the model to look at an image.
    pub awaiting_vision: bool,
    /// Whether the step is about to put rules in front of the model it has not
    /// seen yet.
    pub context_delta: bool,
    /// How the turn asks about the calls it makes.
    pub permission_mode: PermissionMode,
    /// Whether something outside the runtime decides what this turn may run.
    pub live_authority: bool,
}

/// Whether a step may run its leading read-only calls at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParallelAdmission {
    /// It may, and the run may be as long as the read-only prefix.
    Admitted,
    /// It may not, so calls are run one at a time.
    Refused,
}

impl ParallelAdmission {
    /// Whether the conditions of this step allow running a group of this kind
    /// at once.
    ///
    /// Every one of these makes the calls stop being independent of each other.
    /// A turn owing a Vision call is going to refuse most of them anyway; rules
    /// the model has not read yet change what a call is allowed to do; and an
    /// authority outside the runtime may answer one call differently because of another.
    /// A mode that stops to ask has a person in the middle of a generic
    /// read-only batch, but not of a subagent group: each child asks for
    /// itself. A bounded host read asks for every member before any member is
    /// dispatched, so the approvals are already bound when the reads overlap.
    #[must_use]
    pub fn of(conditions: StepConditions, kind: GroupKind) -> Self {
        let asks_nobody = matches!(conditions.permission_mode, PermissionMode::Auto | PermissionMode::Yolo);
        let mode_admits = match kind {
            GroupKind::None => false,
            GroupKind::ReadOnly => asks_nobody,
            GroupKind::BoundedRead => {
                matches!(
                    conditions.permission_mode,
                    PermissionMode::Auto | PermissionMode::Yolo | PermissionMode::Ask
                )
            }
            GroupKind::Subagent => true,
        };
        if conditions.awaiting_vision || conditions.context_delta || !mode_admits || conditions.live_authority {
            return Self::Refused;
        }
        Self::Admitted
    }

    /// How long a run this step will take from its leading group.
    ///
    /// A run of one is not a run: it costs the whole parallel apparatus to do
    /// exactly what running the call by itself does.
    #[must_use]
    pub fn run_length(self, group_len: usize) -> usize {
        match self {
            Self::Refused => 0,
            Self::Admitted if group_len > 1 => group_len,
            Self::Admitted => 0,
        }
    }
}

/// Whether this call may be run alongside the ones beside it.
///
/// A call the provider already ran is never one of them: there is nothing left
/// to run, and its result is already in hand.
#[must_use]
pub fn runs_beside_peers(registry: &Registry, call: &ToolCall) -> bool {
    if call.provider_result().is_some() {
        return false;
    }
    registry.get(&call.name).is_some_and(|tool| tool.runs_in_parallel())
}

/// Whether this call only reads, so nothing it does can be what a newly
/// delivered project rule was about.
///
/// Wider than [`runs_beside_peers`]. A tool served from a component runs by
/// itself, yet its host declares whether it can do anything but read, and the
/// host refuses to register a role whose declared read-only effect its risk or
/// file mutation contradicts. Asking only about parallelism would hold back
/// every component read behind a rule it cannot break.
#[must_use]
pub fn only_reads(registry: &Registry, call: &ToolCall) -> bool {
    runs_beside_peers(registry, call)
        || (call.provider_result().is_none()
            && registry
                .get(&call.name)
                .and_then(|tool| tool.host_execution_policy())
                .is_some_and(|policy| policy.effect() == HostToolEffect::ReadOnly))
}

/// How many calls at the front of the batch may run at once.
///
/// A prefix rather than a filter: once a call could change something, every
/// call after it might be reading what it changed.
#[must_use]
pub fn parallel_read_only_prefix_len(registry: &Registry, calls: &[ToolCall]) -> usize {
    let mut capacity = ToolConcurrencyCapacity::default();
    let mut length = 0;
    for call in calls.iter().take_while(|call| runs_beside_peers(registry, call)) {
        if let Some(tool) = registry.get(&call.name) {
            capacity = capacity.min(tool.parallel_capacity());
        }
        length += 1;
    }
    length.min(capacity.get())
}

/// Whether a call may run beside its peers as a nested model session.
#[must_use]
pub fn is_subagent_call(registry: &Registry, call: &ToolCall) -> bool {
    if call.provider_result().is_some() {
        return false;
    }
    registry.get(&call.name).is_some_and(|tool| {
        tool.host_execution_policy().is_none() && tool.presentation().activity_kind == ToolActivityKind::Subagent
    })
}

/// How many subagent calls at the front of the batch may run at once.
#[must_use]
pub fn parallel_subagent_prefix_len(registry: &Registry, calls: &[ToolCall]) -> usize {
    calls.iter().take_while(|call| is_subagent_call(registry, call)).count()
}

/// Whether a host explicitly admitted this call as one bounded read beside its peers.
fn declares_bounded_read(registry: &Registry, call: &ToolCall) -> bool {
    call.provider_result().is_none()
        && registry
            .get(&call.name)
            .and_then(|tool| tool.host_execution_policy())
            .is_some_and(|policy| {
                policy.effect() == HostToolEffect::ReadOnly
                    && matches!(policy.concurrency(), HostToolConcurrency::BoundedRead(_))
            })
}

/// Which kind of parallel group, if any, leads the batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupKind {
    /// No leading group is eligible.
    #[default]
    None,
    /// Read-only calls may run together.
    ReadOnly,
    /// Host-declared bounded reads may run together after per-call approval.
    BoundedRead,
    /// Subagent calls may run together.
    Subagent,
}

/// The leading parallel group in a batch, when one exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LeadingGroup {
    /// What kind of group leads.
    pub kind: GroupKind,
    /// How many calls belong to it.
    pub len: usize,
}

/// Finds the leading parallel group in a batch.
#[must_use]
pub fn leading_parallel_group(registry: &Registry, calls: &[ToolCall]) -> LeadingGroup {
    let read_only_len = parallel_read_only_prefix_len(registry, calls);
    if read_only_len > 0 {
        let kind = if calls[..read_only_len]
            .iter()
            .all(|call| declares_bounded_read(registry, call))
        {
            GroupKind::BoundedRead
        } else {
            GroupKind::ReadOnly
        };
        return LeadingGroup {
            kind,
            len: read_only_len,
        };
    }
    let subagent_len = parallel_subagent_prefix_len(registry, calls);
    if subagent_len > 0 {
        return LeadingGroup {
            kind: GroupKind::Subagent,
            len: subagent_len,
        };
    }
    LeadingGroup::default()
}

/// The result as the turn may apply it, refusing anything applied in order.
///
/// A selected dynamic tool passes: the step's advertised tools are fixed
/// before the group runs, so no sibling can see it, and the group records it
/// once every call is back.
fn without_side_effects(execution: ToolExecutionResult) -> ToolExecutionResult {
    let carries_side_effect = execution.diff_entry.is_some()
        || execution.finish_turn
        || execution.prepared_result_memory.is_some()
        || execution.committed_file_handoff.is_some()
        || execution.deferred_tool_completion.is_some()
        || !execution.script_refusals.is_empty()
        || !execution.script_changes.is_empty();
    if carries_side_effect {
        ToolExecutionResult::failure(UNSUPPORTED_SIDE_EFFECT)
    } else {
        execution
    }
}

/// Whether a stop has been asked for, for a group that can be stopped at all.
fn cancel_requested(cancel: Option<&CancelToken>) -> bool {
    cancel.is_some_and(CancelToken::is_cancelled)
}

/// Runs one call, having already decided it was not stopped before it started.
async fn attempt_call(
    runner: &dyn ParallelToolRunner,
    cancel: Option<&CancelToken>,
    call: &ToolCall,
    index: usize,
) -> ParallelToolAttempt {
    if cancel_requested(cancel) {
        return ParallelToolAttempt::Cancelled { dispatched: false };
    }
    let mut execution = match runner.execute(call, index).await {
        Ok(execution) if execution.cancelled && cancel_requested(cancel) => {
            return ParallelToolAttempt::Cancelled { dispatched: true };
        }
        Ok(execution) => without_side_effects(execution),
        Err(ToolRunError::CancelledBeforeExecution) if cancel_requested(cancel) => {
            return ParallelToolAttempt::Cancelled { dispatched: false };
        }
        Err(ToolRunError::Cancelled) if cancel_requested(cancel) => {
            return ParallelToolAttempt::Cancelled { dispatched: true };
        }
        Err(error) => ToolExecutionResult::failure(runner.format_error(&call.name, &error)),
    };
    if execution.status == crate::tool_contracts::ToolExecutionStatus::Failure
        && execution.model_output.trim().is_empty()
    {
        execution.model_output = format!("Tool {} failed without a message.", call.name);
    }
    ParallelToolAttempt::Completed(Box::new(ParallelToolResult {
        call_id: call.id.clone(),
        tool_name: call.name.clone(),
        execution,
    }))
}

/// Told about each call of a group as soon as that call has an answer.
///
/// Called in completion order, before slower siblings finish; the run still
/// hands back its attempts in the order the calls were asked for.
pub trait ParallelAttemptObserver {
    /// One call of the group has an answer.
    fn observe(&self, call: &ToolCall, attempt: &ParallelToolAttempt, index: usize);
}

fn observe_attempt(
    observer: Option<&dyn ParallelAttemptObserver>,
    call: &ToolCall,
    attempt: &ParallelToolAttempt,
    index: usize,
) {
    if let Some(observer) = observer {
        observer.observe(call, attempt, index);
    }
}

/// Runs the read-only group one call at a time.
pub async fn run_sequential_read_only_calls(
    calls: &[ToolCall],
    runner: &dyn ParallelToolRunner,
    cancel: Option<&CancelToken>,
    observer: Option<&dyn ParallelAttemptObserver>,
) -> ParallelRun {
    let mut attempts = Vec::with_capacity(calls.len());
    for (index, call) in calls.iter().enumerate() {
        let attempt = attempt_call(runner, cancel, call, index).await;
        observe_attempt(observer, call, &attempt, index);
        attempts.push(attempt);
    }
    ParallelRun::from_attempts(attempts)
}

/// Runs the whole group together.
///
/// A call that is stopped is recorded as stopped rather than as a failure, so
/// the turn can tell a call that went wrong from one it never let finish.
pub async fn run_parallel_read_only_calls(
    calls: &[ToolCall],
    runner: &dyn ParallelToolRunner,
    cancel: Option<&CancelToken>,
    observer: Option<&dyn ParallelAttemptObserver>,
) -> ParallelRun {
    run_bounded_read_only_calls(calls, runner, cancel, observer, ToolConcurrencyCapacity::default()).await
}

/// Runs reads within a validated capacity, retaining model order and cancellation.
pub async fn run_bounded_read_only_calls(
    calls: &[ToolCall],
    runner: &dyn ParallelToolRunner,
    cancel: Option<&CancelToken>,
    observer: Option<&dyn ParallelAttemptObserver>,
    capacity: ToolConcurrencyCapacity,
) -> ParallelRun {
    let pending = calls
        .iter()
        .enumerate()
        .map(|(index, call)| async move { (index, attempt_call(runner, cancel, call, index).await) });
    let mut pending = futures_util::stream::iter(pending).buffer_unordered(capacity.get());
    let mut answered: Vec<Option<ParallelToolAttempt>> = calls.iter().map(|_| None).collect();
    while let Some((index, attempt)) = pending.next().await {
        observe_attempt(observer, &calls[index], &attempt, index);
        answered[index] = Some(attempt);
    }
    ParallelRun::from_attempts(answered.into_iter().flatten().collect())
}

/// Where a nested model call's spend is reported, when anything is counting.
pub trait InnerToolUsageSink {
    /// Records what one tool spent on a model call of its own.
    fn record(&self, tool_name: &ToolName, usage: &ToolUsage);
}

/// Reports what a call spent on a model call of its own.
///
/// Silent twice over: a call that made no nested model call has nothing to
/// report, and a runtime with nothing counting has nowhere to report it.
pub fn report_inner_tool_usage(
    sink: Option<&dyn InnerToolUsageSink>,
    tool_name: &ToolName,
    execution: &ToolExecutionResult,
) {
    if let (Some(sink), Some(usage)) = (sink, execution.inner_usage.as_ref()) {
        sink.record(tool_name, usage);
    }
}

/// Everything a parallel group needs in order to run one of its calls.
///
/// Only one member of that record is ever reached, so what is carried here is the executor and
/// the turn state a call is run against.
pub struct ParallelGroupRunner<'turn> {
    /// Whatever actually runs a call.
    pub executor: &'turn dyn ToolExecutor,
    /// The turn the group belongs to.
    pub turn: TurnId,
    /// What the root user asked for, for a child acting on their behalf.
    pub root_user_intent_context: &'turn str,
    /// What has happened in the turn so far.
    pub current_turn_messages: &'turn [Message],
    /// What the person has already allowed this session.
    pub session_grants: &'turn SessionGrants,
    /// The dynamic tools the model was shown.
    pub advertised_dynamic_tool_names: &'turn [String],
    /// The definition each advertised MCP tool had when the model was shown it.
    pub advertised_mcp_bindings: &'turn [(String, McpToolBinding)],
    /// How much of the result the model is given.
    pub max_tool_result_bytes: usize,
    /// Which calls of the group the loop has already classified, by position.
    pub classification_complete: &'turn [bool],
    /// Where each call's span is looked up, when the turn reports telemetry.
    pub telemetry: Option<&'turn crate::turn_telemetry::TurnTelemetry>,
}

#[async_trait(?Send)]
impl ParallelToolRunner for ParallelGroupRunner<'_> {
    async fn execute(&self, call: &ToolCall, index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        let lifecycle = ToolLifecycleId::new(self.turn, call.id.clone());
        let request = ToolExecutionRequest {
            root_user_intent_context: self.root_user_intent_context,
            current_turn_messages: self.current_turn_messages,
            classification_complete: self.classification_complete.get(index).copied().unwrap_or(false),
            lifecycle_id: Some(lifecycle),
            advertised_mcp_bindings: self.advertised_mcp_bindings,
            // The run announced the call before reaching it, so its span is open.
            trace_parent: self.telemetry.and_then(|telemetry| telemetry.tool_span(&call.id)),
            ..ToolExecutionRequest::new(
                call.clone(),
                ToolExecutionAuthority::Ordinary,
                self.session_grants,
                self.advertised_dynamic_tool_names,
                self.max_tool_result_bytes,
            )
        };
        self.executor.execute(request).await
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        self.executor.format_error(tool_name, error)
    }
}

#[cfg(test)]
mod tests;
