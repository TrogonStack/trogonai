//! Running one tool call.
//!
//! Every call takes the same path: resolve the name, parse the arguments, check
//! them, refuse a tool this host cannot run, ask the permission gate, run the
//! tool, clamp the output. Nothing here knows what any particular tool does.
//!
//! [`Dispatcher::admit`] stops after the gate says yes, for a caller that wants
//! to approve now and execute later. [`Dispatcher::dispatch`] is that plus the
//! execution, so the two cannot admit calls under different rules.

use std::future::{Future, poll_fn};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use trogonai_harness_host::Timer;
use trogonai_harness_host::claim_guard::{ClaimWait, GuardError, retain_current};
use trogonai_harness_host::handoff::{HandoffError, HandoffStore, WorkerClaim};

use trogonai_harness_contracts::{
    AdmittedToolInvocation, DenialReason, FileMutationTool, FileRead, PermissionDecision, PermissionDenied,
    PermissionGate, PermissionMode, ReadCoverage, ReadRecord, ReadTracker, Tool, ToolContext, ToolError,
    ToolObservations, ToolOutcome, ToolSpec,
};
use trogonai_harness_types::{
    DurableToolText, ToolCall, ToolCallId, ToolImage, ToolOutputFragment, ToolReadEvidence, ToolResultMemory,
    ToolResultObservations, ToolStatus, UnixMillis,
};

use trogonai_harness_types::ToolName;

use trogonai_harness_host::trace::{TraceContext, Tracer, terminal_preview};
use trogonai_harness_host::trace_event;
use trogonai_harness_permissions::WEB_SEARCH_PERMISSION;
use trogonai_harness_text::mask_secrets;

use crate::clamp_policy::{OutputShape, narrowed_coverage};
use crate::limits::OutputLimit;
use crate::model_output::{ModelOutput, shaped};
use crate::registry::Registry;

mod constants;
use constants::MAX_DENIED_QUERY_PREVIEW_BYTES;
pub use constants::{DEFAULT_TOOL_CANCEL_DEADLINE, PERMISSION_TRACE_SCOPE};

fn empty_failure_message(tool: &ToolName) -> String {
    format!("Tool {tool} failed without a message.")
}

/// What the model is told about a call that outlived its cancel deadline.
fn abandoned_message(after: std::time::Duration) -> String {
    format!(
        "cancelled; the call did not stop within {}s of being cancelled, so it was abandoned and may already have taken effect",
        after.as_secs()
    )
}

/// How one tool call ended, with the message-ready text.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchOutcome {
    /// Status to persist against the call.
    pub status: ToolStatus,
    /// Text fed back to the model, already clamped.
    pub content: String,
    /// Complete text awaiting an authorized session storage decision.
    pub durable_text: Option<trogonai_harness_types::DurableToolText>,
    /// Images delivered beside the text.
    pub images: Vec<ToolImage>,
    /// Structured values and resource links retained beside the text projection.
    pub output_fragments: Vec<ToolOutputFragment>,
    /// Paths the call affected.
    pub touched_paths: Vec<std::path::PathBuf>,
    /// What the transcript no longer says about this result once it is clamped.
    pub memory: ToolResultMemory,
    /// What the failure says about itself, beyond why, when the tool that
    /// reported it had something to add.
    ///
    /// Only a failed call has one, because a detail line is shown beside a failure and nowhere
    /// else.
    pub status_detail: Option<String>,
    /// What the call reported on its way out, besides its answer.
    ///
    /// Carried rather than acted on. What a provider-run tool spent and what a
    /// web call came back as are the session's business: they are summed into a
    /// running total and drawn on a status line, neither of which dispatch knows
    /// anything about.
    pub observations: Option<Box<ToolObservations>>,
}

impl DispatchOutcome {
    /// Whether the call succeeded.
    #[must_use]
    pub fn is_success(&self) -> bool {
        matches!(self.status, ToolStatus::Success)
    }
}

/// A gate that also admits one exact call the turn already approved.
struct AdmittedCallGate {
    inner: Arc<dyn PermissionGate>,
    session_id: trogonai_harness_types::SessionId,
    call_id: trogonai_harness_types::ToolCallId,
    name: ToolName,
    /// `None` when the call's own arguments were not JSON, which no call can
    /// then match.
    arguments: Option<serde_json::Value>,
}

impl trogonai_harness_contracts::ToolAdvertisement for AdmittedCallGate {
    fn advertises(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        self.inner.advertises(spec, mode)
    }

    fn advertises_provider_executed(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        self.inner.advertises_provider_executed(spec, mode)
    }
}

#[async_trait::async_trait]
impl PermissionGate for AdmittedCallGate {
    fn resolved_read(
        &self,
        spec: &ToolSpec,
        target: &trogonai_harness_contracts::permission::ResolvedReadTarget,
        context: &ToolContext,
    ) -> trogonai_harness_contracts::permission::ResolvedReadDecision {
        self.inner.resolved_read(spec, target, context)
    }

    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let decision = self.inner.evaluate(spec, requires_approval, arguments, context).await;
        self.settle(decision, spec, arguments, context)
    }

    async fn evaluate_execution(
        &self,
        spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let decision = self
            .inner
            .evaluate_execution(spec, requires_approval, arguments, context)
            .await;
        self.settle(decision, spec, arguments, context)
    }

    async fn evaluate_file_mutation(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let decision = self
            .inner
            .evaluate_file_mutation(spec, mutation, requires_approval, arguments, context)
            .await;
        self.settle(decision, spec, arguments, context)
    }

    async fn evaluate_file_mutation_execution(
        &self,
        spec: &ToolSpec,
        mutation: &dyn FileMutationTool,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let decision = self
            .inner
            .evaluate_file_mutation_execution(spec, mutation, requires_approval, arguments, context)
            .await;
        self.settle(decision, spec, arguments, context)
    }
}

impl AdmittedCallGate {
    /// Allows what the inner gate left unanswered, for the approved call only.
    fn settle(
        &self,
        decision: PermissionDecision,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let unanswered = matches!(
            decision,
            PermissionDecision::Ask { .. }
                | PermissionDecision::Deny {
                    denial: DenialReason::PermissionRequired,
                    ..
                }
        );
        if unanswered
            && self.session_id == context.session_id
            && self.call_id == context.call_id
            && self.name == spec.name
            && self.arguments.as_ref() == Some(arguments)
            && !context.cancel.is_cancelled()
        {
            PermissionDecision::allow("this exact call was approved by the turn")
        } else {
            decision
        }
    }
}

/// Runs tool calls against a registry under a permission gate.
pub struct Dispatcher {
    registry: Registry,
    gate: Arc<dyn PermissionGate>,
    limit: OutputLimit,
    reads: Option<Arc<Mutex<ReadTracker>>>,
    worker_claim: Option<(Arc<dyn HandoffStore>, WorkerClaim)>,
    claim_wait: Option<ClaimWait>,
    cancel_deadline: Option<CancelDeadline>,
}

/// How long a cancelled call may keep running before the turn stops waiting
/// for it, and what it waits with.
#[derive(Clone)]
struct CancelDeadline {
    timer: Arc<dyn Timer>,
    after: std::time::Duration,
}

/// How a running call stopped being waited on.
enum Stopped {
    /// The tool returned, possibly with its own account of a cancellation.
    Returned(Result<ToolOutcome, ToolError>),
    /// The call was cancelled and did not return within the deadline.
    Abandoned,
}

impl Dispatcher {
    /// Builds a dispatcher.
    #[must_use]
    pub fn new(registry: Registry, gate: Arc<dyn PermissionGate>) -> Self {
        Self {
            registry,
            gate,
            limit: OutputLimit::DEFAULT,
            reads: None,
            worker_claim: None,
            claim_wait: None,
            cancel_deadline: None,
        }
    }

    /// Stops waiting for a cancelled call `after` it was cancelled.
    ///
    /// Without one, a call that ignores cancellation holds the turn until it
    /// returns on its own. With one, the call is dropped at the deadline and
    /// reported as cancelled: dropping it is what ends the processes it holds,
    /// and the turn is told it may already have taken effect.
    #[must_use]
    pub fn with_cancel_deadline(mut self, timer: Arc<dyn Timer>, after: std::time::Duration) -> Self {
        self.cancel_deadline = Some(CancelDeadline { timer, after });
        self
    }

    /// Fences tool admission and every execution poll with host worker authority.
    #[must_use]
    pub fn with_worker_claim(mut self, store: Arc<dyn HandoffStore>, claim: WorkerClaim) -> Self {
        self.worker_claim = Some((store, claim));
        self.claim_wait = None;
        self
    }

    /// Supplies the actual host wait context for a claimed operation.
    #[must_use]
    pub fn with_worker_claim_wait(mut self, store: Arc<dyn HandoffStore>, claim: WorkerClaim, wait: ClaimWait) -> Self {
        self.worker_claim = Some((store, claim));
        self.claim_wait = Some(wait);
        self
    }

    /// Overrides the output ceiling.
    #[must_use]
    pub fn with_limit(mut self, limit: OutputLimit) -> Self {
        self.limit = limit;
        self
    }

    /// The output ceiling every result it returns is cut to.
    ///
    /// A tool that assembles its result from parts can fit them under this
    /// itself, choosing which part gives way, instead of losing its tail to a
    /// cut from the end.
    #[must_use]
    pub fn limit(&self) -> OutputLimit {
        self.limit
    }

    /// Records every file a call reads into the session's freshness tracker.
    ///
    /// Shared rather than owned, because the thing that asks that question is not the thing
    /// that runs the calls.
    #[must_use]
    pub fn with_read_tracker(mut self, reads: Arc<Mutex<ReadTracker>>) -> Self {
        self.reads = Some(reads);
        self
    }

    /// The same dispatcher, recording no read into the session's freshness tracker.
    ///
    /// For a call a running tool makes in turn: what it reads goes to that tool, and the model
    /// is shown only what the tool returns, so nothing may later take the model as having read
    /// the file.
    #[must_use]
    pub fn without_read_tracker(&self) -> Self {
        Self {
            reads: None,
            ..self.for_registry(self.registry.clone())
        }
    }

    /// The registry being dispatched against.
    #[must_use]
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The same dispatcher, over a different set of tools.
    ///
    /// The gate, the ceiling and the freshness tracker come along deliberately: a tool the
    /// model reached through `mcp_select_tool` is admitted under the same policy as any other,
    /// and a caller free to supply a second gate here could admit it under a looser one.
    #[must_use]
    pub fn for_registry(&self, registry: Registry) -> Self {
        Self {
            registry,
            gate: Arc::clone(&self.gate),
            limit: self.limit,
            reads: self.reads.clone(),
            worker_claim: self.worker_claim.clone(),
            claim_wait: self.claim_wait.clone(),
            cancel_deadline: self.cancel_deadline.clone(),
        }
    }

    /// The same dispatcher, admitting calls through `gate` instead.
    #[must_use]
    pub fn with_gate(mut self, gate: Arc<dyn PermissionGate>) -> Self {
        self.gate = gate;
        self
    }

    /// The same dispatcher, admitting `call` because the turn already
    /// approved exactly that call.
    ///
    /// For a call a running tool makes on the model's behalf, such as one of a
    /// code-mode program's: the turn asked its own approver about it, and this
    /// gate settles what would otherwise only ask again or refuse for want of
    /// an answer. Everything else still answers as before. A rule that denies
    /// still wins, and nothing but that exact call, in that session, with
    /// those arguments, while it is not cancelled, is affected.
    #[must_use]
    pub fn admitting(&self, session_id: &trogonai_harness_types::SessionId, call: &ToolCall) -> Self {
        Self {
            registry: self.registry.clone(),
            gate: Arc::new(AdmittedCallGate {
                inner: Arc::clone(&self.gate),
                session_id: session_id.clone(),
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: serde_json::from_str(&call.arguments_json).ok(),
            }),
            limit: self.limit,
            reads: self.reads.clone(),
            worker_claim: self.worker_claim.clone(),
            claim_wait: self.claim_wait.clone(),
            cancel_deadline: self.cancel_deadline.clone(),
        }
    }

    /// The gate this dispatcher admits calls through.
    #[must_use]
    pub fn gate(&self) -> &dyn PermissionGate {
        self.gate.as_ref()
    }

    /// Specs to advertise, filtered by the same gate that will admit the calls.
    ///
    /// The caller cannot supply a different policy here, and that is the point.
    /// Whether a tool is offered and whether its calls are admitted are two
    /// readings of one policy, and a caller free to pass a second one would
    /// eventually pass one that disagrees.
    #[must_use]
    pub fn advertised(&self, host: &trogonai_harness_host::Host, mode: PermissionMode) -> Vec<ToolSpec> {
        self.registry.advertised(host, self.gate.as_ref(), mode)
    }

    /// Decides whether one call may run, without running it.
    ///
    /// Nothing here has an effect the model can observe, so a caller may admit a batch of
    /// calls, show them to a person, and execute only the approved ones.
    pub async fn admit<'a>(&'a self, call: &ToolCall, context: &'a ToolContext) -> Admission<'a> {
        let Some(tool) = self.registry.get(&call.name) else {
            return Admission::Unknown;
        };

        self.admit_tool(call, context, tool.as_ref()).await
    }

    async fn admit_tool<'a>(&'a self, call: &ToolCall, context: &'a ToolContext, tool: &'a dyn Tool) -> Admission<'a> {
        if let Some(refusal) = self.call_refusal(&call.name, context) {
            return Admission::Refused(Box::new(refusal));
        }
        if tool.spec().name != call.name {
            return Admission::Unknown;
        }

        let arguments = match serde_json::from_str::<serde_json::Value>(&call.arguments_json) {
            Ok(value) => value,
            Err(error) => {
                return Admission::Refused(Box::new(self.failure(
                    &call.name,
                    ToolStatus::Error,
                    format!("arguments were not valid JSON: {error}"),
                )));
            }
        };

        let arguments = tool.canonical_arguments(&arguments).unwrap_or(arguments);

        let validation = tool.validate(&arguments);
        if let Some(refusal) = self.call_refusal(&call.name, context) {
            return Admission::Refused(Box::new(refusal));
        }
        if let Err(reason) = validation {
            return Admission::Refused(Box::new(self.failure(&call.name, ToolStatus::Error, reason)));
        }

        let available = tool.is_available(&context.host);
        if let Some(refusal) = self.call_refusal(&call.name, context) {
            return Admission::Refused(Box::new(refusal));
        }
        if !available {
            return Admission::Refused(Box::new(self.failure(
                &call.name,
                ToolStatus::Error,
                tool.unavailable_reason(&context.host),
            )));
        }

        // The tool's declaration, never its name, is what makes this call a
        // change to a file, so it is what the gate is asked to judge.
        let mutation = tool.file_mutation();
        let admitted = async {
            match mutation {
                Some(mutation) => {
                    self.gate
                        .evaluate_file_mutation(tool.spec(), mutation, tool.requires_approval(), &arguments, context)
                        .await
                }
                None => {
                    self.gate
                        .evaluate(tool.spec(), tool.requires_approval(), &arguments, context)
                        .await
                }
            }
        };
        let decision = match self.permission_decision(&call.name, context, admitted).await {
            Ok(decision) => decision,
            Err(refusal) => return Admission::Refused(refusal),
        };
        if let Some(refusal) = self.refusal(&call.name, decision) {
            return Admission::Refused(Box::new(refusal));
        }

        if let Some(mutation) = mutation {
            let decision = match self
                .permission_decision(
                    &call.name,
                    context,
                    self.gate.evaluate_file_mutation_execution(
                        tool.spec(),
                        mutation,
                        tool.requires_approval(),
                        &arguments,
                        context,
                    ),
                )
                .await
            {
                Ok(decision) => decision,
                Err(refusal) => return Admission::Refused(refusal),
            };
            if let Some(refusal) = self.refusal(&call.name, decision) {
                return Admission::Refused(Box::new(refusal));
            }
        }

        Admission::Admitted(AdmittedCall {
            tool,
            arguments,
            authority: ToolAuthorityProof::mint(context.call_id.clone(), call.name.clone()),
            scope: AdmittedScope {
                dispatcher: self,
                context,
            },
        })
    }

    async fn permission_decision(
        &self,
        name: &ToolName,
        context: &ToolContext,
        decision: impl Future<Output = PermissionDecision>,
    ) -> Result<PermissionDecision, Box<DispatchOutcome>> {
        let mut decision = Box::pin(decision);
        let mut cancelled = Box::pin(context.cancel.cancelled());
        poll_fn(|task| {
            if cancelled.as_mut().poll(task).is_ready() {
                return Poll::Ready(Err(Box::new(self.failure(
                    name,
                    ToolStatus::Cancelled,
                    "cancelled".into(),
                ))));
            }
            if let Some(refusal) = self.call_refusal(name, context) {
                return Poll::Ready(Err(Box::new(refusal)));
            }
            let result = decision.as_mut().poll(task);
            if let Some(refusal) = self.call_refusal(name, context) {
                return Poll::Ready(Err(Box::new(refusal)));
            }
            result.map(Ok)
        })
        .await
    }

    /// What the model is told when the gate did not say yes, or `None` if it did.
    ///
    /// One function rather than one per call site, because the gate is consulted
    /// twice for a filesystem mutation and two enforcement points that read the
    /// same decision differently is a hole rather than a style question.
    ///
    /// The body is the structured refusal, not the gate's own reason: the gate explains itself
    /// to a person in whatever words fit the rule it matched, and the model is answered with a
    /// named kind of refusal and what to do about it, which is what it chooses its next action
    /// from. When a stored rule refused the call, the body also names that rule and the fix its
    /// author wrote, which are structured fields rather than the gate's prose. The reason
    /// survives where it is useful, in the decision the caller still holds.
    fn refusal(&self, name: &ToolName, decision: PermissionDecision) -> Option<DispatchOutcome> {
        let (denial, rule) = match decision {
            PermissionDecision::Allow { .. } => return None,
            PermissionDecision::Deny { denial, rule, .. } => (denial, rule),
            // An unresolved Ask is denied so a missing prompt handler cannot
            // silently grant permission.
            PermissionDecision::Ask { .. } => (DenialReason::PermissionRequired, None),
        };
        Some(self.failure(
            name,
            ToolStatus::Denied,
            PermissionDenied::new(name.clone(), denial).with_rule(rule).to_json(),
        ))
    }

    /// Runs one call.
    ///
    /// Never returns `Err`: a failure the model caused, such as an unknown tool or
    /// malformed arguments, is a result the model must see and correct, not an
    /// error that aborts the turn. Only a dropped future stops dispatch.
    pub async fn dispatch(&self, call: &ToolCall, context: &ToolContext) -> DispatchOutcome {
        self.dispatch_with_invocation(call, context, None).await
    }

    /// Runs one call while preserving its admitted turn identity and limits.
    pub async fn dispatch_with_invocation(
        &self,
        call: &ToolCall,
        context: &ToolContext,
        invocation: Option<AdmittedToolInvocation>,
    ) -> DispatchOutcome {
        let admitted = match self.admit(call, context).await {
            Admission::Unknown => {
                return self.failure(
                    &call.name,
                    ToolStatus::Error,
                    format!(
                        "unknown tool {}; available tools: {}",
                        call.name,
                        self.available_names()
                    ),
                );
            }
            Admission::Refused(outcome) => return *outcome,
            Admission::Admitted(admitted) => admitted,
        };

        self.run_with_invocation(admitted, &call.name, context, invocation)
            .await
    }

    /// Admits and executes a borrowed tool whose authority lasts for this call.
    ///
    /// The tool name must match the call, and the ordinary gate, validation,
    /// availability, invocation proof and result handling remain in force.
    pub async fn dispatch_tool_with_invocation(
        &self,
        call: &ToolCall,
        context: &ToolContext,
        tool: &dyn Tool,
        invocation: Option<AdmittedToolInvocation>,
    ) -> DispatchOutcome {
        let admitted = match self.admit_tool(call, context, tool).await {
            Admission::Unknown => {
                return self.failure(
                    &call.name,
                    ToolStatus::Error,
                    "this tool does not match the call".to_owned(),
                );
            }
            Admission::Refused(outcome) => return *outcome,
            Admission::Admitted(admitted) => admitted,
        };
        self.run_with_invocation(admitted, &call.name, context, invocation)
            .await
    }

    /// Executes a call the gate already admitted.
    ///
    /// The dispatcher and context must be the same instances used for admission.
    pub async fn run(&self, admitted: AdmittedCall<'_>, name: &ToolName, context: &ToolContext) -> DispatchOutcome {
        self.run_with_invocation(admitted, name, context, None).await
    }

    /// Executes a call the gate already admitted with its turn authority.
    pub async fn run_with_invocation(
        &self,
        admitted: AdmittedCall<'_>,
        name: &ToolName,
        context: &ToolContext,
        invocation: Option<AdmittedToolInvocation>,
    ) -> DispatchOutcome {
        let AdmittedCall {
            tool,
            arguments,
            authority,
            scope,
        } = admitted;
        if authority.tool() != name || authority.call() != &context.call_id || !scope.matches(self, context) {
            return self.failure(name, ToolStatus::Error, "this call was not admitted".to_owned());
        }
        let context = scope.context;
        if self.claim_wait.is_none() {
            if let Some(refusal) = self.call_refusal(name, context) {
                return refusal;
            }
        } else if context.cancel.is_cancelled() {
            return self.failure(name, ToolStatus::Cancelled, "cancelled".into());
        }
        let mut work = tool.call_with_permissions(arguments, context, invocation, self.gate.as_ref());
        let outcome = if self.claim_wait.is_some() {
            self.retain_work(context, invocation, work.as_mut())
                .await
                .and_then(|value| value)
        } else {
            match self.run_admitted(name, context, work.as_mut()).await {
                Stopped::Returned(outcome) => outcome,
                Stopped::Abandoned => {
                    let after = self
                        .cancel_deadline
                        .as_ref()
                        .map_or_else(Default::default, |deadline| deadline.after);
                    return self.failure(name, ToolStatus::Cancelled, abandoned_message(after));
                }
            }
        };
        let result = match outcome {
            Ok(outcome) => {
                let ToolOutcome {
                    content,
                    durable_text,
                    images,
                    output_fragments,
                    is_error,
                    touched_paths,
                    mut coverage,
                    read,
                    observations,
                    artifacts,
                } = outcome;
                let durable_text = durable_text.or_else(|| truncated_text(&content, self.limit));
                // The tool's own shape sees the whole result, before the
                // fragment budget trims its end and adds a notice of its own.
                let raw_bytes = content.len();
                let shaped = shaped(&content, self.registry.output_shape(name));
                let was_shaped = shaped.is_some();
                let (content, output_fragments) =
                    retain_output_fragments(shaped.unwrap_or(content), output_fragments, self.limit);
                let mut output = if was_shaped {
                    ModelOutput::prepare_cut(name, &content, raw_bytes, self.limit)
                } else {
                    ModelOutput::prepare(name, &content, self.limit)
                };
                if is_error && output.as_str().trim().is_empty() {
                    output = ModelOutput::prepare(name, &empty_failure_message(name), self.limit);
                }
                // A read the tool showed whole is no longer whole once the tool's
                // own shape cut it, and the freshness record must say so before
                // a later overwrite trusts it.
                if output.was_clamped() {
                    coverage = coverage.map(narrowed_coverage);
                }
                if !is_error {
                    self.remember_read(read.as_ref(), coverage);
                }
                let output_fragments = if output.as_str() == content {
                    output_fragments
                } else {
                    Vec::new()
                };
                let mut memory = output.memory();
                if let Some(artifacts) = artifacts {
                    if let Some(committed) = artifacts.committed_file {
                        memory = memory.committing(committed);
                    }
                    if let Some(replay) = artifacts.command_output_replay {
                        memory = memory.replayable(replay);
                    }
                    if let Some(process) = artifacts.command_process {
                        memory = memory.ending(process);
                    }
                    if let Some(terminal) = artifacts.terminal_action {
                        memory = memory.terminating(terminal);
                    }
                }
                if let Some(coverage) = coverage {
                    memory = memory.covering(coverage);
                }
                let result_observations = ToolResultObservations {
                    touched_paths: touched_paths.clone(),
                    coverage,
                    read: read.map(|read| ToolReadEvidence {
                        path: read.path,
                        modified: read.modified.and_then(UnixMillis::from_system_time),
                        content_hash: read.content_hash,
                    }),
                    usage: observations.as_ref().and_then(|value| value.usage),
                    selected_dynamic_tool: observations
                        .as_ref()
                        .and_then(|value| value.selected_dynamic_tool.as_ref())
                        .map(|selected| selected.name.as_str().to_owned()),
                };
                if result_observations != ToolResultObservations::default() {
                    memory = memory.observing(result_observations);
                }
                DispatchOutcome {
                    status: if is_error {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Success
                    },
                    content: output.into_string(),
                    durable_text,
                    images,
                    output_fragments,
                    touched_paths,
                    memory,
                    status_detail: None,
                    observations,
                }
            }
            Err(ToolError::Cancelled) => self.failure(name, ToolStatus::Cancelled, "cancelled".into()),
            Err(ToolError::Denied(reason)) => self.failure(name, ToolStatus::Denied, reason),
            Err(ToolError::Reported { message, observations }) => {
                // Read as a plain failure would be: reporting what the call
                // cost does not change what it said went wrong.
                let detail = tool.failure_detail(&message);
                let mut outcome = self.reported_failure(name, message);
                outcome.status_detail = detail;
                outcome.observations = Some(observations);
                outcome
            }
            Err(ToolError::Failed(body)) => {
                let detail = tool.failure_detail(&body);
                let mut outcome = self.reported_failure(name, body);
                outcome.status_detail = detail;
                outcome
            }
            Err(error) => self.failure(name, ToolStatus::Error, error.to_string()),
        };
        if self.claim_wait.is_some() {
            match self.retain_work(context, invocation, std::future::ready(result)).await {
                Ok(result) => result,
                Err(ToolError::Cancelled) => self.failure(name, ToolStatus::Cancelled, "cancelled".into()),
                Err(error) => self.failure(name, ToolStatus::Error, error.to_string()),
            }
        } else {
            self.worker_refusal(name).unwrap_or(result)
        }
    }

    /// Polls a started call until it returns, or until it outlives the cancel
    /// deadline.
    ///
    /// A cancellation that arrives once the call has started is the tool's to
    /// answer, so it is still polled: it may report what it got done before it
    /// stopped. The deadline bounds that answer.
    async fn run_admitted(
        &self,
        name: &ToolName,
        context: &ToolContext,
        mut work: std::pin::Pin<&mut (dyn Future<Output = Result<ToolOutcome, ToolError>> + '_)>,
    ) -> Stopped {
        let mut revoked = self
            .worker_claim
            .as_ref()
            .map(|(store, claim)| Box::pin(store.revoked(claim)));
        let mut cancelled = Some(Box::pin(context.cancel.cancelled()));
        let mut abandon = None;
        let mut started = false;
        poll_fn(|task| {
            if cancelled
                .as_mut()
                .is_some_and(|cancelled| cancelled.as_mut().poll(task).is_ready())
            {
                cancelled = None;
                if !started {
                    return Poll::Ready(Stopped::Returned(Err(ToolError::Cancelled)));
                }
                abandon = self
                    .cancel_deadline
                    .as_ref()
                    .map(|deadline| deadline.timer.sleep(deadline.after));
            }
            if let Some(revoked) = &mut revoked {
                let _ = revoked.as_mut().poll(task);
            }
            if self.worker_refusal(name).is_some() || (!started && context.cancel.is_cancelled()) {
                return Poll::Ready(Stopped::Returned(Err(ToolError::Cancelled)));
            }
            started = true;
            let outcome = work.as_mut().poll(task);
            if self.worker_refusal(name).is_some() {
                return Poll::Ready(Stopped::Returned(Err(ToolError::Cancelled)));
            }
            if let Poll::Ready(outcome) = outcome {
                return Poll::Ready(Stopped::Returned(outcome));
            }
            match &mut abandon {
                Some(sleep) => sleep.as_mut().poll(task).map(|()| Stopped::Abandoned),
                None => Poll::Pending,
            }
        })
        .await
    }

    async fn retain_work<F: std::future::Future>(
        &self,
        context: &ToolContext,
        invocation: Option<AdmittedToolInvocation>,
        work: F,
    ) -> Result<F::Output, ToolError> {
        let (store, claim) = self
            .worker_claim
            .as_ref()
            .ok_or_else(|| ToolError::Failed("missing claimed dispatcher authority".into()))?;
        let mut wait = self
            .claim_wait
            .clone()
            .ok_or_else(|| ToolError::Failed("missing claimed dispatcher wait context".into()))?;
        wait.cancel = context.cancel.clone();
        let deadline = invocation.and_then(|value| value.deadline);
        let stopped = async {
            let elapsed = async {
                let Some(deadline) = deadline else {
                    return std::future::pending::<()>().await;
                };
                loop {
                    let remaining = deadline.remaining(wait.clock.as_ref());
                    if remaining.is_zero() {
                        return;
                    }
                    wait.timer.sleep(remaining).await;
                }
            };
            match futures_util::future::select(Box::pin(context.cancel.cancelled()), Box::pin(elapsed)).await {
                futures_util::future::Either::Left(_) => ToolError::Cancelled,
                futures_util::future::Either::Right(_) => ToolError::Failed("tool invocation deadline elapsed".into()),
            }
        };
        let retained = retain_current(store.as_ref(), claim, &wait, work);
        match futures_util::future::select(Box::pin(stopped), Box::pin(retained)).await {
            futures_util::future::Either::Left((error, _)) => Err(error),
            futures_util::future::Either::Right((result, _)) => result.map_err(|error| match error {
                GuardError::Cancelled
                | GuardError::Authority(
                    HandoffError::Fenced
                    | HandoffError::Deadline
                    | HandoffError::RecoveryRequired
                    | HandoffError::RecoveryExhausted,
                ) => ToolError::Cancelled,
                GuardError::Authority(error) => ToolError::Failed(error.to_string()),
            }),
        }
    }

    fn call_refusal(&self, name: &ToolName, context: &ToolContext) -> Option<DispatchOutcome> {
        if context.cancel.is_cancelled() {
            return Some(self.failure(name, ToolStatus::Cancelled, "cancelled".into()));
        }
        self.worker_refusal(name)
    }

    fn worker_refusal(&self, name: &ToolName) -> Option<DispatchOutcome> {
        let (store, claim) = self.worker_claim.as_ref()?;
        store
            .check(claim)
            .err()
            .map(|error| self.failure(name, ToolStatus::Cancelled, error.to_string()))
    }

    /// Records what a call read, where there is a tracker to record it in.
    ///
    /// A poisoned lock drops the record rather than propagating the panic: the
    /// call itself succeeded, and answering the model with a panic because
    /// another thread died mid-record loses the result as well as the record.
    fn remember_read(&self, read: Option<&FileRead>, coverage: Option<ReadCoverage>) {
        let Some(tracker) = self.reads.as_ref() else {
            return;
        };
        let (Some(read), Some(coverage)) = (read, coverage) else {
            return;
        };
        let record = ReadRecord {
            modified: read.modified,
            content_hash: read.content_hash,
            coverage,
        };
        if let Ok(mut tracker) = tracker.lock() {
            tracker.record(read.path.as_path(), record);
        }
    }

    /// Reports a call that did not run, or ran and failed.
    ///
    /// The message goes through the same clearing as a result. A tool that fails
    /// reports why, and the why is assembled from the same command lines and
    /// responses its output would have been, so an unmasked error is the same
    /// leak as an unmasked result.
    ///
    /// A message the dispatcher wrote, such as a structured permission refusal,
    /// is not the tool's output, so the tool's shape never cuts it.
    fn failure(&self, tool: &ToolName, status: ToolStatus, message: String) -> DispatchOutcome {
        self.failure_shaped(tool, status, message, None)
    }

    /// Reports a failure in the tool's own words, cut by the tool's own shape
    /// as its output would have been.
    fn reported_failure(&self, tool: &ToolName, message: String) -> DispatchOutcome {
        self.failure_shaped(tool, ToolStatus::Error, message, self.registry.output_shape(tool))
    }

    fn failure_shaped(
        &self,
        tool: &ToolName,
        status: ToolStatus,
        message: String,
        shape: Option<OutputShape>,
    ) -> DispatchOutcome {
        let mut output = ModelOutput::prepare_shaped(tool, &message, shape, self.limit);
        if output.as_str().trim().is_empty() {
            output = ModelOutput::prepare(tool, &empty_failure_message(tool), self.limit);
        }
        DispatchOutcome {
            status,
            memory: output.memory(),
            content: output.into_string(),
            durable_text: None,
            images: Vec::new(),
            output_fragments: Vec::new(),
            touched_paths: Vec::new(),
            status_detail: None,
            observations: None,
        }
    }

    fn available_names(&self) -> String {
        let names: Vec<&str> = self
            .registry
            .names()
            .map(trogonai_harness_types::ToolName::as_str)
            .collect();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    }
}

/// The complete text of a result the transcript is about to cut, so a session
/// with somewhere to file it can keep the rest readable.
fn truncated_text(content: &str, limit: OutputLimit) -> Option<DurableToolText> {
    (content.len() > limit.max_bytes)
        .then(|| DurableToolText::new(content.to_owned()).ok())
        .flatten()
}

fn retain_output_fragments(
    mut content: String,
    fragments: Vec<ToolOutputFragment>,
    limit: OutputLimit,
) -> (String, Vec<ToolOutputFragment>) {
    const OMITTED: &str = "\n[structured content omitted: result budget]";

    if fragments.is_empty() {
        return (content, fragments);
    }
    let fragment_bytes = serde_json::to_vec(&fragments).map_or(usize::MAX, |encoded| encoded.len());
    let fits = content
        .len()
        .checked_add(fragment_bytes)
        .is_some_and(|total| total <= limit.max_bytes);
    if fits {
        return (content, fragments);
    }
    let notice_end = trogonai_harness_text::backward_boundary(OMITTED, limit.max_bytes.min(OMITTED.len()));
    let notice = &OMITTED[..notice_end];
    let content_end = trogonai_harness_text::backward_boundary(&content, limit.max_bytes.saturating_sub(notice.len()));
    content.truncate(content_end);
    content.push_str(notice);
    (content, Vec::new())
}

/// What [`Dispatcher::admit`] decided about one call.
///
/// `Unknown` is kept apart from `Refused` because they are answered by different layers: an
/// unregistered name may yet be served by a dynamic tool source, while a refusal is final.
#[derive(Debug)]
pub enum Admission<'a> {
    /// No tool by that name is registered here.
    Unknown,
    /// The call will not run, and this is what the model is told.
    Refused(Box<DispatchOutcome>),
    /// The call may run.
    Admitted(AdmittedCall<'a>),
}

/// Receipt that admission finished validation, availability, permission, and
/// execution checks for one exact call. Only [`Dispatcher::admit`] mints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAuthorityProof {
    call: ToolCallId,
    tool: ToolName,
}

impl ToolAuthorityProof {
    fn mint(call: ToolCallId, tool: ToolName) -> Self {
        Self { call, tool }
    }

    /// The call this receipt belongs to.
    #[must_use]
    pub const fn call(&self) -> &ToolCallId {
        &self.call
    }

    /// The tool this receipt belongs to.
    #[must_use]
    pub const fn tool(&self) -> &ToolName {
        &self.tool
    }
}

/// A call that passed every check and has not run yet.
///
/// The borrowed scope keeps approval tied to its caller and execution environment
/// while the call is pending.
pub struct AdmittedCall<'a> {
    tool: &'a dyn Tool,
    arguments: serde_json::Value,
    authority: ToolAuthorityProof,
    scope: AdmittedScope<'a>,
}

struct AdmittedScope<'a> {
    dispatcher: &'a Dispatcher,
    context: &'a ToolContext,
}

impl AdmittedScope<'_> {
    fn matches(&self, dispatcher: &Dispatcher, context: &ToolContext) -> bool {
        std::ptr::eq(self.dispatcher, dispatcher) && std::ptr::eq(self.context, context)
    }
}

impl std::fmt::Debug for AdmittedCall<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdmittedCall")
            .field("tool", &self.tool.spec().name)
            .field("arguments", &self.arguments)
            .finish()
    }
}

impl AdmittedCall<'_> {
    /// What the model asked this tool to do.
    #[must_use]
    pub fn arguments(&self) -> &serde_json::Value {
        &self.arguments
    }

    /// What the model is told about the tool that will run.
    #[must_use]
    pub fn spec(&self) -> &ToolSpec {
        self.tool.spec()
    }

    /// The receipt minted after this call passed admission.
    #[must_use]
    pub const fn authority(&self) -> &ToolAuthorityProof {
        &self.authority
    }
}

impl std::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dispatcher")
            .field("registry", &self.registry)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// Records what a refused web search was going to ask for.
///
/// Only `web_search` is traced this way, and only its `query`: a search phrase
/// is what somebody typed, so it goes through the secret mask and the terminal
/// preview before it reaches a line, and the byte count of the query as sent is
/// recorded beside the preview so a clipped line still says how much was
/// clipped.
///
/// Arguments that do not parse are still worth a line, because a refusal whose
/// arguments are malformed is the interesting case. Arguments that parse into
/// something without a string `query` are not: there is nothing to show, and the
/// refusal itself is recorded elsewhere.
pub fn trace_denied_web_search(tracer: &Tracer, context: TraceContext, call: &ToolCall, reason: DenialReason) {
    if call.name.as_str() != WEB_SEARCH_PERMISSION {
        return;
    }

    let call_id = call.id.as_str();
    let tool_name = call.name.as_str();
    let reason = reason.tag_name();

    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.arguments_json) else {
        trace_event!(
            tracer,
            PERMISSION_TRACE_SCOPE,
            "web_search_denied",
            context,
            "call_id={call_id} tool_name={tool_name} query=<invalid-json> reason={reason}"
        );
        return;
    };
    let Some(query) = arguments.get("query").and_then(serde_json::Value::as_str) else {
        return;
    };

    let masked = mask_secrets(query);
    let preview = terminal_preview(masked.as_str(), MAX_DENIED_QUERY_PREVIEW_BYTES);
    let query_bytes = query.len();
    trace_event!(
        tracer,
        PERMISSION_TRACE_SCOPE,
        "web_search_denied",
        context,
        "call_id={call_id} tool_name={tool_name} query={preview} query_bytes={query_bytes} reason={reason}"
    );
}

#[cfg(test)]
mod tests;
