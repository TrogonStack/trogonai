//! Running one compaction transaction from plan through commit.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::{CancelToken, Clock, Tracer};
use trogonai_harness_output::compaction_activity::{self, Feedback, OperationId, Origin, Outcome, Publication, Stage};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, CompactionSourceOpening, ContextHistoryCut,
};
use trogonai_harness_types::provider::ProviderId;

use crate::compaction_trace::{CompactionJournal, trace_compaction_event, trace_compaction_failure};
use crate::context_compaction::{
    CompactionPolicy, ContextCompactionError, ContextCompactionRequest, ContextCompactionResult, ResultStorage,
    compact, promote_message_results,
};
use crate::context_compaction_commit::{ContextCompactionUnavailableError, commit_context_compaction};
use crate::context_compaction_plan::CompactionContinuation;
use crate::observation::Observation;
use crate::prompt_context::usable_input_tokens;
use crate::prompt_context::{
    CompactionDecision, CompactionPlanInput, CompactionTrigger, MeasurementError, plan_compaction,
};
use crate::runtime_deps::{CompactionCommitError, ContextCompactionCommitEffect};

/// Activity tracking for one compaction transaction.
#[async_trait(?Send)]
pub trait CompactionActivityEffect: Send + Sync {
    /// Opens a compaction operation.
    fn begin(&self, origin: Origin, turn_id: Option<u64>) -> OperationId;
    /// Marks the current stage.
    fn running(&self, operation: OperationId, stage: Stage);
    /// Records how compaction ended.
    fn settle(&self, operation: OperationId, feedback: Feedback);
}

/// Everything one compaction transaction needs from its caller.
#[allow(clippy::type_complexity)]
pub struct ContextCompactionTransactionRequest<'a> {
    /// What triggered compaction.
    pub trigger: CompactionTrigger,
    /// Optional existing operation id.
    pub operation_id: Option<OperationId>,
    /// Where manual/automatic compaction came from.
    pub activity_origin: Option<Origin>,
    /// Optional out-slot for failure provenance.
    pub failure_provenance: Option<&'a mut Option<compaction_activity::ErrorProvenance>>,
    /// Provider route for credential checks.
    pub provider: ProviderId,
    /// Capabilities of the working model.
    pub working_capabilities: Capabilities,
    /// Measured tokens in the live request.
    pub request_tokens: usize,
    /// Tokens in the source being summarized.
    pub source_tokens: usize,
    /// Fixed request whose handoff slot is measured.
    pub continuation: CompactionContinuation,
    /// Active assistant prefix retained beside the summary.
    pub active_prefix: Option<AssistantHistoryTurn>,
    /// Where retained history begins after compaction.
    pub retained_from: Option<ContextHistoryCut>,
    /// Tokens in the newest exchange protected by the plan.
    pub newest_exchange_tokens: usize,
    /// Semantic messages compaction reads.
    pub source_messages: &'a mut [Message],
    /// What the first source message is.
    pub source_opening: CompactionSourceOpening,
    /// How many source messages may still be uncertain.
    pub uncertain_source_message_count: usize,
    /// Where uncertain tool results may be promoted.
    pub result_storage: ResultStorage<'a>,
    /// Compactor model id string.
    pub compaction_model: String,
    /// Compactor capabilities resolved for the summary call.
    pub compactor_capabilities: Capabilities,
    /// Host commit effect, when present.
    pub commit_effect: Option<&'a dyn ContextCompactionCommitEffect>,
    /// Direct history propagation when no commit effect exists.
    pub propagate_history: Option<
        &'a (dyn Fn(trogonai_harness_types::history::HistoryTurn) -> Result<(), CompactionCommitError> + Send + Sync),
    >,
    /// Optional activity tracker.
    pub activity: Option<&'a dyn CompactionActivityEffect>,
    /// Whether the caller asked to stop.
    pub cancel: &'a CancelToken,
    /// Trace context for compaction events.
    pub trace: TraceContext,
    /// Tracer for compaction events.
    pub tracer: &'a Tracer,
    /// Clock for summary calls.
    pub clock: &'a dyn Clock,
    /// Optional always-on compaction journal for `/trace`.
    pub journal: Option<&'a dyn CompactionJournal>,
    /// Where the summary calls are announced as compaction model calls.
    pub observation: Option<&'a Observation>,
    /// Retry budget for summary transport.
    pub retry_count: usize,
    /// Turns removed by this compaction.
    pub removed_turn_count: usize,
    /// Compaction ordinal written into the summary.
    pub compaction_count: usize,
    /// Builds a serialized request body for cost measurement.
    pub measure_body: Arc<dyn Fn(&[Message], &[Message]) -> Option<String> + Send + Sync>,
}

/// What one compaction transaction produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCompactionTransactionResult {
    /// The rendered handoff block.
    pub compacted: ContextCompactionResult,
    /// Handoff token budget that was accepted.
    pub accepted_tokens: usize,
}

/// Why a compaction transaction failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContextCompactionTransactionError {
    /// The caller cancelled before compaction finished.
    #[error("cancelled")]
    Cancelled,
    /// The context exceeds what the model can hold.
    #[error("context capacity exceeded")]
    ContextCapacityExceeded,
    /// Compaction could not run on this host.
    #[error("context compaction unavailable")]
    ContextCompactionUnavailable,
    /// Inner compaction failed.
    #[error(transparent)]
    Compaction(#[from] ContextCompactionError),
    /// Commit failed.
    #[error(transparent)]
    Commit(#[from] CompactionCommitError),
    /// Measurement failed.
    #[error(transparent)]
    Measure(#[from] MeasurementError),
}

impl From<ContextCompactionUnavailableError> for ContextCompactionTransactionError {
    fn from(_: ContextCompactionUnavailableError) -> Self {
        Self::ContextCompactionUnavailable
    }
}

/// Runs one compaction transaction from plan through commit.
pub async fn compact_context_transaction(
    provider: &dyn StreamProvider,
    mut request: ContextCompactionTransactionRequest<'_>,
) -> Result<Option<ContextCompactionTransactionResult>, ContextCompactionTransactionError> {
    if let Some(out) = request.failure_provenance {
        *out = None;
    }

    let operation_id = if let Some(activity) = request.activity {
        request.operation_id.or_else(|| {
            Some(
                activity.begin(
                    request
                        .activity_origin
                        .unwrap_or(if matches!(request.trigger, CompactionTrigger::Manual) {
                            Origin::Manual
                        } else {
                            Origin::Automatic
                        }),
                    request.trace.turn().map(|turn| turn.get()),
                ),
            )
        })
    } else {
        request.operation_id
    };

    let mut stage = Stage::Preparation;
    if let (Some(activity), Some(id)) = (request.activity, operation_id) {
        activity.running(id, stage);
    }

    if request.cancel.is_cancelled() {
        return Err(ContextCompactionTransactionError::Cancelled);
    }

    let initial_plan = CompactionPlanInput {
        trigger: request.trigger,
        capabilities: request.working_capabilities.clone(),
        request_tokens: request.request_tokens,
        source_tokens: request.source_tokens,
        newest_exchange_tokens: request.newest_exchange_tokens,
        protected_tokens: 0,
    };
    let initial_projection = plan_compaction(initial_plan);
    if initial_projection.decision == CompactionDecision::NoOp {
        trace_compaction_event(
            request.journal,
            request.tracer,
            Some(request.clock),
            request.trace,
            "skipped_no_op",
            &format!(
                "trigger={:?} request_tokens={} source_tokens={} usable_tokens={:?} high_water_tokens={:?}",
                request.trigger,
                request.request_tokens,
                request.source_tokens,
                initial_projection.usable_input_tokens,
                initial_projection.high_water_tokens
            ),
        );
        if let (Some(activity), Some(id)) = (request.activity, operation_id) {
            activity.settle(
                id,
                Feedback {
                    outcome: Outcome::NoOp,
                    ..Feedback::default()
                },
            );
        }
        return Ok(None);
    }

    let measure = |instructions: &[Message], messages: &[Message]| (request.measure_body)(instructions, messages);
    let fixed_cost = request
        .continuation
        .measure("", |instructions, messages| measure(instructions, messages))
        .map_err(ContextCompactionTransactionError::Measure)?;
    let plan = plan_compaction(CompactionPlanInput {
        trigger: request.trigger,
        capabilities: request.working_capabilities.clone(),
        request_tokens: request.request_tokens,
        source_tokens: request.source_tokens,
        newest_exchange_tokens: request.newest_exchange_tokens,
        protected_tokens: fixed_cost.estimated_input_tokens,
    });
    let accepted_tokens = plan.accepted_handoff_tokens.ok_or_else(|| {
        trace_compaction_failure(
            request.journal,
            request.tracer,
            Some(request.clock),
            request.trace,
            "capacity_exceeded_at_plan",
            &format!(
                "trigger={:?} request_tokens={} source_tokens={} protected_tokens={} newest_exchange_tokens={} usable_tokens={:?} high_water_tokens={:?} session_target_tokens={:?}",
                request.trigger,
                request.request_tokens,
                request.source_tokens,
                fixed_cost.estimated_input_tokens,
                request.newest_exchange_tokens,
                plan.usable_input_tokens,
                plan.high_water_tokens,
                plan.session_target_tokens
            ),
        );
        ContextCompactionTransactionError::ContextCapacityExceeded
    })?;

    promote_message_results(
        request.source_messages,
        &mut request.result_storage,
        request.uncertain_source_message_count,
    )
    .await?;

    if request.cancel.is_cancelled() {
        return Err(ContextCompactionTransactionError::Cancelled);
    }

    stage = Stage::Summary;
    if let (Some(activity), Some(id)) = (request.activity, operation_id) {
        activity.running(id, stage);
    }

    let policy = if matches!(request.result_storage, ResultStorage::Unavailable) {
        CompactionPolicy::Legacy
    } else {
        CompactionPolicy::AssistantFirst {
            source_opening: request.source_opening,
        }
    };

    let compacted = compact(
        provider,
        request.source_messages,
        &mut request.result_storage,
        ContextCompactionRequest {
            summary_prompt: None,
            cooperative_pulse: None,
            model: trogonai_harness_types::ModelId::new(&request.compaction_model)
                .map_err(|_| ContextCompactionTransactionError::ContextCompactionUnavailable)?,
            retry_count: request.retry_count,
            cancel: request.cancel,
            accepted_tokens,
            max_output_tokens: request.continuation.max_output_tokens,
            deadline: None,
            compactor_input_tokens: usable_input_tokens(&request.compactor_capabilities),
            provider_options: request.continuation.provider_options.clone(),
            usage: None,
            trace: request.trace,
            tracer: request.tracer,
            clock: request.clock,
            policy,
            journal: request.journal,
            retained_context: request.continuation.messages.as_slice(),
            observation: request.observation,
            telemetry: None,
            network: None,
            cached_prefix: None,
        },
    )
    .await?;

    stage = Stage::Validation;
    if let (Some(activity), Some(id)) = (request.activity, operation_id) {
        activity.running(id, stage);
    }
    if request.cancel.is_cancelled() {
        return Err(ContextCompactionTransactionError::Cancelled);
    }

    let candidate_cost = request
        .continuation
        .measure(&compacted.handoff, |instructions, messages| {
            measure(instructions, messages)
        })
        .map_err(ContextCompactionTransactionError::Measure)?;
    if candidate_cost.estimated_input_tokens > fixed_cost.estimated_input_tokens.saturating_add(accepted_tokens) {
        trace_compaction_failure(
            request.journal,
            request.tracer,
            Some(request.clock),
            request.trace,
            "candidate_over_capacity",
            &format!(
                "trigger={:?} candidate_tokens={} fixed_tokens={} accepted_tokens={} handoff_bytes={}",
                request.trigger,
                candidate_cost.estimated_input_tokens,
                fixed_cost.estimated_input_tokens,
                accepted_tokens,
                compacted.handoff.len()
            ),
        );
        return Err(ContextCompactionTransactionError::ContextCapacityExceeded);
    }

    stage = Stage::Publication;
    if let (Some(activity), Some(id)) = (request.activity, operation_id) {
        activity.running(id, stage);
    }

    commit_context_compaction(
        request.commit_effect,
        request.propagate_history,
        CompactedSummaryHistoryTurn::new(
            compacted.handoff.clone(),
            request.removed_turn_count,
            request.compaction_count,
        ),
        request.active_prefix,
        request.retained_from,
    )
    .await?;
    trace_compaction_event(
        request.journal,
        request.tracer,
        Some(request.clock),
        request.trace,
        "installed",
        &format!(
            "trigger={:?} removed_turns={} compaction_count={} handoff_bytes={} accepted_tokens={}",
            request.trigger,
            request.removed_turn_count,
            request.compaction_count,
            compacted.handoff.len(),
            accepted_tokens
        ),
    );

    if let (Some(activity), Some(id)) = (request.activity, operation_id) {
        activity.settle(
            id,
            Feedback {
                outcome: Outcome::Succeeded,
                stage: Stage::Publication,
                publication: Publication::Committed,
                ..Feedback::default()
            },
        );
    }

    Ok(Some(ContextCompactionTransactionResult {
        compacted,
        accepted_tokens,
    }))
}
