//! The state one run of the prompt loop carries.

use std::borrow::Cow;
use std::num::NonZeroU64;

use trogonai_harness_contracts::Delivery;
use trogonai_harness_contracts::hook::{StopAction, join_visible_segments};
use trogonai_harness_contracts::provider::VisionMode;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::{TraceContext, Tracer};
use trogonai_harness_images::catalog::{ImageIdError, validate_image_ids};
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_permissions::root_context::RootContextError;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::lifecycle_id::{StepId, ToolPresentationGroupId};
use trogonai_harness_types::{Message, ModelFailureDiagnostic, ModelId, ToolCall, TurnId};

use crate::checkpoint::{RecoveryAttempts, RecoveryRoute, RecoveryState, StreamProgress, semantic_attempt_limit};
use crate::context_contract::DeliveryState;
use crate::finalization::PromptOutcome;
use crate::gateway_step::{FirstCallToolChoice, SelectedDynamicTools};
use crate::permission_recovery::{
    ExhaustedTurn, PERMISSION_RECOVERY_FINAL_GUIDANCE, PermissionRecoveryPlan, permission_recovery_plan,
};
use crate::prompt_context::{GatewayRequestMessages, RequestTokenCalibration, StepOverlay};
use crate::prompt_queue::QueuedPrompt;
use crate::recovery::{Decision, FailureCause, Progress, RetryPacing, StallPolicy, Strategy, ToolEvidence};
use crate::recovery_pause::pause_requested;
use crate::request_image_budget::RequestByteLimit;
use crate::route_status::default_recovery_diagnostic;
use crate::runtime_config::{
    REPORT_DUE_WRAP_UP_GUIDANCE, REPORT_DUE_WRAP_UP_MARK, RuntimeConfig, STEP_LIMIT_WRAP_UP_GUIDANCE,
    STEP_LIMIT_WRAP_UP_MARK, StepBudget,
};
use crate::runtime_deps::ParentTurnDeliveryAck;
use crate::telemetry::trace_step_begin;
use crate::tool_admission::{IdenticalFailureEscalationState, TerminalValidationRetryState, TurnFileMutationDenials};
use crate::tool_presentation::presentation_group_for_step;
use crate::tool_presentation::{LifecycleDeliveryFailedError, ProvisionalToolStatuses, ToolLifecycleSink};
use crate::vision::VisionRoute;

/// What a stop hook has produced during this prompt.
///
/// A stop hook can add to the assistant's answer, and it can run more than once
/// while the loop is still deciding whether the turn is over. The retained
/// candidate is what it has contributed; the latest partial is what the
/// assistant had written when the loop last looked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommonStopState {
    /// What the stop hook contributed, when it contributed anything.
    pub retained_candidate: Option<String>,
    /// What the assistant had written when the loop last looked.
    pub latest_partial: Option<String>,
    /// Whether the stop hook has already run for this turn.
    pub dispatched: bool,
    /// Whether the loop is building the answer the turn ends on.
    pub terminal_materializing: bool,
}

impl CommonStopState {
    /// Records what the assistant had written, treating nothing as nothing.
    ///
    /// Empty text clears the partial rather than storing an empty one, so "the assistant wrote
    /// nothing" and "nobody has looked" stay the same state, which is what every reader tests
    /// for.
    pub fn record_latest_partial(&mut self, partial: &str) {
        self.latest_partial = if partial.is_empty() {
            None
        } else {
            Some(partial.to_owned())
        };
    }

    /// Hands the answer the turn settled on to whoever decides what happens next.
    ///
    /// Once a `Stop` handler has already seen an answer, or there is none to
    /// ask, the turn ends on what a hook contributed followed by what the model
    /// said. Otherwise the answer becomes the retained candidate and supersedes
    /// the partial it was built from, so the handler is shown the whole answer
    /// rather than the whole answer plus the fragment it grew out of.
    pub fn hand_over(&mut self, stop_may_still_be_asked: bool, history: &str) -> AnswerHandover {
        if stop_may_still_be_asked {
            self.retained_candidate = Some(history.to_owned());
            self.latest_partial = None;
            return AnswerHandover::Consults;
        }
        self.terminal_materializing = self.retained_candidate.is_some();
        AnswerHandover::Ends(join_visible_segments(self.retained_candidate.as_deref(), Some(history)))
    }

    /// Records that a `Stop` handler answered, and what it decided.
    ///
    /// The handler is asked at most once whatever it says, so the answer itself
    /// closes the question of whether to ask again.
    pub const fn stop_answered(&mut self, action: &StopAction) {
        self.dispatched = true;
        if matches!(action, StopAction::Allow) {
            self.terminal_materializing = true;
        }
    }

    /// The answer a turn that ends without the model's own words ends on.
    ///
    /// Nothing was contributed means nothing to end on, which is not the same as ending on an
    /// empty answer that a handler wrote.
    #[must_use]
    pub fn ended_on_retained(&self) -> String {
        if self.retained_candidate.is_none() {
            return String::new();
        }
        join_visible_segments(self.retained_candidate.as_deref(), self.latest_partial.as_deref())
    }

    /// What a recovery checkpoint should record as the assistant's source.
    ///
    /// A stop hook's contribution comes before the attempt that was interrupted,
    /// so a checkpoint written mid-turn has to hold both. Without a stop hook the
    /// attempt is the whole of it.
    #[must_use]
    pub fn checkpoint_assistant_source<'s>(&'s self, attempt_source: &'s str) -> Cow<'s, str> {
        match &self.retained_candidate {
            None => Cow::Borrowed(attempt_source),
            Some(retained) => Cow::Owned(join_visible_segments(Some(retained), Some(attempt_source))),
        }
    }
}

/// What a turn does with the answer it has settled on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerHandover {
    /// Nothing is left to ask, so the turn ends on this text.
    Ends(String),
    /// A `Stop` handler has not seen this answer and is asked about it first.
    Consults,
}

/// The parent-turn deliveries that reading this turn's context acknowledges.
///
/// A delivery is acknowledged once the request that carried it may have reached
/// the model. A request that definitely never left stays pending, so the next
/// parent turn projects the same deliveries again rather than dropping them; a
/// request whose fate is unknown is acknowledged, so an ambiguous failure cannot
/// deliver the same parent context twice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParentTurnDeliveryState {
    acknowledgements: Vec<ParentTurnDeliveryAck>,
    acknowledged: bool,
}

impl ParentTurnDeliveryState {
    /// The deliveries carried by one turn's parent context.
    #[must_use]
    pub const fn new(acknowledgements: Vec<ParentTurnDeliveryAck>) -> Self {
        Self {
            acknowledgements,
            acknowledged: false,
        }
    }

    /// The deliveries still waiting to be acknowledged.
    ///
    /// Empty once they have been, so a caller cannot acknowledge them twice.
    #[must_use]
    pub fn pending(&self) -> &[ParentTurnDeliveryAck] {
        if self.acknowledged {
            return &[];
        }
        &self.acknowledgements
    }

    /// Whether these deliveries have been acknowledged.
    #[must_use]
    pub const fn is_acknowledged(&self) -> bool {
        self.acknowledged
    }

    /// Acknowledges the deliveries, if the request carrying them may have
    /// arrived.
    ///
    /// `PossiblySent` is the boundary: a request whose fate is unknown may have
    /// reached the model, and acknowledging it is what stops the same parent
    /// context from being delivered twice. A request that provably never left
    /// leaves them pending, so the next parent turn projects them again.
    ///
    /// Returns the deliveries to acknowledge, and nothing when there is nothing
    /// to acknowledge.
    pub fn observe_delivery(&mut self, delivery: Delivery) -> Option<&[ParentTurnDeliveryAck]> {
        if delivery == Delivery::DefinitelyUnsent {
            return None;
        }
        self.take_pending()
    }

    /// Takes the deliveries to acknowledge, if there are any left to take.
    ///
    /// Returns nothing when they have already been taken or there were none, so
    /// the caller does not have to track which of those it is.
    pub fn take_pending(&mut self) -> Option<&[ParentTurnDeliveryAck]> {
        if self.acknowledged || self.acknowledgements.is_empty() {
            return None;
        }
        self.acknowledged = true;
        Some(&self.acknowledgements)
    }
}

/// Wall-clock state for autonomous recovery within one turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryWatchdog {
    /// When this turn entered recovery.
    started_at: Option<std::time::SystemTime>,
    /// The last streamed output byte count observed at a failure.
    last_progress: Option<usize>,
    /// When a failure first arrived at that progress point.
    last_progress_at: Option<std::time::SystemTime>,
    /// How many consecutive failures arrived at that progress point.
    failures_at_progress: u32,
    /// When those failures count as a stall.
    policy: StallPolicy,
}

impl RecoveryWatchdog {
    /// A watchdog that judges stalls by `policy`.
    #[must_use]
    pub const fn new(policy: StallPolicy) -> Self {
        Self {
            started_at: None,
            last_progress: None,
            last_progress_at: None,
            failures_at_progress: 0,
            policy,
        }
    }

    /// Elapsed recovery time from a wall-clock anchor.
    ///
    /// Wall-clock deltas can go negative under NTP correction; a backward step
    /// reads as zero elapsed, never a trap.
    #[must_use]
    pub fn recovery_elapsed(&self, now: std::time::SystemTime) -> Option<std::time::Duration> {
        let started = self.started_at?;
        now.duration_since(started).ok().or(Some(std::time::Duration::ZERO))
    }

    /// Records a failure and returns whether the exchange has stalled.
    #[must_use]
    pub fn observe_failure(
        &mut self,
        now: std::time::SystemTime,
        track_progress: bool,
        progress_bytes: usize,
    ) -> Progress {
        if !track_progress {
            return Progress::Unknown;
        }
        if self.started_at.is_none() {
            self.started_at = Some(now);
        }
        if self.last_progress == Some(progress_bytes) {
            self.failures_at_progress = self.failures_at_progress.saturating_add(1);
        } else {
            self.last_progress = Some(progress_bytes);
            self.last_progress_at = Some(now);
            self.failures_at_progress = 1;
        }
        let quiet = self
            .last_progress_at
            .and_then(|since| now.duration_since(since).ok())
            .unwrap_or_default();
        self.policy.judge(quiet, self.failures_at_progress)
    }

    /// Clears recovery tracking after a successful answer.
    pub const fn reset(&mut self) {
        self.started_at = None;
        self.last_progress = None;
        self.last_progress_at = None;
        self.failures_at_progress = 0;
    }
}

/// The recovery position a turn starts from.
///
/// A resumed turn inherits the failed turn's route, its spent budget and what
/// it had worked out about why it stopped. A turn whose selection has moved
/// under it inherits none of that: it is not the turn that failed, so it starts
/// on the selection the person now has and with the budget unspent.
///
/// A stored ceiling here is a `NonZeroUsize`, so that reading cannot arise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRecoveryPlan {
    /// The speed the requests of this turn actually go out at.
    pub route_fast_mode: bool,
    /// The most requests this turn may spend.
    pub attempt_limit: u32,
    /// How many of them a failed turn already spent.
    pub attempt: u32,
    /// What the turn is backing off from, which at the start is nothing.
    pub pacing: RetryPacing,
    /// What a resumed turn should do about the failure, when it should resume.
    pub strategy: Option<Strategy>,
    /// Why the turn being resumed stopped.
    pub cause: FailureCause,
    /// What was known about a tool the failed response had asked for.
    pub tool_evidence: ToolEvidence,
    /// Whether the assistant text of the failed turn is still to be restored.
    pub restore_source: bool,
    /// Wall-clock recovery tracking for throttling and stall detection.
    pub watchdog: RecoveryWatchdog,
}

impl TurnRecoveryPlan {
    /// The position a turn that is resuming nothing starts from.
    #[must_use]
    pub const fn fresh(fast_mode: bool, max_provider_attempts: u32) -> Self {
        Self {
            route_fast_mode: fast_mode,
            attempt_limit: semantic_attempt_limit(max_provider_attempts),
            attempt: 0,
            pacing: RetryPacing::Idle,
            strategy: None,
            cause: FailureCause::TransportInterrupted,
            tool_evidence: ToolEvidence::None,
            restore_source: false,
            watchdog: RecoveryWatchdog::new(StallPolicy::DEFAULT),
        }
    }

    /// The position a turn resuming `checkpoint` starts from.
    ///
    /// `selected_model` and `fast_mode` are what the person has chosen now. If
    /// either has moved since the checkpoint was written, or the checkpoint had
    /// already spent everything it was allowed, the budget starts over: the
    /// person asking for something different is a new request, and refusing it
    /// the requests the old one used up would strand them.
    #[must_use]
    pub fn resuming(
        checkpoint: &RecoveryCheckpoint,
        selected_model: &ModelId,
        fast_mode: bool,
        max_provider_attempts: u32,
    ) -> Self {
        let restored = restored_recovery_state(checkpoint);
        let selection_changed = restored.route.differs_from(selected_model, fast_mode);
        let spent = restored.attempts.spent();
        let exhausted = !selection_changed && spent >= restored.attempts.limit;
        if selection_changed || exhausted {
            return Self {
                strategy: restored.strategy(),
                cause: restored.failure_cause(),
                tool_evidence: restored.tool_state,
                restore_source: true,
                ..Self::fresh(fast_mode, max_provider_attempts)
            };
        }
        Self {
            route_fast_mode: restored.route.fast_mode,
            attempt_limit: restored.attempts.restored().limit,
            attempt: spent,
            pacing: RetryPacing::Idle,
            strategy: restored.strategy(),
            cause: restored.failure_cause(),
            tool_evidence: restored.tool_state,
            restore_source: true,
            watchdog: RecoveryWatchdog::new(StallPolicy::DEFAULT),
        }
    }

    /// Carries the turn into the attempt that follows a failed one.
    ///
    /// One move here is one move everywhere.
    pub fn retrying(&mut self, decision: Decision, cause: FailureCause, tool: ToolEvidence) {
        self.tool_evidence = tool;
        if decision.reserve_provider_attempt {
            self.attempt += 1;
        }
        self.strategy = Some(decision.strategy);
        self.cause = cause;
        self.pacing = decision.next_pacing;
    }

    /// Carries the turn into the attempt that follows a renewed credential.
    ///
    /// A renewal is not something the recovery policy decided. What was known about a call in
    /// flight is left alone for the same reason: nothing about it changed.
    pub const fn renewing(&mut self) {
        self.attempt += 1;
        self.strategy = Some(Strategy::RetryRequest);
        self.cause = FailureCause::Authentication;
        self.pacing = RetryPacing::Idle;
    }

    /// Puts the turn back where an attempt that finally worked leaves it.
    ///
    /// Nothing about the failures behind it is carried forward: the request that answered is
    /// the request that answered, and a later failure is judged on its own.
    pub const fn recovered(&mut self) {
        self.strategy = None;
        self.cause = FailureCause::TransportInterrupted;
        self.pacing = RetryPacing::Idle;
        self.tool_evidence = ToolEvidence::None;
        self.watchdog.reset();
    }

    /// Whether the attempt about to run leaves a started call unrun.
    ///
    /// Asking the model to produce the call again abandons the row the attempt before it
    /// opened. It follows from the strategy, so it is asked of the strategy.
    #[must_use]
    pub const fn abandons_started_tool(&self) -> bool {
        matches!(self.strategy, Some(Strategy::RegenerateTool))
    }
}

/// What a checkpoint says, in the vocabulary the recovery policy reads.
fn restored_recovery_state(checkpoint: &RecoveryCheckpoint) -> RecoveryState {
    let attempts = RecoveryAttempts::new(
        u32::try_from(checkpoint.attempts.max().get()).unwrap_or(u32::MAX),
        u32::try_from(checkpoint.attempts.consumed()).unwrap_or(u32::MAX),
    );
    RecoveryState {
        cause: checkpoint.cause,
        action: checkpoint.action,
        tool_state: ToolEvidence::from(checkpoint.tool_state),
        assistant_source: String::from_utf8_lossy(checkpoint.assistant_source.as_bytes()).into_owned(),
        route: RecoveryRoute::new(
            checkpoint.route_model().clone(),
            checkpoint.requested_fast_mode,
            checkpoint.fast_mode,
        ),
        attempts: if checkpoint.attempts.outstanding_reservation() {
            attempts.reserving()
        } else {
            attempts
        },
    }
}

/// The attempt a step settled on, once the provider answered.
///
/// Nothing reads the defaults, because everything that reads them runs after that assignment.
/// They are one value here, produced rather than defaulted, so a step cannot read what the last
/// attempt sent while believing no attempt was made.
#[derive(Debug, Clone, PartialEq)]
pub struct SettledAttempt {
    /// The messages the answered request actually carried.
    pub request_messages: Vec<Message>,
    /// The messages a recovery continuation was rebuilt from.
    pub recovery_source_messages: Vec<Message>,
    /// The model that answered, which is not always the one selected.
    pub model: ModelId,
    /// How the request handed the model its images.
    pub vision_route: VisionRoute,
    /// What the request said about the model needing to look at them.
    pub vision_mode: VisionMode,
    /// The recovery this attempt was carrying out, when it was carrying one.
    pub recovery_strategy: Option<Strategy>,
}

impl SettledAttempt {
    /// Whether this answer continues an interrupted one rather than starting it.
    #[must_use]
    pub const fn is_recovery_continuation(&self) -> bool {
        self.recovery_strategy.is_some()
    }

    /// Whether the turn is meaningless unless the model looks at the images.
    #[must_use]
    pub fn requires_vision(&self) -> bool {
        self.vision_mode == VisionMode::Required
    }

    /// Whether the model was handed ids rather than image bytes.
    #[must_use]
    pub fn sent_ids_only(&self) -> bool {
        self.vision_route == VisionRoute::TextOnly
    }
}

/// What one prompt has to be given before its first step runs.
///
/// These are the ones the opening state is computed from; the rest belong to the turn around
/// the loop rather than to the loop.
#[derive(Debug, Clone)]
pub struct TurnLoopStart<'a> {
    /// What this runtime was set up to do.
    pub config: &'a RuntimeConfig,
    /// The prompt being answered.
    pub job: &'a QueuedPrompt,
    /// Whether this runtime gathers context at all.
    pub context_enabled: bool,
    /// The turn the loop is running under.
    pub turn_context: TraceContext,
    /// What the model is told before the conversation.
    pub stable_prefix: &'a [Message],
    /// The conversation the model is answering.
    pub history_messages: &'a [Message],
    /// The notes check the opening started, when the agent keeps notes.
    pub project_notes: Option<crate::project_notes::NotesCheck>,
}

/// Why a prompt loop could not be started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnLoopStartError {
    /// The restored checkpoint retains history without execution authority.
    #[error("the saved turn cannot be continued")]
    NoncontinuableRecovery,
    /// What the person asked could not be put in the form a classifier reads.
    #[error(transparent)]
    RootContext(#[from] RootContextError),
    /// The prompt's attachments are not a list of ids a catalog could answer.
    #[error(transparent)]
    Images(#[from] ImageIdError),
}

/// Everything one run of the step loop carries from step to step.
///
/// The pairs are single values here: the last call is one optional call rather than a name and
/// an id that both start out reading `none`, the resolved dynamic tools are one list of pairs
/// rather than two parallel lists, and the whole recovery position is one [`TurnRecoveryPlan`].
#[derive(Debug)]
pub struct TurnLoopState {
    /// Provider-only view. Checkpoints keep the original execution and tool results.
    pub(crate) compacted: crate::history_recovery::CompactedHistory,
    /// The file changes this turn has already been refused.
    pub file_mutation_denials: TurnFileMutationDenials,
    /// What the previous batch of calls was corrected for.
    pub terminal_validation_retry: TerminalValidationRetryState,
    /// Exact tool-call repeats that failed this turn.
    pub identical_failure_escalation: IdenticalFailureEscalationState,
    /// What context the model has already been shown.
    pub context_delivery: DeliveryState,
    /// What the person actually asked for, as a classifier may read it.
    pub root_intent: Option<RootUserContext>,
    /// The credential this turn's requests go out on.
    pub authorization: trogonai_harness_types::ProviderAuthorization,
    /// The steps in a row that ran tools without the model saying anything.
    pub silent_asks: SilentAsks,
    /// The reviews of its own work this turn has asked the model for.
    pub finish_review: FinishReview,
    /// Whether this turn has kept the agent's notes up to date, when it keeps any.
    pub project_notes: Option<crate::project_notes::NotesCheck>,
    /// The request-local effort of the single resend of a cut-short reply.
    pub length_resend: crate::request_shape::LengthResend,
    /// Which step the turn is on, counting from one.
    pub current_step_index: usize,
    /// The turn and step the last trace line was written under.
    pub last_step_context: TraceContext,
    /// The last call the turn dispatched, when it dispatched one.
    pub last_tool_call: Option<ToolCall>,
    /// How many messages the last request carried.
    pub last_gateway_message_count: usize,
    /// The dynamic tools the turn has resolved.
    pub selected_dynamic_tools: SelectedDynamicTools,
    /// The images the next request carries.
    pub pending_image_ids: Vec<usize>,
    /// The configured first-call tool choice, while it is still unspent.
    pub first_call_tool_choice: FirstCallToolChoice,
    /// The group the turn's tool calls are being drawn under.
    pub presentation_group: Option<ToolPresentationGroupId>,
    /// Where the turn stands with the failure it may be resuming from.
    pub recovery: TurnRecoveryPlan,
    /// The most recent thing a provider said about why it failed.
    pub latest_recovery_diagnostic: Option<ModelFailureDiagnostic>,
    /// What the last exact usage this turn saw calibrated, for the model it
    /// answered.
    pub request_token_calibration: Option<ModelRequestCalibration>,
    /// The request body limit a size rejection taught this turn, for the
    /// model that refused it.
    pub request_byte_limit: Option<ModelRequestByteLimit>,
    /// The phase of the run's time the model was last told about.
    pub run_time_told: Option<crate::run_clock::RunPhase>,
    /// The phase of the turn's step limit the model was last told about.
    pub steps_told: Option<crate::run_clock::RunPhase>,
    /// The input and output tokens of every reply this turn accepted, which
    /// its token budget is checked against before each step.
    pub reply_tokens_spent: u64,
}

/// A request body limit learned from a provider's size rejection, scoped to
/// the model that refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRequestByteLimit {
    /// The model that refused the larger request.
    pub model: ModelId,
    /// The size the next request to it must fit.
    pub limit: RequestByteLimit,
}

/// A prior request's exact usage, scoped to the model that answered it.
///
/// It survives from one step of a turn into the next because nothing about moving to a new step
/// changes what a provider already told this turn about its own token accounting; it is cleared
/// only when compaction replaces the history it was measured against, or ignored outright once
/// the turn's requests go to a different model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequestCalibration {
    /// The model the calibration was measured against.
    pub model: ModelId,
    /// The exact usage itself.
    pub calibration: RequestTokenCalibration,
}

impl TurnLoopState {
    /// Whether the model has been told to wind down, by its run's time or by
    /// its turn's steps.
    #[must_use]
    pub fn told_to_wind_down(&self) -> bool {
        [self.run_time_told, self.steps_told].contains(&Some(crate::run_clock::RunPhase::WindingDown))
    }

    pub(crate) fn validate_recovery(job: &QueuedPrompt) -> Result<(), TurnLoopStartError> {
        if job.recovery.as_ref().is_some_and(|recovery| {
            recovery.checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
        }) {
            return Err(TurnLoopStartError::NoncontinuableRecovery);
        }
        Ok(())
    }

    /// The state a prompt's first step begins in.
    ///
    /// # Errors
    ///
    /// [`TurnLoopStartError`] when the prompt cannot be run at all: its intent
    /// context cannot be written down, or its attachments are not ids.
    pub fn begin(start: TurnLoopStart<'_>) -> Result<Self, TurnLoopStartError> {
        let TurnLoopStart {
            config,
            job,
            context_enabled,
            turn_context,
            stable_prefix,
            history_messages,
            project_notes,
        } = start;
        Self::validate_recovery(job)?;
        let pending_image_ids: Vec<usize> = job.images.iter().map(|attachment| attachment.id).collect();
        if !pending_image_ids.is_empty() {
            validate_image_ids(&pending_image_ids)?;
        }
        Ok(Self {
            file_mutation_denials: TurnFileMutationDenials::default(),
            terminal_validation_retry: TerminalValidationRetryState::default(),
            identical_failure_escalation: IdenticalFailureEscalationState::default(),
            context_delivery: {
                let mut delivery = if context_enabled {
                    DeliveryState::from_snapshot(&job.context_snapshot)
                } else {
                    DeliveryState::default()
                };
                for message in history_messages {
                    if let Message::ContextNote { note } = message {
                        for stamp in &note.sources {
                            delivery.prior_revisions.retain(|prior| prior.source != stamp.source);
                            if !matches!(
                                note.kind,
                                trogonai_harness_types::context_note::ContextNoteKind::ScopedRulesUnavailable
                            ) {
                                delivery.prior_revisions.push(stamp.clone());
                            }
                        }
                    }
                }
                delivery
            },
            root_intent: root_intent(config, job)?,
            authorization: job.route.authorization.clone(),
            silent_asks: SilentAsks::new(),
            finish_review: FinishReview::new(),
            project_notes,
            length_resend: crate::request_shape::LengthResend::default(),
            current_step_index: 0,
            last_step_context: turn_context,
            last_tool_call: None,
            last_gateway_message_count: stable_prefix.len() + history_messages.len() + 1,
            selected_dynamic_tools: SelectedDynamicTools::new(),
            pending_image_ids,
            first_call_tool_choice: FirstCallToolChoice::configured(config.settings.first_call_tool_choice.clone()),
            presentation_group: None,
            recovery: match &job.recovery {
                None => TurnRecoveryPlan::fresh(config.settings.fast_mode, config.gateway.max_provider_attempts),
                Some(resuming) => {
                    let mut plan = TurnRecoveryPlan::resuming(
                        &resuming.checkpoint,
                        &job.route.model,
                        config.settings.fast_mode,
                        config.gateway.max_provider_attempts,
                    );
                    if job.recovery_continuation == crate::prompt_queue::RecoveryContinuation::Yielded {
                        plan.strategy = None;
                    }
                    plan
                }
            },
            latest_recovery_diagnostic: None,
            compacted: Default::default(),
            request_token_calibration: None,
            request_byte_limit: None,
            run_time_told: None,
            steps_told: None,
            reply_tokens_spent: 0,
        })
    }

    /// Puts the turn back where an attempt that finally worked leaves it.
    ///
    /// What a provider last said about a failure goes with the plan it was
    /// said about: keeping it would let a turn that has since been answered
    /// report an old failure as the reason for a new one.
    pub fn recovered(&mut self) {
        self.latest_recovery_diagnostic = None;
        self.recovery.recovered();
    }

    /// The calibration that applies to a request for `model`, when this turn
    /// still has one.
    ///
    /// A calibration measured against a different model prices a shape the
    /// model that will answer this request never produced, so it is withheld
    /// rather than applied.
    #[must_use]
    pub fn request_token_calibration_for(&self, model: &ModelId) -> Option<RequestTokenCalibration> {
        self.request_token_calibration
            .as_ref()
            .filter(|entry| &entry.model == model)
            .map(|entry| entry.calibration)
    }

    /// Records what a settled attempt's exact usage calibrated.
    pub fn calibrate_request_tokens(&mut self, model: ModelId, calibration: RequestTokenCalibration) {
        self.request_token_calibration = Some(ModelRequestCalibration { model, calibration });
    }

    /// Clears calibration measured against history compaction has just
    /// replaced.
    ///
    /// The bytes and the image identity a calibration was measured against
    /// belonged to the request as it stood before compaction; carrying it
    /// forward would price the new, shorter request against a shape it no
    /// longer has.
    pub fn invalidate_request_token_calibration(&mut self) {
        self.request_token_calibration = None;
    }

    /// The body limit a request to `model` must fit, when a rejection taught
    /// this turn one.
    #[must_use]
    pub fn request_byte_limit_for(&self, model: &ModelId) -> Option<RequestByteLimit> {
        self.request_byte_limit
            .as_ref()
            .filter(|entry| &entry.model == model)
            .map(|entry| entry.limit)
    }

    /// Lowers the body limit for `model` to `limit`.
    ///
    /// A limit only ever falls for the model that taught it; one learned for
    /// another model says nothing about this one and is replaced.
    pub fn lower_request_byte_limit(&mut self, model: ModelId, limit: RequestByteLimit) {
        let limit = self
            .request_byte_limit_for(&model)
            .map_or(limit, |current| current.min(limit));
        self.request_byte_limit = Some(ModelRequestByteLimit { model, limit });
    }
}

use crate::constants::{FINISH_REVIEW_LIMIT, FINISH_REVIEW_MIN_STEPS};

/// The reviews a turn asks for before it accepts the model's final answer.
///
/// A model that stops at its first passing smoke test leaves the rest of the
/// task undone, and a run with nobody watching has no one to say "continue".
/// An answer that follows changes the model made is sent back for a check
/// against the request, once the turn has taken [`FINISH_REVIEW_MIN_STEPS`]
/// steps: a shorter task has already checked what it changed, and a review only
/// runs those checks again. Its next answer ends the turn unless it changed
/// something again, and the asking stops after [`FINISH_REVIEW_LIMIT`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FinishReview {
    asked: usize,
    changed: bool,
}

impl FinishReview {
    /// A turn that has asked for no review yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            asked: 0,
            changed: false,
        }
    }

    /// How many reviews the turn has asked for.
    #[must_use]
    pub const fn asked(&self) -> usize {
        self.asked
    }

    /// Notes a step that ran tools; `wrote` says whether one changed a file.
    pub const fn stepped(&mut self, wrote: bool) {
        self.changed |= wrote;
    }

    /// Whether the answer, given after `steps_taken` steps, goes back for a review, spending one.
    pub const fn asks(&mut self, steps_taken: usize) -> bool {
        let asking = self.changed && steps_taken >= FINISH_REVIEW_MIN_STEPS && self.asked < FINISH_REVIEW_LIMIT;
        if asking {
            self.asked += 1;
            self.changed = false;
        }
        asking
    }
}

/// The asks a turn spends on answers that said nothing.
///
/// However the loop branches, the model is asked to say what it did at most once, and for a
/// silent last word at most once more.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SilentAsks {
    asked: bool,
    reasked: bool,
}

impl SilentAsks {
    /// A turn that has asked nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            asked: false,
            reasked: false,
        }
    }

    /// Whether this step is the one that asks the model to say what it did.
    ///
    /// A turn that ran tools and then ended without a word would leave the
    /// person with no answer, however much the model narrated on the way.
    /// Answering yes spends the ask, because a turn that keeps asking the same
    /// thing is a turn that never ends.
    pub const fn asks_for_a_summary(&mut self, completed: bool, spoke: bool, ran_tools: bool) -> bool {
        let asking = completed && !self.asked && !spoke && ran_tools;
        if asking {
            self.asked = true;
        }
        asking
    }

    /// Whether a last word that said nothing is asked for once more, spending the one ask.
    pub const fn reasks(&mut self, last_word: LastWord) -> bool {
        let asking = last_word.asked_again_when_silent() && !self.reasked;
        if asking {
            self.reasked = true;
        }
        asking
    }
}

/// What one step of the loop was opened with.
///
/// They are settled the moment the step opens and never change within it, so they travel
/// together and none of them can be recomputed differently halfway through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOpening {
    /// The turn and step every line about this step is written under.
    pub context: TraceContext,
    /// The group this step's tool calls are drawn under.
    pub presentation_group: ToolPresentationGroupId,
    /// Why this step may call no tool, when it may not.
    pub last_word: Option<LastWord>,
}

impl StepOpening {
    /// Whether this step's request lets the model call no tool at all.
    #[must_use]
    pub const fn forbids_tool_calls(&self) -> bool {
        self.last_word.is_some()
    }
}

/// Why a step is the turn's last word, answered in text with no tool calls allowed.
///
/// Both ask the model for one answer it cannot act on, but they are told
/// different things and fail differently when the model calls a tool anyway,
/// so which one a step is travels with it instead of being re-derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastWord {
    /// Permission recovery ran out of safe alternatives.
    PermissionRecovery,
    /// The step budget allows this step and no more, and the turn spends it
    /// summarizing what it got done.
    StepLimitWrapUp,
    /// A subagent's report fell due before this step, and the step is spent
    /// giving it.
    ReportDue,
}

impl LastWord {
    /// What the model is told on this step, before anything else.
    #[must_use]
    pub const fn guidance(self) -> &'static str {
        match self {
            Self::PermissionRecovery => PERMISSION_RECOVERY_FINAL_GUIDANCE,
            Self::StepLimitWrapUp => STEP_LIMIT_WRAP_UP_GUIDANCE,
            Self::ReportDue => REPORT_DUE_WRAP_UP_GUIDANCE,
        }
    }

    /// Whether this last word is asked for once more when it says nothing.
    ///
    /// Only a report that fell due is: the delegating agent is left with nothing
    /// to use without it, and its deadline holds room for one more request.
    /// A step-limit wrap-up stays the last step it was promised to be, and
    /// recovery's last word ends on the block it reports.
    #[must_use]
    pub const fn asked_again_when_silent(self) -> bool {
        matches!(self, Self::ReportDue)
    }

    /// The line the runtime ends a successful summary with, so whoever
    /// delegated reads it as unfinished work, when this last word is one.
    #[must_use]
    pub const fn summary_mark(self) -> Option<&'static str> {
        match self {
            Self::PermissionRecovery => None,
            Self::StepLimitWrapUp => Some(STEP_LIMIT_WRAP_UP_MARK),
            Self::ReportDue => Some(REPORT_DUE_WRAP_UP_MARK),
        }
    }

    /// How the turn ends when the model does not answer as told.
    ///
    /// A wrap-up that fails ends exactly as a turn without one would, so the
    /// only thing wrapping up ever changes is a turn that succeeds at it.
    #[must_use]
    pub fn fallback(self, budget: &StepBudget) -> ExhaustedTurn<'_> {
        match self {
            Self::PermissionRecovery => ExhaustedTurn::permission_recovery(),
            Self::StepLimitWrapUp => ExhaustedTurn::step_limit(budget),
            Self::ReportDue => ExhaustedTurn::report_due(),
        }
    }

    /// How the trace names a turn that ended on this last word going wrong.
    #[must_use]
    pub const fn trace_outcome(self) -> PromptOutcome {
        match self {
            Self::PermissionRecovery => PromptOutcome::PermissionRecoveryFallback,
            Self::StepLimitWrapUp => PromptOutcome::StepLimit,
            Self::ReportDue => PromptOutcome::ReportDue,
        }
    }
}

impl TurnLoopState {
    /// Opens step `step`, counting from zero, and says what it was opened with.
    ///
    /// A step that opens after recovery has been exhausted is the model's last
    /// word on the matter: it gets one response and no tool calls. Recovery having
    /// run out of steps entirely is not a state a step can open in, because the
    /// loop condition that let this step run is the same one that decides it.
    ///
    /// A turn whose budget wraps up gets the same kind of last word on the
    /// final step the budget allows, and a subagent the first step it opens
    /// once its report is due (`report_due`), except its first step, which has
    /// done nothing to report yet. Recovery's last word takes precedence when
    /// both fall on one step, because a blocked action is the reason the person
    /// needs to hear.
    pub fn begin_step(
        &mut self,
        config: &RuntimeConfig,
        turn: TurnId,
        step: usize,
        report_due: bool,
        within_turn_suffix: &[Message],
        tracer: &Tracer,
    ) -> StepOpening {
        let plan = permission_recovery_plan(within_turn_suffix, config.steps.limit, step);
        debug_assert_ne!(
            plan,
            PermissionRecoveryPlan::LocalFallback,
            "a step the loop allowed cannot be a step recovery has no room for"
        );
        self.current_step_index = step + 1;
        let step_number = tracer.next_step();
        let step_id = StepId::new(step_number.get());
        let mut context = TraceContext::new().with_step(step_number);
        if let Some(turn_number) = NonZeroU64::new(turn.get()) {
            context = context.with_turn(turn_number);
        }
        if let Some(subagent) = config.subagent {
            context = context.with_subagent(subagent);
        }
        self.last_step_context = context;
        StepOpening {
            context,
            presentation_group: presentation_group_for_step(self.presentation_group, turn, step_id),
            last_word: if plan == PermissionRecoveryPlan::FinalModelResponse {
                Some(LastWord::PermissionRecovery)
            } else if report_due && step > 0 {
                // Before the step-limit wrap-up: a report re-asked on the wrap-up
                // step is still the report that fell due, with its own mark.
                Some(LastWord::ReportDue)
            } else if config.steps.wraps_up_at(step) {
                Some(LastWord::StepLimitWrapUp)
            } else {
                None
            },
        }
    }
}

/// Why an attempt was not made at all.
///
/// They are one answer here, so the two endings cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptRefused {
    /// The person asked the turn to hold where it is.
    PauseRequested,
    /// The turn has spent every request it was allowed.
    BudgetSpent,
}

impl AttemptRefused {
    /// Why the turn stopped, as the checkpoint records it.
    ///
    /// A turn a person paused stopped for whatever it was already dealing
    /// with, which is why the cause it was carrying is kept.
    #[must_use]
    pub const fn cause(self, carried: FailureCause) -> FailureCause {
        match self {
            Self::PauseRequested => carried,
            Self::BudgetSpent => FailureCause::RequestLimitReached,
        }
    }

    /// The line a person is left with.
    #[must_use]
    pub fn diagnostic(self, latest: Option<ModelFailureDiagnostic>) -> Option<ModelFailureDiagnostic> {
        match self {
            Self::PauseRequested => latest,
            Self::BudgetSpent => Some(default_recovery_diagnostic(FailureCause::RequestLimitReached)),
        }
    }
}

/// Whether the attempt about to be made may be made.
///
/// A pause is answered before the budget, so a person who stopped a turn that
/// had also run out is told they stopped it.
#[must_use]
pub fn attempt_refusal(pause: Option<&CancelToken>, attempts: RecoveryAttempts) -> Option<AttemptRefused> {
    if pause_requested(pause) {
        return Some(AttemptRefused::PauseRequested);
    }
    if attempts.spent() >= attempts.limit {
        return Some(AttemptRefused::BudgetSpent);
    }
    None
}

/// What an attempt may still do about the credential it is sending.
///
/// A turn is allowed one forced re-authentication, and taking it also means the attempt after
/// it does not ask for a fresh credential out of routine: the one it is about to send was
/// minted a moment ago. Here spending the retry is what suppresses it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CredentialRefreshPolicy {
    re_authenticated: bool,
    skip_next_preflight: bool,
}

impl CredentialRefreshPolicy {
    /// Whether this attempt asks for a fresh credential before it sends.
    pub const fn preflight_refresh(&mut self) -> bool {
        if self.skip_next_preflight {
            self.skip_next_preflight = false;
            return false;
        }
        true
    }

    /// Whether a rejected credential may still be re-minted for one more try.
    #[must_use]
    pub const fn may_re_authenticate(&self) -> bool {
        !self.re_authenticated
    }

    /// Records the one forced re-authentication a turn is allowed.
    pub const fn re_authenticated(&mut self) {
        self.re_authenticated = true;
        self.skip_next_preflight = true;
    }
}

/// Why a step is closing a row it left standing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepExit {
    /// The person stopped the turn.
    Cancelled,
    /// The step moved on and the call it started never ran.
    Abandoned,
}

/// A call a recovery attempt started that nothing ever ran.
///
/// Asking the model to regenerate a call abandons the row the attempt before it
/// opened. The row is closed when the step ends rather than when the attempt
/// does, because until the step is over a later attempt may still produce the
/// same call and take the row back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbandonedToolStart(bool);

impl AbandonedToolStart {
    /// Records that a recovery attempt left a started call unrun.
    pub const fn opened(&mut self) {
        self.0 = true;
    }

    /// Whether a failed attempt left a row nothing will ever take back.
    ///
    /// A row this attempt's stream opened that the provider never confirmed is
    /// a row no later attempt can match. Recovery having already accounted for
    /// one is what makes the question moot: that row is settled when the step
    /// ends rather than when the attempt does.
    #[must_use]
    pub const fn stranded_by(self, progress: StreamProgress) -> bool {
        !self.0 && progress.saw_tool_start && !progress.saw_provider_tool_start
    }

    /// Closes the row an earlier attempt left standing, now that an answer came.
    ///
    /// The calls the answer asks for are what the row is checked against: a row
    /// naming a call the model has asked for again is that call's row and stays
    /// open for it, and only rows nothing claims are closed as never having
    /// run. Once they are closed there is nothing left abandoned, which is why
    /// this consumes the record of it.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, leaving the row standing for a later attempt.
    pub fn matched(
        self,
        statuses: &mut ProvisionalToolStatuses,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        calls: &[ToolCall],
    ) -> Result<(), LifecycleDeliveryFailedError> {
        if !self.0 {
            return Ok(());
        }
        statuses.finish_unmatched_recovery_starts(sink, registry, turn, calls)
    }

    /// Closes the row the step left standing, if it left one.
    ///
    /// A stopped turn says the call was cancelled; a step that moved on says
    /// the connection went before the call ran. Both are endings, and a row
    /// with no ending reads as a tool still running.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, leaving the row standing for a later attempt.
    pub fn settle(
        self,
        statuses: &mut ProvisionalToolStatuses,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        exit: StepExit,
    ) -> Result<(), LifecycleDeliveryFailedError> {
        if !self.0 {
            return Ok(());
        }
        match exit {
            StepExit::Cancelled => statuses.finish_tracked_cancelled(sink, registry, turn),
            StepExit::Abandoned => statuses.finish_unmatched_recovery_starts(sink, registry, turn, &[]),
        }
    }
}

/// The pieces a step's request is laid out from, beside the overlay.
///
/// The overlay is not here because a step builds its own and the rest of the
/// request is the same at every step of the turn.
#[derive(Debug, Clone, Copy)]
pub struct StepRequestInput<'a> {
    /// What is stable enough for a provider to cache.
    pub stable_prefix: &'a [Message],
    /// The session's own history, already fitted to the budget.
    pub durable_history: &'a [Message],
    /// The prompt this turn is answering.
    pub current_user_message: &'a Message,
    /// What this turn has produced so far.
    pub within_turn_suffix: &'a [Message],
}

impl TurnLoopState {
    /// Lays out the request this step will send, and remembers its length.
    ///
    /// The length is remembered rather than recomputed because a turn that
    /// stops later has to report what its last request carried, and by then
    /// the request itself is gone.
    pub fn open_request(
        &mut self,
        config: &RuntimeConfig,
        overlay: &StepOverlay,
        input: StepRequestInput<'_>,
        tracer: &Tracer,
    ) -> GatewayRequestMessages {
        let request = GatewayRequestMessages::project_request(
            input.stable_prefix,
            overlay.messages(),
            self.compacted.history(input.durable_history),
            self.compacted.task(input.current_user_message).clone(),
            &self.compacted.suffix(input.within_turn_suffix),
            config.request_policy.omit_superseded_context,
        );
        self.last_gateway_message_count = request.messages().len();
        trace_step_begin(
            tracer,
            self.last_step_context,
            self.current_step_index,
            config.steps.limit.count(),
            self.last_gateway_message_count,
        );
        request
    }
}

/// What the person actually asked for, for the turn about to run.
///
/// A turn a subagent is running answers to the authority its parent handed it
/// and never rebuilds one of its own, which is what keeps a child from being
/// able to widen what it is allowed to do by asking for something else.
fn root_intent(config: &RuntimeConfig, job: &QueuedPrompt) -> Result<Option<RootUserContext>, RootContextError> {
    if config.authority.origin == ReviewOrigin::Subagent {
        return Ok(config.authority.context.clone());
    }
    if let Some(queued) = &job.root_user_intent_context {
        return Ok(Some(queued.clone()));
    }
    RootUserContext::from_history(&job.prompt, &job.history).map(Some)
}

#[cfg(test)]
mod tests;
