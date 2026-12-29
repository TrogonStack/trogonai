//! Where a turn asks the provider until it has an answer or has given up.

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_auth::CredentialRefreshMode;
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_contracts::provider::{
    BoundHostProvider, ProviderRequest, StreamEvent, StreamProvider, VerifiedAttachments,
};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_gateway::capabilities::{Capabilities, ImageInputSupport};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{CancelToken, Clock, Timer, trace_log};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::completion::{Disposition, ProviderCompletion};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{
    Attempt, CredentialSource, FinishReason, HttpStatus, Message, ModelFailureDiagnostic, ProviderSelection,
};

use crate::assistant_stream::{AssistantStreamObserver, StreamChunkContext};
use crate::attempt_failure::{
    AfterFailedAttempt, FailedAttemptError, FailedAttemptFacts, FailedAttemptSeams, settle_failed_attempt,
};
use crate::attempt_outcome::{
    AfterRecoveredAttempt, FailedAnswer, RecoveredAttemptError, RecoveredFailure, RecoveredSeams,
    settle_recovered_attempt,
};
use crate::attempt_request::{AttemptRequest, AttemptRequestInput};
use crate::cancelled_rows::{CancelledCall, finish_cancelled_calls};
use crate::checkpoint::{
    CheckpointNotWrittenError, InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute,
    effective_recovery_tool_evidence, is_retryable_model_status, messages_with_running_calls,
    persist_recovery_checkpoint, persist_terminal_checkpoint, provider_failure_replay_safe,
};
use crate::context_overflow_retry::{ContextOverflowRetry, OverflowFacts};
use crate::credential_renewal::{RenewedCredential, RunningCredential, renew_running_credential};
use crate::failure_diagnostic::{http_failure_diagnostic, provider_completion_diagnostic};
use crate::finalization::{FinalizationError, PromptFinishTrace, TurnFinalizationGuard};
use crate::gateway_step::{
    AttemptFailureError, FailedAttemptAccount, SettledTurn, StreamObserver, TurnAccounting, outcome_delivery,
    stream_gateway_completion,
};
use crate::interruption::{InterruptedTurn as StoppedTurn, InterruptionRecord};
use crate::loop_state::{
    AbandonedToolStart, CommonStopState, CredentialRefreshPolicy, ParentTurnDeliveryState, SettledAttempt, StepOpening,
    StepRequestInput, TurnLoopState,
};
use crate::model_call_hook::{
    AnsweredStep, ModelCallReport, ModelCallSeam, RefusalRecovery, TranscriptAdoptionError, refusal_note,
};
use crate::network_record::{network_outcome_from_failure, network_outcome_from_settled, push_network_record};
use crate::prompt_context::{
    CompactionDecision, CompactionPlanInput, CompactionTrigger, ProviderRequestMeasurementInput, RequestCost,
    RequestTokenCalibration, StepOverlay, calibrate_provider_request, measure_provider_request, plan_compaction_under,
};
use crate::prompt_queue::QueuedPrompt;
use crate::prompt_recovery::{clear_recovery_checkpoint_on_user_cancel, restore_prompt_after_terminal_failure};
use crate::provider_failure_ending::{
    FailedRoute, ProviderFailureEndError, ProviderFailureSeams, end_on_provider_failure,
};
use crate::recovery::FailureCause;
use crate::recovery_pause::pause_requested;
use crate::request_image_budget::{RejectedRequest, RequestImageLimits, RequestSizeRetry};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::{ProviderFailure, ProviderFailureInput, default_recovery_diagnostic_text};
use crate::runtime_config::RuntimeConfig;
use crate::runtime_deps::FullDetailRecordPublisher;
use crate::runtime_deps::{
    FailedPromptRestorer, GatewayCredentialRefresher, RecoveryCheckpointStore, RouteRecoveryAdvisor, RouteRecoverySink,
    SessionWriterCheck, SessionWriterLostError,
};
use crate::steering_guidance::{ModelCallInterrupt, SteeringBoundarySource};
use crate::stream_settled::{
    SettledStream, assistant_so_far, materializes_provider_tools, renew_after_refusal, settled_checkpoint,
    uncertain_tool_pause,
};
use crate::telemetry::{TokenProgressUpdate, TurnSummaryAccumulator};
use crate::tool_batch::{BatchRecording, OutputPreparation, TurnSuffix, materialize_confirmed_provider_tools};
use crate::tool_presentation::{LifecycleDeliveryFailedError, StatusRowContext};
use crate::turn_call_ids::TurnCallIds;
use crate::turn_interrupted::{InterruptSeams, interrupt_turn};
use crate::turn_loop::{AttemptHold, HeldTurn, hold_before_attempt};
use crate::turn_pause::{PauseFailedError, PauseSeams, pause_turn};
use crate::vision::projection::RequestProjectionError;

/// Where a turn's requests go out.
///
/// Here whatever serves a request holds the credential it goes out with, so renewing asks for
/// the thing holding the new one rather than writing a new key into the old one.
pub trait TurnProviders {
    /// What serves the next request.
    fn serving(&self) -> Arc<dyn StreamProvider>;
}

/// The credential a turn's requests go out with, and everything renewing touches.
pub struct TurnCredential<'a> {
    /// The authority every request of this turn goes out with.
    pub active: trogonai_harness_types::ProviderAuthorization,
    /// Where it came from, which says whether renewing could change it.
    pub source: Option<CredentialSource>,
    /// The admitted subscription account, when the source requires one.
    pub account_id: Option<&'a trogonai_harness_types::CredentialAccountId>,
    /// The actual host provider and immutable admission identity retained for this turn.
    pub bound_host_provider: Option<BoundHostProvider>,
    /// What renewing goes through, when anything can renew it.
    pub refresher: Option<&'a dyn GatewayCredentialRefresher>,
}

impl TurnCredential<'_> {
    /// What serves this turn's requests: the host's bound provider when it
    /// has one, otherwise whatever `providers` serves.
    pub(crate) fn provider(&self, providers: &dyn TurnProviders) -> Arc<dyn StreamProvider> {
        self.bound_host_provider
            .as_ref()
            .map_or_else(|| providers.serving(), BoundHostProvider::provider)
    }

    pub(crate) fn host_provider_is_consistent(&self) -> bool {
        if self.active.is_host_managed() {
            matches!(self.source, None | Some(CredentialSource::HostManaged)) && self.account_id.is_none()
        } else {
            self.bound_host_provider.is_none() && self.source != Some(CredentialSource::HostManaged)
        }
    }

    pub(crate) fn authority(
        &self,
        provider: trogonai_harness_types::ProviderId,
        model: trogonai_harness_types::ModelId,
    ) -> trogonai_harness_session::TurnAuthority {
        if self.active.is_host_managed()
            && self.host_provider_is_consistent()
            && let Some(bound) = &self.bound_host_provider
        {
            return trogonai_harness_session::TurnAuthority {
                provider,
                model,
                credential_source: Some(CredentialSource::HostManaged),
                credential_identity: Some(trogonai_harness_types::CredentialAuthority::derive_host_provider(
                    bound.binding(),
                )),
            };
        }
        let source = self.source.filter(|source| *source != CredentialSource::HostManaged);
        trogonai_harness_session::TurnAuthority {
            provider,
            model,
            credential_source: source,
            credential_identity: source
                .and_then(|source| trogonai_harness_types::CredentialAuthority::derive(source, self.account_id)),
        }
    }

    /// The credential as renewing reads it.
    fn running(&self) -> Option<RunningCredential<'_>> {
        Some(RunningCredential {
            source: self.source,
            active: self.active.credential()?,
        })
    }

    /// Adopts whatever renewing produced, and answers whether it produced any.
    fn adopt(&mut self, renewed: Option<RenewedCredential>) -> bool {
        renewed.is_some_and(|renewed| self.active.replace_direct(renewed.credential))
    }

    /// Renews out of routine, before a request goes out.
    async fn refresh(&mut self, mode: CredentialRefreshMode, tracer: &Tracer, context: TraceContext) -> bool {
        let refresher = self.refresher;
        let Some(running) = self.running() else {
            return false;
        };
        let renewed = renew_running_credential(refresher, running, mode, tracer, context).await;
        self.adopt(renewed)
    }
}

/// The gateway's answer to a request it would not serve.
///
/// Here a refusal is an error like any other, and this is what reads it back out so the loop
/// can sort a refusal from a stream that broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRefusal {
    status: HttpStatus,
    body: Option<String>,
    retry_after: Option<Duration>,
    quota_exhausted: bool,
}

impl HttpRefusal {
    /// The refusal `failure` carries, when the gateway answered with one.
    ///
    /// Answers with nothing for a request that got no answer at all: a stop, a
    /// ledger that would not number the attempt, a transport that failed and a
    /// response that would not parse are all failures the turn recovers from
    /// rather than refusals it reads.
    #[must_use]
    pub fn of(failure: &AttemptFailureError) -> Option<Self> {
        let AttemptFailureError::Provider { error, .. } = failure else {
            return None;
        };
        let (status, body, retry_after) = match error {
            ProviderError::QuotaExhausted => (429, Some(error.to_string()), None),
            ProviderError::Unauthorized(detail) => (401, Some(detail.clone()), None),
            ProviderError::BadRequest(detail) => (400, Some(detail.clone()), None),
            ProviderError::RateLimited { retry_after } => (429, None, *retry_after),
            ProviderError::Upstream { status, message } => (*status, Some(message.clone()), None),
            ProviderError::Transport { .. }
            | ProviderError::OutcomeUnknown(_)
            | ProviderError::Malformed(_)
            | ProviderError::Cancelled => return None,
        };
        Some(Self {
            status: HttpStatus::new(status),
            body,
            retry_after,
            quota_exhausted: matches!(error, ProviderError::QuotaExhausted),
        })
    }

    /// What the gateway answered instead of a completion.
    #[must_use]
    pub const fn status(&self) -> HttpStatus {
        self.status
    }

    /// Whatever it said about it.
    #[must_use]
    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }

    /// A wait the provider asked for by name.
    #[must_use]
    pub const fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// Whether the gateway refused the credential rather than the request.
    #[must_use]
    pub fn rejected_the_credential(&self) -> bool {
        self.status == HttpStatus::new(401)
    }

    /// Whether asking again could be answered differently.
    #[must_use]
    pub fn worth_asking_again(&self) -> bool {
        !self.quota_exhausted && is_retryable_model_status(self.status)
    }

    /// What a turn recovering from this refusal is recovering from.
    #[must_use]
    pub fn cause(&self) -> FailureCause {
        if self.quota_exhausted {
            FailureCause::ProviderUnavailable
        } else if self.status == HttpStatus::new(429) {
            FailureCause::RateLimited
        } else {
            FailureCause::ProviderUnavailable
        }
    }

    /// What a person is told the gateway said.
    #[must_use]
    pub fn diagnostic(&self) -> ModelFailureDiagnostic {
        http_failure_diagnostic(self.status, self.body.as_deref().unwrap_or_default())
    }
}

/// What an answer that came back failed says went wrong.
///
/// There is nothing here for an answer that did not fail, which is what tells
/// the loop to carry on with what it has.
fn answer_failure(answer: &ProviderCompletion) -> Option<(FailureCause, ModelFailureDiagnostic)> {
    let cause = match answer.disposition() {
        Disposition::Interrupted => FailureCause::ResponseInterrupted,
        Disposition::ProviderFailure => {
            if answer.provider_failure_cause == Some(trogonai_harness_types::ProviderFailureCause::NonRetryable)
                && answer.finish_reason != Some(FinishReason::ContentFilter)
            {
                return None;
            }
            FailureCause::of_provider_failure(answer)
        }
        _ => return None,
    };
    let diagnostic = provider_completion_diagnostic(answer, default_recovery_diagnostic_text(cause));
    Some((cause, diagnostic))
}

struct ToolAnnouncements<'o, 's> {
    inner: &'o mut dyn StreamObserver,
    steering: Option<&'o mut (dyn SteeringBoundarySource + 's)>,
}

#[async_trait(?Send)]
impl StreamObserver for ToolAnnouncements<'_, '_> {
    async fn observe(&mut self, event: StreamEvent) {
        if matches!(
            event,
            StreamEvent::ToolCallStarted { .. } | StreamEvent::ToolArguments { .. }
        ) && let Some(steering) = self.steering.as_deref_mut()
        {
            steering.tool_call_announced();
        }
        self.inner.observe(event).await;
    }
}

/// Everything the attempt loop needs that outlives one attempt.
pub struct AttemptLoopSeams<'a, 'guard, 'trace, 'rows, 'surface, 'acct, 'clock> {
    /// Keeps completed replies even when recovery consumes their answers.
    pub usage: Option<&'a dyn crate::runtime_deps::UsageTally>,
    /// The session's tally, which each accepted reply is added to as well.
    pub session_spent: Option<&'a crate::session_spend::SessionTokens>,
    /// The budget of the session that started this one, when it is a child,
    /// which each accepted reply is charged to as well.
    pub parent_budget: Option<&'a crate::session_spend::SessionBudget<'a>>,
    /// Numbers each actual reply independently of tool-step retries.
    pub completed_reply_count: &'a mut u64,
    /// Binds each reply receipt to its tool step.
    pub step_id: trogonai_harness_types::StepId,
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
    /// The clock records are stamped against.
    pub clock: &'a dyn Clock,
    /// What a backoff is waited out on.
    pub timer: &'a dyn Timer,
    /// Where what happens is written down.
    pub tracer: &'a Tracer,
    /// The trace context it is written under.
    pub context: TraceContext,
    /// Whether a person has asked the turn to hold rather than stop.
    pub pause: Option<&'a CancelToken>,
    /// Whether a person has asked the turn to stop.
    pub cancel: &'a CancelToken,
    /// What the answer is being written into.
    pub stream: &'a mut StreamChunkContext<'surface>,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where a row's ending goes, and what it says.
    pub row_context: &'a StatusRowContext<'rows>,
    /// How much of a result the transcript keeps.
    pub preparation: OutputPreparation,
    /// Everything else a batch of calls is recorded through.
    pub recording: &'a BatchRecording<'a>,
    /// What the turn has produced so far.
    pub suffix: &'a mut TurnSuffix<'clock>,
    /// Whoever decides whether a failed route is worth another one.
    pub advisor: Option<&'a dyn RouteRecoveryAdvisor>,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
    /// Whether an unfinished turn has already been written down.
    pub record: &'a mut InterruptionRecord,
    /// What the turn had settled on before this step.
    pub stop_state: &'a mut CommonStopState,
    /// What the turn is costing.
    pub summary: &'a mut TurnSummaryAccumulator,
    /// Whether recovery has already left a started call unrun.
    pub abandoned: &'a mut AbandonedToolStart,
    /// Where the turn stands, which every attempt moves on.
    pub state: &'a mut TurnLoopState,
    /// Where full-only detail records go, when anything publishes them.
    pub full_detail: Option<&'a dyn FullDetailRecordPublisher>,
    /// Where steering that may cut a reply short is read, when anything steers.
    pub steering: Option<&'a mut dyn SteeringBoundarySource>,
    /// The child deliveries this step's request carries, when the turn has children.
    pub parent_delivery: Option<ParentDelivery<'a>>,
    /// What the host runs around each model call, when it runs anything.
    pub model_call: Option<ModelCallSeam<'a>>,
    /// What compacts older history after an eligible overflow, when the session can summarize.
    pub history_recovery: Option<&'a dyn crate::history_recovery::HistoryRecovery>,
}

impl AttemptLoopSeams<'_, '_, '_, '_, '_, '_, '_> {
    fn history_changed(&mut self) {
        self.state.invalidate_request_token_calibration();
        if let Some(seam) = self.model_call.as_mut() {
            seam.ledger.history_changed();
        }
    }
}

/// The child deliveries one step's request carries, and whoever acknowledges them.
pub struct ParentDelivery<'a> {
    /// Whoever writes the acknowledgement down.
    pub parent: &'a dyn crate::turn_execution::ParentTurnContext,
    /// The deliveries, until one attempt may have shown them to the model.
    pub state: ParentTurnDeliveryState,
}

impl ParentDelivery<'_> {
    /// Acknowledges the deliveries once an attempt carrying them may have reached the model.
    async fn observe(&mut self, delivery: trogonai_harness_contracts::provider::Delivery) {
        if let Some(acknowledgements) = self.state.observe_delivery(delivery) {
            self.parent.acknowledge(acknowledgements).await;
        }
    }
}

/// What the attempt loop is answering, and what it is allowed to send.
pub struct AttemptLoopTurn<'a> {
    /// What this runtime was set up to do.
    pub config: &'a RuntimeConfig,
    /// The prompt the turn is answering.
    pub job: &'a QueuedPrompt,
    /// What the model this turn goes to can do.
    pub capabilities: &'a Capabilities,
    /// What the step these attempts belong to was opened with.
    pub opening: StepOpening,
    /// Which turn is in flight.
    pub turn_id: NonZeroU64,
    /// What the person asked for.
    pub user: &'a UserTurn,
    /// The overlay this step's request carries.
    pub overlay: &'a StepOverlay,
    /// What is stable enough for a provider to cache.
    pub stable_prefix: &'a [Message],
    /// The session's own history, already fitted to the budget.
    pub durable_history: &'a [Message],
    /// The session listing this turn relies on finding in that history, which a shed must keep.
    pub listing_in_history: Option<&'a Message>,
    /// The prompt this turn is answering.
    pub current_user_message: &'a Message,
    /// The bytes behind the conversation's image attachments, already verified.
    pub images: &'a VerifiedAttachments,
    /// Whether a Vision tool is registered at all.
    pub vision_tool_registered: bool,
    /// The tools the step is prepared to advertise.
    pub offered_tools: Vec<ToolSpec>,
}

/// What a settled attempt hands back to the step that sent it.
#[derive(Debug)]
pub struct AnsweredAttempt {
    /// The request that got the answer.
    pub request: SettledAttempt,
    /// What came back.
    pub settled: SettledTurn,
}

/// What a refused request hands back to the step that sent it.
#[derive(Debug)]
pub struct RefusedAttempt {
    /// The request the gateway would not serve.
    pub request: SettledAttempt,
    /// What it said instead.
    pub refusal: HttpRefusal,
}

/// How the attempt loop left the turn.
#[derive(Debug)]
pub enum AttemptLoopEnd {
    /// The provider answered, and the step goes on with what it said.
    Answered(Box<AnsweredAttempt>),
    /// The gateway refused, and the step ends on the refusal.
    Refused(Box<RefusedAttempt>),
    /// The turn is over, however it ended.
    Over,
    /// A recovery request was due, but the turn's token budget or the session's
    /// token ceiling was already used up, so it was not sent.
    TokenBudgetSpent,
    /// The host stopped this call before dispatch.
    Aborted,
    /// Steering cut the reply short, and the turn goes on with what it said.
    Steered {
        /// What the reply had said before it was cut short.
        partial_assistant: String,
    },
}

/// Why an attempt loop could not settle the turn.
#[derive(Debug, thiserror::Error)]
pub enum AttemptLoopError {
    /// Host provider metadata contradicts the admitted request authorization.
    #[error("host provider binding contradicts the turn authorization")]
    InvalidHostProviderAuthority,
    /// Reported provider costs could not be retained.
    #[error(transparent)]
    UsageNotPersisted(#[from] crate::runtime_deps::UsagePersistenceError),
    /// The measured request still exceeds known capacity after history recovery.
    #[error("context capacity exceeded")]
    ContextCapacityExceeded,
    /// The request could not be laid out.
    #[error(transparent)]
    NotProjected(#[from] RequestProjectionError),
    /// Where the turn stood could not be written down.
    #[error(transparent)]
    NotWritten(#[from] CheckpointNotWrittenError),
    /// The turn could not be held for a person to take up later.
    #[error(transparent)]
    NotPaused(#[from] PauseFailedError),
    /// A row an attempt opened could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
    /// The turn could not be recorded as ended.
    #[error(transparent)]
    NotRecorded(#[from] FinalizationError),
    /// An attempt that produced no answer could not be settled.
    #[error(transparent)]
    NotSettled(#[from] FailedAttemptError),
    /// An answer that came back failed could not be settled.
    #[error(transparent)]
    NotRecovered(#[from] RecoveredAttemptError),
    /// The provider failed the answer and the turn ended on it.
    #[error(transparent)]
    ProviderFailed(#[from] ProviderFailureEndError),
    /// The session stopped being this run's to write before the answer's
    /// calls ran.
    #[error("the turn stopped before running its calls: {0}")]
    SessionWriterLost(#[from] SessionWriterLostError),
}

/// Has the host confirm this run still owns the session once an answer is in,
/// so none of its calls run in a session another process took over.
///
/// A check that fails for any reason other than a lost writer says nothing
/// about who owns the session, so it is written down and the turn goes on.
async fn confirm_session_writer(
    check: Option<&dyn SessionWriterCheck>,
    tracer: &Tracer,
) -> Result<(), SessionWriterLostError> {
    let Some(check) = check else {
        return Ok(());
    };
    let Err(error) = check.confirm_session_writer().await else {
        return Ok(());
    };
    if let Some(lost) = SessionWriterLostError::of(&error) {
        return Err(lost);
    }
    trace_log!(*tracer, "agent", "session writer check failed err={error}");
    Ok(())
}

/// Asks the provider for this step's answer, retrying while retrying is allowed.
///
/// A person who asked the turn to hold is answered before a request is spent. The credential is
/// renewed before the request is laid out, so what goes out is what the turn will still be
/// holding when it arrives. Where the turn stands is written down before the request leaves and
/// again as soon as it settles, so a turn killed in either gap can still be taken up. And
/// whatever comes back is sorted into another attempt, an ending, or the answer the step goes
/// on with.
///
/// # Errors
///
/// [`AttemptLoopError`] when a request could not be laid out, a record could not
/// be kept, a row could not be closed, or the turn could not be recorded as
/// ended. A provider that failed its own answer ends the turn, and that ending
/// is reported the same way.
pub async fn run_attempt_loop(
    seams: AttemptLoopSeams<'_, '_, '_, '_, '_, '_, '_>,
    turn: AttemptLoopTurn<'_>,
) -> Result<AttemptLoopEnd, AttemptLoopError> {
    let mut overflow = ContextOverflowRetry::keeping(turn.listing_in_history.cloned()).under(turn.config.history);
    run_attempt_loop_with_overflow(seams, turn, &mut overflow).await
}

pub(crate) async fn run_attempt_loop_with_overflow(
    mut seams: AttemptLoopSeams<'_, '_, '_, '_, '_, '_, '_>,
    turn: AttemptLoopTurn<'_>,
    overflow: &mut ContextOverflowRetry,
) -> Result<AttemptLoopEnd, AttemptLoopError> {
    if !seams.credential.host_provider_is_consistent() {
        return Err(AttemptLoopError::InvalidHostProviderAuthority);
    }
    let mut route = RecoveryRoute::new(
        turn.job.route.model.clone(),
        seams.state.recovery.route_fast_mode,
        seams.state.recovery.route_fast_mode,
    );
    if turn.config.settings.service_tier.enabled() {
        seams.recording.notices.push_system("Ultrafast is opt-in premium processing, billed at 6x the standard per-token rate when served. Billing follows the tier actually served.").await;
    }
    route.authority = Some(seams.credential.authority(turn.job.provider, route.model.clone()));
    let mut credentials = CredentialRefreshPolicy::default();
    let mut reopen_stream = false;
    let mut size_retry = RequestSizeRetry::default();
    // Which request of this step's one model call goes out next, so a retry
    // reads as the same call asked again rather than as a new one.
    let mut next_attempt = std::num::NonZeroU32::MIN;
    // One hook correction per step, also used by transport retries of that correction.
    let mut recovery = None;
    let mut correction_spent = false;

    loop {
        if std::mem::take(&mut reopen_stream) {
            // A reply earlier in this step may have used the rest of the
            // budget; another request would spend past it.
            let session_allows_more = session_budget(seams.session_spent, seams.parent_budget, turn.config)
                .is_none_or(|budget| budget.allows_more());
            if !turn.config.turn_tokens.allows_more(seams.state.reply_tokens_spent) || !session_allows_more {
                return Ok(AttemptLoopEnd::TokenBudgetSpent);
            }
            seams.stream.begin_recovery_attempt();
        }

        if let Some(hold) = AttemptHold::of(pause_requested(seams.pause), &seams.state.recovery) {
            let held = HeldTurn {
                hold,
                assistant_source: seams
                    .stop_state
                    .checkpoint_assistant_source(seams.stream.raw_text())
                    .into_owned(),
                route: route.clone(),
                latest_diagnostic: seams.state.latest_recovery_diagnostic.clone(),
            };
            hold_before_attempt(
                PauseSeams {
                    checkpoints: seams.checkpoints,
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    answer: &mut *seams.stream,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    finalization: &mut *seams.finalization,
                    finish_trace: &mut *seams.finish_trace,
                },
                &mut seams.state.recovery,
                InterruptedTurn {
                    turn_id: turn.turn_id,
                    user: turn.user.clone(),
                    current_turn_messages: seams.suffix.messages(),
                },
                held,
            )
            .await?;
            return Ok(AttemptLoopEnd::Over);
        }

        if credentials.preflight_refresh() {
            seams
                .credential
                .refresh(CredentialRefreshMode::IfNeeded, seams.tracer, seams.context)
                .await;
        }

        seams.state.recovery.route_fast_mode = route.fast_mode;
        let messages = seams.state.open_request(
            turn.config,
            turn.overlay,
            StepRequestInput {
                stable_prefix: turn.stable_prefix,
                durable_history: overflow.durable_history(turn.durable_history),
                current_user_message: turn.current_user_message,
                within_turn_suffix: seams.suffix.messages(),
            },
            seams.tracer,
        );
        let (messages, mut hooked) = match seams.model_call.as_mut() {
            Some(seam) => {
                let call = seam.ledger.next_call(turn.turn_id, seams.step_id, next_attempt);
                let Some((messages, hooked)) = seam
                    .lay_out(call, messages, recovery.as_ref(), seams.suffix.messages())
                    .await
                else {
                    return Ok(AttemptLoopEnd::Aborted);
                };
                (messages, Some(hooked))
            }
            None => (messages, None),
        };
        let checkpoint_source = seams
            .stop_state
            .checkpoint_assistant_source(seams.stream.raw_text())
            .into_owned();
        let mut request = AttemptRequest::prepare(AttemptRequestInput {
            config: turn.config,
            job: turn.job,
            state: seams.state,
            capabilities: turn.capabilities,
            opening: turn.opening,
            messages,
            checkpoint_assistant_source: &checkpoint_source,
            vision_tool_registered: turn.vision_tool_registered,
            offered_tools: turn.offered_tools.clone(),
            registry: seams.row_context.registry,
        })?;
        if let Some(seam) = seams.model_call.as_ref() {
            request.set_imported_calls(seam.hook.imported_calls(request.messages()));
        }
        let hook_images = seams
            .model_call
            .as_ref()
            .filter(|_| turn.capabilities.image_input_support() == ImageInputSupport::Native)
            .and_then(|seam| seam.with_hook_images(turn.images, request.messages()));
        let images = hook_images.as_ref().unwrap_or(turn.images);
        let fitted = request.fit_images(
            &route.model,
            images,
            RequestImageLimits::for_route(
                &turn.job.provider,
                &route.model,
                seams.state.request_byte_limit_for(&route.model),
            ),
            turn.config.settings.result_limit.max_bytes,
        );

        let mut sent = request.sent_as(route.model.clone(), images);
        let measured_request_cost = measure_request_budget(
            fitted.body(),
            &sent,
            request.messages(),
            seams.state.request_token_calibration_for(&route.model),
        );
        if let Some(cost) = measured_request_cost {
            let plan = plan_compaction_under(
                CompactionPlanInput {
                    trigger: CompactionTrigger::Automatic,
                    capabilities: turn.capabilities.clone(),
                    request_tokens: cost.estimated_input_tokens,
                    source_tokens: cost.estimated_input_tokens,
                    protected_tokens: 0,
                    newest_exchange_tokens: 0,
                },
                turn.config.history,
            );
            if plan.decision == CompactionDecision::Compact
                && overflow.shed_for_budget(&turn.job.history, turn.capabilities)
            {
                seams.history_changed();
                recovery = None;
                size_retry.restart();
                reopen_stream = true;
                continue;
            }
            if let Some(cap) = turn
                .config
                .history
                .reduced_output(turn.capabilities, cost.estimated_input_tokens)
            {
                let policy = sent.options.provider.responses.output_limit;
                let catalog = turn.capabilities.max_output_tokens().map(NonZeroU32::get);
                sent.options.max_output_tokens = fit_reply(policy, sent.options.max_output_tokens, catalog, cap);
            } else if plan
                .usable_input_tokens
                .is_some_and(|usable| cost.estimated_input_tokens > usable)
            {
                restore_prompt_after_terminal_failure(
                    seams.failed_prompt_restorer,
                    turn.job,
                    turn.config.authority.origin,
                )
                .await;
                return Err(AttemptLoopError::ContextCapacityExceeded);
            }
        }

        seams.summary.prepare_token_request();
        seams
            .stream
            .publish_token_progress(TokenProgressUpdate::Changed, seams.summary.token_progress())
            .await;

        persist_recovery_checkpoint(
            seams.checkpoints,
            seams.clock,
            InterruptedTurn {
                turn_id: turn.turn_id,
                user: turn.user.clone(),
                current_turn_messages: seams.suffix.messages(),
            },
            RecoveryDecision {
                cause: seams.state.recovery.cause,
                strategy: seams.state.recovery.strategy,
                tool_state: effective_recovery_tool_evidence(
                    seams.state.recovery.tool_evidence,
                    None,
                    seams.stream.progress(),
                ),
                assistant_source: checkpoint_source.clone(),
                route: route.clone(),
                attempts: RecoveryAttempts::new(seams.state.recovery.attempt_limit, seams.state.recovery.attempt)
                    .reserving(),
            },
            seams.tracer,
            seams.context,
        )
        .await?;

        let request_started = seams.clock.now();
        let asked_at = UnixMillis::from_system_time(request_started).unwrap_or(UnixMillis::new(0));
        let mode = request.mode();
        let provider = seams.credential.provider(seams.providers);
        let interrupt = seams
            .steering
            .as_deref_mut()
            .and_then(|steering| steering.open_model_call(turn.turn_id.get()));
        let call_ids = TurnCallIds::of(seams.suffix.messages()).retrying(seams.suffix.attempted_provider_calls());
        let outcome = {
            let mut observer = AssistantStreamObserver::watching(&mut *seams.stream, mode, seams.summary, &call_ids);
            let mut announcing = ToolAnnouncements {
                inner: &mut observer,
                steering: seams.steering.as_deref_mut(),
            };
            let mut step = seams.accounting.step(route.model.as_str());
            step.interrupt = interrupt.as_ref().map(ModelCallInterrupt::token);
            if let Some(telemetry) = step.telemetry.as_mut() {
                telemetry.context = seams.context;
                telemetry.provider = Some(turn.job.provider.label());
            }
            step.attempt = next_attempt;
            stream_gateway_completion(provider.as_ref(), sent, step, &mut announcing).await
        };
        if let Some(steering) = seams.steering.as_deref_mut() {
            steering.close_model_call();
        }
        if let Some(parent_delivery) = seams.parent_delivery.as_mut() {
            parent_delivery.observe(outcome_delivery(&outcome)).await;
        }
        // A call cancelled before it went out was never sent, so the next
        // request is still the same attempt number.
        if !matches!(outcome, Err(AttemptFailureError::Cancelled)) {
            next_attempt = next_attempt.saturating_add(1);
            if let Some(seam) = seams.model_call.as_mut() {
                seam.ledger.sent();
            }
        }
        if outcome.is_ok()
            && let Err(lost) = confirm_session_writer(seams.session_writer, seams.tracer).await
        {
            seams.stream.flush().await;
            return Err(lost.into());
        }

        match &outcome {
            Ok(settled) => {
                crate::assistant_stream::emit_premium_serving_notice(
                    seams.recording.notices,
                    turn.config.settings.service_tier,
                    settled.completion.served_service_tier,
                )
                .await;
                push_network_record(
                    seams.full_detail,
                    turn.job.provider,
                    route.model.as_str(),
                    asked_at,
                    network_outcome_from_settled(settled),
                    UnixMillis::from_system_time(seams.clock.now()).unwrap_or(UnixMillis::new(0)),
                )
                .await;
                if let (Some(cost), Some(exact_input_tokens)) =
                    (measured_request_cost, settled.completion.usage.input_tokens)
                {
                    seams.state.calibrate_request_tokens(
                        route.model.clone(),
                        RequestTokenCalibration {
                            request: cost,
                            exact_input_tokens: exact_input_tokens as usize,
                        },
                    );
                }
            }
            Err(failure) => {
                if let Some(stream_outcome) = network_outcome_from_failure(failure) {
                    push_network_record(
                        seams.full_detail,
                        turn.job.provider,
                        route.model.as_str(),
                        asked_at,
                        stream_outcome,
                        UnixMillis::from_system_time(seams.clock.now()).unwrap_or(UnixMillis::new(0)),
                    )
                    .await;
                }
            }
        }

        if let Err(failure) = &outcome
            && interrupt.as_ref().is_some_and(ModelCallInterrupt::is_claimed)
            && !seams.cancel.is_cancelled()
            && matches!(
                failure,
                AttemptFailureError::Cancelled
                    | AttemptFailureError::Provider {
                        error: ProviderError::Cancelled,
                        ..
                    }
            )
        {
            let account = FailedAttemptAccount::of(
                failure,
                seams.state.recovery.attempt as usize,
                seams.state.recovery.cause,
            );
            let update = seams.summary.finish_token_request_without_usage(
                account.delivery() == trogonai_harness_contracts::provider::Delivery::PossiblySent,
            );
            seams
                .stream
                .publish_token_progress(update, seams.summary.token_progress())
                .await;
            seams.stream.flush().await;
            return Ok(AttemptLoopEnd::Steered {
                partial_assistant: seams.stream.raw_text().to_owned(),
            });
        }

        if let Err(AttemptFailureError::Provider { error, .. }) = &outcome
            && let Some(limit) = size_retry.lowered_for(
                error,
                RejectedRequest {
                    images_sent: fitted.images_sent(),
                    serialized_bytes: fitted.body().map(str::len),
                    replay_safe: seams.stream.progress().is_attempt_replay_safe(),
                    cancelled: seams.cancel.is_cancelled(),
                },
            )
        {
            seams.state.lower_request_byte_limit(route.model.clone(), limit);
            let update = seams.summary.finish_token_request_without_usage(false);
            seams
                .stream
                .publish_token_progress(update, seams.summary.token_progress())
                .await;
            reopen_stream = true;
            continue;
        }

        if let Err(failure @ AttemptFailureError::Provider { error, .. }) = &outcome
            && !correction_spent
            && let Some(hooked) = hooked.as_ref()
            && let Some(seam) = seams.model_call.as_ref()
            && HttpRefusal::of(failure)
                .is_some_and(|refusal| !refusal.rejected_the_credential() && !refusal.worth_asking_again())
            && seams.stream.progress().is_attempt_replay_safe()
            && !seams.cancel.is_cancelled()
            && let Some(correction) = seam.recover(hooked, error, &request.hook_messages(seam.hook)).await
        {
            if let RefusalRecovery::Restore(note) = &correction {
                seams.suffix.messages_mut().push(refusal_note(note.clone()));
            }
            correction_spent = true;
            recovery = Some(correction);
            size_retry.restart();
            let update = seams.summary.finish_token_request_without_usage(false);
            seams
                .stream
                .publish_token_progress(update, seams.summary.token_progress())
                .await;
            reopen_stream = true;
            continue;
        }

        if let Err(AttemptFailureError::Provider { error, .. }) = &outcome
            && overflow.shed_for(
                error,
                OverflowFacts {
                    history: &turn.job.history,
                    capabilities: turn.capabilities,
                    replay_safe: seams.stream.progress().is_attempt_replay_safe(),
                    cancelled: seams.cancel.is_cancelled(),
                },
            )
        {
            seams.history_changed();
            recovery = None;
            size_retry.restart();
            let update = seams.summary.finish_token_request_without_usage(false);
            seams
                .stream
                .publish_token_progress(update, seams.summary.token_progress())
                .await;
            reopen_stream = true;
            continue;
        }

        if let Err(AttemptFailureError::Provider { error, .. }) = &outcome
            && overflow.may_compact(
                error,
                OverflowFacts {
                    history: &turn.job.history,
                    capabilities: turn.capabilities,
                    replay_safe: seams.stream.progress().is_attempt_replay_safe(),
                    cancelled: seams.cancel.is_cancelled(),
                },
            )
            && let Some(history_recovery) = seams.history_recovery
            && seams
                .state
                .compacted
                .compact(
                    history_recovery,
                    turn.config.history.keep_recent_tokens(),
                    seams.suffix.messages(),
                    turn.listing_in_history,
                    ((turn.config.history.includes_active_task() || history_recovery.summarizes_first_task())
                        && turn.durable_history.is_empty())
                    .then_some(turn.current_user_message),
                )
                .await
        {
            overflow.compacted();
            seams.history_changed();
            recovery = None;
            size_retry.restart();
            let update = seams.summary.finish_token_request_without_usage(false);
            seams
                .stream
                .publish_token_progress(update, seams.summary.token_progress())
                .await;
            reopen_stream = true;
            continue;
        }

        let refusal = outcome.as_ref().err().and_then(HttpRefusal::of);
        let settled = match outcome {
            Ok(mut settled) => {
                // First, so that nothing which hears of the calls meets one id twice.
                call_ids.claim(
                    &mut settled.completion.tool_calls,
                    &ProviderSelection {
                        provider: turn.job.provider,
                        model: route.model.clone(),
                    },
                );
                Some(settled)
            }
            Err(failure) => {
                if refusal.is_none() {
                    let account = FailedAttemptAccount::of(
                        &failure,
                        seams.state.recovery.attempt as usize,
                        seams.state.recovery.cause,
                    );
                    let update = seams.summary.finish_token_request_without_usage(
                        account.delivery() == trogonai_harness_contracts::provider::Delivery::PossiblySent,
                    );
                    seams
                        .stream
                        .publish_token_progress(update, seams.summary.token_progress())
                        .await;
                    let next = settle_unanswered(&mut seams, &turn, &route, &failure, None).await?;
                    match next {
                        AfterFailedAttempt::Retry => {
                            reopen_stream = true;
                            continue;
                        }
                        AfterFailedAttempt::Over => return Ok(AttemptLoopEnd::Over),
                    }
                }
                None
            }
        };

        let refused = ProviderCompletion::default();
        if let Some(settled) = &settled {
            let count = seams
                .completed_reply_count
                .checked_add(1)
                .ok_or(crate::runtime_deps::UsagePersistenceError::Unavailable)?;
            *seams.completed_reply_count = count;
            let usage = settled.completion.usage;
            seams.state.reply_tokens_spent = seams
                .state
                .reply_tokens_spent
                .saturating_add(usage.input_tokens.unwrap_or(0))
                .saturating_add(usage.output_tokens.unwrap_or(0));
            if let Some(session) = session_budget(seams.session_spent, seams.parent_budget, turn.config) {
                session.charge(usage);
            }
            if let Some(tally) = seams.usage {
                tally
                    .report_reply_usage(
                        crate::runtime_deps::ReplyUsagePosition {
                            turn: trogonai_harness_types::TurnId::new(turn.turn_id.get()),
                            step: seams.step_id,
                            reply: NonZeroU64::new(count)
                                .ok_or(crate::runtime_deps::UsagePersistenceError::Unavailable)?,
                        },
                        usage,
                    )
                    .await?;
                if let Some(provider) = settled.completion.served_provider.clone() {
                    tally.report_served_provider(provider).await;
                }
            }
        }
        if let Some(settled) = &settled
            && let Some(hooked) = hooked.take()
            && let Some(seam) = seams.model_call.as_mut()
        {
            // The replacement is kept before the hook hears the answer, so a session that can
            // no longer be written stops here rather than after the hook has moved on from it.
            if let Some(adoptions) = seam.adoptions
                && let Some(transcript) = hooked.adoption(request.messages(), &settled.completion)
            {
                match adoptions.adopt(&transcript).await {
                    Ok(()) => seam.ledger.adopted(transcript),
                    Err(TranscriptAdoptionError::WriterLost(lost)) => {
                        seams.stream.flush().await;
                        return Err(lost.into());
                    }
                    Err(TranscriptAdoptionError::Unsaved(reason)) => {
                        seam.ledger.history_changed();
                        trace_log!(*seams.tracer, "agent", "adopted transcript not kept err={reason}");
                        seams
                            .recording
                            .notices
                            .push_system(&format!(
                                "The replaced conversation this call carried was not kept for the session ({reason}), so a reload starts from the turns as recorded."
                            ))
                            .await;
                    }
                }
            }
            let line = seam
                .hook
                .after_call(&ModelCallReport {
                    call: hooked.call,
                    model: &route.model,
                    usage: settled.completion.usage,
                    started_at: request_started,
                    elapsed: seams.clock.now().duration_since(request_started).unwrap_or_default(),
                    replaced: hooked.carried.is_some(),
                    sent: &request.hook_messages(seam.hook),
                    reply: &settled.completion,
                })
                .await;
            seam.ledger.accepted(hooked.carried, seams.suffix.messages());
            seam.ledger.remember_answer(AnsweredStep {
                call: hooked.call,
                model: route.model.clone(),
                usage: settled.completion.usage,
                context_window: turn.capabilities.context_window().map(NonZeroU32::get),
                started_at: request_started,
            });
            if let Some(line) = line {
                seams.recording.notices.push_system(&line).await;
            }
        }
        let answer = settled.as_ref().map_or(&refused, |settled| &settled.completion);

        if settled.is_some()
            && let Some(paused) = uncertain_tool_pause(
                &seams.state.recovery,
                SettledStream {
                    answer: Some(answer),
                    progress: seams.stream.progress(),
                    route: route.clone(),
                    assistant_source: checkpoint_source.clone(),
                },
                seams.tracer,
                seams.context,
            )
        {
            pause_turn(
                PauseSeams {
                    checkpoints: seams.checkpoints,
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    answer: &mut *seams.stream,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    finalization: &mut *seams.finalization,
                    finish_trace: &mut *seams.finish_trace,
                },
                InterruptedTurn {
                    turn_id: turn.turn_id,
                    user: turn.user.clone(),
                    current_turn_messages: seams.suffix.messages(),
                },
                paused,
            )
            .await?;
            return Ok(AttemptLoopEnd::Over);
        }

        if settled.is_some() && materializes_provider_tools(answer.disposition()) {
            materialize_confirmed_provider_tools(
                &mut *seams.suffix,
                seams.stream.provisional_statuses_mut(),
                seams.recording,
                seams.preparation,
                answer,
            )?;
        }

        // A host that journals tool intent records the calls itself, before they run.
        let running = settled
            .as_ref()
            .filter(|_| !seams.checkpoints.is_some_and(|store| store.journals_progress()))
            .and_then(|settled| messages_with_running_calls(seams.suffix.messages(), &settled.completion));
        persist_recovery_checkpoint(
            seams.checkpoints,
            seams.clock,
            InterruptedTurn {
                turn_id: turn.turn_id,
                user: turn.user.clone(),
                current_turn_messages: running.as_deref().unwrap_or_else(|| seams.suffix.messages()),
            },
            settled_checkpoint(
                &seams.state.recovery,
                SettledStream {
                    answer: settled.as_ref().map(|settled| &settled.completion),
                    progress: seams.stream.progress(),
                    route: route.clone(),
                    assistant_source: checkpoint_source.clone(),
                },
            ),
            seams.tracer,
            seams.context,
        )
        .await?;

        let update = seams
            .summary
            .reconcile_token_request(answer.usage, answer.delivery_ambiguous);
        seams
            .stream
            .publish_token_progress(update, seams.summary.token_progress())
            .await;

        if refusal.as_ref().is_some_and(HttpRefusal::rejected_the_credential) {
            let refresher = seams.credential.refresher;
            let renewed = if let Some(running) = seams.credential.running() {
                renew_after_refusal(
                    &mut seams.state.recovery,
                    refresher,
                    running,
                    !credentials.may_re_authenticate(),
                    seams.tracer,
                    seams.context,
                )
                .await
            } else {
                None
            };
            if seams.credential.adopt(renewed) {
                credentials.re_authenticated();
                reopen_stream = true;
                continue;
            }
        }

        seams.summary.add_thinking_wait(
            request_started,
            seams
                .stream
                .first_model_output_at()
                .unwrap_or_else(|| seams.clock.now()),
        );

        if let Some(refusal) = &refusal
            && refusal.worth_asking_again()
        {
            let diagnostic = refusal.diagnostic();
            seams.state.latest_recovery_diagnostic = Some(diagnostic.clone());
            let tool =
                effective_recovery_tool_evidence(seams.state.recovery.tool_evidence, None, seams.stream.progress());
            let replay_safe = seams.stream.progress().is_replay_safe();
            let assistant_source = seams.stream.raw_text().to_owned();
            let next = settle_recovered_attempt(
                RecoveredSeams {
                    checkpoints: seams.checkpoints,
                    failed_prompt_restorer: seams.failed_prompt_restorer,
                    job: turn.job,
                    origin: turn.config.authority.origin,
                    clock: seams.clock,
                    timer: seams.timer,
                    tracer: seams.tracer,
                    context: seams.context,
                    cancel: seams.cancel,
                    answer: &mut *seams.stream,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    row_context: seams.row_context,
                    preparation: seams.preparation,
                    finalization: &mut *seams.finalization,
                    finish_trace: &mut *seams.finish_trace,
                    record: &mut *seams.record,
                    stop_state: &mut *seams.stop_state,
                    plan: &mut seams.state.recovery,
                    abandoned: &mut *seams.abandoned,
                    route: &mut route,
                },
                RecoveredFailure {
                    cause: refusal.cause(),
                    diagnostic,
                    tool,
                    retry_after: refusal.retry_after(),
                    replay_safe,
                    assistant_source: &assistant_source,
                    tool_calls: &[],
                    answered: None,
                    selected_model: &turn.job.route.model,
                    turn_id: turn.turn_id,
                    user: turn.user,
                    current_turn_messages: seams.suffix.messages(),
                    completed_tool_names: seams.suffix.completed_tool_names(),
                },
            )
            .await?;
            match next {
                AfterRecoveredAttempt::Retry => {
                    reopen_stream = true;
                    continue;
                }
                AfterRecoveredAttempt::Over => return Ok(AttemptLoopEnd::Over),
                AfterRecoveredAttempt::CarryOn => {}
            }
        }

        if seams.stream.raw_text().is_empty()
            && let Some(content) = settled
                .as_ref()
                .and_then(|settled| settled.completion.content.as_deref())
                .filter(|content| !content.is_empty())
        {
            seams.stream.on_content_chunk(content).await;
        }
        seams.stream.flush().await;

        let streamed = seams.stream.raw_text().to_owned();
        let partial = assistant_so_far(&streamed, settled.as_ref().map(|s| &s.completion)).to_owned();
        if seams.stop_state.retained_candidate.is_some() {
            seams.stop_state.record_latest_partial(&partial);
        }

        if seams.cancel.is_cancelled() {
            persist_terminal_checkpoint(
                seams.checkpoints,
                seams.clock,
                InterruptedTurn {
                    turn_id: turn.turn_id,
                    user: turn.user.clone(),
                    current_turn_messages: seams.suffix.messages(),
                },
                RecoveryDecision {
                    cause: seams.state.recovery.cause,
                    strategy: Some(crate::recovery::Strategy::Stop),
                    tool_state: effective_recovery_tool_evidence(
                        seams.state.recovery.tool_evidence,
                        Some(answer),
                        seams.stream.progress(),
                    ),
                    assistant_source: partial.clone(),
                    route: route.clone(),
                    attempts: RecoveryAttempts::new(seams.state.recovery.attempt_limit, seams.state.recovery.attempt)
                        .settled(),
                },
                seams.tracer,
                seams.context,
            )
            .await?;
            let cancelled: Vec<CancelledCall> = answer.tool_calls.iter().map(CancelledCall::pending).collect();
            finish_cancelled_calls(
                seams.stream.provisional_statuses_mut(),
                seams.row_context,
                seams.preparation,
                &cancelled,
            )?;
            interrupt_turn(
                InterruptSeams {
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    finalization: &mut *seams.finalization,
                    finish_trace: &mut *seams.finish_trace,
                    record: &mut *seams.record,
                },
                StoppedTurn {
                    user: turn.user,
                    partial_assistant: Some(&partial),
                    active_tool_call: None,
                    completed_tool_names: seams.suffix.completed_tool_names(),
                    current_turn_messages: seams.suffix.messages(),
                    retained_candidate: seams.stop_state.retained_candidate.as_deref(),
                },
            )
            .await?;
            clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
            return Ok(AttemptLoopEnd::Over);
        }

        let failed = settled.as_ref().and_then(|settled| answer_failure(&settled.completion));
        if let Some((cause, diagnostic)) = failed.clone() {
            seams.state.latest_recovery_diagnostic = Some(diagnostic.clone());
            let tool = effective_recovery_tool_evidence(
                seams.state.recovery.tool_evidence,
                Some(answer),
                seams.stream.progress(),
            );
            let progress = seams.stream.progress();
            let answered = (answer.disposition() == Disposition::ProviderFailure).then_some(FailedAnswer {
                completion: answer,
                progress,
            });
            let next = settle_recovered_attempt(
                RecoveredSeams {
                    checkpoints: seams.checkpoints,
                    failed_prompt_restorer: seams.failed_prompt_restorer,
                    job: turn.job,
                    origin: turn.config.authority.origin,
                    clock: seams.clock,
                    timer: seams.timer,
                    tracer: seams.tracer,
                    context: seams.context,
                    cancel: seams.cancel,
                    answer: &mut *seams.stream,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    row_context: seams.row_context,
                    preparation: seams.preparation,
                    finalization: &mut *seams.finalization,
                    finish_trace: &mut *seams.finish_trace,
                    record: &mut *seams.record,
                    stop_state: &mut *seams.stop_state,
                    plan: &mut seams.state.recovery,
                    abandoned: &mut *seams.abandoned,
                    route: &mut route,
                },
                RecoveredFailure {
                    cause,
                    diagnostic,
                    tool,
                    retry_after: None,
                    replay_safe: provider_failure_replay_safe(answer, progress),
                    assistant_source: &partial,
                    tool_calls: &answer.tool_calls,
                    answered,
                    selected_model: &turn.job.route.model,
                    turn_id: turn.turn_id,
                    user: turn.user,
                    current_turn_messages: seams.suffix.messages(),
                    completed_tool_names: seams.suffix.completed_tool_names(),
                },
            )
            .await?;
            match next {
                AfterRecoveredAttempt::Retry => {
                    reopen_stream = true;
                    continue;
                }
                AfterRecoveredAttempt::Over => return Ok(AttemptLoopEnd::Over),
                // There is no answer to carry on with, so the turn ends as it
                // does for any response that could not be used.
                AfterRecoveredAttempt::CarryOn
                    if cause == FailureCause::ResponseMalformed
                        && let Some(settled) = &settled =>
                {
                    let failure = AttemptFailureError::Provider {
                        error: ProviderError::Malformed(
                            settled.completion.provider_failure_detail.clone().unwrap_or_default(),
                        ),
                        metric: Box::new(settled.metric.clone()),
                    };
                    settle_unanswered(&mut seams, &turn, &route, &failure, Some(cause)).await?;
                    return Ok(AttemptLoopEnd::Over);
                }
                AfterRecoveredAttempt::CarryOn => {}
            }
        }

        if settled.is_some()
            && let Some(failure) = ProviderFailure::of(
                answer,
                failed.map(|(_, diagnostic)| diagnostic),
                ProviderFailureInput {
                    progress: seams.stream.progress(),
                    attempt: Attempt::new(seams.state.recovery.attempt + 1, seams.state.recovery.attempt_limit),
                },
            )
        {
            let end = end_on_provider_failure(
                ProviderFailureSeams {
                    tracer: seams.tracer,
                    context: seams.context,
                    recovery_line: &mut *seams.recovery_line,
                    statuses: seams.statuses,
                    advisor: seams.advisor,
                    finish_trace: &mut *seams.finish_trace,
                },
                &failure,
                FailedRoute {
                    selected_model: &turn.job.route.model,
                    route: &route,
                    attempts: seams.state.recovery.attempt as usize + 1,
                    completion: answer,
                },
            )
            .await;
            restore_prompt_after_terminal_failure(seams.failed_prompt_restorer, turn.job, turn.config.authority.origin)
                .await;
            return Err(end.into());
        }

        let sent = request.settled_by(route.model.clone(), seams.state.recovery.strategy);
        return Ok(match (settled, refusal) {
            (Some(settled), _) => AttemptLoopEnd::Answered(Box::new(AnsweredAttempt { request: sent, settled })),
            (None, Some(refusal)) => AttemptLoopEnd::Refused(Box::new(RefusedAttempt { request: sent, refusal })),
            (None, None) => unreachable!("an attempt that neither answered nor refused retries"),
        });
    }
}

/// Settles an attempt that left the turn with no answer to use.
/// The session's budget under its ceiling and the budgets above it, when
/// anything keeps count of what it spent.
fn session_budget<'s>(
    tokens: Option<&'s crate::session_spend::SessionTokens>,
    parent: Option<&'s crate::session_spend::SessionBudget<'s>>,
    config: &RuntimeConfig,
) -> Option<crate::session_spend::SessionBudget<'s>> {
    tokens.map(|tokens| crate::session_spend::SessionBudget::new(tokens, config.session_tokens, parent))
}

async fn settle_unanswered(
    seams: &mut AttemptLoopSeams<'_, '_, '_, '_, '_, '_, '_>,
    turn: &AttemptLoopTurn<'_>,
    route: &RecoveryRoute,
    failure: &AttemptFailureError,
    exhausted: Option<FailureCause>,
) -> Result<AfterFailedAttempt, FailedAttemptError> {
    let progress = seams.stream.progress();
    let streamed = seams.stream.raw_text().to_owned();
    settle_failed_attempt(
        FailedAttemptSeams {
            checkpoints: seams.checkpoints,
            failed_prompt_restorer: seams.failed_prompt_restorer,
            job: turn.job,
            origin: turn.config.authority.origin,
            clock: seams.clock,
            timer: seams.timer,
            tracer: seams.tracer,
            context: seams.context,
            pause: seams.pause,
            cancel: seams.cancel,
            answer: &mut *seams.stream,
            recovery_line: &mut *seams.recovery_line,
            statuses: seams.statuses,
            lifecycle: seams.row_context.sink,
            registry: seams.row_context.registry,
            finalization: &mut *seams.finalization,
            finish_trace: &mut *seams.finish_trace,
            record: &mut *seams.record,
            stop_state: &mut *seams.stop_state,
            summary: &*seams.summary,
            plan: &mut seams.state.recovery,
            abandoned: &mut *seams.abandoned,
        },
        FailedAttemptFacts {
            failure,
            exhausted,
            progress,
            assistant_source: &streamed,
            turn_id: turn.turn_id,
            user: turn.user,
            current_turn_messages: seams.suffix.messages(),
            completed_tool_names: seams.suffix.completed_tool_names(),
            route,
        },
    )
    .await
}

// A host may leave a catalog-default reply to the Responses endpoint.
// A caller-supplied ceiling must never increase, even when the window grows.
fn fit_reply(
    policy: trogonai_harness_contracts::provider::ResponsesOutputLimit,
    requested: Option<u32>,
    catalog: Option<u32>,
    available: u32,
) -> Option<u32> {
    if policy == trogonai_harness_contracts::provider::ResponsesOutputLimit::ProviderWindow
        && requested.is_some()
        && requested == catalog
    {
        return None;
    }
    Some(requested.unwrap_or(available).min(available))
}

/// Measures what a request would cost before it is ever sent.
fn measure_request_budget(
    body: Option<&str>,
    sent: &ProviderRequest,
    messages: &[Message],
    calibration: Option<RequestTokenCalibration>,
) -> Option<RequestCost> {
    let body = body?;
    let verified_image_count: usize = sent
        .images
        .message_indexes()
        .map(|index| sent.images.for_message(index).len())
        .sum();
    let measured = measure_provider_request(
        body,
        ProviderRequestMeasurementInput {
            messages,
            verified_image_count,
        },
    )
    .ok()?;
    Some(match calibration {
        Some(calibration) => calibrate_provider_request(measured, calibration),
        None => measured,
    })
}

#[cfg(test)]
mod tests;
