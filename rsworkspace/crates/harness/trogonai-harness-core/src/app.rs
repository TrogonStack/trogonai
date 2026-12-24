//! Concrete interactive application state.
//!
//! The composition owns terminal mode and input state while platform access is
//! injected through `trogonai-harness-host`. Native and WebAssembly entries can therefore
//! drive the same application without pulling a platform crate into core.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::app_input_runtime::{ResumeFailureCause, classify_resume_failure};
use crate::app_mcp_menu_runtime::McpConfirmationKey;
pub use crate::constants::{
    ACTIVE_POLL_TIMEOUT, FOOTER_ROWS, INPUT_ESCAPE_TIMEOUT, MAX_PROMPT_HISTORY, MAX_TRANSCRIPT_BYTES,
    WASM_SKILL_ROOT_POLICY,
};
use crate::constants::{CTRL_U_BYTE, TMUX_ENV};
use crate::file_picker_frame::{FilePickerFrame, FilePickerStatus};
use crate::input_full_transcript_runtime::{FullTranscriptRuntime, FullTranscriptRuntimeHandler};
use trogonai_harness_agent::builtin_prompt;
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::prompt_queue::{QueueReviewDraft, QueuedPrompt, SkillBinding, SkillDisplaySpan};
use trogonai_harness_agent::question_prompt::Action as QuestionAction;
use trogonai_harness_agent::run_command_tool::WorkspaceExecutor;
use trogonai_harness_agent::terminal_input::{
    DecodedTerminalAction, RawTerminalInput, TerminalInputEvent, TerminalInputIngress,
};
use trogonai_harness_agent::tool_contracts::{
    LivePermissionRevalidation, LiveToolAuthority, ToolCallValidationResult, ToolExecutionRequest, ToolExecutionResult,
};
use trogonai_harness_agent::turn_context::HostWorkspace;
use trogonai_harness_agent::turn_execution::TurnExecutionError;
use trogonai_harness_auth::Choice as AuthChoice;
use trogonai_harness_background::notification::{Cue, Notification, NotificationProvider, Preferences};
use trogonai_harness_commands::{SLASH_REGISTRY, SlashRegistry};
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_contracts::{
    AttentionKind, DuplicateHandlerName, PermissionMode, Scope, SessionGrant, StreamProvider,
};
use trogonai_harness_gateway::{Cancelled, Capabilities, CreditsSource};
use trogonai_harness_host::profile::{Capability, RuntimeProfile};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError};
use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalMode, TerminalModeError};
use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow, TerminalWindowError};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clipboard, Environment, SecretStore, TerminalTitle, UrlOpener, trace_log};
use trogonai_harness_images::{
    ImageIdCounter, NoSnapshots, SnapshotDiscarder, discard_unreferenced_snapshots, match_image_placeholder,
};
use trogonai_harness_input::{
    Action as InputAction, BracketedPaste, DeletionKind, Destination, Direction as HistoryDirection, Editor, Gestures,
    InputLimits, ModelPickerStage, MoveIntent, MoveKind, Owner, PastedBlocks, PickerPolicy, Press, PromptHistory,
    Recall, Recalling, Settlement, ShortcutAction, TerminalDecodeContext, WriteOutcome,
};
use trogonai_harness_interaction::app_session_runtime::ResumeHandoff;
use trogonai_harness_interaction::app_session_runtime::{PreferenceCommitResult, SessionPreferencePatch};
use trogonai_harness_interaction::input_completion_runtime::{CompletionRuntime, CompletionSurface};
use trogonai_harness_interaction::input_submit_runtime::{
    CredentialPreflight, PausedQueueSubmission, PromptAdmission, SlashPicker, SubmitInput, SubmitRuntime,
    SubmitRuntimeHandler,
};
use trogonai_harness_mcp::command_provider::Provider as McpCommandProvider;
use trogonai_harness_mcp::runtime::DefinitionSnapshot;
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_render::facade::{INPUT_PREFIX, RESET_STYLE, RenderTheme, format_resume_handoff, welcome_message};
use trogonai_harness_render::full_transcript_screen::FullDiffResolver;
use trogonai_harness_render::resume_projection::ResumeProjection;
use trogonai_harness_render::terminal::normal_exit_restore_sequence;
use trogonai_harness_render::transcript_blocks::RawEntryClass;
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_session::SessionListScope;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::resume::WritableResumeError;
use trogonai_harness_skills::Provider as SkillsCommandProvider;
use trogonai_harness_text::diff::{DiffEntryPayload, FormatStyles, format_persisted_change_payload};
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_tooling::command_output::Stream as CommandOutputStream;
use trogonai_harness_tooling::{
    DevboxProvider, HookRuntimeView, PermissionStateAction, PreparedFileMutationCall,
    command_admission::PermissionOutcome,
};
use trogonai_harness_tui::assistant_pacer::TickCallbacks as PacerTickCallbacks;
use trogonai_harness_tui::cursor_probe::{FeedResult as CursorFeedResult, PollResult as CursorPollResult, Protocol};
use trogonai_harness_tui::event_loop::{EventLoop, EventLoopCallbacks, ExitCause};
use trogonai_harness_tui::input_runtime::{
    DeferredTerminalInputSource, InputRuntime as TerminalInputRuntime, TerminalInputOwner, terminal_input_owner,
};
use trogonai_harness_tui::resize_runtime::ResizeApprovalInterlock;
use trogonai_harness_tui::shell_runtime::{
    enable_theme_notifications, request_resize_cursor_position, request_theme_background, request_theme_color_scheme,
    request_theme_response_fence,
};
use trogonai_harness_tui::theme_monitor::{FeedResult as ThemeFeedResult, QueryRequest};
use trogonai_harness_types::question::QuestionAnswer;
use trogonai_harness_types::{
    Channel, CommittedFilePresentation, CredentialSource, FinishedPrompt, HistoryTurn, ImageAttachment, ImageId,
    ImageToken, McpToolBinding, MenuStep, Message, ModelId, NoticeTone, PersistedToolResult, ProviderId,
    SemanticNotice, Span, ToolActivityKind, ToolCall, ToolLifecycleId, ToolName, ToolOutcomeKind, TurnId, UnixMillis,
    UserTurn, Window,
};
use trogonai_harness_upgrade::{ApplyOutcome, AutoUpgrade, CurrentBuild, RelaunchRequest, UpgradeReadiness};
use trogonai_harness_workspace::runtime::WorkspaceRuntime;
use trogonai_harness_workspace::{
    AccessScope, CandidateKind, FileCompletion, IndexState, WorkspaceAccess, WorkspaceRoot,
};

/// Process-wide handoff between the native resize signal and application input.
pub static RESIZE_INTERLOCK: LazyLock<ResizeApprovalInterlock> = LazyLock::new(ResizeApprovalInterlock::default);

/// Failure from concrete interactive application composition.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Terminal input failed.
    #[error(transparent)]
    Input(#[from] TerminalInputError),
    /// Terminal mode setup or restoration failed.
    #[error(transparent)]
    Mode(#[from] TerminalModeError),
    /// Terminal output failed.
    #[error(transparent)]
    Output(#[from] TerminalOutputError),
    /// Terminal dimensions could not be read.
    #[error(transparent)]
    Window(#[from] TerminalWindowError),
    /// The terminal has too few rows for the footer.
    #[error("the terminal has fewer than five rows")]
    TerminalTooSmallError,
    /// An injected application runtime operation failed.
    #[error("application runtime failed: {0}")]
    Runtime(String),
    /// A requested session resume did not open a session.
    #[error(transparent)]
    Resume(#[from] SessionResumeError),
}

/// Why a requested session resume did not open a session.
///
/// A launch that asked to go back to a session and found none saved ends in a fresh session
/// without comment; a session that exists but was refused is something the person must be told.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionResumeError {
    /// The project has no session to go back to, so a fresh one is the ordinary answer.
    #[error("{0}")]
    NothingSaved(String),
    /// A session was requested and could not be opened.
    #[error("{0}")]
    Failed(String),
    /// A session was requested and refused for a reason the session picker can name.
    #[error("{message}")]
    Refused {
        /// Why the session was refused.
        cause: ResumeFailureCause,
        /// What the refusal said.
        message: String,
    },
}

impl SessionResumeError {
    /// Whether the resume found no saved session at all, as opposed to being refused.
    #[must_use]
    pub const fn is_nothing_saved(&self) -> bool {
        matches!(self, Self::NothingSaved(_))
    }

    /// Why the resume failed, in the categories the session picker names.
    #[must_use]
    pub const fn failure_cause(&self) -> ResumeFailureCause {
        match self {
            Self::Refused { cause, .. } => *cause,
            Self::NothingSaved(_) | Self::Failed(_) => ResumeFailureCause::Other,
        }
    }
}

impl From<String> for SessionResumeError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<WritableResumeError> for SessionResumeError {
    fn from(error: WritableResumeError) -> Self {
        let message = error.to_string();
        let cause = match error {
            WritableResumeError::NoSavedSessions => return Self::NothingSaved(message),
            WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Lock(
                trogonai_harness_session::log::SessionLockError::Busy,
            ))
            | WritableResumeError::Barrier(trogonai_harness_session::log::SessionLockError::Busy) => {
                ResumeFailureCause::SessionBusy
            }
            WritableResumeError::AuthorityBoundaryUnavailable => ResumeFailureCause::AuthorityBoundaryUnavailable,
            WritableResumeError::CommitBoundaryUnavailable => ResumeFailureCause::CommitBoundaryUnavailable,
            _ => return Self::Failed(message),
        };
        Self::Refused { cause, message }
    }
}

/// An owned reference to one published MCP runtime generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpRuntimeToken {
    /// The published generation.
    pub generation: u64,
}

/// Returns the unavailable MCP runtime used by hosted terminal profiles.
#[must_use]
pub const fn load_no_mcp_runtime() -> Option<McpRuntimeToken> {
    None
}

/// Which portion of an MCP runtime a caller may observe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpAccess {
    /// The application itself may use the complete runtime.
    Unrestricted,
    /// A child receives only its captured authority projection.
    Scoped,
    /// MCP access is unavailable to this caller.
    Disabled,
}

/// A stable snapshot of the permission rules used for one projection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionPolicySnapshot {
    /// Monotonic generation of the captured policy.
    pub generation: u64,
}

/// MCP tools and models visible at one instant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpModelCatalog {
    /// Model identifiers contributed by MCP servers.
    pub model_ids: Vec<ModelId>,
    /// Tool names admitted by the captured permission policy.
    pub tool_names: Vec<String>,
}

/// Result of validating one dynamic tool invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpValidation {
    /// Canonical arguments retained for execution.
    pub arguments_json: String,
}

/// Result returned by one MCP tool invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCallResult {
    /// Model-facing result text.
    pub content: String,
}

/// Dynamic tools matching a search query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpSearchResult {
    /// Matching tool names in runtime order.
    pub tool_names: Vec<String>,
}

/// A tool schema selected from the MCP catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolSchema {
    /// JSON schema sent to the provider.
    pub schema_json: String,
}

/// One child-scoped view of MCP servers and tools.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpAccessView {
    /// Tool names visible to the child.
    pub tool_names: Vec<String>,
}

/// The complete tool projection sent to a gateway.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatewayToolProjection {
    /// Advertised tool names in provider order.
    pub tool_names: Vec<String>,
    /// Tool-contributed prompt guidance.
    pub guidance: String,
}

/// Authority captured when one subagent child is admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentAdmission {
    /// Session that owns the child.
    pub owner_id: String,
    /// Parent session that admitted the child.
    pub parent_id: String,
}

/// Tool context projected for one admitted child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentToolContext {
    /// Permission generation captured at admission.
    pub permission_generation: u64,
}

/// Result of running one child turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentRunOutcome {
    /// The child completed its queued work.
    Completed,
    /// The child stopped after cancellation.
    Cancelled,
}

/// Completion published by a background MCP reload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpReloadCompletion {
    /// A runtime generation was published.
    Published(Option<u64>),
    /// The previous runtime was retained.
    RetainedRequiredFailure(String),
    /// Unchanged authorities survived while some replacement work failed.
    PublishedWithFailure {
        /// The retained runtime identity, absent when no servers remain.
        generation: Option<u64>,
        /// Why part of the requested configuration is unavailable.
        error: String,
    },
}

/// Completion published by a background MCP authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpAuthenticationCompletion {
    /// The server authenticated.
    Authenticated {
        /// The server that was authenticated.
        server_name: String,
    },
    /// The authorization server answered under a different issuer than expected.
    IssuerMismatch {
        /// The server that was being authenticated.
        server_name: String,
        /// The expected and returned issuers.
        mismatch: trogonai_harness_mcp::auth::IssuerMismatch,
    },
    /// The attempt failed for some other reason.
    Failed {
        /// The server that was being authenticated.
        server_name: String,
        /// Why it failed.
        error: String,
    },
}

/// Tool family selected for the current host profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSetSelection {
    /// Native builds advertise the complete built-in tool set.
    Full,
    /// Hosted builds with workspace capabilities advertise browser-workspace tools.
    BrowserWorkspace,
    /// Hosted builds without workspace capabilities advertise browser-only tools.
    Browser,
}

pub use trogonai_harness_interaction::app_provider_set::PermissionReviewerProvider;

/// Inputs shared by the ordinary interactive permission ladder.
pub struct ToolPermissionRequest<'a> {
    /// Call being judged.
    pub call: &'a ToolCall,
    /// Turn context supplied to the automatic reviewer.
    pub review_turn: ReviewTurnContext<'a>,
    /// Permission mode captured for this call.
    pub permission_mode: PermissionMode,
    /// Grants accumulated during the current turn.
    pub local_grants: &'a [SessionGrant],
    /// Child authority to re-read, when this is a child call.
    pub live_authority: Option<&'a LiveToolAuthority>,
    /// Previously held decision to revalidate.
    pub revalidation: Option<&'a LivePermissionRevalidation<'a>>,
    /// Dynamic tools selected for this model step.
    pub advertised_dynamic_tool_names: &'a [String],
}

/// Inputs for permission-checking a file mutation prepared exactly once.
pub struct PreparedFileMutationPermissionRequest<'a> {
    /// Call being judged.
    pub call: &'a ToolCall,
    /// Prepared mutation whose identity and freshness must be preserved.
    pub prepared: &'a PreparedFileMutationCall,
    /// Storage retaining the exact file image this admission reads.
    pub held: &'a trogonai_harness_tooling::HeldChange,
    /// Turn context supplied to the automatic reviewer.
    pub review_turn: ReviewTurnContext<'a>,
    /// Permission mode captured for this call.
    pub permission_mode: PermissionMode,
    /// Grants accumulated during the current turn.
    pub local_grants: &'a [SessionGrant],
    /// Child authority to re-read, when this is a child call.
    pub live_authority: Option<&'a LiveToolAuthority>,
    /// Dynamic tools selected for this model step.
    pub advertised_dynamic_tool_names: &'a [String],
}

/// Resume selection carried from an interactive launch into application construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchResumeTarget {
    /// Open the session picker.
    Pick,
    /// Resume the most recently written session.
    Last,
    /// Resume the named session id.
    Id(String),
}

/// Launch modifiers that must reach application construction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppliedInteractiveLaunch {
    /// Session the launch asked to resume, when any.
    pub requested_resume: Option<LaunchResumeTarget>,
    /// Whether this process is the post-upgrade relaunch.
    pub upgrade_relaunch: bool,
    /// Whether session recording was requested.
    pub record_requested: bool,
    /// Extra workspace directories from `--add-dir`.
    pub additional_directories: Vec<std::path::PathBuf>,
    /// Whether saved directories should be ignored.
    pub saved_directories_suppressed: bool,
    /// Whether a provider was named for this run, which a resumed session's
    /// own provider must not override.
    ///
    /// Read where the run starts. A launch handed on as a document does not
    /// carry it: the host it is handed to resolves its own provider.
    pub provider_named: bool,
}

/// A paste whose image paths became attachments.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PastedImages {
    /// The pasted text with a placeholder where each image path was.
    pub text: String,
    /// The images the placeholders stand for.
    pub images: Vec<ImageAttachment>,
}

/// What a slash command left for the draft it ran against.
///
/// Empty for every command that does not touch the draft, which is almost all
/// of them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommandAttachment {
    /// Text to put in the draft in place of the command that was submitted.
    pub composer_text: String,
    /// Images the command attached, now the application's to carry.
    pub images: Vec<ImageAttachment>,
}

impl CommandAttachment {
    /// Whether the command left the draft alone.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.composer_text.is_empty() && self.images.is_empty()
    }
}

/// What pressing Enter on the open model menu did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelMenuAcceptance {
    /// The chosen model now runs the session.
    Applied,
    /// The answer was taken and the next question about the model is showing.
    Advanced,
    /// No row could be chosen yet, so the menu stays open.
    NothingSelected,
}

#[async_trait::async_trait(?Send)]
/// Runtime composition owned below the concrete application.
///
/// The lower app runtimes already own authentication, session persistence, command routing,
/// frame flushing, and external-work coordination.
pub trait AppRuntimeComposition {
    /// Installs the frozen handlers used by interactive turn execution.
    fn install_lifecycle_view(&self, _view: HookRuntimeView) {}
    /// Returns the scope attributed to interactive lifecycle checkpoints.
    fn lifecycle_scope(&self) -> Scope {
        Scope::interactive("")
    }
    /// Restores host-owned model and permission preferences during startup.
    fn restore_host_config(&self) -> Result<(), String> {
        Ok(())
    }
    /// Returns the permission mode resolved before application construction.
    fn initial_permission_mode(&self) -> PermissionMode {
        PermissionMode::default()
    }
    /// Persists a model after the application accepted it.
    fn persist_accepted_model(&self, _model: &ModelId) -> Result<(), String> {
        Ok(())
    }
    /// Persists a permission mode after the application accepted it.
    fn persist_accepted_permission_mode(&self, _mode: PermissionMode) -> Result<(), String> {
        Ok(())
    }
    /// Rebinds session-owned services after the application reaches its final address.
    fn rebind_after_init(&self) {}
    /// Starts the prompt worker that drains the composed [`trogonai_harness_agent::worker_runtime::WorkerRuntime`].
    ///
    /// # Errors
    ///
    /// Returns a host-visible failure when the worker cannot be started.
    fn start_worker_loop(&self) -> Result<(), String> {
        Ok(())
    }
    /// Cancels the turn currently running on the worker thread.
    fn cancel_active_turn(&self) {}
    /// Whether the worker is processing an admitted turn.
    fn has_active_turn(&self) -> bool {
        false
    }
    /// Cancels a pending submission from Ctrl-C. Returns whether anything was cancelled.
    fn cancel_pending_submission_from_ctrl_c(&self) -> bool {
        false
    }
    /// Applies a parsed interactive launch to composed startup state.
    ///
    /// # Errors
    ///
    /// Returns a host-visible failure when launch modifiers cannot be applied.
    fn apply_launch(&self, _launch: &AppliedInteractiveLaunch) -> Result<(), String> {
        Ok(())
    }
    /// Starts the host-owned background upgrade task.
    fn start_auto_upgrade(&self, _upgrade: Arc<AutoUpgrade>, _build: CurrentBuild<'_>) {}
    /// Applies an installed upgrade shortcut.
    async fn apply_ready_upgrade_shortcut(&self, _readiness: UpgradeReadiness) -> Result<ApplyOutcome, String> {
        Ok(ApplyOutcome::NotReady)
    }
    /// Cancels a pending upgrade confirmation without consuming editor input.
    fn cancel_upgrade_confirmation(&self) -> Result<(), String> {
        Ok(())
    }
    /// Settles persistence at a resumable boundary before an upgrade.
    async fn prepare_resume_handoff_for_upgrade(&self) -> Result<(), String> {
        Ok(())
    }
    /// Marks shutdown as requiring an upgrade resume handoff.
    fn request_resume_handoff_for_upgrade(&self) {}
    /// Tears down composed state and optionally returns a validated handoff.
    fn shutdown(&self, _capture_resume_handoff: bool) -> Option<ResumeHandoff> {
        None
    }
    /// Runs one external interactive command.
    async fn run_external_interactive(&self, _argv: &[String]) -> Result<(), String> {
        Ok(())
    }
    /// Flushes the requested frame before blocking work.
    ///
    /// `ctrl_c_pending`, `esc_clear_armed`, and `esc_interrupt_armed` carry the
    /// caller's armed-gesture state (`App::gestures`) across the provider
    /// boundary, since the render context is built on the provider side with
    /// no access to `App` itself.
    fn flush_requested_frame(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<(), String> {
        let _ = (ctrl_c_pending, esc_clear_armed, esc_interrupt_armed);
        Ok(())
    }
    /// Returns the actual outcome when the render provider can report it.
    ///
    /// Legacy providers retain their unit-success behavior. Render providers
    /// override this method to distinguish skipped and restored attempts.
    fn flush_requested_frame_with_outcome(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<crate::app_render_runtime::FrameFlush, String> {
        self.flush_requested_frame(ctrl_c_pending, esc_clear_armed, esc_interrupt_armed)?;
        Ok(crate::app_render_runtime::FrameFlush::Committed)
    }
    /// Initializes retained terminal-frame ownership.
    ///
    /// Returns `true` when the runtime owns welcome and composer painting.
    fn initialize_frame_rendering(&self, _rows: u16, _cols: u16, _version: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// Updates the composer projection and requests its next retained frame.
    ///
    /// Returns `true` when the runtime owns composer painting.
    fn update_frame_composer(&self, _text: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// Updates the composer text and its byte cursor together.
    fn update_frame_composer_at(&self, text: &str, _cursor: usize) -> Result<bool, String> {
        self.update_frame_composer(text)
    }
    /// Updates the composer text, byte cursor, and visible selection together.
    fn update_frame_composer_state(&self, text: &str, cursor: usize, _selection: Option<Span>) -> Result<bool, String> {
        self.update_frame_composer_at(text, cursor)
    }
    /// Whether the runtime displays editor cursor and selection changes.
    fn supports_composer_editing(&self) -> bool {
        false
    }
    /// The workspace behind `@` file completion, when the runtime keeps one.
    fn file_workspace(&self) -> Option<std::sync::MutexGuard<'_, WorkspaceRuntime>> {
        None
    }
    /// Shows, or with `None` hides, the `@` file picker in the next frame.
    fn update_frame_file_picker(&self, _picker: Option<FilePickerFrame>) -> Result<bool, String> {
        Ok(false)
    }
    /// Rows the last committed frame painted for the file picker.
    fn painted_file_picker_rows(&self) -> Option<u16> {
        None
    }
    /// Admits one prompt, and the images attached to it, through pending or
    /// immediate worker submission.
    fn admit_submitted_text_prompt(&self, _prompt: &str, _images: &[ImageAttachment]) -> Result<bool, String> {
        Err("native text prompt submission is unsupported".to_owned())
    }
    /// Admission may still reject a prepared prompt, so durable history waits
    /// for the commit boundary.
    fn record_accepted_prompt(&self, _prompt: &str) {}
    /// Advances a pending prompt after its transcript frame commits.
    fn note_submitted_prompt_frame_committed(&self) {}
    /// Finalizes pending prompt facts before worker execution.
    fn collect_pending_submission_facts(&self) {}
    /// Suspends the process through the host's job-control path.
    async fn suspend_to_job_control(&self) -> Result<(), String> {
        Ok(())
    }
    /// Ensures the next prompt has a credential.
    async fn ensure_prompt_credential(&self) -> Result<bool, String> {
        Ok(true)
    }
    /// Opens the credential setup surface.
    async fn open_setup_hub(&self) -> Result<(), String> {
        Ok(())
    }
    /// Runs the login command.
    async fn run_login_command(&self) -> Result<(), String> {
        Ok(())
    }
    /// Runs the logout command.
    async fn run_logout_command(&self) -> Result<(), String> {
        Ok(())
    }
    /// Applies one credential-picker choice.
    async fn apply_auth_picker_choice(&self, _choice: AuthChoice) -> Result<(), String> {
        Ok(())
    }
    /// Selects one credential source.
    async fn select_credential_source(&self, _source: CredentialSource) -> Result<bool, String> {
        Ok(false)
    }
    /// Whether fast mode is bound to the active model selection.
    fn fast_mode_model_bound(&self) -> bool {
        false
    }
    /// Returns one provider catalog label for `provider`.
    fn provider_catalog(&self, _provider: ProviderId) -> Option<String> {
        None
    }
    /// Resolves the display target for one tool action.
    fn resolve_tool_action_display_target(&self, call: &ToolCall, file_display_path: Option<&str>) -> Option<String> {
        crate::app_main_composition::resolve_tool_action_display_target(call, file_display_path)
    }
    /// Advances the cooperative transport and worker surfaces once.
    async fn cooperative_transport_pulse(&self) -> Result<(), String> {
        Ok(())
    }
    /// Processes the next cooperative prompt.
    async fn process_next_cooperative_prompt(&self) -> Result<(), String> {
        Ok(())
    }
    /// Routes one slash command.
    async fn handle_command(&self, _command: &str) -> Result<(), String> {
        Ok(())
    }
    /// Takes what the last command attached to the draft.
    ///
    /// A command like `/image` runs under the runtime but writes into the
    /// draft, which the application owns. The runtime writes down what it
    /// attached and the application collects it here, so the two do not each
    /// keep a draft that can disagree with the other.
    fn take_command_attachment(&self) -> CommandAttachment {
        CommandAttachment::default()
    }
    /// Turns the image paths in pasted text into attachments.
    ///
    /// Answers `None` when the paste names no image that could be attached, so
    /// the text goes into the draft as it came.
    async fn attach_pasted_image_paths(&self, _text: &str) -> Result<Option<PastedImages>, String> {
        Ok(None)
    }
    /// Captures one image in session persistence before submission.
    async fn capture_image_attachment(&self, _attachment: &mut ImageAttachment) -> Result<(), String> {
        Ok(())
    }
    /// Whether the active session already contains a conversation turn.
    fn has_prior_session_turns(&self) -> bool {
        false
    }
    /// Refreshes context and snapshots one prompt into the worker queue.
    async fn snapshot_and_queue_prompt(
        &self,
        _prompt: &str,
        _skill_spans: &[SkillDisplaySpan],
        _review_draft: Option<&QueueReviewDraft>,
        _recovery_checkpoint: Option<&RecoveryCheckpoint>,
    ) -> Result<bool, String> {
        Ok(false)
    }
    /// Synchronizes worker presentation after a prompt enters the queue.
    fn sync_worker_after_prompt_queue(&self) {}
    /// Writes one user prompt card through the transcript runtime.
    fn write_user_prompt_card(
        &self,
        _user: &UserTurn,
        _has_prior_turns: bool,
        _skill_spans: &[SkillDisplaySpan],
    ) -> Result<(), String> {
        Ok(())
    }
    /// Cancels the active stream and resets command-output presentation.
    fn stop_stream(&self) {}
    /// Clears the current session while carrying background work forward.
    async fn clear_session(&self) -> Result<(), String> {
        Ok(())
    }
    /// Starts a fresh session while carrying background work forward.
    async fn new_session(&self) -> Result<(), String> {
        Ok(())
    }
    /// Starts a fresh session after stopping and forgetting background work.
    async fn reset_session(&self) -> Result<(), String> {
        Ok(())
    }
    /// Tears down live state before a selected session is installed.
    async fn prepare_live_session_resume(&self, _options: &SessionLogOptions) -> Result<(), String> {
        Ok(())
    }
    /// Hydrates and presents a session after its writable is installed.
    async fn finish_live_session_resume(&self) -> Result<(), String> {
        Ok(())
    }
    /// Starts reconciliation for a session selected during startup.
    fn start_resumed_session_warmup(&self) {}
    /// Resumes the session the launch or the picker selected.
    ///
    /// `Ok(false)` means nothing was requested; a request that could not be honoured is an error,
    /// and [`SessionResumeError::NothingSaved`] is the one a caller may treat as ordinary.
    async fn resume_selected_session(&self) -> Result<bool, SessionResumeError> {
        Ok(false)
    }
    /// Starts resuming the session chosen in the session picker.
    ///
    /// `None` means the session opens in the background and
    /// [`Self::take_session_menu_choice`] hands back how it went; the default opens it in place.
    fn start_session_menu_choice(&self) -> Option<Result<bool, SessionResumeError>> {
        Some(futures_executor::block_on(self.resume_selected_session()))
    }
    /// Takes how a session-picker choice opening in the background went, once it has.
    fn take_session_menu_choice(&self) -> Option<Result<bool, SessionResumeError>> {
        None
    }
    /// Loads another page into the session picker.
    async fn load_more_session_picker(&self) -> Result<bool, String> {
        Ok(false)
    }
    /// Opens the footer session-resume menu for a scope and query.
    async fn open_session_menu(&self, _scope: SessionListScope, _query: &str) -> Result<(), String> {
        Err("session menu is unavailable".to_owned())
    }
    /// Re-lists the open footer session-resume menu for the composer's text.
    fn search_session_menu(&self, _query: &str) -> Result<(), String> {
        Ok(())
    }
    /// Moves the footer session-resume menu's selection.
    fn move_session_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer session-resume menu.
    fn close_session_menu(&self) {}
    /// Whether the footer session-resume menu owns the footer.
    fn session_menu_active(&self) -> bool {
        false
    }
    /// Shows beside the chosen session why it could not be resumed.
    fn refuse_session_menu_choice(&self, _failure: trogonai_harness_session::ResumeFailure) {}
    /// Opens the footer settings menu for a query.
    fn open_settings_menu(&self, _query: &str) -> Result<(), String> {
        Err("settings menu is unavailable".to_owned())
    }
    /// Moves the footer settings menu's selection.
    fn move_settings_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer settings menu.
    fn close_settings_menu(&self) {}
    /// Opens the footer statusline menu.
    fn open_statusline_menu(&self) -> Result<(), String> {
        Err("statusline menu is unavailable".to_owned())
    }
    /// Moves the footer statusline menu's selection.
    fn move_statusline_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer statusline menu.
    fn close_statusline_menu(&self) {}
    /// Opens the footer workspace menu.
    fn open_workspace_menu(&self) -> Result<(), String> {
        Err("workspace menu is unavailable".to_owned())
    }
    /// Moves the footer workspace menu's selection.
    fn move_workspace_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer workspace menu.
    fn close_workspace_menu(&self) {}
    /// Opens the footer MCP menu.
    fn open_mcp_menu(&self) -> Result<(), String> {
        Err("mcp menu is unavailable".to_owned())
    }
    /// Moves the footer MCP menu's selection.
    fn move_mcp_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer MCP menu.
    fn close_mcp_menu(&self) {}
    /// Whether the footer MCP menu is currently open.
    fn mcp_menu_active(&self) -> bool {
        false
    }
    /// Shows the footer MCP menu's next or previous section, loading it.
    async fn cycle_mcp_menu_section(&self, _step: MenuStep) -> Result<(), String> {
        Ok(())
    }
    /// Acts on the footer MCP menu's selected row.
    async fn submit_mcp_menu(&self) -> Result<(), String> {
        Ok(())
    }
    /// Opens a confirmation for an available destructive server action.
    fn request_mcp_menu_confirmation(&self, _action: trogonai_harness_mcp::menu_state::Action) {}

    /// Lets an open MCP menu question take `key`. Returns whether the
    /// question consumed it, so the key does not also move through the menu.
    fn answer_mcp_menu_confirmation(&self, _key: McpConfirmationKey) -> bool {
        false
    }
    /// Steps the footer MCP menu back one screen, closing it from its list.
    fn back_mcp_menu(&self) {
        self.close_mcp_menu();
    }
    /// The open MCP preview's exact text, claimed for the composer.
    fn take_mcp_menu_insert(&self) -> Option<String> {
        None
    }
    /// Opens the footer `/help` menu.
    fn open_help_menu(&self) -> Result<(), String> {
        Err("help menu is unavailable".to_owned())
    }
    /// Moves the footer `/help` menu's selection.
    fn move_help_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer `/help` menu.
    fn close_help_menu(&self) {}
    /// Opens the footer skills menu.
    fn open_skills_menu(&self) -> Result<(), String> {
        Err("skills menu is unavailable".to_owned())
    }
    /// Moves the footer skills menu's selection.
    fn move_skills_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Closes the footer skills menu.
    fn close_skills_menu(&self) {}
    /// Opens the footer skills menu with a query already seeded, for a
    /// `$`-mention typed in the composer.
    fn open_skills_menu_with_query(&self, _target: Span, _query: &str) -> Result<(), String> {
        Err("skills menu is unavailable".to_owned())
    }
    /// Whether the footer skills menu has visible choices that still own completion.
    fn skills_menu_active(&self) -> bool {
        false
    }
    /// The visible skill selection that currently owns mention completion.
    fn skills_menu_completion(&self) -> Option<trogonai_harness_skills::menu::MentionCompletion> {
        None
    }
    /// Opens the footer's model-catalog menu (Ctrl-P).
    fn open_model_menu(&self) -> Result<(), String> {
        Err("model menu is unavailable".to_owned())
    }
    /// Closes the footer's model-catalog menu.
    fn close_model_menu(&self) -> Result<(), String> {
        Err("model menu is unavailable".to_owned())
    }
    /// Whether the current-model effort picker owns input.
    fn effort_menu_active(&self) -> bool {
        false
    }

    /// Whether the effort picker is attached to a command draft.
    fn effort_menu_inline(&self) -> bool {
        false
    }

    /// Highlighted current-model level, used by completion and preview.
    fn highlighted_effort(&self) -> Option<trogonai_harness_types::ReasoningEffort> {
        None
    }

    /// Opens completion using only the current model's capability evidence.
    async fn open_effort_completion(&self, _query: &str) -> Result<(), String> {
        Ok(())
    }

    /// Whether the model or effort picker owns input.
    fn model_menu_active(&self) -> bool {
        false
    }
    /// The model menu's filter text.
    fn model_menu_query(&self) -> String {
        String::new()
    }
    /// Replaces the model menu's filter text.
    fn set_model_menu_query(&self, _query: &str) -> Result<(), String> {
        Err("model menu is unavailable".to_owned())
    }
    /// Moves the model menu's highlight.
    fn move_model_menu(&self, _step: MenuStep) -> bool {
        false
    }
    /// Which question the model menu is asking.
    fn model_menu_stage(&self) -> ModelPickerStage {
        ModelPickerStage::Model
    }
    /// Returns the model menu to its previous question, reporting whether
    /// there was one.
    fn step_back_model_menu(&self) -> bool {
        false
    }
    /// Takes the highlighted answer to the model menu's current question.
    ///
    /// A model offering reasoning effort or fast mode asks for those next,
    /// and nothing is applied until the last answer; then the model, effort
    /// and speed change together.
    async fn accept_model_menu(&self) -> Result<ModelMenuAcceptance, String> {
        Err("model menu is unavailable".to_owned())
    }
    /// Opens the footer usage dashboard with the sign-in's cached numbers,
    /// fetching whatever is stale.
    fn open_usage_menu(&self) {}
    /// Closes the footer usage dashboard.
    fn close_usage_menu(&self) {}
    /// Whether the footer usage dashboard is open.
    fn usage_menu_active(&self) -> bool {
        false
    }
    /// Lists the next or previous period in the usage model table; never
    /// fetches.
    fn cycle_usage_menu_period(&self, _step: MenuStep) {}
    /// Moves the usage dashboard's selected model, or scrolls a list that
    /// has no selection.
    fn move_usage_menu(&self, _step: MenuStep) {}
    /// Opens the selected model's detail screen.
    fn open_usage_menu_detail(&self) {}
    /// Steps back from a detail screen, closing the dashboard from its
    /// tables.
    fn back_usage_menu(&self) {
        self.close_usage_menu();
    }
    /// Fetches the usage dashboard's numbers unless a fetch is running.
    fn refresh_usage_menu(&self) {}
    /// Whether a read-only info panel such as `/status` owns the footer.
    fn info_panel_active(&self) -> bool {
        false
    }
    /// Scrolls the info panel by one line.
    fn scroll_info_panel(&self, _step: MenuStep) {}
    /// Whether a panel scroll still needs its own frame before more input.
    fn take_info_panel_frame_boundary(&self) -> bool {
        false
    }
    /// Dismisses the info panel.
    fn close_info_panel(&self) {}
    /// Whether the fork menu owns the footer.
    fn fork_menu_active(&self) -> bool {
        false
    }
    /// Moves the fork menu's selected prompt.
    fn move_fork_menu(&self, _step: MenuStep) {}
    /// Closes the fork menu without forking.
    fn close_fork_menu(&self) {}
    /// Forks before the selected prompt, switches to the fork, and returns
    /// that prompt so it can be edited and sent again.
    async fn accept_fork_menu(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Whether the credential picker owns the footer.
    fn auth_picker_active(&self) -> bool {
        false
    }
    /// Moves the credential picker's selected row.
    fn move_auth_picker(&self, _step: MenuStep) {}
    /// Steps the credential picker back, closing it from its first screen.
    fn back_auth_picker(&self) {}
    /// Applies the selected credential picker row.
    async fn accept_auth_picker(&self) -> Result<(), String> {
        Ok(())
    }
    /// Creates detached presentation state for one resume.
    fn begin_resume_projection(&self) -> Result<ResumeProjection, String> {
        Err("resume projection is unavailable".to_owned())
    }
    /// Publishes a completed detached resume projection.
    fn install_resume_projection(&self, _projection: ResumeProjection) -> Result<(), String> {
        Ok(())
    }
    /// Classifies a historical tool call for replay presentation.
    fn historical_tool_activity_kind(&self, _call: &ToolCall) -> ToolActivityKind {
        ToolActivityKind::Command
    }
    /// Persists the resume view after its frame is committed.
    fn persist_resume_view_after_frame(&self) {}
    /// Installs the runtime prepared during startup.
    fn install_initial_mcp_runtime(&self, _runtime: Option<McpRuntimeToken>) {}
    /// Acquires the currently published MCP runtime.
    fn acquire_mcp_runtime(&self) -> Option<McpRuntimeToken> {
        None
    }
    /// Snapshots MCP models and admitted tools.
    fn snapshot_mcp_model_catalog(
        &self,
        _policy: PermissionPolicySnapshot,
        _include_ask_deferred: bool,
    ) -> Result<McpModelCatalog, String> {
        Ok(McpModelCatalog::default())
    }
    /// Waits for required MCP servers to settle.
    async fn wait_for_required_mcp(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Begins a transactional MCP reload.
    async fn begin_mcp_reload(&self) -> Result<(), String> {
        Ok(())
    }
    /// Takes one completed MCP reload result.
    fn take_mcp_reload_completion(&self) -> Result<Option<McpReloadCompletion>, String> {
        Ok(None)
    }
    /// Takes one completed MCP authentication result.
    fn take_mcp_authentication_completion(&self) -> Result<Option<McpAuthenticationCompletion>, String> {
        Ok(None)
    }
    /// Starts deferred MCP discovery.
    fn start_mcp_discovery(&self) {}
    /// Whether the active runtime contains a tool visible through `access`.
    fn has_mcp_tool(&self, _name: &str, _access: McpAccess) -> bool {
        false
    }
    /// Validates one MCP tool call.
    fn validate_mcp_tool(
        &self,
        _name: &str,
        arguments_json: &str,
        _access: McpAccess,
    ) -> Result<McpValidation, String> {
        Ok(McpValidation {
            arguments_json: arguments_json.to_owned(),
        })
    }
    /// Calls one MCP tool.
    async fn call_mcp_tool(
        &self,
        _name: &str,
        _arguments_json: &str,
        _max_result_bytes: usize,
        _access: McpAccess,
    ) -> Result<Option<McpCallResult>, String> {
        Ok(None)
    }
    /// Searches dynamic tools under one permission snapshot.
    fn search_mcp_tools(
        &self,
        _query: &str,
        _limit: usize,
        _policy: PermissionPolicySnapshot,
        _access: McpAccess,
    ) -> Result<McpSearchResult, String> {
        Ok(McpSearchResult::default())
    }
    /// Reads one dynamic tool schema under one permission snapshot.
    fn mcp_tool_schema_json(
        &self,
        _name: &str,
        _policy: PermissionPolicySnapshot,
        _access: McpAccess,
    ) -> Result<Option<McpToolSchema>, String> {
        Ok(None)
    }
    /// Renders detailed MCP server health.
    fn list_mcp_servers_and_tools(&self) -> Result<String, String> {
        Ok(String::new())
    }
    /// Renders compact MCP server health.
    fn summarize_mcp_servers(&self) -> Result<String, String> {
        Ok(String::new())
    }
    /// Snapshots names admitted by the application's current policy.
    fn snapshot_mcp_tool_names(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Snapshots a child-scoped MCP access view.
    fn snapshot_mcp_access_view(
        &self,
        _owner_id: &str,
        _parent_id: &str,
        _policy: PermissionPolicySnapshot,
        _features_visible: bool,
    ) -> Result<Option<McpAccessView>, String> {
        Ok(None)
    }
    /// Copies one published MCP tool definition when the caller's binding may be stale.
    fn snapshot_mcp_definition(&self, _name: &str, _known: McpToolBinding) -> Result<DefinitionSnapshot, String> {
        Ok(DefinitionSnapshot::Unavailable)
    }
    /// Builds the built-in and dynamic gateway tool projection.
    fn snapshot_gateway_tool_projection(
        &self,
        _tool_set: ToolSetSelection,
        _permission_mode: PermissionMode,
        _policy: PermissionPolicySnapshot,
    ) -> Result<GatewayToolProjection, String> {
        Ok(GatewayToolProjection::default())
    }
    /// Projects tool context for a child admission.
    fn subagent_tool_context_for_admission(&self, admission: &SubagentAdmission) -> SubagentToolContext {
        let _ = admission;
        SubagentToolContext {
            permission_generation: 0,
        }
    }
    /// Runs one queued child turn.
    async fn run_subagent_child(
        &self,
        _admission: &SubagentAdmission,
        _message: &str,
    ) -> Result<SubagentRunOutcome, String> {
        Ok(SubagentRunOutcome::Completed)
    }
    /// Reloads visible skills from configured roots.
    fn reload_skills(&self) -> Result<(), String> {
        Ok(())
    }
    /// Adds one session-local tool grant.
    fn allow_tool_for_session(&self, _tool_name: &str, _target_path: &str) -> Result<(), String> {
        Ok(())
    }
    /// Returns the automatic permission reviewer selected by the host.
    fn permission_reviewer_provider(&self) -> Option<PermissionReviewerProvider> {
        None
    }
    /// Describes an active tool call for interactive presentation.
    fn describe_tool_action(
        &self,
        _call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        Err("tool presentation is unavailable".to_owned())
    }
    /// Describes a completed tool call for interactive presentation.
    fn describe_tool_action_completed(
        &self,
        _call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        Err("tool presentation is unavailable".to_owned())
    }
    /// Describes a denied tool call for interactive presentation.
    fn describe_tool_action_denied(
        &self,
        _call: &ToolCall,
        _file_display_path: Option<&str>,
        _label: &str,
        _advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        Err("tool presentation is unavailable".to_owned())
    }
    /// Runs the ordinary interactive permission ladder.
    fn request_tool_permission_sync<'request>(
        &self,
        _request: ToolPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, String> {
        Err("tool permission runtime is unavailable".to_owned())
    }
    /// Runs permission admission for a prepared file mutation.
    fn request_prepared_file_mutation_permission_sync<'request>(
        &self,
        _request: PreparedFileMutationPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, String> {
        Err("tool permission runtime is unavailable".to_owned())
    }
    /// Validates a tool call before admission.
    fn validate_tool_call(&self, _call: &ToolCall) -> Result<ToolCallValidationResult, String> {
        Ok(ToolCallValidationResult::NotRegistered)
    }
    /// Returns why a registered tool cannot run on this host.
    fn check_tool_availability(&self, _call: &ToolCall) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Resolves the permission target for one call and dynamic-tool projection.
    fn permission_target_for_call(
        &self,
        _call: &ToolCall,
        _advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        Err("tool permission target is unavailable".to_owned())
    }
    /// Prepares the durable state change represented by approving one call.
    fn prepare_permission_state_action(&self, _call: &ToolCall) -> Result<PermissionStateAction, String> {
        Err("permission state preparation is unavailable".to_owned())
    }
    /// Writes and toggles the current subagent-manager snapshot.
    fn write_subagent_snapshot(&self) -> Result<(), String> {
        Ok(())
    }
    /// Refreshes the subagent-manager projection after an ordinary state change.
    fn refresh_subagent_manager_projection(&self) -> Result<(), String> {
        Ok(())
    }
    /// Refreshes the subagent-manager projection immediately after session install.
    fn refresh_subagent_manager_projection_now(&self) -> Result<(), String> {
        Ok(())
    }
    /// Acknowledges the manager's selected child.
    fn acknowledge_subagent_manager_selection(&self) -> Result<(), String> {
        Ok(())
    }
    /// Acknowledges a visible child before the manager closes.
    fn acknowledge_visible_subagent_child_before_close(&self) {}
    /// Fetches model identifiers directly from the selected catalog.
    fn fetch_model_ids(&self) -> Result<Vec<ModelId>, String> {
        Ok(Vec::new())
    }
    /// Starts model-cache warmup when host and credential state permit it.
    fn start_model_cache_warmup(&self) {}
    /// Whether a model-cache load is currently running.
    fn is_model_cache_loading(&self) -> bool {
        false
    }
    /// Whether the last model-cache load failed without a usable snapshot.
    fn is_model_cache_failed(&self) -> bool {
        false
    }
    /// Snapshots cached model identifiers in catalog order.
    fn snapshot_cached_model_ids(&self) -> Option<Vec<ModelId>> {
        None
    }
    /// Resolves capabilities without waiting for catalog completion.
    fn resolved_model_capabilities(&self, model: &ModelId) -> Capabilities {
        Capabilities::for_model(model.as_str())
    }
    /// Resolves capabilities required to construct a provider request.
    fn resolve_model_capabilities_for_request(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        Ok(Capabilities::for_model(model.as_str()))
    }
    /// Starts the initial workspace file-index load.
    async fn start_file_index(&self) -> Result<(), String> {
        Ok(())
    }
    /// Returns file completions from the workspace index or explicit path.
    async fn file_completions(&self, _query: &str, _limit: usize) -> Result<Vec<FileCompletion>, String> {
        Ok(Vec::new())
    }
    /// Whether a completion query depends on the workspace index.
    fn file_completions_depend_on_index(&self, query: &str) -> bool {
        trogonai_harness_workspace::runtime::WorkspaceRuntime::file_completions_depend_on_index(query)
    }
    /// Current workspace file-index lifecycle state.
    fn file_index_state(&self) -> IndexState {
        IndexState::Idle
    }
    /// Rebuilds the workspace file index.
    async fn refresh_file_index(&self) -> Result<(), String> {
        Ok(())
    }
    /// Snapshots the additional-directory state.
    fn workspace_access(&self) -> WorkspaceAccess {
        WorkspaceAccess::empty(false)
    }
    /// Snapshots the currently reachable workspace roots.
    fn workspace_access_scope(&self) -> AccessScope {
        WorkspaceAccess::empty(false).scope(WorkspaceRoot::filesystem_root())
    }
    /// Replaces workspace access without rebuilding the index.
    fn adopt_workspace_access(&self, _access: WorkspaceAccess) {}
    /// Installs workspace access and rebuilds the index when needed.
    async fn install_workspace_access(&self, _access: WorkspaceAccess) -> Result<bool, String> {
        Ok(false)
    }
    /// Rechecks additional-directory availability.
    async fn refresh_workspace_access(&self) -> Result<bool, String> {
        Ok(false)
    }
    /// Whether a completion still has the offered kind.
    async fn is_current_file_completion(&self, _query: &str, _path: &str, _kind: CandidateKind) -> bool {
        false
    }
    /// Returns cached model completions.
    fn model_completions(&self, _query: &str, _limit: usize) -> Vec<ModelId> {
        Vec::new()
    }
    /// Returns an exact cached catalog model.
    fn catalog_model_completion(&self, _model: &str) -> Option<ModelId> {
        None
    }
    /// Queues text for interactive presentation.
    fn push_text(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }
    /// Runs one prompt already admitted from the worker queue.
    async fn process_queued_prompt(&self, _prompt: QueuedPrompt) -> Result<(), TurnExecutionError> {
        Ok(())
    }
    /// Executes one admitted tool call.
    async fn execute_tool_call(&self, _request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        Ok(ToolExecutionResult::unavailable_host())
    }
    /// Appends transient runtime context to one model request.
    async fn append_runtime_context_message(&self, _messages: &mut Vec<Message>) -> Result<(), String> {
        Ok(())
    }
    /// Appends static application context to one model request.
    fn append_static_context_message(&self, _messages: &mut Vec<Message>) -> Result<(), String> {
        Ok(())
    }
    /// Writes raw transcript text.
    fn write_transcript(&self, _text: &[u8], _record: bool) -> Result<(), String> {
        Ok(())
    }
    /// Writes classified raw transcript text.
    fn write_transcript_classified(&self, _text: &[u8], _record: bool, _class: RawEntryClass) -> Result<(), String> {
        Ok(())
    }
    /// Writes one completed tool status.
    fn write_completed_tool_status(&self, _kind: ToolOutcomeKind, _text: &[u8], _record: bool) -> Result<(), String> {
        Ok(())
    }
    /// Writes one completed tool status and returns its retained identity.
    fn write_completed_tool_status_returning_entry_id(
        &self,
        _kind: ToolOutcomeKind,
        _text: &[u8],
        _record: bool,
    ) -> Result<u32, String> {
        Ok(0)
    }
    /// Attaches completed historical detail to a retained status.
    fn attach_historical_tool_detail(
        &self,
        _entry_id: u32,
        _call: &ToolCall,
        _activity_kind: ToolActivityKind,
        _result: &PersistedToolResult,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Attaches completed historical detail with a lifecycle identity.
    fn attach_historical_tool_detail_with_lifecycle(
        &self,
        _entry_id: u32,
        _call: &ToolCall,
        _activity_kind: ToolActivityKind,
        _result: &PersistedToolResult,
        _lifecycle_id: &ToolLifecycleId,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Attaches completed historical detail after command output.
    fn attach_historical_tool_detail_after_command_output(
        &self,
        _entry_id: u32,
        _call: &ToolCall,
        _activity_kind: ToolActivityKind,
        _result: &PersistedToolResult,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Appends a replaceable raw transcript line.
    fn append_replaceable_transcript_line(&self, _text: &[u8]) -> Result<u32, String> {
        Ok(0)
    }
    /// Appends a classified replaceable raw transcript line.
    fn append_replaceable_transcript_line_classified(
        &self,
        _text: &[u8],
        _class: RawEntryClass,
    ) -> Result<u32, String> {
        Ok(0)
    }
    /// Appends a replaceable raw line without cursor or paint effects.
    fn append_replaceable_transcript_line_silent(&self, _text: &[u8]) -> Result<u32, String> {
        Ok(0)
    }
    /// Appends a classified replaceable line without cursor or paint effects.
    fn append_replaceable_transcript_line_silent_classified(
        &self,
        _text: &[u8],
        _class: RawEntryClass,
    ) -> Result<u32, String> {
        Ok(0)
    }
    /// Replaces the active trailing transcript line.
    fn replace_trailing_transcript_line(&self, _text: &[u8]) -> Result<bool, String> {
        Ok(false)
    }
    /// Replaces the active trailing line without cursor or paint effects.
    fn replace_trailing_transcript_line_silent(&self, _text: &[u8]) -> Result<bool, String> {
        Ok(false)
    }
    /// Writes one semantic notice.
    fn write_domain_notice(&self, _notice: SemanticNotice, _record: bool) -> Result<(), String> {
        Ok(())
    }
    /// Appends one immutable semantic notice.
    fn append_domain_notice(&self, _notice: SemanticNotice) -> Result<u32, String> {
        Ok(0)
    }
    /// Appends one replaceable semantic notice.
    fn append_replaceable_domain_notice(&self, _notice: SemanticNotice) -> Result<u32, String> {
        Ok(0)
    }
    /// Replaces one retained semantic notice.
    fn replace_domain_notice(&self, _entry_id: u32, _notice: SemanticNotice) -> Result<bool, String> {
        Ok(false)
    }
    /// Writes one command-output chunk.
    fn write_command_output_chunk(
        &self,
        _stream: CommandOutputStream,
        _text: &[u8],
        _record: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Writes one command-output chunk associated with a lifecycle.
    fn write_command_output_chunk_for_lifecycle(
        &self,
        _lifecycle_id: Option<&ToolLifecycleId>,
        _stream: CommandOutputStream,
        _text: &[u8],
        _record: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Flushes the active command-output summary.
    fn flush_command_output_summary(&self, _record: bool) -> Result<(), String> {
        Ok(())
    }
    /// Flushes the matching lifecycle's command-output summary.
    fn flush_command_output_summary_for_lifecycle(
        &self,
        _lifecycle_id: Option<&ToolLifecycleId>,
        _record: bool,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Registers and emits one rendered diff block.
    fn register_and_emit_diff_block(&self, _payload: DiffEntryPayload) -> Result<(), String> {
        Ok(())
    }
    /// Returns full diff bytes retained for one marker.
    fn full_diff_for_marker(&self, _id: u32) -> Option<&[u8]> {
        None
    }
    /// Whether a retained full diff belongs to one lifecycle.
    fn has_full_diff_for_lifecycle(&self, _lifecycle_id: &ToolLifecycleId) -> bool {
        false
    }
    /// Returns the active session sidecar capability.
    fn full_transcript_sidecar_capability(&self) -> Option<&SessionChildCapability> {
        None
    }
    /// Emits one paced assistant chunk.
    fn pacer_emit(&self, _text: &[u8]) -> Result<(), String> {
        Ok(())
    }
    /// Appends one complete assistant table.
    fn append_assistant_table(&self, _table: TablePayload) -> Result<(), String> {
        Ok(())
    }
    /// Appends one complete assistant code block.
    fn append_assistant_code_block(&self, _block: CodeBlockPayload) -> Result<(), String> {
        Ok(())
    }
    /// Appends one assistant thematic rule.
    fn append_assistant_thematic_rule(&self) -> Result<(), String> {
        Ok(())
    }
    /// Appends one turn directly to session history.
    fn append_history_turn(&self, _turn: HistoryTurn) -> Result<(), String> {
        Ok(())
    }
    /// Persists a patch to runtime preferences.
    fn persist_runtime_preferences(&self, _patch: SessionPreferencePatch) -> Result<PreferenceCommitResult, String> {
        Err("runtime preference persistence is unavailable".to_owned())
    }
    /// Appends one finished prompt and any retained summary.
    fn append_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), String> {
        Ok(())
    }
    /// Consumes a session persistence failure for orderly shutdown reporting.
    fn take_shutdown_failure(&self) -> Option<String> {
        None
    }
    /// Whether a byte may begin the native-clear cursor probe.
    fn native_clear_probe_eligible(&self, _byte: u8) -> bool {
        true
    }
    /// Returns the one-based terminal row expected by a native-clear probe.
    fn native_clear_probe_expected_row(&self) -> Option<u16> {
        None
    }
    /// Returns monotonic time elapsed in the host.
    fn monotonic_elapsed(&self) -> Duration {
        Duration::ZERO
    }
    /// Reports a cursor mismatch that invalidates the current visual epoch.
    fn reset_visual_epoch_for_native_clear(&self) -> Result<(), String> {
        Ok(())
    }
    /// Collects application facts that are independent of terminal protocols.
    fn collect_loop_facts(&self) -> Result<(), String> {
        Ok(())
    }
    /// Reduces owned worker events through the application's notification owner.
    fn collect_worker_events(&self, _notifications: &dyn NotificationProvider) -> Result<(), String> {
        Ok(())
    }
    /// Whether human submissions can reach an owned direct terminal.
    fn direct_terminal_available(&self) -> bool {
        false
    }
    /// Admits a human command without provider credential preflight.
    fn submit_direct_terminal(&self, _command: &str) -> Result<(), String> {
        Err("direct terminal submission is unavailable".to_owned())
    }
    /// Applies a settled live terminal-theme update.
    fn apply_theme_update(&self, _light: bool, _rgb: Option<trogonai_harness_tui::color::Rgb>) -> Result<(), String> {
        Ok(())
    }
    /// Whether a bracketed paste currently owns terminal input.
    fn terminal_paste_active(&self) -> bool {
        false
    }
    /// Routes one byte through an active paste transport.
    fn route_active_paste_byte(&self, _byte: u8) -> Result<bool, String> {
        Ok(false)
    }
    /// Routes one composer byte to an active approval prompt when present.
    ///
    /// Returns `true` when approval consumed the byte.
    fn route_approval_byte(&self, _byte: u8) -> Result<bool, String> {
        Ok(false)
    }
    /// Routes one decoded action to an active approval prompt when present.
    ///
    /// Returns `true` when approval owns input (even if the action is ignored).
    fn route_approval_action(&self, _action: InputAction) -> Result<bool, String> {
        Ok(false)
    }
    /// Whether an approval prompt owns the surface.
    ///
    /// The full transcript defers to it: an approval nobody can see cannot be
    /// answered.
    fn approval_prompt_active(&self) -> bool {
        false
    }
    /// Whether this host can give the full transcript a screen of its own.
    ///
    /// A host that cannot leaves the full-transcript toggle doing nothing, rather
    /// than drawing the full transcript over the inline frame.
    fn full_transcript_screen_available(&self) -> bool {
        false
    }
    /// Whether the full-transcript screen is open.
    fn full_transcript_screen_active(&self) -> bool {
        false
    }
    /// Depth the primary transcript is presented at.
    fn transcript_depth(&self) -> trogonai_harness_output::Depth {
        trogonai_harness_output::Depth::Inline
    }
    /// Opens the full-transcript screen at full depth.
    ///
    /// # Errors
    ///
    /// Returns a host-visible failure when the screen could not be entered.
    fn open_full_transcript(&self) -> Result<(), String> {
        Ok(())
    }
    /// Closes the full-transcript screen and gives the inline frame back.
    ///
    /// # Errors
    ///
    /// Returns a host-visible failure when the screen could not be left.
    fn close_full_transcript(&self) -> Result<(), String> {
        Ok(())
    }
    /// Changes the depth of an open full transcript.
    ///
    /// # Errors
    ///
    /// Returns a host-visible failure when the depth could not be applied.
    fn set_full_transcript_depth(&self, _depth: trogonai_harness_output::Depth) -> Result<(), String> {
        Ok(())
    }
    /// Scrolls an open full transcript.
    fn scroll_full_transcript(
        &self,
        _direction: trogonai_harness_input::MouseWheel,
        _step: crate::input_full_transcript_runtime::ScrollStep,
    ) {
    }
    /// Asks for the open full transcript to be painted again.
    fn request_full_transcript_frame(&self) {}
    /// Asks for the footer to be painted again.
    ///
    /// A confirm-twice hint the application takes down because its window has
    /// passed has no input event to carry its repaint, so the runtime that
    /// owns footer painting hears about it here.
    fn request_footer_frame(&self) {}
    /// Whether a question prompt owns the surface.
    fn question_prompt_active(&self) -> bool {
        false
    }
    /// Whether the highlighted question choice is the slot that accepts text.
    ///
    /// Terminal decoding needs this to tell a digit that picks a choice from
    /// a digit that is typed into an answer.
    fn question_freeform_selected(&self) -> bool {
        false
    }
    /// Routes one composer byte to an active question prompt when present.
    ///
    /// Returns `true` when the question prompt owns input, whether or not the
    /// byte decoded to an action the prompt acts on.
    fn route_question_byte(&self, _byte: u8, _question: Option<QuestionAction>) -> Result<bool, String> {
        Ok(false)
    }
    /// Routes one decoded action to an active question prompt when present.
    ///
    /// Returns `true` when the question prompt owns input (even if the action
    /// is ignored).
    fn route_question_action(&self, _action: InputAction, _question: Option<QuestionAction>) -> Result<bool, String> {
        Ok(false)
    }
    /// Settles the current paste delivery epoch.
    fn settle_terminal_paste_delivery_epoch(&self) -> Result<(), String> {
        Ok(())
    }
    /// Whether a child terminal takeover blocks the ordinary Trogonai surface.
    fn terminal_takeover_blocks_surface(&self) -> bool {
        false
    }
    /// Offers one byte to the active child terminal takeover.
    fn handle_terminal_takeover_byte(&self, _byte: u8) -> Result<bool, String> {
        Ok(false)
    }
    /// Commits a child terminal takeover frame.
    fn commit_terminal_takeover(&self) -> Result<bool, String> {
        Ok(false)
    }
    /// Records that a pending resize entered the application loop.
    fn admit_resize_signal(&self, _source: &str) {}
    /// Settles deferred cursor-probe input before API-key entry.
    fn prepare_api_key_input_boundary(&self) {}
    /// Attaches a historical call for which no result was retained.
    fn attach_historical_tool_call_without_result(&self, _entry_id: u32, _call: &ToolCall) -> Result<(), String> {
        Ok(())
    }
    /// Associates historical tool detail with command output.
    fn attach_historical_command_output(&self, _entry_id: u32) {}
    /// Attaches a historical command that ended through cancellation.
    fn attach_historical_cancelled_command_detail(
        &self,
        _entry_id: u32,
        _call: &ToolCall,
        _command_artifact_handle: Option<&str>,
        _replayed_output: bool,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Notifications plus the lifecycle handlers used by an interactive turn.
pub trait InteractiveNotificationProvider: NotificationProvider {
    /// Registers and freezes the production notification handlers.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when a production handler name is already registered.
    fn configure_lifecycle(&self) -> Result<HookRuntimeView, DuplicateHandlerName>;
}

/// Stateful providers selected by the application entry point.
///
/// The composition root borrows these for the application's lifetime. Native
/// and hosted entries can therefore select different implementations without
/// making `trogonai-harness-core` depend on either platform crate.
pub struct AppProviders<'host> {
    /// Credential storage selected for the current host.
    pub secrets: &'host dyn SecretStore,
    /// Clipboard access selected for the current host.
    pub clipboard: &'host dyn Clipboard,
    /// Remote sandbox support, when this build offers it.
    pub devbox: Option<&'host dyn DevboxProvider>,
    /// Project-context discovery and delivery.
    pub context: &'host ContextRegistry,
    /// Workspace identity supplied by an embedding host, when there is one.
    pub workspace_host: Option<&'host HostWorkspace>,
    /// Command execution supplied by an embedding host, when there is one.
    pub workspace_executor: Option<&'host dyn WorkspaceExecutor>,
    /// The stateful `/mcp` command implementation.
    pub mcp_commands: &'host dyn McpCommandProvider,
    /// The stateful `/skills` command implementation.
    pub skills_commands: &'host dyn SkillsCommandProvider,
    /// URL opening selected for the current host.
    pub urls: &'host dyn UrlOpener,
    /// Account-credit lookup against the selected gateway.
    pub credits: &'host dyn CreditsSource,
    /// Model stream and catalog access against the selected gateway.
    pub agent_stream: &'host dyn StreamProvider,
    /// Fixed low-cost model paired with the selected provider for session titles.
    pub title_model: Option<&'host str>,
    /// Interactive notification lifecycle and cue delivery.
    pub notifications: &'host dyn InteractiveNotificationProvider,
    /// Snapshot cleanup for images removed before submission.
    pub snapshot_discarder: &'host dyn SnapshotDiscarder,
    /// The environment variables the terminal sequences consult.
    pub environment: &'host dyn Environment,
    /// Remaining application runtimes composed below the terminal owner.
    pub runtime: &'host dyn AppRuntimeComposition,
}

/// A concrete, host-independent interactive application.
///
/// This type is intentionally small: lower crates own parsing, rendering,
/// worker, session, and permission behavior. The application owns their
/// process-wide terminal lifetime and the input loop that composes them.
pub struct App<'host> {
    input: &'host dyn TerminalInput,
    output: &'host dyn TerminalOutput,
    title: &'host dyn TerminalTitle,
    tracer: &'host Tracer,
    providers: AppProviders<'host>,
    window: &'host dyn TerminalWindow,
    raw_mode: Option<Box<dyn RawTerminalMode>>,
    terminal_rows: u16,
    terminal_columns: u16,
    terminal_input_runtime: TerminalInputRuntime,
    input_text: Vec<u8>,
    input_editor: Editor,
    input_paste: BracketedPaste,
    prompt_history: PromptHistory,
    pending_images: Vec<ImageAttachment>,
    next_image_id: ImageIdCounter,
    upgrader: Arc<AutoUpgrade>,
    transcript_bytes: usize,
    lifecycle_view: HookRuntimeView,
    permission_mode: PermissionMode,
    gestures: Gestures,
    exit_requested: bool,
    released: bool,
    shutdown: bool,
    context_runtime: ContextRuntimeId,
}

#[derive(Debug, Clone, Copy)]
struct ContextRuntimeId(u64);

impl ContextRuntimeId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn turn(self, turn: TurnId) -> trogonai_harness_agent::context_contract::ContextTurnId {
        trogonai_harness_agent::context_contract::ContextTurnId::from_parts(
            "tui-runtime",
            &format!("{}:{}", self.0, turn.get()),
        )
    }
}

/// Full-diff lookup over the state retained by the composed application runtime.
#[derive(Clone, Copy)]
pub struct AppFullDiffResolver<'app, 'host> {
    app: &'app App<'host>,
}

impl FullDiffResolver for AppFullDiffResolver<'_, '_> {
    fn full_for_marker(&self, id: u32) -> Option<&[u8]> {
        self.app.full_diff_for_marker(id)
    }

    fn has_full_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool {
        self.app.has_full_diff_for_lifecycle(lifecycle_id)
    }
}

/// Assistant-pacer callbacks bound to one application.
pub struct AppPacerCallbacks<'app, 'host> {
    app: &'app App<'host>,
}

impl PacerTickCallbacks for AppPacerCallbacks<'_, '_> {
    type Error = AppError;

    fn emit(&mut self, text: &[u8]) -> Result<(), Self::Error> {
        self.app.pacer_emit(text)
    }

    fn finish(
        &mut self,
        finished: FinishedPrompt,
    ) -> Result<trogonai_harness_tui::assistant_pacer::FinishResult<Self::Error>, Self::Error> {
        self.app.pacer_finish(finished)?;
        Ok(trogonai_harness_tui::assistant_pacer::FinishResult::Committed)
    }
}

impl<'host> App<'host> {
    /// Capabilities selected for this compilation target.
    pub const HOST_PROFILE: RuntimeProfile = if cfg!(target_arch = "wasm32") {
        RuntimeProfile::WASM
    } else {
        RuntimeProfile::NATIVE
    };
    /// Paste ceilings shared by every application input surface.
    pub const INPUT_LIMITS: InputLimits = InputLimits::DEFAULT;
    /// Release channel stamped into this build.
    pub const BUILD_UPDATE_CHANNEL: Channel = compiled_update_channel();
    /// Source revision stamped into this build, or an empty string when unstamped.
    pub const BUILD_REVISION: &'static str = trogonai_harness_upgrade::BUILD_REVISION;

    /// Returns the built-in system-prompt policy.
    #[must_use]
    pub fn prompt_policy(&self) -> PromptPolicy {
        builtin_prompt::policy()
    }

    /// Returns the shipped slash-command registry.
    #[must_use]
    pub const fn slash_registry(&self) -> SlashRegistry<'static> {
        SLASH_REGISTRY
    }

    /// Returns the configured remote-sandbox provider, when one is available.
    #[must_use]
    pub fn devbox_provider(&self) -> Option<&dyn DevboxProvider> {
        self.providers.devbox
    }

    /// Returns the application project-context registry.
    #[must_use]
    pub const fn context_registry(&self) -> &ContextRegistry {
        self.providers.context
    }

    /// Returns workspace identity supplied by an embedding host.
    #[must_use]
    pub const fn workspace_host_info(&self) -> Option<&HostWorkspace> {
        self.providers.workspace_host
    }

    /// Returns command execution supplied by an embedding host.
    #[must_use]
    pub fn workspace_executor(&self) -> Option<&dyn WorkspaceExecutor> {
        self.providers.workspace_executor
    }

    /// Returns the stateful `/mcp` command provider.
    #[must_use]
    pub fn mcp_command_provider(&self) -> &dyn McpCommandProvider {
        self.providers.mcp_commands
    }

    /// Returns the stateful `/skills` command provider.
    #[must_use]
    pub fn skills_command_provider(&self) -> &dyn SkillsCommandProvider {
        self.providers.skills_commands
    }

    /// Returns the URL opener selected for this host.
    #[must_use]
    pub fn url_opener(&self) -> &dyn UrlOpener {
        self.providers.urls
    }

    /// Returns the selected gateway's credits provider.
    #[must_use]
    pub fn credits_provider(&self) -> &dyn CreditsSource {
        self.providers.credits
    }

    /// Returns the provider used for agent model streams.
    #[must_use]
    pub fn agent_stream_provider(&self) -> &dyn StreamProvider {
        self.providers.agent_stream
    }

    /// Returns the fixed low-cost model used by the active provider for session titles.
    #[must_use]
    pub const fn session_title_model(&self) -> Option<&str> {
        self.providers.title_model
    }

    /// Returns the credential store selected for this host.
    #[must_use]
    pub fn secret_store(&self) -> &dyn SecretStore {
        self.providers.secrets
    }

    /// Returns the clipboard selected for this host.
    #[must_use]
    pub fn clipboard(&self) -> &dyn Clipboard {
        self.providers.clipboard
    }

    /// Returns terminal-title control selected for this application.
    #[must_use]
    pub const fn terminal_title(&self) -> &dyn TerminalTitle {
        self.title
    }

    /// Initializes terminal ownership and paints the first interactive frame.
    ///
    /// # Errors
    ///
    /// Returns a terminal capability failure or [`AppError::TerminalTooSmallError`].
    #[expect(
        clippy::too_many_arguments,
        reason = "the composition root receives independent host capabilities explicitly"
    )]
    pub fn init(
        mode: &dyn TerminalMode,
        input: &'host dyn TerminalInput,
        output: &'host dyn TerminalOutput,
        window: &'host dyn TerminalWindow,
        title: &'host dyn TerminalTitle,
        tracer: &'host Tracer,
        providers: AppProviders<'host>,
        version: &str,
    ) -> Result<Self, AppError> {
        mode.ensure_interactive()?;
        let size = window.size(TerminalStream::StandardInput)?;
        if size.rows() <= FOOTER_ROWS {
            return Err(AppError::TerminalTooSmallError);
        }
        let raw_mode = mode.enter_raw()?;
        let permission_mode = providers.runtime.initial_permission_mode();
        let mut app = Self {
            input,
            output,
            title,
            tracer,
            providers,
            window,
            raw_mode: Some(raw_mode),
            terminal_rows: size.rows(),
            terminal_columns: size.cols(),
            terminal_input_runtime: TerminalInputRuntime::default(),
            input_text: Vec::new(),
            input_editor: Editor::new(),
            input_paste: BracketedPaste::new(),
            prompt_history: PromptHistory::new(),
            pending_images: Vec::new(),
            next_image_id: ImageIdCounter::default(),
            upgrader: Arc::new(AutoUpgrade::new()),
            transcript_bytes: 0,
            lifecycle_view: HookRuntimeView::empty(),
            permission_mode,
            gestures: Gestures::new(),
            exit_requested: false,
            released: false,
            shutdown: false,
            context_runtime: ContextRuntimeId::next(),
        };
        let tmux = app.providers.environment.var(TMUX_ENV);
        app.output.write_all(
            trogonai_harness_render::terminal::interactive_mode_enable_sequence(tmux.as_deref()).as_bytes(),
        )?;
        let retained_frames = app
            .providers
            .runtime
            .initialize_frame_rendering(size.rows(), size.cols(), version)
            .map_err(AppError::Runtime)?;
        if !retained_frames {
            app.write(&welcome_message(version, &RenderTheme::default()))?;
            app.write(INPUT_PREFIX)?;
        }
        app.providers.runtime.restore_host_config().map_err(AppError::Runtime)?;
        Ok(app)
    }

    /// Persists a model only after it has been accepted by the application.
    pub fn persist_accepted_model(&self, model: &ModelId) -> Result<(), AppError> {
        self.providers
            .runtime
            .persist_accepted_model(model)
            .map_err(AppError::Runtime)
    }

    /// Persists a permission mode only after it has been accepted.
    pub fn persist_accepted_permission_mode(&self, mode: PermissionMode) -> Result<(), AppError> {
        self.providers
            .runtime
            .persist_accepted_permission_mode(mode)
            .map_err(AppError::Runtime)
    }

    /// Returns the permission mode resolved for this application launch.
    #[must_use]
    pub const fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    /// Returns the prompt history installed into the active composer.
    #[must_use]
    pub const fn prompt_history(&self) -> &PromptHistory {
        &self.prompt_history
    }

    /// Returns the prompt history owned by the active composer.
    pub const fn prompt_history_mut(&mut self) -> &mut PromptHistory {
        &mut self.prompt_history
    }

    /// Replaces the active composer's prompt history with durable text entries.
    pub fn install_prompt_history<S: AsRef<str>>(&mut self, entries: &[S]) {
        self.prompt_history.install_text_entries(entries);
    }

    /// Rebinds session-owned services after initialization.
    pub fn rebind_after_init(&self) {
        self.providers.runtime.rebind_after_init();
    }

    /// Starts the composed prompt worker.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Runtime`] when the worker cannot start.
    pub fn start_worker_loop(&self) -> Result<(), AppError> {
        self.providers.runtime.start_worker_loop().map_err(AppError::Runtime)
    }

    /// Applies a parsed interactive launch to the composed application.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Runtime`] when launch modifiers cannot be applied.
    pub fn apply_launch(&self, launch: &AppliedInteractiveLaunch) -> Result<(), AppError> {
        self.providers.runtime.apply_launch(launch).map_err(AppError::Runtime)
    }

    /// Starts terminal theme ownership during interactive bootstrap.
    pub fn start_bootstrap_theme_monitor(&mut self, theme_monitor_enabled: bool) -> Result<(), AppError> {
        self.terminal_input_runtime.terminal_theme_monitor.start();
        if theme_monitor_enabled {
            enable_theme_notifications(self.output).map_err(AppError::Output)?;
            request_theme_color_scheme(self.output).map_err(AppError::Output)?;
        }
        Ok(())
    }

    /// Finishes interactive shutdown and returns a validated resume handoff.
    pub fn complete_shutdown(&mut self) -> Option<ResumeHandoff> {
        self.deinit_impl(true)
    }

    /// Consumes a session persistence failure recorded by the runtime.
    pub fn take_shutdown_failure(&self) -> Option<String> {
        self.providers.runtime.take_shutdown_failure()
    }

    /// Configures notification handlers before the lifecycle registry freezes.
    ///
    /// # Errors
    ///
    /// Returns a duplicate-name error when a notification handler was already installed.
    pub fn configure_notifications(&mut self) -> Result<(), DuplicateHandlerName> {
        let view = self.providers.notifications.configure_lifecycle()?;
        self.providers.runtime.install_lifecycle_view(view.clone());
        self.lifecycle_view = view;
        Ok(())
    }

    /// Returns the frozen production lifecycle handlers used by turns.
    #[must_use]
    pub const fn lifecycle_view(&self) -> &HookRuntimeView {
        &self.lifecycle_view
    }

    /// Replaces the interactive notification preferences.
    pub fn set_notification_preferences(&self, turn_end: bool, attention_required: bool, max: bool) {
        self.providers.notifications.set_preferences(Preferences {
            turn_end,
            attention_required,
            max,
        });
    }

    /// Returns the active notification preferences.
    #[must_use]
    pub fn notification_preferences(&self) -> Preferences {
        self.providers.notifications.preferences()
    }

    /// Whether direct maximum-sound cues are enabled.
    #[must_use]
    pub fn sound_max_enabled(&self) -> bool {
        self.providers.notifications.max_enabled()
    }

    /// Queues one notification until its presentation boundary.
    pub fn queue_notification(&self, notification: Notification) {
        self.providers.notifications.queue(notification);
    }

    /// Reports that presentation caught up with queued turn-end notifications.
    pub fn notification_presentation_finished(&self) {
        self.providers.notifications.presentation_finished();
    }

    /// Delivers every notification that is ready.
    pub fn flush_notifications(&self) {
        self.providers.notifications.flush();
    }

    /// Plays the startup cue when ordinary sound is enabled.
    pub fn play_startup_sound(&self) {
        self.providers.notifications.play_cue(Cue::Bloom);
    }

    /// Plays the cancellation cue when ordinary sound is enabled.
    pub fn play_cancel_sound(&self) {
        self.providers.notifications.play_cue(Cue::Press);
    }

    /// Plays the interaction cue when ordinary sound is enabled.
    pub fn play_interaction_sound(&self) {
        self.providers.notifications.play_cue(Cue::Click);
    }

    /// Plays the maximum-sound cue for clearing input.
    pub fn play_input_cleared_sound(&self) {
        self.providers.notifications.play_max_cue(Cue::Release);
    }

    /// Plays the maximum-sound cue for toggling the slash menu.
    pub fn play_slash_menu_sound(&self) {
        self.providers.notifications.play_max_cue(Cue::Toggle);
    }

    /// Dispatches an application-level attention-required event.
    pub async fn dispatch_attention_required(&self, turn_id: TurnId, kind: AttentionKind) {
        let scope = self.providers.runtime.lifecycle_scope();
        let lifecycle = trogonai_harness_agent::LifecycleContext::new(&self.lifecycle_view, &scope);
        trogonai_harness_agent::dispatch_attention_required_checkpoint(
            &lifecycle,
            trogonai_harness_agent::AttentionRequiredCheckpoint { turn: turn_id, kind },
        )
        .await;
    }

    /// Removes pending images and discards snapshots no longer referenced.
    pub fn clear_pending_images(&mut self) {
        discard_unreferenced_snapshots(self.providers.snapshot_discarder, &self.pending_images, &[]);
        self.pending_images.clear();
    }

    /// Releases pending image ownership without deleting transferred snapshots.
    pub fn release_pending_images(&mut self) {
        self.pending_images.clear();
    }

    /// Allocates the next application-wide image identifier, or `None` once
    /// the identifier space is exhausted.
    #[must_use]
    pub fn next_image_id(&mut self) -> Option<usize> {
        self.next_image_id.allocate()
    }

    /// Returns the next image identifier without allocating it, or `None`
    /// once the identifier space is exhausted.
    #[must_use]
    pub fn peek_next_image_id(&self) -> Option<usize> {
        self.next_image_id.peek()
    }

    /// Requests a relaunch into an installed executable.
    pub fn request_upgrade_relaunch(&self, executable_path: impl Into<std::path::PathBuf>) {
        self.upgrader.request_relaunch(executable_path);
    }

    /// Starts the host-owned automatic-upgrade task.
    pub fn start_auto_upgrade(&self, version: &str) {
        self.providers.runtime.start_auto_upgrade(
            Arc::clone(&self.upgrader),
            CurrentBuild::new(Self::BUILD_UPDATE_CHANNEL, version, Self::BUILD_REVISION),
        );
    }

    /// Applies a ready upgrade through the composed upgrade runtime.
    pub async fn apply_ready_upgrade_shortcut(&mut self) -> Result<(), AppError> {
        let readiness = UpgradeReadiness {
            prompt_present: !self.input_text.is_empty(),
            pending_image_count: self.pending_images.len(),
            paste_active: self.terminal_paste_active(),
            terminal_action_pending: self.terminal_input_runtime.has_pending_terminal_action(),
            ..UpgradeReadiness::default()
        };
        let outcome = self
            .providers
            .runtime
            .apply_ready_upgrade_shortcut(readiness)
            .await
            .map_err(AppError::Runtime)?;
        if outcome == ApplyOutcome::RelaunchRequested {
            self.exit_requested = true;
        }
        Ok(())
    }

    /// Settles the current session at a resumable upgrade boundary.
    pub async fn prepare_resume_handoff_for_upgrade(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .prepare_resume_handoff_for_upgrade()
            .await
            .map_err(AppError::Runtime)
    }

    /// Marks shutdown as requiring an upgrade resume handoff.
    pub fn request_resume_handoff_for_upgrade(&self) {
        self.providers.runtime.request_resume_handoff_for_upgrade();
    }

    /// Takes a pending upgrade relaunch request once.
    #[must_use]
    pub fn take_upgrade_relaunch_request(&self) -> Option<RelaunchRequest> {
        self.upgrader.take_relaunch_request()
    }

    /// Returns the terminal width captured during initialization.
    #[must_use]
    pub const fn resume_handoff_columns(&self) -> u16 {
        self.terminal_columns
    }

    /// Formats the resume command for the captured terminal width.
    #[must_use]
    pub fn format_resume_handoff(session_id: &str, terminal_columns: u16) -> String {
        format_resume_handoff(session_id, terminal_columns, &RenderTheme::default())
    }

    /// Consumes the application and releases every owned runtime resource.
    pub fn deinit(mut self) {
        let _ = self.deinit_impl(false);
    }

    /// Tears down all interactive state before returning a validated handoff.
    #[must_use]
    pub fn deinit_with_resume_handoff(mut self) -> Option<ResumeHandoff> {
        self.deinit_impl(true)
    }

    /// Runs an external interactive program after flushing and releasing raw input.
    pub async fn run_external_interactive(&self, argv: &[String]) -> Result<(), AppError> {
        self.flush_before_blocking_external_work()?;
        self.providers
            .runtime
            .run_external_interactive(argv)
            .await
            .map_err(AppError::Runtime)
    }

    /// Flushes pending presentation before work that may block.
    pub fn flush_before_blocking_external_work(&self) -> Result<(), AppError> {
        self.flush_requested_frame()
    }

    /// Flushes presentation and delegates suspension to the host runtime.
    pub async fn suspend_to_job_control(&mut self) -> Result<(), AppError> {
        self.flush_before_blocking_external_work()?;
        self.output.write_all(normal_exit_restore_sequence(None).as_bytes())?;
        if let Some(raw_mode) = &mut self.raw_mode {
            raw_mode.restore()?;
        }
        let suspended = self.providers.runtime.suspend_to_job_control().await;
        if let Some(raw_mode) = &mut self.raw_mode {
            raw_mode.reapply()?;
        }
        self.output
            .write_all(trogonai_harness_render::terminal::interactive_mode_enable_sequence(None).as_bytes())?;
        self.flush_requested_frame()?;
        suspended.map_err(AppError::Runtime)
    }

    /// Ensures a prompt has a selected credential.
    pub async fn ensure_prompt_credential(&self) -> Result<bool, AppError> {
        self.providers
            .runtime
            .ensure_prompt_credential()
            .await
            .map_err(AppError::Runtime)
    }

    /// Opens the credential setup surface.
    pub async fn open_setup_hub(&self) -> Result<(), AppError> {
        self.providers.runtime.open_setup_hub().await.map_err(AppError::Runtime)
    }

    /// Runs the login command.
    pub async fn run_login_command(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .run_login_command()
            .await
            .map_err(AppError::Runtime)
    }

    /// Runs the logout command.
    pub async fn run_logout_command(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .run_logout_command()
            .await
            .map_err(AppError::Runtime)
    }

    /// Applies one authentication-picker choice.
    pub async fn apply_auth_picker_choice(&self, choice: AuthChoice) -> Result<(), AppError> {
        self.providers
            .runtime
            .apply_auth_picker_choice(choice)
            .await
            .map_err(AppError::Runtime)
    }

    /// Selects one credential source.
    pub async fn select_credential_source(&self, source: CredentialSource) -> Result<bool, AppError> {
        self.providers
            .runtime
            .select_credential_source(source)
            .await
            .map_err(AppError::Runtime)
    }

    /// Advances cooperative transport, worker delivery, and presentation once.
    pub async fn cooperative_transport_pulse(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .cooperative_transport_pulse()
            .await
            .map_err(AppError::Runtime)?;
        self.flush_requested_frame()
    }

    /// Processes one queued prompt in a cooperative host.
    pub async fn process_next_cooperative_prompt(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .process_next_cooperative_prompt()
            .await
            .map_err(AppError::Runtime)?;
        self.flush_requested_frame()
    }

    /// Flushes any frame requested by a lower application runtime.
    pub fn flush_requested_frame(&self) -> Result<(), AppError> {
        let outcome = self
            .providers
            .runtime
            .flush_requested_frame_with_outcome(
                self.gestures.is_ctrl_c_exit_armed(),
                self.gestures.is_escape_clear_armed(),
                self.gestures.is_escape_interrupt_armed(),
            )
            .map_err(AppError::Runtime)?;
        if outcome == crate::app_render_runtime::FrameFlush::Committed {
            self.providers.runtime.persist_resume_view_after_frame();
        }
        Ok(())
    }

    /// Routes one slash command through the composed command runtime.
    pub async fn handle_command(&self, command: &str) -> Result<(), AppError> {
        self.providers
            .runtime
            .handle_command(command)
            .await
            .map_err(AppError::Runtime)
    }

    /// Captures one image attachment in session persistence.
    pub async fn capture_image_attachment(&self, attachment: &mut ImageAttachment) -> Result<(), AppError> {
        self.providers
            .runtime
            .capture_image_attachment(attachment)
            .await
            .map_err(AppError::Runtime)
    }

    /// Enqueues a prompt without skill mentions.
    pub async fn enqueue_prompt(&self, prompt: &str) -> Result<bool, AppError> {
        self.enqueue_prompt_with_skill_bindings(prompt, &[]).await
    }

    /// Enqueues a prompt with the skill mentions captured at submission.
    pub async fn enqueue_prompt_with_skill_bindings(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
    ) -> Result<bool, AppError> {
        self.enqueue_prompt_with_optional_review(prompt, skill_spans, None)
            .await
    }

    /// Enqueues a prompt while retaining the raw draft used by queue review.
    pub async fn enqueue_prompt_with_review_draft(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
        review_draft: &QueueReviewDraft,
    ) -> Result<bool, AppError> {
        self.enqueue_prompt_with_optional_review(prompt, skill_spans, Some(review_draft))
            .await
    }

    async fn enqueue_prompt_with_optional_review(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
        review_draft: Option<&QueueReviewDraft>,
    ) -> Result<bool, AppError> {
        let queued = self
            .snapshot_and_queue_prompt(prompt, skill_spans, review_draft, None)
            .await?;
        if queued {
            self.providers.runtime.sync_worker_after_prompt_queue();
        }
        Ok(queued)
    }

    /// Writes a user prompt card using the active session's spacing.
    pub fn write_user_prompt_card(&self, user: &UserTurn) -> Result<(), AppError> {
        self.write_user_prompt_card_with_spacing(user, self.providers.runtime.has_prior_session_turns())
    }

    /// Writes a user prompt card retaining its skill display spans.
    pub fn write_user_prompt_card_with_skill_bindings(
        &self,
        user: &UserTurn,
        _skill_bindings: &[SkillBinding],
        skill_display_spans: &[SkillDisplaySpan],
    ) -> Result<(), AppError> {
        self.write_user_prompt_card_with_spacing_and_skill_tokens(
            user,
            self.providers.runtime.has_prior_session_turns(),
            skill_display_spans,
        )
    }

    /// Writes a user prompt card with an explicit prior-turn spacing decision.
    pub fn write_user_prompt_card_with_spacing(&self, user: &UserTurn, has_prior_turns: bool) -> Result<(), AppError> {
        self.write_user_prompt_card_with_spacing_and_skill_tokens(user, has_prior_turns, &[])
    }

    fn write_user_prompt_card_with_spacing_and_skill_tokens(
        &self,
        user: &UserTurn,
        has_prior_turns: bool,
        skill_spans: &[SkillDisplaySpan],
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_user_prompt_card(user, has_prior_turns, skill_spans)
            .map_err(AppError::Runtime)
    }

    /// Stops the active stream and resets its transient command presentation.
    pub fn stop_stream(&self) {
        self.providers.runtime.stop_stream();
    }

    /// Clears the current session while carrying background work forward.
    pub async fn clear_session(&self) -> Result<(), AppError> {
        self.providers.runtime.clear_session().await.map_err(AppError::Runtime)
    }

    /// Starts a fresh session while carrying background work forward.
    pub async fn new_session(&self) -> Result<(), AppError> {
        self.providers.runtime.new_session().await.map_err(AppError::Runtime)
    }

    /// Starts a fresh session after stopping and forgetting background work.
    pub async fn reset_session(&self) -> Result<(), AppError> {
        self.providers.runtime.reset_session().await.map_err(AppError::Runtime)
    }

    /// Tears down live state before installing a selected session.
    pub async fn prepare_live_session_resume(&self, options: &SessionLogOptions) -> Result<(), AppError> {
        self.providers
            .runtime
            .prepare_live_session_resume(options)
            .await
            .map_err(AppError::Runtime)
    }

    /// Hydrates and presents an installed resumed session.
    pub async fn finish_live_session_resume(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .finish_live_session_resume()
            .await
            .map_err(AppError::Runtime)
    }

    /// Starts reconciliation for a session selected during startup.
    pub fn start_resumed_session_warmup(&self) {
        self.providers.runtime.start_resumed_session_warmup();
    }

    /// Resumes the session the launch or the picker selected.
    pub async fn resume_selected_session(&self) -> Result<bool, AppError> {
        self.providers
            .runtime
            .resume_selected_session()
            .await
            .map_err(AppError::Resume)
    }

    /// Loads another page into the session picker.
    pub async fn load_more_session_picker(&self) -> Result<bool, AppError> {
        self.providers
            .runtime
            .load_more_session_picker()
            .await
            .map_err(AppError::Runtime)
    }

    /// Opens the footer session-resume menu for a scope and query.
    pub async fn open_session_menu(&self, scope: SessionListScope, query: &str) -> Result<(), AppError> {
        self.providers
            .runtime
            .open_session_menu(scope, query)
            .await
            .map_err(AppError::Runtime)
    }

    /// Moves the footer session-resume menu's selection.
    pub fn move_session_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_session_menu(step)
    }

    /// Closes the footer session-resume menu.
    pub fn close_session_menu(&self) {
        self.providers.runtime.close_session_menu();
    }

    /// Opens the footer settings menu for a query.
    pub fn open_settings_menu(&self, query: &str) -> Result<(), AppError> {
        self.providers
            .runtime
            .open_settings_menu(query)
            .map_err(AppError::Runtime)
    }

    /// Moves the footer settings menu's selection.
    pub fn move_settings_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_settings_menu(step)
    }

    /// Closes the footer settings menu.
    pub fn close_settings_menu(&self) {
        self.providers.runtime.close_settings_menu();
    }

    /// Opens the footer statusline menu.
    pub fn open_statusline_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.open_statusline_menu().map_err(AppError::Runtime)
    }

    /// Moves the footer statusline menu's selection.
    pub fn move_statusline_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_statusline_menu(step)
    }

    /// Closes the footer statusline menu.
    pub fn close_statusline_menu(&self) {
        self.providers.runtime.close_statusline_menu();
    }

    /// Opens the footer workspace menu.
    pub fn open_workspace_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.open_workspace_menu().map_err(AppError::Runtime)
    }

    /// Moves the footer workspace menu's selection.
    pub fn move_workspace_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_workspace_menu(step)
    }

    /// Closes the footer workspace menu.
    pub fn close_workspace_menu(&self) {
        self.providers.runtime.close_workspace_menu();
    }

    /// Opens the footer MCP menu.
    pub fn open_mcp_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.open_mcp_menu().map_err(AppError::Runtime)
    }

    /// Moves the footer MCP menu's selection.
    pub fn move_mcp_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_mcp_menu(step)
    }

    /// Closes the footer MCP menu.
    pub fn close_mcp_menu(&self) {
        self.providers.runtime.close_mcp_menu();
    }

    /// Opens the footer `/help` menu.
    pub fn open_help_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.open_help_menu().map_err(AppError::Runtime)
    }

    /// Moves the footer `/help` menu's selection.
    pub fn move_help_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_help_menu(step)
    }

    /// Closes the footer `/help` menu.
    pub fn close_help_menu(&self) {
        self.providers.runtime.close_help_menu();
    }

    /// Opens the footer skills menu.
    pub fn open_skills_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.open_skills_menu().map_err(AppError::Runtime)
    }

    /// Moves the footer skills menu's selection.
    pub fn move_skills_menu(&self, step: MenuStep) -> bool {
        self.providers.runtime.move_skills_menu(step)
    }

    /// Closes the footer skills menu.
    pub fn close_skills_menu(&self) {
        self.providers.runtime.close_skills_menu();
    }

    /// Opens the footer usage dashboard menu.
    pub fn open_usage_menu(&self) {
        self.providers.runtime.open_usage_menu();
    }

    /// Closes the footer usage dashboard menu.
    pub fn close_usage_menu(&self) {
        self.providers.runtime.close_usage_menu();
    }

    /// Creates detached presentation state for one resume.
    pub fn begin_resume_projection(&self) -> Result<ResumeProjection, AppError> {
        self.providers
            .runtime
            .begin_resume_projection()
            .map_err(AppError::Runtime)
    }

    /// Publishes a completed detached resume projection.
    pub fn install_resume_projection(&self, projection: ResumeProjection) -> Result<(), AppError> {
        self.providers
            .runtime
            .install_resume_projection(projection)
            .map_err(AppError::Runtime)
    }

    /// Classifies a historical tool call for replay presentation.
    #[must_use]
    pub fn historical_tool_activity_kind(&self, call: &ToolCall) -> ToolActivityKind {
        self.providers.runtime.historical_tool_activity_kind(call)
    }

    /// Commits the frame that anchors startup resume replay.
    pub fn commit_startup_resume_replay_anchor(&self) -> Result<(), AppError> {
        self.flush_requested_frame()
    }

    /// Persists the resume view after its frame is committed.
    pub fn persist_resume_view_after_frame(&self) {
        self.providers.runtime.persist_resume_view_after_frame();
    }

    /// Flushes the final frame required by direct-terminal shutdown.
    pub fn flush_direct_terminal_shutdown_outcome(&self) -> Result<(), AppError> {
        self.flush_requested_frame()
    }

    /// Snapshots and queues a prompt with skill and optional review state.
    pub async fn snapshot_and_queue_prompt_with_skill_bindings(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
        review_draft: Option<&QueueReviewDraft>,
    ) -> Result<bool, AppError> {
        self.snapshot_and_queue_prompt(prompt, skill_spans, review_draft, None)
            .await
    }

    /// Queues a persisted recovery checkpoint and synchronizes worker presentation.
    pub async fn queue_recovery_checkpoint(&self, checkpoint: &RecoveryCheckpoint) -> Result<bool, AppError> {
        let queued = self
            .snapshot_and_queue_prompt(&checkpoint.user.text, &[], None, Some(checkpoint))
            .await?;
        if queued {
            self.providers.runtime.sync_worker_after_prompt_queue();
        }
        Ok(queued)
    }

    /// Installs the MCP runtime prepared during application startup.
    pub fn install_initial_mcp_runtime(&self, runtime: Option<McpRuntimeToken>) {
        self.providers.runtime.install_initial_mcp_runtime(runtime);
    }

    /// Acquires the currently published MCP runtime generation.
    #[must_use]
    pub fn acquire_mcp_runtime(&self) -> Option<McpRuntimeToken> {
        self.providers.runtime.acquire_mcp_runtime()
    }

    /// Snapshots MCP models and tools under one permission policy.
    pub fn snapshot_mcp_model_catalog(
        &self,
        policy: PermissionPolicySnapshot,
        include_ask_deferred: bool,
    ) -> Result<McpModelCatalog, AppError> {
        self.providers
            .runtime
            .snapshot_mcp_model_catalog(policy, include_ask_deferred)
            .map_err(AppError::Runtime)
    }

    /// Waits until every required MCP server has settled.
    pub async fn wait_for_required_mcp(&self) -> Result<Option<String>, AppError> {
        self.providers
            .runtime
            .wait_for_required_mcp()
            .await
            .map_err(AppError::Runtime)
    }

    /// Starts a transactional MCP runtime reload.
    pub async fn begin_mcp_reload(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .begin_mcp_reload()
            .await
            .map_err(AppError::Runtime)
    }

    /// Takes one completed background MCP reload result.
    pub fn take_mcp_reload_completion(&self) -> Result<Option<McpReloadCompletion>, AppError> {
        self.providers
            .runtime
            .take_mcp_reload_completion()
            .map_err(AppError::Runtime)
    }

    /// Takes one completed background MCP authentication result.
    pub fn take_mcp_authentication_completion(&self) -> Result<Option<McpAuthenticationCompletion>, AppError> {
        self.providers
            .runtime
            .take_mcp_authentication_completion()
            .map_err(AppError::Runtime)
    }

    /// Starts discovery for deferred MCP servers.
    pub fn start_mcp_discovery(&self) {
        self.providers.runtime.start_mcp_discovery();
    }

    fn effective_tool_set(&self) -> ToolSetSelection {
        if Self::HOST_PROFILE.allows(Capability::Tools) {
            ToolSetSelection::Full
        } else if self.workspace_host_info().is_some() {
            ToolSetSelection::BrowserWorkspace
        } else {
            ToolSetSelection::Browser
        }
    }

    /// Returns the tool registry family selected for this host.
    #[must_use]
    pub fn tool_registry(&self) -> ToolSetSelection {
        self.effective_tool_set()
    }

    /// Returns the tool advertisement family selected for this host.
    #[must_use]
    pub fn tool_advertisement_set(&self) -> ToolSetSelection {
        self.effective_tool_set()
    }

    /// Whether an MCP tool is visible through the supplied access.
    #[must_use]
    pub fn has_mcp_tool(&self, name: &str, access: McpAccess) -> bool {
        self.providers.runtime.has_mcp_tool(name, access)
    }

    /// Validates one MCP tool invocation.
    pub fn validate_mcp_tool(
        &self,
        name: &str,
        arguments_json: &str,
        access: McpAccess,
    ) -> Result<McpValidation, AppError> {
        self.providers
            .runtime
            .validate_mcp_tool(name, arguments_json, access)
            .map_err(AppError::Runtime)
    }

    /// Calls one MCP tool.
    pub async fn call_mcp_tool(
        &self,
        name: &str,
        arguments_json: &str,
        max_result_bytes: usize,
        access: McpAccess,
    ) -> Result<Option<McpCallResult>, AppError> {
        self.providers
            .runtime
            .call_mcp_tool(name, arguments_json, max_result_bytes, access)
            .await
            .map_err(AppError::Runtime)
    }

    /// Searches the MCP tool catalog.
    pub fn search_mcp_tools(
        &self,
        query: &str,
        limit: usize,
        policy: PermissionPolicySnapshot,
        access: McpAccess,
    ) -> Result<McpSearchResult, AppError> {
        self.providers
            .runtime
            .search_mcp_tools(query, limit, policy, access)
            .map_err(AppError::Runtime)
    }

    /// Reads one MCP tool schema.
    pub fn mcp_tool_schema_json(
        &self,
        name: &str,
        policy: PermissionPolicySnapshot,
        access: McpAccess,
    ) -> Result<Option<McpToolSchema>, AppError> {
        self.providers
            .runtime
            .mcp_tool_schema_json(name, policy, access)
            .map_err(AppError::Runtime)
    }

    /// Renders detailed MCP server and tool health.
    pub fn list_mcp_servers_and_tools(&self) -> Result<String, AppError> {
        self.providers
            .runtime
            .list_mcp_servers_and_tools()
            .map_err(AppError::Runtime)
    }

    /// Renders compact MCP server health.
    pub fn summarize_mcp_servers(&self) -> Result<String, AppError> {
        self.providers
            .runtime
            .summarize_mcp_servers()
            .map_err(AppError::Runtime)
    }

    /// Snapshots MCP tool names admitted by the live application policy.
    pub fn snapshot_mcp_tool_names(&self) -> Result<Vec<String>, AppError> {
        self.providers
            .runtime
            .snapshot_mcp_tool_names()
            .map_err(AppError::Runtime)
    }

    /// Snapshots a child-scoped view of MCP servers and tools.
    pub fn snapshot_mcp_access_view(
        &self,
        owner_id: &str,
        parent_id: &str,
        policy: PermissionPolicySnapshot,
        features_visible: bool,
    ) -> Result<Option<McpAccessView>, AppError> {
        self.providers
            .runtime
            .snapshot_mcp_access_view(owner_id, parent_id, policy, features_visible)
            .map_err(AppError::Runtime)
    }

    /// Copies one published MCP tool definition when the caller's binding may be stale.
    pub fn snapshot_mcp_definition(&self, name: &str, known: McpToolBinding) -> Result<DefinitionSnapshot, AppError> {
        self.providers
            .runtime
            .snapshot_mcp_definition(name, known)
            .map_err(AppError::Runtime)
    }

    /// Builds the gateway projection under the application's current policy.
    pub fn snapshot_gateway_tool_projection(
        &self,
        permission_mode: PermissionMode,
    ) -> Result<GatewayToolProjection, AppError> {
        self.snapshot_gateway_tool_projection_for_rules(permission_mode, PermissionPolicySnapshot::default())
    }

    /// Builds a gateway projection under one child permission snapshot.
    pub fn snapshot_subagent_gateway_tool_projection(
        &self,
        permission_mode: PermissionMode,
        policy: PermissionPolicySnapshot,
    ) -> Result<GatewayToolProjection, AppError> {
        self.snapshot_gateway_tool_projection_for_rules(permission_mode, policy)
    }

    fn snapshot_gateway_tool_projection_for_rules(
        &self,
        permission_mode: PermissionMode,
        policy: PermissionPolicySnapshot,
    ) -> Result<GatewayToolProjection, AppError> {
        self.providers
            .runtime
            .snapshot_gateway_tool_projection(self.tool_advertisement_set(), permission_mode, policy)
            .map_err(AppError::Runtime)
    }

    /// Projects the tool context captured for one subagent admission.
    #[must_use]
    pub fn subagent_tool_context_for_admission(&self, admission: &SubagentAdmission) -> SubagentToolContext {
        self.providers.runtime.subagent_tool_context_for_admission(admission)
    }

    /// Runs one queued subagent child turn.
    pub async fn run_subagent_child(
        &self,
        admission: &SubagentAdmission,
        message: &str,
    ) -> Result<SubagentRunOutcome, AppError> {
        self.providers
            .runtime
            .run_subagent_child(admission, message)
            .await
            .map_err(AppError::Runtime)
    }

    /// Reloads skills visible from the application's configured roots.
    pub fn reload_skills(&self) -> Result<(), AppError> {
        self.providers.runtime.reload_skills().map_err(AppError::Runtime)
    }

    /// Adds one session-local tool grant.
    pub fn allow_tool_for_session(&self, tool_name: &str, target_path: &str) -> Result<(), AppError> {
        self.providers
            .runtime
            .allow_tool_for_session(tool_name, target_path)
            .map_err(AppError::Runtime)
    }

    /// Returns the automatic permission reviewer selected by this host.
    #[must_use]
    pub fn permission_reviewer_provider(&self) -> Option<PermissionReviewerProvider> {
        self.providers.runtime.permission_reviewer_provider()
    }

    /// Describes an active tool call.
    pub fn describe_tool_action(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.providers
            .runtime
            .describe_tool_action(call, file_display_path, advertised_dynamic_tool_names)
            .map_err(AppError::Runtime)
    }

    /// Describes an active tool call under an explicit dynamic-tool projection.
    pub fn describe_tool_action_with_advertised(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.describe_tool_action(call, file_display_path, advertised_dynamic_tool_names)
    }

    /// Describes a completed tool call.
    pub fn describe_tool_action_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.providers
            .runtime
            .describe_tool_action_completed(call, file_display_path, advertised_dynamic_tool_names)
            .map_err(AppError::Runtime)
    }

    /// Describes a completed tool call under an explicit dynamic-tool projection.
    pub fn describe_tool_action_completed_with_advertised(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.describe_tool_action_completed(call, file_display_path, advertised_dynamic_tool_names)
    }

    /// Describes a denied tool call.
    pub fn describe_tool_action_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.providers
            .runtime
            .describe_tool_action_denied(call, file_display_path, label, advertised_dynamic_tool_names)
            .map_err(AppError::Runtime)
    }

    /// Describes a denied tool call under an explicit dynamic-tool projection.
    pub fn describe_tool_action_denied_with_advertised(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.describe_tool_action_denied(call, file_display_path, label, advertised_dynamic_tool_names)
    }

    /// Runs the ordinary interactive permission ladder.
    pub fn request_tool_permission_sync<'request>(
        &self,
        request: ToolPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, AppError> {
        self.providers
            .runtime
            .request_tool_permission_sync(request)
            .map_err(AppError::Runtime)
    }

    /// Runs the ordinary permission ladder with its explicit tool projection.
    pub fn request_tool_permission_sync_with_advertised<'request>(
        &self,
        request: ToolPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, AppError> {
        self.request_tool_permission_sync(request)
    }

    /// Runs permission admission for a prepared file mutation.
    pub fn request_prepared_file_mutation_permission_sync_with_advertised<'request>(
        &self,
        request: PreparedFileMutationPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, AppError> {
        self.providers
            .runtime
            .request_prepared_file_mutation_permission_sync(request)
            .map_err(AppError::Runtime)
    }

    /// Validates one call before permission admission.
    pub fn validate_tool_call(&self, call: &ToolCall) -> Result<ToolCallValidationResult, AppError> {
        self.providers
            .runtime
            .validate_tool_call(call)
            .map_err(AppError::Runtime)
    }

    /// Returns why a registered tool cannot run on the current host.
    pub fn check_tool_availability(&self, call: &ToolCall) -> Result<Option<String>, AppError> {
        self.providers
            .runtime
            .check_tool_availability(call)
            .map_err(AppError::Runtime)
    }

    /// Resolves the permission target for one call.
    pub fn permission_target_for_call(
        &self,
        call: &ToolCall,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.providers
            .runtime
            .permission_target_for_call(call, advertised_dynamic_tool_names)
            .map_err(AppError::Runtime)
    }

    /// Resolves the permission target under an explicit dynamic-tool projection.
    pub fn permission_target_for_call_with_advertised(
        &self,
        call: &ToolCall,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, AppError> {
        self.permission_target_for_call(call, advertised_dynamic_tool_names)
    }

    /// Prepares the durable permission-state action represented by one call.
    pub fn prepare_permission_state_action(&self, call: &ToolCall) -> Result<PermissionStateAction, AppError> {
        self.providers
            .runtime
            .prepare_permission_state_action(call)
            .map_err(AppError::Runtime)
    }

    /// Writes and toggles the current subagent-manager snapshot.
    pub fn write_subagent_snapshot(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_subagent_snapshot()
            .map_err(AppError::Runtime)
    }

    /// Refreshes the manager projection after an ordinary state change.
    pub fn refresh_subagent_manager_projection(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .refresh_subagent_manager_projection()
            .map_err(AppError::Runtime)
    }

    /// Refreshes the manager projection immediately after session installation.
    pub fn refresh_subagent_manager_projection_now(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .refresh_subagent_manager_projection_now()
            .map_err(AppError::Runtime)
    }

    /// Acknowledges the selected child in the manager projection.
    pub fn acknowledge_subagent_manager_selection(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .acknowledge_subagent_manager_selection()
            .map_err(AppError::Runtime)
    }

    /// Acknowledges a visible child before the manager closes.
    pub fn acknowledge_visible_subagent_child_before_close(&self) {
        self.providers.runtime.acknowledge_visible_subagent_child_before_close();
    }

    /// Fetches model identifiers directly from the selected catalog.
    pub fn fetch_model_ids(&self) -> Result<Vec<ModelId>, AppError> {
        self.providers.runtime.fetch_model_ids().map_err(AppError::Runtime)
    }

    /// Starts model-cache warmup when current host state permits it.
    pub fn start_model_cache_warmup(&self) {
        self.providers.runtime.start_model_cache_warmup();
    }

    /// Ensures model-cache warmup has been requested.
    pub fn ensure_model_cache(&self) {
        self.start_model_cache_warmup();
    }

    /// Whether a model-cache load is currently running.
    #[must_use]
    pub fn is_model_cache_loading(&self) -> bool {
        self.providers.runtime.is_model_cache_loading()
    }

    /// Whether the last model-cache load failed without a usable snapshot.
    #[must_use]
    pub fn is_model_cache_failed(&self) -> bool {
        self.providers.runtime.is_model_cache_failed()
    }

    /// Snapshots cached model identifiers in catalog order.
    #[must_use]
    pub fn snapshot_cached_model_ids(&self) -> Option<Vec<ModelId>> {
        self.providers.runtime.snapshot_cached_model_ids()
    }

    /// Resolves capabilities from the currently available catalog snapshot.
    #[must_use]
    pub fn resolved_model_capabilities(&self, model: &ModelId) -> Capabilities {
        self.providers.runtime.resolved_model_capabilities(model)
    }

    /// Resolves capabilities required before constructing a provider request.
    pub fn resolve_model_capabilities_for_request(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.providers.runtime.resolve_model_capabilities_for_request(model)
    }

    /// Starts the initial workspace file-index load.
    pub async fn start_file_index(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .start_file_index()
            .await
            .map_err(AppError::Runtime)
    }

    /// Returns file completions from the workspace index or an explicit path.
    pub async fn file_completions(&self, query: &str, limit: usize) -> Result<Vec<FileCompletion>, AppError> {
        self.providers
            .runtime
            .file_completions(query, limit)
            .await
            .map_err(AppError::Runtime)
    }

    /// Whether a completion query depends on the workspace index.
    #[must_use]
    pub fn file_completions_depend_on_index(&self, query: &str) -> bool {
        self.providers.runtime.file_completions_depend_on_index(query)
    }

    /// Whether the workspace file index is loading.
    #[must_use]
    pub fn is_file_index_loading(&self) -> bool {
        self.providers.runtime.file_index_state() == IndexState::Loading
    }

    /// Whether the last workspace file-index load failed.
    #[must_use]
    pub fn is_file_index_failed(&self) -> bool {
        self.providers.runtime.file_index_state() == IndexState::Failed
    }

    /// Rebuilds the workspace file index.
    pub async fn refresh_file_index(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .refresh_file_index()
            .await
            .map_err(AppError::Runtime)
    }

    /// Snapshots the additional-directory state.
    #[must_use]
    pub fn workspace_access(&self) -> WorkspaceAccess {
        self.providers.runtime.workspace_access()
    }

    /// Snapshots the workspace roots reachable right now.
    #[must_use]
    pub fn workspace_access_scope(&self) -> AccessScope {
        self.providers.runtime.workspace_access_scope()
    }

    /// Replaces workspace access without rebuilding the index.
    pub fn adopt_workspace_access(&self, access: WorkspaceAccess) {
        self.providers.runtime.adopt_workspace_access(access);
    }

    /// Installs workspace access and rebuilds the index when its scope changed.
    pub async fn install_workspace_access(&self, access: WorkspaceAccess) -> Result<bool, AppError> {
        self.providers
            .runtime
            .install_workspace_access(access)
            .await
            .map_err(AppError::Runtime)
    }

    /// Rechecks additional-directory availability.
    pub async fn refresh_workspace_access(&self) -> Result<bool, AppError> {
        self.providers
            .runtime
            .refresh_workspace_access()
            .await
            .map_err(AppError::Runtime)
    }

    /// Whether a file completion still has the kind it was offered as.
    #[must_use]
    pub async fn is_current_file_completion(&self, query: &str, path: &str, kind: CandidateKind) -> bool {
        self.providers
            .runtime
            .is_current_file_completion(query, path, kind)
            .await
    }

    /// Returns cached model completions after requesting cache warmup.
    #[must_use]
    pub fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId> {
        self.ensure_model_cache();
        self.providers.runtime.model_completions(query, limit)
    }

    /// Returns an exact cached model after requesting cache warmup.
    #[must_use]
    pub fn catalog_model_completion(&self, model: &str) -> Option<ModelId> {
        self.ensure_model_cache();
        self.providers.runtime.catalog_model_completion(model)
    }

    /// Queues text for interactive presentation.
    pub async fn push_text(&self, text: &str) -> Result<(), AppError> {
        self.providers.runtime.push_text(text).map_err(AppError::Runtime)?;
        if Self::HOST_PROFILE == RuntimeProfile::WASM {
            self.cooperative_transport_pulse().await?;
        }
        Ok(())
    }

    /// Runs one prompt already admitted from the worker queue.
    pub async fn process_queued_prompt(&self, prompt: QueuedPrompt) -> Result<(), TurnExecutionError> {
        let _context_turn_lease = self
            .providers
            .context
            .begin_context_turn(self.context_runtime.turn(prompt.turn_id));
        self.providers.runtime.process_queued_prompt(prompt).await
    }

    /// Resolves the display target for one tool action.
    #[must_use]
    pub fn resolve_tool_action_display_target(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
    ) -> Option<String> {
        self.providers
            .runtime
            .resolve_tool_action_display_target(call, file_display_path)
    }

    /// Returns one provider catalog label for `provider`.
    #[must_use]
    pub fn provider_catalog(&self, provider: ProviderId) -> Option<String> {
        self.providers.runtime.provider_catalog(provider)
    }

    /// Whether fast mode is bound to the active model selection.
    #[must_use]
    pub fn fast_mode_model_bound(&self) -> bool {
        self.providers.runtime.fast_mode_model_bound()
    }

    /// Completes one paced prompt and releases queued notification presentation.
    pub fn finish_prompt_presentation(
        &self,
        finished: FinishedPrompt,
    ) -> Result<trogonai_harness_tui::assistant_pacer::FinishResult<AppError>, AppError> {
        self.pacer_finish(finished)?;
        Ok(trogonai_harness_tui::assistant_pacer::FinishResult::Committed)
    }

    /// Executes one admitted tool call.
    pub async fn execute_tool_call(
        &self,
        request: ToolExecutionRequest<'_>,
    ) -> Result<ToolExecutionResult, ToolRunError> {
        if !Self::HOST_PROFILE.allows(Capability::Tools) && self.workspace_host_info().is_none() {
            return Ok(ToolExecutionResult::unavailable_host());
        }
        self.providers.runtime.execute_tool_call(request).await
    }

    /// Executes one admitted tool call under its captured advertisement.
    pub async fn execute_tool_call_with_advertised(
        &self,
        request: ToolExecutionRequest<'_>,
    ) -> Result<ToolExecutionResult, ToolRunError> {
        self.execute_tool_call(request).await
    }

    /// Formats a tool failure for the next model request.
    #[must_use]
    pub fn format_tool_execution_error_for_agent(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        trogonai_harness_agent::app_process_runtime::format_tool_execution_error(tool_name, error)
    }

    /// Appends transient runtime context to one model request.
    pub async fn append_runtime_context_message(&self, messages: &mut Vec<Message>) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_runtime_context_message(messages)
            .await
            .map_err(AppError::Runtime)
    }

    /// Appends static application context to one model request.
    pub fn append_static_context_message(&self, messages: &mut Vec<Message>) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_static_context_message(messages)
            .map_err(AppError::Runtime)
    }

    /// Writes raw transcript text.
    pub fn write_transcript(&self, text: &[u8], record: bool) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_transcript(text, record)
            .map_err(AppError::Runtime)
    }

    /// Writes classified raw transcript text.
    pub fn write_transcript_classified(&self, text: &[u8], record: bool, class: RawEntryClass) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_transcript_classified(text, record, class)
            .map_err(AppError::Runtime)
    }

    /// Writes one completed tool status.
    pub fn write_completed_tool_status(
        &self,
        kind: ToolOutcomeKind,
        text: &[u8],
        record: bool,
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_completed_tool_status(kind, text, record)
            .map_err(AppError::Runtime)
    }

    /// Writes one completed tool status and returns its retained identity.
    pub fn write_completed_tool_status_returning_entry_id(
        &self,
        kind: ToolOutcomeKind,
        text: &[u8],
        record: bool,
    ) -> Result<u32, AppError> {
        self.providers
            .runtime
            .write_completed_tool_status_returning_entry_id(kind, text, record)
            .map_err(AppError::Runtime)
    }

    /// Attaches completed historical detail to a retained status.
    pub fn attach_historical_tool_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        result: &PersistedToolResult,
    ) -> Result<(), AppError> {
        let activity_kind = self.historical_tool_activity_kind(call);
        self.providers
            .runtime
            .attach_historical_tool_detail(entry_id, call, activity_kind, result)
            .map_err(AppError::Runtime)
    }

    /// Attaches completed historical detail with a lifecycle identity.
    pub fn attach_historical_tool_detail_with_lifecycle(
        &self,
        entry_id: u32,
        call: &ToolCall,
        result: &PersistedToolResult,
        lifecycle_id: &ToolLifecycleId,
    ) -> Result<(), AppError> {
        let activity_kind = self.historical_tool_activity_kind(call);
        self.providers
            .runtime
            .attach_historical_tool_detail_with_lifecycle(entry_id, call, activity_kind, result, lifecycle_id)
            .map_err(AppError::Runtime)
    }

    /// Attaches completed historical detail after command output.
    pub fn attach_historical_tool_detail_after_command_output(
        &self,
        entry_id: u32,
        call: &ToolCall,
        result: &PersistedToolResult,
    ) -> Result<(), AppError> {
        let activity_kind = self.historical_tool_activity_kind(call);
        self.providers
            .runtime
            .attach_historical_tool_detail_after_command_output(entry_id, call, activity_kind, result)
            .map_err(AppError::Runtime)
    }

    /// Renders and appends historical question answers.
    pub fn write_historical_question_resolution(&self, answers: &[QuestionAnswer]) -> Result<u32, AppError> {
        let text = self.prepare_historical_question_resolution(answers);
        self.providers
            .runtime
            .append_replaceable_transcript_line(text.as_bytes())
            .map_err(AppError::Runtime)
    }

    /// Renders historical question answers for deferred installation.
    #[must_use]
    pub fn prepare_historical_question_resolution(&self, answers: &[QuestionAnswer]) -> String {
        trogonai_harness_render::question_ui::compose_resolved_question_answers(
            answers,
            self.terminal_columns,
            &RenderTheme::default(),
        )
    }

    /// Attaches a historical call for which no result was retained.
    pub fn attach_historical_tool_call_without_result(&self, entry_id: u32, call: &ToolCall) -> Result<(), AppError> {
        self.providers
            .runtime
            .attach_historical_tool_call_without_result(entry_id, call)
            .map_err(AppError::Runtime)
    }

    /// Associates historical tool detail with command output.
    pub fn attach_historical_command_output(&self, entry_id: u32) {
        self.providers.runtime.attach_historical_command_output(entry_id);
    }

    /// Attaches a historical command that ended through cancellation.
    pub fn attach_historical_cancelled_command_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        command_artifact_handle: Option<&str>,
        replayed_output: bool,
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .attach_historical_cancelled_command_detail(entry_id, call, command_artifact_handle, replayed_output)
            .map_err(AppError::Runtime)
    }

    /// Appends a replaceable raw transcript line.
    pub fn append_replaceable_transcript_line(&self, text: &[u8]) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_replaceable_transcript_line(text)
            .map_err(AppError::Runtime)
    }

    /// Appends a classified replaceable raw transcript line.
    pub fn append_replaceable_transcript_line_classified(
        &self,
        text: &[u8],
        class: RawEntryClass,
    ) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_replaceable_transcript_line_classified(text, class)
            .map_err(AppError::Runtime)
    }

    /// Appends a replaceable raw line without cursor or paint effects.
    pub fn append_replaceable_transcript_line_silent(&self, text: &[u8]) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_replaceable_transcript_line_silent(text)
            .map_err(AppError::Runtime)
    }

    /// Appends a classified replaceable line without cursor or paint effects.
    pub fn append_replaceable_transcript_line_silent_classified(
        &self,
        text: &[u8],
        class: RawEntryClass,
    ) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_replaceable_transcript_line_silent_classified(text, class)
            .map_err(AppError::Runtime)
    }

    /// Replaces the active trailing transcript line.
    pub fn replace_trailing_transcript_line(&self, text: &[u8]) -> Result<bool, AppError> {
        self.providers
            .runtime
            .replace_trailing_transcript_line(text)
            .map_err(AppError::Runtime)
    }

    /// Replaces the active trailing line without cursor or paint effects.
    pub fn replace_trailing_transcript_line_silent(&self, text: &[u8]) -> Result<bool, AppError> {
        self.providers
            .runtime
            .replace_trailing_transcript_line_silent(text)
            .map_err(AppError::Runtime)
    }

    /// Writes one semantic notice.
    pub fn write_domain_notice(&self, notice: SemanticNotice, record: bool) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_domain_notice(notice, record)
            .map_err(AppError::Runtime)
    }

    /// Appends one immutable semantic notice.
    pub fn append_domain_notice(&self, notice: SemanticNotice) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_domain_notice(notice)
            .map_err(AppError::Runtime)
    }

    /// Appends one replaceable semantic notice.
    pub fn append_replaceable_domain_notice(&self, notice: SemanticNotice) -> Result<u32, AppError> {
        self.providers
            .runtime
            .append_replaceable_domain_notice(notice)
            .map_err(AppError::Runtime)
    }

    /// Replaces one retained semantic notice.
    pub fn replace_domain_notice(&self, entry_id: u32, notice: SemanticNotice) -> Result<bool, AppError> {
        self.providers
            .runtime
            .replace_domain_notice(entry_id, notice)
            .map_err(AppError::Runtime)
    }

    /// Writes one command-output chunk.
    pub fn write_command_output_chunk(
        &self,
        stream: CommandOutputStream,
        text: &[u8],
        record: bool,
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_command_output_chunk(stream, text, record)
            .map_err(AppError::Runtime)
    }

    /// Writes one command-output chunk associated with a lifecycle.
    pub fn write_command_output_chunk_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: CommandOutputStream,
        text: &[u8],
        record: bool,
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .write_command_output_chunk_for_lifecycle(lifecycle_id, stream, text, record)
            .map_err(AppError::Runtime)
    }

    /// Flushes the active command-output summary.
    pub fn flush_command_output_summary(&self, record: bool) -> Result<(), AppError> {
        self.providers
            .runtime
            .flush_command_output_summary(record)
            .map_err(AppError::Runtime)
    }

    /// Flushes the matching lifecycle's command-output summary.
    pub fn flush_command_output_summary_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        record: bool,
    ) -> Result<(), AppError> {
        self.providers
            .runtime
            .flush_command_output_summary_for_lifecycle(lifecycle_id, record)
            .map_err(AppError::Runtime)
    }

    /// Formats one file change restored from persistence.
    pub fn prepare_persisted_file_diff(
        &self,
        presentation: &CommittedFilePresentation,
    ) -> Result<DiffEntryPayload, AppError> {
        let theme = RenderTheme::default();
        let styles = FormatStyles::default()
            .with_line_colors(
                &theme.diff_added_style,
                &theme.diff_removed_style,
                &theme.statusline_style,
            )
            .with_marker_accents(&theme.diff_added_marker_style, &theme.diff_removed_marker_style)
            .with_reset(RESET_STYLE);
        format_persisted_change_payload(presentation, &styles).map_err(|error| AppError::Runtime(error.to_string()))
    }

    /// Registers and emits one rendered diff block.
    pub fn register_and_emit_diff_block(&self, payload: DiffEntryPayload) -> Result<(), AppError> {
        self.providers
            .runtime
            .register_and_emit_diff_block(payload)
            .map_err(AppError::Runtime)
    }

    /// Returns a full-transcript diff resolver bound to this application.
    #[must_use]
    pub const fn full_transcript_diff_resolver(&self) -> AppFullDiffResolver<'_, 'host> {
        AppFullDiffResolver { app: self }
    }

    fn full_diff_for_marker(&self, id: u32) -> Option<&[u8]> {
        self.providers.runtime.full_diff_for_marker(id)
    }

    fn has_full_diff_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool {
        self.providers.runtime.has_full_diff_for_lifecycle(lifecycle_id)
    }

    /// Returns the active session sidecar capability.
    #[must_use]
    pub fn full_transcript_sidecar_capability(&self) -> Option<&SessionChildCapability> {
        self.providers.runtime.full_transcript_sidecar_capability()
    }

    /// Emits one paced assistant chunk.
    pub fn pacer_emit(&self, text: &[u8]) -> Result<(), AppError> {
        self.providers.runtime.pacer_emit(text).map_err(AppError::Runtime)
    }

    /// Appends one complete assistant table.
    pub fn append_assistant_table(&self, table: TablePayload) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_assistant_table(table)
            .map_err(AppError::Runtime)
    }

    /// Appends one complete assistant code block.
    pub fn append_assistant_code_block(&self, block: CodeBlockPayload) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_assistant_code_block(block)
            .map_err(AppError::Runtime)
    }

    /// Appends one assistant thematic rule.
    pub fn append_assistant_thematic_rule(&self) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_assistant_thematic_rule()
            .map_err(AppError::Runtime)
    }

    /// Appends one turn directly to session history.
    pub fn append_history_turn(&self, turn: HistoryTurn) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_history_turn(turn)
            .map_err(AppError::Runtime)
    }

    /// Persists a patch to runtime preferences.
    pub fn persist_runtime_preferences(
        &self,
        patch: SessionPreferencePatch,
    ) -> Result<PreferenceCommitResult, AppError> {
        self.providers
            .runtime
            .persist_runtime_preferences(patch)
            .map_err(AppError::Runtime)
    }

    /// Appends one finished prompt and its retained summary.
    pub fn append_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), AppError> {
        self.providers
            .runtime
            .append_finished_prompt(finished)
            .map_err(AppError::Runtime)
    }

    /// Completes one paced prompt and releases queued notification presentation.
    pub fn pacer_finish(&self, finished: FinishedPrompt) -> Result<(), AppError> {
        self.append_finished_prompt(finished)?;
        self.notification_presentation_finished();
        Ok(())
    }

    /// Returns assistant-pacer callbacks bound to this application.
    #[must_use]
    pub const fn pacer_callbacks(&self) -> AppPacerCallbacks<'_, 'host> {
        AppPacerCallbacks { app: self }
    }

    fn monotonic_elapsed(&self) -> Duration {
        self.providers.runtime.monotonic_elapsed()
    }

    fn terminal_decode_context(&self) -> TerminalDecodeContext {
        let millis = self.monotonic_elapsed().as_millis();
        TerminalDecodeContext {
            now: UnixMillis::new(i64::try_from(millis).unwrap_or(i64::MAX)),
            paste_active: self.terminal_paste_active(),
            cancel_pending: false,
            question_freeform_selected: self.providers.runtime.question_freeform_selected(),
        }
    }

    fn replay_native_clear_probe_input(&mut self) -> Result<(), AppError> {
        let retained = self.terminal_input_runtime.native_clear_probe.settle().to_vec();
        self.terminal_input_runtime.native_clear_probe.clear_settled_input();
        for byte in retained {
            self.handle_terminal_input_byte(byte)?;
            if self.exit_requested {
                break;
            }
        }
        Ok(())
    }

    fn handle_terminal_input_byte(&mut self, byte: u8) -> Result<(), AppError> {
        let ingress = self
            .terminal_input_runtime
            .decode_terminal_byte(byte, self.terminal_decode_context());
        self.route_terminal_input_ingress(ingress)
    }

    fn route_terminal_input_ingress(&mut self, initial: TerminalInputIngress) -> Result<(), AppError> {
        let mut ingress = initial;
        loop {
            if let Some(event) = ingress.event() {
                match event {
                    TerminalInputEvent::PasteByte(byte) if self.providers.runtime.model_menu_active() => {
                        self.type_into_model_menu(byte)?;
                    }
                    TerminalInputEvent::PasteByte(byte) => {
                        self.route_active_paste_transport_byte(byte)?;
                    }
                    TerminalInputEvent::Raw(raw) => self.handle_raw_terminal_input(raw)?,
                    TerminalInputEvent::Action(decoded) => {
                        self.handle_decoded_terminal_action(decoded)?;
                    }
                }
            }
            let Some(replay) = ingress.replay_byte_after_routing() else {
                return Ok(());
            };
            ingress = self
                .terminal_input_runtime
                .decode_terminal_byte(replay, self.terminal_decode_context());
        }
    }

    fn handle_raw_terminal_input(&mut self, raw: RawTerminalInput) -> Result<(), AppError> {
        if self.route_open_full_transcript_byte(raw.byte)? {
            return Ok(());
        }
        if raw.byte == crate::app_input_runtime::CTRL_G_UPGRADE_BYTE {
            return futures_executor::block_on(self.apply_ready_upgrade_shortcut());
        }
        self.providers
            .runtime
            .cancel_upgrade_confirmation()
            .map_err(AppError::Runtime)?;
        if self
            .providers
            .runtime
            .route_question_byte(raw.byte, raw.question_action)
            .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if self
            .providers
            .runtime
            .route_approval_byte(raw.byte)
            .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        self.handle_composer_byte(raw.byte)
    }

    /// Gives an open full transcript first claim on a raw byte.
    ///
    /// Returns `true` when the byte is spent. Nothing but the transcript is on
    /// screen while it is open, so a byte it has no use for is dropped rather
    /// than editing a composer or menu the person cannot see. An approval is the
    /// exception: it keeps its input, because it is what closes the transcript.
    fn route_open_full_transcript_byte(&mut self, byte: u8) -> Result<bool, AppError> {
        let runtime = self.providers.runtime;
        let mut handler = FullTranscriptInput { runtime };
        if FullTranscriptRuntime::route_byte(&mut handler, byte).map_err(AppError::Runtime)? {
            return Ok(true);
        }
        Ok(runtime.full_transcript_screen_active() && !runtime.approval_prompt_active())
    }

    /// Gives an open full transcript first claim on a decoded action, under the
    /// same rule as [`Self::route_open_full_transcript_byte`].
    fn route_open_full_transcript_action(&mut self, action: InputAction) -> Result<bool, AppError> {
        let runtime = self.providers.runtime;
        let mut handler = FullTranscriptInput { runtime };
        if FullTranscriptRuntime::route_action(&mut handler, action).map_err(AppError::Runtime)? {
            return Ok(true);
        }
        Ok(runtime.full_transcript_screen_active() && !runtime.approval_prompt_active())
    }

    fn handle_decoded_terminal_action(&mut self, decoded: DecodedTerminalAction) -> Result<(), AppError> {
        self.providers
            .runtime
            .cancel_upgrade_confirmation()
            .map_err(AppError::Runtime)?;
        if self.route_open_full_transcript_action(decoded.action)? {
            return Ok(());
        }
        if !matches!(decoded.action, InputAction::RemappedByte(_))
            && self
                .providers
                .runtime
                .route_question_action(decoded.action, decoded.question_action)
                .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if self
            .providers
            .runtime
            .route_approval_action(decoded.action)
            .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if self.providers.runtime.info_panel_active()
            && !matches!(decoded.action, InputAction::RemappedByte(_))
            && self.handle_info_panel_action(decoded.action)
        {
            return Ok(());
        }
        if self.providers.runtime.model_menu_active() && !matches!(decoded.action, InputAction::RemappedByte(_)) {
            return self.handle_model_menu_action(decoded.action);
        }
        if self.providers.runtime.mcp_menu_active() && !matches!(decoded.action, InputAction::RemappedByte(_)) {
            return self.handle_mcp_menu_action(decoded.action);
        }
        if self.providers.runtime.fork_menu_active() && !matches!(decoded.action, InputAction::RemappedByte(_)) {
            return self.handle_fork_menu_action(decoded.action);
        }
        if self.providers.runtime.auth_picker_active() && !matches!(decoded.action, InputAction::RemappedByte(_)) {
            return self.handle_auth_picker_action(decoded.action);
        }
        if self.providers.runtime.usage_menu_active() && !matches!(decoded.action, InputAction::RemappedByte(_)) {
            self.handle_usage_menu_action(decoded.action);
            return Ok(());
        }
        if self.route_skills_menu_action(decoded.action) {
            return Ok(());
        }
        if self.route_session_menu_action(decoded.action) {
            return Ok(());
        }
        if self.route_file_picker_action(decoded.action)? {
            return Ok(());
        }
        match decoded.action {
            InputAction::RemappedByte(byte) => {
                if self
                    .providers
                    .runtime
                    .route_question_byte(byte, decoded.question_action)
                    .map_err(AppError::Runtime)?
                {
                    return Ok(());
                }
                if self
                    .providers
                    .runtime
                    .route_approval_byte(byte)
                    .map_err(AppError::Runtime)?
                {
                    return Ok(());
                }
                self.handle_composer_byte(byte)
            }
            InputAction::ToggleFullTranscript => {
                let mut handler = FullTranscriptInput {
                    runtime: self.providers.runtime,
                };
                FullTranscriptRuntime::route_composer_action(&mut handler, decoded.action)
                    .map(|_| ())
                    .map_err(AppError::Runtime)
            }
            InputAction::OpenModelCatalog => {
                if self.providers.runtime.model_menu_active() {
                    self.providers.runtime.close_model_menu().map_err(AppError::Runtime)
                } else {
                    self.providers.runtime.open_model_menu().map_err(AppError::Runtime)
                }
            }
            InputAction::HistoryUp => self.navigate_prompt_history(HistoryDirection::Older),
            InputAction::HistoryDown => self.navigate_prompt_history(HistoryDirection::Newer),
            InputAction::CursorLeft => {
                self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::CharacterLeft)))
            }
            InputAction::CursorRight => {
                self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::CharacterRight)))
            }
            InputAction::WordLeft => self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::WordLeft))),
            InputAction::WordRight => self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::WordRight))),
            InputAction::Home => self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::LineStart))),
            InputAction::End => self.edit_composer(ShortcutAction::Move(MoveIntent::new(MoveKind::LineEnd))),
            InputAction::DeleteNext => self.edit_composer(ShortcutAction::DeleteForward),
            InputAction::DeleteWordLeft => self.edit_composer(ShortcutAction::DeleteWordLeft),
            InputAction::DeleteWordRight => self.edit_composer(ShortcutAction::DeleteWordRight),
            InputAction::DeleteToLineStart => self.edit_composer(ShortcutAction::DeleteToLineStart),
            InputAction::DeleteToLineEnd => self.edit_composer(ShortcutAction::DeleteToLineEnd),
            InputAction::InsertNewline => self.edit_composer(ShortcutAction::InsertNewline),
            InputAction::ComposerShortcut(shortcut) => self.edit_composer(shortcut),
            InputAction::PasteStart => {
                if !self.providers.runtime.model_menu_active() {
                    self.reconcile_input_editor();
                    let destination = if self.providers.runtime.question_prompt_active() {
                        Destination::Nowhere
                    } else {
                        Destination::Field(Owner::Composer)
                    };
                    self.input_paste.begin(
                        self.tracer,
                        destination,
                        self.input_editor
                            .available_bytes_within(Self::INPUT_LIMITS.composer_bytes()),
                    );
                    self.gestures.reset();
                }
                Ok(())
            }
            InputAction::PasteEnd => Ok(()),
            InputAction::Escape
            | InputAction::CursorUp
            | InputAction::CursorDown
            | InputAction::PageUp
            | InputAction::PageDown
            | InputAction::MouseWheel(_)
            | InputAction::MousePointer(_)
            | InputAction::ClearLine
            | InputAction::TogglePermissionMode
            | InputAction::OpenAllSessions
            | InputAction::Ignore => Ok(()),
        }
    }

    fn reconcile_input_editor(&mut self) {
        if self.input_editor.composer().text().as_bytes() != self.input_text {
            self.input_editor = Editor::new();
            self.input_editor
                .composer_mut()
                .set_text(&String::from_utf8_lossy(&self.input_text));
        }
    }

    fn file_completion_runtime(&self) -> CompletionRuntime<'static> {
        CompletionRuntime::new(
            SLASH_REGISTRY,
            &[],
            CompletionSurface {
                stream_active: self.providers.runtime.has_active_turn(),
                ..CompletionSurface::idle(0)
            },
        )
    }

    fn route_file_picker_action(&mut self, action: InputAction) -> Result<bool, AppError> {
        match action {
            InputAction::HistoryUp | InputAction::CursorUp => self.route_file_picker_move(MenuStep::Previous),
            InputAction::HistoryDown | InputAction::CursorDown => self.route_file_picker_move(MenuStep::Next),
            InputAction::Escape => {
                self.reconcile_input_editor();
                let completion = self.file_completion_runtime();
                if completion.has_file_query(&self.input_editor)
                    && completion.dismiss_visible_inline_picker(&mut self.input_editor)
                {
                    self.publish_input_editor()?;
                    return Ok(true);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn route_file_picker_move(&mut self, step: MenuStep) -> Result<bool, AppError> {
        self.reconcile_input_editor();
        let visible_rows = self
            .providers
            .runtime
            .painted_file_picker_rows()
            .unwrap_or(Window::DEFAULT_MAX_PICKER_ROWS);
        let completion = self.file_completion_runtime();
        let moved = {
            let Some(workspace) = self.providers.runtime.file_workspace() else {
                return Ok(false);
            };
            futures_executor::block_on(completion.route_file_picker_move(
                &mut self.input_editor,
                &workspace,
                step,
                visible_rows,
            ))
        };
        if moved {
            self.publish_input_editor()?;
        }
        Ok(moved)
    }

    fn accept_file_picker_selection(&mut self) -> Result<bool, AppError> {
        self.reconcile_input_editor();
        let completion = self.file_completion_runtime();
        let accepted = {
            let Some(mut workspace) = self.providers.runtime.file_workspace() else {
                return Ok(false);
            };
            futures_executor::block_on(completion.submit_file_picker_on_enter(
                &mut self.input_editor,
                &mut workspace,
                self.tracer,
                None,
                Self::INPUT_LIMITS.composer_bytes(),
            ))
        };
        if accepted.is_none() {
            return Ok(false);
        }
        self.publish_input_editor()?;
        Ok(true)
    }

    fn file_picker_frame(&mut self) -> Option<FilePickerFrame> {
        let completion = self.file_completion_runtime();
        if self.providers.runtime.has_active_turn() || !completion.has_file_query(&self.input_editor) {
            return None;
        }
        let query = self
            .input_editor
            .pickers()
            .active_file_picker_query(self.input_editor.composer())?;
        let anchor = query.at_offset();
        let query_text = query.query().to_owned();
        let depends_on_index = WorkspaceRuntime::file_completions_depend_on_index(query.query());
        let (candidates, index_state) = {
            let workspace = self.providers.runtime.file_workspace()?;
            (
                futures_executor::block_on(completion.file_completion_candidates(&self.input_editor, &workspace)),
                workspace.index_state(),
            )
        };
        let highlight = self.input_editor.pickers().file_highlight();
        let (completions, status) = match candidates {
            Ok(found) => {
                let status = match index_state {
                    IndexState::Loading if depends_on_index => FilePickerStatus::Loading,
                    IndexState::Failed if depends_on_index => FilePickerStatus::Failed,
                    _ => FilePickerStatus::Ready,
                };
                (found, status)
            }
            Err(_) => {
                self.input_editor.pickers_mut().reset_file_picker();
                (Vec::new(), FilePickerStatus::Failed)
            }
        };
        let selected = if completions.is_empty() {
            0
        } else {
            highlight.row() % completions.len()
        };
        Some(FilePickerFrame {
            query: query_text,
            window_start: highlight.window_start(),
            completions,
            selected,
            anchor,
            status,
        })
    }

    fn publish_input_editor(&mut self) -> Result<(), AppError> {
        let composer = self.input_editor.composer();
        self.input_text = composer.text().as_bytes().to_vec();
        let retained = self
            .providers
            .runtime
            .update_frame_composer_state(
                composer.text(),
                composer.cursor(),
                composer
                    .selection()
                    .and_then(|selection| Span::new(selection.start(), selection.end())),
            )
            .map_err(AppError::Runtime)?;
        let picker = self.file_picker_frame();
        self.providers
            .runtime
            .update_frame_file_picker(picker)
            .map_err(AppError::Runtime)?;
        self.providers
            .runtime
            .search_session_menu(self.input_editor.composer().text())
            .map_err(AppError::Runtime)?;
        if !retained {
            self.write("\r\x1b[2K")?;
            self.write(INPUT_PREFIX)?;
            self.output.write_all(&self.input_text)?;
            self.transcript_bytes = self
                .transcript_bytes
                .saturating_add(self.input_text.len())
                .min(MAX_TRANSCRIPT_BYTES);
        }
        Ok(())
    }

    fn insert_pasted_composer_text(&mut self, text: &str) -> Result<(), AppError> {
        let promoted = if trogonai_harness_images::has_image_path_token(text) {
            futures_executor::block_on(self.providers.runtime.attach_pasted_image_paths(text))
                .map_err(AppError::Runtime)?
        } else {
            None
        };
        let Some(promoted) = promoted else {
            self.insert_composer_text(text)?;
            return Ok(());
        };
        if self.insert_composer_text(&promoted.text)?.is_some() {
            self.pending_images.extend(promoted.images);
        } else {
            discard_unreferenced_snapshots(self.providers.snapshot_discarder, &promoted.images, &[]);
        }
        Ok(())
    }

    fn insert_composer_text(&mut self, text: &str) -> Result<Option<Span>, AppError> {
        self.reconcile_input_editor();
        let composer = self.input_editor.composer();
        let start = composer
            .selection()
            .map_or(composer.cursor(), |selection| selection.start());
        let outcome = self.input_editor.replace_selection_or_insert_within(
            self.tracer,
            None,
            text,
            Self::INPUT_LIMITS.composer_bytes(),
            PickerPolicy::Clear,
        );
        self.publish_input_editor()?;
        Ok((outcome == WriteOutcome::Written)
            .then(|| Span::new(start, start + text.len()))
            .flatten())
    }

    fn edit_composer(&mut self, shortcut: ShortcutAction) -> Result<(), AppError> {
        if !self.providers.runtime.supports_composer_editing() && shortcut != ShortcutAction::DeleteBackward {
            return Ok(());
        }
        self.reconcile_input_editor();
        match shortcut {
            ShortcutAction::Move(intent) => {
                self.input_editor.move_cursor(intent);
            }
            ShortcutAction::DeleteBackward
            | ShortcutAction::DeleteForward
            | ShortcutAction::DeleteWordLeft
            | ShortcutAction::DeleteWordRight => {
                let kind = match shortcut {
                    ShortcutAction::DeleteBackward => DeletionKind::CharacterLeft,
                    ShortcutAction::DeleteForward => DeletionKind::CharacterRight,
                    ShortcutAction::DeleteWordLeft => DeletionKind::WordLeft,
                    _ => DeletionKind::WordRight,
                };
                self.input_editor.delete(self.tracer, None, kind, PickerPolicy::Clear);
            }
            ShortcutAction::DeleteToLineStart | ShortcutAction::DeleteToLineEnd => {
                if !self.input_editor.delete_selection(self.tracer, None) {
                    let composer = self.input_editor.composer();
                    let cursor = composer.cursor();
                    let at = trogonai_harness_text::TextCursor::new(composer.text(), cursor);
                    let (start, end) = if shortcut == ShortcutAction::DeleteToLineStart {
                        (at.line_start().at(), cursor)
                    } else {
                        (cursor, at.line_end().at())
                    };
                    if let Some(range) = Span::new(start, end) {
                        self.input_editor.delete_range(self.tracer, None, range, start);
                    }
                }
            }
            ShortcutAction::InsertNewline => return self.insert_composer_text("\n").map(|_| ()),
            ShortcutAction::SelectAll => {
                self.input_editor.select_all();
            }
            ShortcutAction::Undo => {
                self.input_editor.undo(self.tracer);
            }
            ShortcutAction::Redo => {
                self.input_editor.redo(self.tracer);
            }
            _ => return Ok(()),
        }
        self.publish_input_editor()
    }

    fn handle_composer_byte(&mut self, byte: u8) -> Result<(), AppError> {
        if self
            .providers
            .runtime
            .route_question_byte(byte, None)
            .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if self
            .providers
            .runtime
            .route_approval_byte(byte)
            .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if self.providers.runtime.info_panel_active() && self.handle_info_panel_byte(byte) {
            return Ok(());
        }
        if self.providers.runtime.model_menu_active() {
            return self.handle_model_menu_byte(byte);
        }
        if self.providers.runtime.mcp_menu_active() {
            return self.handle_mcp_menu_byte(byte);
        }
        if self.providers.runtime.fork_menu_active() {
            return self.handle_fork_menu_byte(byte);
        }
        if self.providers.runtime.auth_picker_active() {
            return self.handle_auth_picker_byte(byte);
        }
        if self.providers.runtime.usage_menu_active() {
            self.handle_usage_menu_byte(byte);
            return Ok(());
        }
        match byte {
            3 => self.handle_ctrl_c()?,
            26 => futures_executor::block_on(self.suspend_to_job_control())?,
            4 => {
                if self.input_text.is_empty() && self.pending_images.is_empty() {
                    self.exit_requested = true;
                    self.providers.runtime.cancel_active_turn();
                }
            }
            b'\r' | b'\n' | b'\t' => {
                if byte == b'\t'
                    && (self.inline_effort_query().is_some()
                        || (self.input_editor.composer().cursor() == self.input_editor.composer().text().len()
                            && self.input_editor.composer().text().starts_with("/eff")
                            && "/effort".starts_with(self.input_editor.composer().text())))
                {
                    if self.inline_effort_query().is_none() {
                        self.replace_effort_draft("/effort")?;
                    }
                    let query = self.inline_effort_query().unwrap_or_default().to_owned();
                    futures_executor::block_on(self.providers.runtime.open_effort_completion(&query))
                        .map_err(AppError::Runtime)?;
                    return Ok(());
                }
                if self.accept_skills_menu_selection()? {
                    return Ok(());
                }
                if byte != b'\t' && self.providers.runtime.session_menu_active() {
                    return self.accept_session_menu_choice();
                }
                if !self.accept_file_picker_selection()? && byte != b'\t' {
                    self.submit()?;
                }
            }
            8 | 127 => self.edit_composer(ShortcutAction::DeleteBackward)?,
            b'$' if !self.providers.runtime.skills_menu_active() => {
                if let Some(target) = self.insert_composer_text("$")? {
                    self.providers
                        .runtime
                        .open_skills_menu_with_query(target, "")
                        .map_err(AppError::Runtime)?;
                }
            }
            32..=126 => {
                self.insert_composer_text(&char::from(byte).to_string())?;
            }
            _ => {}
        }
        Ok(())
    }

    fn route_skills_menu_action(&self, action: InputAction) -> bool {
        if !self.providers.runtime.skills_menu_active() {
            return false;
        }
        let (step, rows) = match action {
            InputAction::HistoryUp | InputAction::CursorUp => (MenuStep::Previous, 1),
            InputAction::HistoryDown | InputAction::CursorDown => (MenuStep::Next, 1),
            InputAction::PageUp => (MenuStep::Previous, trogonai_harness_skills::menu::MAX_VISIBLE_ROWS),
            InputAction::PageDown => (MenuStep::Next, trogonai_harness_skills::menu::MAX_VISIBLE_ROWS),
            InputAction::Escape => {
                self.providers.runtime.close_skills_menu();
                return true;
            }
            _ => return false,
        };
        for _ in 0..rows {
            self.providers.runtime.move_skills_menu(step);
        }
        true
    }

    /// Arrows move the session-resume menu and Escape closes it; typed text
    /// still reaches the composer, where it searches the menu.
    fn route_session_menu_action(&self, action: InputAction) -> bool {
        let step = match action {
            InputAction::HistoryUp | InputAction::CursorUp => Some(MenuStep::Previous),
            InputAction::HistoryDown | InputAction::CursorDown => Some(MenuStep::Next),
            InputAction::Escape => None,
            _ => return false,
        };
        // Checked only for the keys the menu owns, so typing takes no lock.
        if !self.providers.runtime.session_menu_active() {
            return false;
        }
        match step {
            Some(step) => {
                self.providers.runtime.move_session_menu(step);
            }
            None => self.providers.runtime.close_session_menu(),
        }
        true
    }

    /// Resumes the session chosen in the session-resume menu.
    ///
    /// A refusal stays in the menu, beside the chosen session, so the person
    /// sees why and can pick another; the draft that searched the menu is kept.
    /// While a turn runs the choice waits, as the menu's movement does. A session the
    /// runtime opens in the background is finished by [`Self::poll_session_menu_choice`].
    fn accept_session_menu_choice(&mut self) -> Result<(), AppError> {
        if self.providers.runtime.has_active_turn() {
            return Ok(());
        }
        match self.providers.runtime.start_session_menu_choice() {
            None => Ok(()),
            // Not a session: Enter on the "load more" row loads the next page instead.
            Some(Ok(false)) => futures_executor::block_on(self.load_more_session_picker()).map(|_| ()),
            Some(outcome) => self.finish_session_menu_choice(outcome),
        }
    }

    /// Finishes a session-picker choice that opened in the background, if one has.
    pub fn poll_session_menu_choice(&mut self) -> Result<(), AppError> {
        match self.providers.runtime.take_session_menu_choice() {
            Some(outcome) => self.finish_session_menu_choice(outcome),
            None => Ok(()),
        }
    }

    fn finish_session_menu_choice(&mut self, outcome: Result<bool, SessionResumeError>) -> Result<(), AppError> {
        match outcome {
            Ok(false) => Ok(()),
            Ok(true) => {
                self.close_session_menu();
                self.input_editor.rewrite(self.tracer, "");
                self.publish_input_editor()
            }
            Err(refused) => {
                self.providers
                    .runtime
                    .refuse_session_menu_choice(classify_resume_failure(refused.failure_cause()));
                Ok(())
            }
        }
    }

    fn accept_skills_menu_selection(&mut self) -> Result<bool, AppError> {
        self.reconcile_input_editor();
        let Some(completion) = self.providers.runtime.skills_menu_completion() else {
            return Ok(false);
        };
        let text = self.input_editor.composer().text();
        let expected = format!("${}", completion.query);
        if text.get(completion.target.start()..completion.target.end()) != Some(expected.as_str()) {
            self.providers.runtime.close_skills_menu();
            return Ok(false);
        }
        let inserted = trogonai_harness_input::skill_token_inserted_len(
            text,
            completion.target.end(),
            completion.skill.name().as_str(),
        );
        if !self
            .input_editor
            .can_replace_range(completion.target, inserted, Self::INPUT_LIMITS.composer_bytes())
        {
            return Ok(true);
        }
        self.input_editor
            .bind_skill_token(
                self.tracer,
                completion.target,
                completion.skill.name().as_str(),
                completion.skill.path(),
                completion.display_source,
            )
            .map_err(|error| AppError::Runtime(error.to_string()))?;
        self.providers.runtime.close_skills_menu();
        self.publish_input_editor()?;
        Ok(true)
    }

    fn inline_effort_query(&self) -> Option<&str> {
        let composer = self.input_editor.composer();
        if composer.cursor() != composer.text().len() {
            return None;
        }
        match trogonai_harness_commands::parse(SLASH_REGISTRY, composer.text()) {
            trogonai_harness_commands::ParsedCommand::Effort(query) => Some(query),
            _ => None,
        }
    }

    fn replace_effort_draft(&mut self, text: &str) -> Result<(), AppError> {
        self.input_editor.rewrite(self.tracer, text);
        self.publish_input_editor()
    }

    fn handle_model_menu_byte(&mut self, byte: u8) -> Result<(), AppError> {
        if self.providers.runtime.effort_menu_active() {
            let inline = self.providers.runtime.effort_menu_inline();
            match byte {
                b'\t' if inline => {
                    let query = self.providers.runtime.highlighted_effort().map_or_else(
                        || self.providers.runtime.model_menu_query(),
                        |effort| effort.display_label().to_owned(),
                    );
                    self.close_model_menu()?;
                    self.replace_effort_draft(&format!("/effort {query}"))?;
                    return Ok(());
                }
                b'\r' | b'\n' => {
                    if inline && self.providers.runtime.highlighted_effort().is_none() {
                        self.close_model_menu()?;
                        return self.submit();
                    }
                    self.accept_model_menu()?;
                    if inline {
                        self.replace_effort_draft("")?;
                    }
                    return Ok(());
                }
                32..=126 | 8 | 127 if !inline => {
                    self.close_model_menu()?;
                    return self.handle_composer_byte(byte);
                }
                32..=126 | 8 | 127 if inline => {
                    self.close_model_menu()?;
                    self.handle_composer_byte(byte)?;
                    if let Some(query) = self.inline_effort_query().map(str::to_owned) {
                        futures_executor::block_on(self.providers.runtime.open_effort_completion(&query))
                            .map_err(AppError::Runtime)?;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        match byte {
            3 => self.close_model_menu(),
            b'\r' | b'\n' => self.accept_model_menu(),
            8 | 127 => {
                let mut query = self.providers.runtime.model_menu_query();
                if query.is_empty() && self.providers.runtime.step_back_model_menu() {
                    return Ok(());
                }
                query.pop();
                self.set_model_menu_query(&query)
            }
            CTRL_U_BYTE => self.clear_model_menu_line(),
            _ => self.type_into_model_menu(byte),
        }
    }

    /// Clearing the line while effort or speed is being asked abandons the
    /// whole choice, as it does in the inline `/model` questions.
    fn clear_model_menu_line(&mut self) -> Result<(), AppError> {
        if self.providers.runtime.effort_menu_inline() {
            self.close_model_menu()?;
            return self.replace_effort_draft("");
        }
        if self.providers.runtime.model_menu_stage() == ModelPickerStage::Model {
            self.set_model_menu_query("")
        } else {
            self.close_model_menu()
        }
    }

    fn handle_model_menu_action(&mut self, action: InputAction) -> Result<(), AppError> {
        match action {
            InputAction::OpenModelCatalog | InputAction::Escape => self.close_model_menu(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                self.providers.runtime.move_model_menu(MenuStep::Previous);
                Ok(())
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                self.providers.runtime.move_model_menu(MenuStep::Next);
                Ok(())
            }
            InputAction::CursorLeft => {
                self.providers.runtime.step_back_model_menu();
                Ok(())
            }
            InputAction::DeleteToLineStart | InputAction::ClearLine => self.clear_model_menu_line(),
            InputAction::RemappedByte(byte) => self.handle_model_menu_byte(byte),
            _ => Ok(()),
        }
    }

    /// Keys typed while the MCP menu is open belong to the menu, so the
    /// draft cannot be edited or submitted behind it.
    fn handle_mcp_menu_byte(&mut self, byte: u8) -> Result<(), AppError> {
        match byte {
            3 => self.providers.runtime.close_mcp_menu(),
            b'\t' => self.cycle_mcp_menu_section(MenuStep::Next)?,
            b'\r' => {
                if !self
                    .providers
                    .runtime
                    .answer_mcp_menu_confirmation(McpConfirmationKey::Enter)
                {
                    futures_executor::block_on(self.providers.runtime.submit_mcp_menu()).map_err(AppError::Runtime)?;
                }
            }
            b'd' | b'D' => self
                .providers
                .runtime
                .request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::Remove),
            b'x' | b'X' => self
                .providers
                .runtime
                .request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::TrustReject),
            b'p' | b'P' => self
                .providers
                .runtime
                .request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::TrustApproveAll),
            b'i' | b'I' => self.insert_mcp_menu_preview()?,
            10 => {
                self.providers.runtime.move_mcp_menu(MenuStep::Next);
            }
            11 => {
                self.providers.runtime.move_mcp_menu(MenuStep::Previous);
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_mcp_menu_action(&mut self, action: InputAction) -> Result<(), AppError> {
        match action {
            InputAction::Escape => self.providers.runtime.back_mcp_menu(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                self.providers.runtime.move_mcp_menu(MenuStep::Previous);
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                self.providers.runtime.move_mcp_menu(MenuStep::Next);
            }
            InputAction::CursorLeft => {
                if !self
                    .providers
                    .runtime
                    .answer_mcp_menu_confirmation(McpConfirmationKey::Left)
                {
                    self.cycle_mcp_menu_section(MenuStep::Previous)?;
                }
            }
            InputAction::CursorRight => {
                if !self
                    .providers
                    .runtime
                    .answer_mcp_menu_confirmation(McpConfirmationKey::Right)
                {
                    self.cycle_mcp_menu_section(MenuStep::Next)?;
                }
            }
            InputAction::RemappedByte(byte) => return self.handle_mcp_menu_byte(byte),
            _ => {}
        }
        Ok(())
    }

    /// Keys typed while the usage dashboard is open belong to it, so the
    /// draft cannot be edited or submitted behind it.
    fn handle_usage_menu_byte(&self, byte: u8) {
        let usage = &self.providers.runtime;
        match byte {
            3 => usage.close_usage_menu(),
            b'\t' => usage.cycle_usage_menu_period(MenuStep::Next),
            b'\r' => usage.open_usage_menu_detail(),
            b'r' | b'R' => usage.refresh_usage_menu(),
            10 => usage.move_usage_menu(MenuStep::Next),
            11 => usage.move_usage_menu(MenuStep::Previous),
            _ => {}
        }
    }

    /// Enter and Ctrl-C dismiss the panel and are consumed, so neither sends
    /// the draft behind it; a printable key dismisses it and goes on to the
    /// composer. Returns whether the key was consumed.
    fn handle_info_panel_byte(&self, byte: u8) -> bool {
        let panel = &self.providers.runtime;
        match byte {
            3 | b'\r' => panel.close_info_panel(),
            10 => panel.scroll_info_panel(MenuStep::Next),
            11 => panel.scroll_info_panel(MenuStep::Previous),
            32..=126 => {
                panel.close_info_panel();
                return false;
            }
            _ => return false,
        }
        true
    }

    fn handle_info_panel_action(&self, action: InputAction) -> bool {
        let panel = &self.providers.runtime;
        match action {
            InputAction::Escape => panel.close_info_panel(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                panel.scroll_info_panel(MenuStep::Previous);
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                panel.scroll_info_panel(MenuStep::Next);
            }
            _ => return false,
        }
        true
    }

    /// Keys typed while the fork menu is open belong to it, so the draft
    /// cannot be edited or submitted behind it.
    fn handle_fork_menu_byte(&mut self, byte: u8) -> Result<(), AppError> {
        match byte {
            3 => self.providers.runtime.close_fork_menu(),
            b'\r' => self.accept_fork_menu()?,
            10 => self.providers.runtime.move_fork_menu(MenuStep::Next),
            11 => self.providers.runtime.move_fork_menu(MenuStep::Previous),
            _ => {}
        }
        Ok(())
    }

    fn handle_fork_menu_action(&mut self, action: InputAction) -> Result<(), AppError> {
        match action {
            InputAction::Escape => self.providers.runtime.close_fork_menu(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                self.providers.runtime.move_fork_menu(MenuStep::Previous);
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                self.providers.runtime.move_fork_menu(MenuStep::Next);
            }
            _ => {}
        }
        Ok(())
    }

    fn accept_fork_menu(&mut self) -> Result<(), AppError> {
        let prompt =
            futures_executor::block_on(self.providers.runtime.accept_fork_menu()).map_err(AppError::Runtime)?;
        if let Some(prompt) = prompt {
            self.clear_draft_state()?;
            self.insert_composer_text(&prompt)?;
        }
        Ok(())
    }

    /// Keys typed while the credential picker is open belong to it, so the
    /// draft cannot be edited or submitted behind it.
    fn handle_auth_picker_byte(&mut self, byte: u8) -> Result<(), AppError> {
        match byte {
            3 => self.providers.runtime.back_auth_picker(),
            b'\r' => self.accept_auth_picker()?,
            10 => self.providers.runtime.move_auth_picker(MenuStep::Next),
            11 => self.providers.runtime.move_auth_picker(MenuStep::Previous),
            _ => {}
        }
        Ok(())
    }

    fn handle_auth_picker_action(&mut self, action: InputAction) -> Result<(), AppError> {
        match action {
            InputAction::Escape => self.providers.runtime.back_auth_picker(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                self.providers.runtime.move_auth_picker(MenuStep::Previous);
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                self.providers.runtime.move_auth_picker(MenuStep::Next);
            }
            _ => {}
        }
        Ok(())
    }

    fn accept_auth_picker(&mut self) -> Result<(), AppError> {
        futures_executor::block_on(self.providers.runtime.accept_auth_picker()).map_err(AppError::Runtime)
    }

    fn handle_usage_menu_action(&self, action: InputAction) {
        let usage = &self.providers.runtime;
        match action {
            InputAction::Escape => usage.back_usage_menu(),
            InputAction::HistoryUp | InputAction::CursorUp => {
                usage.move_usage_menu(MenuStep::Previous);
            }
            InputAction::HistoryDown | InputAction::CursorDown => {
                usage.move_usage_menu(MenuStep::Next);
            }
            InputAction::CursorLeft | InputAction::TogglePermissionMode => {
                usage.cycle_usage_menu_period(MenuStep::Previous);
            }
            InputAction::CursorRight => usage.cycle_usage_menu_period(MenuStep::Next),
            _ => {}
        }
    }

    fn cycle_mcp_menu_section(&self, step: MenuStep) -> Result<(), AppError> {
        futures_executor::block_on(self.providers.runtime.cycle_mcp_menu_section(step)).map_err(AppError::Runtime)
    }

    /// The preview goes into the draft exactly as the server sent it, and
    /// the menu closes only once the draft has taken it.
    fn insert_mcp_menu_preview(&mut self) -> Result<(), AppError> {
        let Some(text) = self.providers.runtime.take_mcp_menu_insert() else {
            return Ok(());
        };
        if self.insert_composer_text(&text)?.is_some() {
            self.providers.runtime.close_mcp_menu();
        }
        Ok(())
    }

    fn type_into_model_menu(&mut self, byte: u8) -> Result<(), AppError> {
        if !(32..=126).contains(&byte) {
            return Ok(());
        }
        let mut query = self.providers.runtime.model_menu_query();
        query.push(char::from(byte));
        self.set_model_menu_query(&query)
    }

    fn set_model_menu_query(&self, query: &str) -> Result<(), AppError> {
        self.providers
            .runtime
            .set_model_menu_query(query)
            .map_err(AppError::Runtime)
    }

    fn close_model_menu(&self) -> Result<(), AppError> {
        self.providers.runtime.close_model_menu().map_err(AppError::Runtime)
    }

    fn accept_model_menu(&mut self) -> Result<(), AppError> {
        match futures_executor::block_on(self.providers.runtime.accept_model_menu()) {
            Ok(ModelMenuAcceptance::NothingSelected | ModelMenuAcceptance::Advanced) => Ok(()),
            Ok(ModelMenuAcceptance::Applied) => self.close_model_menu(),
            Err(reason) => {
                self.close_model_menu()?;
                self.write_domain_notice(SemanticNotice::new("model", NoticeTone::Error, reason), true)
            }
        }
    }

    fn navigate_prompt_history(&mut self, direction: HistoryDirection) -> Result<(), AppError> {
        if !self.pending_images.is_empty() {
            return Ok(());
        }
        let current = String::from_utf8_lossy(&self.input_text);
        let mut editor = Editor::new();
        editor.composer_mut().set_text(&current);
        let recalled = self
            .prompt_history
            .navigate(
                self.tracer,
                direction,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 0,
                    max_len: Self::INPUT_LIMITS.composer_bytes(),
                },
            )
            .map_err(|error| AppError::Runtime(error.to_string()))?;
        if matches!(recalled, Recall::Moved(_)) {
            let text = editor.composer().text();
            self.input_text = text.as_bytes().to_vec();
            if !self
                .providers
                .runtime
                .update_frame_composer(text)
                .map_err(AppError::Runtime)?
            {
                self.write("\r\x1b[2K")?;
                self.write(INPUT_PREFIX)?;
                self.write(text)?;
            }
            self.input_editor = editor;
        }
        Ok(())
    }

    fn handle_ctrl_c(&mut self) -> Result<(), AppError> {
        if self.providers.runtime.has_active_turn() && self.draft_has_state() {
            self.clear_draft_state()?;
            return Ok(());
        }

        let now = self.terminal_decode_context().now;
        match self.gestures.press_ctrl_c_exit(now) {
            Press::Activated => {
                trace_log!(
                    self.tracer,
                    "shutdown",
                    "event=ctrl_c_exit_activated active_turn={}",
                    self.providers.runtime.has_active_turn()
                );
                self.providers.runtime.cancel_active_turn();
                self.exit_requested = true;
            }
            Press::Armed => {
                if self.providers.runtime.has_active_turn() {
                    self.providers.runtime.cancel_active_turn();
                } else if !self.providers.runtime.cancel_pending_submission_from_ctrl_c() && self.draft_has_state() {
                    self.clear_draft_state()?;
                }
            }
        }
        Ok(())
    }

    fn draft_has_state(&self) -> bool {
        !self.input_text.is_empty() || !self.pending_images.is_empty()
    }

    fn clear_draft_state(&mut self) -> Result<(), AppError> {
        self.input_text.clear();
        self.input_editor = Editor::new();
        self.pending_images.clear();
        let _ = self
            .providers
            .runtime
            .update_frame_composer("")
            .map_err(AppError::Runtime)?;
        Ok(())
    }

    fn finish_native_clear_probe(&mut self, reset_visual_epoch: bool) -> Result<(), AppError> {
        if reset_visual_epoch {
            self.providers
                .runtime
                .reset_visual_epoch_for_native_clear()
                .map_err(AppError::Runtime)?;
        }
        self.replay_native_clear_probe_input()
    }

    fn retain_deferred_native_clear_probe_input(&mut self) -> Result<bool, AppError> {
        while let Some(byte) = self.terminal_input_runtime.terminal_cursor_probe.take_deferred_byte() {
            if !self.terminal_input_runtime.native_clear_probe.can_retain_bytes(1) {
                let dispatched = self
                    .terminal_input_runtime
                    .terminal_cursor_probe
                    .consume_deferred_input_dispatch();
                debug_assert!(dispatched);
                self.finish_native_clear_probe(false)?;
                self.handle_terminal_input_byte(byte)?;
                while let Some(remaining) = self.terminal_input_runtime.terminal_cursor_probe.take_deferred_byte() {
                    let dispatched = self
                        .terminal_input_runtime
                        .terminal_cursor_probe
                        .consume_deferred_input_dispatch();
                    debug_assert!(dispatched);
                    self.handle_terminal_input_byte(remaining)?;
                    if self.exit_requested {
                        break;
                    }
                }
                return Ok(false);
            }
            self.terminal_input_runtime
                .native_clear_probe
                .retain_bytes(&[byte])
                .map_err(|error| AppError::Runtime(error.to_string()))?;
            let dispatched = self
                .terminal_input_runtime
                .terminal_cursor_probe
                .consume_deferred_input_dispatch();
            debug_assert!(dispatched);
        }
        Ok(true)
    }

    fn begin_native_clear_probe(&mut self, byte: u8) -> Result<bool, AppError> {
        if !self.native_clear_probe_eligible(byte)
            || byte < 32
            || byte == 127
            || self.terminal_input_runtime.native_clear_probe.disabled()
            || self.terminal_input_runtime.native_clear_probe.active()
            || self.terminal_input_runtime.has_pending_terminal_action()
            || !self.terminal_input_runtime.terminal_cursor_probe.can_begin()
        {
            return Ok(false);
        }
        let Some(expected_row) = self.providers.runtime.native_clear_probe_expected_row() else {
            return Ok(false);
        };
        self.terminal_input_runtime.native_clear_probe.begin(expected_row, byte);
        if self
            .terminal_input_runtime
            .terminal_cursor_probe
            .begin(
                Protocol::AnsiTagged,
                self.monotonic_elapsed() + trogonai_harness_tui::cursor_probe::RESPONSE_IDLE_TIMEOUT,
            )
            .is_err()
        {
            self.replay_native_clear_probe_input()?;
            return Ok(true);
        }
        if request_resize_cursor_position(self.output, Protocol::AnsiTagged).is_err() {
            self.terminal_input_runtime.terminal_cursor_probe.cancel();
            self.terminal_input_runtime.native_clear_probe.disable(false);
            self.replay_native_clear_probe_input()?;
            return Ok(true);
        }
        Ok(true)
    }

    fn handle_native_clear_probe_input(&mut self, byte: u8) -> Result<(), AppError> {
        let now = self.monotonic_elapsed();
        self.terminal_input_runtime
            .terminal_cursor_probe
            .note_input_activity(now);
        match self.terminal_input_runtime.terminal_cursor_probe.feed(byte) {
            CursorFeedResult::Pending | CursorFeedResult::LateResponse => Ok(()),
            CursorFeedResult::Position(position) => {
                let expected = self.terminal_input_runtime.native_clear_probe.expected_row();
                self.finish_native_clear_probe(position.row() != expected)
            }
            CursorFeedResult::Forward(forwarded) => {
                if self
                    .terminal_input_runtime
                    .native_clear_probe
                    .can_retain_bytes(forwarded.bytes().len())
                {
                    self.terminal_input_runtime
                        .native_clear_probe
                        .retain_bytes(forwarded.bytes())
                        .map_err(|error| AppError::Runtime(error.to_string()))?;
                    return Ok(());
                }
                self.terminal_input_runtime.terminal_cursor_probe.expire(now);
                self.terminal_input_runtime.native_clear_probe.disable(true);
                if self.retain_deferred_native_clear_probe_input()? {
                    self.finish_native_clear_probe(false)?;
                }
                for &forwarded_byte in forwarded.bytes() {
                    self.handle_terminal_input_byte(forwarded_byte)?;
                    if self.exit_requested {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    fn collect_native_clear_probe_facts(&mut self) -> Result<(), AppError> {
        match self
            .terminal_input_runtime
            .terminal_cursor_probe
            .poll(self.monotonic_elapsed())
        {
            CursorPollResult::Nothing => Ok(()),
            CursorPollResult::ProbeTimedOut => {
                self.terminal_input_runtime.native_clear_probe.disable(true);
                if self.retain_deferred_native_clear_probe_input()? {
                    self.finish_native_clear_probe(false)?;
                }
                Ok(())
            }
            CursorPollResult::LateWindowExpired => {
                self.terminal_input_runtime.native_clear_probe.finish_late_response();
                Ok(())
            }
        }
    }

    fn collect_theme_facts(&mut self) -> Result<(), AppError> {
        let now = self.monotonic_elapsed();
        self.terminal_input_runtime
            .terminal_theme_monitor
            .poll(now, self.tracer);
        if let Some(update) = self.terminal_input_runtime.terminal_theme_monitor.take_settled_update() {
            self.providers
                .runtime
                .apply_theme_update(update.is_light(), update.rgb())
                .map_err(AppError::Runtime)?;
        }
        if self.terminal_paste_active()
            || self.terminal_input_runtime.native_clear_probe.active()
            || self.terminal_input_runtime.native_clear_probe.awaiting_late_response()
        {
            return Ok(());
        }
        if let Some(request) = self
            .terminal_input_runtime
            .terminal_theme_monitor
            .take_query_request(now)
        {
            let result = match request {
                QueryRequest::ResponseFence => request_theme_response_fence(self.output),
                QueryRequest::Background => request_theme_background(self.output),
            };
            if result.is_err() {
                self.terminal_input_runtime.terminal_theme_monitor.fail_query();
            }
        }
        Ok(())
    }

    /// Collects one application-loop fact pass.
    pub fn loop_collect_facts(&mut self) -> Result<(), AppError> {
        self.providers
            .runtime
            .collect_worker_events(self.providers.notifications)
            .map_err(AppError::Runtime)?;
        self.providers.runtime.collect_loop_facts().map_err(AppError::Runtime)?;
        self.expire_lapsed_gestures()?;
        self.poll_session_menu_choice()?;
        if self.terminal_input_runtime.native_clear_probe.active()
            || self.terminal_input_runtime.native_clear_probe.awaiting_late_response()
        {
            self.collect_native_clear_probe_facts()?;
        }
        self.collect_theme_facts()?;
        self.flush_terminal_input_action()
    }

    fn flush_terminal_input_action(&mut self) -> Result<(), AppError> {
        let ingress = self.terminal_input_runtime.flush_terminal_action(
            self.monotonic_now(),
            i64::try_from(INPUT_ESCAPE_TIMEOUT.as_millis()).unwrap_or(i64::MAX),
            self.terminal_paste_active(),
        );
        self.route_terminal_input_ingress(ingress)
    }

    fn monotonic_now(&self) -> UnixMillis {
        UnixMillis::new(i64::try_from(self.monotonic_elapsed().as_millis()).unwrap_or(i64::MAX))
    }

    /// Takes down every confirm-twice hint whose window has passed, and asks
    /// for the footer that still shows it to be repainted.
    ///
    /// The second press only confirms inside its window, so a footer that kept
    /// promising "press ctrl+c again to exit" past that window would be
    /// promising a press that only arms a new window. Nothing else takes the
    /// hint down on time: the loop passes here on its poll timeout, without
    /// waiting for a key.
    fn expire_lapsed_gestures(&mut self) -> Result<(), AppError> {
        if !self.gestures.expire(self.monotonic_now()).any() {
            return Ok(());
        }
        self.providers.runtime.request_footer_frame();
        Ok(())
    }

    /// Commits one application-loop frame.
    pub fn loop_commit_frame(&mut self) -> Result<(), AppError> {
        if self
            .providers
            .runtime
            .commit_terminal_takeover()
            .map_err(AppError::Runtime)?
            || self.terminal_input_runtime.native_clear_probe.active()
        {
            return Ok(());
        }
        self.admit_pending_resize_signal("post_input");
        self.flush_requested_frame()?;
        self.providers.runtime.note_submitted_prompt_frame_committed();
        self.output.write_all(RESET_STYLE.as_bytes())?;
        Ok(())
    }

    /// Admits a resize waiting immediately before approval input.
    #[must_use]
    pub fn admit_pending_approval_resize(&self) -> bool {
        self.admit_pending_resize_signal("approval_input")
    }

    /// Claims the approval prompt's affirmative input across a resize.
    #[must_use]
    pub fn claim_approval_affirmative(&self) -> bool {
        RESIZE_INTERLOCK.claim_affirmative()
    }

    /// Releases the approval prompt's affirmative-input claim.
    pub fn release_approval_affirmative(&self) {
        RESIZE_INTERLOCK.release_affirmative();
    }

    fn admit_pending_resize_signal(&self, source: &str) -> bool {
        if !RESIZE_INTERLOCK.take_resize_pending() {
            return false;
        }
        self.providers.runtime.admit_resize_signal(source);
        true
    }

    fn handle_cursor_deferred_input_byte(&mut self, byte: u8) -> Result<(), AppError> {
        if self.terminal_input_runtime.native_clear_probe.active() {
            if self.terminal_input_runtime.native_clear_probe.can_retain_bytes(1) {
                self.terminal_input_runtime
                    .native_clear_probe
                    .retain_bytes(&[byte])
                    .map_err(|error| AppError::Runtime(error.to_string()))?;
                return Ok(());
            }
            self.terminal_input_runtime
                .terminal_cursor_probe
                .expire(self.monotonic_elapsed());
            self.terminal_input_runtime.native_clear_probe.disable(true);
            self.finish_native_clear_probe(false)?;
        }
        self.handle_terminal_input_byte(byte)
    }

    fn terminal_paste_active(&self) -> bool {
        self.input_paste.is_active() || self.providers.runtime.terminal_paste_active()
    }

    fn route_active_paste_transport_byte(&mut self, byte: u8) -> Result<bool, AppError> {
        if self.input_paste.is_active() {
            self.input_paste.consume_byte(byte);
            return Ok(true);
        }
        self.providers
            .runtime
            .route_active_paste_byte(byte)
            .map_err(AppError::Runtime)
    }

    fn handle_after_theme_monitor_byte(&mut self, byte: u8) -> Result<(), AppError> {
        if self.route_active_paste_transport_byte(byte)?
            || self
                .providers
                .runtime
                .handle_terminal_takeover_byte(byte)
                .map_err(AppError::Runtime)?
        {
            return Ok(());
        }
        if !self.terminal_input_runtime.terminal_cursor_probe.intercepts_input() {
            if self.begin_native_clear_probe(byte)? {
                return Ok(());
            }
            return self.handle_terminal_input_byte(byte);
        }
        if self.terminal_input_runtime.native_clear_probe.active() {
            return self.handle_native_clear_probe_input(byte);
        }
        let now = self.monotonic_elapsed();
        self.terminal_input_runtime
            .terminal_cursor_probe
            .note_input_activity(now);
        match self.terminal_input_runtime.terminal_cursor_probe.feed(byte) {
            CursorFeedResult::Pending | CursorFeedResult::Position(_) => Ok(()),
            CursorFeedResult::LateResponse => {
                if self.terminal_input_runtime.native_clear_probe.awaiting_late_response() {
                    self.terminal_input_runtime.native_clear_probe.finish_late_response();
                }
                Ok(())
            }
            CursorFeedResult::Forward(forwarded) => {
                for &forwarded_byte in forwarded.bytes() {
                    self.handle_terminal_input_byte(forwarded_byte)?;
                    if self.exit_requested {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    fn handle_theme_monitor_byte(&mut self, byte: u8) -> Result<(), AppError> {
        match self
            .terminal_input_runtime
            .terminal_theme_monitor
            .feed(byte, self.monotonic_elapsed(), self.tracer)
        {
            ThemeFeedResult::Pending | ThemeFeedResult::Consumed => Ok(()),
            ThemeFeedResult::Forward(forwarded) => {
                for &forwarded_byte in forwarded.bytes() {
                    self.handle_after_theme_monitor_byte(forwarded_byte)?;
                    if self.exit_requested {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    /// Routes one byte through the active terminal input owners.
    pub fn loop_handle_byte(&mut self, byte: u8) -> Result<(), AppError> {
        if let Some(source) = self.terminal_input_runtime.consume_deferred_terminal_input_dispatch() {
            match source {
                DeferredTerminalInputSource::CursorProbe => {
                    if !self.route_active_paste_transport_byte(byte)?
                        && !self
                            .providers
                            .runtime
                            .handle_terminal_takeover_byte(byte)
                            .map_err(AppError::Runtime)?
                    {
                        self.handle_cursor_deferred_input_byte(byte)?;
                    }
                }
                DeferredTerminalInputSource::ThemeMonitor => {
                    self.handle_after_theme_monitor_byte(byte)?;
                }
            }
            return Ok(());
        }
        match terminal_input_owner(
            &self.terminal_input_runtime.terminal_theme_monitor,
            self.terminal_paste_active(),
        ) {
            TerminalInputOwner::ThemeMonitor => return self.handle_theme_monitor_byte(byte),
            TerminalInputOwner::Paste => {
                let consumed = self.route_active_paste_transport_byte(byte)?;
                debug_assert!(consumed, "paste owner must accept a byte it claimed");
                return Ok(());
            }
            TerminalInputOwner::TrogonaiInput => {}
        }
        self.handle_after_theme_monitor_byte(byte)
    }

    /// Settles one terminal-input delivery epoch.
    pub fn loop_settle_input_delivery_epoch(&mut self) -> Result<(), AppError> {
        if self.input_paste.is_active() {
            let dropped_suffix = match self.input_paste.settle_delivery_epoch() {
                Settlement::Unsettled => return Ok(()),
                Settlement::Finish(finish) => finish.dropped_suffix,
            };
            let destination = self.input_paste.destination();
            let overflow = self.input_paste.overflow_bytes();
            let text = std::str::from_utf8(self.input_paste.captured())
                .ok()
                .filter(|_| trogonai_harness_text::is_model_safe(self.input_paste.captured()))
                .map(|text| trogonai_harness_text::boundary::normalize_line_endings(text).into_owned());
            self.input_paste.finish_handled();
            if destination == Some(Destination::Field(Owner::Composer)) {
                if overflow > 0 || text.is_none() {
                    self.write_domain_notice(
                        SemanticNotice::new(
                            "input",
                            trogonai_harness_types::NoticeTone::Error,
                            "Pasted text exceeds the input limit or contains unsupported bytes.",
                        ),
                        true,
                    )?;
                } else if let Some(text) = text {
                    self.insert_pasted_composer_text(&text)?;
                }
            }
            if dropped_suffix.any() {
                self.write_domain_notice(
                    SemanticNotice::new(
                        "input",
                        trogonai_harness_types::NoticeTone::Warning,
                        "Input that arrived right after the paste was ignored.",
                    ),
                    true,
                )?;
            }
            return Ok(());
        }
        if self.providers.runtime.terminal_paste_active() {
            self.providers
                .runtime
                .settle_terminal_paste_delivery_epoch()
                .map_err(AppError::Runtime)?;
        }
        Ok(())
    }

    /// Takes the next byte held while facts were collected.
    pub fn loop_next_collected_byte(&mut self) -> Option<u8> {
        if self.providers.runtime.terminal_takeover_blocks_surface() {
            self.terminal_input_runtime.take_deferred_theme_monitor_byte()
        } else {
            self.terminal_input_runtime.take_deferred_terminal_input_byte()
        }
    }

    /// Whether a byte may begin the native-clear cursor probe.
    #[must_use]
    pub fn native_clear_probe_eligible(&self, byte: u8) -> bool {
        self.providers.runtime.native_clear_probe_eligible(byte)
    }

    /// Settles deferred cursor-probe input before API-key entry.
    pub fn prepare_api_key_input_boundary(&self) {
        self.providers.runtime.prepare_api_key_input_boundary();
    }

    async fn snapshot_and_queue_prompt(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
        review_draft: Option<&QueueReviewDraft>,
        recovery_checkpoint: Option<&RecoveryCheckpoint>,
    ) -> Result<bool, AppError> {
        self.providers
            .runtime
            .snapshot_and_queue_prompt(prompt, skill_spans, review_draft, recovery_checkpoint)
            .await
            .map_err(AppError::Runtime)
    }

    /// Runs the native blocking input loop.
    ///
    /// # Errors
    ///
    /// Returns terminal input, output, or callback failures.
    pub fn run(&mut self) -> Result<ExitCause, AppError> {
        let input = self.input;
        let tracer = self.tracer;
        EventLoop::new(input, tracer).run(PollTimeout::Until(ACTIVE_POLL_TIMEOUT), self)
    }

    /// Pumps input once for a cooperative WebAssembly host.
    ///
    /// # Errors
    ///
    /// Returns terminal input, output, or callback failures.
    pub fn pump_cooperative(&mut self) -> Result<Option<ExitCause>, AppError> {
        self.repaint_after_cooperative_resize()?;
        self.flush_terminal_input_action()?;
        self.expire_lapsed_gestures()?;
        let input = self.input;
        let tracer = self.tracer;
        EventLoop::new(input, tracer).pump_ready_input(self)
    }

    fn repaint_after_cooperative_resize(&mut self) -> Result<(), AppError> {
        let size = self.window.size(TerminalStream::StandardInput)?;
        if size.rows() == self.terminal_rows && size.cols() == self.terminal_columns {
            return Ok(());
        }
        self.terminal_rows = size.rows();
        self.terminal_columns = size.cols();
        self.reconcile_input_editor();
        self.publish_input_editor()
    }

    /// Restores terminal ownership. Repeated calls are no-ops.
    pub fn release_terminal(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = self.output.write_all(normal_exit_restore_sequence(None).as_bytes());
        self.title.clear();
        if let Some(raw_mode) = &mut self.raw_mode {
            let _ = raw_mode.restore();
        }
    }

    fn deinit_impl(&mut self, capture_resume_handoff: bool) -> Option<ResumeHandoff> {
        if self.shutdown {
            return None;
        }
        self.shutdown = true;
        self.upgrader.stop();
        self.release_terminal();
        self.providers.runtime.shutdown(capture_resume_handoff)
    }

    fn write(&mut self, text: &str) -> Result<(), AppError> {
        self.output.write_all(text.as_bytes())?;
        self.transcript_bytes = self
            .transcript_bytes
            .saturating_add(text.len())
            .min(MAX_TRANSCRIPT_BYTES);
        Ok(())
    }

    fn submit(&mut self) -> Result<(), AppError> {
        let input = String::from_utf8_lossy(&self.input_text).into_owned();
        let pasted_blocks = PastedBlocks::new();
        let pending_images = self.pending_images.clone();
        let direct_terminal_available = self.providers.runtime.direct_terminal_available();
        let image_tokens = image_tokens_in(&input, &pending_images);
        let mut handler = NativeSubmitHandler { app: self };
        let outcome = SubmitRuntime::submit(
            &mut handler,
            SubmitInput {
                raw_text: &input,
                expanded_text: &input,
                expanded_len: Some(input.len()),
                max_input_len: Self::INPUT_LIMITS.composer_bytes(),
                slash_registry: SLASH_REGISTRY,
                slash_picker: SlashPicker::NotTriggered,
                pasted_blocks: &pasted_blocks,
                image_tokens: &image_tokens,
                pending_images: &pending_images,
                direct_terminal_available,
            },
            MAX_PROMPT_HISTORY,
        )?;
        if matches!(
            outcome,
            trogonai_harness_interaction::input_submit_runtime::SubmitOutcome::DirectTerminal
                | trogonai_harness_interaction::input_submit_runtime::SubmitOutcome::PromptAccepted
                | trogonai_harness_interaction::input_submit_runtime::SubmitOutcome::ImageOnlyPrompt
                | trogonai_harness_interaction::input_submit_runtime::SubmitOutcome::SlashCommand
                | trogonai_harness_interaction::input_submit_runtime::SubmitOutcome::EmptyDraftCleared
        ) {
            self.input_editor = Editor::new();
            self.input_editor
                .composer_mut()
                .set_text(&String::from_utf8_lossy(&self.input_text));
            // The draft is whatever the handler left, which is empty for
            // everything except a command that attached an image and put its
            // placeholder there.
            self.publish_input_editor()?;
        }
        Ok(())
    }
}

fn image_tokens_in(text: &str, images: &[ImageAttachment]) -> Vec<ImageToken> {
    text.match_indices('[')
        .filter_map(|(start, _)| {
            let found = match_image_placeholder(text, start)?;
            images.iter().any(|image| image.id == found.id).then_some(())?;
            Some(ImageToken {
                span: Span::new(start, start + found.length)?,
                id: ImageId::new(found.id),
            })
        })
        .collect()
}

struct NativeSubmitHandler<'app, 'host> {
    app: &'app mut App<'host>,
}

impl SubmitRuntimeHandler for NativeSubmitHandler<'_, '_> {
    type Error = AppError;
    type PreparedPrompt = String;

    fn report_input_limit(&mut self, attempted_bytes: usize) -> Result<(), Self::Error> {
        Err(AppError::Runtime(format!(
            "composer input exceeds the byte limit ({attempted_bytes})"
        )))
    }

    fn submit_direct_terminal(&mut self, command: &str) -> Result<(), Self::Error> {
        self.app
            .providers
            .runtime
            .submit_direct_terminal(command)
            .map_err(AppError::Runtime)?;
        self.app.input_text.clear();
        Ok(())
    }

    fn ensure_prompt_credential(&mut self) -> Result<CredentialPreflight, Self::Error> {
        let ready = futures_executor::block_on(self.app.providers.runtime.ensure_prompt_credential())
            .map_err(AppError::Runtime)?;
        Ok(if ready {
            CredentialPreflight::Ready
        } else {
            CredentialPreflight::Unavailable
        })
    }

    fn submit_slash_command(
        &mut self,
        command: &str,
        retained_prefix: Option<&str>,
        _max_prompt_history: usize,
    ) -> Result<(), Self::Error> {
        let prefix = retained_prefix.unwrap_or("");
        self.app
            .providers
            .runtime
            .update_frame_composer(prefix)
            .map_err(AppError::Runtime)?;
        futures_executor::block_on(self.app.handle_command(command))?;
        if matches!(command, "/quit" | "/exit") {
            self.app.exit_requested = true;
        }
        self.app.input_text.clear();
        self.app.input_text.extend_from_slice(prefix.as_bytes());
        // A command that attached an image leaves the placeholder naming it
        // where the command used to be, so the person can keep typing around
        // it rather than losing the attachment with the command.
        let attachment = self.app.providers.runtime.take_command_attachment();
        if !attachment.is_empty() {
            self.app
                .input_text
                .extend_from_slice(attachment.composer_text.as_bytes());
            self.app.pending_images.extend(attachment.images);
        }
        if retained_prefix.is_some() && self.app.pending_images.is_empty() {
            self.app.input_text.clear();
        }
        Ok(())
    }

    fn enqueue_image_only_prompt(&mut self) -> Result<PromptAdmission, Self::Error> {
        // The placeholders are the whole prompt: the model is shown the
        // images the catalog authorizes, and the text names which is which.
        let prompt = String::from_utf8_lossy(&self.app.input_text).into_owned();
        let images = self.app.pending_images.clone();
        self.app
            .providers
            .runtime
            .admit_submitted_text_prompt(&prompt, &images)
            .map(|accepted| {
                if accepted {
                    PromptAdmission::Accepted
                } else {
                    PromptAdmission::Rejected
                }
            })
            .map_err(AppError::Runtime)
    }

    fn commit_image_only_prompt(&mut self) -> Result<(), Self::Error> {
        self.app.input_text.clear();
        // The submission owns the snapshots now, so the draft lets go of them
        // without discarding the files it handed over.
        self.app.release_pending_images();
        Ok(())
    }

    fn submit_paused_queue_unchanged(&mut self) -> Result<PausedQueueSubmission, Self::Error> {
        Ok(PausedQueueSubmission::NotActive)
    }

    fn begin_idle_submitted_prompt_transition(&mut self) {}

    fn clear_empty_draft(&mut self) {
        self.app.input_text.clear();
    }

    fn prepare_prompt(&mut self, text: &str) -> Result<Self::PreparedPrompt, Self::Error> {
        Ok(text.to_owned())
    }

    fn enqueue_prompt(&mut self, prompt: &mut Self::PreparedPrompt) -> Result<PromptAdmission, Self::Error> {
        let images = self.app.pending_images.clone();
        self.app
            .providers
            .runtime
            .admit_submitted_text_prompt(prompt, &images)
            .map(|accepted| {
                if accepted {
                    PromptAdmission::Accepted
                } else {
                    PromptAdmission::Rejected
                }
            })
            .map_err(AppError::Runtime)
    }

    fn commit_prompt(&mut self, prompt: Self::PreparedPrompt, max_prompt_history: usize) -> Result<(), Self::Error> {
        self.app.providers.runtime.record_accepted_prompt(&prompt);
        self.app
            .prompt_history
            .record(max_prompt_history, &prompt, &[], &[], &[], &[]);
        self.app.input_text.clear();
        self.app.release_pending_images();
        Ok(())
    }
}

#[expect(
    clippy::panic,
    reason = "evaluated in a const, so an invalid compiled channel fails the build rather than a running program"
)]
const fn compiled_update_channel() -> Channel {
    match option_env!("TROGONAI_AGENT_UPDATE_CHANNEL") {
        None => Channel::Stable,
        Some(raw) => {
            let bytes = raw.as_bytes();
            if const_eq_ignore_ascii_case(bytes, b"stable") {
                Channel::Stable
            } else if const_eq_ignore_ascii_case(bytes, b"dev") {
                Channel::Dev
            } else {
                panic!("invalid compiled update channel")
            }
        }
    }
}

const fn const_eq_ignore_ascii_case(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if !left[index].eq_ignore_ascii_case(&right[index]) {
            return false;
        }
        index += 1;
    }
    true
}

/// Lends the runtime to [`FullTranscriptRuntime`], which keeps the order in
/// which full-transcript input is claimed in one place.
struct FullTranscriptInput<'runtime> {
    runtime: &'runtime dyn AppRuntimeComposition,
}

impl FullTranscriptRuntimeHandler for FullTranscriptInput<'_> {
    type Error = String;

    fn approval_active(&self) -> bool {
        self.runtime.approval_prompt_active()
    }

    // Prompt identities only decide which child an approval belongs to, and
    // this application routes the primary transcript alone.
    fn approval_prompt_id(&self) -> Option<u64> {
        None
    }

    fn root_screen_active(&self) -> bool {
        self.runtime.full_transcript_screen_active()
    }

    fn root_alternate_screen_available(&self) -> bool {
        self.runtime.full_transcript_screen_available()
    }

    fn root_transcript_depth(&self) -> trogonai_harness_output::Depth {
        self.runtime.transcript_depth()
    }

    fn open_root_transcript(&mut self) -> Result<(), Self::Error> {
        self.runtime.open_full_transcript()
    }

    fn close_root_transcript(&mut self) -> Result<(), Self::Error> {
        self.runtime.close_full_transcript()
    }

    fn set_root_transcript_depth(&mut self, depth: trogonai_harness_output::Depth) -> Result<(), Self::Error> {
        self.runtime.set_full_transcript_depth(depth)
    }

    fn scroll_root_transcript(
        &mut self,
        direction: trogonai_harness_input::MouseWheel,
        step: crate::input_full_transcript_runtime::ScrollStep,
    ) {
        self.runtime.scroll_full_transcript(direction, step);
    }

    fn request_modal_frame(&mut self) {
        self.runtime.request_full_transcript_frame();
    }
}

impl EventLoopCallbacks for App<'_> {
    type Error = AppError;

    fn collect_facts(&mut self) -> Result<(), Self::Error> {
        self.loop_collect_facts()
    }

    fn next_collected_byte(&mut self) -> Option<u8> {
        self.loop_next_collected_byte()
    }

    fn handle_byte(&mut self, byte: u8) -> Result<(), Self::Error> {
        self.loop_handle_byte(byte)
    }

    fn settle_delivery_epoch(&mut self) -> Result<(), Self::Error> {
        self.loop_settle_input_delivery_epoch()
    }

    fn commit_frame(&mut self) -> Result<(), Self::Error> {
        self.loop_commit_frame()
    }

    fn exit_requested(&self) -> bool {
        self.exit_requested
    }

    fn record_input(&mut self, _bytes: &[u8]) {}

    fn pause_input_for_frame(&self) -> bool {
        self.providers.runtime.take_info_panel_frame_boundary()
    }
}

impl Drop for App<'_> {
    fn drop(&mut self) {
        let _ = self.deinit_impl(false);
    }
}

/// Constructs and runs the cooperative terminal application used by a
/// WebAssembly embedder.
///
/// # Errors
///
/// Returns application initialization, terminal input, or rendering failures.
#[expect(
    clippy::too_many_arguments,
    reason = "the WASM composition boundary keeps host capabilities explicit"
)]
pub fn run_wasm_terminal<'host>(
    mode: &dyn TerminalMode,
    input: &'host dyn TerminalInput,
    output: &'host dyn TerminalOutput,
    window: &'host dyn TerminalWindow,
    title: &'host dyn TerminalTitle,
    tracer: &'host Tracer,
    providers: AppProviders<'host>,
    version: &str,
    launch: &AppliedInteractiveLaunch,
) -> Result<(), AppError> {
    run_wasm_terminal_with_bootstrap(
        mode,
        input,
        output,
        window,
        title,
        tracer,
        providers,
        version,
        launch,
        |_| Ok(()),
    )
}

/// Constructs, bootstraps, and runs the cooperative terminal application.
///
/// The callback is the hosted equivalent of the native
/// `BootstrapApplication` composition step. It runs after terminal ownership
/// is established and before launch modifiers or input are applied.
///
/// # Errors
///
/// Returns application initialization, bootstrap, terminal input, or rendering
/// failures.
#[expect(
    clippy::too_many_arguments,
    reason = "the WASM composition boundary keeps host capabilities explicit"
)]
pub fn run_wasm_terminal_with_bootstrap<'host, Bootstrap>(
    mode: &dyn TerminalMode,
    input: &'host dyn TerminalInput,
    output: &'host dyn TerminalOutput,
    window: &'host dyn TerminalWindow,
    title: &'host dyn TerminalTitle,
    tracer: &'host Tracer,
    providers: AppProviders<'host>,
    version: &str,
    launch: &AppliedInteractiveLaunch,
    bootstrap: Bootstrap,
) -> Result<(), AppError>
where
    Bootstrap: FnOnce(&mut App<'host>) -> Result<(), AppError>,
{
    let mut app = initialize_cooperative_terminal(
        mode, input, output, window, title, tracer, providers, version, launch, bootstrap,
    )?;
    loop {
        futures_executor::block_on(app.cooperative_transport_pulse())?;
        futures_executor::block_on(app.process_next_cooperative_prompt())?;
        if app.pump_cooperative()?.is_some() {
            break;
        }
    }
    app.release_terminal();
    let _ = app.complete_shutdown();
    Ok(())
}

/// Runs the cooperative terminal on the component lifecycle executor.
///
/// Keeping the lifecycle on one executor lets admitted provider streams remain
/// live while input and frame publication continue between deltas. Input
/// callbacks own synchronous Rust bridges, so this entry requires a component
/// executor rather than a surrounding `futures_executor::LocalPool`. Native
/// Rust callers use [`run_wasm_terminal_with_bootstrap`].
///
/// # Errors
///
/// Returns initialization, bootstrap, terminal input, or rendering failures.
#[expect(
    clippy::too_many_arguments,
    reason = "the WASM composition boundary keeps host capabilities explicit"
)]
pub async fn run_wasm_terminal_with_bootstrap_async<'host, Bootstrap>(
    mode: &dyn TerminalMode,
    input: &'host dyn TerminalInput,
    output: &'host dyn TerminalOutput,
    window: &'host dyn TerminalWindow,
    title: &'host dyn TerminalTitle,
    tracer: &'host Tracer,
    providers: AppProviders<'host>,
    version: &str,
    launch: &AppliedInteractiveLaunch,
    bootstrap: Bootstrap,
) -> Result<(), AppError>
where
    Bootstrap: FnOnce(&mut App<'host>) -> Result<(), AppError>,
{
    let mut app = initialize_cooperative_terminal(
        mode, input, output, window, title, tracer, providers, version, launch, bootstrap,
    )?;
    // WASM hosts drive the interactive lifecycle cooperatively: transport and
    // queued prompts advance between input pumps instead of entering the
    // blocking native input loop.
    loop {
        app.cooperative_transport_pulse().await?;
        app.process_next_cooperative_prompt().await?;
        if app.pump_cooperative()?.is_some() {
            break;
        }
    }
    app.release_terminal();
    let _ = app.complete_shutdown();
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "terminal bootstrap keeps host capabilities explicit"
)]
fn initialize_cooperative_terminal<'host, Bootstrap>(
    mode: &dyn TerminalMode,
    input: &'host dyn TerminalInput,
    output: &'host dyn TerminalOutput,
    window: &'host dyn TerminalWindow,
    title: &'host dyn TerminalTitle,
    tracer: &'host Tracer,
    providers: AppProviders<'host>,
    version: &str,
    launch: &AppliedInteractiveLaunch,
    bootstrap: Bootstrap,
) -> Result<App<'host>, AppError>
where
    Bootstrap: FnOnce(&mut App<'host>) -> Result<(), AppError>,
{
    let mut app = App::init(mode, input, output, window, title, tracer, providers, version)?;
    bootstrap(&mut app)?;
    app.apply_launch(launch)?;
    app.configure_notifications()
        .map_err(|error| AppError::Runtime(error.to_string()))?;
    app.play_startup_sound();
    Ok(app)
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
