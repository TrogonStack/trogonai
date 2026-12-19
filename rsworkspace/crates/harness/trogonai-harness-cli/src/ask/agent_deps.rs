//! Agent runtime callbacks for the headless command-line context.
//!
//! Session and host views borrow the context's owned capabilities on demand, avoiding duplicate
//! lifetime ownership. Provider credential refresh and usage reporting remain shared services
//! rather than presenter responsibilities.

#![expect(
    dead_code,
    reason = "process_queued_prompt has no caller until entry.rs wires RunDeps::process_queued_prompt to \
              it, and that wiring is itself blocked: assembling ToolDispatchSeams needs the full \
              trogonai_harness_host::Host RunDeps::host now carries, but process_queued_prompt does \
              not yet build a ToolDispatchSeams from it the way trogonai_harness_acp's tool_machine.rs/tool_world.rs \
              build one for the ACP surface"
)]

mod constants;

use std::io;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_agent::assistant_stream::SemanticPresentationSink;
use trogonai_harness_agent::attempt_loop::{TurnCredential, TurnProviders};
use trogonai_harness_agent::context_contract::{Interactivity, StaticContextInput, TransientContextInput};
use trogonai_harness_agent::finalization::{TurnClosing, TurnClosingError};
use trogonai_harness_agent::gateway_step::TurnAccounting;
use trogonai_harness_agent::lifecycle::LifecycleContext;
use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::prompt_queue::QueuedPrompt;
use trogonai_harness_agent::route_recovery_record::route_recovery_full_detail_notice;
use trogonai_harness_agent::runtime_config::RuntimeConfig;
use trogonai_harness_agent::runtime_deps::{
    CheckpointNotKeptError, CommandOutputSink, CommittedFilePublisher, DiffMarkerStyles, FailedPromptRestorer,
    FullDetailRecordPublisher, GatewayCredentialRefresher, GrantPropagation, HttpFailureSink, NoticeSink,
    ParentTurnDeliveryAck, PermissionFeedbackPublisher, PreparedParentTurnContext, RecoveryCheckpointStore,
    ReportedUsage, RouteRecoverySink, SessionWriterCheck, SurfaceContext, TextEmission, TextEmitter, ToolExecutor,
    UsageTally,
};
use trogonai_harness_agent::subagent_adapter::{self, context::turn_acknowledgement, tool_execution_failure_body};
use trogonai_harness_agent::tool_batch::OutputPreparation;
use trogonai_harness_agent::tool_contracts::{
    SecondaryPublicationReport, SecondarySinkOutcome, ToolExecutionRequest, ToolExecutionResult,
};
use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolActionDescriber, ToolLifecycleSink};
use trogonai_harness_agent::tool_runtime::execute_authorized;
use trogonai_harness_agent::turn_execution::{ParentTurnContext, TurnRun, TurnRunSeams, run_prompt};
use trogonai_harness_auth::failure::FailureSnapshot;
use trogonai_harness_auth::{CredentialError, CredentialRefreshMode, skip_redundant_request_path_reload};
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_gateway::openai_codex::CodexStreamProvider;
use trogonai_harness_gateway::provider::GatewayProvider;
use trogonai_harness_gateway::trace::CallOrigin;
use trogonai_harness_gateway::xai_grok::GrokStreamProvider;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_mcp::model_catalog;
use trogonai_harness_mcp::runtime::DynamicToolCaller;
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::catalog_snapshot::CatalogSnapshot;
use trogonai_harness_mcp::server_runtime::health_snapshot::{DiscoveryProgress, snapshot_model_catalog};
use trogonai_harness_mcp::server_runtime::lookup::Reach;
use trogonai_harness_permissions::grant::SessionGrant;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptFailedError, PromptResponse, Prompter};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_session::log::FailedTailDisposition;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_session::{
    DurableHistory, DurableSessionState, Event, EventLogError, HistoryTurnCommitted, RecoveryCheckpoint,
    RecoveryCheckpointSet, ReplacementReason,
};
use trogonai_harness_subagent::resume_admission::retain_external_root_user_turn;
use trogonai_harness_text::FileReview;
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::AmbiguousCompatibilityError;
use trogonai_harness_tooling::label::{ActionInput, web_fetch_progress_label, web_search_progress_label};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice, context_notice_body};
use trogonai_harness_types::recovery::{RouteRecoveryKind, RouteRecoveryStatus};
use trogonai_harness_types::{
    Credential, CredentialSource, Disposition, FinishedPrompt, HistoryTurn, HttpStatus, Message, ProviderId, ToolCall,
    ToolDeferral, ToolLifecycleEvent, ToolLifecycleId, ToolName, ToolOutcome, ToolOutcomeKind, TurnId,
    TurnPresentationOutcome, UnixMillis, WebFetchProgress, WebSearchProgress,
};

use trogonai_harness_workspace::AccessScope;
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::host_context::HostContext;

use super::bridge::RuleRevocation;
use super::mcp_bridge::{HeadlessMcpCallSeams, HeadlessMcpCaller, NativeLiveMcpCaller};
use super::run::{
    AskContext, OutputMode, PendingToolProgress, PermissionApprovalPromptResult, PermissionPromptAvailability,
    ProcessQueuedPromptError,
};
use super::subagent_status_renderer::AskSubagentStatusRenderer;
use super::tool_world::assemble_ask_tool_world;
use crate::ask::tool_records::{capture_tool_execution_error, capture_tool_execution_result};
use constants::{ASK_USER_QUESTION_TOOL, MAX_QUESTION_TEXT_BYTES};

/// The preview text a transcript record shows for one `ask_user_question` call.
#[must_use]
pub fn question_text_for_ask_call(call: &ToolCall) -> Option<String> {
    if call.name.as_str() != ASK_USER_QUESTION_TOOL {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(&call.arguments_json).ok()?;
    let question = parsed
        .as_object()?
        .get("questions")?
        .as_array()
        .filter(|questions| !questions.is_empty())?
        .first()?
        .as_object()?
        .get("question")?
        .as_str()?;
    let trimmed = question.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return None;
    }
    Some(prefix_by_bytes(trimmed, MAX_QUESTION_TEXT_BYTES).to_string())
}

/// What the model is told about a call of `tool_name` that could not run.
#[must_use]
pub fn format_tool_execution_error(tool_name: &ToolName, error: &ToolRunError) -> String {
    tool_execution_failure_body(tool_name, error)
}

/// The file-change publisher a headless `ask` turn runs with.
///
/// `trogonai-agent ask` has no diff panel and no change tracker: raw and JSON output already carry the write as part of the tool call result the transcript shows, so handing it the change again would show it twice.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSecondaryFileSurface;

#[async_trait(?Send)]
impl CommittedFilePublisher for NoSecondaryFileSurface {
    async fn publish(&self, _handoff: &CommittedFileHandoff) -> SecondaryPublicationReport {
        SecondaryPublicationReport {
            diff: SecondarySinkOutcome::Skipped,
            tracker: SecondarySinkOutcome::Skipped,
        }
    }
}

/// The command-output sink a headless `ask` turn runs with.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCommandCompletionSignal;

#[async_trait(?Send)]
impl CommandOutputSink for NoCommandCompletionSignal {
    async fn complete(&self, _lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        Ok(())
    }
}

/// The separator [`AskContext::push_raw_assistant_text`] writes before a
/// pending boundary, chosen from how many newlines the raw stream already
/// ends on.
#[must_use]
fn raw_boundary_separator(trailing_newlines: u8) -> &'static str {
    match trailing_newlines {
        0 => "\n\n",
        1 => "\n",
        _ => "",
    }
}

/// How many trailing newlines the raw assistant stream ends on after writing
/// `text`, given it ended on `current` before.
///
/// Text that is not itself all newlines resets the count to its own trailing run; text that is all newlines adds to what was already pending. Both clamp at two, matching [`MAX_TRACKED_TRAILING_NEWLINES`]-style reasoning: nothing downstream distinguishes three blank lines from two.
#[must_use]
fn raw_trailing_newlines_after(current: u8, text: &str) -> u8 {
    if text.is_empty() {
        return current;
    }
    let trailing = text.bytes().rev().take_while(|&byte| byte == b'\n').count();
    let clamped = u8::try_from(trailing.min(2)).unwrap_or(2);
    if trailing == text.len() {
        2u8.min(current.saturating_add(clamped))
    } else {
        clamped
    }
}

/// The grant propagation a headless `ask` turn runs with.
///
/// `trogonai-agent ask` runs one turn to completion and exits; there is no other component in the process for a grant to reach, and nothing left running to announce it to.
#[derive(Debug, Clone, Copy, Default)]
pub struct AskRunsAlone;

#[async_trait(?Send)]
impl GrantPropagation for AskRunsAlone {
    async fn retain(&self, _grant: &SessionGrant) {}

    async fn announce(&self, _grant: &SessionGrant) {}
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// Records the task contract the session is held to, as it stands now.
    ///
    /// Written before a turn, so the baseline is durable before anything can
    /// change a protected file, and again after it, so the claims the turn spent
    /// are spent for good. A run that saves no session has nothing to record.
    ///
    /// # Errors
    ///
    /// Returns the [`CommitError`] the session log refused the snapshot with.
    pub(crate) async fn record_task_contract(
        &self,
        record: trogonai_harness_session::task_contract::TaskContractRecord,
    ) -> Result<(), CommitError> {
        let saving = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if !saving {
            return Ok(());
        }
        let timestamp = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let host = self.session_host();
        self.with_writable_session(|mut writable| async move {
            let result = writable
                .append_event(
                    trogonai_harness_session::event_log::Event::TaskContractRecorded(Box::new(record)),
                    timestamp,
                    FailedTailDisposition::RetryExpectedTail,
                    &self.log_options,
                    &host,
                )
                .await
                .map(|_| ());
            (writable, result)
        })
        .await
    }

    /// Records whether this turn ended in failure.
    pub(crate) fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) {
        debug_assert_ne!(
            turn.get(),
            0,
            "a turn is never finalized under the identity that means \"no turn\""
        );
        if matches!(
            outcome,
            TurnPresentationOutcome::Failed | TurnPresentationOutcome::Paused
        ) {
            self.failed.set(true);
        }
        if outcome == TurnPresentationOutcome::Paused {
            self.turn_paused.set(true);
        }
        if outcome == TurnPresentationOutcome::Failed && disposition == Some(Disposition::ProviderFailure) {
            self.provider_failed.set(true);
        }
        if outcome == TurnPresentationOutcome::Completed {
            self.discard_restarted_json_preview();
        }
        if let Some(worker) = &self.live_permission_worker {
            let checkpoint_paused = self
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .and_then(|writable| writable.state().recovery_checkpoint.as_ref())
                .is_some_and(|checkpoint| {
                    checkpoint.turn_id.get() == turn.get()
                        && checkpoint.action == trogonai_harness_types::recovery::ModelRecoveryAction::Paused
                });
            let outcome = if outcome == TurnPresentationOutcome::Completed
                && (checkpoint_paused
                    || matches!(
                        self.last_recovery_status.borrow().as_ref().map(|status| &status.kind),
                        Some(RouteRecoveryKind::TerminalProviderError(paused))
                            if paused.action == Some(trogonai_harness_types::recovery::ModelRecoveryAction::Paused)
                    )) {
                TurnPresentationOutcome::Paused
            } else {
                outcome
            };
            worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_turn_finished(trogonai_harness_types::TurnFinished { turn, outcome });
            if let Some(wake) = &self.wake_ui {
                wake();
            }
        }
    }

    /// Drops a JSON preview buffered before an assistant stream restarted.
    pub(crate) fn discard_restarted_json_preview(&self) {
        if !self.response_restart_pending.get() {
            return;
        }
        self.tracer.log(
            "agent",
            &format!(
                "discarding interrupted JSON preview bytes={}",
                self.assistant_output.borrow().len() - self.response_output_start.get()
            ),
        );
        self.assistant_output
            .borrow_mut()
            .truncate(self.response_output_start.get());
        self.response_restart_pending.set(false);
        self.raw_has_output.set(!self.assistant_output.borrow().is_empty());
        self.raw_boundary_pending.set(self.raw_has_output.get());
        let trailing = self
            .assistant_output
            .borrow()
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\n')
            .count();
        self.raw_trailing_newlines.set(match trailing {
            0 => 0,
            1 => 1,
            _ => 2,
        });
    }

    /// The stream provider this turn's agent requests use.
    #[must_use]
    pub(crate) fn agent_stream_provider(&self) -> &dyn StreamProvider {
        self.cfg.gateway_provider
    }

    /// Whether a headless `ask` turn may prompt for permission approval.
    ///
    /// Whether this run may prompt for permission approval.
    pub(crate) fn cli_context_permission_prompt_allowed(&self) -> bool {
        super::run::cli_permission_prompt_allowed(self.output_mode, self.prompt_permissions, (self.deps.stdin_is_tty)())
    }

    /// Writes `text` to the raw assistant stream, closing a pending boundary
    /// with a separator first when one is owed.
    ///
    /// Only reached from `pushText`'s `.assistant_source` arm in `.raw`/`.json` output modes; empty text is never worth a boundary or a write.
    pub(crate) fn push_raw_assistant_text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.raw_boundary_pending.get() && self.raw_has_output.get() {
            let separator = raw_boundary_separator(self.raw_trailing_newlines.get());
            self.write_raw_assistant_bytes(separator);
        }
        self.raw_boundary_pending.set(false);
        self.write_raw_assistant_bytes(text);
    }

    /// Sends `text` to wherever the raw assistant stream actually goes for
    /// this run's output mode, and keeps the boundary bookkeeping current.
    ///
    /// Neither write failing is a reason to stop a turn that has already produced the text,
    /// matching how every other write in this file swallows a failed presentation.
    pub(crate) fn write_raw_assistant_bytes(&self, text: &str) {
        if self.output_mode.captures_json() {
            self.assistant_output.borrow_mut().push_str(text);
        }
        if self.output_mode == OutputMode::Raw {
            let _ = (self.deps.write_stdout)(text);
        }
        if text.is_empty() {
            return;
        }
        self.raw_has_output.set(true);
        self.raw_trailing_newlines
            .set(raw_trailing_newlines_after(self.raw_trailing_newlines.get(), text));
    }

    /// Takes the route recovery status line down.
    pub(crate) fn clear_route_recovery_status(&self) {
        *self.last_recovery_status.borrow_mut() = None;
    }

    /// Shows a request the gateway refused, and marks the turn failed.
    pub(crate) fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>) {
        self.failed.set(true);
        let auth_failure = FailureSnapshot::from_http(status, credential);
        if auth_failure.is_none() {
            self.provider_failed.set(true);
        }
        let message = auth_failure
            .as_ref()
            .map(FailureSnapshot::render_text)
            .unwrap_or_else(|| trogonai_harness_gateway::error_message(status, detail));
        *self.auth_failure.borrow_mut() = auth_failure;
        let _ = (self.deps.write_stderr)("trogonai-agent ask: ");
        let _ = (self.deps.write_stderr)(&message);
        let _ = (self.deps.write_stderr)("\n");
        if self.output_mode.captures_json() {
            let mut assistant_output = self.assistant_output.borrow_mut();
            assistant_output.push_str(&message);
            assistant_output.push('\n');
        }
    }

    /// Shows one thing the assistant, or the run itself, has to say.
    pub(crate) async fn push_text(&self, emission: TextEmission) {
        if self.output_mode.streams_events()
            && let Some(event) = trogonai_harness_agent::session_events::project_text(&emission)
        {
            self.stream_event(TurnId::new(self.active_turn_id), event);
        }
        match &emission {
            TextEmission::AssistantStarted => {}
            TextEmission::AssistantSource(text) => {
                if matches!(
                    self.output_mode,
                    OutputMode::Raw | OutputMode::Json | OutputMode::StreamJson
                ) {
                    self.push_raw_assistant_text(text);
                }
            }
            TextEmission::AssistantRendered(_) => {
                if self.output_mode.is_terminal()
                    && let Some(presenter) = self.presenter.as_deref()
                {
                    let _ = presenter.push_text(&emission).await;
                }
            }
            TextEmission::Operational(text) => {
                if self.output_mode.is_terminal() {
                    if let Some(presenter) = self.presenter.as_deref() {
                        let _ = presenter.push_text(&emission).await;
                    }
                } else {
                    let _ = self.write_stderr(text);
                }
            }
        }
    }

    /// Shows a notice that is not about the model's own context.
    pub(crate) async fn push_system_notice(&self, text: &str) {
        if let Some(presenter) = self.presenter.as_deref() {
            let notice = SemanticNotice::new("system", NoticeTone::Neutral, text);
            let _ = presenter.push_notice(&notice).await;
            return;
        }
        let _ = self.write_stderr("[notice] ");
        let _ = self.write_stderr(text);
        let _ = self.write_stderr("\n");
    }

    /// Shows a notice about the model's own context, once per distinct body.
    pub(crate) async fn push_context_notice(&self, text: &str) {
        if !self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .claim_context_notice(text)
        {
            return;
        }
        if let Some(presenter) = self.presenter.as_deref() {
            let body = context_notice_body(text);
            let notice = SemanticNotice::new("context", NoticeTone::Warning, body).only_in_full();
            let _ = presenter.push_notice(&notice).await;
            return;
        }
        self.push_system_notice(text).await;
    }

    /// Appends one full-only detail record when a live transcript shell is installed.
    pub(crate) async fn append_full_detail_record(&self, notice: trogonai_harness_types::SemanticNotice) {
        let Some(transcript) = self.transcript.as_ref() else {
            return;
        };
        let created_at_ms = trogonai_harness_types::UnixMillis::from_system_time(self.clock.now())
            .map(|stamp| stamp.as_millis())
            .unwrap_or(0);
        transcript.append_full_detail_record(notice, created_at_ms);
    }

    /// Records, and shows, a turn's latest route recovery state.
    pub(crate) async fn push_route_recovery_status(&self, status: RouteRecoveryStatus) {
        let terminal = matches!(status.kind, RouteRecoveryKind::TerminalProviderError(_));
        let json_progress = !matches!(
            status.kind,
            RouteRecoveryKind::Unsafe { .. } | RouteRecoveryKind::ContentFilter { .. }
        );
        let label = status.label();
        *self.last_recovery_status.borrow_mut() = Some(status.clone());
        self.append_full_detail_record(route_recovery_full_detail_notice(&status))
            .await;
        if (self.output_mode.captures_json() && !json_progress) || (self.output_mode == OutputMode::Quiet && !terminal)
        {
            return;
        }
        self.push_system_notice(&label).await;
        if terminal
            && self
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        {
            self.push_system_notice(
                "This run was started with --no-save, so its recovery context cannot be resumed after exit.",
            )
            .await;
        }
    }

    /// Shows one diff a tool produced.
    pub(crate) async fn push_diff_block(&self, entry: DiffEntryPayload) {
        if let Some(presenter) = self.presenter.as_deref() {
            let _ = presenter.push_diff_block(&entry).await;
            return;
        }
        let _ = self.write_stderr(&String::from_utf8_lossy(&entry.preview));
    }

    /// The clock, timer, entropy source, cancellation token and trace sink a
    /// session-layer call needs, borrowed from this turn's own copies.
    ///
    /// `AskContext` owns each as an `Arc` (or, for `cancel`, a `CancelToken`) rather than a `SessionHost` itself, so this derives one on demand rather than storing it.
    pub(crate) fn session_host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// The clock, timer, cancellation token and trace sink most `trogonai-harness-cli`
    /// operations thread through unchanged, borrowed from this turn's own
    /// copies.
    pub(crate) fn host_context(&self) -> HostContext<'_> {
        HostContext {
            clock: self.clock.as_ref(),
            timer: self.timer.as_ref(),
            cancel: &self.cancel,
            tracer: self.tracer.as_ref(),
        }
    }

    /// A fresh state replacement candidate, built from the writable
    /// session's own last committed state plus whatever `SessionRuntime`
    /// carries that the durable state does not track by reference: the live
    /// history, the permission state and the conversation language. Panics if no session is
    /// open for writing, matching every
    /// caller here, which only reaches this after confirming one is.
    #[expect(
        clippy::expect_used,
        reason = "every caller holds a writable session open, and a live session's context start never runs past its own history"
    )]
    fn current_ask_state(&self, now_ms: UnixMillis) -> DurableSessionState {
        let mut state = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .expect("current_ask_state is only called with a writable session open")
            .state()
            .clone();
        let session = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.history = DurableHistory::restored(session.snapshot_history(), session.context_history_start())
            .expect("a live session's context start never runs past its own history");
        state.permission_state = session.permissions().clone();
        state.conversation_language = session.conversation_language().clone();
        state.updated_at = now_ms;
        state
    }

    /// Runs `body` against the writable session taken out of
    /// [`Self::writable`] for the duration of an `.await`, then puts it back.
    pub async fn with_writable_session<F, Fut, R>(&self, body: F) -> R
    where
        F: FnOnce(NativeWritableSession) -> Fut,
        Fut: std::future::Future<Output = (NativeWritableSession, R)>,
    {
        #[expect(
            clippy::expect_used,
            reason = "every caller holds a writable session open, and each use puts it back before the next"
        )]
        let writable = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("with_writable_session is only called with a writable session open");
        let (writable, result) = body(writable).await;
        *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
        result
    }

    pub(crate) async fn commit_ask_state_replacement(
        &self,
        clear_recovery_checkpoint: bool,
    ) -> Result<(), CommitError> {
        self.commit_ask_state_replacement_with_cancel(clear_recovery_checkpoint, &self.cancel)
            .await
    }

    async fn commit_ask_state_replacement_with_cancel(
        &self,
        clear_recovery_checkpoint: bool,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<(), CommitError> {
        let now_ms = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let mut state = self.current_ask_state(now_ms);
        if clear_recovery_checkpoint {
            state.recovery_checkpoint = None;
        }
        let host = SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel,
            tracer: &self.tracer,
        };
        self.with_writable_session(|mut writable| async move {
            let result = writable
                .commit_state_replacement(
                    state,
                    ReplacementReason::Compaction,
                    FailedTailDisposition::RetryExpectedTail,
                    &self.log_options,
                    &host,
                )
                .await;
            (writable, result)
        })
        .await?;
        Ok(())
    }

    /// Brings the session listing up to the session as the run settles, when
    /// bookkeeping commits left it behind.
    pub(crate) async fn publish_ask_listing_if_behind(&self) {
        let host = self.session_host();
        self.with_writable_session(|mut writable| async move {
            writable.publish_listing_if_behind(&self.log_options, &host).await;
            (writable, ())
        })
        .await;
    }

    /// Lands as an inherent method rather than a [`TurnClosing`] impl for the same `&self`-versus-`&mut self` reason [`Self::finalize_turn`] does: see the module doc comment.
    pub(crate) async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .append_history_entry(turn.clone());
        {
            let mut writable_guard = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(writable) = writable_guard.as_mut() else {
                return Ok(());
            };
            if let NativeWritableSession::Conversation(session) = writable {
                retain_external_root_user_turn(session, &turn);
            }
        }

        let settlement = matches!(
            &turn,
            HistoryTurn::Interrupted(turn)
                if turn.terminal_reason == trogonai_harness_types::InterruptedTerminalReason::Cancelled
        )
        .then(trogonai_harness_host::CancelToken::new);
        let cancel = settlement.as_ref().unwrap_or(&self.cancel);
        #[expect(
            clippy::expect_used,
            reason = "the writable session checked above stays open: `with_writable_session` always puts it back"
        )]
        let degraded = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .expect("checked above")
            .degraded_tail()
            .is_some();
        if degraded {
            let now_ms = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
            let current = self.current_ask_state(now_ms);
            let host = SessionHost {
                clock: &self.clock,
                timer: self.timer.as_ref(),
                entropy: self.entropy.as_ref(),
                cancel,
                tracer: &self.tracer,
            };
            self.with_writable_session(|mut writable| async move {
                let result = writable
                    .retry_degraded_with_state_replacement(current, &self.log_options, &host)
                    .await;
                (writable, result)
            })
            .await
            .map_err(|err| TurnClosingError::new(err.to_string()))?;
        }

        let now_ms = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let (total_input_tokens, total_output_tokens) = {
            let writable_guard = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            #[expect(
                clippy::expect_used,
                reason = "the writable session checked above stays open: `with_writable_session` always puts it back"
            )]
            let state = writable_guard.as_ref().expect("checked above").state();
            (state.total_input_tokens, state.total_output_tokens)
        };
        let mut turn = turn;
        self.with_writable_session(|mut writable| {
            let turn = &mut turn;
            async move {
                let result = writable.prepare_history_turn_for_commit(turn).await;
                (writable, result)
            }
        })
        .await
        .map_err(|err| TurnClosingError::new(err.to_string()))?;
        let event = Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: self
                .session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .conversation_language()
                .clone(),
            total_input_tokens,
            total_output_tokens,
            work_id: None,
            turn,
        });
        let host = SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel,
            tracer: &self.tracer,
        };
        let outcome = self
            .with_writable_session(|mut writable| async move {
                let result = writable
                    .append_event(
                        event,
                        now_ms,
                        FailedTailDisposition::RetryExpectedTail,
                        &self.log_options,
                        &host,
                    )
                    .await;
                (writable, result)
            })
            .await;
        match outcome {
            Ok(_) => Ok(()),
            Err(CommitError::Format(EventLogError::FrameTooLarge)) => self
                .commit_ask_state_replacement_with_cancel(true, cancel)
                .await
                .map_err(|err| TurnClosingError::new(err.to_string())),
            Err(err) => Err(TurnClosingError::new(err.to_string())),
        }
    }

    /// Lands as an inherent method rather than a
    /// [`trogonai_harness_agent::runtime_deps::RecoveryCheckpointStore`] impl, for the same
    /// reason as [`Self::propagate_history_turn`]. Its error stays
    /// [`CheckpointNotKeptError`], the trait's own, for the same reason.
    pub(crate) async fn set_recovery_checkpoint(
        &self,
        checkpoint: RecoveryCheckpoint,
    ) -> Result<(), CheckpointNotKeptError> {
        if self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            return Ok(());
        }
        let now_ms = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let event = Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }));
        let settlement = trogonai_harness_host::CancelToken::new();
        let host = SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &settlement,
            tracer: &self.tracer,
        };
        let outcome = self
            .with_writable_session(|mut writable| async move {
                let result = writable
                    .append_event(
                        event,
                        now_ms,
                        FailedTailDisposition::RetryExpectedTail,
                        &self.log_options,
                        &host,
                    )
                    .await;
                (writable, result)
            })
            .await;
        match outcome {
            Ok(_) => Ok(()),
            Err(CommitError::Degraded) => {
                let mut state = self.current_ask_state(now_ms);
                state.recovery_checkpoint = Some(checkpoint);
                let host = self.session_host();
                self.with_writable_session(|mut writable| async move {
                    let result = writable
                        .retry_degraded_with_state_replacement(state, &self.log_options, &host)
                        .await;
                    (writable, result)
                })
                .await
                .map_err(|err| CheckpointNotKeptError::new(err.to_string()))?;
                Ok(())
            }
            Err(CommitError::Format(EventLogError::FrameTooLarge)) => {
                let mut state = self.current_ask_state(now_ms);
                state.recovery_checkpoint = Some(checkpoint);
                let host = SessionHost {
                    clock: &self.clock,
                    timer: self.timer.as_ref(),
                    entropy: self.entropy.as_ref(),
                    cancel: &settlement,
                    tracer: &self.tracer,
                };
                self.with_writable_session(|mut writable| async move {
                    let result = writable
                        .commit_state_replacement(
                            state,
                            ReplacementReason::Compaction,
                            FailedTailDisposition::RetryExpectedTail,
                            &self.log_options,
                            &host,
                        )
                        .await;
                    (writable, result)
                })
                .await
                .map_err(|err| CheckpointNotKeptError::new(err.to_string()))?;
                Ok(())
            }
            Err(err) => Err(CheckpointNotKeptError::new(err.to_string())),
        }
    }

    /// Drops one call's pending progress, if there is one.
    ///
    /// Single-threaded, so there is nothing to lock; `pending_tool_progress` is a `RefCell` instead (ruling 17), because [`Self::push`] (the [`trogonai_harness_agent::tool_presentation::ToolLifecycleSink`] impl this feeds) takes `&self`.
    fn discard_pending_tool_progress(&self, call_id: &str) {
        let mut pending = self.pending_tool_progress.borrow_mut();
        if let Some(index) = pending.iter().position(|entry| entry.call_id == call_id) {
            pending.swap_remove(index);
        }
    }

    /// Starts tracking one call's progress, for a non-terminal run.
    pub(crate) fn begin_pending_tool_progress(&self, call_id: &str, tool_name: &str) {
        self.discard_pending_tool_progress(call_id);
        self.pending_tool_progress.borrow_mut().push(PendingToolProgress {
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            text: None,
            visible: false,
        });
    }

    /// Takes one call's pending progress out of tracking.
    fn take_pending_tool_progress(&self, call_id: &str) -> Option<PendingToolProgress> {
        let mut pending = self.pending_tool_progress.borrow_mut();
        let index = pending.iter().position(|entry| entry.call_id == call_id)?;
        Some(pending.swap_remove(index))
    }

    /// Removes one matching deferred-progress line, reporting whether there
    /// was one.
    ///
    /// `deferred_tool_progress` is a `RefCell` for the same reason as `pending_tool_progress` above.
    fn consume_deferred_tool_progress(&self, text: &str) -> bool {
        let mut deferred = self.deferred_tool_progress.borrow_mut();
        if let Some(index) = deferred.iter().position(|entry| entry == text) {
            deferred.swap_remove(index);
            true
        } else {
            false
        }
    }

    /// Shows, or defers, one call's progress line, for a non-terminal run.
    pub(crate) fn publish_pending_tool_progress(&self, call_id: &str, text: &str) {
        let tool_name = {
            let mut pending = self.pending_tool_progress.borrow_mut();
            let Some(entry) = pending.iter_mut().find(|entry| entry.call_id == call_id) else {
                return;
            };
            entry.text = Some(text.to_owned());
            entry.visible = false;
            entry.tool_name.clone()
        };
        if tool_name == "web_fetch" {
            return;
        }
        // Live TUI turns already paint activity in the footer; writing the
        // same "Working" line into the transcript doubles it and fights the
        // approval panel for attention.
        if self.live_permission_worker.is_some() {
            if let Some(entry) = self
                .pending_tool_progress
                .borrow_mut()
                .iter_mut()
                .find(|entry| entry.call_id == call_id)
            {
                entry.visible = true;
            }
            return;
        }
        if !self.consume_deferred_tool_progress(text) {
            let _ = self.write_stderr(text);
            let _ = self.write_stderr("\n");
        }
        if let Some(entry) = self
            .pending_tool_progress
            .borrow_mut()
            .iter_mut()
            .find(|entry| entry.call_id == call_id)
        {
            entry.visible = true;
        }
    }

    /// Files a call's last progress line for later replay, once its outcome
    /// shows it was deferred rather than finished.
    ///
    /// The context label ends in its own colon, so only the legacy word gets one added.
    pub(crate) fn settle_pending_tool_progress(&self, call_id: &str, outcome: &ToolOutcome) {
        let Some(mut pending) = self.take_pending_tool_progress(call_id) else {
            return;
        };
        const {
            assert!(
                ToolDeferral::ContextChanged.status_label().is_some(),
                "ContextChanged always carries a status label"
            );
        }
        let context_deferred = outcome.kind == ToolOutcomeKind::Deferred
            && ToolDeferral::ContextChanged
                .status_label()
                .is_some_and(|label| outcome.summary.starts_with(&format!("{label} ")));
        let legacy_deferred = outcome.kind == ToolOutcomeKind::Denied
            && outcome
                .summary
                .starts_with(&format!("{}: ", ToolDeferral::NotExecuted.output()));
        if !context_deferred && !legacy_deferred {
            return;
        }
        if !pending.visible {
            return;
        }
        let Some(text) = pending.text.take() else {
            return;
        };
        self.deferred_tool_progress.borrow_mut().push(text);
    }

    /// Drops every call's pending progress, at the end of a turn.
    pub(crate) fn clear_pending_tool_progress(&self) {
        self.pending_tool_progress.borrow_mut().clear();
        self.deferred_tool_progress.borrow_mut().clear();
    }

    /// Shows one line of web search progress, for a non-terminal run.
    pub(crate) fn on_web_search_progress(&self, progress: &WebSearchProgress) {
        if self.output_mode.is_terminal() {
            return;
        }
        let line = web_search_progress_label(progress);
        let _ = self.write_line(&line);
    }

    /// Shows one line of web fetch progress, for a non-terminal run.
    pub(crate) fn on_web_fetch_progress(&self, progress: &WebFetchProgress) {
        if self.output_mode.is_terminal() {
            return;
        }
        let line = web_fetch_progress_label(progress);
        let _ = self.write_line(&line);
    }

    /// Tells a person why an action is blocked, and what they can do about
    /// it.
    pub(crate) fn write_blocked_action_guidance(&self, headline: &str, label: &str, reason: &str, hint: &str) {
        let _ = self.write_line(headline);
        let _ = self.write_stderr("trogonai-agent ask: blocked action: ");
        let _ = self.write_stderr(label);
        let _ = self.write_stderr("\ntrogonai-agent ask: reason=");
        let _ = self.write_stderr(reason);
        let _ = self.write_stderr("\n");
        let _ = self.write_stderr(hint);
    }

    /// Asks a person to approve one action, if the run can ask anyone at
    /// all.
    pub(crate) async fn prompt_cli_permission_approval(
        &self,
        label: &str,
    ) -> io::Result<PermissionApprovalPromptResult> {
        if !self.cli_context_permission_prompt_allowed() {
            return Ok(PermissionApprovalPromptResult::Unavailable);
        }
        let write_prompt = self.deps.write_permission_prompt.clone();
        if write_prompt(label)? == PermissionPromptAvailability::Unavailable {
            return Ok(PermissionApprovalPromptResult::Unavailable);
        }
        self.dispatch_attention_required(trogonai_harness_contracts::AttentionKind::Permission)
            .await;
        let interrupted = || io::Error::new(io::ErrorKind::Interrupted, super::run::CancelledError);
        if self.cancel.is_cancelled() || self.cancel_requested() {
            self.cancel.cancel();
            return Err(interrupted());
        }
        let read_answer = self.deps.read_permission_approval.clone();
        let cancelled = Box::pin(self.cancel.cancelled());
        match futures_util::future::select(cancelled, read_answer()).await {
            futures_util::future::Either::Left(((), pending_read)) => {
                drop(pending_read);
                Err(interrupted())
            }
            futures_util::future::Either::Right((answer, pending_cancel)) => {
                drop(pending_cancel);
                if self.cancel.is_cancelled() || self.cancel_requested() {
                    self.cancel.cancel();
                    Err(interrupted())
                } else {
                    answer
                }
            }
        }
    }
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// Takes `runtime.servers` out for the one call `snapshot_model_catalog`
    /// needs them paired into [`WatchedServer`]s for, then hands them back,
    /// the same borrow-and-return `trogonai-harness-acp`'s `mcp_bridge` module uses for
    /// every other call that needs `&mut [WatchedServer]` rather than
    /// `&[McpServer]`. Ask tracks no live subscriptions of its own, so every
    /// server is paired with no subscription.
    /// Whether this run has any MCP server configured, including one held by
    /// a connection in progress, whose runtime is out of `self.mcp` on lease.
    pub(crate) fn mcp_servers_configured(&self) -> bool {
        let held = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|runtime| !runtime.servers.is_empty());
        held || self
            .deps
            .mcp_seams
            .as_ref()
            .is_some_and(|seams| seams.lease_has_configured_servers(&self.mcp))
    }

    fn mcp_model_catalog_snapshot(&self) -> model_catalog::Snapshot {
        let mut guard = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(runtime) = guard.as_mut() else {
            return model_catalog::Snapshot::default();
        };
        let progress = DiscoveryProgress {
            discovery: runtime.discovery,
            deferred: runtime.deferred_discovery,
        };
        let servers = std::mem::take(&mut runtime.servers);
        let watched = WatchedServer::pair(servers, Vec::new());
        let revoked = RuleRevocation(&self.permission_rules);
        let snapshot = snapshot_model_catalog(&watched, progress, true, &revoked);
        runtime.servers = watched.into_iter().map(|entry| entry.server).collect();
        snapshot
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> SurfaceContext for AskContext<'ctx, T> {
    fn return_unadmitted_context(&self, messages: &[Message]) {
        if messages.iter().any(|message| matches!(message, Message::ContextNote { note } if matches!(note.kind, trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles))) {
            self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner).return_stale_shell_warning(true);
        }
    }

    async fn append_fixed(&self, messages: &mut Vec<Message>) {
        let input = StaticContextInput {
            project_context: self.context_snapshot.model_visible_text(),
            delivery: self.context_snapshot.delivery,
        };
        if let Err(error) = self.deps.context_registry.append_default_static(&input, messages) {
            self.push_context_notice(&format!("[context] {error}")).await;
        }

        let snapshot = self.mcp_model_catalog_snapshot();
        let (tells, change) = {
            let mut baseline = self
                .mcp_availability
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tells = baseline.tells_about(&snapshot, self.mcp_servers_configured());
            (tells, baseline.observe(&snapshot))
        };
        if !tells {
            return;
        }
        let section = model_catalog::render(&snapshot);
        if !section.text.is_empty() {
            messages.push(Message::system(section.text));
        }
        if let Some(change) = change {
            messages.push(Message::system(change));
        }
        if let Some(notice) = section.notice {
            self.push_context_notice(&notice).await;
        }
    }

    /// `TransientContextInput::history` is a snapshot
    /// (`SessionRuntime::snapshot_history`), taken inside `self.session`'s
    /// borrow's own synchronous scope and dropped before
    /// `append_default_transient` is awaited, rather than a `&SessionRuntime`
    /// reference held across it: a `Ref` handed to an awaited call would have
    /// to stay borrowed for the whole call regardless of what that call
    /// actually reaches.
    async fn append_current(&self, messages: &mut Vec<Message>) {
        let access_scope = WorkspaceRoot::new(self.workspace_root.clone())
            .ok()
            .map(|root| self.workspace_access.scope(root));
        let history = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_history();
        let interactivity = if self.live_permission_worker.is_some() {
            Interactivity::Interactive
        } else {
            Interactivity::Noninteractive
        };
        let stale_shell_handles = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_stale_shell_warning();
        let input = TransientContextInput {
            workspace_root: &self.workspace_root,
            host_workspace: None,
            access_scope: access_scope.as_ref(),
            interactivity,
            permission_mode: self.permission_mode,
            tracker: None,
            history: &history,
            stale_shell_handles,
        };
        self.deps
            .context_registry
            .append_default_transient(&input, messages)
            .await;
    }
}

/// The launch-time `cfg.gateway_provider` is often built with an unresolved
/// credential cell (see `entry.rs`); the turn's resolved API key arrives
/// here as `credential` and must be what the stream authenticates with.
/// Cloning the launch provider alone would send every turn without a bearer
/// token and surface as HTTP 401 attributed to `AI_GATEWAY_API_KEY` / `trogonai-agent login`.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> TurnProviders for AskContext<'ctx, T> {
    fn serving(&self) -> Arc<dyn StreamProvider> {
        #[expect(
            clippy::expect_used,
            reason = "queued prompts validate their provider credential before execution"
        )]
        let credential = self
            .provider_credential()
            .expect("queued prompts validate their provider credential before execution");
        let transport = self.cfg.gateway_provider.transport().clone();
        let source = self.credential_source.unwrap_or(CredentialSource::TrogonaiLogin);
        match self.provider {
            ProviderId::Codex => {
                let mut provider = CodexStreamProvider::new(transport, credential.clone(), source).with_stall_window(
                    trogonai_harness_gateway::StallWindow::for_agent_stream(
                        Arc::clone(&self.clock),
                        Arc::clone(&self.timer),
                    ),
                );
                if let Some(account) = self.account_id.clone() {
                    provider = provider.with_account_id(account);
                }
                Arc::new(provider)
            }
            ProviderId::Grok => {
                let mut provider = GrokStreamProvider::new(transport, credential.clone(), source).with_stall_window(
                    trogonai_harness_gateway::StallWindow::for_agent_stream(
                        Arc::clone(&self.clock),
                        Arc::clone(&self.timer),
                    ),
                );
                if let Some(account) = self.account_id.clone() {
                    provider = provider.with_account_id(account);
                }
                if let Some(version) = self.client_version.as_deref() {
                    provider = provider.with_client_version(version);
                }
                Arc::new(provider)
            }
            ProviderId::Configured(_) => trogonai_harness_agent::configured_route::stream_provider(
                self.provider,
                &self.configured_providers,
                transport,
                Some(credential),
                trogonai_harness_gateway::ConfiguredStreamTiming::new(Arc::clone(&self.clock), Arc::clone(&self.timer)),
                self.cancel.clone(),
                self.tool_session_id().as_ref(),
            ),
            ProviderId::Gateway => {
                let mut provider = GatewayProvider::new(transport, credential.clone())
                    .at(self.cfg.gateway_provider.endpoint().clone())
                    .for_agent_stream(
                        self.cfg.gateway_retry_count,
                        Arc::clone(&self.clock),
                        Arc::clone(&self.timer),
                        self.cancel.clone(),
                    );
                if let Some(team) = self.gateway_team.as_deref() {
                    provider = provider.billed_to(team);
                }
                Arc::new(provider)
            }
        }
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> TextEmitter for AskContext<'ctx, T> {
    async fn push_text(&self, emission: TextEmission) {
        Self::push_text(self, emission).await;
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> NoticeSink for AskContext<'ctx, T> {
    async fn push_system(&self, text: &str) {
        self.push_system_notice(text).await;
    }

    async fn push_context(&self, text: &str) {
        self.push_context_notice(text).await;
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> HttpFailureSink for AskContext<'ctx, T> {
    async fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>) {
        Self::push_http_error(self, status, detail, credential);
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> RouteRecoverySink for AskContext<'ctx, T> {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.push_route_recovery_status(status).await;
    }

    async fn clear(&self) {
        self.clear_route_recovery_status();
    }
}

/// An unsaved session has no writer to lose.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> SessionWriterCheck for AskContext<'ctx, T> {
    async fn confirm_session_writer(&self) -> Result<(), LoadedWritableError> {
        if self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            return Ok(());
        }
        self.with_writable_session(|mut writable| async move {
            let result = writable.confirm_writer().await;
            (writable, result)
        })
        .await
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> RecoveryCheckpointStore for AskContext<'ctx, T> {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        Self::set_recovery_checkpoint(self, checkpoint).await
    }

    /// Read from the writable session's own state, which the checkpoint
    /// lives in, without the rest of [`Self::current_ask_state`]'s overlay.
    async fn current(&self) -> Option<RecoveryCheckpoint> {
        self.writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .state()
            .recovery_checkpoint
            .clone()
    }

    async fn clear(&self) -> Result<(), CheckpointNotKeptError> {
        if self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            return Ok(());
        }
        let now_ms = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let Some(checkpoint) = self.current_ask_state(now_ms).recovery_checkpoint else {
            return Ok(());
        };
        if self.publish_finished_prompt.is_some()
            && checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
        {
            return Ok(());
        }
        let settlement = trogonai_harness_host::CancelToken::new();
        let host = SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &settlement,
            tracer: &self.tracer,
        };
        self.with_writable_session(|mut writable| async move {
            let result = writable
                .append_event(
                    trogonai_harness_session::Event::RecoveryCheckpointCleared,
                    now_ms,
                    FailedTailDisposition::RetryExpectedTail,
                    &self.log_options,
                    &host,
                )
                .await;
            (writable, result)
        })
        .await
        .map_err(|error| CheckpointNotKeptError::new(error.to_string()))?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> FailedPromptRestorer for AskContext<'ctx, T> {
    async fn restore_failed_prompt(&self, prompt: &str) {
        if let Some(restore) = self.restore_composer_if_empty.as_ref() {
            restore(prompt);
        }
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> TurnClosing for AskContext<'ctx, T> {
    fn record_stop(&self, outcome: trogonai_harness_agent::finalization::PromptOutcome) {
        self.stop_reason.set(Some(outcome));
    }

    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        Self::finalize_turn(self, turn, outcome, disposition);
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        if self.publish_finished_prompt.is_some() {
            return Ok(());
        }
        Self::propagate_history_turn(self, turn).await
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        self.record_final_source(&finished);
        let Some(publish) = &self.publish_finished_prompt else {
            return Ok(());
        };
        publish(finished).map_err(TurnClosingError::new)
    }
}

/// Asks a person over the CLI whether one call may run.
///
/// Live interactive turns ask through the shared worker instead of stdin y/N,
/// so the footer approval panel can answer the same question the turn is
/// blocked on.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> Prompter for AskContext<'ctx, T> {
    async fn request(
        &self,
        request: PermissionRequest,
        _call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        if let Some(worker) = self.live_permission_worker.as_ref() {
            return prompt_live_worker_permission(
                worker,
                self.tracer.as_ref(),
                self.wake_ui.as_deref(),
                &self.deps.write_stdout,
                request,
            )
            .await;
        }
        let decision = self
            .prompt_cli_permission_approval(request.label())
            .await
            .map_err(|error| PromptFailedError::Broken(error.to_string()))?;
        match decision {
            PermissionApprovalPromptResult::Approve => Ok(PromptResponse::new(PromptAnswer::Once, None)),
            PermissionApprovalPromptResult::Deny => Ok(PromptResponse::new(PromptAnswer::Deny, None)),
            PermissionApprovalPromptResult::Unavailable => Err(PromptFailedError::Unavailable),
        }
    }
}

/// Parks a permission question on the interactive worker and waits for the UI.
#[allow(clippy::await_holding_lock)]
async fn prompt_live_worker_permission(
    worker: &std::sync::Mutex<trogonai_harness_agent::worker_runtime::WorkerRuntime>,
    tracer: &trogonai_harness_host::Tracer,
    wake_ui: Option<&(dyn Fn() + Send + Sync)>,
    write_output: &crate::ask::run::WriteFn,
    request: PermissionRequest,
) -> Result<PromptResponse, PromptFailedError> {
    let label = request.label().to_owned();
    let asked = {
        let mut worker = worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Interactive turns ask on the shared UI worker; keep `processing`
        // latched so `snapshot_state` exposes the pending question.
        worker.begin_processing(tracer);
        worker
            .ask_permission(request, tracer)
            .await
            .map_err(map_live_ask_refused)?
    };
    let _ = (write_output)(&format!(
        "\nAllow {label}?\n  1 once · 2 always · 3 deny  (Enter confirms · Esc denies)\n"
    ));
    if let Some(wake) = wake_ui {
        wake();
    }
    Ok(asked.answer().await)
}

fn map_live_ask_refused(
    refused: trogonai_harness_agent::worker_runtime::PermissionAskRefusedError,
) -> PromptFailedError {
    match refused {
        trogonai_harness_agent::worker_runtime::PermissionAskRefusedError::RequestIdExhausted => {
            PromptFailedError::Broken("no request number is left to ask under".into())
        }
        trogonai_harness_agent::worker_runtime::PermissionAskRefusedError::RegistrationFailed => {
            PromptFailedError::Broken("the question could not be registered".into())
        }
        trogonai_harness_agent::worker_runtime::PermissionAskRefusedError::CapacityExceeded => {
            PromptFailedError::Broken("no room is left to register the question".into())
        }
    }
}

/// Renews a gateway credential through the OAuth transport this turn's
/// resolver already holds.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> GatewayCredentialRefresher for AskContext<'ctx, T> {
    async fn refresh(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
    ) -> Result<Option<Credential>, CredentialError> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        if skip_redundant_request_path_reload(mode, source, now, self.tracer.as_ref()) {
            return Ok(None);
        }
        self.credential_resolver
            .refresh_trogonai_login_token(source, mode, &self.cancel)
            .await
    }
}

/// Publishes full-only detail records into the interactive transcript shell.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> FullDetailRecordPublisher for AskContext<'ctx, T> {
    async fn push_full_detail_record(&self, notice: trogonai_harness_types::SemanticNotice) {
        self.append_full_detail_record(notice).await;
    }
}

/// A tool's own model spend, such as a search worker's or an image
/// describer's, counts toward the turn's token totals.
impl<T: HttpTransport + Clone + 'static> trogonai_harness_agent::parallel_execution::InnerToolUsageSink
    for AskContext<'_, T>
{
    fn record(&self, _tool_name: &trogonai_harness_types::ToolName, usage: &trogonai_harness_types::ToolUsage) {
        let mut total = self.turn_usage.get();
        total.observe((*usage).into());
        self.turn_usage.set(total);
        let usage = trogonai_harness_types::ProviderUsage::from(*usage).without_charge();
        self.tokens_spent().add(usage);
        self.unsaved_tool_usage.borrow_mut().push(usage);
    }
}

/// Records the tokens the latest generation spent.
///
/// `AskContext` instead carries `total_input_tokens`/`total_output_tokens` as its own `Cell<u64>` fields, so this sets them unconditionally, whether or not a session is being saved; a report naming neither field leaves both cells alone, matching [`ReportedUsage`]'s own contract.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> UsageTally for AskContext<'ctx, T> {
    async fn report_reply_usage(
        &self,
        position: trogonai_harness_agent::runtime_deps::ReplyUsagePosition,
        usage: trogonai_harness_types::ProviderUsage,
    ) -> Result<(), trogonai_harness_agent::runtime_deps::UsagePersistenceError> {
        // The receipt keeps token counts only; the charge goes to the
        // local record through `report_provider_usage` below.
        let counted = usage.without_charge();
        let (receipt, fresh) = {
            let mut receipts = self.reply_usage_receipts.borrow_mut();
            if let Some(receipt) = receipts.get(&position) {
                if receipt.usage != counted {
                    return Err(trogonai_harness_agent::runtime_deps::UsagePersistenceError::Conflict);
                }
                (receipt.clone(), false)
            } else {
                let receipt = trogonai_harness_session::reply_usage::ReplyUsage {
                    id: trogonai_harness_session::event_log::EventIdentifier::generate(self.entropy.as_ref()),
                    usage: counted,
                };
                receipts.insert(position, receipt.clone());
                (receipt, true)
            }
        };
        if fresh {
            self.report_provider_usage(usage).await;
        }
        self.persist_reply_receipt(receipt).await
    }

    async fn report_provider_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        // The turn's totals are token counts; only the local record keeps
        // the charge.
        let mut total = self.turn_usage.get();
        total.observe(usage.without_charge());
        self.turn_usage.set(total);
        if let Some(input) = usage.input_tokens {
            self.total_input_tokens.set(input);
        }
        if let Some(output) = usage.output_tokens {
            self.total_output_tokens.set(output);
        }
        if let Some(local) = self.local_usage(&self.model) {
            local.record_provider(usage).await;
        }
    }

    async fn report_usage(&self, usage: ReportedUsage) {
        let reported = trogonai_harness_types::ProviderUsage {
            input_tokens: usage.input,
            output_tokens: usage.output,
            ..trogonai_harness_types::ProviderUsage::default()
        };
        let mut turn_usage = self.turn_usage.get();
        turn_usage.observe(reported);
        self.turn_usage.set(turn_usage);
        if let Some(input) = usage.input {
            self.total_input_tokens.set(input);
        }
        if let Some(output) = usage.output {
            self.total_output_tokens.set(output);
        }
    }

    async fn report_reasoning_usage(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        self.report_usage(usage).await;
        if let Some(local) = self.local_usage(&self.model) {
            local.record(usage, reasoning).await;
        }
    }

    async fn report_served_provider(&self, provider: trogonai_harness_types::ServedProvider) {
        *self.resolved_provider.borrow_mut() = Some(provider);
    }
}

impl<T: HttpTransport + Clone + 'static> AskContext<'_, T> {
    /// What adds `model`'s answers to trogonai's own record, when the sign-in's
    /// provider reports no usage, so `/usage` has something to show for it.
    pub(crate) fn local_usage(&self, model: &str) -> Option<trogonai_harness_agent::local_usage::LocalUsage> {
        trogonai_harness_agent::local_usage::LocalUsage::of(
            self.deps.usage_ledger.as_ref(),
            self.credential_source,
            self.provider,
            model,
            &self.tracer,
            &self.deps.cancel,
        )
    }

    /// Saves the model calls tools made since the last save as replies of
    /// their own, so a resumed session starts from them too.
    pub(crate) async fn persist_tool_usage(
        &self,
    ) -> Result<(), trogonai_harness_agent::runtime_deps::UsagePersistenceError> {
        let unsaved = std::mem::take(&mut *self.unsaved_tool_usage.borrow_mut());
        for usage in unsaved {
            let receipt = trogonai_harness_session::reply_usage::ReplyUsage {
                id: trogonai_harness_session::event_log::EventIdentifier::generate(self.entropy.as_ref()),
                usage,
            };
            self.persist_reply_receipt(receipt).await?;
        }
        Ok(())
    }

    /// Appends one reply receipt to the session being saved, if any.
    async fn persist_reply_receipt(
        &self,
        receipt: trogonai_harness_session::reply_usage::ReplyUsage,
    ) -> Result<(), trogonai_harness_agent::runtime_deps::UsagePersistenceError> {
        let saving = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if !saving {
            return Ok(());
        }
        let timestamp = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let cancel = trogonai_harness_host::CancelToken::new();
        let host = SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &cancel,
            tracer: &self.tracer,
        };
        self.with_writable_session(|mut writable| async move {
            let result = writable
                .append_event(
                    trogonai_harness_session::event_log::Event::ReplyUsageRecorded(receipt),
                    timestamp,
                    FailedTailDisposition::RetryExpectedTail,
                    &self.log_options,
                    &host,
                )
                .await;
            (writable, result)
        })
        .await?;
        Ok(())
    }

    /// What the session has spent, seeded on first use from the reply usage
    /// the session already persisted, so a resumed session goes on from what
    /// it spent before.
    pub(crate) fn tokens_spent(&self) -> &trogonai_harness_agent::session_spend::SessionTokens {
        self.tokens_spent.get_or_init(|| {
            let writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            writable.as_ref().map_or_else(Default::default, |writable| {
                trogonai_harness_agent::session_spend::SessionTokens::from_persisted(&writable.state().reply_usage)
            })
        })
    }
}

/// What a parent turn is shown of its children, for a headless `trogonai-agent ask` turn.
///
/// Matches `trogonai-harness-acp`'s `ParentTurnContext` impl in `crates/harness/trogonai-harness-acp/src/prompt/runtime_deps.rs`: both reach the same `trogonai_harness_subagent::parent_delivery_projector::Projector`, `AskContext` through `subagent_host.parent_projector()` rather than assembling a `SessionHost` and a `SessionStore` by hand, because `Runtime::parent_projector` already pairs the two the way a parent turn's own runtime holds them.
#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> ParentTurnContext for AskContext<'ctx, T> {
    async fn prepare(&self) -> Option<PreparedParentTurnContext> {
        let subagent_host = self.subagent_host.as_ref()?;
        let parent_id = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .active_id()
            .clone();
        let prepared = subagent_host
            .runtime()
            .parent_projector()
            .prepare(subagent_host.runtime().session_host(), &parent_id)
            .await?;
        Some(subagent_adapter::parent_turn_context(&prepared))
    }

    async fn acknowledge(&self, acknowledgements: &[ParentTurnDeliveryAck]) {
        let Some(subagent_host) = self.subagent_host.as_ref() else {
            return;
        };
        let acknowledgements: Vec<_> = acknowledgements.iter().filter_map(turn_acknowledgement).collect();
        subagent_host
            .runtime()
            .parent_projector()
            .acknowledge(subagent_host.runtime().session_host(), &acknowledgements)
            .await;
    }
}

/// Where the transcript hears about one tool call's lifecycle.
impl<'ctx, T: HttpTransport + Clone + 'static> ToolLifecycleSink for AskContext<'ctx, T> {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        if self.output_mode.streams_events()
            && let Some(observation) = trogonai_harness_agent::session_events::project_lifecycle(&event)
        {
            self.stream_event(event.turn(), observation);
        }
        if let Some(worker) = self.live_permission_worker.as_ref()
            && !matches!(event, ToolLifecycleEvent::TurnFinished(_))
        {
            worker.lock().map_err(|_| LifecycleDeliveryFailedError)?.push_event(
                trogonai_harness_agent::worker_event::WorkerEvent::ToolLifecycle(Box::new(event.clone())),
            );
            if let Some(wake_ui) = self.wake_ui.as_ref() {
                wake_ui();
            }
        }
        if self.output_mode.is_terminal()
            && let Some(presenter) = self.presenter.as_deref()
        {
            presenter
                .push_tool_lifecycle_now(&event)
                .map_err(|_| LifecycleDeliveryFailedError)?;
        }
        match &event {
            ToolLifecycleEvent::Provisional(provisional) => {
                if !self.output_mode.is_terminal()
                    && let Some(tool_name) = provisional.tool_name.as_ref()
                {
                    self.begin_pending_tool_progress(provisional.id.call.as_str(), tool_name.as_str());
                }
            }
            ToolLifecycleEvent::AuthoritativeStarted(started) => {
                self.step_count.set(self.step_count.get() + 1);
                if !self.output_mode.is_terminal() {
                    self.begin_pending_tool_progress(started.id.call.as_str(), started.tool_name.as_str());
                }
                if self.raw_has_output.get() {
                    self.raw_boundary_pending.set(true);
                }
            }
            ToolLifecycleEvent::Progress { id, text } => {
                if !self.output_mode.is_terminal() {
                    self.publish_pending_tool_progress(id.call.as_str(), text);
                }
            }
            ToolLifecycleEvent::TurnFinished(_) => {
                if !self.output_mode.is_terminal() {
                    self.clear_pending_tool_progress();
                }
            }
            ToolLifecycleEvent::Terminal(finished) => {
                if !self.output_mode.is_terminal() {
                    self.settle_pending_tool_progress(finished.id.call.as_str(), &finished.outcome);
                }
                self.write_shell_snapshot_notice();
            }
        }
        Ok(())
    }
}

impl<T: HttpTransport + Clone + 'static> AskContext<'_, T> {
    /// Writes one source observation to stdout as an `EventEnvelope` line, for
    /// `--output-format stream-json`.
    ///
    /// Sequences start at one and only advance on a line actually built, so a
    /// reader can resume from the last `seq` it saw. The first event pins the
    /// session it names; a run with no session id yet has nothing to own the
    /// event and writes nothing. As with every other
    /// presentation write here, a failed write does not stop the turn.
    pub(crate) fn stream_event(&self, turn_id: TurnId, event: trogonai_harness_output::session_event::SessionEvent) {
        let pinned = self.event_session_id.borrow().clone();
        let Some(session_id) = pinned.or_else(|| self.tool_session_id()) else {
            return;
        };
        let Some(seq) = self.event_seq.get().checked_add(1) else {
            return;
        };
        let envelope = trogonai_harness_output::session_event::EventEnvelope {
            protocol_version: trogonai_harness_output::session_event::PROTOCOL_VERSION,
            seq: trogonai_harness_output::session_event::EventSequence::new(seq),
            session_id,
            turn_id,
            event,
        };
        let Ok(mut line) = serde_json::to_string(&envelope) else {
            return;
        };
        self.event_seq.set(seq);
        *self.event_session_id.borrow_mut() = Some(envelope.session_id);
        line.push('\n');
        let _ = (self.deps.write_stdout)(&line);
    }

    /// Reports a pending shell snapshot fallback once, on stderr.
    ///
    /// A live interactive turn leaves it to the interactive loop, which shows the same notice
    /// in its own transcript.
    pub(crate) fn write_shell_snapshot_notice(&self) {
        if self.transcript.is_some() {
            return;
        }
        let Some(notice) =
            trogonai_harness_tooling::shell_snapshot::installed().and_then(|owner| owner.take_person_notice())
        else {
            return;
        };
        let _ = self.write_stderr(&format!("trogonai-agent ask: warning: {notice}\n"));
    }
}

/// What a tool call's status row says, for the `trogonai-agent ask` surface.
///
/// The one difference from that precedent is [`Self::dynamic_mcp_tool_available`]: a subagent never has an MCP runtime of its own to ask, so `Describer` never labels a call `"MCP: {name}"`, but `AskContext` does when [`Self::mcp`](AskContext::mcp) holds one.
impl<'ctx, T: HttpTransport + Clone + 'static> ToolActionDescriber for AskContext<'ctx, T> {
    fn describe(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.tool_action_label(call, file_display_path, advertised_dynamic_tool_names)
            .unwrap_or_else(|error| error.to_string())
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.describe(call, file_display_path, advertised_dynamic_tool_names)
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        match self.tool_action_label(call, file_display_path, advertised_dynamic_tool_names) {
            Ok(action) => format!("{label}: {action}"),
            Err(error) => error.to_string(),
        }
    }
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// The line naming one call, the way `formatPlainAction` builds it.
    ///
    /// # Errors
    ///
    /// Returns [`AmbiguousCompatibilityError`] when more than one registered tool
    /// claims the call's command line.
    fn tool_action_label(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> Result<String, AmbiguousCompatibilityError> {
        let workspace_root = self.workspace_root.to_string_lossy();
        let mut input = ActionInput::new(&self.deps.tool_registry, call).in_workspace(&workspace_root);
        if let Some(path) = file_display_path {
            input = input.showing_file(path);
        }
        if self.dynamic_mcp_tool_available(&call.name, advertised_dynamic_tool_names) {
            input = input.as_available_mcp_tool();
        }
        input.plain_label()
    }

    /// Whether `name` is an MCP tool this session can currently reach.
    fn dynamic_mcp_tool_available(&self, name: &ToolName, advertised: &[ToolName]) -> bool {
        if !self.deps.tool_registry.names_dynamic_mcp_tool(name, advertised) {
            return false;
        }
        self.mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|runtime| CatalogSnapshot::of(runtime).has_tool(name.as_str(), Reach::Callable))
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> ToolExecutor for AskContext<'ctx, T> {
    async fn resolve_unselected_mcp_tool(
        &self,
        name: &ToolName,
    ) -> Result<
        Option<trogonai_harness_agent::tool_contracts::SelectedDynamicTool>,
        trogonai_harness_agent::runtime_deps::ToolInquiryFailedError,
    > {
        let catalog = super::mcp_bridge::HeadlessMcpCatalog {
            seams: super::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self),
        };
        let answer = trogonai_harness_mcp::runtime::DynamicToolCatalog::schema_for(
            &catalog,
            name.as_str(),
            trogonai_harness_mcp::runtime::Access::Unrestricted,
            Some(&self.cancel),
        )
        .await
        .map_err(|error| trogonai_harness_agent::runtime_deps::ToolInquiryFailedError::new(error.to_string()))?;
        Ok(match answer {
            Some(trogonai_harness_mcp::runtime::ToolSchemaResult::Selected(payload)) if payload.binding.is_some() => {
                Some(trogonai_harness_agent::tool_contracts::SelectedDynamicTool {
                    name: name.as_str().to_owned(),
                    schema_json: payload.model_output,
                    mcp_binding: payload.binding,
                })
            }
            _ => None,
        })
    }

    async fn upfront_mcp_tools(&self) -> trogonai_harness_agent::tool_contracts::UpfrontMcpTools {
        let upfront =
            super::mcp_bridge::upfront_mcp_tools_headless(&super::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self))
                .await;
        let chosen = upfront.tools.len();
        let tools = upfront
            .tools
            .into_iter()
            .map(|tool| trogonai_harness_agent::tool_contracts::SelectedDynamicTool {
                name: tool.name,
                schema_json: tool.schema_json,
                mcp_binding: tool.mcp_binding,
            })
            .collect();
        trogonai_harness_agent::tool_contracts::UpfrontMcpTools::offered(tools, chosen, upfront.complete)
    }

    /// The sixth, `session_grants`, is the one a `RuleGate` cannot be told after the fact, so it is handed to [`AskContext::tool_machine`] instead.
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        let parts = self.admitted_tool_machine(&request).ok_or_else(|| {
            ToolRunError::Failed("tool_machine is only built once a turn's session is open".to_owned())
        })?;
        let mut result_writer = {
            let mut writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            writable
                .as_mut()
                .and_then(|session| session.child_capability().ok())
                .and_then(|capability| capability.tool_results_writer().ok())
        };
        // A native `write_file` or `edit_file` that permission allowed is
        // refused by `run_request` unless the machine can commit it, so this
        // is attached for every call rather than left to the callers that
        // happen to need it. A host without directory handles cannot commit
        // at all, and keeps that refusal.
        let context = parts.context();
        let file_mutations =
            context.host.directories().map(
                |directories| trogonai_harness_agent::tool_runtime::FileMutationMachine {
                    environment: trogonai_harness_tooling::mutation_commit::ApplyEnvironment {
                        directories,
                        entropy: self.entropy.as_ref(),
                        clock: self.clock.as_ref(),
                        cancel: &context.cancel,
                    },
                    tracer: self.tracer.as_ref(),
                },
            );
        // This host's only record of a turn's calls is the recovery
        // checkpoint, so a code-mode program's calls are written into it as
        // they start and finish: a session resumed after a crash then says
        // which of them ran, rather than only that the program may have.
        let script_progress = trogonai_harness_agent::script_progress::ScriptProgress::new(self);
        let mut machine = parts.machine(self.clock.as_ref());
        machine.mutations = file_mutations.as_ref();
        machine.script_replay = Some(&script_progress);
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "DynamicToolCaller is an Arc-shaped trait object and the ask path is single-threaded; this caller never leaves the thread that built it"
        )]
        let mcp_caller: Arc<dyn DynamicToolCaller> = match (
            self.live_permission_worker.as_ref(),
            self.wake_ui.as_ref(),
            self.deps.mcp_seams.as_ref(),
        ) {
            (Some(worker), Some(wake_ui), Some(seams)) => Arc::new(NativeLiveMcpCaller {
                runtime: Arc::clone(&self.mcp),
                seams: Rc::clone(seams),
                cancel: self.cancel.clone(),
                environment: Arc::clone(&self.environment),
                host: self.deps.host.clone(),
                clock: Arc::clone(&self.clock),
                timer: Arc::clone(&self.timer),
                tracer: Arc::clone(&self.tracer),
                app_version: seams.app_version.clone(),
                max_result_bytes: self.max_tool_result_bytes,
                worker: Arc::clone(worker),
                wake_ui: Arc::clone(wake_ui),
                advertised: request.advertised_mcp_binding(),
                lifecycle_id: request.lifecycle_id.clone(),
            }),
            _ => Arc::new(HeadlessMcpCaller {
                seams: HeadlessMcpCallSeams::from_ctx(self),
                max_result_bytes: self.max_tool_result_bytes,
            }),
        };
        machine.dynamic_tools = Some(&mcp_caller);
        // Execution reads admission only for code mode, whose program's calls
        // are validated against the catalogue the way a direct call is during
        // admission.
        let mcp_admission = crate::ask::mcp_bridge::HeadlessMcpAdmission {
            seams: crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self),
        };
        machine.admission = Some(&mcp_admission);
        // Code-mode programs browse the catalogue through this; it selects
        // nothing, so a program's lookups never reach the model.
        let mcp_directory = crate::ask::mcp_bridge::HeadlessMcpDirectory {
            seams: crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self),
        };
        machine.directory = Some(&mcp_directory);
        machine.approver = request.approver;
        let captures_json = self.output_mode.captures_json();
        let widening_retry = false;
        let call = request.call.clone();
        let mut invocation = self
            .deps
            .subagent_provider
            .as_ref()
            .filter(|_| call.name.as_str() == "subagent")
            .map(|provider| {
                let lifecycle_id = request
                    .lifecycle_id
                    .clone()
                    .unwrap_or_else(|| ToolLifecycleId::new(TurnId::new(self.active_turn_id), call.id.clone()));
                provider.bind_invocation(&call, lifecycle_id)
            });

        let executed = execute_authorized(&machine, request);
        let executed = match invocation.as_mut() {
            Some(invocation) => invocation.serve_while(self, executed).await,
            None => executed.await,
        };
        match executed {
            Err(error) => {
                drop(invocation);
                capture_tool_execution_error(&self.tool_call_records, captures_json, &call, widening_retry, &error);
                Err(error)
            }
            Ok(mut result) => {
                trogonai_harness_agent::runtime_execution_memory::retain_durable_tool_text(
                    result_writer.as_mut(),
                    &call,
                    &mut result,
                    OutputLimit {
                        max_bytes: self.max_tool_result_bytes,
                    },
                )
                .await;
                if let Some(invocation) = invocation {
                    result.subagent_completion = invocation.take_completion();
                }
                capture_tool_execution_result(
                    &self.tool_call_records,
                    captures_json,
                    &self.failed,
                    &self.typed_error_code,
                    &call,
                    widening_retry,
                    &result,
                );
                Ok(result)
            }
        }
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        format_tool_execution_error(tool_name, error)
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> PermissionFeedbackPublisher for AskContext<'ctx, T> {
    async fn push_user_feedback(&self, text: &str) {
        NoticeSink::push_system(self, text).await;
    }
}

/// The default `RunDeps::process_queued_prompt` a headless `ask` run wires
/// once `entry.rs` closes over it.
///
/// `RunDeps::process_queued_prompt` expects an `Rc<dyn Fn(...) -> Pin<Box<dyn Future<...>>>>`; closing this function into that shape is `entry.rs`'s own wiring, not this file's.
///
/// # Errors
///
/// Returns [`ProcessQueuedPromptError`] when the api key or the mode id
/// carried on `ctx` is not well-formed, when the workspace root `ctx`
/// carries cannot be turned into a [`trogonai_harness_workspace::root::WorkspaceRoot`], or
/// when [`run_prompt`] itself fails.
pub(crate) async fn process_queued_prompt_default<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    semantic: Option<Rc<dyn SemanticPresentationSink>>,
    lifecycle: LifecycleContext<'_>,
    config: RuntimeConfig,
    queued: QueuedPrompt,
) -> Result<(), ProcessQueuedPromptError> {
    let credential = ctx.provider_credential().map_err(|error| ProcessQueuedPromptError {
        message: error.to_string(),
    })?;
    let telemetry = crate::otlp_export_selection::turn_telemetry(
        ctx.tool_session_id(),
        ctx.active_turn_id,
        &ctx.clock,
        &ctx.entropy,
    );
    let mut accounting = TurnAccounting {
        clock: ctx.clock.as_ref(),
        origin: CallOrigin::default(),
        cancel: &config.cancel,
        observation: None,
        telemetry: telemetry.as_ref(),
        network: ctx.network_journal.as_deref(),
    };
    let workspace_root = WorkspaceRoot::new(ctx.workspace_root.clone()).map_err(|error| ProcessQueuedPromptError {
        message: error.to_string(),
    })?;
    let access_scope = config
        .access_scope
        .clone()
        .unwrap_or_else(|| AccessScope::primary_only(workspace_root.clone()));

    let command_shell = ctx.cfg.command_shell.command_shell().await;
    let login_shell = command_shell.configured();

    assemble_ask_tool_world!(
        world,
        ctx: ctx,
        config: &config,
        queued: &queued,
        workspace_root: &workspace_root,
        access_scope: &access_scope,
        login_shell: login_shell,
    );

    let diff_markers = DiffMarkerStyles::default();
    let images = ctx.admitted_images.borrow().clone();
    // Built after the tool world is assembled, so tools it registers are judged
    // too, and limited by the same scope, host and permission policy admission
    // applies: a request must not offer a tool one of them refused.
    let offered_tools = crate::ask::run::advertise_within_mode(
        ctx.cfg.mode_registry,
        &ctx.deps.tool_registry,
        &ctx.deps.host,
        &ctx.mode_id,
        &ctx.permission_rules,
        ctx.permission_mode,
    )
    .offered_specs()
    .to_vec();
    let vision_tool_registered = offered_tools.iter().any(|spec| spec.name.as_str() == "vision");

    let subagent_status_renderer = AskSubagentStatusRenderer::new(ctx);
    let subagent_status_renderer = ctx
        .live_permission_worker
        .is_some()
        .then_some(&subagent_status_renderer as &dyn trogonai_harness_types::SubagentStatusRenderer);

    let seams = TurnRunSeams {
        capabilities: ctx.capability_resolver.as_ref(),
        surface: ctx,
        parent: Some(ctx),
        providers: ctx,
        credential: TurnCredential {
            active: credential.into(),
            source: ctx.credential_source,
            account_id: ctx.account_id.as_ref(),
            bound_host_provider: None,
            refresher: Some(ctx),
        },
        accounting: &mut accounting,
        checkpoints: Some(ctx),
        failed_prompt_restorer: Some(ctx),
        session_writer: Some(ctx),
        advisor: None,
        clock: ctx.clock.as_ref(),
        timer: ctx.timer.as_ref(),
        text: ctx,
        notices: ctx,
        errors: ctx,
        statuses: ctx,
        rows: ctx,
        describer: ctx,
        registry: &ctx.deps.tool_registry,
        diff_markers: &diff_markers,
        progress: None,
        semantic: semantic.as_deref(),
        usage: Some(ctx),
        session_spent: Some(ctx.tokens_spent()),
        parent_budget: None,
        rejected: Some(ctx),
        failed: Some(ctx),
        full_detail: Some(ctx),
        inner_usage: Some(ctx),
        activity: None,
        preparation: OutputPreparation {
            store_available: false,
            limit: OutputLimit {
                max_bytes: ctx.max_tool_result_bytes,
            },
        },
        closing: ctx,
        lifecycle,
        tools: world.tool_seams,
        tracer: ctx.tracer.as_ref(),
        context: TraceContext::default(),
        steering: None,
        subagent_status_renderer,
        model_call: None,
        adoptions: None,
        history_recovery: None,
    };
    let turn_run = TurnRun {
        config: &config,
        job: &queued,
        context_enabled: ctx.context_enabled,
        images: &images,
        vision_tool_registered,
        offered_tools,
    };

    let result = run_prompt(seams, turn_run).await;
    if let Err(error) = ctx.persist_tool_usage().await {
        trogonai_harness_host::trace_log!(ctx.tracer, "agent", "tool model usage not recorded: {error}");
    }
    result.map_err(|error| ProcessQueuedPromptError {
        message: error.to_string(),
    })
}

#[cfg(test)]
mod tests;
