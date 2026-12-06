//! Pure helpers for managed model-facing subagent execution.

use std::fmt::Write as _;

use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::history_turn_work_id;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::recovery::ModelFailureDiagnostic;
use trogonai_harness_types::{ModelId, SessionId, SubagentStatus, UnixMillis, WorkId};

use crate::child_limit::ChildLimit;
use crate::live_metrics::Snapshot as LiveMetricsSnapshot;

use crate::child_state::{ActiveWork, Child, MAX_CHILDREN, Phase, Registry, RegistryError, WorkOutcome};
use crate::model_contract::{
    ManagedChildPhase, ManagedSnapshot, ModelCatalogMatch, ModelContractResult, ModelRequest, Plan,
    STEERING_PENDING_RESULT, encode_result_alloc, feedback_result, plan, request_fingerprint,
};
use crate::text::RootUserEvidence;
use crate::tool_host::options::{Defaults, ExecuteOptions};
use trogonai_harness_tooling::subagent_label::SteeringDelivery;

mod constants;

use constants::MAX_YIELDED_CHILDREN;
pub use constants::TERMINAL_WAIT_PULSE_MS;

/// Why a steering continuation could not be retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RetainYieldedError {
    /// The runtime already tracks the maximum number of continuations.
    #[error("too many yielded children")]
    TooMany,
}

/// Why a captured continuation could not be preserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum CaptureYieldedError {
    /// The remembered work id no longer matches the child registry.
    #[error("stale work")]
    StaleWork,
}

/// What a managed execution hands back to its caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedExecutionResult {
    /// Whether the child reached a success outcome.
    pub success: bool,
    /// The encoded answer the caller reads.
    pub body: String,
    /// The final status snapshot for terminal presentation, when a publisher ran.
    pub final_status: Option<SubagentStatus>,
}

/// What phase a supervised child was in when it was observed.
pub type ManagedPhase = Phase;

/// How a supervised child's run ended.
pub type ManagedTerminalOutcome = WorkOutcome;

/// What a managed supervisor saw when a child settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedObservation {
    /// Where the child was in its lifecycle when it was read.
    pub phase: ManagedPhase,
    /// How the run ended, when it had ended.
    pub outcome: Option<ManagedTerminalOutcome>,
    /// Why the run failed, when it did.
    pub failure: Option<ModelFailureDiagnostic>,
    /// Live metrics sampled when the observation was taken.
    pub metrics: LiveMetricsSnapshot,
}

/// Whether managed work may start, or why it may not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedAdmission {
    /// The child is ready to run the requested work.
    Ready {
        /// Which child was admitted.
        child_id: SessionId,
    },
    /// Feedback should be delivered to the child's active work.
    Feedback {
        /// Which child should receive the feedback.
        child_id: SessionId,
        /// Which work generation the feedback targets.
        work_id: WorkId,
    },
    /// The operation already finished and can be answered from observation alone.
    Completed {
        /// Which child finished.
        child_id: SessionId,
        /// What was observed when it settled.
        observation: ManagedObservation,
    },
    /// The request was refused before work could start.
    Rejected {
        /// Which child the refusal is about, when one exists.
        child_id: Option<SessionId>,
        /// The stable refusal code the caller encodes.
        code: &'static str,
    },
}

/// The document a model-facing managed call is answered with.
pub type ModelAnswer = ModelContractResult;

/// Work a caller asked to retain until a steering child finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YieldedWork {
    /// The child the work belongs to.
    pub child_id: SessionId,
    /// The unit of work within that child.
    pub work_id: WorkId,
    /// How much encoded result the caller can carry back.
    pub max_result_bytes: usize,
    /// The saved result, once the child has one.
    pub result: Option<ManagedExecutionResult>,
    /// Whether the caller has already been handed this result.
    pub delivered: bool,
}

/// One yielded item handed back to a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YieldedResult {
    /// The child the work belongs to.
    pub child_id: SessionId,
    /// The unit of work within that child.
    pub work_id: WorkId,
    /// The encoded answer.
    pub body: String,
    /// How much encoded result the caller could carry back.
    pub max_result_bytes: usize,
    /// Whether the caller has already been handed this result.
    pub delivered: bool,
    /// Orders feedback receipts after ordinary continuations.
    pub receipt_sequence: u64,
}

/// Overrides a managed request may carry for a new child session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DefaultsOverride<'borrow> {
    /// The model to seed the child with, when the request named one.
    pub model: Option<&'borrow ModelId>,
    /// The effort to seed the child with, when the request named one.
    pub effort: Option<ReasoningEffort>,
}

/// Resolves the defaults used to seed a new child session. When the override
/// passed catalog resolution, `resolved_model` is the canonical catalog ID and
/// wins over the raw override text.
///
/// The returned value borrows `override.model` from the request; both the request and the
/// original defaults must outlive the result.
#[must_use]
pub fn effective_defaults(
    defaults: &Defaults,
    override_: &DefaultsOverride<'_>,
    resolved_model: Option<&ModelId>,
) -> Defaults {
    Defaults {
        provider: defaults.provider,
        model: override_.model.map_or_else(
            || defaults.model.clone(),
            |raw| resolved_model.cloned().unwrap_or_else(|| raw.clone()),
        ),
        effort: override_.effort.clone().unwrap_or_else(|| defaults.effort.clone()),
        fast_mode: defaults.fast_mode,
        service_tier: defaults.service_tier,
        conversation_language: defaults.conversation_language.clone(),
    }
}

/// What resolving a creation-time model override decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideModelResolution {
    /// The override is accepted; the canonical catalog ID, when resolution
    /// changed it, or [`None`] to keep the raw override (or none was given).
    Accepted(Option<ModelId>),
    /// The override must be rejected before any child is created.
    Rejected(ModelContractResult),
}

/// Resolves a creation-time model override against the model catalog before
/// any child session exists, so an unknown or ambiguous name fails fast with
/// actionable guidance instead of dying in the child after a wasted gateway
/// request. Without a resolver (or a ready catalog) the raw override passes
/// through and the gateway remains the final arbiter.
#[must_use]
pub fn resolve_override_model(
    provider: trogonai_harness_types::ProviderId,
    raw_model: Option<&str>,
    resolver: Option<&dyn crate::tool_host::options::ModelOverrideResolver>,
) -> OverrideModelResolution {
    let Some(raw_model) = raw_model else {
        return OverrideModelResolution::Accepted(None);
    };
    // Only the gateway catalog is an authoritative model list. Configured
    // providers (OpenAI-compatible endpoints) accept arbitrary model IDs, so
    // overrides for those children pass through to the provider.
    if provider != trogonai_harness_types::ProviderId::Gateway {
        return OverrideModelResolution::Accepted(None);
    }
    let Some(resolver) = resolver else {
        return OverrideModelResolution::Accepted(None);
    };
    match resolver.resolve(raw_model) {
        ModelCatalogMatch::NoCatalog => OverrideModelResolution::Accepted(None),
        ModelCatalogMatch::Matched(id) => OverrideModelResolution::Accepted(Some(id)),
        ModelCatalogMatch::Ambiguous(candidates) => OverrideModelResolution::Rejected(ModelContractResult {
            ok: false,
            result: Some(model_override_failure_message(
                FailureKind::Ambiguous,
                raw_model,
                &candidates,
            )),
            error_code: Some("ambiguous_model".to_owned()),
            pending: false,
            delivery: None,
        }),
        ModelCatalogMatch::Unknown(candidates) => OverrideModelResolution::Rejected(ModelContractResult {
            ok: false,
            result: Some(model_override_failure_message(
                FailureKind::Unknown,
                raw_model,
                &candidates,
            )),
            error_code: Some("unknown_model".to_owned()),
            pending: false,
            delivery: None,
        }),
    }
}

/// Which guidance [`model_override_failure_message`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Ambiguous,
    Unknown,
}

/// Builds the parent-facing guidance for a rejected model override.
fn model_override_failure_message(kind: FailureKind, raw_model: &str, candidates: &[ModelId]) -> String {
    let mut out = String::new();
    match kind {
        FailureKind::Ambiguous => {
            let _ = write!(out, "model override '{raw_model}' matches multiple catalog models: ");
            for (index, candidate) in candidates.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(candidate.as_str());
            }
            out.push_str(". Retry with an exact catalog model ID.");
        }
        FailureKind::Unknown => {
            let _ = write!(out, "unknown model override '{raw_model}'");
            if candidates.is_empty() {
                out.push_str("; no catalog model names match it.");
            } else {
                out.push_str(". Closest catalog matches: ");
                for (index, candidate) in candidates.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(candidate.as_str());
                }
                out.push('.');
            }
            out.push_str(" Use an exact catalog model ID, or omit model to inherit the parent's model.");
        }
    }
    out
}

/// The assistant text committed for one unit of work, if any.
#[must_use]
pub fn assistant_text_for_work<'history>(history: &'history [HistoryTurn], work_id: &str) -> Option<&'history str> {
    for turn in history.iter().rev() {
        let Some(candidate_work_id) = history_turn_work_id(turn) else {
            continue;
        };
        if candidate_work_id.as_str() != work_id {
            continue;
        }
        return match turn {
            HistoryTurn::Assistant(value) => Some(value.assistant.as_str()),
            HistoryTurn::Interrupted(value) => Some(value.assistant.as_deref().unwrap_or("")),
            HistoryTurn::CompactedSummary(_) => None,
        };
    }
    None
}

/// Builds the failure text a managed terminal result may carry.
#[must_use]
pub fn format_failed_result(failure: Option<&str>, partial: Option<&str>) -> String {
    let reason = failure.unwrap_or("failure reason unavailable");
    let text = partial.unwrap_or("");
    let mut rendered =
        format!("Subagent failed: {reason}. Earlier tool calls may have completed; their effects are not rolled back.");
    if !text.is_empty() {
        let _ = write!(rendered, "\n\nPartial result:\n{text}");
    }
    rendered
}

/// Projects one managed observation into the model-facing answer shape.
#[must_use]
pub fn terminal_result(observation: &ManagedObservation, result: Option<&str>) -> ModelAnswer {
    let Some(outcome) = observation.outcome else {
        return ModelAnswer {
            ok: false,
            result: result.map(str::to_owned),
            error_code: Some("child_result_unavailable".to_owned()),
            ..ModelAnswer::default()
        };
    };
    match outcome {
        WorkOutcome::Completed => {
            if result.is_some() {
                ModelAnswer {
                    ok: true,
                    result: result.map(str::to_owned),
                    ..ModelAnswer::default()
                }
            } else {
                ModelAnswer {
                    ok: false,
                    error_code: Some("child_result_unavailable".to_owned()),
                    ..ModelAnswer::default()
                }
            }
        }
        WorkOutcome::Failed => ModelAnswer {
            ok: false,
            result: result.map(str::to_owned),
            error_code: Some("child_failed".to_owned()),
            ..ModelAnswer::default()
        },
        WorkOutcome::Cancelled => ModelAnswer {
            ok: false,
            result: result.map(str::to_owned),
            error_code: Some("child_cancelled".to_owned()),
            ..ModelAnswer::default()
        },
        WorkOutcome::Interrupted => ModelAnswer {
            ok: false,
            result: result.map(str::to_owned),
            error_code: Some("child_interrupted".to_owned()),
            ..ModelAnswer::default()
        },
    }
}

/// In-memory registry of steering continuations a parent turn is waiting on.
#[derive(Debug, Default)]
pub struct YieldedWorkRegistry {
    items: Vec<YieldedWork>,
}

impl YieldedWorkRegistry {
    /// Whether any undelivered continuation belongs to one child.
    #[must_use]
    pub fn has_yielded_child(&self, child_id: &SessionId) -> bool {
        self.items
            .iter()
            .any(|item| !item.delivered && item.child_id.as_str() == child_id.as_str())
    }

    /// Remembers one continuation until the parent turn finishes.
    ///
    /// # Errors
    ///
    /// Returns [`RetainYieldedError::TooMany`] when the registry is full, and
    /// silently succeeds when the work id is already tracked.
    pub fn retain_yielded(
        &mut self,
        child_id: SessionId,
        work_id: WorkId,
        max_result_bytes: usize,
        capacity: usize,
    ) -> Result<(), RetainYieldedError> {
        if self.items.iter().any(|item| item.work_id.as_str() == work_id.as_str()) {
            return Ok(());
        }
        if self.items.len() >= capacity {
            return Err(RetainYieldedError::TooMany);
        }
        self.items.push(YieldedWork {
            child_id,
            work_id,
            max_result_bytes,
            result: None,
            delivered: false,
        });
        Ok(())
    }

    /// Whether `work_id` could be retained under `capacity` without refusal.
    ///
    /// Lets a caller refuse before it commits to starting work, instead of
    /// learning from [`Self::retain_yielded`] after the child is already admitted.
    #[must_use]
    pub fn has_room_for(&self, work_id: &str, capacity: usize) -> bool {
        self.items.len() < capacity || self.items.iter().any(|item| item.work_id.as_str() == work_id)
    }

    /// Drops one remembered continuation and any captured body.
    pub fn remove_yielded(&mut self, child_id: &SessionId, work_id: &str) {
        let Some(index) = self
            .items
            .iter()
            .position(|item| item.child_id.as_str() == child_id.as_str() && item.work_id.as_str() == work_id)
        else {
            return;
        };
        self.items.remove(index);
    }

    /// Whether any completed continuation has not yet been delivered.
    #[must_use]
    pub fn has_pending_yielded(&self) -> bool {
        self.items.iter().any(|item| !item.delivered)
    }

    /// Marks one continuation as delivered to the caller.
    pub fn acknowledge_yielded(&mut self, child_id: &SessionId, work_id: &str) {
        for item in &mut self.items {
            if item.delivered || item.child_id.as_str() != child_id.as_str() || item.work_id.as_str() != work_id {
                continue;
            }
            item.delivered = true;
            return;
        }
    }

    /// Every continuation currently remembered.
    #[must_use]
    pub fn items(&self) -> &[YieldedWork] {
        &self.items
    }

    /// Mutable access for the runtime that fills captured bodies.
    #[must_use]
    pub fn items_mut(&mut self) -> &mut [YieldedWork] {
        &mut self.items
    }

    /// Removes one captured result from the registry.
    #[must_use]
    pub fn take_result(&mut self, child_id: &SessionId, work_id: &str) -> Option<ManagedExecutionResult> {
        let index = self
            .items
            .iter()
            .position(|item| item.child_id.as_str() == child_id.as_str() && item.work_id.as_str() == work_id)?;
        self.items.remove(index).result
    }
}

/// Encodes one model-facing answer as JSON.
#[must_use]
pub fn encode_model_answer(answer: &ModelAnswer) -> String {
    encode_result_alloc(answer)
}

/// Wraps one model-facing answer in the managed execution envelope.
#[must_use]
pub fn encode_managed_execution(answer: &ModelAnswer) -> ManagedExecutionResult {
    ManagedExecutionResult {
        success: answer.ok,
        body: encode_model_answer(answer),
        final_status: None,
    }
}

/// Whether the caller id matches the root the runtime answers for.
#[must_use]
pub fn managed_caller_is_root(caller_id: &SessionId, root_id: &SessionId) -> bool {
    caller_id.as_str() == root_id.as_str()
}

/// Encodes one managed refusal with a stable error code.
///
/// A refusal that names a [`ChildLimit`] carries that limit's guidance as its result, because
/// the managed body is what the model reads and the code alone does not say what to do next.
#[must_use]
pub fn managed_error_result(error_code: &'static str) -> ManagedExecutionResult {
    encode_managed_execution(&ModelAnswer {
        ok: false,
        error_code: Some(error_code.to_owned()),
        result: ChildLimit::from_code(error_code).map(|limit| limit.guidance().to_owned()),
        ..ModelAnswer::default()
    })
}

/// Encodes the refusal for a run that asked for a worktree it cannot have.
///
/// The reason rides as the result, the way a [`ChildLimit`] refusal carries its
/// guidance, because the managed body is what the model reads.
#[must_use]
pub fn managed_isolation_refusal(
    why: &trogonai_harness_workspace::worktree::IsolationUnavailableError,
) -> ManagedExecutionResult {
    encode_managed_execution(&ModelAnswer {
        ok: false,
        error_code: Some(crate::child_worktree::ISOLATION_UNAVAILABLE.to_owned()),
        result: Some(crate::child_worktree::isolation_refusal_reason(why)),
        ..ModelAnswer::default()
    })
}

/// Encodes the caller-unavailable refusal from `Runtime.executeManaged`.
#[must_use]
pub fn managed_caller_unavailable_result() -> ManagedExecutionResult {
    managed_error_result("caller_unavailable")
}

/// Encodes a refusal for one observation error.
#[must_use]
pub fn managed_observation_failure(error: ManagedObservationError) -> ManagedExecutionResult {
    managed_error_result(error.error_code())
}

/// Encodes one steering-yield answer for a parent turn waiting on a child.
#[must_use]
pub fn encode_steering_pending(child_id: &SessionId, work_id: &str) -> ManagedExecutionResult {
    encode_managed_execution(&steering_pending_answer(child_id, work_id))
}

/// The session a managed child starts life as.
///
/// The create path uses [`crate::tool_host::fresh_child_state`] instead because a create
/// command carries its own configuration.
#[must_use]
pub fn fresh_managed_child_state(
    child_id: SessionId,
    workspace_root: WorkspaceRoot,
    work_id: WorkId,
    defaults: &Defaults,
    now: UnixMillis,
) -> DurableSessionState {
    let preferences = DurableSessionPreferences {
        provider: None,
        model: defaults.model.clone(),
        effort: defaults.effort.clone(),
        fast_mode: defaults.fast_mode,
        service_tier: defaults.service_tier,
    };
    let mut state = DurableSessionState::new(child_id, workspace_root, now, preferences);
    state.conversation_language = defaults.conversation_language.clone();
    state.last_subagent_work_id = Some(work_id);
    state.subagent_child = true;
    state
}

/// Builds a ready admission for one child.
#[must_use]
pub fn managed_admission_ready(child_id: SessionId) -> ManagedAdmission {
    ManagedAdmission::Ready { child_id }
}

/// Builds a rejected admission for one child.
#[must_use]
pub fn managed_admission_rejected(child_id: Option<SessionId>, code: &'static str) -> ManagedAdmission {
    ManagedAdmission::Rejected { child_id, code }
}

/// Builds the active work one managed admission will queue.
#[must_use]
pub fn make_managed_work(operation_id: &str, request: &ModelRequest, options: &ExecuteOptions) -> ActiveWork {
    let message = match request {
        ModelRequest::Run { task, .. } => task.clone(),
        ModelRequest::Message { message, .. } => message.clone(),
    };
    let (root_user_intent_context, root_user_messages, root_user_evidence_complete) = root_user_fields(
        options.root_user_intent_context.as_ref(),
        options.root_user_evidence.as_ref(),
    );
    ActiveWork {
        id: operation_id.to_owned(),
        request_fingerprint: request_fingerprint(request),
        message,
        root_user_intent_context,
        root_user_messages,
        root_user_evidence_complete,
        permission_mode: options.parent_permission_mode,
        created_at_ms: options.timestamp_ms.as_millis(),
    }
}

/// Why a managed observation could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedObservationError {
    /// The child is no longer reachable.
    ChildUnavailable,
    /// The child's durable state could not be read.
    StateUnavailable,
}

impl ManagedObservationError {
    /// The stable refusal code the model-facing path encodes.
    #[must_use]
    pub const fn error_code(self) -> &'static str {
        match self {
            Self::ChildUnavailable => "child_unavailable",
            Self::StateUnavailable => "state_unavailable",
        }
    }
}

/// Whether a managed child is still running from the caller's point of view.
#[must_use]
pub fn managed_work_still_running(phase: Phase) -> bool {
    matches!(phase, Phase::Running | Phase::AwaitingApproval)
}

/// The pending answer a steering parent turn yields while a child still runs.
#[must_use]
pub fn steering_pending_answer(child_id: &SessionId, work_id: &str) -> ModelAnswer {
    ModelAnswer {
        ok: true,
        pending: true,
        result: Some(format!(
            "{STEERING_PENDING_RESULT}\nchild_id={}\nwork_id={work_id}",
            child_id.as_str()
        )),
        ..ModelAnswer::default()
    }
}

/// Every captured steering continuation the caller may inspect.
///
/// Waiting on a child to settle belongs to the runtime in `trogonai-harness-agent`; this
/// collects what is already known.
#[must_use]
pub fn collect_yielded_results(items: &[YieldedWork]) -> Vec<YieldedResult> {
    items
        .iter()
        .filter_map(|item| {
            Some(YieldedResult {
                child_id: item.child_id.clone(),
                work_id: item.work_id.clone(),
                body: item.result.as_ref()?.body.clone(),
                max_result_bytes: item.max_result_bytes,
                delivered: item.delivered,
                receipt_sequence: 0,
            })
        })
        .collect()
}

/// Appends encoded feedback receipts after captured continuations.
#[must_use]
pub fn append_feedback_yielded_results(
    mut results: Vec<YieldedResult>,
    updates: &[crate::managed_owner::FeedbackUpdate],
    max_result_bytes: usize,
) -> Vec<YieldedResult> {
    for update in updates {
        results.push(YieldedResult {
            child_id: update.child_id.clone(),
            work_id: WorkId::new(update.operation_id.as_str())
                .expect("operation ids used for feedback are valid work ids"),
            body: encode_result_alloc(&feedback_result(update.delivery)),
            max_result_bytes,
            delivered: false,
            receipt_sequence: steering_receipt_sequence(update.delivery),
        });
    }
    results
}

/// Maps one delivery state to the sequence callers acknowledge with.
#[must_use]
pub fn steering_receipt_sequence(delivery: SteeringDelivery) -> u64 {
    match delivery {
        SteeringDelivery::Queued => 1,
        SteeringDelivery::Applied => 2,
        SteeringDelivery::NotApplied => 3,
    }
}

/// Decodes one acknowledgement sequence back into a delivery state.
#[must_use]
pub fn steering_delivery_from_sequence(sequence: u64) -> Option<SteeringDelivery> {
    match sequence {
        1 => Some(SteeringDelivery::Queued),
        2 => Some(SteeringDelivery::Applied),
        3 => Some(SteeringDelivery::NotApplied),
        _ => None,
    }
}

/// Preserves an undelivered continuation before a child advances work.
pub fn capture_prior_yielded(
    registry: &mut YieldedWorkRegistry,
    child: &Child,
    assistant_text: Option<&str>,
) -> Result<(), CaptureYieldedError> {
    for item in registry.items_mut() {
        if item.delivered || item.result.is_some() || item.child_id.as_str() != child.id.as_str() {
            continue;
        }
        let Some(last_work_id) = child.last_work_id.as_deref() else {
            return Err(CaptureYieldedError::StaleWork);
        };
        if item.work_id.as_str() != last_work_id {
            return Err(CaptureYieldedError::StaleWork);
        }
        item.result = Some(complete_managed_result(
            &ManagedObservation {
                phase: child.phase,
                outcome: child.last_outcome,
                failure: child.last_failure.clone(),
                metrics: LiveMetricsSnapshot::default(),
            },
            assistant_text,
        ));
    }
    Ok(())
}

/// Takes one captured continuation out of the registry.
#[must_use]
pub fn take_captured_result(
    registry: &mut YieldedWorkRegistry,
    child_id: &SessionId,
    work_id: &str,
) -> Option<ManagedExecutionResult> {
    registry.take_result(child_id, work_id)
}

/// Default capacity for steering continuations on a parent turn.
#[must_use]
pub const fn default_yielded_capacity(steering_worker: bool) -> usize {
    if steering_worker {
        MAX_YIELDED_CHILDREN
    } else {
        MAX_CHILDREN
    }
}

/// Whether the root has room for one more child to start a turn.
///
/// The caller counts what is running, because only it sees every path that starts a turn;
/// admission decides which requests that count applies to, because only it knows whether a
/// request starts a turn or steers one already running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunningCapacity {
    /// One more child may start.
    Available,
    /// Starting another child would exceed the root's running cap.
    Exhausted,
}

/// Why managed admission could not mutate the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AdmitManagedWorkError {
    /// The registry refused the change.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// Decides whether one managed request may start and mutates the registry when it may.
///
/// Creating the child session and saving the registry stay with the runtime caller; this
/// function owns the admission rules and the in-memory registry updates they require.
///
/// `new_child_id` is consumed only when a run or a first message to a new persistent agent
/// creates a child.
///
/// `running` is consulted only where the request would start a new turn. Feedback to a child
/// already running and the replay of an operation already admitted go ahead regardless, since
/// neither adds a running child.
///
/// A registry that is full, and a root at its running cap, are answered as
/// [`ManagedAdmission::Rejected`] under the matching [`ChildLimit`] code rather than as an
/// error, so the model is told it cannot get past them by sending the same call again.
///
/// # Errors
///
/// [`AdmitManagedWorkError`] when the registry refuses a change for any other reason.
#[allow(clippy::too_many_arguments)]
pub fn admit_managed_work(
    registry: &mut Registry,
    request: &ModelRequest,
    operation_id: &str,
    active: ActiveWork,
    new_child_id: SessionId,
    running: RunningCapacity,
    has_yielded_child: impl Fn(&SessionId) -> bool,
    capture_prior: impl FnOnce(&Child) -> Result<(), CaptureYieldedError>,
) -> Result<ManagedAdmission, AdmitManagedWorkError> {
    let fingerprint = request_fingerprint(request);
    if let Some(existing) = registry.find_by_operation(operation_id) {
        return Ok(admit_existing_operation(existing, operation_id, fingerprint));
    }

    match request {
        ModelRequest::Run { .. } => {
            if running == RunningCapacity::Exhausted {
                return Ok(limit_rejected(None, ChildLimit::RunningChildren));
            }
            if let Err(error) = registry.append_one_off(new_child_id.as_str(), active) {
                return capacity_or_error(error);
            }
            let child_id = registry
                .children
                .last()
                .map(|child| child.id.clone())
                .expect("append_one_off adds one child");
            Ok(managed_admission_ready(child_id))
        }
        ModelRequest::Message {
            agent, instructions, ..
        } => {
            let existing = registry.find_persistent(agent).map(|child| child.id.clone());
            if let Some(child_id) = existing {
                return admit_persistent_message(
                    registry,
                    child_id,
                    agent,
                    instructions.as_deref(),
                    active,
                    request,
                    running,
                    has_yielded_child,
                    capture_prior,
                );
            }
            if running == RunningCapacity::Exhausted {
                return Ok(limit_rejected(None, ChildLimit::RunningChildren));
            }
            if let Err(error) = registry.append_persistent(
                new_child_id.as_str(),
                agent,
                instructions.as_deref().unwrap_or(""),
                active,
            ) {
                return capacity_or_error(error);
            }
            let child_id = registry
                .children
                .last()
                .map(|child| child.id.clone())
                .expect("append_persistent adds one child");
            Ok(managed_admission_ready(child_id))
        }
    }
}

/// Builds an admission rejected at one of the root's [`ChildLimit`]s.
#[must_use]
pub fn limit_rejected(child_id: Option<SessionId>, limit: ChildLimit) -> ManagedAdmission {
    managed_admission_rejected(child_id, limit.code())
}

/// A full registry is the model's to hear about; any other refusal stays an error.
fn capacity_or_error(error: RegistryError) -> Result<ManagedAdmission, AdmitManagedWorkError> {
    match error {
        RegistryError::CapacityExceeded => Ok(limit_rejected(None, ChildLimit::ChildCount)),
        other => Err(other.into()),
    }
}

fn admit_existing_operation(existing: &Child, operation_id: &str, fingerprint: ContentHash) -> ManagedAdmission {
    let Some(observed) = Registry::operation_fingerprint(existing, operation_id) else {
        return managed_admission_rejected(Some(existing.id.clone()), "operation_conflict");
    };
    if observed != fingerprint {
        return managed_admission_rejected(Some(existing.id.clone()), "operation_conflict");
    }
    if existing
        .last_work_id
        .as_deref()
        .is_some_and(|work_id| work_id == operation_id)
    {
        return ManagedAdmission::Completed {
            child_id: existing.id.clone(),
            observation: observation_from_child(existing),
        };
    }
    managed_admission_ready(existing.id.clone())
}

#[allow(clippy::too_many_arguments)]
fn admit_persistent_message(
    registry: &mut Registry,
    child_id: SessionId,
    agent: &str,
    instructions: Option<&str>,
    active: ActiveWork,
    request: &ModelRequest,
    running: RunningCapacity,
    has_yielded_child: impl Fn(&SessionId) -> bool,
    capture_prior: impl FnOnce(&Child) -> Result<(), CaptureYieldedError>,
) -> Result<ManagedAdmission, AdmitManagedWorkError> {
    if request.override_().present() {
        return Ok(managed_admission_rejected(Some(child_id), "override_after_create"));
    }
    let Some(child) = registry.find_by_id(child_id.as_str()) else {
        return Ok(managed_admission_rejected(Some(child_id), "child_unavailable"));
    };
    let snapshot = ManagedSnapshot {
        kind: crate::model_contract::ManagedChildKind::Persistent,
        phase: managed_phase(child.phase),
    };
    match plan(request.clone(), Some(snapshot)) {
        Plan::SteerPersistent => {
            let Some(active_work) = child.active.as_ref() else {
                return Ok(managed_admission_rejected(Some(child_id), "state_unavailable"));
            };
            return Ok(ManagedAdmission::Feedback {
                child_id,
                work_id: WorkId::new(active_work.id.clone())
                    .unwrap_or_else(|_| WorkId::new("active-work").expect("the fallback work id is valid")),
            });
        }
        Plan::Reject(code) => {
            return Ok(managed_admission_rejected(Some(child_id), code.as_str()));
        }
        Plan::ContinuePersistent => {}
        Plan::CreateOneOff | Plan::CreatePersistent => unreachable!("persistent child exists"),
    }
    // Only here, after steering has been ruled out: continuing an idle child starts a turn.
    if running == RunningCapacity::Exhausted {
        return Ok(limit_rejected(Some(child_id), ChildLimit::RunningChildren));
    }
    if has_yielded_child(&child_id) {
        capture_prior(child).map_err(|_| RegistryError::StaleWork)?;
    }
    let started = registry.start_persistent_work(agent, instructions, active)?;
    Ok(managed_admission_ready(started.id.clone()))
}

fn managed_phase(phase: Phase) -> ManagedChildPhase {
    match phase {
        Phase::Idle => ManagedChildPhase::Idle,
        Phase::Running => ManagedChildPhase::Running,
        Phase::AwaitingApproval => ManagedChildPhase::AwaitingApproval,
        Phase::Interrupted => ManagedChildPhase::Interrupted,
        Phase::Finished => ManagedChildPhase::Finished,
    }
}

fn observation_from_child(child: &Child) -> ManagedObservation {
    ManagedObservation {
        phase: child.phase,
        outcome: child.last_outcome,
        failure: child.last_failure.clone(),
        metrics: LiveMetricsSnapshot::default(),
    }
}

/// Encodes one settled managed observation as the caller's result envelope.
///
/// The caller loads assistant text from the child's history; this function only reduces what
/// was observed into the model-facing answer.
#[must_use]
pub fn complete_managed_result(
    observation: &ManagedObservation,
    assistant_text: Option<&str>,
) -> ManagedExecutionResult {
    let failure_text = observation.outcome.and_then(|outcome| {
        if outcome != WorkOutcome::Failed {
            return None;
        }
        Some(format_failed_result(
            observation.failure.as_ref().map(ModelFailureDiagnostic::as_str),
            assistant_text,
        ))
    });
    let answer = terminal_result(observation, failure_text.as_deref().or(assistant_text));
    encode_managed_execution(&answer)
}

fn root_user_fields(
    intent: Option<&RootUserContext>,
    evidence: Option<&RootUserEvidence>,
) -> (String, Vec<String>, bool) {
    let root_user_intent_context = intent.map(RootUserContext::as_str).unwrap_or("").to_owned();
    let root_user_messages = evidence
        .map(RootUserEvidence::messages)
        .map(|messages| messages.to_vec())
        .unwrap_or_default();
    let root_user_evidence_complete = evidence.is_some();
    (
        root_user_intent_context,
        root_user_messages,
        root_user_evidence_complete,
    )
}

#[cfg(test)]
mod tests;
