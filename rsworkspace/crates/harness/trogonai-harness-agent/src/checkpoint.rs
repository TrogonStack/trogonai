//! What an interrupted turn writes down, and what a resumed one reads back.
//!
//! The recovery policy in [`crate::recovery`] decides what to do about a failed
//! provider request. This module is the other half: it turns that decision into
//! something durable, and turns a restored record back into a decision, so a
//! turn resumed after a restart continues where it stopped instead of starting
//! over.

use std::num::{NonZeroU64, NonZeroUsize};

use trogonai_harness_gateway::HttpStatus;
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::{TraceContext, Tracer, preview};
use trogonai_harness_host::trace_event;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{
    CredentialAccountId, CredentialAuthority, CredentialSource, Disposition, FinishReason, Message,
    ModelFailureDiagnostic, ModelId, ModelRecoveryAction, ModelRecoveryCause, ModelRecoveryRequiredAction, Provenance,
    ProviderCompletion, ProviderId, ToolAdmission, ToolStatus,
};

use crate::execution_memory::ExecutionMemoryError;
use crate::recovery::{AttemptState, FailureCause, RequiredAction, Strategy, ToolEvidence, should_disable_fast_route};
use crate::runtime_deps::{CheckpointNotKeptError, RecoveryCheckpointStore};
use crate::runtime_execution_memory::build_execution_memory;

pub use crate::constants::{AGENT_TRACE_SCOPE, ROUTE_FAILURE_DETAIL_BYTES};
use crate::constants::{
    CONFIRMED_TOOL_RECOVERY_INSTRUCTION, RECONCILE_TOOL_RECOVERY_INSTRUCTION, RETRY_RECOVERY_INSTRUCTION,
    TOOL_RECOVERY_INSTRUCTION,
};

/// How far a provider response got before it was cut off.
///
/// This is what makes a failure replayable or not: text already shown to a
/// person, or a tool already started, cannot be taken back by asking again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamProgress {
    /// Assistant text that escaped the stream.
    pub text_bytes: usize,
    /// Assistant text this attempt streamed, not counting a restored saved reply.
    pub attempt_text_bytes: usize,
    /// Whether any tool call began.
    pub saw_tool_start: bool,
    /// Whether a tool the provider runs itself began.
    pub saw_provider_tool_start: bool,
}

impl StreamProgress {
    /// Whether re-running the request would repeat nothing that already happened.
    #[must_use]
    pub const fn is_replay_safe(self) -> bool {
        self.text_bytes == 0 && !self.saw_tool_start
    }

    /// Whether the current attempt alone has shown nothing, so a request that
    /// was refused before any output can be sent again.
    #[must_use]
    pub const fn is_attempt_replay_safe(self) -> bool {
        self.attempt_text_bytes == 0 && !self.saw_tool_start
    }
}

/// The provider route a turn failed on.
///
/// `requested_fast_mode` is what the person asked for and `fast_mode` is what
/// the turn is actually running under, which are different once the runtime has given up
/// on the fast route. Keeping both is what lets a resumed turn tell "the person
/// changed the model" apart from "trogonai-agent fell back on its own".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRoute {
    /// Provider binding and credential witness captured for the admitted request.
    pub authority: Option<TurnAuthority>,
    /// The model the failed request went to.
    pub model: ModelId,
    /// The fast-mode setting the person asked for.
    pub requested_fast_mode: bool,
    /// The fast-mode setting the request actually ran under.
    pub fast_mode: bool,
}

impl RecoveryRoute {
    /// Records the route a request went out on.
    #[must_use]
    pub fn new(model: ModelId, requested_fast_mode: bool, fast_mode: bool) -> Self {
        Self {
            authority: None,
            model,
            requested_fast_mode,
            fast_mode,
        }
    }

    /// Whether the current selection is no longer the one this route recorded.
    ///
    /// A resumed turn whose selection moved under it is not the turn that
    /// failed, so its recovery record no longer applies.
    #[must_use]
    pub fn differs_from(&self, model: &ModelId, requested_fast_mode: bool) -> bool {
        &self.model != model || self.requested_fast_mode != requested_fast_mode
    }

    /// Gives up on the fast route, moving the turn onto the selected model.
    ///
    /// Returns whether the route changed. The request that failed is left
    /// unrepeated unless it was replay safe, which is the policy's call rather
    /// than this one's.
    pub fn fall_back_from_fast(
        &mut self,
        selected_model: &ModelId,
        cause: FailureCause,
        replay_safe: bool,
        tracer: &Tracer,
        context: TraceContext,
    ) -> bool {
        if !should_disable_fast_route(self.fast_mode, cause, replay_safe) {
            return false;
        }
        let failed_route = self.model.as_str();
        trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "recovery_fast_fallback",
            context,
            "failed_route={failed_route} selected_model={selected_model}"
        );
        self.fast_mode = false;
        self.model = selected_model.clone();
        true
    }
}

/// The request budget a failed turn had spent when it stopped.
///
/// `outstanding_reservation` is the request that was in flight: it has been
/// taken from the budget but its outcome is unknown, and a resumed turn counts
/// it as spent so a prompt cannot buy an extra attempt by dying at the right
/// moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryAttempts {
    /// The requests this prompt was allowed in total.
    pub limit: u32,
    /// The requests it had finished.
    pub consumed: u32,
    /// Whether a request was in flight when the turn stopped.
    pub outstanding_reservation: bool,
}

impl RecoveryAttempts {
    /// Records a budget with nothing in flight.
    #[must_use]
    pub const fn new(limit: u32, consumed: u32) -> Self {
        Self {
            limit,
            consumed,
            outstanding_reservation: false,
        }
    }

    /// The same budget with a request in flight.
    #[must_use]
    pub const fn reserving(self) -> Self {
        Self {
            outstanding_reservation: true,
            ..self
        }
    }

    /// The same budget with nothing in flight any more.
    ///
    /// A turn that has stopped is not holding a request open, whatever it was
    /// doing a moment ago.
    #[must_use]
    pub const fn settled(self) -> Self {
        Self {
            outstanding_reservation: false,
            ..self
        }
    }

    /// What a resumed turn treats as already spent.
    #[must_use]
    pub const fn spent(self) -> u32 {
        let in_flight = if self.outstanding_reservation { 1 } else { 0 };
        let claimed = self.consumed.saturating_add(in_flight);
        if claimed < self.limit { claimed } else { self.limit }
    }

    /// The budget as the recovery policy reads it.
    #[must_use]
    pub const fn restored(self) -> AttemptState {
        AttemptState {
            consumed: self.spent(),
            limit: semantic_attempt_limit(self.limit),
        }
    }

    /// The budget as the durable form holds it.
    ///
    /// A ceiling of zero is written down as the one attempt it already means,
    /// because the durable form cannot hold a budget nothing may be spent from.
    /// `None` is a budget that contradicts itself, which is the one thing that
    /// form refuses and which no turn should ever have reached.
    #[must_use]
    pub fn durable(self) -> Option<ProviderAttempts> {
        let max = NonZeroUsize::new(semantic_attempt_limit(self.limit) as usize)?;
        ProviderAttempts::restored(max, self.consumed as usize, self.outstanding_reservation)
    }
}

impl Default for RecoveryAttempts {
    fn default() -> Self {
        Self::new(crate::recovery::MAX_PROVIDER_ATTEMPTS, 0)
    }
}

/// What an interrupted turn recorded about why it stopped.
///
/// The session payload a resumed turn also needs, the prompt and the execution
/// memory, is the session codec's half and is not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryState {
    /// Why the turn stopped, in the vocabulary a status line reads.
    pub cause: ModelRecoveryCause,
    /// What the runtime was doing about it.
    pub action: ModelRecoveryAction,
    /// What is known about any tool the failed response asked for.
    pub tool_state: ToolEvidence,
    /// The assistant text that had escaped before the stream broke.
    pub assistant_source: String,
    /// The route the failed request went out on.
    pub route: RecoveryRoute,
    /// The request budget as it stood.
    pub attempts: RecoveryAttempts,
}

impl RecoveryState {
    /// Records what the policy decided, in the vocabulary that survives a restart.
    #[must_use]
    pub fn recorded(
        cause: FailureCause,
        strategy: Option<Strategy>,
        tool_state: ToolEvidence,
        assistant_source: impl Into<String>,
        route: RecoveryRoute,
        attempts: RecoveryAttempts,
    ) -> Self {
        Self {
            cause: cause.into(),
            action: checkpoint_action(strategy),
            tool_state,
            assistant_source: assistant_source.into(),
            route,
            attempts,
        }
    }

    /// Why the turn stopped, in the vocabulary the policy reads.
    #[must_use]
    pub const fn failure_cause(&self) -> FailureCause {
        FailureCause::from_recovery_cause(self.cause)
    }

    /// What a resumed turn should do, or nothing if it should not resume.
    ///
    /// A prompt that ran out of requests is the one case with no strategy: the
    /// budget is the whole point, and resuming would hand it another one.
    #[must_use]
    pub fn strategy(&self) -> Option<Strategy> {
        if self.cause == ModelRecoveryCause::RequestLimitReached {
            return None;
        }
        Some(match self.tool_state {
            ToolEvidence::ProvenUnexecuted => Strategy::RegenerateTool,
            ToolEvidence::Confirmed => Strategy::ContinueAfterConfirmedTool,
            ToolEvidence::Uncertain => Strategy::ReconcileTool,
            ToolEvidence::None => {
                if self.assistant_source.is_empty() {
                    Strategy::RetryRequest
                } else {
                    Strategy::ContinueResponse
                }
            }
        })
    }
}

impl From<FailureCause> for ModelRecoveryCause {
    fn from(cause: FailureCause) -> Self {
        match cause {
            FailureCause::TransportInterrupted => Self::NetworkInterrupted,
            FailureCause::ConnectivityLost => Self::ConnectivityLost,
            FailureCause::ResponseInterrupted => Self::ResponseInterrupted,
            FailureCause::ResponseMalformed => Self::ResponseMalformed,
            FailureCause::ProviderStreamTimeout => Self::ProviderStreamTimeout,
            FailureCause::ProviderUnavailable | FailureCause::ContentFilter => Self::ProviderUnavailable,
            FailureCause::RateLimited => Self::RateLimited,
            FailureCause::SystemResumed => Self::SystemResumed,
            FailureCause::Authentication => Self::Authentication,
            FailureCause::RequestLimitReached => Self::RequestLimitReached,
            FailureCause::CompactionPrepared => Self::CompactionPrepared,
        }
    }
}

impl FailureCause {
    /// Reads back a cause a checkpoint recorded.
    ///
    /// This is not the inverse of the conversion into a [`ModelRecoveryCause`]
    /// and cannot be: a refused content filter is recorded as an unavailable
    /// provider, so a restored record says the provider was unavailable.
    #[must_use]
    pub const fn from_recovery_cause(cause: ModelRecoveryCause) -> Self {
        match cause {
            ModelRecoveryCause::NetworkInterrupted => Self::TransportInterrupted,
            ModelRecoveryCause::ConnectivityLost => Self::ConnectivityLost,
            ModelRecoveryCause::ResponseInterrupted => Self::ResponseInterrupted,
            ModelRecoveryCause::ResponseMalformed => Self::ResponseMalformed,
            ModelRecoveryCause::ProviderStreamTimeout => Self::ProviderStreamTimeout,
            ModelRecoveryCause::ProviderUnavailable => Self::ProviderUnavailable,
            ModelRecoveryCause::RateLimited => Self::RateLimited,
            ModelRecoveryCause::SystemResumed => Self::SystemResumed,
            ModelRecoveryCause::Authentication => Self::Authentication,
            ModelRecoveryCause::RequestLimitReached => Self::RequestLimitReached,
            ModelRecoveryCause::CompactionPrepared => Self::CompactionPrepared,
        }
    }
}

impl From<RequiredAction> for ModelRecoveryRequiredAction {
    fn from(action: RequiredAction) -> Self {
        match action {
            RequiredAction::None => Self::None,
            RequiredAction::ContinueLater => Self::ContinueLater,
            RequiredAction::InspectUncertainTool => Self::InspectUncertainTool,
            RequiredAction::ChangeRequest => Self::ChangeRequest,
            RequiredAction::SurfaceStall => Self::SurfaceStall,
        }
    }
}

/// The request allowance as an attempt count rather than a configured ceiling.
///
/// A ceiling of zero would say a prompt may not be sent at all, which is not a
/// budget anyone means to configure, so it reads as one.
#[must_use]
pub const fn semantic_attempt_limit(max_provider_attempts: u32) -> u32 {
    if max_provider_attempts == 0 {
        1
    } else {
        max_provider_attempts
    }
}

/// What the runtime is doing about a failure, for a status line to name.
#[must_use]
pub const fn checkpoint_action(strategy: Option<Strategy>) -> ModelRecoveryAction {
    match strategy {
        Some(Strategy::ContinueResponse) => ModelRecoveryAction::ContinuingResponse,
        Some(Strategy::RegenerateTool) => ModelRecoveryAction::RegeneratingTool,
        Some(Strategy::ContinueAfterConfirmedTool) => ModelRecoveryAction::ContinuingAfterTool,
        Some(Strategy::ReconcileTool) => ModelRecoveryAction::ReconcilingTool,
        Some(Strategy::WaitForConnectivity) => ModelRecoveryAction::WaitingForConnectivity,
        Some(Strategy::ProbeLiveness) => ModelRecoveryAction::CheckingLiveness,
        Some(Strategy::Pause | Strategy::Stop) => ModelRecoveryAction::Paused,
        Some(Strategy::RetryRequest) | None => ModelRecoveryAction::RetryingRequest,
    }
}

impl From<ToolEvidence> for RecoveryToolState {
    fn from(evidence: ToolEvidence) -> Self {
        match evidence {
            ToolEvidence::None => Self::None,
            ToolEvidence::ProvenUnexecuted => Self::ProvenUnexecuted,
            ToolEvidence::Confirmed => Self::Confirmed,
            ToolEvidence::Uncertain => Self::Uncertain,
        }
    }
}

impl From<RecoveryToolState> for ToolEvidence {
    fn from(state: RecoveryToolState) -> Self {
        match state {
            RecoveryToolState::None => Self::None,
            RecoveryToolState::ProvenUnexecuted => Self::ProvenUnexecuted,
            RecoveryToolState::Confirmed => Self::Confirmed,
            RecoveryToolState::Uncertain => Self::Uncertain,
        }
    }
}

/// What is being asked of the person once the runtime has stopped retrying.
#[must_use]
pub const fn paused_required_action(evidence: ToolEvidence) -> ModelRecoveryRequiredAction {
    match evidence {
        ToolEvidence::Uncertain => ModelRecoveryRequiredAction::InspectUncertainTool,
        _ => ModelRecoveryRequiredAction::ContinueLater,
    }
}

/// Whether the credential now in hand matches the one a checkpoint was written under.
#[must_use]
pub fn recovery_credential_authority_matches(
    checkpoint: &RecoveryCheckpoint,
    source: Option<CredentialSource>,
    account_id: Option<&CredentialAccountId>,
) -> bool {
    let Some(expected_source) = checkpoint.authority.credential_source else {
        return false;
    };
    let Some(expected_identity) = checkpoint.authority.credential_identity else {
        return false;
    };
    let Some(current_source) = source else {
        return false;
    };
    if current_source != expected_source {
        return false;
    }
    let Some(current_identity) = CredentialAuthority::derive(current_source, account_id) else {
        return false;
    };
    expected_identity == current_identity
}

/// Whether a resumed turn must refuse the checkpoint's route authority.
///
/// A history-only checkpoint is never resumed. A turn that may already have
/// reached the provider is rejected when the credential answering now is not the
/// one that opened the attempt.
#[must_use]
pub fn should_reject_recovery_authority(
    checkpoint: &RecoveryCheckpoint,
    source: Option<CredentialSource>,
    account_id: Option<&CredentialAccountId>,
) -> bool {
    if checkpoint.disposition == RecoveryCheckpointDisposition::HistoryOnly {
        return true;
    }
    let provider_may_have_received_request =
        checkpoint.attempts.outstanding_reservation() || checkpoint.attempts.consumed() > 0;
    provider_may_have_received_request && !recovery_credential_authority_matches(checkpoint, source, account_id)
}

/// What the failed response says about any tool it asked for.
///
/// A response that carries calls the provider ran itself is only confirmed if
/// those results were admissible; anything else the provider started is
/// uncertain, because the runtime cannot see whether it took effect. A local call that
/// only ever began streaming is the one case the runtime can be sure about: the runtime runs those
/// itself, and it did not.
#[must_use]
pub fn recovery_tool_evidence(completion: Option<&ProviderCompletion>, progress: StreamProgress) -> ToolEvidence {
    if let Some(completion) = completion
        && !completion.tool_calls.is_empty()
    {
        if completion.all_tool_calls_provider_executed() {
            return if completion.tool_admission() == ToolAdmission::Admitted {
                ToolEvidence::Confirmed
            } else {
                ToolEvidence::Uncertain
            };
        }
        return ToolEvidence::Uncertain;
    }
    if progress.saw_provider_tool_start {
        return ToolEvidence::Uncertain;
    }
    if progress.saw_tool_start {
        return ToolEvidence::ProvenUnexecuted;
    }
    ToolEvidence::None
}

/// The tool evidence to act on, preferring what this attempt observed.
///
/// An attempt that saw nothing does not erase what an earlier one proved, which
/// is what keeps a second failure from downgrading a confirmed tool result to
/// no evidence at all.
#[must_use]
pub fn effective_recovery_tool_evidence(
    preserved: ToolEvidence,
    completion: Option<&ProviderCompletion>,
    progress: StreamProgress,
) -> ToolEvidence {
    match recovery_tool_evidence(completion, progress) {
        ToolEvidence::None => preserved,
        observed => observed,
    }
}

/// Whether a status is worth another request.
#[must_use]
pub const fn is_retryable_model_status(status: HttpStatus) -> bool {
    matches!(status.code(), 429 | 500 | 502 | 503 | 504)
}

/// Whether a provider error left the turn exactly as it found it.
#[must_use]
pub fn provider_failure_replay_safe(completion: &ProviderCompletion, progress: StreamProgress) -> bool {
    completion.finish_reason == Some(FinishReason::ProviderError)
        && completion_content_bytes(completion) == 0
        && completion.tool_calls.is_empty()
        && progress.is_replay_safe()
}

/// Whether a completion is a finished answer the provider ran the tools for.
#[must_use]
pub fn is_terminal_provider_executed_completion(completion: &ProviderCompletion) -> bool {
    completion.finish_reason == Some(FinishReason::Stop)
        && completion_content_bytes(completion) > 0
        && completion.all_tool_calls_provider_executed()
}

/// What the provider said about its own failure, short enough for a status line.
#[must_use]
pub fn route_failure_detail(completion: &ProviderCompletion) -> Option<ModelFailureDiagnostic> {
    let detail = completion.provider_failure_detail.as_deref()?;
    Some(ModelFailureDiagnostic::new(preview(detail, ROUTE_FAILURE_DETAIL_BYTES)))
}

/// How much text the provider's answer carried.
#[must_use]
pub fn completion_content_bytes(completion: &ProviderCompletion) -> usize {
    completion.content.as_ref().map_or(0, String::len)
}

/// The instruction that tells a resumed turn what happened to the last one.
///
/// The caller appends it to the messages it was going to send. A strategy that
/// is not resuming has nothing to say, so it produces no message at all.
#[must_use]
pub fn network_recovery_instruction(strategy: Strategy, partial_assistant: &str) -> Option<Message> {
    let instruction = match strategy {
        Strategy::ContinueResponse => format!(
            "<network_recovery>\nThe response stream was interrupted. Continue the same response from the exact partial source below. Do not repeat it and do not start a new answer.\n<partial_assistant>\n{partial_assistant}\n</partial_assistant>\n</network_recovery>"
        ),
        Strategy::RegenerateTool => TOOL_RECOVERY_INSTRUCTION.to_owned(),
        Strategy::ContinueAfterConfirmedTool => CONFIRMED_TOOL_RECOVERY_INSTRUCTION.to_owned(),
        Strategy::ReconcileTool => RECONCILE_TOOL_RECOVERY_INSTRUCTION.to_owned(),
        Strategy::RetryRequest => RETRY_RECOVERY_INSTRUCTION.to_owned(),
        Strategy::WaitForConnectivity | Strategy::ProbeLiveness | Strategy::Pause | Strategy::Stop => {
            return None;
        }
    };
    Some(Message::system(instruction))
}

/// What a request recovering from `cause` tells the model about the attempt before it.
///
/// After a malformed answer the connection held, and a model told it dropped
/// would write the same answer again, so it is told what was wrong instead.
/// `detail` is the runtime's own account of that fault.
pub(crate) fn recovery_instruction(
    cause: FailureCause,
    strategy: Strategy,
    detail: Option<&ModelFailureDiagnostic>,
    partial_assistant: &str,
) -> Option<Message> {
    if cause != FailureCause::ResponseMalformed {
        return network_recovery_instruction(strategy, partial_assistant);
    }
    let next = match strategy {
        Strategy::RetryRequest => "Answer the same request again.".to_owned(),
        Strategy::RegenerateTool => {
            "Make the tool call again if it is still needed, with a tool name exactly as the tool list gives it."
                .to_owned()
        }
        Strategy::ContinueResponse => format!(
            "Continue the same response from the exact partial source below, making the tool call it was about to make if there was one. Do not repeat the text and do not start a new answer.\n<partial_assistant>\n{partial_assistant}\n</partial_assistant>"
        ),
        other => return network_recovery_instruction(other, partial_assistant),
    };
    let detail = detail.map_or("it did not follow the response format", ModelFailureDiagnostic::as_str);
    Some(Message::system(format!(
        "<malformed_response>\nThe previous response could not be used: {detail}. No tool call from it ran.\n{next}\n</malformed_response>"
    )))
}

/// The turn's messages with the local calls `answer` is about to run already answered.
///
/// The checkpoint written when an answer settles is the last record kept before
/// its calls run, and nothing is written again until they have finished. A
/// process that dies in between leaves that record behind, so it records each
/// call the way a resumed session has to read it: as possibly executed, never as
/// not run. The record written before the next request replaces those answers
/// with what the calls returned.
///
/// `None` when the answer is not about to run any local call.
#[must_use]
pub fn messages_with_running_calls(messages: &[Message], answer: &ProviderCompletion) -> Option<Vec<Message>> {
    if answer.disposition() != Disposition::Completed {
        return None;
    }
    let calls: Vec<_> = answer
        .tool_calls
        .iter()
        .filter(|call| matches!(call.provenance, Provenance::Local))
        .cloned()
        .map(crate::lifecycle::replay_safe_call)
        .collect();
    if calls.is_empty() {
        return None;
    }
    let mut extended = Vec::with_capacity(messages.len() + calls.len() + 1);
    extended.extend_from_slice(messages);
    extended.push(Message::assistant(answer.content.clone(), calls.clone()));
    extended.extend(calls.into_iter().map(|call| {
        Message::tool_result(
            call.id,
            call.name,
            trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
            ToolStatus::Error,
        )
    }));
    Some(extended)
}

/// The turn a checkpoint is being written for.
///
/// They are gathered here because a checkpoint is a record of one turn, and nothing about the
/// decision that stopped it says which turn that was.
#[derive(Debug)]
pub struct InterruptedTurn<'messages> {
    /// Which turn was in flight.
    pub turn_id: NonZeroU64,
    /// What the person had asked for.
    pub user: UserTurn,
    /// Everything the turn had said and done when it stopped.
    pub current_turn_messages: &'messages [Message],
}

/// What the recovery policy decided, in the words the policy itself uses.
///
/// [`RecoveryState`] is the same decision after it has been translated into the
/// vocabulary a session file keeps, and that translation is not reversible: a
/// content filter and an unavailable provider are written down the same way. A
/// checkpoint's trace says what the policy decided rather than what was
/// written, so the decision travels here instead of being read back out of the
/// record it produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryDecision {
    /// Why the request failed.
    pub cause: FailureCause,
    /// What to do about it, or nothing if the turn should not resume.
    pub strategy: Option<Strategy>,
    /// What is known about any tool the failed response asked for.
    pub tool_state: ToolEvidence,
    /// The assistant text that had escaped before the stream broke.
    pub assistant_source: String,
    /// The route the failed request went out on.
    pub route: RecoveryRoute,
    /// The request budget as it stood.
    pub attempts: RecoveryAttempts,
}

impl RecoveryDecision {
    /// The same decision in the vocabulary that survives a restart.
    #[must_use]
    pub fn recorded(self) -> RecoveryState {
        RecoveryState::recorded(
            self.cause,
            self.strategy,
            self.tool_state,
            self.assistant_source,
            self.route,
            self.attempts,
        )
    }
}

/// Why an interrupted turn could not be written down.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckpointNotWrittenError {
    /// What the turn did could not be read back into a record.
    #[error(transparent)]
    Execution(#[from] ExecutionMemoryError),
    /// The budget the turn had spent is not a budget any turn could have had.
    #[error("a turn cannot have spent {consumed} of {limit} attempts")]
    ImpossibleBudget {
        /// The attempts the turn was recorded as having spent.
        consumed: u32,
        /// The attempts it was allowed.
        limit: u32,
    },
    /// The host would not keep it.
    #[error(transparent)]
    NotKept(#[from] CheckpointNotKeptError),
}

/// Former name of [`CheckpointNotWrittenError`].
pub type CheckpointNotWritten = CheckpointNotWrittenError;

/// Writes down where a turn stopped, so it can be taken up again.
///
/// A host with nowhere to keep one is not a failure.
///
/// # Errors
///
/// [`CheckpointNotWrittenError`] when what the turn did could not be read back, when
/// the budget it stopped on contradicts itself, or when the host refused the
/// record.
pub async fn persist_recovery_checkpoint(
    store: Option<&dyn RecoveryCheckpointStore>,
    clock: &dyn Clock,
    turn: InterruptedTurn<'_>,
    decision: RecoveryDecision,
    tracer: &Tracer,
    context: TraceContext,
) -> Result<(), CheckpointNotWrittenError> {
    persist_checkpoint(
        store,
        clock,
        turn,
        decision,
        tracer,
        context,
        RecoveryCheckpointDisposition::Continuable,
    )
    .await
}

/// Retains a terminal turn's identity without granting another execution.
///
/// # Errors
///
/// [`CheckpointNotWrittenError`] when the terminal intent cannot be durably recorded.
pub async fn persist_terminal_checkpoint(
    store: Option<&dyn RecoveryCheckpointStore>,
    clock: &dyn Clock,
    turn: InterruptedTurn<'_>,
    decision: RecoveryDecision,
    tracer: &Tracer,
    context: TraceContext,
) -> Result<(), CheckpointNotWrittenError> {
    persist_checkpoint(
        store,
        clock,
        turn,
        decision,
        tracer,
        context,
        RecoveryCheckpointDisposition::HistoryOnly,
    )
    .await
}

async fn persist_checkpoint(
    store: Option<&dyn RecoveryCheckpointStore>,
    clock: &dyn Clock,
    turn: InterruptedTurn<'_>,
    decision: RecoveryDecision,
    tracer: &Tracer,
    context: TraceContext,
    disposition: RecoveryCheckpointDisposition,
) -> Result<(), CheckpointNotWrittenError> {
    let Some(store) = store else {
        return Ok(());
    };
    let execution = build_execution_memory(clock, turn.current_turn_messages)?;
    let cause = decision.cause;
    let strategy = decision.strategy;
    let attempts = decision.attempts;
    let durable_attempts = attempts.durable().ok_or(CheckpointNotWrittenError::ImpossibleBudget {
        consumed: attempts.consumed,
        limit: attempts.limit,
    })?;
    let state = decision.recorded();
    store
        .set(RecoveryCheckpoint {
            disposition,
            turn_id: turn.turn_id,
            user: turn.user,
            assistant_source: DurableBytes::new(state.assistant_source),
            execution,
            cause: state.cause,
            action: state.action,
            tool_state: state.tool_state.into(),
            authority: {
                let mut authority = state
                    .route
                    .authority
                    .unwrap_or_else(|| TurnAuthority::new(ProviderId::Gateway, state.route.model.clone()));
                authority.model = state.route.model;
                authority
            },
            requested_fast_mode: state.route.requested_fast_mode,
            fast_mode: state.route.fast_mode,
            attempts: durable_attempts,
        })
        .await?;
    trace_event!(
        tracer,
        AGENT_TRACE_SCOPE,
        "recovery_checkpoint_set",
        context,
        "provider_attempts={}/{} outstanding={} cause={} action={}",
        attempts.consumed,
        attempts.limit,
        attempts.outstanding_reservation,
        cause.label(),
        strategy.unwrap_or(Strategy::RetryRequest).label(),
    );
    Ok(())
}

/// Compares saved credential evidence against the current admitted provider.
#[must_use]
pub fn recovery_credential_authority_matches_with_host_provider(
    checkpoint: &RecoveryCheckpoint,
    source: Option<CredentialSource>,
    account: Option<&CredentialAccountId>,
    current: Option<&trogonai_harness_contracts::provider::BoundHostProvider>,
) -> bool {
    if source != Some(CredentialSource::HostManaged)
        && checkpoint.authority.credential_source != Some(CredentialSource::HostManaged)
    {
        return recovery_credential_authority_matches(checkpoint, source, account);
    }
    if source != Some(CredentialSource::HostManaged)
        || checkpoint.authority.credential_source != Some(CredentialSource::HostManaged)
        || account.is_some()
    {
        return false;
    }
    let Some(current) = current else {
        return false;
    };
    checkpoint.authority.credential_identity == Some(CredentialAuthority::derive_host_provider(current.binding()))
}

/// Rejects recovery when spent work lacks matching current provider authority.
#[must_use]
pub fn should_reject_recovery_authority_with_host_provider(
    checkpoint: &RecoveryCheckpoint,
    source: Option<CredentialSource>,
    account: Option<&CredentialAccountId>,
    current: Option<&trogonai_harness_contracts::provider::BoundHostProvider>,
) -> bool {
    if checkpoint.disposition == RecoveryCheckpointDisposition::HistoryOnly {
        return true;
    }
    let spent = checkpoint.attempts.outstanding_reservation() || checkpoint.attempts.consumed() > 0;
    spent && !recovery_credential_authority_matches_with_host_provider(checkpoint, source, account, current)
}

#[cfg(test)]
mod tests;
