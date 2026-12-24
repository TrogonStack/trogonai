//! What the agent runtime asks its host for.

use async_trait::async_trait;
use trogonai_harness_auth::{CredentialError, CredentialRefreshMode};
use trogonai_harness_contracts::PermissionTarget;
use trogonai_harness_output::compaction_activity::{Feedback, OperationId, Origin, Stage};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut};
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::notice::SemanticNotice;
use trogonai_harness_types::recovery::{RouteRecoveryStatus, RouteRecoveryUnsafeReason};
use trogonai_harness_types::turn::FinishReason;
use trogonai_harness_types::{
    Credential, CredentialSource, HttpStatus, Message, ModelId, ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId,
};

use trogonai_harness_permissions::grant::SessionGrant;
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_subagent::authority::ResolveError;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::parallel_execution::ToolRunError;
use crate::subagent_execution::turn_context::permission::RecordActivityError;
use crate::tool_contracts::{
    DeferredToolCompletion, LiveToolAuthority, SecondaryPublicationReport, ToolExecutionRequest, ToolExecutionResult,
    TransportPublicationOutcome,
};
use crate::tool_presentation::{LifecycleDeliveryFailedError, ProvisionalToolStatuses};

/// What a freshly read authority says about the action asking for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveToolAuthorityDecision {
    /// The action may proceed.
    Allow,
    /// A person has to answer first.
    Ask,
    /// The action may not proceed.
    Deny,
    /// Nobody could say, so the action has no authority to proceed under.
    Unavailable,
}

/// An authority and what it decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLiveToolAuthority {
    /// The authority as it stood when the action was checked.
    pub authority: LiveToolAuthority,
    /// What it said about this action.
    pub decision: LiveToolAuthorityDecision,
}

/// The authority in force could not be read at all.
///
/// This is that absence, kept as a type: a provider that cannot answer says so rather than
/// handing back an authority it did not read.
///
/// It carries why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the authority in force could not be read: {0}")]
pub struct AuthorityUnreadableError(#[from] pub ResolveError);

/// Where a child's authority is read from, once per action.
#[async_trait(?Send)]
pub trait LiveToolAuthorityProvider {
    /// Reads the authority in force for one call against one target.
    ///
    /// # Errors
    ///
    /// [`AuthorityUnreadableError`] when the reading could not be taken. It is an
    /// error rather than an [`LiveToolAuthorityDecision::Unavailable`] answer
    /// because the answer carries an authority beside it, and there is no
    /// authority that truthfully describes a reading nobody took: the only
    /// constructor for an empty one, [`crate::tool_contracts::LiveToolAuthority::new`],
    /// leaves the permission mode at [`trogonai_harness_contracts::permission::PermissionMode::Yolo`].
    async fn resolve(
        &self,
        call: &ToolCall,
        workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError>;
}

/// Where a tool call has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolActivityPhase {
    /// It began.
    Started,
    /// It did what it was asked.
    Succeeded,
    /// It did not.
    Failed,
    /// It was refused before it ran.
    Denied,
}

/// Somewhere a tool call's progress is written down.
#[async_trait(?Send)]
pub trait ToolActivityRecorder {
    /// Records that one call reached one phase.
    ///
    /// # Errors
    ///
    /// [`RecordActivityError`] when the report could not be written down.
    async fn record(
        &self,
        call_id: &ToolCallId,
        tool_name: &ToolName,
        phase: ToolActivityPhase,
    ) -> Result<(), RecordActivityError>;
}

/// What to do about a route that keeps failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteRecoveryDecision {
    /// Try again without the fast path.
    DisableFast,
    /// Try again on a different model.
    SwitchModel,
    /// Stop trying.
    Cancel,
}

impl RouteRecoveryDecision {
    /// The wire spelling, which is what the trace records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DisableFast => "disable_fast",
            Self::SwitchModel => "switch_model",
            Self::Cancel => "cancel",
        }
    }
}

/// The failure a route recovery is being asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRecoveryRequest {
    /// The model the session asked for.
    pub selected_model: ModelId,
    /// The model the failing route actually used.
    pub route_model: ModelId,
    /// Whether the failing attempt took the fast path.
    pub fast_mode: bool,
    /// Whether the attempt can be sent again without repeating a side effect.
    pub replay_safe: bool,
    /// How the provider said the attempt ended.
    pub finish_reason: FinishReason,
    /// How many times this has been retried for a reason the runtime understood.
    pub semantic_attempts: usize,
    /// Why a retry would not be safe, when it would not be.
    pub unsafe_no_retry_reason: Option<RouteRecoveryUnsafeReason>,
    /// What the provider said about the failure.
    pub provider_failure_detail: Option<String>,
}

impl RouteRecoveryRequest {
    /// A first report of one failing attempt.
    #[must_use]
    pub const fn new(
        selected_model: ModelId,
        route_model: ModelId,
        fast_mode: bool,
        replay_safe: bool,
        finish_reason: FinishReason,
        semantic_attempts: usize,
    ) -> Self {
        Self {
            selected_model,
            route_model,
            fast_mode,
            replay_safe,
            finish_reason,
            semantic_attempts,
            unsafe_no_retry_reason: None,
            provider_failure_detail: None,
        }
    }
}

/// One handover of a parent turn's output to a child session, acknowledged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentTurnDeliveryAck {
    /// The child the output went to.
    pub child_id: String,
    /// The session it was written into.
    pub target_session_id: String,
    /// The last sequence number this delivery covers.
    pub through_sequence: u64,
    /// The delivery being acknowledged.
    pub delivery_id: String,
    /// Where in the stream the delivery starts.
    pub start_offset: u64,
    /// Where it ends.
    pub end_offset: u64,
    /// How much of the stream there is in total.
    pub total_bytes: u64,
    /// Where the search for undelivered output began, when one ran.
    pub discovery_start_offset: Option<u64>,
    /// Where the next search should begin, when one ran.
    pub discovery_next_offset: Option<u64>,
}

/// A parent turn's output, and the deliveries reading it acknowledges.
///
/// These are owned, so the acknowledgements can be answered whenever the caller is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedParentTurnContext {
    /// What the parent turn produced.
    pub content: String,
    /// What reading it acknowledges.
    pub acknowledgements: Vec<ParentTurnDeliveryAck>,
}

/// Whatever the surface running the agent has to say about the machine.
///
/// Two reference function pointers ask this at different moments: once for what
/// does not change while the turn runs, and again at every step for what does.
/// They are two methods on one trait here, because a surface that knows one
/// answer knows the other.
///
/// Neither fails here: a surface with nothing to say says nothing, and a step is not abandoned
/// over a briefing.
#[async_trait(?Send)]
pub trait SurfaceContext {
    /// What the surface says once, before the turn's first request.
    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        let _ = messages;
    }

    /// What the surface says again at every step, because it has moved on.
    async fn append_current(&self, messages: &mut Vec<Message>);

    /// Returns context claimed by a turn that never reached admission.
    fn return_unadmitted_context(&self, _messages: &[Message]) {}
}

/// Text the agent runtime emits, in the order it emits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextEmission {
    /// A fresh assistant answer is about to be shown.
    AssistantStarted,
    /// What the assistant wrote, as it wrote it.
    AssistantSource(String),
    /// What the assistant wrote, as a person should see it.
    AssistantRendered(String),
    /// Something the runtime itself is saying.
    Operational(String),
}

impl TextEmission {
    /// The text, whichever kind it is.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::AssistantStarted => "",
            Self::AssistantSource(text) | Self::AssistantRendered(text) | Self::Operational(text) => text,
        }
    }
}

/// Where the runtime hands a person the text of a turn as it happens.
///
/// Showing text is a surface's business here: a line that could not be drawn is not a reason to
/// abandon work that has already been done.
#[async_trait(?Send)]
pub trait TextEmitter {
    /// Receives source observations that do not require terminal output.
    async fn observe(&self, _event: trogonai_harness_output::session_event::SessionEvent) {}

    /// Writes the next piece of text.
    async fn push_text(&self, emission: TextEmission);
}

/// The accents a change's added and removed counts are drawn in.
///
/// Named rather than positional so the two cannot be swapped at a call site,
/// and empty means the surface's neutral accent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffMarkerStyles {
    /// The accent for the added count.
    pub added: String,
    /// The accent for the removed count.
    pub removed: String,
}

/// Why a turn's checkpoint was not written down.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the recovery checkpoint was not kept: {reason}")]
pub struct CheckpointNotKeptError {
    /// What the host said went wrong.
    pub reason: String,
}

/// Former name of [`CheckpointNotKeptError`].
pub type CheckpointNotKept = CheckpointNotKeptError;

impl CheckpointNotKeptError {
    /// Reports that a checkpoint was not kept, for the stated reason.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

/// Whoever can renew the credential a running turn is sending.
///
/// Answering with nothing is not a failure: only a signed-in session has a
/// token that renewing could change, and every other source answers that way
/// on a host that is working perfectly.
///
/// # Errors
///
/// [`CredentialError`] when renewing was attempted and did not come back with
/// a credential the turn can send.
#[async_trait(?Send)]
pub trait GatewayCredentialRefresher {
    /// Renews the credential this source stands for.
    async fn refresh(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
    ) -> Result<Option<Credential>, CredentialError>;
}

/// Presentation-only compaction progress, outside history publication.
///
/// A host that has nowhere to show compaction activity implements nothing.
pub trait CompactionActivityEffect: Send + Sync {
    /// Opens one compaction row.
    fn begin(&self, origin: Origin, turn_id: Option<TurnId>) -> OperationId;

    /// Moves one row to a new stage.
    fn running(&self, id: OperationId, stage: Stage);

    /// Closes one row with how it ended.
    fn settle(&self, id: OperationId, feedback: Feedback);
}

/// Why a compaction commit could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the compaction commit could not be written: {0}")]
pub struct CompactionCommitError(String);

impl CompactionCommitError {
    /// Says why.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// Where a compacted context is committed back into the session history.
///
/// A host that cannot commit compaction implements nothing.
#[async_trait(?Send)]
pub trait ContextCompactionCommitEffect {
    /// Writes one compaction result into the live history.
    ///
    /// # Errors
    ///
    /// [`CompactionCommitError`] when the commit could not be written.
    async fn commit(
        &self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CompactionCommitError>;
}

/// Where an interrupted turn is written down so it can be taken up again.
///
/// This is the one seam here that stays fallible. Its siblings hand text and
/// progress to a surface, where a delivery that does not happen is not
/// something the turn can act on; a checkpoint exists only to be durable, so
/// the runtime is told when it is not.
#[async_trait(?Send)]
pub trait RecoveryCheckpointStore {
    /// Whether this store requires live progress and tool intent barriers.
    fn journals_progress(&self) -> bool {
        false
    }

    /// Persists live progress when the host journals every turn boundary.
    async fn progress(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        let _ = checkpoint;
        Ok(())
    }

    /// Establishes a durable intent barrier before entering tool dispatch.
    async fn tool_intent(
        &self,
        checkpoint: RecoveryCheckpoint,
        calls: &[trogonai_harness_types::ToolCall],
    ) -> Result<(), CheckpointNotKeptError> {
        let _ = (checkpoint, calls);
        Ok(())
    }

    /// The checkpoint kept now, when the store can read it back.
    ///
    /// A store that cannot answers `None`, and nothing that reads it can then
    /// refine what was kept.
    async fn current(&self) -> Option<RecoveryCheckpoint> {
        None
    }

    /// Keeps one checkpoint, replacing whatever was kept for the turn before.
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError>;

    /// Clears the durable checkpoint when a turn can never recover.
    async fn clear(&self) -> Result<(), CheckpointNotKeptError> {
        let _ = self;
        Ok(())
    }
}

/// Whether this run still owns the session its turns are written to.
///
/// A host with no saved session, or one whose session lock already rules out another writer,
/// implements nothing.
#[async_trait(?Send)]
pub trait SessionWriterCheck {
    /// Fails when this run no longer owns the session's writer, without writing.
    async fn confirm_session_writer(&self) -> Result<(), LoadedWritableError>;
}

/// Why a turn stopped before running its calls: the session is no longer
/// this run's to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionWriterLostError {
    /// Another writer changed the session's log.
    #[error("another writer changed the session")]
    WriterChanged,
    /// The session's writer was parked.
    #[error("the session's writer is parked")]
    WriterParked,
    /// A write may or may not have reached storage.
    #[error("the session's last write may not have reached storage")]
    PersistenceUncertain,
    /// A commit the runtime owns failed.
    #[error("the session's last commit failed")]
    CommitFailed,
}

/// Former name of [`SessionWriterLostError`].
pub type SessionWriterLost = SessionWriterLostError;

impl SessionWriterLostError {
    /// The loss a failed check reports, or `None` when the check failed for
    /// some other reason and says nothing about who owns the session.
    #[must_use]
    pub const fn of(error: &LoadedWritableError) -> Option<Self> {
        match error {
            LoadedWritableError::WriterParked => Some(Self::WriterParked),
            LoadedWritableError::Writer(ConversationWriterError::SessionWriterChanged) => Some(Self::WriterChanged),
            LoadedWritableError::Writer(ConversationWriterError::SessionPersistenceUncertain) => {
                Some(Self::PersistenceUncertain)
            }
            LoadedWritableError::Writer(ConversationWriterError::SessionCommitFailed) => Some(Self::CommitFailed),
            _ => None,
        }
    }
}

/// Where a terminally failed turn's prompt is restored to the composer.
#[async_trait(?Send)]
pub trait FailedPromptRestorer {
    /// Hands the prompt back to the composer so nothing typed is lost.
    async fn restore_failed_prompt(&self, prompt: &str);
}

/// Whatever actually runs a tool call.
///
/// They are one trait here because no host has ever supplied one without the other.
///
/// The error is the parallel group's error because it is the same error. The
/// reference returns `anyerror` from both and tells exactly one value apart
/// from the rest, and that distinction is what [`ToolRunError`] is.
#[async_trait(?Send)]
pub trait ToolExecutor {
    /// Resolves a remembered MCP name through the current permitted catalog.
    ///
    /// # Errors
    /// Returns an inquiry failure when the live definition cannot be read.
    async fn resolve_unselected_mcp_tool(
        &self,
        _name: &ToolName,
    ) -> Result<Option<crate::tool_contracts::SelectedDynamicTool>, ToolInquiryFailedError> {
        Ok(None)
    }

    /// The MCP tools a turn offers from its first request, each already selected.
    ///
    /// A tool list that holds still from the first request keeps the provider's prompt cache,
    /// and a model shown the tools it needs does not spend steps searching for them. What is
    /// not offered here stays behind search, and the answer says whether anything is. A host
    /// that answers nothing offers nothing and keeps search.
    async fn upfront_mcp_tools(&self) -> crate::tool_contracts::UpfrontMcpTools {
        crate::tool_contracts::UpfrontMcpTools::default()
    }

    /// Runs one call and reports what it produced.
    ///
    /// # Errors
    ///
    /// Returns [`ToolRunError`] when the call produced no result at all, as
    /// opposed to producing a result that says it failed.
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError>;

    /// What the model is told about a call that could not run.
    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String;
}

/// Where a call the turn threw out is noted.
///
/// Every host that implements it already swallows its own failures, so there is nothing to
/// propagate and the seam says so.
#[async_trait(?Send)]
pub trait RejectedCallRecorder {
    /// Notes one call and what it produced.
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>);

    /// Notes a call refused by typed permission admission.
    async fn record_denied(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        self.record(call, model_output, command_result_json).await;
    }
}

/// Where a call that failed its own preflight or content checks is noted.
#[async_trait(?Send)]
pub trait FailedCallRecorder {
    /// Notes one failed tool execution and what it produced.
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>);
}

/// Where one full-only detail record is published.
#[async_trait(?Send)]
pub trait FullDetailRecordPublisher {
    /// Publishes one full-only semantic notice.
    async fn push_full_detail_record(&self, notice: SemanticNotice);
}

/// Where a grant goes once the turn has kept it.
///
/// Both are infallible here.
#[async_trait(?Send)]
pub trait GrantPropagation {
    /// Hands the grant to whoever else in the session decides calls.
    async fn retain(&self, grant: &SessionGrant);

    /// Announces that the grant was given.
    async fn announce(&self, grant: &SessionGrant);
}

/// What a host says about whether a call names something it will run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallValidation {
    /// Nothing is registered under that name here.
    NotRegistered,
    /// The call is one this host will run.
    Valid,
    /// The call will not run, and this is what the model is told.
    Failure(String),
}

/// The host could not say anything about a call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the host could not answer for this call: {reason}")]
pub struct ToolInquiryFailedError {
    /// What the host said went wrong.
    pub reason: String,
}

/// Former name of [`ToolInquiryFailedError`].
pub type ToolInquiryFailed = ToolInquiryFailedError;

impl ToolInquiryFailedError {
    /// Reports that the host had no answer, for the stated reason.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

/// Whether the host will run a call at all, asked before anything else is.
///
/// Stays fallible, unlike the reporting seams: a host that could not decide
/// has not decided, and running a call it would have refused is worse than
/// abandoning the call.
#[async_trait(?Send)]
pub trait ToolCallValidator {
    /// What the host says about this call.
    ///
    /// # Errors
    ///
    /// Returns [`ToolInquiryFailedError`] when the host could not say.
    async fn validate(&self, call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError>;
}

/// Whether the tool a call names can be reached right now.
///
/// Separate from validation because it is a different question with a
/// different answer over time: a tool can be registered and still be
/// unreachable, and a server that came back makes the same call fine again.
#[async_trait(?Send)]
pub trait ToolAvailability {
    /// Why this call cannot run now, when it cannot.
    ///
    /// # Errors
    ///
    /// Returns [`ToolInquiryFailedError`] when the host could not say.
    async fn unavailable(&self, call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError>;
}

/// Where a committed file change is shown beyond the transcript.
#[async_trait(?Send)]
pub trait CommittedFilePublisher {
    /// Shows one change, reporting what each surface did with it.
    async fn publish(&self, handoff: &CommittedFileHandoff) -> SecondaryPublicationReport;
}

/// Where a result that arrived after its call had returned is published.
#[async_trait(?Send)]
pub trait DeferredCompletionPublisher {
    /// Publishes one, saying whether it reached the surface the model watches.
    async fn publish(&self, completion: &DeferredToolCompletion) -> TransportPublicationOutcome;
}

/// Where a command's last output is announced.
///
/// A person watching a command run is watching its output arrive; the surface has to be told
/// when no more is coming, or the command reads as still writing after the call has ended.
#[async_trait(?Send)]
pub trait CommandOutputSink {
    /// Says the command belonging to this call is done writing.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the surface could not take it.
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError>;
}

/// Where a change is shown as a change rather than as text.
///
/// Kept apart from [`TextEmitter`] because a surface that draws changes draws them from the
/// entry itself, and one that does not has nothing to fall back to: the same change rendered as
/// text is a different thing to read. Showing a change cannot fail the turn, for the reason
/// [`TextEmitter`] gives.
#[async_trait(?Send)]
pub trait DiffBlockSink {
    /// Shows one change.
    async fn push_diff_block(&self, entry: &DiffEntryPayload);
}

/// Where a notice meant for the person watching goes.
///
/// A default method could only pick one of those, so the slot stays an [`Option`] the caller
/// asks about.
#[async_trait(?Send)]
pub trait InteractiveNoticeSink {
    /// Shows one notice.
    async fn push_interactive(&self, notice: &SemanticNotice);
}

/// Where what a person said while approving a call reaches the transcript.
///
/// This is the opposite direction from [`NoticeSink`], which carries what the runtime wants a person to
/// read.
#[async_trait(?Send)]
pub trait PermissionFeedbackPublisher {
    /// Publishes one line of what the person said.
    async fn push_user_feedback(&self, text: &str);
}

/// Where the runtime writes what it wants the person to read.
#[async_trait(?Send)]
pub trait NoticeSink {
    /// Writes an ordinary system notice.
    async fn push_system(&self, text: &str);

    /// Writes a notice about the turn's context, deduplicated per session.
    async fn push_context(&self, text: &str) {
        self.push_system(text).await;
    }
}

/// Where a request the gateway refused is shown.
///
/// Which credential was asking travels with the refusal because a refusal is as often about who
/// is asking as about what was asked, and the person cannot tell the two apart without it.
/// Showing a refusal cannot itself fail the turn, so nothing comes back: the turn is already
/// ending on the refusal.
#[async_trait(?Send)]
pub trait HttpFailureSink {
    /// Shows what the gateway refused a request with.
    async fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>);
}

/// Where the line a turn shows in place of its stream goes.
///
/// They are one trait here because a host that can put the line up is the only host that can
/// take it down.
#[async_trait(?Send)]
pub trait RouteRecoverySink {
    /// Shows what the turn is doing about a route that failed.
    async fn show(&self, status: RouteRecoveryStatus);

    /// Takes the line down, because the turn is no longer doing anything about it.
    async fn clear(&self);
}

/// Whoever decides what to do about a route that would not answer.
#[async_trait(?Send)]
pub trait RouteRecoveryAdvisor {
    /// What to do about a route that failed this way.
    async fn advise(&self, failure: RouteRecoveryRequest) -> RouteRecoveryDecision;
}

/// An answer with rendering still held back.
///
/// It is a seam here so an ending can be written once, and tested, without the renderer and
/// every surface it draws to.
///
/// The rows the attempt opened live on the same stream as the text it was
/// rendering, and every ending that flushes one settles the other, so they are
/// one seam rather than two borrows of the same object.
#[async_trait(?Send)]
pub trait PendingAnswer {
    /// Closes every open block and shows whatever was still being held.
    async fn flush(&mut self);

    /// The rows the answer opened on names the model was still streaming.
    fn rows(&mut self) -> &mut ProvisionalToolStatuses;
}

/// What one generation cost, as the runtime reports it.
///
/// Both counts are optional and independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ReportedUsage {
    /// What the prompt cost, when the report says.
    pub input: Option<u64>,
    /// What the completion cost, when the report says.
    pub output: Option<u64>,
}

/// One accepted reply's position within the live run, distinct from billing identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReplyUsagePosition {
    /// The admitted live turn.
    pub turn: trogonai_harness_types::TurnId,
    /// The model step containing this reply.
    pub step: trogonai_harness_types::StepId,
    /// The completed reply within this live invocation, distinct across attempts.
    pub reply: std::num::NonZeroU64,
}

/// A completed reply could not cross its session durability barrier.
#[derive(Debug, thiserror::Error)]
pub enum UsagePersistenceError {
    /// The canonical native session append failed or is indeterminate.
    #[error(transparent)]
    Commit(#[from] trogonai_harness_session::writable::commit::CommitError),
    /// A receipt identity was reused for different counts.
    #[error("reply usage receipt changed its payload")]
    Conflict,
    /// The selected durable backend refused the reply.
    #[error("completed reply usage could not be persisted")]
    Unavailable,
}

/// Where the tokens a turn spent are counted.
///
/// So the seam carries a report and nothing else.
#[async_trait(?Send)]
pub trait UsageTally {
    /// Observes the complete nullable report. The compatibility default is not a durability claim.
    async fn report_provider_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        self.report_reasoning_usage(
            ReportedUsage {
                input: usage.input_tokens,
                output: usage.output_tokens,
            },
            usage.reasoning_tokens,
        )
        .await;
    }

    /// Records an accepted reply before later work may be interrupted.
    /// Durable consumers reuse the same receipt for a repeated live position.
    async fn report_reply_usage(
        &self,
        position: ReplyUsagePosition,
        usage: trogonai_harness_types::ProviderUsage,
    ) -> Result<(), UsagePersistenceError> {
        let _ = position;
        self.report_provider_usage(usage).await;
        Ok(())
    }

    /// Records what the latest generation cost.
    async fn report_usage(&self, usage: ReportedUsage);

    /// Records the provider's independently reported reasoning count when available.
    async fn report_reasoning_usage(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        let _ = reasoning;
        self.report_usage(usage).await;
    }

    /// Records which gateway provider served the latest generation.
    async fn report_served_provider(&self, provider: trogonai_harness_types::ServedProvider) {
        let _ = provider;
    }
}

/// Where the outcome a turn ended on is written down.
///
#[async_trait(?Send)]
pub trait TurnOutcomeRecorder {
    /// Records how the turn ended.
    async fn finalize_turn(&self, outcome: TurnPresentationOutcome);
}

#[cfg(test)]
mod tests;
