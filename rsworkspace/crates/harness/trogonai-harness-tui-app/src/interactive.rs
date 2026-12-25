//! The interactive terminal application: the native app composition, its
//! command hosts, frames and turn workers, and `run_native`.
//!
//! It sees the CLI's entry module through `use trogonai_harness_cli::entry::*`,
//! and the rest of this crate reaches it only through [`run_native`].
#![allow(clippy::wildcard_imports)]

use self::entry_prelude::*;
use trogonai_harness_cli::entry::*;
#[cfg(test)]
use trogonai_harness_host::NoSecretStore;

/// What `entry` had in scope when this module was its child: the application
/// still names these unqualified.
#[allow(unused_imports)]
mod entry_prelude;

use crate::interactive_entry::{
    InteractiveApplication, InteractiveDeps, InteractiveInitError, InteractiveRunError, replace_process_default,
};
use async_trait::async_trait;
use futures_executor::block_on;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use trogonai_harness_agent::app_worker_runtime::{AttentionAlert, sync_approval_prompt, sync_question_prompt};
use trogonai_harness_agent::compaction_trace::{CompactionJournal, SessionTraceJournal};
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::diagnostics::SessionDiagnostics as SessionTraceDiagnostics;
use trogonai_harness_agent::input_interrupt_runtime::InterruptTarget;
use trogonai_harness_agent::input_question_runtime::{
    FreeformVerticalDirection, QuestionActionResult, QuestionTarget, cancel_question_prompt,
    handle_question_action_bounded, route_question_escape_action,
};
use trogonai_harness_agent::model_cache_runtime::{ModelMenuChoice, ModelMenuStep};
use trogonai_harness_agent::prompt_queue::{
    PermissionSnapshot, PromptRoute, QueuedPrompt, QueuedRecovery, SkillBinding, SkillDisplaySpan,
};
use trogonai_harness_agent::question_prompt::{Action as QuestionAction, QuestionPrompt};
use trogonai_harness_agent::render_metrics::{Kind as RenderEventKind, RenderJournal};
use trogonai_harness_agent::startup_state::{self, StartupState};
use trogonai_harness_agent::tool_runtime::{ToolCallJournal, ToolMachine, execute_authorized};
use trogonai_harness_agent::worker_event::WorkerEvent;
use trogonai_harness_agent::worker_runtime::WorkerRuntime;
use trogonai_harness_agent::worker_state::QuestionPromptSource;
use trogonai_harness_agent::{AttentionRequiredCheckpoint, LifecycleContext};
use trogonai_harness_auth::{
    AuthMode, AuthStatus, BrowserPrompt, GatewayTeamStatus, LoadMode, MissingHelpSurface, PollSeams,
    SelectedCredential, SignIn, StoredKeyReadStatus, logout,
};
use trogonai_harness_background::notification::{Cue, Notification, NotificationProvider, Preferences};
use trogonai_harness_background::notification_queue::{
    Attention, CuePlayer, NotificationQueue, NotificationSink, TurnEnd,
};
use trogonai_harness_background::sound::{Bell, Player as SoundPlayer, Surroundings};
use trogonai_harness_cli::http_capture::ObservedHttpTransport as NativeHttpTransport;
use trogonai_harness_commands::help::render_slash_help;
use trogonai_harness_commands::session::{
    ModelAbilities, PreferenceCommit, SessionCommandHost, handle_allowlist, handle_model, handle_permissions,
    handle_settings, select_catalog_model, select_model_from_picker, toggle_fast,
};
use trogonai_harness_commands::settings_notice::{ReportedFailure, ResolutionFailure};
use trogonai_harness_commands::{CommandHandlers, SLASH_REGISTRY};
use trogonai_harness_config::configured_provider::Registry as ConfiguredProviderRegistry;
use trogonai_harness_config::menu::Menu as SettingsMenu;
use trogonai_harness_config::menu::StatuslineMenu;
use trogonai_harness_config::settings_store::CommitOutcome;
use trogonai_harness_config::{
    Change as SettingsChange, DetailedSettings, PermissionMutation, SettingsModel, SoundLevel, UserSettingsPatch,
};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::{AttentionKind, DuplicateHandlerNameError, Scope};
use trogonai_harness_contracts::{ToolContext, ToolResultStore};
use trogonai_harness_core::app::{
    App as InteractiveApp, AppError as InteractiveAppError, AppProviders as InteractiveProviders,
    AppliedInteractiveLaunch, FOOTER_ROWS, InteractiveNotificationProvider, LaunchResumeTarget, ModelMenuAcceptance,
    SessionResumeError,
};
use trogonai_harness_core::app_bootstrap_runtime::BootstrapConfig;
use trogonai_harness_core::app_pending_submission_runtime::CredentialReadiness;
use trogonai_harness_core::app_render_runtime::pending_prompt_activity_visible;
use trogonai_harness_core::background_task::BackgroundTask;
use trogonai_harness_core::command_effects::{
    RenameOutcome, compose_mcp_outcome, handle_rename_command, mcp_failure_notice, mcp_reload_notice,
};
use trogonai_harness_core::trace_report::{self, Sections as TraceSections, ShutdownStage, Summary as TraceSummary};
use trogonai_harness_gateway::CreditsSource;
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogRequest, CatalogSource, CatalogView};
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_host::terminal_resize::{TerminalResize, TerminalResizes};
use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow};
use trogonai_harness_host::tmux_reset::clear_tmux_screen_and_history;
use trogonai_harness_host::{
    CancelToken, Clipboard, Clock, Entropy, Environment, NoSoundPlayer, PrivateDirHandle, ProcessSpawn,
    ProgramClipboard, Timer, Tracer, UrlOpener, trace_log,
};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_host_native::terminal_resize::NativeTerminalResize;
use trogonai_harness_images::catalog::ImageIdCounter;
use trogonai_harness_images::commands::ImageComposer;
use trogonai_harness_images::placeholder::ImagePlaceholderSpan;
use trogonai_harness_images::{CaptureBudget, ImageAdmission, ImageSource, SnapshotDirectory, SnapshotFailureError};
use trogonai_harness_input::InputLimits;
use trogonai_harness_input::{
    Action as InputAction, ModelPickerStage, Owner as InputOwner, RejectionNotice, SkillToken,
};
use trogonai_harness_interaction::app_commands::{
    Handlers as AppCommandHandlers, ParsedSoundCommand, SettingsCatalogState, SettingsCommandHost,
    TraceReportDisposition, WorkspaceCommandFailure, WorkspaceCommandHost, WorkspaceCommandResult,
    WorkspaceMutationHost, copy_last_reply, format_trace_notice, handle_workspace_command,
    try_begin_workspace_mutation,
};
use trogonai_harness_interaction::app_session_runtime::{
    HistoryAppendMode, HistoryAppendOutcome, NativePersistence as SessionPersistence, RenameSessionError,
    ResumeHandoff, SessionPageRequest, SessionPickerScope, SessionTitleError, list_resumable_page_for_scope,
};
use trogonai_harness_interaction::input_completion_runtime::{
    route_session_picker_move, sync_session_picker_window_start,
};
use trogonai_harness_interaction::input_limit_feedback::{
    InputLimitFeedbackSink, InputLimitSurface, report as report_input_limit,
};
use trogonai_harness_interaction::input_submit_runtime::{
    PendingPromptDraft, PendingSkillDisplaySpan, PendingSkillRefresh, PendingSubmission, State as SubmissionState,
};
use trogonai_harness_mcp::command_provider::{
    AuthenticationStart as McpAuthenticationStart, Provider as McpCommandProvider,
    ProviderError as McpCommandProviderError, Request as McpCommandRequest,
    ServerAuthentication as McpServerAuthentication, ServerCatalog as McpServerCatalog,
};
use trogonai_harness_mcp::server_runtime::diagnostics::server_diagnostics;
use trogonai_harness_mcp::server_runtime::logout::authentication_server;
use trogonai_harness_mcp::server_runtime::lookup::find_server;
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_output::compaction_activity::{Feedback as CompactionFeedback, Outcome as CompactionOutcome};
use trogonai_harness_output::status::StatusSnapshot;
use trogonai_harness_permissions::approval::{Action as DecisionAction, Event as DecisionEvent};
use trogonai_harness_permissions::approval_prompt::ApprovalPrompt;
use trogonai_harness_permissions::session_state::ConfirmedDecision;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{PermissionRuleSet, RuleGate};
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_info_panel::InfoPanelRows;
use trogonai_harness_render::footer_render_input::{
    HelpMenuProjection, McpMenuRows, ModelMenuCatalogState as RenderModelMenuCatalogState,
    ModelMenuFailure as RenderModelMenuFailure, ModelMenuItem as RenderModelMenuItem,
    ModelMenuLoadState as RenderModelMenuLoadState, ModelMenuOptionsProjection, ModelMenuProjection, ModelMenuSource,
    QuestionProjection, RenderContext, SessionMenuProjection, SettingsMenuProjection, SkillsMenuProjection,
    StatuslineMenuProjection, UsageMenuProjection, WorkspaceMenuProjection, help_menu_projection,
    model_menu_projection, settings_menu_projection, skills_menu_projection, statusline_menu_projection,
    usage_menu_projection, workspace_menu_projection,
};
use trogonai_harness_render::footer_surface_frame::FooterFramePaintTrace;
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::frame_layout::CommittedLayoutSnapshot;
use trogonai_harness_render::question_freeform_layout;
use trogonai_harness_render::question_ui::{QuestionPanelEntry, QuestionPanelOption, compose_question_resolutions};
use trogonai_harness_render::render_request::{AttemptSnapshot, Reason, RenderRequestState};
use trogonai_harness_render::transcript_blocks::{RawEntryClass, Styles as TranscriptStyles};
use trogonai_harness_render::transcript_runtime::TranscriptCommitDiagnosticState;
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_session::layout::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode as SessionOpenMode;
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_session::usage_menu::State as UsageMenu;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{FALLBACK_TITLE, ResumableSessionPage};
use trogonai_harness_skills::commands::{
    CommandRequest as SkillsCommandRequest, CommandResult as SkillsCommandResult, Provider as SkillsCommandProvider,
};
use trogonai_harness_skills::{InstallHost, ManagedSkills, SkillHost, SkillName, trace_diagnostics};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_tooling::command_output::Stream as CommandOutputStream;
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CommandHost, Dispatcher, DynamicToolCatalog, HookRuntime, HookRuntimeView,
    HostSandboxDefault, Registry, ResolvedAdmission,
};
use trogonai_harness_tools::builtin_tools::builtin_registry_sharing;
use trogonai_harness_tools::install_skill::InstallSeams;
use trogonai_harness_types::lifecycle::{StreamState, TurnPhase};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{
    CredentialSource, FinishedPrompt, HistoryTurn, PersistedToolResult, SemanticNotice, SessionId, ToolActivityKind,
    ToolCall, ToolLifecycleId, ToolOutcomeKind,
};
use trogonai_harness_types::{Layout, Metrics, ReasoningEffort};
use trogonai_harness_workspace::resolve::PathResolver;
use trogonai_harness_workspace::{
    AccessScope, ChangeTracker, DirectoryMenu, FileChange, Mutation, Reconciliation, UndoError, Undone, WorkspaceRoot,
    WorkspaceSnapshot,
};

use futures_util::future::{Either, select};
use native_auth_picker::{GatewayFailure, LoginEnd, LoginEvent};
use native_mcp_menu::{MenuEffectFailure, PreviewTarget};
use trogonai_harness_cli::ask::mcp_bridge::{AskMcpError, MenuFeatureAnswer, MenuFeatureAsk};
use trogonai_harness_cli::surface::provider_activation::ProviderLoginFailure;
use trogonai_harness_commands::session::{EffortAvailability, EffortRequest, effort_request};
use trogonai_harness_host::job_control::JobControl as _;
use trogonai_harness_mcp::menu_state;
use trogonai_harness_render::facade::TerminalRgb;
use trogonai_harness_render::theme_loader::ProfileThemeReader;
use trogonai_harness_text::theme::{ParseOptions, builtin, resolve_named, source_name};
use trogonai_harness_tui::mcp_menu_presentation as presentation;

use constants::{NATIVE_CLEAR_PROBE_COOLDOWN, NATIVE_WORKER_STACK_BYTES, SESSION_IMAGE_DIR};

mod constants;
mod native_auth_picker;
mod native_bootstrap;
mod native_fork_menu;
mod native_info_panel;
mod native_mcp_authentication;
mod native_mcp_menu;
mod native_turn_queue;
mod native_upgrade;
mod native_worker;
mod owned_direct_command;
mod owned_turn_runtime;
mod owned_worker;
mod program_status;
mod session_hooks;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelCatalogRevalidation {
    Activity,
    PickerOpen,
}

/// The workspace the composer's `@` file picker searches, indexed from the
/// directory the run started in.
fn native_file_workspace(machine: &Machine) -> Option<trogonai_harness_workspace::SharedWorkspace> {
    let root = WorkspaceRoot::new(machine.working_directory.to_string_lossy().into_owned()).ok()?;
    Some(trogonai_harness_workspace::SharedWorkspace::new(
        trogonai_harness_workspace::WorkspaceRuntime::new(
            root,
            WorkspaceAccess::empty(false),
            Arc::clone(&machine.files),
            true,
        ),
    ))
}

/// Registers `ask_user_question` with somebody at the terminal to put its
/// questions to, the one way [`run_native_interactive`] ever does it.
///
/// This is the one surface that has somebody, so it is the one surface that gets a real [`trogonai_harness_cli::ask::question_asker::NativeWorkerAsker`].
///
/// `worker`, `transcript`, `timer`, `tracer` and `cancel` are the exact
/// values [`run_native_interactive`] goes on to put in its
/// `NativeAppRuntimeComposition`, not look-alike copies: the asker this
/// registers answers on the same worker the footer question panel polls,
/// wakes the same transcript render queue, and is stopped by the same
/// composition-wide cancel token [`NativeAppRuntimeComposition::execute_tool_call`]
/// already hands every dynamically-dispatched tool call's `ToolContext`
/// (see [`trogonai_harness_cli::ask::mcp_bridge::NativeLiveMcpCaller`]'s own
/// `cancel: self.cancel.clone()` for the precedent).
///
/// # Panics
///
/// Never: `ask_user_question` is a distinct shipped name.
fn register_ask_user_question_interactive(
    registry: &mut Registry,
    worker: &Arc<Mutex<WorkerRuntime>>,
    transcript: &Arc<std::sync::Mutex<TranscriptRuntime>>,
    timer: &Arc<dyn Timer>,
    tracer: &Arc<Tracer>,
    cancel: &CancelToken,
) -> Result<(), String> {
    let waker_transcript = Arc::clone(transcript);
    let wake_ui: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if let Ok(mut transcript) = waker_transcript.lock() {
            transcript.render_requests.request(Reason::Modal);
            transcript.render_requests.request(Reason::Footer);
        }
    });
    registry
        .register(Arc::new(AskUserQuestionTool::new().asking(Arc::new(
            trogonai_harness_cli::ask::question_asker::NativeWorkerAsker {
                worker: Arc::clone(worker),
                wake_ui,
                timer: Arc::clone(timer),
                tracer: Arc::clone(tracer),
                cancel: cancel.clone(),
            },
        ))))
        .map_err(|error| error.to_string())
}

/// Owned seams a background thread resolves a startup credential from.
///
/// [`ProfileSeams::resolver`] borrows `machine` and itself, which a
/// `BackgroundTask` closure cannot hold past the call that spawned it; this
/// is the same seams, Arc-cloned, so the resolution backing the first frame's
/// deferred credential can run on its own thread.
pub(crate) struct CredentialResolverSeams {
    sessions: Arc<SessionStore>,
    secrets: Arc<dyn SecretStore>,
    transport: Arc<dyn OAuthTransport>,
    environment: Arc<dyn Environment>,
    clock: Arc<dyn Clock>,
    configured_providers: Arc<ConfiguredProviderRegistry>,
}

impl CredentialResolverSeams {
    fn resolver(&self) -> CredentialResolver<'_> {
        CredentialResolver::new(
            &self.sessions,
            self.secrets.as_ref(),
            self.transport.as_ref(),
            self.environment.as_ref(),
            self.clock.as_ref(),
        )
        .with_configured_providers(self.configured_providers.as_ref())
    }
}

fn usage_minute(at: UnixMillis) -> i64 {
    at.as_millis().div_euclid(60_000)
}

/// The model rows `/usage` has room for in `layout`, as the footer draws it.
fn usage_visible_model_items(menu: &UsageMenu, layout: Layout) -> usize {
    let projection = usage_menu_projection(menu);
    let visible_rows = trogonai_harness_render::footer_compact_command_menu::desired_row_count(
        &trogonai_harness_render::footer_render_input::CompactCommandMenuProjection::Usage(projection),
        layout.cols(),
    )
    .min(layout.rows().saturating_sub(3));
    usize::from(
        trogonai_harness_render::footer_compact_command_menu::usage_visible_model_items(&projection, visible_rows),
    )
}

/// What a deferred startup credential resolution settles.
///
/// Mirrors the two [`trogonai_harness_agent::startup_state::StartupState`] fields a stored
/// credential load would otherwise fill in before the first frame.
pub(crate) struct StartupCredentialOutcome {
    credential: Option<SelectedCredential>,
    stored_key_status: StoredKeyReadStatus,
}

/// Spawns the background resolution [`run_native_interactive`] joins or polls
/// instead of blocking the first frame on a stored-credential read.
///
/// Resolves with `LoadMode::Stored` (no network refresh), off the calling
/// thread.
fn spawn_startup_credential_task(
    seams: CredentialResolverSeams,
    active_provider: ProviderId,
    preferred_source: Option<CredentialSource>,
) -> BackgroundTask<StartupCredentialOutcome> {
    BackgroundTask::spawn(move || {
        let resolver = seams.resolver();
        let resolution = futures_executor::block_on(resolver.resolve_for_provider(
            LoadMode::Stored,
            active_provider,
            preferred_source,
            &CancelToken::new(),
        ));
        StartupCredentialOutcome {
            credential: resolution.credential,
            stored_key_status: resolution.stored_key_status,
        }
    })
}

/// Opens the sign-in page as soon as the poll loop is willing to launch it.
struct ImmediateOpenBrowser;

#[async_trait]
impl BrowserRequest for ImmediateOpenBrowser {
    async fn asked_within(&self, _slice: Duration) -> bool {
        true
    }
}

/// Owned clones of the same seams [`ProfileSeams::resolver`] borrows, for a
/// resolution that runs on a background thread instead of blocking the first
/// frame on that borrow of `machine`.
fn credential_resolver_seams(seams: &ProfileSeams, machine: &Machine) -> CredentialResolverSeams {
    CredentialResolverSeams {
        sessions: Arc::clone(&seams.sessions),
        secrets: Arc::clone(&seams.secrets),
        transport: Arc::clone(&seams.transport),
        environment: Arc::clone(&machine.environment),
        clock: Arc::clone(&machine.clock),
        configured_providers: Arc::clone(&seams.configured_providers),
    }
}

impl InteractiveApplication for InteractiveApp<'_> {
    type Error = InteractiveAppError;

    fn start_mcp_discovery(&mut self) {
        InteractiveApp::start_mcp_discovery(self);
    }

    fn rebind_after_init(&mut self) {
        InteractiveApp::rebind_after_init(self);
    }

    fn start_resumed_session_warmup(&mut self) {
        InteractiveApp::start_resumed_session_warmup(self);
    }

    fn configure_notifications(&mut self) -> Result<(), Self::Error> {
        InteractiveApp::configure_notifications(self).map_err(|error| InteractiveAppError::Runtime(error.to_string()))
    }

    fn play_startup_sound(&mut self) {
        InteractiveApp::play_startup_sound(self);
    }

    fn start_auto_upgrade(&mut self) {
        InteractiveApp::start_auto_upgrade(self, env!("CARGO_PKG_VERSION"));
    }

    fn start_file_index(&mut self) {
        let _ = futures_executor::block_on(InteractiveApp::start_file_index(self));
    }

    fn start_model_cache_warmup(&mut self) {
        InteractiveApp::start_model_cache_warmup(self);
    }

    fn run(&mut self) -> Result<(), InteractiveRunError<Self::Error>> {
        match InteractiveApp::run(self) {
            Ok(trogonai_harness_tui::event_loop::ExitCause::RequestedExit) => Ok(()),
            Ok(trogonai_harness_tui::event_loop::ExitCause::InputClosed) => {
                Err(InteractiveRunError::TerminalInputClosed)
            }
            Err(error) => Err(InteractiveRunError::Unexpected(error)),
        }
    }

    fn release_terminal(&mut self) {
        InteractiveApp::release_terminal(self);
    }

    fn take_upgrade_relaunch_request(&mut self) -> Option<trogonai_harness_upgrade::RelaunchRequest> {
        InteractiveApp::take_upgrade_relaunch_request(self)
    }

    fn shutdown(&mut self) -> crate::interactive_entry::Shutdown {
        let resume_handoff_columns = InteractiveApp::resume_handoff_columns(self);
        let handoff = InteractiveApp::complete_shutdown(self);
        let failure = InteractiveApp::take_shutdown_failure(self);
        crate::interactive_entry::Shutdown {
            relaunch: None,
            handoff,
            resume_handoff_columns,
            failure,
        }
    }

    fn format_resume_handoff(session_id: &str, terminal_columns: u16) -> Option<String> {
        Some(InteractiveApp::format_resume_handoff(session_id, terminal_columns))
    }
}

struct OutputBell;

impl Bell for OutputBell {
    fn ring(&self) {
        let _ = write_real_stdout("\x07");
    }
}

struct NativeNotificationSink {
    queue: Arc<std::sync::Mutex<NotificationQueue>>,
    presentation_pending: Arc<std::sync::Mutex<bool>>,
}

impl NotificationSink for NativeNotificationSink {
    fn preferences(&self) -> Preferences {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preferences()
    }

    fn queue(&self, notification: Notification) {
        *self
            .presentation_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .queue(notification, true);
    }
}

struct NativeNotifications<'a> {
    sink: Arc<NativeNotificationSink>,
    player: std::sync::Mutex<SoundPlayer<'a>>,
    lifecycle_runtime: std::sync::Mutex<Option<HookRuntime>>,
}

impl<'a> NativeNotifications<'a> {
    fn new(machine: &'a Machine, bell: &'a OutputBell) -> Self {
        let sink = Arc::new(NativeNotificationSink {
            queue: Arc::new(std::sync::Mutex::new(NotificationQueue::new())),
            presentation_pending: Arc::new(std::sync::Mutex::new(false)),
        });
        Self {
            sink,
            player: std::sync::Mutex::new(SoundPlayer::new(Surroundings {
                bell,
                files: machine.files.as_ref(),
                environment: machine.environment.as_ref(),
                entropy: machine.entropy.as_ref(),
                player: &NoSoundPlayer,
            })),
            lifecycle_runtime: std::sync::Mutex::new(Some(HookRuntime::new(Arc::new(machine.tracer())))),
        }
    }
}

impl CuePlayer for NativeNotifications<'_> {
    fn play(&self, cue: Cue) {
        futures_executor::block_on(
            self.player
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .play(cue),
        );
    }

    fn play_attention(&self, cue: Cue) {
        futures_executor::block_on(
            self.player
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .play_attention(cue),
        );
    }
}

impl NotificationProvider for NativeNotifications<'_> {
    fn configure(&self) -> Result<(), DuplicateHandlerNameError> {
        Ok(())
    }

    fn set_preferences(&self, preferences: Preferences) {
        self.sink
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_preferences(preferences);
    }

    fn preferences(&self) -> Preferences {
        self.sink.preferences()
    }

    fn max_enabled(&self) -> bool {
        self.sink
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_enabled()
    }

    fn queue(&self, notification: Notification) {
        self.sink.queue(notification);
    }

    fn presentation_finished(&self) {
        *self
            .sink
            .presentation_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
    }

    fn flush(&self) {
        let presentation_pending = *self
            .sink
            .presentation_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sink
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .flush(self, presentation_pending);
    }

    fn play_cue(&self, cue: Cue) {
        self.sink
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .play_cue(self, cue);
    }

    fn play_max_cue(&self, cue: Cue) {
        self.sink
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .play_max_cue(self, cue);
    }

    fn dispatch_attention_required(&self, _turn_id: trogonai_harness_types::TurnId, _kind: AttentionKind) {}
}

impl InteractiveNotificationProvider for NativeNotifications<'_> {
    fn configure_lifecycle(&self) -> Result<HookRuntimeView, DuplicateHandlerNameError> {
        let sink = Arc::clone(&self.sink) as Arc<dyn NotificationSink>;
        let turn_end = Arc::new(TurnEnd::new(Arc::clone(&sink)));
        let Some(mut runtime) = self
            .lifecycle_runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return Err(DuplicateHandlerNameError {
                name: trogonai_harness_contracts::hook::Hook::name(turn_end.as_ref()).clone(),
            });
        };
        runtime.register_post_turn_end(turn_end)?;
        runtime.register_attention_required(Arc::new(Attention::new(sink)))?;
        trogonai_harness_cli::hook_component_selection::register(&mut runtime)?;
        Ok(runtime.freeze())
    }
}

type QueuedPromptRunner = Arc<
    dyn Fn(&QueuedPrompt, trogonai_harness_cli::ask::run::LiveTurnState, Arc<StartupState>) -> Result<(), String>
        + Send
        + Sync
        + 'static,
>;

fn spawn_native_worker_thread(runtime: &NativeAppRuntimeComposition<'_>) -> Result<(), String> {
    let owned = runtime.owned_turn_runtime();
    let handle = std::thread::Builder::new()
        .name("trogonai-native-worker".to_owned())
        .stack_size(NATIVE_WORKER_STACK_BYTES)
        .spawn(move || owned.worker_loop())
        .map_err(|error| error.to_string())?;
    *runtime.worker_join.lock().map_err(|_| "worker join lock poisoned")? = Some(handle);
    Ok(())
}

struct InteractiveDynamicTools {
    selected: Vec<String>,
}

#[async_trait(?Send)]
impl DynamicToolCatalog for InteractiveDynamicTools {
    async fn is_available(&self, name: &trogonai_harness_types::ToolName) -> bool {
        self.selected.iter().any(|selected| selected == name.as_str())
    }
}

enum InterruptedHint {
    Captured {
        prior: trogonai_harness_session::latest_pointer::LatestPointer,
        fresh_session: SessionId,
    },
    Running {
        prior: trogonai_harness_session::latest_pointer::LatestPointer,
        fresh_session: SessionId,
        cancel: CancelToken,
        task: BackgroundTask<trogonai_harness_session::interrupted_observation::InterruptedObservation>,
    },
}

impl InterruptedHint {
    fn cancel(self) {
        if let Self::Running { cancel, task, .. } = self {
            cancel.cancel();
            drop(task);
        }
    }
}

async fn bounded_interrupted_observation(
    observation: impl std::future::Future<
        Output = trogonai_harness_session::interrupted_observation::InterruptedObservation,
    >,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> trogonai_harness_session::interrupted_observation::InterruptedObservation {
    let observation = std::pin::pin!(observation);
    let deadline = std::pin::pin!(timer.sleep(Duration::from_secs(2)));
    let bounded = std::pin::pin!(select(observation, deadline));
    let cancelled = std::pin::pin!(cancel.cancelled());
    match select(bounded, cancelled).await {
        Either::Left((Either::Left((result, _)), _)) => result,
        _ => trogonai_harness_session::interrupted_observation::InterruptedObservation::Unavailable,
    }
}

struct SessionCatalogWarmupTask {
    generation: u64,
    handle: JoinHandle<Result<ResumableSessionPage, InvalidSessionListLimitError>>,
}

type SessionMenuChoiceTask = JoinHandle<Result<trogonai_harness_session::LoadedWritableSession, SessionResumeError>>;

/// What resuming a session for writing waits on and what it is opened with.
fn session_resume_options() -> Result<ResumeOptions, SessionResumeError> {
    Ok(ResumeOptions {
        allow_large_legacy: false,
        seed_preferences: Some(trogonai_harness_session::DurableSessionPreferences::new(
            ModelId::new(DEFAULT_MODEL).map_err(|error| error.to_string())?,
        )),
        log: SessionLogOptions::default(),
        keep_recorded_workspace: false,
    })
}

/// Opens a saved session for writing, waiting out a commit another process holds.
///
/// Only the launch's own request has a resume view admitted at startup;
/// a session chosen later in the picker is opened afresh.
async fn open_session_for_write(
    store: &trogonai_harness_session::store::SessionStore,
    image_repair: &SessionImageRepair,
    target: &trogonai_harness_session::ResumeTarget,
    admission: Option<trogonai_harness_session::writable::ResumeViewAdmission>,
    timer: &Arc<dyn Timer>,
    host: &SessionHost<'_>,
) -> Result<trogonai_harness_session::LoadedWritableSession, SessionResumeError> {
    let wait = HeldCommitWait {
        within: Duration::from_secs(5),
        clock: Arc::clone(host.clock),
        timer: Arc::clone(timer),
        cancel: host.cancel.clone(),
    };
    let options = session_resume_options()?;
    let writable = if let Some(admission) = admission {
        let expected = admission.session_id().clone();
        store
            .resume_admitted_for_write(admission, &expected, &options, image_repair, &wait, host)
            .await
    } else {
        store
            .resume_target_for_write(target, &options, image_repair, &wait, host)
            .await
    };
    writable.map_err(SessionResumeError::from)
}

fn native_reload_completion(
    completion: trogonai_harness_cli::ask::mcp_reload::ReloadCompletion,
) -> trogonai_harness_core::app::McpReloadCompletion {
    if completion.failed {
        trogonai_harness_core::app::McpReloadCompletion::PublishedWithFailure {
            generation: completion.generation,
            error: "MCP reloaded, but some servers are unavailable.".to_owned(),
        }
    } else {
        trogonai_harness_core::app::McpReloadCompletion::Published(completion.generation)
    }
}

/// The sound preferences a `/sound` patch saves; a key it leaves out is off.
fn sound_preferences(patch: &UserSettingsPatch) -> Preferences {
    Preferences {
        turn_end: patch.notification_turn_end.unwrap_or(false),
        attention_required: patch.notification_attention_required.unwrap_or(false),
        max: patch.notification_max.unwrap_or(false),
    }
}

/// Hands sound preferences a `/sound` change saved to the App's notification
/// queue, once.
fn apply_pending_notification_preferences(
    pending: &Mutex<Option<Preferences>>,
    notifications: &dyn NotificationProvider,
) {
    let preferences = pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(preferences) = preferences {
        notifications.set_preferences(preferences);
    }
}

/// Plays the cue an approval or question queued since the last loop pass, if
/// one did, and only once.
///
/// The App's notification queue is otherwise never played in the native CLI:
/// its frame renderer has no notification step. An attention cue does not wait
/// for the screen, because the question is the thing on screen.
fn play_queued_attention(queued: &std::sync::atomic::AtomicBool, notifications: &dyn NotificationProvider) {
    if queued.swap(false, std::sync::atomic::Ordering::SeqCst) {
        notifications.flush();
    }
}

/// Why publishing a finished prompt failed.
enum PromptAppendFailure {
    /// The turn's save was refused. The interaction layer records it, and writing
    /// the kept turn clears it, so publishing must not record it again.
    SaveRefused(String),
    /// Anything else publishing the turn failed with.
    Failed(String),
}

struct NativeAppRuntimeComposition<'host> {
    program_status: Arc<Mutex<program_status::Reporter>>,
    clock: &'host dyn Clock,
    output: &'host dyn TerminalOutput,
    window: &'host dyn TerminalWindow,
    clock_handle: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    cancel: CancelToken,
    session: Arc<Mutex<SessionRuntime>>,
    session_persistence: Arc<std::sync::Mutex<SessionPersistence>>,
    session_store: trogonai_harness_session::store::SessionStore,
    session_catalog_warmup: Mutex<Option<SessionCatalogWarmupTask>>,
    /// The session the picker chose, opening on its own thread so a held session cannot stall
    /// input; the input thread installs it once it opens.
    session_menu_choice: Mutex<Option<SessionMenuChoiceTask>>,
    interrupted_hint: Mutex<Option<InterruptedHint>>,
    writable: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    image_repair: Arc<SessionImageRepair>,
    transcript: Arc<std::sync::Mutex<TranscriptRuntime>>,
    clipboard: &'host dyn Clipboard,
    url_opener: Arc<dyn UrlOpener>,
    mcp: Arc<Mutex<Option<McpRuntime>>>,
    mcp_commands: &'host McpCommands,
    skills_commands: Option<&'host dyn SkillsCommandProvider>,
    credits: Option<&'host dyn CreditsSource>,
    model_catalog: Option<&'host dyn CatalogSource>,
    /// Owned handle to the same catalog route as [`Self::model_catalog`],
    /// bridged onto the synchronous [`ModelCatalogSource`] seam so the
    /// model-cache warmup thread can hold it past this call's borrow.
    model_catalog_warmup: Option<Arc<dyn trogonai_harness_agent::model_cache_runtime::ModelCatalogSource>>,
    mcp_seams: Rc<trogonai_harness_cli::ask::mcp_seams::AskMcpSeams>,
    load_mcp_runtime: trogonai_harness_cli::ask::run::LoadMcpRuntimeFn,
    mcp_on_use: Mutex<native_mcp_configuration::OnUse>,
    mcp_reload_pending: std::sync::Mutex<Option<trogonai_harness_core::app::McpReloadCompletion>>,
    mcp_authentication_pending: std::sync::Mutex<Option<native_mcp_authentication::PendingMcpAuthentication>>,
    mcp_startup_notice: std::sync::Mutex<McpStartupNotice>,
    mcp_availability: Arc<Mutex<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>,
    environment: Arc<dyn Environment>,
    host: Host,
    files: Arc<dyn FileSystem>,
    /// The file changes this session can take back.
    change_tracker: Arc<futures_util::lock::Mutex<ChangeTracker>>,
    tool_registry: Registry,
    permission_rules: std::sync::Mutex<PermissionRuleSet>,
    /// Where the automatic reviewer sends its requests.
    ///
    /// The reviewer itself is not cached: it is rebuilt from the live
    /// [`Self::startup`] state on each admission check, via
    /// [`Self::automatic_reviewer`], so a credential that resolves after
    /// bootstrap is picked up for the rest of the session instead of being
    /// missed for good.
    review_endpoint: trogonai_harness_gateway::GatewayEndpoint,
    workspace_root: PathBuf,
    /// Directories this run reaches beyond the primary workspace root.
    workspace_access: std::sync::Mutex<WorkspaceAccess>,
    /// The workspace the composer's `@` file picker searches.
    file_workspace: Option<trogonai_harness_workspace::SharedWorkspace>,
    login_shell: Option<PathBuf>,
    run_queued_prompt: QueuedPromptRunner,
    resizes: std::sync::Mutex<Option<Box<dyn TerminalResizes>>>,
    lifecycle_view: std::sync::Mutex<HookRuntimeView>,
    lifecycle_scope: Scope,
    /// What `SessionStart` and `SessionEnd` were last told about the live
    /// session.
    session_hooks: session_hooks::SessionHooks,
    /// Sound preferences a `/sound` change saved, waiting for the next loop
    /// pass to hand them to the App, which holds the notification queue.
    pending_notification_preferences: Mutex<Option<Preferences>>,
    /// Set when an approval or question asked hooks for attention, so the next
    /// loop pass plays whatever cue that queued. Nothing else plays the App's
    /// notification queue in the native CLI.
    attention_queued: std::sync::atomic::AtomicBool,
    worker: Arc<Mutex<WorkerRuntime>>,
    diagnostics: Arc<SessionTraceJournal>,
    durable_queue: Arc<Mutex<native_turn_queue::NativeTurnQueue>>,
    worker_cv: Arc<Condvar>,
    worker_shutdown: Arc<AtomicBool>,
    worker_join: Mutex<Option<JoinHandle<()>>>,
    publication: Arc<Mutex<bool>>,
    publication_generation: Arc<std::sync::atomic::AtomicU64>,
    pending_finished_prompt: Arc<Mutex<Option<FinishedPrompt>>>,
    direct_commands: Arc<
        Mutex<std::collections::HashMap<trogonai_harness_types::TurnId, trogonai_harness_terminal::text::CommandText>>,
    >,
    /// Cancel token for the turn currently running on the worker thread.
    ///
    /// Fresh per turn so cancelling one prompt does not poison later ones.
    /// Cleared when the turn finishes; Ctrl-C and shutdown cancel through it.
    active_turn_cancel: Arc<Mutex<Option<CancelToken>>>,
    /// Footer approval mirrored from [`Self::worker`]'s pending permission.
    approval_prompt: Mutex<ApprovalPrompt<'static>>,
    /// Footer question batch mirrored from [`Self::worker`]'s pending question.
    ///
    /// Held the same way the approval prompt is, and for the same reason: the
    /// worker thread raises the batch, the UI thread draws it and answers it.
    question_prompt: Mutex<QuestionPrompt>,
    /// One visible complaint per field that filled up, so a held key does
    /// not write a notice per rejected byte.
    input_limit_rejection: Mutex<RejectionNotice>,
    /// Live turn clock the footer paints as "• Thinking".
    stream: Arc<Mutex<StreamState>>,
    submission: Arc<Mutex<SubmissionState>>,
    tracer: Arc<Tracer>,
    worker_started: AtomicBool,
    launch: std::sync::Mutex<AppliedInteractiveLaunch>,
    handoff: std::sync::Mutex<Option<ResumeHandoff>>,
    upgrade: native_upgrade::Runtime,
    lifecycle_events: Arc<std::sync::Mutex<Vec<&'static str>>>,
    processed_prompts: Arc<std::sync::Mutex<Vec<String>>>,
    historical_session_labels: RefCell<trogonai_harness_core::app_session_runtime::HistoricalSessionLabels>,
    frame: std::sync::Mutex<NativeFrameState>,
    managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    gateway_pool: Arc<trogonai_harness_host_native::HttpPool>,
    provider_selection: std::sync::Mutex<trogonai_harness_core::app_provider_runtime::Runtime>,
    render_theme: Arc<std::sync::Mutex<RenderTheme>>,
    startup: Arc<Mutex<Option<Arc<StartupState>>>>,
    session_commands: std::sync::Mutex<NativeSessionCommandState>,
    settings_catalog: std::sync::Mutex<SettingsCatalogState>,
    settings_menu: std::sync::Mutex<SettingsMenu>,
    statusline_menu: std::sync::Mutex<StatuslineMenu>,
    workspace_menu: std::sync::Mutex<DirectoryMenu>,
    mcp_menu: std::sync::Mutex<trogonai_harness_mcp::menu_state::State>,
    mcp_menu_view: std::sync::Mutex<native_mcp_menu::NativeMcpMenuView>,
    help_menu: std::sync::Mutex<trogonai_harness_commands::HelpMenu>,
    usage_menu: std::sync::Mutex<UsageMenu>,
    fork_menu: std::sync::Mutex<native_fork_menu::ForkMenu>,
    info_panel: std::sync::Mutex<native_info_panel::NativeInfoPanel>,
    auth_picker: std::sync::Mutex<native_auth_picker::NativeAuthPicker>,
    /// What `/usage` shows, fetched from the sign-in's provider; absent in
    /// runs that never open it.
    usage_dashboard: Option<trogonai_harness_usage::dashboard::Dashboard>,
    skills: std::sync::Mutex<trogonai_harness_skills::runtime::SkillRuntime>,
    model_cache: Arc<std::sync::Mutex<trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime>>,
    settings_store: Option<&'host futures_util::lock::Mutex<Store>>,
    /// Snapshot files a cancelled or edited turn stopped pointing at, waiting
    /// for the next pass of the loop to delete them.
    snapshot_discarder: Arc<NativeSnapshotDiscarder>,
    /// Profile private store used by `/login`, `/logout` and the shutdown
    /// report `/trace` shows, when this run has one.
    auth_home: Option<PrivateStore>,
    auth_secrets: Arc<dyn SecretStore>,
    auth_transport: Arc<dyn OAuthTransport>,
    auth_loopback: Arc<dyn trogonai_harness_host::LoopbackOpener>,
    /// Skill discovery still running after the first frame was requested.
    ///
    /// Polled from the render tick loop ([`Self::poll_pending_skills`])
    /// instead of joined right after bootstrap, so a slow filesystem walk
    /// never holds the first frame back; quit, suspend, and restart join it
    /// instead of installing it (see [`PendingSkills::join_for_shutdown`]).
    pending_skills: Mutex<Option<trogonai_harness_core::app_bootstrap_runtime::PendingSkills>>,
    /// Stored-credential resolution still running after the first frame was
    /// requested.
    ///
    /// Polled from the render tick loop ([`Self::poll_pending_credential`])
    /// instead of joined right after bootstrap, so a slow `SecretStore` read
    /// never holds the first frame back; quit, suspend, and restart join it
    /// instead of installing it.
    pending_credential: Mutex<Option<native_bootstrap::PendingCredential>>,
    resume_view_admission: std::sync::Mutex<Option<trogonai_harness_session::writable::ResumeViewAdmission>>,
    /// Why the launch's resume view was refused at startup, until the resume that follows
    /// returns it. Admission is not asked a second time: the answer could differ, and the
    /// person would be told twice.
    resume_view_refusal: std::sync::Mutex<Option<SessionResumeError>>,
}

/// Answers the questions [`SessionCommandHost`] asks of a live native session.
///
/// The trait hands out `&PermissionRuleSet` and `&SettingsModel`, which the
/// composition keeps behind mutexes and cannot lend out. So this borrows the
/// runtime once, copies the few values the commands read, and writes the
/// changed ones back in [`Self::commit`]. Everything a command mutates is
/// applied to the runtime there, in one place, rather than scattered across
/// the setters.
struct NativeSessionCommandHost<'store> {
    state: NativeSessionCommandState,
    rules: PermissionRuleSet,
    gate: RuleGate,
    root: WorkspaceRoot,
    durable_root: DurablePath,
    step_limit: usize,
    tracer: Arc<Tracer>,
    /// The model catalog, fetched once when this host was borrowed, or `None`
    /// when there is no catalog source or the gateway would not answer.
    catalog: Option<Vec<CatalogEntry>>,
    /// The tools this session advertises, copied because the registry the
    /// composition holds is not shareable across threads.
    tool_names: BTreeSet<String>,
    /// Whether a turn was streaming when this host was borrowed.
    responding: bool,
    settings_store: Option<&'store futures_util::lock::Mutex<Store>>,
    config_paths: Option<ConfigPaths>,
    files: Arc<dyn FileSystem>,
    environment: Arc<dyn Environment>,
    /// Set when a command replaced the rule set, so `commit` knows to store it.
    rules_changed: bool,
    /// Set when a command changed the model, effort, mode or fast flag.
    state_changed: bool,
    /// Set when `/permissions reset` cleared this session's own approvals.
    permissions_reset: bool,
}

impl<'store> NativeSessionCommandHost<'store> {
    /// Reads the session state these commands act on, and the model catalog
    /// the ones that resolve a name need.
    ///
    /// Everything is copied out rather than borrowed because
    /// [`SessionCommandHost`] is `Send + Sync` and the composition, which owns
    /// terminal handles and `Rc` state, is neither.
    async fn borrow(runtime: &NativeAppRuntimeComposition<'store>) -> Result<NativeSessionCommandHost<'store>, String> {
        let catalog = runtime.fetch_model_catalog().await;
        Self::with_catalog(runtime, catalog)
    }

    fn with_catalog(
        runtime: &NativeAppRuntimeComposition<'store>,
        catalog: Option<Vec<CatalogEntry>>,
    ) -> Result<Self, String> {
        let state = runtime
            .session_commands
            .lock()
            .map_err(|_| "session command state lock poisoned".to_owned())?
            .clone();
        let rules = runtime
            .permission_rules
            .lock()
            .map_err(|_| "permission rules lock poisoned".to_owned())?
            .clone();
        let root = WorkspaceRoot::new(runtime.workspace_root.to_string_lossy().into_owned())
            .map_err(|error| error.to_string())?;
        let durable_root = DurablePath::new(runtime.workspace_root.clone()).map_err(|error| error.to_string())?;
        let step_limit = runtime
            .startup()
            .as_ref()
            .map_or(0, |startup| startup.agent_step_limit.count());
        let responding = runtime.stream.lock().is_ok_and(|stream| stream.active);
        Ok(NativeSessionCommandHost {
            catalog,
            tool_names: runtime
                .tool_registry
                .names()
                .map(|name| name.as_str().to_owned())
                .collect(),
            responding,
            settings_store: runtime.settings_store,
            config_paths: ConfigPaths::discover(runtime.environment.as_ref(), &runtime.workspace_root).ok(),
            files: Arc::clone(&runtime.files),
            environment: Arc::clone(&runtime.environment),
            state,
            gate: RuleGate::new(rules.clone()),
            rules,
            root,
            durable_root,
            step_limit,
            tracer: Arc::clone(&runtime.tracer),
            rules_changed: false,
            state_changed: false,
            permissions_reset: false,
        })
    }

    /// Writes back whatever the command changed.
    ///
    /// The worker is told about a new model or permission mode so a prompt
    /// already waiting in the queue runs under the change rather than under the
    /// settings it was queued with.
    fn commit(self, runtime: &NativeAppRuntimeComposition<'_>) -> Result<(), String> {
        if self.rules_changed {
            *runtime
                .permission_rules
                .lock()
                .map_err(|_| "permission rules lock poisoned".to_owned())? = self.rules;
        }
        if self.permissions_reset {
            runtime
                .session
                .lock()
                .map_err(|_| "session runtime lock poisoned".to_owned())?
                .set_permissions(trogonai_harness_permissions::SessionPermissions::new());
        }
        if !self.state_changed {
            return Ok(());
        }
        let model = ModelId::new(self.state.model.as_str()).map_err(|error| error.to_string())?;
        let permission = PermissionSnapshot {
            mode: self.state.permission_mode,
        };
        let effort = self.state.effort.clone();
        let fast_mode = self.state.fast_mode;
        *runtime
            .session_commands
            .lock()
            .map_err(|_| "session command state lock poisoned".to_owned())? = self.state;
        let mut worker = runtime
            .worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned".to_owned())?;
        worker.sync_queued_prompt_model(&model);
        worker.sync_queued_prompt_effort(&effort);
        worker.sync_queued_prompt_fast_mode(fast_mode);
        worker.sync_queued_prompt_permission_snapshot(permission);
        Ok(())
    }
}

#[async_trait]
impl SessionCommandHost for NativeSessionCommandHost<'_> {
    fn model(&self) -> &SettingsModel {
        &self.state.model
    }

    fn fast_mode(&self) -> bool {
        self.state.fast_mode
    }

    fn permission_mode(&self) -> PermissionMode {
        self.state.permission_mode
    }

    fn workspace_root(&self) -> &DurablePath {
        &self.durable_root
    }

    fn agent_step_limit(&self) -> usize {
        self.step_limit
    }

    fn permission_rules(&self) -> &PermissionRuleSet {
        &self.rules
    }

    fn permissions_snapshot(&self) -> trogonai_harness_permissions::PermissionsSnapshot<'_> {
        self.gate.snapshot(&self.root, self.state.permission_mode)
    }

    /// What the catalog says `model` can be asked for.
    ///
    /// The catalog is the only thing that knows: a model name alone says
    /// nothing about reasoning or fast mode, and guessing from the slug is how
    /// a request comes to ask for a control the provider then refuses. A
    /// catalog that was never fetched leaves both answers false, which reads as
    /// "trogonai-agent has not been told", and the commands that consult this say so
    /// rather than offering a control that would fail.
    fn abilities(&self, model: &SettingsModel) -> ModelAbilities {
        self.catalog
            .iter()
            .flatten()
            .find(|entry| entry.id.as_str() == model.as_str())
            .map_or_else(ModelAbilities::default, |entry| ModelAbilities {
                offers_effort_levels: !entry.reasoning_efforts.is_empty(),
                supports_fast_mode: entry.supports_fast_mode,
            })
    }

    fn responding(&self) -> bool {
        self.responding
    }

    fn is_registered_tool(&self, name: &str) -> bool {
        self.tool_names.contains(name)
    }

    fn tracer(&self) -> &Tracer {
        &self.tracer
    }

    fn set_model(&mut self, model: &SettingsModel) {
        self.state.model = model.clone();
        self.state_changed = true;
    }

    fn set_effort(&mut self, effort: ReasoningEffort) {
        self.state.effort = effort;
        self.state_changed = true;
    }

    fn set_fast_mode(&mut self, enabled: bool) {
        self.state.fast_mode = enabled;
        self.state_changed = true;
    }

    fn set_prompt_history(&mut self, enabled: bool) {
        self.state.prompt_history_enabled = enabled;
        self.state_changed = true;
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.state.permission_mode = mode;
        self.state_changed = true;
    }

    fn reset_permissions(&mut self) {
        self.state.permission_mode = PermissionMode::Ask;
        self.state_changed = true;
        self.permissions_reset = true;
    }

    fn replace_permission_rules(&mut self, rules: PermissionRuleSet) {
        self.gate = RuleGate::new(rules.clone());
        self.rules = rules;
        self.rules_changed = true;
    }

    fn play_interaction_sound(&mut self) {}

    /// The catalog already in hand, fetched once when this host was borrowed.
    async fn cached_model_ids(&self) -> Option<Vec<SettingsModel>> {
        let entries = self.catalog.as_ref()?;
        Some(
            entries
                .iter()
                .filter_map(|entry| SettingsModel::new(entry.id.as_str()).ok())
                .collect(),
        )
    }

    /// Answers from the same catalog rather than asking the gateway twice.
    async fn fetch_model_ids(&self) -> Option<Vec<SettingsModel>> {
        self.cached_model_ids().await
    }

    /// Every setting in force, read back through the same store a change was
    /// written to.
    ///
    /// The person's own settings have to come from the store rather than from
    /// the filesystem: a `/allowlist add` writes through the store and then
    /// reads back to see what the layered files now say, and a read that went
    /// around the store could answer with the file as it stood before.
    async fn read_settings(&self) -> Result<DetailedSettings, ReportedFailure> {
        let paths = self
            .config_paths
            .as_ref()
            .ok_or_else(|| ReportedFailure::named("SettingsStoreUnavailable"))?;
        let loader = SettingsLoader::new(paths, Arc::clone(&self.files));
        let failed = |_| ReportedFailure::from(ResolutionFailure::InvalidSettingsFormat);
        match self.settings_store {
            Some(store) => {
                let store = store.lock().await;
                loader
                    .reading_profile(&store)
                    .detailed(self.environment.as_ref())
                    .await
                    .map_err(failed)
            }
            None => loader.detailed(self.environment.as_ref()).await.map_err(failed),
        }
    }

    async fn change_permissions(&mut self, mutation: PermissionMutation) -> Result<CommitOutcome, ReportedFailure> {
        let store = self
            .settings_store
            .ok_or_else(|| ReportedFailure::named("SettingsStoreUnavailable"))?;
        store
            .lock()
            .await
            .apply_permission_patch(mutation)
            .await
            .map_err(|error| ReportedFailure::named(error.name()))
    }

    async fn save_preferences(&mut self, patch: UserSettingsPatch) -> PreferenceCommit {
        let Some(store) = self.settings_store else {
            return PreferenceCommit {
                settings: CommitAttempt::Answered(CommitOutcome::Unchanged),
                session_error: Some(ReportedFailure::named("SettingsStoreUnavailable")),
            };
        };
        PreferenceCommit {
            settings: store.lock().await.attempt_user_patch(patch).await,
            session_error: None,
        }
    }
}

/// The settings catalog as the run started, before any command changed it.
///
/// The fields left at their defaults are the ones startup does not resolve:
/// the model's effort levels and fast support come from the catalog, which is
/// fetched per command, and session titling is read straight from the settings
/// file at launch rather than recorded on [`StartupState`].
fn native_settings_catalog(startup: &StartupState) -> SettingsCatalogState {
    SettingsCatalogState {
        model: ModelId::new(&startup.selected_model).ok(),
        effort: startup.effort.clone(),
        fast_mode: startup.fast_mode,
        permission_mode: startup.permission_mode,
        statusline_context: startup.statusline_context,
        statusline_session: startup.statusline_session,
        statusline_workspace: startup.statusline_workspace,
        statusline_plan: startup.statusline_plan,
        slash_menu_categories: startup.slash_menu_categories,
        collapse_tool_calls: startup.collapse_tool_calls,
        startup_scrollback: startup.startup_scrollback,
        prompt_history: startup.prompt_history_enabled,
        sound_level: match (startup.notification_turn_end, startup.notification_max) {
            (false, _) => SoundLevel::Off,
            (true, false) => SoundLevel::On,
            (true, true) => SoundLevel::Max,
        },
        ..SettingsCatalogState::default()
    }
}

/// Answers the questions [`SettingsCommandHost`] asks, for the two slash
/// commands that change a stored preference.
///
/// Persistence is recorded rather than performed: the trait is synchronous and
/// the settings store is not, so each patch is collected here and written by
/// [`NativeAppRuntimeComposition::finish_settings_command`], which is already
/// running on an executor.
struct NativeSettingsCommandHost {
    state: SettingsCatalogState,
    notices: Vec<SemanticNotice>,
    pending: Vec<NativePreferenceWrite>,
    footer_render: bool,
    transcript_render: bool,
}

/// One preference change waiting to reach the settings file.
struct NativePreferenceWrite {
    label: &'static str,
    patch: UserSettingsPatch,
    runtime_changed: bool,
    announce_commit: bool,
}

impl NativeSettingsCommandHost {
    fn borrow(runtime: &NativeAppRuntimeComposition<'_>) -> Result<Self, String> {
        Ok(Self {
            state: runtime
                .settings_catalog
                .lock()
                .map_err(|_| "settings catalog lock poisoned".to_owned())?
                .clone(),
            notices: Vec::new(),
            pending: Vec::new(),
            footer_render: false,
            transcript_render: false,
        })
    }
}

impl SettingsCommandHost for NativeSettingsCommandHost {
    type Error = String;

    fn settings_state(&self) -> &SettingsCatalogState {
        &self.state
    }

    fn settings_state_mut(&mut self) -> &mut SettingsCatalogState {
        &mut self.state
    }

    fn persist_user_preferences(
        &mut self,
        label: &'static str,
        patch: UserSettingsPatch,
        runtime_changed: bool,
        announce_commit: bool,
    ) -> Result<(), Self::Error> {
        self.pending.push(NativePreferenceWrite {
            label,
            patch,
            runtime_changed,
            announce_commit,
        });
        Ok(())
    }

    /// Nothing reaches here from `/statusline` or `/sound`.
    ///
    /// The delegated changes are the ones the settings *menu* makes (model,
    /// effort, permission mode) and the menu is not wired to this host. When
    /// it is, these route to [`NativeSessionCommandHost`], which already owns
    /// every one of them.
    fn apply_delegated_settings_change(&mut self, change: SettingsChange) -> Result<(), Self::Error> {
        Err(format!("the native settings menu does not yet apply {change:?}"))
    }

    fn write_settings_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.footer_render = true;
    }

    fn request_transcript_render(&mut self) {
        self.transcript_render = true;
    }
}

/// One command that runs against a [`NativeSessionCommandHost`].
enum NativeSessionCommand {
    Allowlist(String),
    Fast,
    Model(String),
    Permissions(String),
    Settings(String),
}

/// The session settings the slash commands read and change.
///
/// Startup decides these once; `/model`, `/fast`, `/permissions` and
/// `/settings` change them afterwards. They live here rather than on
/// [`StartupState`] because that is an immutable record of how the run began,
/// and a turn queued after a change has to run on the changed value.
#[derive(Clone, Debug)]
struct NativeSessionCommandState {
    model: SettingsModel,
    effort: ReasoningEffort,
    fast_mode: bool,
    permission_mode: PermissionMode,
    prompt_history_enabled: bool,
}

impl NativeSessionCommandState {
    /// The state a run starts in.
    fn from_startup(startup: &StartupState) -> Result<Self, trogonai_harness_config::InvalidFieldError> {
        Ok(Self {
            model: SettingsModel::new(&startup.selected_model).or_else(|_| SettingsModel::new(DEFAULT_MODEL))?,
            effort: startup.effort.clone(),
            fast_mode: startup.fast_mode,
            permission_mode: startup.permission_mode,
            prompt_history_enabled: startup.prompt_history_enabled,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NativeDeferredCommand {
    Allowlist(String),
    Clear,
    Copy,
    Credits,
    Fast,
    Feedback,
    Fork,
    Appearance(String),
    Compact,
    Image(String),
    Images(String),
    Mcp(String),
    Model(String),
    Effort(String),
    Models,
    Paste,
    New,
    Permissions(String),
    Rename(String),
    Reset,
    Resume,
    Sandbox(String),
    Settings(String),
    Skills(String),
    Sound(String),
    Statusline(String),
    Trace,
    Undo,
    Usage,
    Workspace(String),
    Login,
    Logout,
    Setup,
}

/// One command that runs against a [`NativeSettingsCommandHost`].
enum NativeSettingsCommand {
    Sound(String),
    Statusline(String),
}

struct NativeMcpCatalog {
    listing: String,
    summary: String,
}

impl McpServerCatalog for NativeMcpCatalog {
    fn list_servers_and_tools(&self) -> Result<String, McpCommandProviderError> {
        Ok(self.listing.clone())
    }

    fn summarize_servers(&self) -> Result<Option<String>, McpCommandProviderError> {
        Ok(Some(self.summary.clone()))
    }
}

fn native_mcp_sign_in_notice(server_name: &str, url: &str) -> SemanticNotice {
    SemanticNotice::new(
        "mcp",
        trogonai_harness_types::NoticeTone::Neutral,
        format!(
            "Sign in to {}: {}.",
            trogonai_harness_text::terminal_link::safe_text(server_name),
            trogonai_harness_text::terminal_link::browser_action(url, "Open the sign-in page", usize::MAX),
        ),
    )
}

/// Authenticates against an in-session MCP server by reaching into the
/// session's shared [`McpRuntime`] -- the same lock
/// [`NativeAppRuntimeComposition::acquire_mcp_runtime`] reads and
/// [`NativeAppRuntimeComposition::begin_mcp_reload`] replaces.
///
/// Mirrors `dispatch_mcp_auth` in `surface::mcp_dispatch`, which runs the same
/// browser flow against a runtime it loads fresh for one top-level `trogonai-agent mcp
/// auth` invocation; this one runs it against the runtime a live session is
/// already holding open, so `/mcp auth` inside a session reaches a real
/// implementor instead of always answering `ProviderError::Unsupported`.
struct NativeMcpAuthentication<'runtime, 'host> {
    runtime: &'runtime NativeAppRuntimeComposition<'host>,
    expected_authority: Option<trogonai_harness_mcp::server_runtime::server::ServerAuthority>,
}

#[async_trait(?Send)]
impl McpServerAuthentication for NativeMcpAuthentication<'_, '_> {
    fn validate_authentication_server(&self, name: &str) -> Result<(), McpCommandProviderError> {
        let guard = self
            .runtime
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(runtime) = guard.as_ref() else {
            return Err(McpCommandProviderError::Unsupported);
        };
        let discovering = runtime.discovery == trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading;
        authentication_server(find_server(&runtime.servers, name), discovering)
            .map(|_| ())
            .map_err(|error| McpCommandProviderError::failed(error.to_string()))
    }

    async fn authenticate_server(&self, name: &str) -> Result<McpAuthenticationStart, McpCommandProviderError> {
        let mut pending_slot = self
            .runtime
            .mcp_authentication_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending_slot.is_some() {
            return Ok(McpAuthenticationStart::Busy);
        }
        let seams = self.runtime.mcp_seams.as_ref();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let mut guard = self
            .runtime
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(runtime) = guard.as_mut() else {
            return Ok(McpAuthenticationStart::Busy);
        };
        let discovering = runtime.discovery == trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading;
        if let Err(error) = authentication_server(find_server(&runtime.servers, name), discovering) {
            return Err(McpCommandProviderError::failed(error.to_string()));
        }
        let server_index = runtime
            .servers
            .iter()
            .position(|candidate| candidate.config.name == name)
            .ok_or_else(|| McpCommandProviderError::failed("McpServerNotFound"))?;

        if self.expected_authority.as_ref().is_some_and(|expected| {
            expected.is_retiring() || expected.id() != runtime.servers[server_index].authority.id()
        }) {
            return Err(McpCommandProviderError::failed("McpServerAuthorityChanged"));
        }

        if runtime.servers[server_index].leased || runtime.servers[server_index].connecting {
            return Ok(McpAuthenticationStart::Busy);
        }

        let discovery_cancelled = runtime.discovery_cancelled();
        let authority = runtime.servers[server_index].authority.clone();
        let retiring_flag = authority.retiring();
        let retiring = retiring_flag.load(std::sync::atomic::Ordering::Acquire);
        let runtime_generation = runtime.generation().get();
        let elicitation = runtime.elicitation();

        let config = runtime.servers[server_index].config.clone();
        let mut placeholder = trogonai_harness_mcp::server_runtime::server::McpServer::configured(config);
        placeholder.authority = authority.clone();
        placeholder.connecting = true;
        let server = std::mem::replace(&mut runtime.servers[server_index], placeholder);

        let host = native_mcp_authentication::AuthenticationHost {
            attach: Arc::clone(&seams.attach),
            authorizer: seams.authorizer.clone(),
            credentials: seams
                .credentials
                .clone()
                .with_publication(authority.credential_publication()),
            credential_budget: seams.credential_budget,
            limits: seams.limits,
            app_version: seams.app_version.clone(),
            http: Arc::clone(&seams.http),
            clock: Arc::clone(&seams.clock),
            timer: Arc::clone(&seams.timer),
            discovery_cancelled,
            retiring_flag,
            runtime_generation,
            elicitation,
            environment: Arc::clone(&self.runtime.environment),
            tracer: Arc::clone(&self.runtime.tracer),
            url_opener: Arc::clone(&self.runtime.url_opener),
            server_name: name.to_owned(),
            cancel: worker_cancel,
            retiring,
        };

        seams.record_authority_lease(&self.runtime.mcp, authority.clone());
        drop(guard);

        match native_mcp_authentication::spawn(name.to_owned(), server, host) {
            Ok(pending) => {
                *pending_slot = Some(pending);
                Ok(McpAuthenticationStart::Started)
            }
            Err(failure) => {
                let (server, error) = *failure;
                seams.forget_authority_lease(server.authority.id());
                let mut guard = self
                    .runtime
                    .mcp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(runtime) = guard.as_mut()
                    && let Some(placeholder) = runtime
                        .servers
                        .iter_mut()
                        .find(|placeholder| placeholder.authority.id() == server.authority.id())
                {
                    *placeholder = server;
                } else {
                    seams.return_retired_server(server);
                }
                Err(McpCommandProviderError::failed(error))
            }
        }
    }
}

struct NativeWorkspaceCommandHost<'runtime, 'host> {
    runtime: &'runtime NativeAppRuntimeComposition<'host>,
    access: WorkspaceAccess,
    notices: Vec<SemanticNotice>,
}

impl<'runtime, 'host> NativeWorkspaceCommandHost<'runtime, 'host> {
    fn borrow(runtime: &'runtime NativeAppRuntimeComposition<'host>) -> Result<Self, String> {
        Ok(Self {
            access: runtime
                .workspace_access
                .lock()
                .map_err(|_| "workspace access lock poisoned".to_owned())?
                .clone(),
            runtime,
            notices: Vec::new(),
        })
    }
}

impl WorkspaceMutationHost for NativeWorkspaceCommandHost<'_, '_> {
    fn stream_active(&self) -> bool {
        self.runtime.stream.lock().is_ok_and(|stream| stream.active)
    }

    fn try_hold_turn_start(&mut self) -> bool {
        self.runtime
            .worker
            .lock()
            .map(|mut worker| worker.try_hold_turn_start(&self.runtime.tracer))
            .unwrap_or(false)
    }

    fn release_turn_start_hold(&mut self) {
        if let Ok(mut worker) = self.runtime.worker.lock() {
            worker.release_turn_start_hold(&self.runtime.tracer);
        }
        self.runtime.worker_cv.notify_one();
    }
}

#[async_trait(?Send)]
impl WorkspaceCommandHost for NativeWorkspaceCommandHost<'_, '_> {
    type Access = WorkspaceAccess;
    type Error = String;

    async fn refresh_workspace_access(&mut self) -> Result<(), String> {
        Ok(())
    }

    async fn execute_workspace_action(
        &mut self,
        action: Action,
    ) -> Result<WorkspaceCommandResult<Self::Access>, WorkspaceCommandFailure> {
        let Some(store) = self.runtime.settings_store else {
            return Err(WorkspaceCommandFailure {
                phase: FailurePhase::Commit,
                reason: "settings store is unavailable".to_owned(),
            });
        };
        let paths = ConfigPaths::discover(self.runtime.environment.as_ref(), &self.runtime.workspace_root).map_err(
            |error| WorkspaceCommandFailure {
                phase: FailurePhase::Stage,
                reason: error.to_string(),
            },
        )?;
        let directories = WorkspaceDirectories::new(&paths, Arc::clone(&self.runtime.files));
        let mut store = store.lock().await;
        match directories
            .execute(self.runtime.environment.as_ref(), &mut store, &self.access, &action)
            .await
        {
            Ok(CommandOutcome::Applied { access, mutation }) => {
                Ok(WorkspaceCommandResult::Applied { access, mutation })
            }
            Ok(CommandOutcome::Indeterminate(Reconciliation::Intended(access))) => {
                Ok(WorkspaceCommandResult::Intended(access))
            }
            Ok(CommandOutcome::Indeterminate(Reconciliation::Previous(access))) => {
                Ok(WorkspaceCommandResult::Previous(access))
            }
            Ok(CommandOutcome::Indeterminate(Reconciliation::Unconfirmed)) => Ok(WorkspaceCommandResult::Unconfirmed),
            Err(failure) => Err(WorkspaceCommandFailure {
                phase: failure.phase,
                reason: failure.to_string(),
            }),
        }
    }

    fn install_workspace_access(&mut self, access: Self::Access) {
        self.access = access;
    }

    fn render_workspace_snapshot(&self, mutation: Option<&Mutation>) -> String {
        let snapshot = WorkspaceSnapshot::from_access(&self.runtime.workspace_root, &self.access);
        mutation.map_or_else(
            || snapshot.render_interactive_body(),
            |mutation| snapshot.with_mutation(mutation).render_interactive_body(),
        )
    }

    fn write_workspace_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }
}

fn format_resume_listing(summaries: &[SessionSummary]) -> String {
    if summaries.is_empty() {
        return "No resumable sessions in this workspace.".to_owned();
    }
    let mut lines = vec!["Resumable sessions:".to_owned()];
    for summary in summaries {
        let title = summary
            .title
            .as_deref()
            .filter(|title| !title.is_empty())
            .unwrap_or(FALLBACK_TITLE);
        lines.push(format!("- {} ({})", title, summary.id));
    }
    lines.join("\n")
}

struct NativeCommandHandlers<'runtime, 'host> {
    runtime: &'runtime NativeAppRuntimeComposition<'host>,
    deferred: Option<NativeDeferredCommand>,
}

impl<'runtime, 'host> NativeCommandHandlers<'runtime, 'host> {
    fn new(runtime: &'runtime NativeAppRuntimeComposition<'host>) -> Self {
        Self {
            runtime,
            deferred: None,
        }
    }

    fn defer(&mut self, command: NativeDeferredCommand) -> Result<(), String> {
        debug_assert!(self.deferred.is_none());
        self.deferred = Some(command);
        Ok(())
    }

    fn unsupported(&self, command: &str) -> Result<(), String> {
        Err(format!(
            "slash command is not yet supported in the native TUI: {command}"
        ))
    }

    async fn finish(self) -> Result<(), String> {
        match self.deferred {
            Some(NativeDeferredCommand::Clear) => {
                <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::clear_session(
                    self.runtime,
                )
                .await
            }
            Some(NativeDeferredCommand::Allowlist(ref rest)) => {
                self.finish_session_command(NativeSessionCommand::Allowlist(rest.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Copy) => self.finish_copy().await,
            Some(NativeDeferredCommand::Fast) => self.finish_session_command(NativeSessionCommand::Fast).await,
            Some(NativeDeferredCommand::Effort(ref level)) => self.runtime.finish_effort(level, false).await,
            Some(NativeDeferredCommand::Model(ref query)) => {
                self.finish_session_command(NativeSessionCommand::Model(query.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Permissions(ref rest)) => {
                self.finish_session_command(NativeSessionCommand::Permissions(rest.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Settings(ref rest)) => {
                self.finish_session_command(NativeSessionCommand::Settings(rest.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Sound(ref rest)) => {
                self.finish_settings_command(NativeSettingsCommand::Sound(rest.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Statusline(ref rest)) => {
                self.finish_settings_command(NativeSettingsCommand::Statusline(rest.clone()))
                    .await
            }
            Some(NativeDeferredCommand::Credits) => self.finish_credits().await,
            Some(NativeDeferredCommand::Feedback) => self.finish_feedback().await,
            Some(NativeDeferredCommand::Fork) => self.finish_fork().await,
            Some(NativeDeferredCommand::Mcp(ref rest)) => self.finish_mcp(rest).await,
            Some(NativeDeferredCommand::New) => {
                <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::new_session(
                    self.runtime,
                )
                .await
            }
            Some(NativeDeferredCommand::Rename(ref title)) => self.finish_rename(title).await,
            Some(NativeDeferredCommand::Reset) => {
                <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::reset_session(
                    self.runtime,
                )
                .await
            }
            Some(NativeDeferredCommand::Appearance(ref rest)) => self.finish_appearance(rest).await,
            Some(NativeDeferredCommand::Compact) => self.finish_compact().await,
            Some(NativeDeferredCommand::Image(ref path)) => self.finish_attach_image(path).await,
            Some(NativeDeferredCommand::Images(ref rest)) => self.finish_manage_images(rest).await,
            Some(NativeDeferredCommand::Models) => self.finish_models().await,
            Some(NativeDeferredCommand::Paste) => self.finish_paste_clipboard().await,
            Some(NativeDeferredCommand::Resume) => self.finish_resume().await,
            Some(NativeDeferredCommand::Sandbox(ref rest)) => self.finish_sandbox(rest).await,
            Some(NativeDeferredCommand::Skills(ref rest)) => self.finish_skills(rest).await,
            Some(NativeDeferredCommand::Trace) => self.finish_trace().await,
            Some(NativeDeferredCommand::Undo) => self.finish_undo().await,
            Some(NativeDeferredCommand::Usage) => self.finish_usage().await,
            Some(NativeDeferredCommand::Workspace(ref rest)) => self.finish_workspace(rest).await,
            Some(NativeDeferredCommand::Login) => self.runtime.native_open_login_picker().await,
            Some(NativeDeferredCommand::Logout) => self.runtime.native_gateway_logout().await,
            Some(NativeDeferredCommand::Setup) => self.runtime.native_setup_hub().await,
            None => Ok(()),
        }
    }

    async fn finish_copy(&self) -> Result<(), String> {
        let reply = self
            .runtime
            .session
            .lock()
            .map_err(|_| "session runtime lock poisoned".to_owned())?
            .last_assistant_reply()
            .map(str::to_owned);
        let notice = copy_last_reply(self.runtime.clipboard, reply.as_deref()).await;
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            notice,
            true,
        )
    }

    /// Runs one command against a borrowed session host and publishes its
    /// notices.
    ///
    /// All five share this because they share the host: each one is borrowed,
    /// run, and committed as a unit, so a command that changes two things
    /// either changes both or neither.
    async fn finish_session_command(&self, command: NativeSessionCommand) -> Result<(), String> {
        let mut host = NativeSessionCommandHost::borrow(self.runtime).await?;
        if matches!(&command, NativeSessionCommand::Permissions(rest) if rest.is_empty()) {
            self.runtime
                .info_panel
                .lock()
                .map_err(|_| "info panel lock poisoned".to_owned())?
                .open(trogonai_harness_commands::permissions_panel(&host));
            host.commit(self.runtime)?;
            self.runtime.request_usage_render();
            return Ok(());
        }
        let notices = match command {
            NativeSessionCommand::Allowlist(rest) => handle_allowlist(&mut host, &rest).await,
            NativeSessionCommand::Fast => toggle_fast(&mut host).await,
            NativeSessionCommand::Model(query) => handle_model(&mut host, &query).await,
            NativeSessionCommand::Permissions(rest) => handle_permissions(&mut host, &rest),
            NativeSessionCommand::Settings(rest) => handle_settings(&mut host, &rest).await,
        };
        host.commit(self.runtime)?;
        for notice in notices {
            <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self.runtime,
                notice,
                true,
            )?;
        }
        Ok(())
    }

    /// Runs one settings command, writes the preferences it changed, and
    /// publishes everything it had to say.
    ///
    /// The commit notice comes last because it reports on the write: a person
    /// reads "context hidden" and then, only if something went wrong, why it
    /// will not still be hidden next session.
    async fn finish_settings_command(&self, command: NativeSettingsCommand) -> Result<(), String> {
        let mut host = NativeSettingsCommandHost::borrow(self.runtime)?;
        let outcome = match command {
            NativeSettingsCommand::Sound(ref rest) => {
                match trogonai_harness_interaction::app_commands::parse_sound_command(rest) {
                    ParsedSoundCommand::Invalid => host.write_settings_notice(SemanticNotice::new(
                        "",
                        trogonai_harness_types::NoticeTone::Error,
                        "usage: /sound [on|off|max]",
                    )),
                    parsed => {
                        let level = trogonai_harness_interaction::app_commands::notification_change(
                            host.state.sound_level != SoundLevel::Off,
                            host.state.sound_level != SoundLevel::Off,
                            host.state.sound_level == SoundLevel::Max,
                            parsed,
                        )
                        .map_or(host.state.sound_level, |change| change.level);
                        trogonai_harness_interaction::app_commands::handle_notifications_command(&mut host, level)
                    }
                }
            }
            NativeSettingsCommand::Statusline(ref rest) => {
                if rest.trim().is_empty() {
                    type Runtime<'a> = NativeAppRuntimeComposition<'a>;
                    <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_skills_menu(self.runtime);
                    <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_help_menu(self.runtime);
                    <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_settings_menu(
                        self.runtime,
                    );
                    <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_workspace_menu(
                        self.runtime,
                    );
                    <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_usage_menu(self.runtime);
                    let opened =
                        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::open_statusline_menu(
                            self.runtime,
                        );
                    if opened.is_ok() {
                        host.footer_render = true;
                    }
                    opened
                } else {
                    trogonai_harness_interaction::app_commands::handle_statusline_slash_command(&mut host, rest)
                }
            }
        };
        outcome?;

        let NativeSettingsCommandHost {
            state,
            notices,
            pending,
            footer_render,
            ..
        } = host;
        *self
            .runtime
            .settings_catalog
            .lock()
            .map_err(|_| "settings catalog lock poisoned".to_owned())? = state;
        for notice in notices {
            <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self.runtime,
                notice,
                true,
            )?;
        }
        for write in pending {
            let sound = (write.label == "sound").then(|| sound_preferences(&write.patch));
            let (notice, on_disk) = self.runtime.write_preference_reporting(write).await;
            // The bells follow what was saved, and only once it is saved.
            if on_disk && let Some(preferences) = sound {
                self.runtime.apply_notification_preferences(preferences);
            }
            if let Some(notice) = notice {
                <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                    self.runtime,
                    notice,
                    true,
                )?;
            }
        }
        if footer_render {
            self.runtime
                .transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?
                .render_requests
                .request(Reason::Footer);
        }
        Ok(())
    }

    /// Retitles the active session.
    ///
    /// A title that was accepted into the live footer but could not be written
    /// is reported as such rather than as a plain failure: the rename did take
    /// effect for this process, and saying only "failed" would be untrue.
    ///
    /// The persistence guard is a std mutex the worker thread also takes, and
    /// it is held across the sidecar write. That is the same stall the
    /// synchronous paths already impose through
    /// `block_on(persistence.append_finished_prompt)`; driving this write to
    /// completion the same way would nest one executor inside another, which
    /// the interactive `block_on` entry point refuses.
    #[expect(
        clippy::await_holding_lock,
        reason = "the worker blocks on this guard either way; nesting block_on is not available here"
    )]
    async fn finish_rename(&self, title: &str) -> Result<(), String> {
        let outcome = {
            let mut persistence = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            match persistence.rename_active_session(title).await {
                Ok(()) => RenameOutcome::Renamed(title),
                Err(RenameSessionError::Title(SessionTitleError::Empty)) => RenameOutcome::Empty,
                Err(RenameSessionError::Title(SessionTitleError::TooLong)) => RenameOutcome::TooLong,
                Err(RenameSessionError::Title(SessionTitleError::Invalid)) => RenameOutcome::Invalid,
                Err(RenameSessionError::NoActiveSession) => RenameOutcome::NoActiveSession,
                Err(RenameSessionError::Sidecar(_)) => RenameOutcome::NotSaved(title),
            }
        };
        let (notice, redraw_footer) = handle_rename_command(outcome);
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            notice,
            true,
        )?;
        if redraw_footer {
            self.runtime
                .transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?
                .render_requests
                .request(Reason::Footer);
        }
        Ok(())
    }

    /// Asks the gateway what the account has left.
    async fn finish_credits(&self) -> Result<(), String> {
        let source = self
            .runtime
            .credits
            .ok_or_else(|| "credits provider is unavailable".to_owned())?;
        let startup = self
            .runtime
            .startup()
            .ok_or_else(|| "startup state is unavailable".to_owned())?;
        let now = trogonai_harness_types::UnixMillis::from_system_time(self.runtime.clock.now())
            .unwrap_or(trogonai_harness_types::UnixMillis::new(0));
        let credential = startup
            .credential
            .as_ref()
            .filter(|credential| !credential.needs_refresh_at(now))
            .map(|credential| &credential.token);
        let tenant = startup
            .gateway_team(now)
            .and_then(|team| trogonai_harness_types::TeamId::parse(team).ok());
        // Credits are an AI Gateway balance. A configured provider's key
        // belongs to that provider's host and is never sent to the gateway.
        let source: &dyn CreditsSource = if matches!(startup.active_provider, ProviderId::Configured(_)) {
            &trogonai_harness_gateway::NoCredits
        } else {
            source
        };
        let report = source
            .look_up(&trogonai_harness_gateway::CreditsRequest {
                credential,
                tenant: tenant.as_ref(),
            })
            .await;
        let snapshot = report.snapshot();
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new(
                "credits",
                trogonai_harness_types::NoticeTone::Neutral,
                snapshot.render_interactive_body(),
            ),
            true,
        )
    }

    async fn finish_feedback(&self) -> Result<(), String> {
        let opened = self
            .runtime
            .url_opener
            .open(trogonai_harness_commands::feedback::URL)
            .await;
        let (tone, body) = if opened {
            (
                trogonai_harness_types::NoticeTone::Neutral,
                format!("Opened {}.", trogonai_harness_commands::feedback::URL),
            )
        } else {
            (
                trogonai_harness_types::NoticeTone::Error,
                format!(
                    "Could not open {}. Open it manually.",
                    trogonai_harness_commands::feedback::URL
                ),
            )
        };
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new("", tone, body),
            true,
        )
    }

    async fn finish_mcp(&self, rest: &str) -> Result<(), String> {
        let verb = rest.split_whitespace().next().unwrap_or("");
        if matches!(verb, "" | "list" | "add" | "remove" | "reload") {
            return self.finish_mcp_current(rest).await;
        }
        if verb == "auth"
            && self
                .runtime
                .mcp_authentication_pending
                .lock()
                .map_err(|_| "MCP authentication state lock poisoned".to_owned())?
                .is_some()
        {
            self.runtime
                .mcp_on_use
                .lock()
                .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
                .request(Arc::clone(&self.runtime.load_mcp_runtime));
            return self.finish_mcp_current(rest).await;
        }
        let mut state = self
            .runtime
            .mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?;
        if state.commands.len() >= 32 {
            return Err("MCP command queue is full; wait for the configuration check".to_owned());
        }
        state.commands.push_back(rest.to_owned());
        state.request(Arc::clone(&self.runtime.load_mcp_runtime));
        Ok(())
    }

    async fn finish_mcp_current(&self, rest: &str) -> Result<(), String> {
        if matches!(rest.trim(), "" | "list") {
            type Runtime<'a> = NativeAppRuntimeComposition<'a>;
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_model_menu(self.runtime)?;
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_skills_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_help_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_settings_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_statusline_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_workspace_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_usage_menu(self.runtime);
            return <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::open_mcp_menu(self.runtime);
        }
        let catalog = NativeMcpCatalog {
            listing: <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::list_mcp_servers_and_tools(
                self.runtime,
            )?,
            summary: <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::summarize_mcp_servers(
                self.runtime,
            )?,
        };
        let home = profile_home(&*self.runtime.environment);
        let authentication = NativeMcpAuthentication {
            runtime: self.runtime,
            expected_authority: None,
        };
        let request = McpCommandRequest {
            home: home.as_ref().map(HomeDirectory::as_str),
            catalog: &catalog,
            authentication: Some(&authentication),
            features: None,
        };
        let outcome = match self.runtime.mcp_commands.handle(rest, &request).await {
            Ok(outcome) => outcome,
            Err(error) => {
                return <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                    self.runtime,
                    mcp_failure_notice(&error),
                    true,
                );
            }
        };
        let effect = compose_mcp_outcome(outcome);
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new(
                "mcp",
                trogonai_harness_types::NoticeTone::Neutral,
                effect.display.text(),
            ),
            true,
        )?;
        if !effect.begin_reload {
            return Ok(());
        }
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::begin_mcp_reload(
            self.runtime,
        )
        .await?;
        self.runtime
            .mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(&self.runtime.mcp, effect.report_reload);
        if let Some(added) = effect.authenticate_added {
            let expected = added.configuration();
            let authority = self
                .runtime
                .mcp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .and_then(|runtime| {
                    runtime
                        .servers
                        .iter()
                        .find(|server| server.config == expected)
                        .map(|server| server.authority.clone())
                });
            self.runtime
                .mcp_on_use
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .added = authority.map(|authority| (added, authority));
        }

        if !effect.report_reload {
            return Ok(());
        }
        let completion =
            <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::take_mcp_reload_completion(
                self.runtime,
            )?;
        let notice = match completion {
            Some(trogonai_harness_core::app::McpReloadCompletion::Published(_)) => {
                let summary =
                    <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::summarize_mcp_servers(
                        self.runtime,
                    )?;
                mcp_reload_notice(Ok(Some(&summary)))
            }
            Some(trogonai_harness_core::app::McpReloadCompletion::RetainedRequiredFailure(error)) => {
                mcp_reload_notice(Err(&error))
            }
            Some(trogonai_harness_core::app::McpReloadCompletion::PublishedWithFailure { error, .. }) => {
                SemanticNotice::new("mcp", trogonai_harness_types::NoticeTone::Warning, error)
            }
            None => return Ok(()),
        };
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            notice,
            true,
        )
    }

    async fn finish_attach_image(&self, path: &str) -> Result<(), String> {
        let composer = NativeImageComposer::new(self.runtime);
        let reader = ImageReader::new(Arc::clone(&self.runtime.files));
        let root = WorkspaceRoot::new(self.runtime.workspace_root.to_string_lossy().into_owned())
            .map_err(|error| error.to_string())?;
        let attached = trogonai_harness_images::commands::attach_path(&composer, &reader, &root, path).await;
        composer.finish(self.runtime)?;
        attached.map_err(|error| error.to_string())
    }

    async fn finish_paste_clipboard(&self) -> Result<(), String> {
        let composer = NativeImageComposer::new(self.runtime);
        let pasted = trogonai_harness_images::commands::attach_clipboard(&composer, self.runtime.clipboard).await;
        composer.finish(self.runtime)?;
        pasted.map_err(|error| error.to_string())
    }

    async fn finish_manage_images(&self, rest: &str) -> Result<(), String> {
        let composer = NativeImageComposer::new(self.runtime);
        trogonai_harness_images::commands::manage_pending(&composer, rest).await;
        composer.finish(self.runtime)
    }

    async fn finish_usage(&self) -> Result<(), String> {
        type Runtime<'a> = NativeAppRuntimeComposition<'a>;
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_skills_menu(self.runtime);
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_help_menu(self.runtime);
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_settings_menu(self.runtime);
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_statusline_menu(self.runtime);
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_workspace_menu(self.runtime);
        <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::open_usage_menu(self.runtime);
        Ok(())
    }

    async fn finish_models(&self) -> Result<(), String> {
        let body = match self.runtime.fetch_model_catalog().await {
            Some(entries) if entries.is_empty() => "No models are available for this credential.".to_owned(),
            Some(entries) => {
                let mut lines = vec!["Available models:".to_owned()];
                for entry in entries {
                    lines.push(format!("- {}", entry.id.as_str()));
                }
                lines.join("\n")
            }
            None => "Model catalog is unavailable.".to_owned(),
        };
        self.publish_notice(SemanticNotice::new(
            "models",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))
    }

    async fn finish_resume(&self) -> Result<(), String> {
        let rows = self.runtime.terminal_rows();
        let turn_active_id = self
            .runtime
            .writable
            .lock()
            .map_err(|_| "writable session lock poisoned".to_owned())?
            .as_ref()
            .map(|writable| writable.active_id().clone());
        let now = self.runtime.clock.elapsed();
        let request = {
            let mut persistence = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            let active_id = persistence.active_session_id().cloned().or(turn_active_id.clone());
            persistence.session_picker_mut().open(
                SessionPickerScope::CurrentWorkspace,
                "",
                active_id.as_ref(),
                rows,
                now,
            );
            persistence.session_picker_mut().take_page_request()
        };
        if let Some(request) = request {
            let host = SessionHost {
                clock: &self.runtime.clock_handle,
                timer: self.runtime.timer.as_ref(),
                entropy: self.runtime.entropy.as_ref(),
                cancel: &self.runtime.cancel,
                tracer: &self.runtime.tracer,
            };
            let page = match list_resumable_page_for_scope(&self.runtime.session_store, &request, &host).await {
                Ok(page) => page,
                Err(error) => {
                    return self.publish_notice(SemanticNotice::new(
                        "resume",
                        trogonai_harness_types::NoticeTone::Error,
                        format!("Could not list resumable sessions: {error}"),
                    ));
                }
            };
            let mut persistence = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            persistence
                .session_picker_mut()
                .complete(request.generation(), &page, now, rows);
        }
        let body = {
            let persistence = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            format_resume_listing(persistence.session_picker().picker().summaries())
        };
        self.publish_notice(SemanticNotice::new(
            "resume",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))
    }

    async fn finish_fork(&self) -> Result<(), String> {
        let notice = |text: &str| {
            self.publish_notice(SemanticNotice::new(
                "fork",
                trogonai_harness_types::NoticeTone::Neutral,
                text.to_owned(),
            ))
        };
        if self.runtime.has_active_turn() {
            return notice("Forking is unavailable while a turn is in progress.");
        }
        let Some(source) = self.runtime.live_session_id() else {
            return notice("There is nothing to fork yet.");
        };
        let host = SessionHost {
            clock: &self.runtime.clock_handle,
            timer: self.runtime.timer.as_ref(),
            entropy: self.runtime.entropy.as_ref(),
            cancel: &self.runtime.cancel,
            tracer: &self.runtime.tracer,
        };
        let points = match self.runtime.session_store.fork_points(&source, &host).await {
            Ok(points) if !points.is_empty() => points,
            Ok(_) => return notice("There is nothing to fork yet."),
            Err(error) => {
                return self.publish_notice(SemanticNotice::new(
                    "fork",
                    trogonai_harness_types::NoticeTone::Error,
                    format!("Could not list the prompts to fork from: {error}"),
                ));
            }
        };
        self.runtime
            .fork_menu
            .lock()
            .map_err(|_| "fork menu lock poisoned".to_owned())?
            .open(source, points);
        self.runtime.request_usage_render();
        Ok(())
    }

    async fn finish_compact(&self) -> Result<(), String> {
        let operation = {
            let mut worker = self.runtime.worker.lock().map_err(|_| "worker runtime lock poisoned")?;
            if worker.is_processing() || worker.queued_prompt_count() > 0 {
                worker.reject_compaction_activity(CompactionOutcome::Busy, UnixMillis::new(self.runtime.now_ms()));
                drop(worker);
                return self.publish_notice(SemanticNotice::new(
                    "compact",
                    trogonai_harness_types::NoticeTone::Neutral,
                    "Compaction is unavailable while a turn is in progress.",
                ));
            }
            worker.begin_compaction_activity(
                trogonai_harness_output::compaction_activity::Origin::Manual,
                None,
                UnixMillis::new(self.runtime.now_ms()),
            )
        };
        self.runtime.report_working_status()?;
        let compacted = self
            .runtime
            .session
            .lock()
            .map_err(|_| "session runtime lock poisoned".to_owned())
            .map(|mut session| {
                let before = session.context_history_start();
                session.force_compaction();
                session.context_history_start() != before
            });
        self.runtime
            .worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned")?
            .settle_compaction_activity(
                operation,
                CompactionFeedback {
                    outcome: match &compacted {
                        Ok(true) => CompactionOutcome::Succeeded,
                        Ok(false) => CompactionOutcome::NoOp,
                        Err(_) => CompactionOutcome::Failed,
                    },
                    ..CompactionFeedback::default()
                },
                UnixMillis::new(self.runtime.now_ms()),
            );
        let body = if compacted? {
            "Older turns were compacted out of the model context."
        } else {
            "Nothing to compact."
        };
        self.publish_notice(SemanticNotice::new(
            "compact",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))
    }

    async fn finish_workspace(&self, rest: &str) -> Result<(), String> {
        if rest.trim().is_empty() {
            // A busy refresh (`tryBeginWorkspaceMutation` fails) silently does nothing, matching `refreshWorkspaceAvailabilityForList`; a refresh failure reports "Workspace refresh rejected" and leaves the menu closed.
            let mut host = NativeWorkspaceCommandHost::borrow(self.runtime)?;
            if !try_begin_workspace_mutation(&mut host) {
                return Ok(());
            }
            let refresh = host.refresh_workspace_access().await;
            host.release_turn_start_hold();
            if let Err(reason) = refresh {
                return self.publish_notice(SemanticNotice::new(
                    "workspace",
                    trogonai_harness_types::NoticeTone::Error,
                    format!("Workspace refresh rejected: {reason}"),
                ));
            }
            type Runtime<'a> = NativeAppRuntimeComposition<'a>;
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_skills_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_help_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_settings_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_statusline_menu(self.runtime);
            <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::close_usage_menu(self.runtime);
            return match <Runtime<'_> as trogonai_harness_core::app::AppRuntimeComposition>::open_workspace_menu(
                self.runtime,
            ) {
                Ok(()) => {
                    self.runtime
                        .transcript
                        .lock()
                        .map_err(|_| "transcript runtime lock poisoned".to_owned())?
                        .render_requests
                        .request(Reason::Footer);
                    Ok(())
                }
                Err(_) => self.publish_notice(SemanticNotice::new(
                    "workspace",
                    trogonai_harness_types::NoticeTone::Error,
                    "Workspace access is unavailable in this runtime.",
                )),
            };
        }
        let mut host = NativeWorkspaceCommandHost::borrow(self.runtime)?;
        handle_workspace_command(&mut host, rest).await?;
        *self
            .runtime
            .workspace_access
            .lock()
            .map_err(|_| "workspace access lock poisoned".to_owned())? = host.access.clone();
        for notice in host.notices {
            self.publish_notice(notice)?;
        }
        Ok(())
    }

    async fn finish_appearance(&self, rest: &str) -> Result<(), String> {
        let collapse = self
            .runtime
            .settings_catalog
            .lock()
            .map_err(|_| "settings catalog lock poisoned".to_owned())?
            .collapse_tool_calls;
        let trimmed = rest.trim();
        let (body, patch) = match trimmed {
            "" | "list" => (
                format!(
                    "presentation and input appearance knobs are retired; collapse_tool_calls is {}",
                    if collapse { "on" } else { "off" }
                ),
                None,
            ),
            "presentation minimal" | "minimal" => {
                ("Tool-call grouping is on (collapse_tool_calls).".to_owned(), Some(true))
            }
            "presentation normal" | "normal" => (
                "Tool-call grouping is off (collapse_tool_calls).".to_owned(),
                Some(false),
            ),
            "input tint" | "input lines" => (
                "Composer appearance (tint/lines) is retired and has no effect.".to_owned(),
                None,
            ),
            _ => (
                "usage: /appearance [presentation minimal|presentation normal|input tint|input lines]".to_owned(),
                None,
            ),
        };
        self.publish_notice(SemanticNotice::new(
            "appearance",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))?;
        if let Some(collapse_tool_calls) = patch {
            if let Some(notice) = self
                .runtime
                .write_preference(NativePreferenceWrite {
                    label: "appearance",
                    patch: UserSettingsPatch {
                        collapse_tool_calls: Some(collapse_tool_calls),
                        ..UserSettingsPatch::default()
                    },
                    runtime_changed: true,
                    announce_commit: true,
                })
                .await
            {
                self.publish_notice(notice)?;
            }
            if let Ok(mut catalog) = self.runtime.settings_catalog.lock() {
                catalog.collapse_tool_calls = collapse_tool_calls;
            }
            if let Ok(mut transcript) = self.runtime.transcript.lock() {
                transcript.store.collapse_tool_calls = collapse_tool_calls;
                transcript.store.presentation_mode = if collapse_tool_calls {
                    trogonai_harness_render::retired_settings::PresentationMode::Minimal
                } else {
                    trogonai_harness_render::retired_settings::PresentationMode::Legacy
                };
            }
        }
        Ok(())
    }

    async fn finish_sandbox(&self, rest: &str) -> Result<(), String> {
        let trimmed = rest.trim();
        let body = match trimmed {
            "" | "status" => "OS sandbox is not composed in the native TUI (sandbox=none).",
            "none" | "off" => "Sandbox remains none; the native TUI does not own an OS sandbox.",
            "os" | "on" => "OS sandbox is unavailable in the native TUI; the runtime stays unsandboxed.",
            _ => "usage: /sandbox [none|os]",
        };
        self.publish_notice(SemanticNotice::new(
            "sandbox",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))
    }

    async fn finish_undo(&self) -> Result<(), String> {
        let display = |path: &std::path::Path| {
            path.strip_prefix(&self.runtime.workspace_root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        let mut tracker = self.runtime.change_tracker.lock().await;
        let described = tracker.changes().last().map(|recorded| match recorded.change() {
            FileChange::Renamed { from, to, .. } => format!("{} -> {}", display(from), display(to)),
            change => display(change.path()),
        });
        let notice = match tracker.undo_last(self.runtime.files.as_ref()).await {
            Ok(Undone::Restored(path)) => SemanticNotice::new(
                "undo",
                trogonai_harness_types::NoticeTone::Neutral,
                format!(
                    "Undid the last file change: restored {}.",
                    described.unwrap_or_else(|| display(&path))
                ),
            ),
            Ok(Undone::Removed(path)) => SemanticNotice::new(
                "undo",
                trogonai_harness_types::NoticeTone::Neutral,
                format!(
                    "Undid the last file change: removed {}.",
                    described.unwrap_or_else(|| display(&path))
                ),
            ),
            Ok(Undone::Nothing) => {
                SemanticNotice::new("undo", trogonai_harness_types::NoticeTone::Neutral, "Nothing to undo.")
            }
            // `undo_last` already dropped this record, so the next /undo reaches the older one.
            Err(UndoError::NotCaptured(path)) => SemanticNotice::new(
                "undo",
                trogonai_harness_types::NoticeTone::Warning,
                format!(
                    "Cannot undo {}: its previous contents were never captured.",
                    display(&path)
                ),
            ),
            Err(UndoError::ChangedSince(path)) | Err(UndoError::Replaced(path)) => {
                tracker.discard_last();
                SemanticNotice::new(
                    "undo",
                    trogonai_harness_types::NoticeTone::Warning,
                    format!(
                        "Cannot undo {}: it changed since the change was made. Skipped it; run /undo again for the previous change.",
                        display(&path)
                    ),
                )
            }
            Err(UndoError::Unverified(path)) => {
                tracker.discard_last();
                SemanticNotice::new(
                    "undo",
                    trogonai_harness_types::NoticeTone::Warning,
                    format!(
                        "Cannot undo {}: what the change left there could not be checked, so a later edit cannot be ruled out. Skipped it; run /undo again for the previous change.",
                        display(&path)
                    ),
                )
            }
            Err(UndoError::Host(error)) => SemanticNotice::new(
                "undo",
                trogonai_harness_types::NoticeTone::Warning,
                format!("Could not undo the last file change: {error}"),
            ),
        };
        drop(tracker);
        self.publish_notice(notice)
    }

    async fn finish_trace(&self) -> Result<(), String> {
        let (model, permission_mode, fast_mode) = {
            let state = self
                .runtime
                .session_commands
                .lock()
                .map_err(|_| "session command state lock poisoned".to_owned())?;
            (
                state.model.as_str().to_owned(),
                state.permission_mode.to_string(),
                state.fast_mode,
            )
        };
        let workspace = self.runtime.workspace_root.to_string_lossy().into_owned();
        let log_path = self.runtime.tracer.log_path().map(Path::to_path_buf);
        let log_bytes = match &log_path {
            Some(path) => self.runtime.files.read(path).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let last_shutdown = match &self.runtime.auth_home {
            Some(home) => {
                crate::shutdown_report::ShutdownReportStore::new(home.clone())
                    .previous()
                    .await
            }
            None => None,
        };
        let platform = format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH);
        let permissions = {
            let session = self
                .runtime
                .session
                .lock()
                .map_err(|_| "session runtime lock poisoned".to_owned())?;
            let allowed: Vec<_> = session
                .permissions()
                .rules()
                .iter()
                .filter(|rule| rule.decision() == ConfirmedDecision::Allow)
                .collect();
            if allowed.is_empty() {
                "permission grants: none\n".to_owned()
            } else {
                let mut out = format!("permission grants ({}):\n", allowed.len());
                for rule in &allowed {
                    let identity = String::from_utf8_lossy(rule.display_identity().as_bytes());
                    out.push_str(&format!("  - {} :: {identity}\n", rule.key().kind()));
                }
                out
            }
        };
        let transcript_timeline = {
            let transcript = self
                .runtime
                .transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
            trogonai_harness_core::transcript_timeline::write_transcript_timeline(&transcript.store.command.entries)
        };
        let runtime_context = {
            let mut out = String::new();
            let term = self.runtime.environment.var("TERM");
            let term_program = self.runtime.environment.var("TERM_PROGRAM");
            let lang = self.runtime.environment.var("LANG");
            out.push_str(&format!("TERM: {}\n", term.as_deref().unwrap_or("(unset)")));
            out.push_str(&format!(
                "TERM_PROGRAM: {}\n",
                term_program.as_deref().unwrap_or("(unset)")
            ));
            out.push_str(&format!("LANG: {}\n", lang.as_deref().unwrap_or("(unset)")));
            out.push_str(&format!(
                "terminal_hosts: tmux={} cmux={}\n",
                if self.runtime.environment.var("TMUX").is_some() {
                    "true"
                } else {
                    "false"
                },
                if self.runtime.environment.var("CMUX_WORKSPACE_ID").is_some() {
                    "true"
                } else {
                    "false"
                },
            ));
            let mcp = self
                .runtime
                .mcp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match mcp.as_ref() {
                None => out.push_str("mcp_servers: runtime not loaded\n"),
                Some(runtime) if runtime.is_discovering() => {
                    out.push_str("mcp_servers: discovery in progress\n");
                }
                Some(runtime) => {
                    let servers = server_diagnostics(&runtime.servers, false).unwrap_or_default();
                    if servers.is_empty() {
                        out.push_str("mcp_servers: none\n");
                    } else {
                        out.push_str(&format!("mcp_servers ({}):\n", servers.len()));
                        for server in &servers {
                            out.push_str(&format!(
                                "  - {} state={} status={} tools={} command={}\n",
                                server.name,
                                server.state.label(),
                                server.status.label(),
                                server.tool_count,
                                trace_report::write_masked_inline(&server.command),
                            ));
                            if let Some(error) = &server.last_error {
                                out.push_str(&format!("    error: {}\n", trace_report::write_masked_inline(error)));
                            }
                        }
                    }
                }
            }
            out
        };
        let current_state = {
            let startup = self.runtime.startup();
            let mut out = String::new();
            let session_id = self
                .runtime
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(|writable| writable.active_id().to_string());
            out.push_str(&format!("session_id: {}\n", session_id.as_deref().unwrap_or("(none)")));
            out.push_str(&format!("pid: {}\n", std::process::id()));
            if let Some(startup) = startup {
                out.push_str(&format!("agent_step_limit: {}\n", startup.agent_step_limit.count()));
                out.push_str(&format!("effort: {}\n", startup.effort.label()));
                out.push_str(&format!("project_context: enabled={}\n", startup.context_enabled));
                let auth = startup.credential.as_ref().map_or_else(
                    || AuthStatus::new().with_stored_key_status(startup.stored_key_status),
                    |credential| AuthStatus::from_source(credential.source),
                );
                let gateway_team_status = match auth.active_source() {
                    None => GatewayTeamStatus::Unknown,
                    Some(_) => {
                        let has_team = startup
                            .credential
                            .as_ref()
                            .is_some_and(|credential| credential.team_id.is_some());
                        if has_team {
                            GatewayTeamStatus::Set
                        } else {
                            GatewayTeamStatus::Unset
                        }
                    }
                };
                out.push_str(&format!(
                    "auth: source={} refreshable={} gateway_team={}\n",
                    auth.active_source()
                        .map_or_else(|| "none".to_owned(), |source| source.to_string()),
                    auth.refreshable(),
                    gateway_team_status.label(),
                ));
            }
            {
                let worker = self
                    .runtime
                    .worker
                    .lock()
                    .map_err(|_| "worker runtime lock poisoned".to_owned())?;
                let worker_state = worker.snapshot_state();
                out.push_str(&format!(
                    "worker: processing={} queued={} cancel={}\n",
                    worker_state.processing, worker_state.queued_count, worker_state.cancel_requested,
                ));
                if let Some(pending) = &worker_state.pending_permission {
                    out.push_str(&format!(
                        "pending_permission: {}\n",
                        trace_report::write_masked_inline(pending.request.label())
                    ));
                }
                if let Some(batch) = worker.snapshot_pending_question_batch() {
                    out.push_str(&format!("pending_questions ({}):\n", batch.entries.len()));
                    for entry in batch.entries.iter().take(3) {
                        out.push_str(&format!(
                            "  - {} (options={})\n",
                            trace_report::write_masked_inline(&entry.question),
                            entry.options.len(),
                        ));
                    }
                }
            }
            let pending_images = {
                self.runtime
                    .frame
                    .lock()
                    .map_err(|_| "native frame state lock poisoned".to_owned())?
                    .pending_images
                    .clone()
            };
            if !pending_images.is_empty() {
                out.push_str(&format!("pending_images ({}):\n", pending_images.len()));
                for image in pending_images.iter().take(3) {
                    out.push_str(&format!(
                        "  - {} ({})\n",
                        trace_report::write_masked_inline(&image.path),
                        image.media_type,
                    ));
                }
            }
            out.push_str(&format!(
                "debug_env: TROGONAI_AGENT_TRACE={}\n",
                if self.runtime.tracer.log_path().is_some() {
                    "on"
                } else {
                    "off"
                }
            ));
            if let Some(path) = &log_path {
                out.push_str(&format!(
                    "trace_log: {}\n",
                    trace_report::write_masked_inline(&path.to_string_lossy())
                ));
            }
            if let Ok(size) = self.runtime.window.size(TerminalStream::StandardOutput) {
                out.push_str(&format!("terminal: {} cols x {} rows\n", size.cols(), size.rows()));
            }
            let metrics = self
                .runtime
                .frame
                .lock()
                .map_err(|_| "native frame state lock poisoned".to_owned())?
                .metrics;
            out.push_str(&format!(
                "metrics: ansi_bytes={} full_redraws={} debounced_resizes={}\n",
                metrics.ansi_bytes(),
                metrics.full_redraws(),
                metrics.debounced_resizes(),
            ));
            let stream = self
                .runtime
                .stream
                .lock()
                .map_err(|_| "stream state lock poisoned".to_owned())?;
            out.push_str(&format!(
                "stream: active={} chunks={} reads={} lists={} writes={} edits={} commands={} subagents={}",
                stream.active,
                stream.chunks,
                stream.activity.of(ToolActivityKind::Read),
                stream.activity.of(ToolActivityKind::List),
                stream.activity.of(ToolActivityKind::Write),
                stream.activity.of(ToolActivityKind::Edit),
                stream.activity.of(ToolActivityKind::Command),
                stream.activity.of(ToolActivityKind::Subagent),
            ));
            if let Some(kind) = stream.last_activity_kind {
                out.push_str(&format!(" last_activity={}", activity_kind_tag(kind)));
            }
            out.push('\n');
            out
        };
        // No Rust runtime keeps that state: `Persistence` (crates/harness/trogonai-harness-interaction/src/app_session_runtime.rs:814) carries only the cached title itself, with no generation-attempt bookkeeping. Adding that state here so this report has something to print would invert the point of the report, so this section renders the cached title and states the gap instead.
        let session_title = {
            let cached = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?
                .cached_session_title()
                .map(trace_report::write_masked_inline);
            let mut out = String::new();
            out.push_str(&format!("title: {}\n", cached.as_deref().unwrap_or("(none)")));
            out.push_str("generation: no title-generation-attempt diagnostics are kept by the live runtime\n");
            out
        };
        let renderer_state = {
            let transcript = self
                .runtime
                .transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
            let layout = transcript.layout;
            let viewport = &transcript.viewport;
            let store = &transcript.store;
            let commit = transcript.transcript_commit_diagnostic();
            let layout_line = format!(
                "cols={} rows={} content_bottom={} divider_top={} input_row={}",
                layout.cols(),
                layout.rows(),
                layout.content_bottom(),
                layout.divider_top_row(),
                layout.input_row(),
            );
            let cursor_line = format!(
                "row={} col={} viewport_top={} owned_top={} last_visible_top={} last_start_line={} partial_skip={}",
                viewport.cursor_row,
                viewport.cursor_col,
                viewport.viewport_top_row,
                viewport.owned_top_row,
                viewport.last_visible_transcript_top_row,
                viewport.last_visible_transcript_start_line,
                viewport.last_visible_transcript_partial_skip_rows,
            );
            let commit_label = match commit.state {
                TranscriptCommitDiagnosticState::Invalid => "invalid",
                TranscriptCommitDiagnosticState::Stable => "stable",
                TranscriptCommitDiagnosticState::Recovering => "recovering",
            };
            let transcript_line = format!(
                "bytes={} entries={} last_rendered_cols={} dirty={} has_painted={} commit_state={} committed_start_line={} pending_compact={}",
                store.transcript.len(),
                store.command.entries.len(),
                store.last_rendered_cols,
                trace_bool(transcript.transcript_band_dirty),
                trace_bool(transcript.has_painted_transcript),
                commit_label,
                commit.stable_start_line.unwrap_or(0),
                trace_bool(viewport.pending_scroll_compact),
            );
            let projection_line = format!(
                "visual_offset={} layout_id={} remaining_inline_rows={} remaining_unplanned_scroll_rows={} recovery={} catchup={}",
                commit.visual_offset,
                commit.layout_id,
                commit.remaining_inline_rows,
                commit.remaining_unplanned_scroll_rows,
                trace_bool(transcript.normal_buffer_recovery_pending()),
                trace_bool(transcript.history_catchup_pending()),
            );
            let replaceable_line = format!(
                "active={} row={} start={}",
                trace_bool(store.replaceable_last_line),
                store.replaceable_row,
                store.replaceable_start,
            );
            drop(transcript);
            let frame = self
                .runtime
                .frame
                .lock()
                .map_err(|_| "native frame state lock poisoned".to_owned())?;
            let grid_snapshot = frame
                .shadow
                .as_ref()
                .and_then(|grid| grid.render_snapshot().ok().map(|snapshot| (grid, snapshot)));
            let (shadow_grid, visible_rows) = match grid_snapshot {
                None => (None, Vec::new()),
                Some((grid, snapshot)) => {
                    let dimensions = snapshot.dimensions();
                    let cursor = snapshot.cursor();
                    let summary = format!(
                        "cols={} rows={} cursor={},{} visible={} sync_active={}",
                        dimensions.columns(),
                        dimensions.rows(),
                        cursor.row.saturating_add(1),
                        cursor.column.saturating_add(1),
                        trace_bool(cursor.visible),
                        trace_bool(snapshot.modes().synchronized_updates),
                    );
                    let mut rows = Vec::new();
                    for row in 1..=dimensions.rows() {
                        let mut text = String::new();
                        grid.row_text_trimmed(row, &mut text);
                        let trimmed = text.trim_end_matches([' ', '\t', '\r']).to_owned();
                        if !trimmed.is_empty() {
                            rows.push((row, trimmed));
                        }
                    }
                    (Some(summary), rows)
                }
            };
            trace_report::write_renderer_state(&trace_report::RendererState {
                layout: &layout_line,
                cursor: &cursor_line,
                transcript: &transcript_line,
                projection: &projection_line,
                replaceable: &replaceable_line,
                shadow_grid: shadow_grid.as_deref(),
                visible_rows: visible_rows.iter().map(|(row, text)| (*row, text.as_str())).collect(),
            })
        };
        let problems = {
            let mut out = String::new();
            {
                let worker = self
                    .runtime
                    .worker
                    .lock()
                    .map_err(|_| "worker runtime lock poisoned".to_owned())?;
                let worker_state = worker.snapshot_state();
                let stream = self
                    .runtime
                    .stream
                    .lock()
                    .map_err(|_| "stream state lock poisoned".to_owned())?;
                if worker_state.processing || stream.active {
                    out.push_str(&format!(
                        "- report captured an active turn; state may be partial processing={} stream_active={} queued={}\n",
                        worker_state.processing, stream.active, worker_state.queued_count,
                    ));
                }
            }
            {
                let session = self
                    .runtime
                    .session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let interrupted = session.history().iter().rev().find_map(|turn| match turn {
                    HistoryTurn::Interrupted(entry) => Some(entry),
                    _ => None,
                });
                if let Some(entry) = interrupted {
                    out.push_str("- interrupted turn");
                    if let Some(call) = &entry.tool_call {
                        out.push_str(&format!(" in_flight_tool={}", call.name));
                    }
                    if !entry.completed_tool_names.is_empty() {
                        out.push_str(&format!(" completed_tools={}", entry.completed_tool_names.len()));
                    }
                    out.push('\n');
                }
            }
            {
                let diagnostics = self.runtime.diagnostics.lock();
                let mut network_reported = 0;
                for call in diagnostics.network_calls().iter().rev() {
                    if network_reported >= 3 {
                        break;
                    }
                    if call.failure().is_none() {
                        continue;
                    }
                    network_reported += 1;
                    out.push_str("- network ");
                    out.push_str(&trace_report::write_network_call_compact(call));
                }
                let mut tool_reported = 0;
                for call in diagnostics.tool_calls().iter().rev() {
                    if tool_reported >= 5 {
                        break;
                    }
                    if call.outcome().succeeded() {
                        continue;
                    }
                    tool_reported += 1;
                    out.push_str("- tool ");
                    out.push_str(&trace_report::write_tool_call_compact(call));
                }
            }
            {
                let mcp = self
                    .runtime
                    .mcp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(runtime) = mcp.as_ref() {
                    if runtime.is_discovering() {
                        out.push_str("- mcp discovery in progress\n");
                    } else if let Ok(servers) = server_diagnostics(&runtime.servers, false) {
                        for server in &servers {
                            let headline = match server.status {
                                trogonai_harness_mcp::health::ServerStatus::NeedsAuth => "needs authentication",
                                trogonai_harness_mcp::health::ServerStatus::Failed => "failed",
                                _ => continue,
                            };
                            out.push_str(&format!("- mcp server {headline} name={}", server.name));
                            if let Some(error) = &server.last_error {
                                out.push_str(&format!(" error={}", trace_report::write_masked_inline(error)));
                            }
                            out.push('\n');
                        }
                    }
                }
            }
            out
        };
        let model_catalog_state = {
            let cache = self
                .runtime
                .model_cache
                .try_lock()
                .ok()
                .map(|cache| (cache.trace_snapshot(), cache));
            let selected = trogonai_harness_types::ModelId::new(&model).ok().map(|id| {
                let capabilities = cache.as_ref().map_or_else(
                    || trogonai_harness_gateway::Capabilities::for_model(id.as_str()),
                    |(_, cache)| trogonai_harness_gateway::CapabilityResolver::available(&**cache, &id),
                );
                (id, capabilities)
            });
            trace_report::write_model_catalog_state(
                cache.as_ref().map(|(snapshot, _)| snapshot),
                selected.as_ref().map(|(id, caps)| (id, caps)),
            )
        };
        let contents = {
            let diagnostics = self.runtime.diagnostics.lock();
            trogonai_harness_core::trace_report::build_trace_report(
                self.runtime.clock.now(),
                &TraceSummary {
                    version: env!("CARGO_PKG_VERSION"),
                    revision: trogonai_harness_core::app::App::BUILD_REVISION,
                    platform: &platform,
                    build: if cfg!(debug_assertions) { "debug" } else { "release" },
                    model: &model,
                    fast_mode,
                    permission_mode: &permission_mode,
                    sandbox: "none",
                    workspace: &workspace,
                },
                &diagnostics,
                TraceSections {
                    transcript_timeline: &transcript_timeline,
                    runtime_context: &runtime_context,
                    permissions: &permissions,
                    current_state: &current_state,
                    problems: &problems,
                    model_catalog_state: &model_catalog_state,
                    session_title: &session_title,
                    renderer_state: &renderer_state,
                    trace_log: log_path.as_deref().map(|path| (path, log_bytes.as_slice())),
                    last_shutdown: last_shutdown
                        .as_ref()
                        .map(trace_report::PersistedShutdownReport::as_str),
                    ..TraceSections::default()
                },
            )
        };
        let written = if let Some(profile) = trogonai_harness_host::selected_profile(self.runtime.environment.as_ref())
            .ok()
            .flatten()
        {
            let directory = profile.diagnostics_dir();
            let path = directory.join("trace.md");
            let written_result = async {
                self.runtime.files.create_dir_all(&directory).await?;
                self.runtime.files.write(&path, contents.as_bytes()).await
            }
            .await;
            match written_result {
                Ok(()) => Some(path),
                Err(_) => None,
            }
        } else {
            None
        };
        let copied = self.runtime.clipboard.copy(&contents).await.is_ok();
        let path_text = written.as_ref().map(|path| path.to_string_lossy().into_owned());
        let body = match (path_text.as_deref(), copied) {
            (Some(path), true) => format_trace_notice(TraceReportDisposition::CopiedFile(path)),
            (Some(path), false) => format_trace_notice(TraceReportDisposition::CopyFailed(path)),
            (None, true) => format_trace_notice(TraceReportDisposition::CopiedFile("(clipboard)")),
            (None, false) => format_trace_notice(TraceReportDisposition::Unavailable),
        };
        self.publish_notice(SemanticNotice::new(
            "trace",
            trogonai_harness_types::NoticeTone::Neutral,
            body,
        ))
    }

    fn publish_notice(&self, notice: SemanticNotice) -> Result<(), String> {
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            notice,
            true,
        )
    }

    async fn finish_skills(&self, rest: &str) -> Result<(), String> {
        let provider = self
            .runtime
            .skills_commands
            .ok_or_else(|| "skills provider is unavailable".to_owned())?;
        let authorities = self
            .runtime
            .startup()
            .map(|startup| startup.skill_symlink_authorities.clone())
            .unwrap_or_default();
        let loaded = trogonai_harness_agent::startup_skills::load_skills(
            self.runtime.environment.as_ref(),
            SkillHost::new(self.runtime.files.as_ref(), self.runtime.host.directories()),
            &self.runtime.workspace_root,
            &ROOT_POLICY,
            &authorities,
        )
        .await;
        let request = SkillsCommandRequest::new(&loaded.dir, &loaded.skills);
        let result = provider
            .execute(provider.parse(rest), request)
            .await
            .map_err(|error| error.to_string())?;
        let body = match result {
            SkillsCommandResult::OpenMenu => render_skills_catalog(&loaded.skills),
            SkillsCommandResult::FocusMenu(name) => loaded
                .skills
                .iter()
                .find(|skill| skill.name().as_str() == name)
                .map_or_else(
                    || format!("Skill '{name}' not found."),
                    |skill| format!("{}\n{}\n{}", skill.name(), skill.description(), skill.path().display()),
                ),
            SkillsCommandResult::Notice(notice) => notice.text,
            SkillsCommandResult::Installed(installed) => {
                if installed.installed.is_empty() {
                    "No skills installed.".to_owned()
                } else {
                    format!("Installed skills: {}", installed.installed.join(", "))
                }
            }
        };
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new("skills", trogonai_harness_types::NoticeTone::Neutral, body),
            true,
        )
    }
}

const fn trace_bool(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

const fn activity_kind_tag(kind: ToolActivityKind) -> &'static str {
    match kind {
        ToolActivityKind::Read => "read",
        ToolActivityKind::List => "list",
        ToolActivityKind::Write => "write",
        ToolActivityKind::Edit => "edit",
        ToolActivityKind::Open => "open",
        ToolActivityKind::Command => "command",
        ToolActivityKind::Subagent => "subagent",
        ToolActivityKind::Ask => "ask",
        ToolActivityKind::Mcp => "mcp",
    }
}

fn render_skills_catalog(skills: &[trogonai_harness_skills::Skill]) -> String {
    if skills.is_empty() {
        return "No skills found.".to_owned();
    }
    let mut body = format!("{} skills available:", skills.len());
    for skill in skills {
        body.push_str(&format!("\n- {} - {}", skill.name(), skill.description()));
    }
    body
}

impl CommandHandlers for NativeCommandHandlers<'_, '_> {
    type Error = String;

    fn quit(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn clear_screen(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Clear)
    }

    fn new_session(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::New)
    }

    fn reset_session(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Reset)
    }

    fn resume_session(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Resume)
    }

    fn handle_queue(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.runtime.handle_durable_queue(rest)
    }

    fn fork_session(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Fork)
    }

    fn rename_session(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Rename(rest.to_owned()))
    }

    fn show_help(&mut self) -> Result<(), Self::Error> {
        let help = render_slash_help(SLASH_REGISTRY);
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_transcript(help.as_bytes(), true);
        Ok(())
    }

    fn login(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Login)
    }

    fn logout(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Logout)
    }

    fn setup(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Setup)
    }

    /// Reports the live session status.
    ///
    /// The headless `trogonai-agent status` builds its snapshot from startup state alone
    /// and reports zero turns and zero grants because it has no session. Here
    /// the session is live, so the counts come from it, and the missing-auth
    /// help is worded for the surface a person is actually reading.
    fn show_status(&mut self) -> Result<(), Self::Error> {
        let startup = self
            .runtime
            .startup()
            .ok_or_else(|| "startup state is unavailable".to_owned())?;
        let auth = startup.credential.as_ref().map_or_else(
            || AuthStatus::new().with_stored_key_status(startup.stored_key_status),
            |credential| AuthStatus::from_source(credential.source),
        );
        let (history_turns, session_grants) = {
            let session = self
                .runtime
                .session
                .lock()
                .map_err(|_| "session runtime lock poisoned".to_owned())?;
            (session.history_len(), session.permissions().rules().len())
        };
        let permission_mode = self
            .runtime
            .permission_rules
            .lock()
            .map_err(|_| "permission rules lock poisoned".to_owned())
            .map(|_| startup.permission_mode)?;
        let workspace_root = self.runtime.workspace_root.to_string_lossy();
        let mut snapshot = StatusSnapshot::new(&startup.selected_model, permission_mode, &workspace_root)
            .with_provider(startup.active_provider)
            .with_channels(startup.update_channel, Channel::Stable)
            .with_build_revision("")
            .with_auth(auth.clone())
            .with_counts(history_turns, session_grants, startup.agent_step_limit.count());
        if let Some(help) = auth.missing_help(MissingHelpSurface::Interactive) {
            snapshot = snapshot.with_auth_help(help);
        }
        let live = self.runtime.live_session_record();
        let record = match &live {
            Some((id, true)) => trogonai_harness_commands::SessionRecord::Saved(id),
            Some((id, false)) => trogonai_harness_commands::SessionRecord::NotSavedYet(id),
            None => trogonai_harness_commands::SessionRecord::Unavailable,
        };
        let panel = trogonai_harness_commands::status_panel(record, &snapshot);
        self.runtime
            .info_panel
            .lock()
            .map_err(|_| "info panel lock poisoned".to_owned())?
            .open(panel);
        self.runtime.request_usage_render();
        Ok(())
    }

    fn attach_image(&mut self, path: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Image(path.to_owned()))
    }

    fn manage_images(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Images(rest.to_owned()))
    }

    fn handle_model(&mut self, query: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Model(query.to_owned()))
    }

    fn handle_effort(&mut self, level: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Effort(level.to_owned()))
    }

    fn show_models(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Models)
    }

    fn handle_permissions(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Permissions(rest.to_owned()))
    }

    fn handle_allowlist(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Allowlist(rest.to_owned()))
    }

    /// Reports the render counters the surface actually keeps.
    fn show_stats(&mut self) -> Result<(), Self::Error> {
        let metrics = self
            .runtime
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?
            .metrics;
        let body = format!(
            "ansi_bytes={}, redraws={}, debounced_resizes={}",
            metrics.ansi_bytes(),
            metrics.full_redraws(),
            metrics.debounced_resizes()
        );
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new("stats", trogonai_harness_types::NoticeTone::Neutral, body),
            true,
        )
    }

    fn show_usage(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Usage)
    }

    fn undo_last(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Undo)
    }

    fn handle_mcp(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Mcp(rest.to_owned()))
    }

    fn handle_skills(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Skills(rest.to_owned()))
    }

    fn copy_last(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Copy)
    }

    fn submit_feedback(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Feedback)
    }

    fn create_trace(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Trace)
    }

    fn compact_history(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Compact)
    }

    fn handle_settings(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Settings(rest.to_owned()))
    }

    fn handle_alias(&mut self, _rest: &str) -> Result<(), Self::Error> {
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            SemanticNotice::new(
                "aliases",
                trogonai_harness_types::NoticeTone::Neutral,
                "Aliases are not yet configurable.",
            ),
            true,
        )
    }

    fn show_credits(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Credits)
    }

    fn paste_clipboard(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Paste)
    }

    fn toggle_fast(&mut self) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Fast)
    }

    fn handle_appearance(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Appearance(rest.to_owned()))
    }

    fn handle_sandbox(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Sandbox(rest.to_owned()))
    }

    fn handle_statusline(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Statusline(rest.to_owned()))
    }

    fn handle_notifications(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Sound(rest.to_owned()))
    }

    fn handle_shell(&mut self, rest: &str) -> Result<(), Self::Error> {
        <NativeAppRuntimeComposition<'_> as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self.runtime,
            trogonai_harness_interaction::app_commands::shell_command(
                trogonai_harness_tooling::shell_snapshot::installed(),
                rest,
            ),
            true,
        )
    }

    fn handle_workspace(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.defer(NativeDeferredCommand::Workspace(rest.to_owned()))
    }

    fn show_version(&mut self) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_transcript(
                format!("trogonai-agent {}\n", env!("CARGO_PKG_VERSION")).as_bytes(),
                true,
            );
        Ok(())
    }

    fn unknown(&mut self, command: &str) -> Result<(), Self::Error> {
        self.unsupported(command)
    }
}

struct NativePendingPromptCard {
    turn_id: trogonai_harness_types::TurnId,
    user: trogonai_harness_types::UserTurn,
}

#[derive(Default)]
struct NativeFrameState {
    no_color: bool,
    model_capabilities: trogonai_harness_gateway::Capabilities,
    shadow: Option<Grid>,
    last_native_clear_probe_at: Option<Duration>,
    metrics: Metrics,
    footer_viewport: FooterViewport,
    footer_trace: FooterFramePaintTrace,
    composer: String,
    composer_cursor: usize,
    composer_selection: Option<trogonai_harness_types::Span>,
    /// The `@` file picker the composer last asked to show.
    file_picker: Option<trogonai_harness_core::file_picker_frame::FilePickerFrame>,
    /// Rows the last frame painted for the file picker, so navigation scrolls
    /// the window the user sees.
    painted_file_picker_rows: Option<u16>,
    presented_pending_prompt: Option<NativePendingPromptCard>,
    upgrade_status: String,
    /// The plan-limit status-line segment, when it is turned on and the
    /// provider's plan has been read.
    plan_status: Option<String>,
    /// The images attached to the draft but not yet sent.
    pending_images: Vec<trogonai_harness_types::ImageAttachment>,
    /// The ids handed out to this session's images.
    next_image_id: ImageIdCounter,
    /// The MCP health the open menu last painted, so a later change repaints it.
    mcp_menu_health: Option<trogonai_harness_mcp::health::Snapshot>,
    /// Clears the tmux pane's copy of the screen when a frame resets the
    /// terminal; `None` leaves tmux alone.
    tmux_reset: Option<NativeTmuxReset>,
    /// The full-transcript screen, when Ctrl+O has given it the terminal.
    full_transcript: trogonai_harness_core::full_transcript_surface::FullTranscriptSurface,
}

/// The host seams a terminal-resetting frame uses to clear the tmux pane it
/// runs in, as `app_render_runtime` does before flushing a reset frame.
#[derive(Clone)]
struct NativeTmuxReset {
    process: Arc<dyn ProcessSpawn>,
    timer: Arc<dyn Timer>,
    environment: Arc<dyn Environment>,
    tracer: Arc<Tracer>,
}

fn native_clear_probe_expected_row(frame: &mut NativeFrameState, now: Duration) -> Option<u16> {
    if frame
        .last_native_clear_probe_at
        .is_some_and(|last| now.saturating_sub(last) < NATIVE_CLEAR_PROBE_COOLDOWN)
    {
        return None;
    }
    let row = frame.shadow.as_ref()?.cursor_row();
    frame.last_native_clear_probe_at = Some(now);
    Some(row)
}

fn reset_native_visual_epoch(transcript: &mut TranscriptRuntime, frame: &mut NativeFrameState, theme: &RenderTheme) {
    let welcome = trogonai_harness_render::facade::welcome_message(env!("CARGO_PKG_VERSION"), theme);
    transcript.reset_visual_epoch(welcome.as_bytes());
    transcript.terminal_reset_pending = true;
    frame.shadow = None;
}

/// Borrowed view of the native application the question-input coordinator
/// drives, held for the length of one keystroke.
///
/// [`QuestionTarget`] wants `&mut self` where the application only offers
/// interior mutability, so the prompt guard the coordinator mutates lives here
/// rather than being re-locked per trait call. The worker facts the coordinator
/// reads are copied in at construction for the same reason: re-locking the
/// worker while the prompt guard is held would nest the application's locks in
/// the opposite order from the paths that answer a question.
struct NativeQuestionTarget<'app, 'host> {
    runtime: &'app NativeAppRuntimeComposition<'host>,
    prompt: std::sync::MutexGuard<'app, QuestionPrompt>,
    stream: StreamState,
    source: QuestionPromptSource,
    cancel_requested: bool,
    approval_active: bool,
}

impl NativeQuestionTarget<'_, '_> {
    fn request_modal_and_footer(&self) {
        if let Ok(mut transcript) = self.runtime.transcript.lock() {
            transcript.render_requests.request(Reason::Modal);
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn cols(&self) -> u16 {
        self.runtime
            .transcript
            .lock()
            .map_or(0, |transcript| transcript.layout.cols())
    }
}

impl InterruptTarget for NativeQuestionTarget<'_, '_> {
    type Error = String;

    fn tracer(&self) -> &Tracer {
        self.runtime.tracer.as_ref()
    }

    fn stream(&self) -> &StreamState {
        &self.stream
    }

    fn clear_stream(&mut self) {
        self.stream = StreamState::default();
        if let Ok(mut stream) = self.runtime.stream.lock() {
            *stream = StreamState::default();
        }
    }

    fn is_cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    fn queued_prompt_count(&self) -> usize {
        self.runtime
            .worker
            .lock()
            .map_or(0, |worker| worker.queued_prompt_count())
    }

    fn request_cancel(&mut self) {
        self.runtime.cancel_active_turn();
        self.cancel_requested = true;
    }

    /// The native surface paces nothing: assistant text lands in the transcript
    /// as it arrives, so a cancel has no drained buffer to drop.
    fn clear_pacer(&mut self) {}

    fn write_domain_notice(&mut self, notice: SemanticNotice, persist: bool) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_notice(notice, persist);
        Ok(())
    }

    fn request_footer(&mut self) {
        if let Ok(mut transcript) = self.runtime.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn approval_prompt_active(&self) -> bool {
        self.approval_active
    }

    fn question_prompt_active(&self) -> bool {
        self.prompt.is_active()
    }
}

impl QuestionTarget for NativeQuestionTarget<'_, '_> {
    fn question_prompt(&self) -> &QuestionPrompt {
        &self.prompt
    }

    fn question_prompt_mut(&mut self) -> &mut QuestionPrompt {
        &mut self.prompt
    }

    fn discard_question_prompt(&mut self, reason: &str) {
        let tracer = self.runtime.tracer.as_ref();
        self.prompt.discard(tracer, reason);
    }

    fn reset_question_prompt_after_submission(&mut self) {
        let tracer = self.runtime.tracer.as_ref();
        self.prompt.reset_after_submission(tracer);
    }

    fn pending_question_batch_source(&self) -> QuestionPromptSource {
        self.source
    }

    fn submit_question_batch_answer(&mut self, answers: Option<Vec<String>>) -> Result<(), Self::Error> {
        self.runtime
            .worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned".to_owned())?
            .submit_question_batch_answer(answers, self.runtime.tracer.as_ref());
        self.request_modal_and_footer();
        Ok(())
    }

    fn compose_question_resolutions(&self, cancelled: bool) -> Result<String, Self::Error> {
        let cols = self.cols();
        let answers = self.prompt.question_answers();
        let theme = self
            .runtime
            .render_theme
            .lock()
            .map_err(|_| "render theme lock poisoned".to_owned())?;
        Ok(compose_question_resolutions(&answers, cancelled, cols, &theme))
    }

    fn append_question_resolution(&mut self, body: &str, cancelled: bool) -> Result<(), Self::Error> {
        let mut transcript = self
            .runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let _ = if cancelled {
            transcript.append_replaceable_transcript_line_classified(body.as_bytes(), RawEntryClass::QuestionResolution)
        } else {
            transcript.append_replaceable_transcript_line(body.as_bytes())
        };
        transcript.render_requests.request(Reason::Modal);
        Ok(())
    }

    fn move_freeform_cursor_vertical(&mut self, direction: FreeformVerticalDirection) -> bool {
        let cols = usize::from(self.cols());
        let Some(view) = self.prompt.freeform_cursor_view() else {
            return false;
        };
        let movement = question_freeform_layout::move_cursor(
            view.text,
            view.cursor,
            question_freeform_layout::content_width(view.choice_index, cols),
            match direction {
                FreeformVerticalDirection::Up => question_freeform_layout::Direction::Up,
                FreeformVerticalDirection::Down => question_freeform_layout::Direction::Down,
            },
            view.preferred_column,
        );
        self.prompt
            .apply_freeform_cursor_move(movement.cursor, movement.preferred_column);
        movement.moved
    }

    /// The native composer remembers no vertical-navigation column, so there is
    /// none for a question keystroke to drop.
    fn reset_vertical_navigation(&mut self) {}

    fn clear_input_limit_rejection(&mut self) {
        if let Ok(mut rejection) = self.runtime.input_limit_rejection.lock() {
            rejection.clear();
        }
    }

    /// The native surface arms no Escape-to-clear gesture, so there is nothing
    /// for an answered or cancelled batch to take down.
    fn disarm_escape_clear(&mut self) {}

    fn request_question_redraw(&mut self) {
        self.request_modal_and_footer();
    }
}

/// Carries an input-limit rejection onto the native surface.
struct NativeInputLimitSink<'app, 'host> {
    runtime: &'app NativeAppRuntimeComposition<'host>,
}

impl InputLimitFeedbackSink for NativeInputLimitSink<'_, '_> {
    type Error = String;

    fn request_render(&mut self, surface: InputLimitSurface) {
        if let Ok(mut transcript) = self.runtime.transcript.lock() {
            transcript.render_requests.request(match surface {
                InputLimitSurface::Footer => Reason::Footer,
                InputLimitSurface::Modal => Reason::Modal,
            });
        }
    }

    fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_notice(notice, true);
        Ok(())
    }
}

struct NativeFrameRenderer<'frame, 'runtime> {
    output: &'frame dyn TerminalOutput,
    transcript: &'runtime mut TranscriptRuntime,
    frame: &'frame mut NativeFrameState,
    session: &'frame NativeSessionCommandState,
    stream: StreamState,
    pending_prompt_activity: bool,
    now_ms: i64,
    approval: Option<trogonai_harness_permissions::approval_prompt::Projection<'frame, 'static>>,
    question: Option<QuestionProjection<'frame>>,
    ctrl_c_pending: bool,
    esc_clear_armed: bool,
    esc_interrupt_armed: bool,
    session_menu: SessionMenuProjection<'frame>,
    settings_menu: SettingsMenuProjection,
    statusline_menu: StatuslineMenuProjection,
    workspace_menu: WorkspaceMenuProjection<'frame>,
    help_menu: HelpMenuProjection<'frame>,
    skills_menu: SkillsMenuProjection<'frame>,
    usage_menu: UsageMenuProjection<'frame>,
    model_menu: ModelMenuProjection<'frame>,
    mcp_menu: McpMenuRows<'frame>,
    auth_picker: trogonai_harness_auth::PickerView<'frame>,
    info_panel: InfoPanelRows<'frame>,
}

impl trogonai_harness_core::app_render_runtime::FrameRenderer for NativeFrameRenderer<'_, '_> {
    type Error = String;

    fn render_frame(
        &mut self,
        snapshot: AttemptSnapshot,
        _requests: &mut RenderRequestState,
    ) -> Result<trogonai_harness_core::app_render_runtime::FrameRenderOutcome, Self::Error> {
        let picker = self.frame.file_picker.clone();
        let picker_results: Vec<trogonai_harness_workspace::file_index::SearchResult<'_>> = picker
            .as_ref()
            .map(|picker| {
                picker
                    .completions
                    .iter()
                    .map(|completion| trogonai_harness_workspace::file_index::SearchResult {
                        path: completion.path.as_str(),
                        kind: completion.kind,
                        matched_spans: completion.matched_spans.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let context = RenderContext {
            no_color: self.frame.no_color,
            file_query_active: picker.is_some(),
            file_completions: &picker_results,
            file_completion_index: picker.as_ref().map_or(0, |picker| picker.selected),
            file_completion_window_start: picker.as_ref().map_or(0, |picker| picker.window_start),
            file_completion_anchor: picker.as_ref().map_or(0, |picker| picker.anchor),
            file_completions_loading: picker.as_ref().is_some_and(|picker| {
                picker.status == trogonai_harness_core::file_picker_frame::FilePickerStatus::Loading
            }),
            file_completions_failed: picker.as_ref().is_some_and(|picker| {
                picker.status == trogonai_harness_core::file_picker_frame::FilePickerStatus::Failed
            }),
            slash_registry: SLASH_REGISTRY,
            effort: self
                .model_menu
                .options
                .filter(|options| options.current.is_some())
                .and_then(|options| options.labels.get(options.selected_index))
                .and_then(|label| label.parse().ok())
                .unwrap_or_else(|| self.session.effort.clone()),
            model_supports_effort: !self.frame.model_capabilities.reasoning().options().is_empty(),
            model: self.session.model.as_str(),
            permission_mode: self.session.permission_mode,
            has_api_key: true,
            stream: self.stream.clone(),
            pending_prompt_activity: self.pending_prompt_activity,
            now_ms: self.now_ms,
            question: self.question,
            ctrl_c_pending: self.ctrl_c_pending,
            esc_clear_armed: self.esc_clear_armed,
            esc_interrupt_armed: self.esc_interrupt_armed,
            session_menu: self.session_menu,
            settings_menu: self.settings_menu.clone(),
            statusline_menu: self.statusline_menu.clone(),
            workspace_menu: self.workspace_menu,
            help_menu: self.help_menu,
            skills_menu: self.skills_menu,
            usage_menu: self.usage_menu,
            model_menu: self.model_menu,
            mcp_menu: self.mcp_menu,
            auth_picker: self.auth_picker.clone(),
            info_panel: self.info_panel,
            upgrade_status: &self.frame.upgrade_status,
            statusline: trogonai_harness_output::status_line::StatuslineItems {
                plan_limit: self.frame.plan_status.as_deref(),
                ..Default::default()
            },
            ..RenderContext::default()
        };
        let NativeFrameState {
            shadow,
            metrics,
            footer_viewport,
            footer_trace,
            composer,
            composer_cursor,
            composer_selection,
            tmux_reset,
            painted_file_picker_rows,
            ..
        } = self.frame;
        *painted_file_picker_rows = if picker.is_some() {
            trogonai_harness_render::footer_surface_frame::measure_surface_footer(
                self.transcript,
                self.approval,
                &context,
                trogonai_harness_render::footer_surface_frame::SurfaceFooterComposerInput {
                    text: composer,
                    cursor: *composer_cursor,
                    selection: *composer_selection,
                    ..Default::default()
                },
            )
            .ok()
            .map(|measurement| measurement.picker_rows)
        } else {
            None
        };
        let mut before_terminal_reset = || {
            if let Some(tmux) = tmux_reset {
                block_on(clear_tmux_screen_and_history(
                    self.output,
                    tmux.process.as_ref(),
                    tmux.timer.as_ref(),
                    tmux.environment.as_ref(),
                    &tmux.tracer,
                ));
            }
        };
        trogonai_harness_core::retained_frame::RetainedFrameRenderer {
            output: self.output,
            transcript: self.transcript,
            shadow: shadow.as_mut(),
            metrics,
            footer_viewport,
            footer_trace,
            composer: trogonai_harness_render::footer_surface_frame::SurfaceFooterComposerInput {
                text: composer,
                cursor: *composer_cursor,
                selection: *composer_selection,
                ..Default::default()
            },
            context: &context,
            approval: self.approval,
            before_terminal_reset: &mut before_terminal_reset,
        }
        .render_frame(snapshot, _requests)
    }
}

/// Converts the agent's catalog-cache rows into the render crate's own
/// mirrored row type, since `trogonai-harness-render` cannot depend on `trogonai-harness-agent`.
fn render_model_menu_items(
    items: &[trogonai_harness_agent::model_cache_runtime::ModelMenuItem],
) -> Vec<RenderModelMenuItem> {
    items
        .iter()
        .map(|item| RenderModelMenuItem {
            id: item.id.clone(),
            capabilities: item.capabilities.clone(),
        })
        .collect()
}

/// Borrows the effort or speed question the catalog menu is asking, so the
/// footer can draw it in place of the model rows.
fn render_model_menu_options<'a>(
    view: Option<&'a trogonai_harness_agent::model_cache_runtime::ModelMenuOptionsView<'a>>,
) -> Option<ModelMenuOptionsProjection<'a>> {
    view.map(|view| ModelMenuOptionsProjection {
        model: view.model,
        stage: view.stage,
        labels: &view.labels,
        selected_index: view.selected_index,
        current: view.current,
    })
}

/// Converts the agent's catalog load state into the render crate's own
/// mirrored enum, since `trogonai-harness-render` cannot depend on `trogonai-harness-agent`.
const fn render_model_menu_load_state(
    state: trogonai_harness_agent::model_cache_runtime::ModelMenuLoadState,
) -> RenderModelMenuLoadState {
    match state {
        trogonai_harness_agent::model_cache_runtime::ModelMenuLoadState::Loading => RenderModelMenuLoadState::Loading,
        trogonai_harness_agent::model_cache_runtime::ModelMenuLoadState::Ready => RenderModelMenuLoadState::Ready,
        trogonai_harness_agent::model_cache_runtime::ModelMenuLoadState::Failed => RenderModelMenuLoadState::Failed,
    }
}

/// Converts the agent's catalog-completeness state into the render crate's
/// own mirrored struct, since `trogonai-harness-render` cannot depend on `trogonai-harness-agent`.
fn render_model_menu_catalog_state(
    state: trogonai_harness_agent::model_cache_runtime::ModelMenuCatalogState,
) -> RenderModelMenuCatalogState {
    RenderModelMenuCatalogState {
        access_level: state.access_level,
        source: state.source,
        public_only_reason: state.public_only_reason,
        private_models_hidden: state.private_models_hidden,
        failure: state.failure.map(|failure| RenderModelMenuFailure {
            category: failure.category,
            retryable: failure.retryable,
        }),
    }
}

fn native_mcp_health_snapshot(runtime: &McpRuntime, captured_at_ms: u64) -> trogonai_harness_mcp::health::Snapshot {
    let generation = runtime.generation().get();
    trogonai_harness_mcp::health::Snapshot {
        captured_at_ms,
        servers: runtime
            .servers
            .iter()
            .map(|server| {
                if server.connecting {
                    trogonai_harness_mcp::server_runtime::server_snapshot::snapshot_before_discovery_publication(
                        &server.config.name,
                        trogonai_harness_mcp::server_runtime::health_snapshot::server_config_facts(server),
                        generation,
                        true,
                    )
                } else {
                    trogonai_harness_mcp::server_runtime::health_snapshot::server_health_facts(server, false)
                        .snapshot(generation, captured_at_ms)
                }
            })
            .collect(),
        configuration_issues: Vec::new(),
    }
}

fn compose_native_mcp_menu_rows(
    state: trogonai_harness_tui::mcp_menu_presentation::McpMenuState,
    view: &native_mcp_menu::NativeMcpMenuView,
    health: &trogonai_harness_mcp::health::Snapshot,
    terminal_rows: u16,
    width: u16,
) -> Vec<String> {
    view.with_projection(state, health, |projection| {
        presentation::compose_mcp_menu_rows(
            &RenderTheme::default(),
            projection,
            width,
            presentation::inline_row_budget(terminal_rows),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn flush_native_frame(
    output: &dyn TerminalOutput,
    transcript: &mut TranscriptRuntime,
    frame: &mut NativeFrameState,
    session: &NativeSessionCommandState,
    committed_at_ms: i64,
    stream: StreamState,
    pending_prompt_activity: bool,
    now_ms: i64,
    approval: Option<trogonai_harness_permissions::approval_prompt::Projection<'_, 'static>>,
    question: Option<QuestionProjection<'_>>,
    ctrl_c_pending: bool,
    esc_clear_armed: bool,
    esc_interrupt_armed: bool,
    session_menu: SessionMenuProjection<'_>,
    settings_menu: SettingsMenuProjection,
    statusline_menu: StatuslineMenuProjection,
    workspace_menu: WorkspaceMenuProjection<'_>,
    help_menu: HelpMenuProjection<'_>,
    skills_menu: SkillsMenuProjection<'_>,
    usage_menu: UsageMenuProjection<'_>,
    model_menu: ModelMenuProjection<'_>,
    mcp_menu: McpMenuRows<'_>,
    auth_picker: trogonai_harness_auth::PickerView<'_>,
    info_panel: InfoPanelRows<'_>,
) -> Result<trogonai_harness_core::app_render_runtime::FrameFlush, String> {
    let geometry = trogonai_harness_core::app_render_runtime::FrameGeometry {
        dimensions_valid: !transcript.terminal_dimensions_invalid,
        rows: transcript.layout.rows(),
        cols: transcript.layout.cols(),
    };
    let mut requests = std::mem::take(&mut transcript.render_requests);
    let result = {
        let mut renderer = NativeFrameRenderer {
            output,
            transcript,
            frame,
            session,
            stream,
            pending_prompt_activity,
            now_ms,
            approval,
            question,
            ctrl_c_pending,
            esc_clear_armed,
            esc_interrupt_armed,
            session_menu,
            settings_menu,
            statusline_menu,
            workspace_menu,
            help_menu,
            skills_menu,
            usage_menu,
            model_menu,
            mcp_menu,
            auth_picker,
            info_panel,
        };
        trogonai_harness_core::app_render_runtime::AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(geometry, committed_at_ms, &mut renderer)
            .map_err(|error| match error {
                trogonai_harness_core::app_render_runtime::FrameFlushError::Attempt(error) => error.to_string(),
                trogonai_harness_core::app_render_runtime::FrameFlushError::Render(error) => {
                    format!("frame rendering failed: {error}")
                }
            })
    };
    let raised_during_render = std::mem::take(&mut transcript.render_requests);
    for reason in [
        Reason::FirstFrame,
        Reason::Transcript,
        Reason::Footer,
        Reason::Modal,
        Reason::SubagentPanel,
        Reason::Animation,
        Reason::Notification,
        Reason::Resize,
        Reason::ExternalDamage,
    ] {
        if raised_during_render.has_reason(reason) {
            requests.request(reason);
        }
    }
    for invalidation in raised_during_render.pending_invalidations().ranges() {
        requests.request_invalidation(*invalidation);
    }
    transcript.render_requests = requests;
    result
}

/// Takes the snapshot that makes an image part of a native turn.
///
/// An image is captured into the active session's own `images` directory, so
/// the bytes a turn was built from outlive the file the person pointed at:
/// resuming the session later reads the snapshot rather than a path that may
/// since have changed. A run with no writable session has nowhere to put one,
/// and says so rather than capturing into a directory that will not be there
/// next time.
struct NativeImageAdmission {
    session: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    parked: Option<(Arc<dyn PrivateDirHandle>, PathBuf)>,
    sessions_root: PathBuf,
    reader: ImageReader,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    notices: std::sync::Mutex<Vec<trogonai_harness_types::SemanticNotice>>,
}

impl NativeImageAdmission {
    fn new(runtime: &NativeAppRuntimeComposition<'_>) -> Self {
        let sessions_root = runtime.session_store.root().display_root().to_path_buf();
        let parked = runtime
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writable()
            .map(|session| {
                (
                    Arc::clone(session.store().handle()),
                    trogonai_harness_session::layout::session_dir(&sessions_root, session.active_id()),
                )
            });
        Self {
            session: Arc::clone(&runtime.writable),
            parked,
            sessions_root,
            reader: ImageReader::new(Arc::clone(&runtime.files)),
            cancel: runtime.cancel.clone(),
            tracer: Arc::clone(&runtime.tracer),
            notices: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Opens the active session's image directory, creating it if this is the
    /// first image the session has been given.
    /// The handle and display path are copied out before the directory is
    /// opened so the session lock is not held across the host call; the worker
    /// thread takes that same lock.
    ///
    /// The path is spelled from the sessions root rather than asked of the
    /// open handle, matching how the rest of the session code names a
    /// directory: what a recorded snapshot path is for is telling a later run
    /// where to look, not reaching the bytes now.
    async fn snapshots(&self) -> Result<SnapshotDirectory, SnapshotFailureError> {
        let (handle, session_dir) = {
            let session = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match session.as_ref() {
                Some(session) => (
                    session.store().handle().clone(),
                    trogonai_harness_session::layout::session_dir(&self.sessions_root, session.active_id()),
                ),
                None => self.parked.clone().ok_or(SnapshotFailureError::NotFound)?,
            }
        };
        SnapshotDirectory::open_or_create(&handle, session_dir, SESSION_IMAGE_DIR)
            .await
            .map(|directory| directory.with_tracer(Arc::clone(&self.tracer)))
    }

    /// Everything the admission had to say, taken so it can be published.
    fn take_notices(&self) -> Vec<trogonai_harness_types::SemanticNotice> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// Lets go of snapshot files nothing points at any more.
///
/// [`SnapshotDiscarder::discard`] is synchronous and called from the middle of
/// cancelling a turn, where the conversation has already moved on and there is
/// nothing to be done about a failure. Deleting a file is asynchronous, so the
/// path is written down here and the deletion happens on the next pass of the
/// cooperative loop through
/// [`NativeAppRuntimeComposition::drain_discarded_snapshots`]. A run that ends
/// before the drain leaves the files behind, which is the same thing a crash
/// would do and is what the next session's cleanup is for.
#[derive(Debug, Default)]
struct NativeSnapshotDiscarder {
    paths: std::sync::Mutex<Vec<String>>,
}

impl NativeSnapshotDiscarder {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.paths.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl trogonai_harness_images::SnapshotDiscarder for NativeSnapshotDiscarder {
    fn discard(&self, path: &str) {
        self.paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(path.to_owned());
    }
}

/// The draft `/image` attaches to and `/images` reports on.
///
/// The native composer is a plain string with the caret at its end, so the
/// half of [`ImageComposer`] that is about moving through a rich input has
/// nothing to move through: the placeholder always lands at the end, and there
/// is no vertical navigation to forget. What is real here is the rest of it:
/// the id space, the pending list, and the capture that ties an attachment to
/// bytes trogonai owns.
struct NativeImageComposer<'frame> {
    admission: NativeImageAdmission,
    frame: &'frame Mutex<NativeFrameState>,
    footer_render: AtomicBool,
}

impl<'frame> NativeImageComposer<'frame> {
    fn new(runtime: &'frame NativeAppRuntimeComposition<'_>) -> Self {
        Self {
            admission: NativeImageAdmission::new(runtime),
            frame: &runtime.frame,
            footer_render: AtomicBool::new(false),
        }
    }

    fn frame(&self) -> std::sync::MutexGuard<'_, NativeFrameState> {
        self.frame.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Publishes everything the run had to say and redraws if it asked to.
    fn finish(self, runtime: &NativeAppRuntimeComposition<'_>) -> Result<(), String> {
        for notice in self.admission.take_notices() {
            trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(runtime, notice, true)?;
        }
        if self.footer_render.load(Ordering::SeqCst) {
            runtime
                .transcript
                .lock()
                .map_err(|_| "transcript lock poisoned".to_owned())?
                .render_requests
                .request(Reason::Footer);
        }
        Ok(())
    }
}

#[async_trait]
impl ImageAdmission for NativeImageComposer<'_> {
    async fn capture_image_attachment(
        &self,
        attachment: &mut trogonai_harness_types::ImageAttachment,
        source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        self.admission.capture_image_attachment(attachment, source).await
    }

    async fn discard_image_snapshots(&self, attachments: &mut [trogonai_harness_types::ImageAttachment]) {
        self.admission.discard_image_snapshots(attachments).await;
    }

    async fn write_domain_notice(&self, notice: trogonai_harness_types::SemanticNotice) {
        self.admission.write_domain_notice(notice).await;
    }
}

impl ImageComposer for NativeImageComposer<'_> {
    fn input_byte_limit(&self) -> usize {
        InputLimits::DEFAULT.composer_bytes()
    }

    fn can_insert(&self, added: usize, ceiling: usize) -> bool {
        self.frame()
            .composer
            .len()
            .checked_add(added)
            .is_some_and(|total| total <= ceiling)
    }

    fn cursor(&self) -> usize {
        self.frame().composer.len()
    }

    fn peek_next_image_id(&self) -> Option<usize> {
        self.frame().next_image_id.peek()
    }

    fn take_next_image_id(&self) -> Option<usize> {
        self.frame().next_image_id.allocate()
    }

    fn reset_vertical_navigation(&self) {}

    fn insert_image_placeholder(&self, text: &str, _span: ImagePlaceholderSpan) {
        // The caret is the end of the draft, so the span the caller computed
        // and an append name the same place. The placeholder stays findable in
        // the text itself, which is what submission scans, so there is no
        // separate token list for it to drift from.
        //
        // The frame's copy is what the footer paints; the application's copy
        // is what gets submitted, and it collects this through
        // `take_command_attachment` once the command returns.
        let mut frame = self.frame();
        frame.composer.push_str(text);
        frame.composer_cursor = frame.composer.len();
        frame.composer_selection = None;
    }

    fn history_boundary(&self) {}

    fn pending_images(&self) -> Vec<trogonai_harness_types::ImageAttachment> {
        self.frame().pending_images.clone()
    }

    fn push_pending_image(&self, attachment: trogonai_harness_types::ImageAttachment) {
        self.frame().pending_images.push(attachment);
    }

    fn clear_pending_images(&self) {
        self.frame().pending_images.clear();
    }

    fn request_footer_render(&self) {
        self.footer_render.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl ImageAdmission for NativeImageAdmission {
    async fn capture_image_attachment(
        &self,
        attachment: &mut trogonai_harness_types::ImageAttachment,
        source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        let snapshots = self.snapshots().await?;
        let budget = CaptureBudget::unbounded().cancelled_by(self.cancel.clone());
        match source {
            ImageSource::AtPath => snapshots.capture(&self.reader, attachment, &budget).await,
            ImageSource::Bytes(bytes) => snapshots.capture_bytes(attachment, bytes, &budget).await,
        }
    }

    async fn discard_image_snapshots(&self, attachments: &mut [trogonai_harness_types::ImageAttachment]) {
        match self.snapshots().await {
            Ok(snapshots) => snapshots.discard_snapshots(attachments).await,
            Err(_) => {
                for attachment in attachments {
                    attachment.snapshot_path = None;
                    attachment.snapshot_sha256 = None;
                }
            }
        }
    }

    async fn write_domain_notice(&self, notice: trogonai_harness_types::SemanticNotice) {
        self.notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(notice);
    }
}

struct NativeSubmissionEffects<'runtime, 'host> {
    runtime: &'runtime NativeAppRuntimeComposition<'host>,
}

impl trogonai_harness_core::app_pending_submission_runtime::PendingSubmissionEffects
    for NativeSubmissionEffects<'_, '_>
{
    type Error = String;

    fn pending_install_available(&self) -> bool {
        true
    }

    fn try_hold_turn_start(&mut self) -> bool {
        self.runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_hold_turn_start(&self.runtime.tracer)
    }

    fn release_turn_start_hold(&mut self) {
        self.runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .release_turn_start_hold(&self.runtime.tracer);
        // Finalize enqueues under the hold, then releases it.
        self.runtime.worker_cv.notify_one();
    }

    fn next_turn_id(&mut self) -> trogonai_harness_types::TurnId {
        trogonai_harness_types::TurnId::new(self.runtime.tracer.next_turn().get())
    }

    fn adopt_pending_user_prompt(&mut self, draft: &PendingPromptDraft) -> Result<(), Self::Error> {
        if self
            .runtime
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned")?
            .presented_pending_prompt
            .as_ref()
            .is_some_and(|card| card.turn_id == draft.turn_id)
        {
            return Ok(());
        }
        trogonai_harness_core::app_submission_composition::Runtime::adopt_pending_user_prompt(self, draft)?;
        self.runtime
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned")?
            .presented_pending_prompt = Some(NativePendingPromptCard {
            turn_id: draft.turn_id,
            user: trogonai_harness_types::UserTurn::new(&draft.prompt).with_images(draft.images.clone()),
        });
        Ok(())
    }

    fn finalize_pending_submission(&mut self, draft: &PendingPromptDraft) -> Result<(), Self::Error> {
        trogonai_harness_core::app_submission_composition::Runtime::finalize_pending_submission(self, draft)
    }

    fn collect_pending_runtime_refresh(&mut self, pending: &PendingSubmission) -> Result<bool, Self::Error> {
        let mut state = self
            .runtime
            .mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?;
        if state.prompt != Some(pending.draft.turn_id) {
            state.prompt = Some(pending.draft.turn_id);
            state.request(Arc::clone(&self.runtime.load_mcp_runtime));
        }
        if state.pending() {
            return Ok(false);
        }
        drop(state);
        let guard = self
            .runtime
            .mcp
            .lock()
            .map_err(|_| "MCP runtime lock poisoned".to_owned())?;
        let Some(runtime) = guard.as_ref() else {
            return Ok(!self.runtime.mcp_seams.has_whole_lease(&self.runtime.mcp));
        };
        for server in &runtime.servers {
            if !server.config.required
                || trogonai_harness_mcp::startup_admission::decide(
                    server.config.enabled,
                    server.config.required,
                    server.config.workspace_admission,
                    trogonai_harness_mcp::startup_admission::Phase::AskStartup,
                ) != trogonai_harness_mcp::startup_admission::Decision::Connect
            {
                continue;
            }
            if server.connecting || server.leased {
                return Ok(false);
            }
            if server.state == trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed {
                return Err(format!(
                    "required MCP server failed before publication: {}",
                    server.config.name
                ));
            }
        }
        Ok(true)
    }

    fn collect_pending_prompt_credential(&mut self) -> Result<CredentialReadiness, Self::Error> {
        // A read that finds no key is `Current` too: the prompt then fails
        // where its route is read, naming the key.
        Ok(if self.runtime.awaiting_prompt_credential() {
            CredentialReadiness::Pending
        } else {
            CredentialReadiness::Current
        })
    }

    fn collect_pending_skill_refresh(
        &mut self,
        _pending: &mut PendingSubmission,
    ) -> Result<PendingSkillRefresh, Self::Error> {
        Ok(PendingSkillRefresh::Current)
    }

    fn record_accepted_input(&mut self, text: &str) {
        self.runtime
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_conversation_language_from_user_message(text);
    }

    fn write_domain_notice(&mut self, notice: trogonai_harness_types::SemanticNotice) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_transcript(notice.body.as_bytes(), true);
        Ok(())
    }

    fn request_transcript_render(&mut self) {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .render_requests
            .request(Reason::Transcript);
    }

    fn request_footer_render(&mut self) {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .render_requests
            .request(Reason::Footer);
    }

    fn claim_pending_image_snapshots_for_history(
        &mut self,
        _images: &[trogonai_harness_types::ImageAttachment],
    ) -> bool {
        false
    }

    async fn discard_image_snapshots(&mut self, images: &mut [trogonai_harness_types::ImageAttachment]) {
        NativeImageAdmission::new(self.runtime)
            .discard_image_snapshots(images)
            .await;
    }

    fn delete_queued_prompt(
        &mut self,
        turn_id: trogonai_harness_types::TurnId,
        retained_images: &[trogonai_harness_types::ImageAttachment],
    ) -> bool {
        let mut worker = self
            .runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deleted = worker.delete_queued_prompt_draft(
            turn_id,
            retained_images,
            self.runtime.snapshot_discarder.as_ref(),
            &self.runtime.tracer,
        );
        drop(worker);
        if deleted {
            if let Err(error) = self.runtime.durable_prompt_finished(turn_id, true) {
                self.runtime.write_worker_error(&error);
            }
            self.runtime
                .direct_commands
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&turn_id);
        }
        deleted
    }

    fn active_turn_id(&self) -> Option<trogonai_harness_types::TurnId> {
        self.runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_turn_id()
    }

    fn request_worker_cancel(&mut self) {
        self.runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .request_cancel_with_queue_review(&self.runtime.tracer);
    }

    fn clear_queued_prompts(&mut self, retained_images: &[trogonai_harness_types::ImageAttachment]) {
        let mut worker = self
            .runtime
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed: Vec<_> = worker
            .queued_prompt_drafts()
            .into_iter()
            .map(|prompt| prompt.turn_id)
            .collect();
        worker.clear_queued_prompts(
            retained_images,
            self.runtime.snapshot_discarder.as_ref(),
            &self.runtime.tracer,
        );
        let mut direct = self
            .runtime
            .direct_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for turn_id in &removed {
            direct.remove(turn_id);
        }
        drop(direct);
        drop(worker);
        for turn_id in removed {
            if let Err(error) = self.runtime.durable_prompt_finished(turn_id, true) {
                self.runtime.write_worker_error(&error);
            }
        }
    }

    fn clear_queued_prompts_for_session_transition(
        &mut self,
        _turn_id: trogonai_harness_types::TurnId,
        retained_images: &[trogonai_harness_types::ImageAttachment],
    ) {
        self.clear_queued_prompts(retained_images);
    }

    fn cancel_provider_preparation(&mut self) {}
}

impl trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication
    for NativeSubmissionEffects<'_, '_>
{
    fn context_enabled(&self) -> bool {
        false
    }

    fn context_targets_for_images(&self, _images: &[trogonai_harness_types::ImageAttachment]) -> Vec<String> {
        Vec::new()
    }

    fn refresh_project_context(&mut self, targets: &[String]) -> Result<(), Self::Error> {
        if targets.is_empty() {
            Ok(())
        } else {
            Err("project context refresh is unsupported for native submission".to_owned())
        }
    }

    fn set_conversation_language_from_user_message(&mut self, prompt: &str) {
        self.runtime
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_conversation_language_from_user_message(prompt);
    }

    fn snapshot_prompt(
        &mut self,
        prompt: &str,
        skill_spans: &[PendingSkillDisplaySpan],
        recovery_checkpoint: Option<&trogonai_harness_session::RecoveryCheckpoint>,
        images: &[trogonai_harness_types::ImageAttachment],
        turn_id: trogonai_harness_types::TurnId,
        _user_prompt_already_presented: bool,
    ) -> Result<QueuedPrompt, Self::Error> {
        let (route, permission) = self.runtime.live_prompt_route()?;
        let mut queued = QueuedPrompt::new(prompt, route, permission);
        queued.turn_id = turn_id;
        // The catalog is what authorizes a model to refer to an image by id, so
        // it is collected over the history as well as this turn's attachments:
        // an image sent three turns ago is still one this turn may name.
        let catalog = self
            .runtime
            .session
            .lock()
            .map_err(|_| "session runtime lock poisoned".to_owned())?
            .snapshot_image_catalog(images)
            .map_err(|error| error.to_string())?;
        queued.authorized_image_catalog = match recovery_checkpoint {
            Some(checkpoint) => catalog
                .merging_history_turn(&checkpoint.interrupted_turn())
                .map_err(|error| error.to_string())?,
            None => catalog,
        };
        queued.images = images.to_vec();
        // The resume replay already drew the interrupted turn this checkpoint
        // continues, so the worker must not present it again.
        queued.recovery = recovery_checkpoint.map(|checkpoint| QueuedRecovery {
            checkpoint: checkpoint.clone(),
            source_already_presented: true,
        });
        for skill in skill_spans {
            let name = SkillName::new(&skill.name).map_err(|error| error.to_string())?;
            let binding = SkillBinding::new(name, skill.path.clone());
            let mut display = SkillDisplaySpan::new(skill.span, binding.clone());
            display.display_source = skill.display_source;
            display.owns_trailing_separator = skill.owns_trailing_separator;
            queued.skill_bindings.push(binding);
            queued.skill_display_spans.push(display);
        }
        Ok(queued)
    }

    fn admit_interactive_prompt(&mut self, prompt: QueuedPrompt) -> Result<(), Self::Error> {
        self.enqueue_prompt(prompt)
    }

    fn enqueue_prompt(&mut self, prompt: QueuedPrompt) -> Result<(), Self::Error> {
        self.runtime.enqueue_durable_prompt(prompt, None)
    }

    fn sync_worker_after_prompt_queue(&mut self) {
        self.runtime.record_lifecycle("sync_worker_after_prompt_queue");
    }

    fn report_working(&mut self) {
        self.runtime.begin_turn_activity();
        self.runtime.record_lifecycle("report_working");
    }

    fn write_user_prompt_card_with_skill_spans(
        &mut self,
        user: trogonai_harness_types::UserTurn,
        skill_display_spans: &[PendingSkillDisplaySpan],
    ) -> Result<(), Self::Error> {
        let mut spans = Vec::with_capacity(skill_display_spans.len());
        for skill in skill_display_spans {
            let mut token = SkillToken::new(skill.span, &skill.name, skill.path.clone(), skill.display_source);
            if skill.owns_trailing_separator {
                token = token.owning_trailing_separator();
            }
            spans.push(token);
        }
        let has_prior_turns = !self
            .runtime
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .history()
            .is_empty();
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_user_prompt_card(user, has_prior_turns, &spans)
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn setup_hub_notice() -> SemanticNotice {
    SemanticNotice::new(
        "auth",
        trogonai_harness_types::NoticeTone::Neutral,
        "Sign in to Vercel, Codex or Grok with /login. Configured providers read credentials from the environment, not OAuth.",
    )
}

fn subscription_label(provider: ProviderId) -> &'static str {
    if provider == ProviderId::Codex { "Codex" } else { "Grok" }
}

fn subscription_login_notice(
    provider: ProviderId,
    outcome: Result<(), trogonai_harness_cli::surface::provider_activation::ProviderLoginFailure>,
) -> SemanticNotice {
    let label = subscription_label(provider);
    let (tone, body) = match outcome {
        Ok(()) => (
            trogonai_harness_types::NoticeTone::Neutral,
            format!("Signed in with {label}."),
        ),
        Err(ProviderLoginFailure::AuthorizationDenied) => (
            trogonai_harness_types::NoticeTone::Error,
            format!("{label} sign-in was denied. The current credential is unchanged."),
        ),
        Err(ProviderLoginFailure::AuthorizationExpired) => (
            trogonai_harness_types::NoticeTone::Warning,
            format!("{label} sign-in expired. The current credential is unchanged; run /login to try again."),
        ),
        Err(_) => (
            trogonai_harness_types::NoticeTone::Error,
            format!("{label} sign-in failed. The current credential is unchanged."),
        ),
    };
    SemanticNotice::new("auth", tone, &body)
}

/// Whether the one startup summary of MCP servers needing attention is still
/// owed to the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpStartupNotice {
    Settled,
    Owed,
}

impl NativeAppRuntimeComposition<'_> {
    fn poll_mcp_commands_after_refresh(&self) -> Result<(), String> {
        let command = {
            let mut state = self
                .mcp_on_use
                .lock()
                .map_err(|_| "MCP configuration state lock poisoned".to_owned())?;
            if state.pending() {
                return Ok(());
            }
            let Some(command) = state.commands.front() else {
                return Ok(());
            };
            let name = command.split_whitespace().nth(1);
            let guard = self.mcp.lock().map_err(|_| "MCP runtime lock poisoned".to_owned())?;
            if guard.as_ref().is_some_and(|runtime| {
                runtime
                    .servers
                    .iter()
                    .any(|server| Some(server.config.name.as_str()) == name && (server.connecting || server.leased))
            }) {
                return Ok(());
            }
            state.commands.pop_front()
        };
        if let Some(command) = command {
            block_on(NativeCommandHandlers::new(self).finish_mcp_current(&command))?;
        }
        Ok(())
    }

    fn poll_added_mcp_authentication(&self) -> Result<(), String> {
        let pending = self
            .mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
            .added
            .clone();
        let Some((added, authority)) = pending else {
            return Ok(());
        };
        let guard = self.mcp.lock().map_err(|_| "MCP runtime lock poisoned".to_owned())?;
        let Some(runtime) = guard.as_ref() else {
            return Ok(());
        };
        let server = runtime.servers.iter().find(|server| {
            server.config.name == added.name
                && server.authority.id() == authority.id()
                && !server.authority.is_retiring()
        });
        let Some(server) = server else {
            self.mcp_on_use
                .lock()
                .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
                .added = None;
            return Ok(());
        };
        if server.connecting || server.leased {
            return Ok(());
        }
        let needs_login = server.has_challenge();
        drop(guard);
        self.mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
            .added = None;
        if !needs_login {
            return Ok(());
        }
        if !trogonai_harness_mcp::command_provider::automatic_browser_available(self.environment.as_ref()) {
            return <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                SemanticNotice::new(
                    "mcp",
                    trogonai_harness_types::NoticeTone::Information,
                    format!(
                        "MCP server '{}' needs authentication. Run `/mcp auth {} --open` to sign in.",
                        added.name, added.name
                    ),
                ),
                true,
            );
        }
        let authentication = NativeMcpAuthentication {
            runtime: self,
            expected_authority: Some(authority),
        };
        if let Err(error) = block_on(authentication.authenticate_server(&added.name)) {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                mcp_failure_notice(&error),
                true,
            )?;
        }
        Ok(())
    }

    fn poll_mcp_configuration_on_use(&self) -> Result<(), String> {
        {
            let worker = self
                .worker
                .lock()
                .map_err(|_| "worker runtime lock poisoned".to_owned())?;
            if worker.is_processing() || worker.queued_prompt_count() > 0 {
                return Ok(());
            }
        }
        let result = self
            .mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
            .take();
        match result {
            Some(Ok(candidate)) => {
                trace_log!(
                    *self.tracer,
                    "mcp",
                    "event=configuration_on_use outcome=loaded servers={} diagnostics={}",
                    candidate.as_ref().map_or(0, |runtime| runtime.servers.len()),
                    candidate
                        .as_ref()
                        .map_or(0, |runtime| runtime.workspace_diagnostics.len())
                );
                self.mcp_on_use
                    .lock()
                    .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
                    .succeeded();
                self.publish_mcp_configuration(candidate, false)?;
            }
            Some(Err(error)) => {
                trace_log!(*self.tracer, "mcp", "event=configuration_on_use outcome=retained");
                if self
                    .mcp_on_use
                    .lock()
                    .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
                    .report_failure(&error)
                {
                    <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                        self,
                        SemanticNotice::new(
                            "mcp",
                            trogonai_harness_types::NoticeTone::Warning,
                            format!(
                                "Could not reload MCP configuration: {error}. The current servers remain available."
                            ),
                        ),
                        true,
                    )?;
                }
            }
            None => {}
        }
        Ok(())
    }

    fn publish_mcp_configuration(&self, candidate: Option<McpRuntime>, report: bool) -> Result<(), String> {
        let unchanged = candidate
            .as_ref()
            .and_then(|candidate| self.mcp_seams.retain_unchanged_runtime(&self.mcp, candidate));
        if let Some(generation) = unchanged {
            *self
                .mcp_reload_pending
                .lock()
                .map_err(|_| "MCP reload state lock poisoned".to_owned())? = Some(
                trogonai_harness_core::app::McpReloadCompletion::Published(Some(generation)),
            );
            return Ok(());
        }
        self.mcp_seams.retire_changed_whole_lease(&self.mcp, candidate.as_ref());
        self.queue_mcp_reload(candidate, report)?;
        Ok(())
    }

    fn queue_mcp_reload(&self, candidate: Option<McpRuntime>, report: bool) -> Result<(), String> {
        let host = trogonai_harness_cli::ask::mcp_reload::ReloadHost {
            attach: Arc::clone(&self.mcp_seams.attach),
            authorizer: self.mcp_seams.authorizer.clone(),
            credentials: self.mcp_seams.credentials.clone(),
            credential_budget: self.mcp_seams.credential_budget,
            limits: self.mcp_seams.limits,
            app_version: self.mcp_seams.app_version.clone(),
            http: Arc::clone(&self.mcp_seams.http),
            clock: Arc::clone(&self.clock_handle),
            timer: Arc::clone(&self.timer),
            environment: Arc::clone(&self.environment),
            tracer: Arc::clone(&self.tracer),
            cancel: CancelToken::new(),
            host: self.host.clone(),
            wake_ui: self.question_surface_waker(),
        };
        let mut reloads = self
            .mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reloads.begin(&self.mcp, candidate, host);
        reloads.report(&self.mcp, report);
        let immediate = reloads
            .poll(&self.mcp, self.mcp_seams.as_ref())?
            .map(native_reload_completion);
        *self
            .mcp_reload_pending
            .lock()
            .map_err(|_| "MCP reload state lock poisoned".to_owned())? = immediate;
        Ok(())
    }

    async fn native_setup_hub(&self) -> Result<(), String> {
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, setup_hub_notice(), true)
    }

    async fn native_open_login_picker(&self) -> Result<(), String> {
        if self.auth_home.is_none() {
            return self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Warning,
                "Sign-in is unavailable: this session has no profile credential store.",
            );
        }
        {
            let mut state = self
                .auth_picker
                .lock()
                .map_err(|_| "auth picker lock poisoned".to_owned())?;
            if !state.picker.sign_in_entry_active() {
                let native_auth_picker::NativeAuthPicker { auth, picker, .. } = &mut *state;
                picker.open_connections(auth);
            }
        }
        self.start_inventory_refresh();
        self.request_usage_render();
        Ok(())
    }

    fn start_inventory_refresh(&self) {
        let Some(home) = self.auth_home.clone() else {
            return;
        };
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let secrets = Arc::clone(&self.auth_secrets);
        let transport = Arc::clone(&self.auth_transport);
        let environment = Arc::clone(&self.environment);
        let pending = native_auth_picker::PendingInventory::spawn(move || {
            let sessions = SessionStore::new(home, Arc::clone(&clock), timer);
            let resolver = CredentialResolver::new(
                &sessions,
                secrets.as_ref(),
                transport.as_ref(),
                environment.as_ref(),
                clock.as_ref(),
            );
            futures_executor::block_on(trogonai_harness_auth::detect_source_inventory(&resolver))
                .map_err(|error| error.to_string())
        });
        match pending {
            Ok(pending) => {
                if let Ok(mut state) = self.auth_picker.lock() {
                    state.inventory = Some(pending);
                }
            }
            Err(error) => {
                let _ = self.write_auth_notice(
                    trogonai_harness_types::NoticeTone::Warning,
                    &format!("Could not check which credentials are available: {error}"),
                );
            }
        }
    }

    async fn native_apply_auth_choice(&self, choice: trogonai_harness_auth::Choice) -> Result<(), String> {
        match choice {
            trogonai_harness_auth::Choice::Action(trogonai_harness_auth::AcquisitionAction::Login) => {
                self.native_begin_gateway_sign_in()
            }
            trogonai_harness_auth::Choice::Action(trogonai_harness_auth::AcquisitionAction::ChatgptLogin) => {
                self.native_begin_subscription_login(ProviderId::Codex)
            }
            trogonai_harness_auth::Choice::Action(trogonai_harness_auth::AcquisitionAction::GrokLogin) => {
                self.native_begin_subscription_login(ProviderId::Grok)
            }
            _ => self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Neutral,
                "That sign-in is not available in this session yet.",
            ),
        }
    }

    fn start_pending_login(
        &self,
        label: &str,
        pending: std::io::Result<native_auth_picker::PendingLogin>,
    ) -> Result<(), String> {
        match pending {
            Ok(pending) => {
                {
                    let mut state = self
                        .auth_picker
                        .lock()
                        .map_err(|_| "auth picker lock poisoned".to_owned())?;
                    state
                        .picker
                        .open_sign_in_starting(label, trogonai_harness_auth::PickerParent::Elsewhere);
                    state.login = Some(pending);
                }
                self.request_usage_render();
                Ok(())
            }
            Err(error) => self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Error,
                &format!("Could not start sign-in: {error}"),
            ),
        }
    }

    fn native_begin_subscription_login(&self, provider: ProviderId) -> Result<(), String> {
        let label = subscription_label(provider);
        let busy = {
            let worker = self
                .worker
                .lock()
                .map_err(|_| "worker runtime lock poisoned".to_owned())?;
            trogonai_harness_auth::auth_transition::decide_provider_switch(
                trogonai_harness_auth::auth_transition::ProviderSwitchFacts {
                    current: provider,
                    target: provider,
                    target_credential_ready: false,
                    intent: trogonai_harness_auth::auth_transition::ProviderSwitchIntent::PostOauth,
                    stream_active: worker.is_processing(),
                    queued_prompts: worker.queued_prompt_count(),
                },
            ) == trogonai_harness_auth::auth_transition::ProviderSwitchDecision::Busy
        };
        if busy {
            return self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Warning,
                &format!("{label} sign-in is unavailable until active and queued work finishes."),
            );
        }
        let Some(home) = self.auth_home.clone() else {
            return self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Warning,
                "Sign-in is unavailable: this session has no profile credential store.",
            );
        };
        let open_browser = self.environment.var("TROGONAI_AGENT_NO_OPEN_BROWSER").is_none();
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let entropy = Arc::clone(&self.entropy);
        let environment = Arc::clone(&self.environment);
        let transport = Arc::clone(&self.auth_transport);
        let loopback = Arc::clone(&self.auth_loopback);
        let url_opener = Arc::clone(&self.url_opener);
        let pending = native_auth_picker::PendingLogin::spawn(provider, move |cancel, events| {
            let sessions = SessionStore::new(home, Arc::clone(&clock), timer);
            let opener = native_auth_picker::AnnouncingOpener::new(url_opener, open_browser, events.clone());
            let outcome = if provider == ProviderId::Codex {
                futures_executor::block_on(subscription_login::login_chatgpt(
                    &sessions,
                    transport.as_ref(),
                    environment.as_ref(),
                    clock.as_ref(),
                    entropy.as_ref(),
                    loopback.as_ref(),
                    &opener,
                    cancel,
                ))
            } else {
                futures_executor::block_on(subscription_login::login_grok(
                    &sessions,
                    transport.as_ref(),
                    environment.as_ref(),
                    clock.as_ref(),
                    entropy.as_ref(),
                    loopback.as_ref(),
                    &opener,
                    cancel,
                ))
            };
            let _ = events.send(native_auth_picker::LoginEvent::Finished(
                native_auth_picker::LoginEnd::Subscription(outcome),
            ));
        });
        self.start_pending_login(label, pending)
    }

    fn native_begin_gateway_sign_in(&self) -> Result<(), String> {
        let Some(home) = self.auth_home.clone() else {
            return self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Warning,
                "Sign-in is unavailable: this session has no profile credential store.",
            );
        };
        let offer_browser = trogonai_harness_auth::browser_open_is_offered(
            self.environment.var("TROGONAI_AGENT_NO_OPEN_BROWSER").is_some(),
            true,
            true,
        );
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let environment = Arc::clone(&self.environment);
        let opener = Arc::clone(&self.url_opener);
        let transport = Arc::clone(&self.auth_transport);
        let pending = native_auth_picker::PendingLogin::spawn(ProviderId::Gateway, move |cancel, events| {
            let finish = |result| {
                let _ = events.send(LoginEvent::Finished(LoginEnd::Gateway(result)));
            };
            let sessions = SessionStore::new(home, Arc::clone(&clock), Arc::clone(&timer));
            let sign_in = SignIn::new(&sessions, transport.as_ref(), environment.as_ref(), clock.as_ref());
            let prepared = match futures_executor::block_on(sign_in.prepare()) {
                Ok(prepared) => prepared,
                Err(error) => return finish(Err(GatewayFailure::Prepare(error))),
            };
            if cancel.is_cancelled() {
                return finish(Err(GatewayFailure::Sign(trogonai_harness_auth::SignInError::Cancelled)));
            }
            let _ = events.send(LoginEvent::Prepared(prepared.clone()));
            let mut prompt = BrowserPrompt::new(prepared.display_url(), offer_browser);
            let browser = ImmediateOpenBrowser;
            let seams = PollSeams {
                clock: clock.as_ref(),
                timer: timer.as_ref(),
                cancel,
                browser: &browser,
                opener: opener.as_ref(),
            };
            finish(
                futures_executor::block_on(sign_in.run(&prepared, &mut prompt, &seams))
                    .map(|_| ())
                    .map_err(GatewayFailure::Sign),
            );
        });
        self.start_pending_login("Vercel", pending)
    }

    fn poll_native_mcp_reload(&self) -> Result<(), String> {
        let completion = self
            .mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .poll(&self.mcp, self.mcp_seams.as_ref())?;
        if let Some(completion) = completion {
            let report = completion.report;
            let completion = native_reload_completion(completion);
            let notice = match completion {
                trogonai_harness_core::app::McpReloadCompletion::Published(_) if report => {
                    let summary =
                        <Self as trogonai_harness_core::app::AppRuntimeComposition>::summarize_mcp_servers(self)?;
                    Some(mcp_reload_notice(Ok(Some(&summary))))
                }
                trogonai_harness_core::app::McpReloadCompletion::PublishedWithFailure { error, .. } => {
                    if report {
                        Some(SemanticNotice::new(
                            "mcp",
                            trogonai_harness_types::NoticeTone::Warning,
                            error,
                        ))
                    } else {
                        self.mcp_menu_view
                            .lock()
                            .map_err(|_| "MCP menu view lock poisoned".to_owned())?
                            .fail(native_mcp_menu::MenuEffectFailure::Server(error));
                        self.request_mcp_menu_render();
                        None
                    }
                }
                _ => None,
            };
            if let Some(notice) = notice {
                <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
            }
        }
        Ok(())
    }

    fn poll_native_mcp_sign_in(&self) -> Result<(), String> {
        enum Update {
            Keep,
            Set(Option<native_mcp_authentication::SignInSnapshot>),
        }
        let (notices, update) = {
            let pending = self
                .mcp_authentication_pending
                .lock()
                .map_err(|_| "MCP authentication state lock poisoned".to_owned())?;
            match pending.as_ref() {
                None => (Vec::new(), Update::Set(None)),
                Some(pending) => {
                    let guard = self.mcp.lock().map_err(|_| "MCP runtime lock poisoned".to_owned())?;
                    match guard.as_ref() {
                        None if pending.can_announce() => (Vec::new(), Update::Keep),
                        None => (Vec::new(), Update::Set(None)),
                        Some(runtime) => {
                            let snapshot = pending.presentation(runtime);
                            let urls = pending.take_announcements();
                            let notices = if snapshot.is_some() {
                                urls.into_iter()
                                    .map(|url| native_mcp_sign_in_notice(pending.server_name(), &url))
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            (notices, Update::Set(snapshot))
                        }
                    }
                }
            }
        };
        if let Update::Set(snapshot) = update {
            let changed = self
                .mcp_menu_view
                .lock()
                .map_err(|_| "MCP menu view lock poisoned".to_owned())?
                .set_sign_in(snapshot);
            if changed {
                self.request_mcp_menu_render();
            }
        }
        for notice in notices {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        Ok(())
    }

    fn poll_native_login(&self) {
        let mut notices = Vec::new();
        let mut refresh_inventory = false;
        let mut changed = false;
        {
            let Ok(mut state) = self.auth_picker.lock() else {
                return;
            };
            if let Some(outcome) = state.inventory.as_ref().and_then(|pending| pending.take()) {
                state.inventory = None;
                changed = true;
                match outcome {
                    Ok(inventory) => state.auth.apply_source_inventory(inventory),
                    Err(error) => notices.push(SemanticNotice::new(
                        "auth",
                        trogonai_harness_types::NoticeTone::Warning,
                        format!("Could not check which credentials are available: {error}"),
                    )),
                }
            }
            if let Some((provider, cancelled, events)) = state
                .login
                .as_ref()
                .map(|pending| (pending.provider, pending.was_cancelled(), pending.drain()))
            {
                let label = subscription_label(provider);
                changed |= !events.is_empty();
                let mut ended = None;
                for event in events {
                    match event {
                        LoginEvent::Prepared(prepared) => {
                            state.picker.attach_prepared_sign_in(prepared);
                        }
                        LoginEvent::Announced(url) => {
                            state.picker.show_browser_sign_in(label, &url);
                            notices.push(SemanticNotice::new(
                                "auth",
                                trogonai_harness_types::NoticeTone::Neutral,
                                format!(
                                    "If the browser does not open, {}.",
                                    trogonai_harness_text::terminal_link::browser_action(
                                        &url,
                                        &format!("Authorize with {label}"),
                                        usize::MAX,
                                    )
                                ),
                            ));
                        }
                        LoginEvent::Finished(end) => ended = Some(end),
                    }
                }
                if let Some(end) = ended {
                    state.login = None;
                    if state.picker.sign_in_entry_active() {
                        state.picker.back();
                    }
                    if !cancelled {
                        let notice = match end {
                            LoginEnd::Gateway(Ok(())) => Some(SemanticNotice::new(
                                "auth",
                                trogonai_harness_types::NoticeTone::Neutral,
                                "Signed in to Vercel.",
                            )),
                            LoginEnd::Gateway(Err(GatewayFailure::Prepare(error))) => {
                                Some(trogonai_harness_agent::app_auth_runtime::login_error_notice(&error))
                            }
                            LoginEnd::Gateway(Err(GatewayFailure::Sign(
                                trogonai_harness_auth::SignInError::Cancelled,
                            ))) => None,
                            LoginEnd::Gateway(Err(GatewayFailure::Sign(error))) => {
                                Some(trogonai_harness_agent::app_auth_runtime::sign_in_failure_notice(&error))
                            }
                            LoginEnd::Subscription(outcome) => Some(subscription_login_notice(provider, outcome)),
                        };
                        refresh_inventory = notice
                            .as_ref()
                            .is_some_and(|notice| notice.tone == trogonai_harness_types::NoticeTone::Neutral);
                        notices.extend(notice);
                    }
                }
            }
        }
        for notice in notices {
            let _ =
                <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true);
        }
        if refresh_inventory {
            self.start_inventory_refresh();
        }
        if changed {
            self.request_usage_render();
        }
    }

    async fn open_native_sign_in_browser(&self) {
        let url = self
            .auth_picker
            .lock()
            .ok()
            .and_then(|state| state.picker.sign_in_browser_url().map(str::to_owned));
        if let Some(url) = url {
            let _ = self.url_opener.open(&url).await;
        }
    }

    async fn native_gateway_logout(&self) -> Result<(), String> {
        let Some(home) = self.auth_home.clone() else {
            return self.write_auth_notice(
                trogonai_harness_types::NoticeTone::Neutral,
                "No trogonai-agent login session found.",
            );
        };
        let sessions = SessionStore::new(home, Arc::clone(&self.clock_handle), Arc::clone(&self.timer));
        let transport = HostOAuthTransport::new(NativeHttpTransport::new(), Arc::clone(&self.timer));
        let cancel = CancelToken::new();
        let result = logout(&sessions, &transport, &cancel)
            .await
            .map_err(|error| error.to_string())?;
        let body = if result.session_deleted {
            "Signed out of trogonai."
        } else {
            "No trogonai-agent login session found."
        };
        self.write_auth_notice(trogonai_harness_types::NoticeTone::Neutral, body)
    }

    fn write_auth_notice(&self, tone: trogonai_harness_types::NoticeTone, body: &str) -> Result<(), String> {
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
            self,
            SemanticNotice::new("auth", tone, body),
            true,
        )
    }

    fn persist_last_shutdown_report(&self, stages: &[ShutdownStage]) {
        let Some(home) = self.auth_home.clone() else {
            return;
        };
        let recorded_at_ms = i64::try_from(
            self.clock
                .now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        let total_ms = stages.last().map_or(0, |stage| stage.total_ms);
        let contents = trace_report::encode_last_shutdown_report(recorded_at_ms, total_ms, stages);
        if let Err(error) = block_on(crate::shutdown_report::ShutdownReportStore::new(home).record(&contents)) {
            trace_log!(
                *self.tracer,
                "shutdown",
                "event=last_shutdown_report_write_failed err={error}"
            );
        }
    }

    fn spawn_session_catalog_request(&self, request: SessionPageRequest) -> Option<SessionCatalogWarmupTask> {
        let generation = request.generation();
        let store = self.session_store.clone();
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let entropy = Arc::clone(&self.entropy);
        let cancel = self.cancel.clone();
        let tracer = Arc::clone(&self.tracer);
        let handle = std::thread::Builder::new()
            .name("trogonai-session-catalog".to_owned())
            .spawn(move || {
                let host = SessionHost {
                    clock: &clock,
                    timer: timer.as_ref(),
                    entropy: entropy.as_ref(),
                    cancel: &cancel,
                    tracer: &tracer,
                };
                block_on(list_resumable_page_for_scope(&store, &request, &host))
            })
            .ok()?;
        Some(SessionCatalogWarmupTask { generation, handle })
    }

    fn launch_session_catalog_request(&self, request: SessionPageRequest) {
        let generation = request.generation();
        if let Some(task) = self.spawn_session_catalog_request(request) {
            *self
                .session_catalog_warmup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
            return;
        }

        let mut persistence = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut failed_generation = Some(generation);
        while let Some(generation) = failed_generation {
            persistence.session_picker_mut().fail(generation);
            failed_generation = persistence
                .session_picker_mut()
                .take_page_request()
                .map(|pending| pending.generation());
        }
    }

    fn discard_interrupted_hint(&self) {
        let pending = self
            .interrupted_hint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(pending) = pending {
            pending.cancel();
        }
    }

    fn start_interrupted_hint(&self) {
        let captured = self
            .interrupted_hint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(InterruptedHint::Captured { prior, fresh_session }) = captured else {
            return;
        };
        let store = self.session_store.clone();
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let entropy = Arc::clone(&self.entropy);
        let tracer = Arc::clone(&self.tracer);
        let cancel = CancelToken::new();
        let task_cancel = cancel.clone();
        let id = prior.session_id.clone();
        let task = BackgroundTask::spawn(move || {
            block_on(async {
                let host = SessionHost {
                    clock: &clock,
                    timer: timer.as_ref(),
                    entropy: entropy.as_ref(),
                    cancel: &task_cancel,
                    tracer: &tracer,
                };
                bounded_interrupted_observation(
                    store.observe_interrupted_session(&id, &host),
                    timer.as_ref(),
                    &task_cancel,
                )
                .await
            })
        });
        *self
            .interrupted_hint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(InterruptedHint::Running {
            prior,
            fresh_session,
            cancel,
            task,
        });
    }

    fn poll_interrupted_hint(&self) -> Result<(), String> {
        let pending = {
            let mut slot = self
                .interrupted_hint
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !matches!(slot.as_ref(), Some(InterruptedHint::Running { task, .. }) if task.is_ready()) {
                return Ok(());
            }
            slot.take()
        };
        let Some(InterruptedHint::Running {
            prior,
            fresh_session,
            task,
            ..
        }) = pending
        else {
            return Ok(());
        };
        let result = task.join();
        self.record_lifecycle("interrupted_hint_observed");
        let current = self.live_session_id();
        if current.as_ref() == Some(&fresh_session)
            && result == trogonai_harness_session::interrupted_observation::InterruptedObservation::Interrupted
        {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                SemanticNotice::new(
                    "session",
                    trogonai_harness_types::NoticeTone::Information,
                    format!(
                        "Interrupted turn. Resume: trogonai-agent resume --id {}",
                        prior.session_id
                    ),
                ),
                true,
            )?;
        }
        Ok(())
    }

    fn start_session_catalog_warmup(&self) {
        if self
            .session_catalog_warmup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            return;
        }
        let Some(sessions) = self.session_store.root().sessions() else {
            return;
        };
        if !block_on(trogonai_harness_session::catalog_cache::catalog_file_exists(sessions)) {
            return;
        }
        let Ok(size) = self.window.size(TerminalStream::StandardOutput) else {
            return;
        };
        let turn_active_id = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|writable| writable.active_id().clone());
        let request = {
            let mut persistence = self
                .session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if persistence.session_picker().picker().is_active() {
                return;
            }
            let active_id = persistence.active_session_id().cloned().or(turn_active_id);
            persistence
                .session_picker_mut()
                .prime(active_id.as_ref(), size.rows(), self.clock.elapsed());
            persistence.session_picker_mut().take_page_request()
        };
        let Some(request) = request else {
            return;
        };
        self.launch_session_catalog_request(request);
    }

    /// Returns an owned snapshot of the current startup state.
    ///
    /// `startup` is behind a mutex so a background credential resolution can
    /// swap it in after the first frame has already rendered; callers take a
    /// cheap `Arc` clone rather than holding the lock across their own logic.
    /// Puts the run back on the provider and model a resumed session records.
    ///
    /// The run stays where it is when the session records no provider, when
    /// [`provider_to_resume`](trogonai_harness_agent::configured_route::provider_to_resume)
    /// says so, when no credential for the recorded provider is found, or
    /// while work is under way that was routed through the present one. A
    /// session that cannot go back still opens.
    ///
    /// The model is restored only on the provider it was recorded beside: it
    /// names nothing on another one.
    async fn restore_saved_route(
        &self,
        preferences: &trogonai_harness_session::DurableSessionPreferences,
    ) -> Result<(), String> {
        let Some(recorded) = preferences.provider.as_deref().copied() else {
            return Ok(());
        };
        let Some(startup) = self.startup() else {
            return Ok(());
        };
        {
            let worker = self
                .worker
                .lock()
                .map_err(|_| "worker runtime lock poisoned".to_owned())?;
            if worker.is_processing() || worker.queued_prompt_count() > 0 {
                return Ok(());
            }
        }
        let named_for_run = self
            .launch
            .lock()
            .map_err(|_| "launch lock poisoned".to_owned())?
            .provider_named
            || trogonai_harness_config::settings::provider_env_override(self.environment.as_ref()).is_some();
        let mut updated = StartupState::clone(&startup);
        if let Some(target) = trogonai_harness_agent::configured_route::provider_to_resume(
            Some(recorded),
            startup.active_provider,
            named_for_run,
            &startup.configured_providers,
        ) {
            let Some(home) = self.auth_home.clone() else {
                return Ok(());
            };
            let sessions = SessionStore::new(home, Arc::clone(&self.clock_handle), Arc::clone(&self.timer));
            let resolver = CredentialResolver::new(
                &sessions,
                self.auth_secrets.as_ref(),
                self.auth_transport.as_ref(),
                self.environment.as_ref(),
                self.clock_handle.as_ref(),
            )
            .with_configured_providers(&startup.configured_providers);
            let resolution = resolver
                .resolve_for_provider(
                    trogonai_harness_auth::credentials::LoadMode::RefreshIfNeeded,
                    target,
                    None,
                    &self.cancel,
                )
                .await;
            let Some(credential) = resolution.credential else {
                return Ok(());
            };
            updated.active_provider = target;
            updated.credential = Some(credential);
        }
        if updated.active_provider != recorded {
            return Ok(());
        }
        // A model named for this run outranks the one the session records.
        if startup.model_source != trogonai_harness_config::layers::ConfigSource::ProcessOverride {
            updated.selected_model = preferences.model.as_str().to_owned();
        }
        let model = ModelId::new(updated.selected_model.as_str()).map_err(|error| error.to_string())?;
        self.provider_selection
            .lock()
            .map_err(|_| "provider selection lock poisoned".to_owned())?
            .adopt_owned(updated.active_provider, updated.selected_model.clone());
        if let Ok(settings_model) = SettingsModel::new(&updated.selected_model) {
            self.session_commands
                .lock()
                .map_err(|_| "session command state lock poisoned".to_owned())?
                .model = settings_model;
        }
        *self.startup.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(updated));
        self.worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned".to_owned())?
            .sync_queued_prompt_model(&model);
        Ok(())
    }

    fn startup(&self) -> Option<Arc<StartupState>> {
        self.startup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Builds the automatic permission reviewer from the live startup state.
    ///
    /// Built fresh on each admission check rather than cached once at
    /// bootstrap: `automatic_reviewer_for` is a cheap, synchronous
    /// constructor, so rebuilding it here means a credential that resolves
    /// after the first frame is reviewed with for the rest of the session,
    /// instead of this reviewer permanently treating it as absent.
    fn automatic_reviewer(&self) -> Option<Box<dyn trogonai_harness_permissions::AutomaticReviewer>> {
        let startup = self.startup()?;
        trogonai_harness_agent::permission_review::automatic_reviewer_for(
            trogonai_harness_agent::permission_review::AutomaticReviewProvider::bound(
                startup.active_provider,
                &startup.configured_providers,
            ),
            startup.credential.as_ref(),
            NativeHttpTransport::with_pool(Arc::clone(&self.gateway_pool)),
            &self.review_endpoint,
            &startup.review_backend,
            Arc::clone(&self.tracer),
            trogonai_harness_permissions::auto_review::ReviewTiming::new(
                Arc::clone(&self.clock_handle),
                Arc::clone(&self.timer),
            ),
        )
    }

    /// Installs a finished skill discovery, or leaves it running for a later
    /// tick.
    ///
    /// Called from the render tick loop instead of joining right after
    /// bootstrap: the background discovery thread keeps running concurrently
    /// with the rest of startup, and this lets a slow walk finish after the
    /// first frame has already drawn, without blocking it.
    fn poll_pending_skills(&self) {
        let pending = self
            .pending_skills
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(pending) = pending else {
            return;
        };
        let mut poller =
            native_bootstrap::NativeBootstrapApplication::for_pending_skills_poll(self, env!("CARGO_PKG_VERSION"));
        match pending.poll(&mut poller) {
            Ok(still_pending) => {
                *self
                    .pending_skills
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = still_pending;
            }
            Err(error) => {
                self.record_lifecycle("pending_skills_poll_failed");
                let _ = error;
            }
        }
    }

    /// Whether the stored-credential read spawned by `run_native_interactive`
    /// is still running.
    ///
    /// `bootstrap_inner` calls [`BootstrapApplication::auth_needs_onboarding`]
    /// and [`BootstrapApplication::stored_key_unavailable`] synchronously
    /// before the first frame, before this resolution can have finished: both
    /// read this first and answer `false` while it is still pending, so a
    /// credential that exists but has not loaded yet never looks like a
    /// missing one. [`Self::poll_pending_credential`] makes the real
    /// onboarding/notice decision once the resolution settles.
    fn credential_resolution_pending(&self) -> bool {
        self.pending_credential
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Whether a prompt, or a resumed session's interrupted response, has to wait
    /// for the stored-credential read: it is still running and no sign-in has
    /// supplied a credential meanwhile.
    fn awaiting_prompt_credential(&self) -> bool {
        self.credential_resolution_pending() && self.startup().is_none_or(|startup| startup.credential.is_none())
    }

    /// Installs a finished stored-credential resolution, or leaves it
    /// running for a later tick.
    ///
    /// Mirrors [`Self::poll_pending_skills`]: the background read keeps
    /// running concurrently with the rest of startup instead of being joined
    /// right after bootstrap, so a slow `SecretStore` never blocks the first
    /// frame.
    fn poll_pending_credential(&self) {
        let pending = self
            .pending_credential
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(pending) = pending else {
            return;
        };
        let recovery_waits = pending.recovery_waits;
        let mut poller =
            native_bootstrap::NativeBootstrapApplication::for_pending_skills_poll(self, env!("CARGO_PKG_VERSION"));
        match pending.poll(&mut poller) {
            Ok(still_pending) => {
                *self
                    .pending_credential
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = still_pending;
            }
            Err(error) => {
                self.record_lifecycle("pending_credential_poll_failed");
                let _ = error;
            }
        }
        if recovery_waits && !self.awaiting_prompt_credential() {
            self.set_recovery_waits(false);
            // Read again rather than kept: the user may have switched sessions meanwhile.
            if let Some(state) = self.with_live_session(|writable| writable.state().clone()) {
                self.continue_paused_recovery(&state);
            }
        }
    }

    fn set_recovery_waits(&self, waits: bool) {
        if let Some(pending) = self
            .pending_credential
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            pending.recovery_waits = waits;
        }
    }

    fn poll_model_catalog(&self) {
        let picker_updated = self
            .model_cache
            .try_lock()
            .is_ok_and(|mut cache| cache.poll_load_transition() && cache.menu.active);
        if picker_updated && let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn poll_session_catalog_warmup(&self) {
        let completed = {
            let mut warmup = self
                .session_catalog_warmup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(completed) = warmup.take_if(|task| task.handle.is_finished()) else {
                return;
            };
            completed
        };
        let result = completed.handle.join();
        let (picker_open, next) = {
            let mut persistence = self
                .session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match result {
                Ok(Ok(page)) => {
                    let rows = self.terminal_rows();
                    let picker = persistence.session_picker_mut();
                    picker.complete(completed.generation, &page, self.clock.elapsed(), rows);
                    sync_session_picker_to_painted_rows(picker, rows);
                }
                Ok(Err(_)) | Err(_) => {
                    persistence.session_picker_mut().fail(completed.generation);
                }
            }
            (
                persistence.session_picker().picker().is_active(),
                persistence.session_picker_mut().take_page_request(),
            )
        };
        if picker_open && let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
        if let Some(request) = next {
            self.launch_session_catalog_request(request);
        }
    }

    /// Reads the active provider's plan limits in the background after a
    /// turn, so a window filling up is warned about before a turn is refused.
    fn watch_plan_after_turn(&self) {
        let Some(dashboard) = self.usage_dashboard.as_ref() else {
            return;
        };
        let plan = self
            .startup()
            .and_then(|startup| trogonai_harness_cli::surface::support::plan_usage_for(&startup));
        if dashboard.watch_plan_after_turn(plan) {
            self.record_lifecycle("watch_plan_after_turn");
        }
    }

    /// Keeps the plan-limit status-line segment in step with the setting and
    /// the last read, redrawing the footer when its words change, as they do
    /// when a read lands or the reset countdown turns a minute.
    fn refresh_plan_status(&self) -> Result<(), String> {
        let shown = self
            .settings_catalog
            .lock()
            .map_err(|_| "settings catalog lock poisoned")?
            .statusline_plan;
        let now = UnixMillis::from_system_time(self.clock.now())
            .unwrap_or(UnixMillis::new(0))
            .as_millis();
        let status = shown
            .then(|| self.usage_dashboard.as_ref()?.latest_plan_limits())
            .flatten()
            .and_then(|limits| trogonai_harness_usage::opencode::status_segment(&limits, now));
        let mut frame = self.frame.lock().map_err(|_| "native frame state lock poisoned")?;
        if frame.plan_status == status {
            return Ok(());
        }
        frame.plan_status = status;
        drop(frame);
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned")?
            .render_requests
            .request(Reason::Footer);
        Ok(())
    }

    /// Shows a warning for each plan window a finished background read found
    /// nearly used or used up.
    fn write_plan_warnings(&self) -> Result<(), String> {
        let Some(dashboard) = self.usage_dashboard.as_ref() else {
            return Ok(());
        };
        let warnings = dashboard.take_plan_warnings();
        if warnings.is_empty() {
            return Ok(());
        }
        let now = UnixMillis::from_system_time(self.clock.now())
            .unwrap_or(UnixMillis::new(0))
            .as_millis();
        for warning in warnings {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                SemanticNotice::new(
                    "usage",
                    trogonai_harness_types::NoticeTone::Warning,
                    warning.describe(now),
                ),
                true,
            )?;
        }
        self.record_lifecycle("write_plan_warnings");
        Ok(())
    }

    /// Runs on every pass of the loop while `/usage` is open: starts the
    /// periodic refresh when due, and redraws when the dashboard changed or
    /// the minute turned, so "updated 2m ago" and today stay true.
    fn poll_usage_dashboard(&self) {
        let Some(dashboard) = self.usage_dashboard.as_ref() else {
            return;
        };
        let Ok(menu) = self.usage_menu.lock() else {
            return;
        };
        if !menu.active {
            return;
        }
        dashboard.tick();
        let changed = dashboard.generation() != menu.generation;
        let shown_minute = menu.snapshot.as_ref().map_or(0, |snapshot| usage_minute(snapshot.now));
        drop(menu);
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        if !changed && usage_minute(now) == shown_minute {
            return;
        }
        self.install_usage_snapshot();
        self.record_lifecycle("poll_usage_dashboard");
    }

    /// Shows the dashboard's current numbers, reading its generation first so
    /// a fetch finishing in between still triggers a redraw.
    fn install_usage_snapshot(&self) {
        let Some(dashboard) = self.usage_dashboard.as_ref() else {
            return;
        };
        let generation = dashboard.generation();
        let snapshot = dashboard.snapshot();
        if let Ok(mut menu) = self.usage_menu.lock() {
            if menu.active {
                menu.replace(snapshot, generation);
            } else {
                menu.open(snapshot, generation);
            }
        }
        self.request_usage_render();
    }

    fn request_usage_render(&self) {
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn terminal_layout(&self) -> Option<Layout> {
        self.transcript.lock().ok().map(|transcript| transcript.layout)
    }

    fn restore_composer_if_empty(&self, prompt: &str) {
        let mut frame = self.frame.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !frame.composer.is_empty() {
            return;
        }
        frame.composer = prompt.to_owned();
        frame.composer_cursor = frame.composer.len();
        frame.composer_selection = None;
        drop(frame);
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn mcp_health_snapshot(&self) -> trogonai_harness_mcp::health::Snapshot {
        let captured_at_ms = UnixMillis::from_system_time(self.clock.now())
            .and_then(|at| u64::try_from(at.as_millis()).ok())
            .unwrap_or(0);
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        runtime
            .as_ref()
            .map_or_else(trogonai_harness_mcp::health::Snapshot::default, |runtime| {
                native_mcp_health_snapshot(runtime, captured_at_ms)
            })
    }

    fn repaint_mcp_menu_on_health_change(&self) -> Result<(), String> {
        let active = self
            .mcp_menu
            .lock()
            .map_err(|_| "mcp menu lock poisoned".to_owned())?
            .active;
        if !active {
            return Ok(());
        }
        let current = self.mcp_health_snapshot();
        let unchanged = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?
            .mcp_menu_health
            .as_ref()
            .is_some_and(|painted| trogonai_harness_mcp::health::same_state(painted, &current));
        if !unchanged {
            self.transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?
                .render_requests
                .request(Reason::Footer);
        }
        Ok(())
    }

    /// How many rows the section the MCP menu is on shows right now.
    fn mcp_menu_item_count(&self) -> usize {
        let health = self.mcp_health_snapshot();
        let Ok(menu) = self.mcp_menu.lock() else {
            return 0;
        };
        let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*menu);
        drop(menu);
        self.mcp_menu_view.lock().map_or(0, |view| {
            view.with_projection(state, &health, |projection| projection.item_count())
        })
    }

    /// Runs one catalog or preview load the MCP menu asked for and tells the menu how it ended.
    async fn run_mcp_menu_effect(&self, effect: trogonai_harness_mcp::menu_state::Effect) {
        let (request, loads_preview) = match effect {
            menu_state::Effect::LoadCatalog(request) => (request, false),
            menu_state::Effect::LoadPreview(request) => (request, true),
            menu_state::Effect::CompleteArgument(_) | menu_state::Effect::Action(_) | menu_state::Effect::Cancel(_) => {
                debug_assert!(false, "the MCP menu never asks the host for {effect:?}");
                return;
            }
        };
        if let Ok(mut view) = self.mcp_menu_view.lock() {
            view.begin_effect();
        }
        let outcome = if loads_preview {
            self.load_mcp_menu_preview(request).await
        } else {
            self.load_mcp_menu_catalog(request).await
        };
        let event = match outcome {
            Ok(()) if loads_preview => menu_state::Event::PreviewLoaded(request.generation),
            Ok(()) => menu_state::Event::CatalogLoaded {
                generation: request.generation,
                item_count: self.mcp_menu_item_count(),
            },
            Err(failure) => {
                if let Ok(mut view) = self.mcp_menu_view.lock() {
                    view.fail(failure);
                }
                menu_state::Event::EffectFailed(request.generation)
            }
        };
        if let Ok(mut menu) = self.mcp_menu.lock() {
            let _ = trogonai_harness_mcp::menu_state::apply(&mut menu, event);
        }
    }

    async fn run_confirmed_mcp_menu_action(&self, request: trogonai_harness_mcp::menu_state::ActionRequest) {
        let (target, approval, authority) = self.mcp_menu_view.lock().map_or((None, None, None), |mut view| {
            view.begin_effect();
            (
                view.confirmation_target.take(),
                view.confirmation_approval.take(),
                view.confirmation_authority.take(),
            )
        });
        let outcome = self
            .perform_confirmed_mcp_menu_action(request.action, target, approval, authority)
            .await;
        let event = match outcome {
            Ok(()) => menu_state::Event::CatalogLoaded {
                generation: request.generation,
                item_count: self.mcp_menu_item_count(),
            },
            Err(failure) => {
                if let Ok(mut view) = self.mcp_menu_view.lock() {
                    view.fail(failure);
                }
                menu_state::Event::EffectFailed(request.generation)
            }
        };
        if let Ok(mut menu) = self.mcp_menu.lock() {
            let _ = trogonai_harness_mcp::menu_state::apply(&mut menu, event);
            if matches!(event, menu_state::Event::EffectFailed(_)) {
                let _ = trogonai_harness_mcp::menu_state::apply(&mut menu, menu_state::Event::Back);
            }
            if request.action == trogonai_harness_mcp::menu_state::Action::Authenticate && menu.active {
                menu.screen = trogonai_harness_mcp::menu_state::Screen::Details;
                menu.window_start = 0;
            }
        }
    }

    async fn perform_confirmed_mcp_menu_action(
        &self,
        action: trogonai_harness_mcp::menu_state::Action,
        target: Option<trogonai_harness_mcp::health::ServerSnapshot>,
        approval: Option<trogonai_harness_mcp::project_config::ProjectMcpApprovalSnapshot>,
        authority: Option<trogonai_harness_mcp::server_runtime::server::ServerAuthority>,
    ) -> Result<(), native_mcp_menu::MenuEffectFailure> {
        if action != menu_state::Action::TrustApproveAll {
            let target = target.as_ref().ok_or(MenuEffectFailure::ServerNotFound)?;
            let health = self.mcp_health_snapshot();
            let current = health
                .servers
                .iter()
                .find(|server| server.configured_name == target.configured_name && server.source == target.source)
                .ok_or(MenuEffectFailure::ServerNotFound)?;
            if !trogonai_harness_mcp::menu_state::server_action_available(action, current) {
                return Err(MenuEffectFailure::AccessDenied);
            }
        }
        if action == menu_state::Action::Authenticate {
            let target = target.as_ref().ok_or(MenuEffectFailure::ServerNotFound)?;
            let authority = authority.ok_or(MenuEffectFailure::AccessDenied)?;
            let authentication = NativeMcpAuthentication {
                runtime: self,
                expected_authority: Some(authority),
            };
            authentication
                .authenticate_server(&target.configured_name)
                .await
                .map_err(|error| MenuEffectFailure::Server(error.to_string()))?;
            return Ok(());
        }
        let mut indeterminate = false;
        let mutation = match action {
            menu_state::Action::Remove => {
                let target = target.as_ref().ok_or(MenuEffectFailure::ServerNotFound)?;
                let selected = trogonai_harness_host::selected_profile(self.environment.as_ref())
                    .ok()
                    .flatten()
                    .ok_or(MenuEffectFailure::RuntimeUnavailable)?;
                trogonai_harness_cli::surface::mcp_dispatch::remove_profile_server_at_path(
                    self.files.as_ref(),
                    &selected.mcp_config(),
                    &target.configured_name,
                )
                .await
                .map_err(|error| MenuEffectFailure::Server(store_error_name(error)))
                .and_then(|result| {
                    if result.removed {
                        Ok(())
                    } else {
                        Err(MenuEffectFailure::Server("McpProfileServerNotFound".to_owned()))
                    }
                })
            }
            menu_state::Action::TrustReject | menu_state::Action::TrustApproveAll => {
                let project_action = if action == menu_state::Action::TrustApproveAll {
                    trogonai_harness_mcp::project_config::ProjectMcpAction::ApproveAll(
                        approval.ok_or(MenuEffectFailure::AccessDenied)?,
                    )
                } else {
                    trogonai_harness_mcp::project_config::ProjectMcpAction::Reject(
                        target
                            .as_ref()
                            .ok_or(MenuEffectFailure::ServerNotFound)?
                            .configured_name
                            .clone(),
                    )
                };
                let store = self.settings_store.ok_or(MenuEffectFailure::RuntimeUnavailable)?;
                let mutation = ProjectMcpMutation::new(
                    DurablePath::new(&self.workspace_root)
                        .map_err(|error| MenuEffectFailure::Server(error.to_string()))?,
                    project_action,
                )
                .map_err(|error| MenuEffectFailure::Server(error.to_string()))?;
                match store.lock().await.attempt_project_mcp_mutation(mutation).await {
                    CommitAttempt::Answered(_) => Ok(()),
                    CommitAttempt::Failed(failure) => {
                        indeterminate = failure.error == trogonai_harness_config::StoreError::CommitIndeterminate;
                        Err(MenuEffectFailure::Server(failure.error.name().to_owned()))
                    }
                }
            }
            _ => return Err(MenuEffectFailure::AccessDenied),
        };
        if (mutation.is_ok() || indeterminate)
            && matches!(action, menu_state::Action::Remove | menu_state::Action::TrustReject)
        {
            let target = target.as_ref().ok_or(MenuEffectFailure::ServerNotFound)?;
            let candidate = self
                .mcp_seams
                .without_server(&self.mcp, &target.configured_name, target.source);
            self.queue_mcp_reload(candidate, false)
                .map_err(MenuEffectFailure::Server)?;
        }
        mutation?;
        trogonai_harness_core::app::AppRuntimeComposition::begin_mcp_reload(self)
            .await
            .map_err(MenuEffectFailure::Server)?;
        self.mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(&self.mcp, false);
        match trogonai_harness_core::app::AppRuntimeComposition::take_mcp_reload_completion(self)
            .map_err(MenuEffectFailure::Server)?
        {
            Some(trogonai_harness_core::app::McpReloadCompletion::RetainedRequiredFailure(error))
            | Some(trogonai_harness_core::app::McpReloadCompletion::PublishedWithFailure { error, .. }) => {
                Err(MenuEffectFailure::Server(error))
            }
            _ => Ok(()),
        }
    }

    async fn load_mcp_menu_catalog(
        &self,
        request: trogonai_harness_mcp::menu_state::Request,
    ) -> Result<(), native_mcp_menu::MenuEffectFailure> {
        let ask = match request.section {
            menu_state::Section::Servers => return Err(MenuEffectFailure::ServerNotFound),
            menu_state::Section::Tools => {
                let rules = self
                    .permission_rules
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let tools = self
                    .mcp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .map(|runtime| {
                        trogonai_harness_mcp::server_runtime::access_view::snapshot_tool_names(
                            &runtime.servers,
                            &trogonai_harness_cli::ask::mcp_runtime_adapter::RuleRevocation(&rules),
                            runtime.discovery == trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading,
                        )
                    })
                    .unwrap_or_default();
                if let Ok(mut view) = self.mcp_menu_view.lock() {
                    view.show_tools(tools);
                }
                return Ok(());
            }
            menu_state::Section::Resources => MenuFeatureAsk::Resources,
            menu_state::Section::Prompts => MenuFeatureAsk::Prompts,
        };
        let answer = match self.ask_mcp_menu_server(request.server_index, ask).await {
            Err(MenuEffectFailure::RuntimeUnavailable | MenuEffectFailure::ServerNotFound) => match request.section {
                menu_state::Section::Resources => MenuFeatureAnswer::Resources {
                    resources: Vec::new(),
                    templates: Vec::new(),
                },
                _ => MenuFeatureAnswer::Prompts(Vec::new()),
            },
            other => other?,
        };
        let mut view = self
            .mcp_menu_view
            .lock()
            .map_err(|_| MenuEffectFailure::RuntimeUnavailable)?;
        match answer {
            MenuFeatureAnswer::Resources { resources, templates } => view.show_resources(resources, templates),
            MenuFeatureAnswer::Prompts(prompts) => view.show_prompts(prompts),
            MenuFeatureAnswer::Preview(_) => {
                return Err(MenuEffectFailure::Server(
                    "a catalog load was answered with a preview".to_owned(),
                ));
            }
        }
        Ok(())
    }

    async fn load_mcp_menu_preview(
        &self,
        request: trogonai_harness_mcp::menu_state::Request,
    ) -> Result<(), native_mcp_menu::MenuEffectFailure> {
        let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(
            &*self
                .mcp_menu
                .lock()
                .map_err(|_| MenuEffectFailure::RuntimeUnavailable)?,
        );
        let target = self
            .mcp_menu_view
            .lock()
            .map_err(|_| MenuEffectFailure::RuntimeUnavailable)?
            .preview_target(state, request.selected_index)?;
        let preview = match &target {
            PreviewTarget::Tool(name) => self
                .mcp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .ok_or(MenuEffectFailure::RuntimeUnavailable)
                .and_then(|runtime| native_mcp_menu::tool_schema_preview(&runtime.servers, name))?,
            PreviewTarget::Resource(uri) => {
                let ask = MenuFeatureAsk::ReadResource(uri);
                match self.ask_mcp_menu_server(request.server_index, ask).await? {
                    MenuFeatureAnswer::Preview(preview) => preview,
                    _ => return Err(MenuEffectFailure::ResourceNotFound),
                }
            }
            PreviewTarget::Prompt(name) => {
                let ask = MenuFeatureAsk::GetPrompt(name);
                match self.ask_mcp_menu_server(request.server_index, ask).await? {
                    MenuFeatureAnswer::Preview(preview) => preview,
                    _ => return Err(MenuEffectFailure::PromptNotFound),
                }
            }
        };
        self.mcp_menu_view
            .lock()
            .map_err(|_| MenuEffectFailure::RuntimeUnavailable)?
            .show_preview(preview);
        Ok(())
    }

    async fn ask_mcp_menu_server(
        &self,
        position: usize,
        ask: trogonai_harness_cli::ask::mcp_bridge::MenuFeatureAsk<'_>,
    ) -> Result<trogonai_harness_cli::ask::mcp_bridge::MenuFeatureAnswer, native_mcp_menu::MenuEffectFailure> {
        let server_index = native_mcp_menu::NativeMcpMenuView::snapshot_index(&self.mcp_health_snapshot(), position)
            .ok_or(MenuEffectFailure::ServerNotFound)?;
        let server_name = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .ok_or(MenuEffectFailure::RuntimeUnavailable)?
            .servers
            .get(server_index)
            .map(|server| server.config.name.clone())
            .ok_or(MenuEffectFailure::ServerNotFound)?;
        let wake_ui = self.question_surface_waker();
        trogonai_harness_cli::ask::mcp_bridge::ask_live_mcp_menu(
            trogonai_harness_cli::ask::mcp_bridge::LiveMcpCall {
                runtime: &self.mcp,
                seams: self.mcp_seams.as_ref(),
                cancel: &self.cancel,
                environment: self.environment.as_ref(),
                host: &self.host,
                clock: self.clock,
                timer: self.timer.as_ref(),
                tracer: &self.tracer,
                app_version: env!("CARGO_PKG_VERSION"),
                worker: self.worker.as_ref(),
                wake_ui: wake_ui.as_ref(),
                lifecycle_id: None,
                meta: trogonai_harness_mcp::runtime::CallMeta::default(),
            },
            &server_name,
            ask,
        )
        .await
        .map_err(|error| match error {
            AskMcpError::NoRuntime | AskMcpError::Retired => MenuEffectFailure::RuntimeUnavailable,
            AskMcpError::UnknownServer => MenuEffectFailure::ServerNotFound,
            AskMcpError::Query(error) => MenuEffectFailure::Server(error.to_string()),
        })?
        .ok_or(MenuEffectFailure::RuntimeUnavailable)
    }

    fn request_mcp_menu_render(&self) {
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn take_mcp_startup_health_notice(&self) -> Option<String> {
        let mut owed = self
            .mcp_startup_notice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *owed == McpStartupNotice::Settled {
            return None;
        }
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(runtime) = runtime.as_ref() else {
            *owed = McpStartupNotice::Settled;
            self.tracer
                .log("mcp", "dropping startup health notice: runtime unavailable");
            return None;
        };
        if runtime.discovery == trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading {
            return None;
        }
        *owed = McpStartupNotice::Settled;
        let captured_at_ms = UnixMillis::from_system_time(self.clock.now())
            .and_then(|at| u64::try_from(at.as_millis()).ok())
            .unwrap_or(0);
        trogonai_harness_mcp::health::render_startup_notice(&native_mcp_health_snapshot(runtime, captured_at_ms))
    }

    fn record_lifecycle(&self, event: &'static str) {
        self.lifecycle_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event);
    }

    fn configure_frame_geometry(&self, rows: u16, cols: u16) -> Result<(), String> {
        let layout = Layout::from_size(rows, cols, trogonai_harness_core::app::FOOTER_ROWS)
            .map_err(|error| error.to_string())?;
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let geometry_changed = transcript.layout != layout;
        if geometry_changed {
            let old_layout = transcript.layout;
            transcript.layout = layout;
            transcript.viewport = trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout);
            transcript.committed_frame_layout = CommittedLayoutSnapshot::default();
            transcript.terminal_reset_pending = true;
            transcript.render_requests.request(Reason::Resize);
            let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
            RenderJournal::record(
                self.diagnostics.as_ref(),
                RenderEventKind::Resize,
                now.as_millis(),
                &format!(
                    "old={}x{} new={}x{}",
                    old_layout.cols(),
                    old_layout.rows(),
                    layout.cols(),
                    layout.rows(),
                ),
            );
        }
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?;
        let shadow_changed = frame
            .shadow
            .as_ref()
            .is_none_or(|shadow| shadow.rows() != rows || shadow.cols() != cols);
        if shadow_changed {
            frame.shadow = Some(Grid::new(cols, rows).map_err(|error| error.to_string())?);
        }
        if geometry_changed || shadow_changed {
            frame.footer_viewport = FooterViewport::default();
            frame.footer_trace = FooterFramePaintTrace::default();
        }
        Ok(())
    }

    fn queue_recovery_checkpoint(
        &self,
        checkpoint: &trogonai_harness_session::durable_state::RecoveryCheckpoint,
    ) -> Result<bool, String> {
        // The rerun keeps the checkpoint's turn number across a restart, so its tool calls keep
        // their MCP idempotency keys, as an `ask` checkpoint's do (`turn_of_ask`).
        self.tracer.keep_turn(checkpoint.turn_id);
        let mut effects = NativeSubmissionEffects { runtime: self };
        trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication::set_conversation_language_from_user_message(
            &mut effects,
            &checkpoint.user.text,
        );
        let queued =
            trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication::snapshot_prompt(
                &mut effects,
                &checkpoint.user.text,
                &[],
                Some(checkpoint),
                &checkpoint.user.images,
                trogonai_harness_types::TurnId::new(checkpoint.turn_id.get()),
                true,
            )?;
        trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication::enqueue_prompt(
            &mut effects,
            queued,
        )?;
        trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication::sync_worker_after_prompt_queue(&mut effects);
        self.begin_turn_activity();
        Ok(true)
    }

    fn continue_paused_recovery(&self, state: &trogonai_harness_session::DurableSessionState) {
        let Some(checkpoint) = &state.recovery_checkpoint else {
            return;
        };
        if checkpoint.cause == trogonai_harness_types::ModelRecoveryCause::CompactionPrepared {
            return;
        }
        // Set either way: a wait left by the session this one replaced would continue it twice.
        let waits = self.awaiting_prompt_credential();
        self.set_recovery_waits(waits);
        if waits {
            // Reserved now, or a prompt sent during the wait could take the same number.
            self.tracer.keep_turn(checkpoint.turn_id);
            return;
        }
        match self.has_interrupted_durable_input() {
            Ok(false) => {}
            Ok(true) => {
                let _ = trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(
                    self,
                    SemanticNotice::new(
                        "queue",
                        trogonai_harness_types::NoticeTone::Warning,
                        "Interrupted work requires review in /queue; resubmit it manually to start again.",
                    ),
                    true,
                );
                return;
            }
            Err(error) => {
                self.write_worker_error(&error);
                return;
            }
        }
        let credentialed = self.startup().is_some_and(|startup| startup.credential.is_some());
        let (body, queued) = if credentialed {
            (
                "the interrupted response could not continue automatically; it will try again on the next resume",
                self.queue_recovery_checkpoint(checkpoint).is_ok(),
            )
        } else {
            ("sign in to let the interrupted response continue automatically", false)
        };
        if !queued {
            let _ = trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(
                self,
                SemanticNotice::new("recovery", trogonai_harness_types::NoticeTone::Warning, body),
                true,
            );
        }
    }

    fn queue_prompt_text(&self, prompt: &str) -> Result<bool, String> {
        let (route, permission) = self.live_prompt_route()?;
        let queued = QueuedPrompt::new(prompt, route, permission);
        self.enqueue_durable_prompt(queued, None)?;
        Ok(true)
    }

    fn attach_command_display(
        &self,
        transcript: &mut TranscriptRuntime,
        entry_id: u32,
        call: &ToolCall,
        result: &PersistedToolResult,
    ) {
        let workspace = self.workspace_root.to_string_lossy();
        let mut labels = self.historical_session_labels.borrow_mut();
        if trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str())
            || trogonai_harness_contracts::is_captured_command_call(call.name.as_str(), &call.arguments_json)
        {
            labels.record(call, result);
        }
        let session_reflow = labels.reflow_for_call(call).map(str::to_owned);
        drop(labels);
        let Ok(Some((display, label))) =
            self.tool_registry
                .stored_command_metadata(&workspace, call, session_reflow.as_deref())
        else {
            return;
        };
        let _ = transcript.set_tool_command_metadata_for_entry(entry_id, &display, &label);
    }

    /// Moves the writable session from persistence into the turn slot the ask
    /// composer reads through [`LiveTurnState`].
    ///
    /// Fresh interactive launches install the writable in
    /// [`SessionPersistence`] via [`NativeBootstrap::enable_session_stores`],
    /// while resumed launches keep it in [`Self::writable`] directly. Prompt
    /// turns always need the ask-side handle populated.
    /// Returns a writable borrowed for one turn back to persistence when the
    /// turn slot is the only owner.
    fn park_turn_writable(&self) {
        let mut slot = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(writable) = slot.take() else {
            return;
        };
        let mut persistence = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if persistence.writable().is_none() {
            persistence.replace_writable(Some(writable));
            return;
        }
        *slot = Some(writable);
    }

    fn publish_parked_finished_prompt(&self) -> Result<(), String> {
        let turn_id = self
            .worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned")?
            .active_turn_id();
        self.publish_parked_finished_prompt_for_turn(turn_id).map(|_| ())
    }

    fn publish_parked_finished_prompt_for_turn(
        &self,
        turn_id: Option<trogonai_harness_types::TurnId>,
    ) -> Result<bool, String> {
        self.owned_turn_runtime()
            .publish_parked_finished_prompt_for_turn(turn_id)
    }

    /// Persists every finished turn the UI never got to collect before exit,
    /// so a turn interrupted just before `/exit` keeps its durable record.
    /// Every other pending worker event is presentation only and is dropped.
    fn settle_finished_prompts_for_shutdown(&self) {
        let parked = self
            .pending_finished_prompt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let events = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_events();
        let finished = events.into_iter().filter_map(|event| match event {
            WorkerEvent::FinishPrompt(finished) => Some(*finished),
            _ => None,
        });
        for finished in finished.chain(parked) {
            // Append failures are recorded by the append path itself.
            if <Self as trogonai_harness_core::app::AppRuntimeComposition>::append_finished_prompt(self, finished)
                .is_err()
            {
                return;
            }
        }
        if let Err(error) = self.flush_durable_queue_commits() {
            self.session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_shutdown_failure(error);
        }
    }

    #[cfg(test)]
    fn live_turn_state(&self) -> trogonai_harness_cli::ask::run::LiveTurnState {
        self.owned_turn_runtime().live_turn_state()
    }

    fn cancel_active_turn(&self) {
        if let Some(cancel) = self
            .active_turn_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            cancel.cancel();
        }
        let mut worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        worker.request_cancel_with_queue_review(&self.tracer);
    }

    fn clear_active_turn_cancel(&self) {
        *self
            .active_turn_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn has_active_turn(&self) -> bool {
        self.worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_turn_id()
            .is_some()
    }

    /// Tears down the live turn before `/new`, `/clear`, or `/reset` replace
    /// session state.
    ///
    /// An active turn's worker thread, a queued prompt behind it, and a
    /// pending submission not yet queued all belong to the session being torn
    /// down. Resetting session state out from under any of them would route
    /// the old session's reply, queued prompt, or submission into the
    /// session that replaces it. A terminal byte sequence still being
    /// assembled (a split UTF-8 codepoint, or a bracketed paste not yet
    /// terminated) is settled first, so nothing half-delivered is left
    /// pending when the fresh session installs; the native event loop reads
    /// and decodes terminal bytes synchronously between commands, so no
    /// further bytes are read until this whole transition returns.
    fn revoke_turn_publication(&self) {
        let _publication = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.publication_generation.fetch_add(1, Ordering::SeqCst);
    }

    fn prepare_live_session_transition(&self) {
        // Before anything is torn down, so a hook still sees the session it
        // claimed while releasing it.
        self.end_session_hooks();
        self.revoke_turn_publication();
        self.discard_interrupted_hint();
        let _ = <Self as trogonai_harness_core::app::AppRuntimeComposition>::settle_terminal_paste_delivery_epoch(self);
        self.cancel_active_turn_and_wait_idle();
        self.worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .discard_events();
        self.clear_pending_submission_for_fresh_session();
        self.owned_turn_runtime().discard_pending_authorities();
    }

    /// Cancels an active turn and waits, bounded, for the worker to go idle.
    ///
    /// The wait is bounded by
    /// [`trogonai_harness_core::app_session_runtime::LIVE_SESSION_WORKER_CANCEL_TIMEOUT`]
    /// so a stalled worker cannot block a fresh-session command forever; the
    /// transition proceeds either way once the bound is reached.
    fn cancel_active_turn_and_wait_idle(&self) {
        if !self.has_active_turn() {
            return;
        }
        self.cancel_active_turn();
        let started = self.clock.elapsed();
        let mut worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while worker.is_processing() {
            let elapsed = self.clock.elapsed().saturating_sub(started);
            if trogonai_harness_core::app_session_runtime::live_session_worker_wait_timed_out(elapsed) {
                break;
            }
            let step = (trogonai_harness_core::app_session_runtime::LIVE_SESSION_WORKER_CANCEL_TIMEOUT
                .saturating_sub(elapsed))
            .min(Duration::from_millis(50));
            worker = self
                .worker_cv
                .wait_timeout(worker, step)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        drop(worker);
        self.clear_active_turn_cancel();
    }

    /// Drops a pending submission and any prompts still queued behind it so
    /// neither is later admitted into the session that replaces this one.
    fn clear_pending_submission_for_fresh_session(&self) {
        let Ok(mut submission) = self.submission.lock() else {
            return;
        };
        let mut effects = NativeSubmissionEffects { runtime: self };
        trogonai_harness_core::app_pending_submission_runtime::AppPendingSubmissionRuntime::clear_pending_submission_for_session_transition(
            &mut submission,
            &mut effects,
            &self.tracer,
            &NativeImageAdmission::new(self),
        );
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.clock.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    fn pending_prompt_activity(&self) -> bool {
        self.submission
            .lock()
            .ok()
            .and_then(|submission| {
                submission
                    .pending
                    .as_ref()
                    .map(|pending| pending_prompt_activity_visible(Some(pending.phase())))
            })
            .unwrap_or(false)
    }

    fn revalidate_model_catalog(&self) {
        self.revalidate_model_catalog_with(ModelCatalogRevalidation::Activity);
    }

    fn revalidate_model_catalog_with(&self, revalidation: ModelCatalogRevalidation) {
        let startup_snapshot = self.startup();
        let (Some(source), Some(startup)) = (self.model_catalog_warmup.as_ref(), startup_snapshot.as_ref()) else {
            return;
        };
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        if let Ok(mut model_cache) = self.model_cache.try_lock() {
            let access = startup.model_catalog_access(now);
            match revalidation {
                ModelCatalogRevalidation::Activity => {
                    model_cache.revalidate(Arc::clone(source), access);
                }
                ModelCatalogRevalidation::PickerOpen => {
                    model_cache.revalidate_for_picker(Arc::clone(source), access);
                }
            }
        }
    }

    fn begin_turn_activity(&self) {
        self.revalidate_model_catalog();
        let now = UnixMillis::new(self.now_ms());
        {
            let mut stream = self.stream.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !stream.active {
                *stream = StreamState {
                    active: true,
                    phase: TurnPhase::Thinking,
                    timing: trogonai_harness_types::lifecycle::TurnTiming {
                        started: Some(now),
                        waiting_since: None,
                    },
                    ..StreamState::default()
                };
            }
        }
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
            transcript.render_requests.request(Reason::Animation);
        }
    }

    /// Mirrors the worker's pending permission onto the footer approval prompt.
    fn sync_approval_from_worker(&self) {
        let worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = worker.snapshot_state();
        let turn = snapshot.active_turn_id;
        let pending = snapshot.pending_permission.map(|pending| pending.request);
        drop(worker);
        self.sync_approval_request(pending, turn);
    }

    fn lifecycle_view_snapshot(&self) -> HookRuntimeView {
        self.lifecycle_view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Tells session hooks about the live session if it changed: a new one,
    /// a resumed or forked one, or a fresh one reaching disk.
    fn sync_session_hooks(&self) {
        // An async commit can own the writer outside both shared slots.
        // Session replacement and shutdown end the session explicitly.
        let Some(live) = self.live_session_record() else {
            return;
        };
        self.session_hooks
            .sync(&self.lifecycle_view_snapshot(), &self.lifecycle_scope, Some(live));
    }

    fn end_session_hooks(&self) {
        self.session_hooks
            .end(&self.lifecycle_view_snapshot(), &self.lifecycle_scope);
    }

    fn dispatch_attention_required(&self, alert: AttentionAlert) {
        let view = self
            .lifecycle_view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let scope = self.session_hooks.scope(&self.lifecycle_scope);
        // An approval or question can surface while the app is inside its
        // own executor, the same as a session change.
        session_hooks::dispatch_to_completion(|| {
            futures_executor::block_on(trogonai_harness_agent::dispatch_attention_required_checkpoint(
                &LifecycleContext::new(&view, &scope),
                AttentionRequiredCheckpoint {
                    turn: alert.turn,
                    kind: alert.kind,
                },
            ));
        });
        self.attention_queued.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn sync_approval_request(
        &self,
        pending: Option<trogonai_harness_permissions::PermissionRequest>,
        turn: Option<trogonai_harness_types::TurnId>,
    ) {
        let sync = sync_approval_prompt(
            &mut self
                .approval_prompt
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            self.tracer.as_ref(),
            pending,
            turn,
        );
        if sync.visibility_changed
            && let Ok(mut transcript) = self.transcript.lock()
        {
            transcript.render_requests.request(Reason::Modal);
            transcript.render_requests.request(Reason::Footer);
        }
        if let Some(alert) = sync.alert {
            self.dispatch_attention_required(alert);
        }
    }

    fn apply_approval_decision(&self, action: DecisionAction) -> Result<bool, String> {
        self.sync_approval_from_worker();
        let mut prompt = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?;
        if !prompt.is_active() {
            return Ok(false);
        }
        let policy = prompt.amendment_policy();
        let event = prompt.decision_mut().apply(self.tracer.as_ref(), action, policy, None);
        match event {
            DecisionEvent::Nothing => Ok(true),
            DecisionEvent::Redraw | DecisionEvent::LimitExceeded => {
                drop(prompt);
                if let Ok(mut transcript) = self.transcript.lock() {
                    transcript.render_requests.request(Reason::Modal);
                    transcript.render_requests.request(Reason::Footer);
                }
                Ok(true)
            }
            DecisionEvent::Answered(answer) => {
                let request_id = prompt
                    .request()
                    .ok_or_else(|| "an answered approval has no request".to_owned())?
                    .id();
                let response = prompt.decision().response(answer);
                prompt.clear_after_accepted_submission(self.tracer.as_ref());
                drop(prompt);
                let submission = self
                    .worker
                    .lock()
                    .map_err(|_| "worker runtime lock poisoned".to_owned())?
                    .submit_permission_response(request_id, response, self.tracer.as_ref());
                if matches!(
                    submission,
                    trogonai_harness_agent::worker_state::PermissionSubmissionResult::Accepted
                ) && let Ok(mut transcript) = self.transcript.lock()
                {
                    transcript.render_requests.request(Reason::Modal);
                    transcript.render_requests.request(Reason::Footer);
                }
                Ok(true)
            }
        }
    }

    fn route_approval_byte(&self, byte: u8) -> Result<bool, String> {
        self.sync_approval_from_worker();
        let active = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?
            .is_active();
        if !active {
            return Ok(false);
        }
        let action = match byte {
            b'1' => DecisionAction::Number(0),
            b'2' => DecisionAction::Number(1),
            b'3' => DecisionAction::Number(2),
            b'\r' | b'\n' => DecisionAction::Submit,
            3 => DecisionAction::Deny,
            8 | 127 => DecisionAction::Backspace,
            32..=126 => DecisionAction::InsertAscii(byte),
            _ => return Ok(true),
        };
        self.apply_approval_decision(action)
    }

    fn route_approval_action(&self, action: InputAction) -> Result<bool, String> {
        self.sync_approval_from_worker();
        let active = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?
            .is_active();
        if !active {
            return Ok(false);
        }
        let decision = match action {
            InputAction::Escape => DecisionAction::Deny,
            InputAction::CursorLeft | InputAction::WordLeft | InputAction::HistoryUp | InputAction::CursorUp => {
                DecisionAction::MoveChoice(trogonai_harness_types::MenuStep::Previous)
            }
            InputAction::CursorRight | InputAction::WordRight | InputAction::HistoryDown | InputAction::CursorDown => {
                DecisionAction::MoveChoice(trogonai_harness_types::MenuStep::Next)
            }
            InputAction::InsertNewline => DecisionAction::Submit,
            _ => return Ok(true),
        };
        self.apply_approval_decision(decision)
    }

    /// Hands out a callable that asks for a fresh footer once the file index
    /// has finished building off the startup path.
    fn file_index_waker(&self) -> impl FnOnce() + Send + 'static {
        let transcript = Arc::clone(&self.transcript);
        move || {
            if let Ok(mut transcript) = transcript.lock() {
                transcript.render_requests.request(Reason::Footer);
            }
        }
    }

    /// Replaces a picker that was drawn while the index was still building
    /// with the answers the finished index holds.
    fn refresh_file_picker_after_index(&self) {
        let Some(workspace) = &self.file_workspace else {
            return;
        };
        let Ok(mut frame) = self.frame.lock() else {
            return;
        };
        let Some(picker) = frame.file_picker.as_mut() else {
            return;
        };
        if picker.status != trogonai_harness_core::file_picker_frame::FilePickerStatus::Loading {
            return;
        }
        let workspace = workspace.lock();
        match workspace.index_state() {
            trogonai_harness_workspace::IndexState::Ready => {
                picker.completions = workspace.index_completions(
                    &picker.query,
                    trogonai_harness_interaction::input_completion_runtime::FILE_PICKER_COMPLETION_CAP,
                );
                picker.status = trogonai_harness_core::file_picker_frame::FilePickerStatus::Ready;
            }
            trogonai_harness_workspace::IndexState::Failed => {
                picker.status = trogonai_harness_core::file_picker_frame::FilePickerStatus::Failed;
            }
            _ => {}
        }
    }

    /// Hands out a callable that tells the render loop to look again at the
    /// modal and the footer, so a question an MCP server raises mid-tool-call
    /// reaches the screen without waiting for the next keystroke.
    fn question_surface_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let transcript = Arc::clone(&self.transcript);
        Arc::new(move || {
            if let Ok(mut transcript) = transcript.lock() {
                transcript.render_requests.request(Reason::Modal);
                transcript.render_requests.request(Reason::Footer);
            }
        })
    }

    /// An asker that withdraws on timeout or cancel clears the worker's pending question
    /// without anyone touching the prompt, and the panel would otherwise stay up over a
    /// question nobody is still waiting on. The submit and cancel paths close the prompt in the
    /// same call that clears the worker, so absence here only ever means the asker gave up.
    fn sync_question_from_worker(&self) {
        let worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = worker.snapshot_pending_question_batch();
        let turn = worker.active_turn_id();
        drop(worker);
        self.sync_question_batch(pending, turn);
    }

    fn sync_question_batch(
        &self,
        pending: Option<trogonai_harness_agent::worker_state::PendingQuestionBatchSnapshot>,
        turn: Option<trogonai_harness_types::TurnId>,
    ) {
        let sync = sync_question_prompt(
            &mut self
                .question_prompt
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            self.tracer.as_ref(),
            pending,
            turn,
        );
        if sync.visibility_changed
            && let Ok(mut transcript) = self.transcript.lock()
        {
            transcript.render_requests.request(Reason::Modal);
            transcript.render_requests.request(Reason::Footer);
        }
        if let Some(alert) = sync.alert {
            self.dispatch_attention_required(alert);
        }
    }

    fn question_prompt_active(&self) -> bool {
        self.sync_question_from_worker();
        self.question_prompt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_active()
    }

    fn question_freeform_selected(&self) -> bool {
        self.sync_question_from_worker();
        self.question_prompt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_freeform_selected()
    }

    /// Borrows the application as the question coordinator's target, or answers
    /// `None` when nothing is being asked.
    fn question_target(&self) -> Result<Option<NativeQuestionTarget<'_, '_>>, String> {
        self.sync_question_from_worker();
        let prompt = self
            .question_prompt
            .lock()
            .map_err(|_| "question prompt lock poisoned".to_owned())?;
        if !prompt.is_active() {
            return Ok(None);
        }
        let (source, cancel_requested) = {
            let worker = self
                .worker
                .lock()
                .map_err(|_| "worker runtime lock poisoned".to_owned())?;
            (
                worker.pending_question_batch_source(),
                worker.signals().is_cancel_requested(),
            )
        };
        let stream = self
            .stream
            .lock()
            .map_err(|_| "stream state lock poisoned".to_owned())?
            .clone();
        let approval_active = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?
            .is_active();
        Ok(Some(NativeQuestionTarget {
            runtime: self,
            prompt,
            stream,
            source,
            cancel_requested,
            approval_active,
        }))
    }

    fn report_question_input_limit(&self) -> Result<(), String> {
        let mut rejection = self
            .input_limit_rejection
            .lock()
            .map_err(|_| "input limit rejection lock poisoned".to_owned())?;
        let mut sink = NativeInputLimitSink { runtime: self };
        report_input_limit(
            self.tracer.as_ref(),
            &mut rejection,
            &mut sink,
            InputOwner::QuestionFreeform,
            1,
        )
    }

    fn route_question_byte(&self, byte: u8, question: Option<QuestionAction>) -> Result<bool, String> {
        let Some(mut target) = self.question_target()? else {
            return Ok(false);
        };
        // A continuation byte belongs to the text path the composer owns, but
        // the question modal still keeps the keystroke away from the composer.
        if byte >= 0x80 {
            return Ok(true);
        }
        let Some(action) = question else {
            return Ok(true);
        };
        let result = handle_question_action_bounded(&mut target, action, InputLimits::DEFAULT.composer_bytes())?;
        drop(target);
        match result {
            QuestionActionResult::Consumed => {
                if let Ok(mut rejection) = self.input_limit_rejection.lock() {
                    rejection.clear();
                }
            }
            QuestionActionResult::Ignored => {}
            QuestionActionResult::LimitExceeded => self.report_question_input_limit()?,
        }
        Ok(true)
    }

    fn route_question_action(&self, action: InputAction, question: Option<QuestionAction>) -> Result<bool, String> {
        let Some(mut target) = self.question_target()? else {
            return Ok(false);
        };
        if action == InputAction::Escape {
            // A draft with text in it loses the text; an empty one declines the batch.
            if target.question_prompt().freeform_draft_len() > 0 {
                let tracer = self.tracer.as_ref();
                target
                    .question_prompt_mut()
                    .clear_freeform_draft(tracer, "escape_clear");
                target.request_question_redraw();
            } else {
                cancel_question_prompt(&mut target)?;
            }
            return Ok(true);
        }
        route_question_escape_action(&mut target, action, question)?;
        Ok(true)
    }

    fn turn_render_context(&self) -> (StreamState, bool, i64) {
        let stream = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        (stream, self.pending_prompt_activity(), self.now_ms())
    }

    fn with_permission_admission<R>(
        &self,
        call: &ToolCall,
        mode: PermissionMode,
        local_grants: &[trogonai_harness_contracts::SessionGrant],
        live_authority: Option<&trogonai_harness_agent::tool_contracts::LiveToolAuthority>,
        advertised_dynamic_tool_names: &[String],
        body: impl FnOnce(ResolvedAdmission<'_>, &serde_json::Value) -> R,
    ) -> Result<R, String> {
        let arguments = serde_json::from_str(&call.arguments_json).map_err(|error| error.to_string())?;
        let workspace_root = WorkspaceRoot::new(self.workspace_root.clone()).map_err(|error| error.to_string())?;
        let scope = AccessScope::primary_only(workspace_root.clone());
        let resolver = PathResolver::new(Arc::clone(&self.files));
        let targets = WorkspaceTargets::new(PathResolver::new(Arc::clone(&self.files)));
        let command = CommandHost {
            workspace_root: &workspace_root,
            resolver: &resolver,
            target_os: TargetOs::current(),
            login_shell: self.login_shell.as_deref(),
        };
        let session_id = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|writable| writable.active_id().clone());
        let session_id = match session_id {
            Some(session_id) => session_id,
            None => SessionId::new("native-interactive").map_err(|error| error.to_string())?,
        };
        let context = ToolContext {
            cancel: self.cancel.clone(),
            trace_parent: None,
            host: self.host.clone(),
            session_id,
            call_id: call.id.clone(),
            mode,
            workspace_roots: scope.roots().iter().map(|root| root.as_path().to_path_buf()).collect(),
            home: None,
            tool_result_store: None,
        };
        let published = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or_else(Vec::new, |runtime| {
                runtime
                    .servers
                    .iter()
                    .flat_map(|server| server.connection.tool_catalog.tools.iter())
                    .map(|tool| tool.prefixed_name.clone())
                    .collect()
            });
        let selected = advertised_dynamic_tool_names
            .iter()
            .filter(|name| published.contains(name))
            .filter(|name| {
                live_authority
                    .is_none_or(|authority| authority.integrations.is_empty() || authority.integrations.contains(name))
            })
            .cloned()
            .collect();
        let dynamic = InteractiveDynamicTools { selected };
        let judgement = CallJudgement {
            registry: &self.tool_registry,
            targets: &targets,
            context: &context,
            command: &command,
            dynamic: &dynamic,
        };
        let rules = self
            .permission_rules
            .lock()
            .map_err(|_| "permission rules lock poisoned".to_owned())?
            .clone();
        let mut grants = trogonai_harness_permissions::SessionGrants::new();
        for grant in local_grants {
            grants.allow(grant.clone());
        }
        let session_permissions = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .permissions()
            .clone();
        let automatic_reviewer = self.automatic_reviewer();
        let review = AutomaticReview {
            reviewer: automatic_reviewer.as_deref(),
            tracer: &self.tracer,
        };
        let admission = ResolvedAdmission {
            judgement: &judgement,
            rules: live_authority.map_or(&rules, |authority| &authority.rules),
            scope: &scope,
            grants: live_authority.map_or(&grants, |authority| &authority.grants),
            state: live_authority
                .and_then(|authority| authority.permission_state.as_deref())
                .or(Some(&session_permissions)),
            answered_now: None,
            review: &review,
            sandbox_default: HostSandboxDefault::None,
            mode,
        };
        Ok(body(admission, &arguments))
    }

    fn current_effort_request(&self, level: &str) -> Result<trogonai_harness_commands::session::EffortRequest, String> {
        let state = self
            .session_commands
            .lock()
            .map_err(|_| "session command state lock poisoned")?
            .clone();
        let model = ModelId::new(state.model.as_str()).map_err(|error| error.to_string())?;
        let mut cache = self.model_cache.lock().map_err(|_| "model cache lock poisoned")?;
        let availability = if let Some(metadata) = cache.metadata_for_model(&model) {
            EffortAvailability::Ready(
                trogonai_harness_gateway::Capabilities::resolve(model.as_str(), Some(&metadata))
                    .reasoning()
                    .options(),
            )
        } else if cache.is_loading() {
            EffortAvailability::Loading
        } else {
            EffortAvailability::Unavailable
        };
        Ok(effort_request(model, state.effort, availability, level))
    }

    async fn finish_effort(&self, level: &str, inline: bool) -> Result<(), String> {
        match self.current_effort_request(if inline { "" } else { level })? {
            EffortRequest::Menu {
                model,
                options,
                current,
            } => {
                trogonai_harness_core::app::AppRuntimeComposition::close_model_menu(self)?;
                self.model_cache
                    .lock()
                    .map_err(|_| "model cache lock poisoned")?
                    .menu
                    .open_effort(model, options, current, inline);
                if inline && !level.is_empty() {
                    trogonai_harness_core::app::AppRuntimeComposition::set_model_menu_query(self, level)?;
                }
            }
            EffortRequest::Apply(effort) => self.apply_current_effort(effort).await?,
            EffortRequest::Notice(notice) if !inline => {
                trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(self, notice, true)?
            }
            EffortRequest::Notice(_) => {}
        }
        self.request_usage_render();
        Ok(())
    }

    async fn apply_current_effort(&self, effort: ReasoningEffort) -> Result<(), String> {
        let catalog = self
            .model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned")?
            .snapshot_cached_catalog();
        let mut host = NativeSessionCommandHost::with_catalog(self, catalog)?;
        let notices = trogonai_harness_commands::session::select_effort_from_settings(&mut host, effort).await;
        host.commit(self)?;
        for notice in notices {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        Ok(())
    }

    /// Asks the route for its model list, as far as this run's credential is
    /// allowed to ask.
    ///
    /// A failure is not reported here. Every caller has something to say
    /// without a catalog, and a `/model` line that led with a gateway error
    /// would be answering a question nobody asked.
    async fn fetch_model_catalog(&self) -> Option<Vec<CatalogEntry>> {
        let source = self.model_catalog?;
        let startup = self.startup()?;
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        source
            .fetch(&CatalogRequest {
                access: startup.model_catalog_access(now),
                endpoint: MODELS_PATH,
                view: CatalogView::default(),
            })
            .await
            .ok()
    }

    /// The model, credential and permission mode a prompt queued right now
    /// runs under.
    ///
    /// Read per prompt rather than captured at startup, because `/model` and
    /// `/permissions` change them mid-session and a turn has to run under the
    /// answer the person last gave.
    fn live_prompt_route(&self) -> Result<(PromptRoute, PermissionSnapshot), String> {
        let state = self
            .session_commands
            .lock()
            .map_err(|_| "session command state lock poisoned".to_owned())?;
        let startup = self
            .startup()
            .ok_or_else(|| "provider credential unavailable".to_owned())?;
        // A key removed after the prompt was admitted still names what is
        // missing and how to give it, not only that something is.
        let credential = startup.credential.as_ref().ok_or_else(|| {
            trogonai_harness_core::app_auth_composition::missing_prompt_credential_message(
                startup.active_provider,
                &startup.configured_providers,
            )
            .into_owned()
        })?;
        let route = PromptRoute {
            model: ModelId::new(state.model.as_str()).map_err(|error| error.to_string())?,
            authorization: credential.token.clone().into(),
            credential_source: Some(credential.source),
        };
        let permission = PermissionSnapshot {
            mode: state.permission_mode,
        };
        drop(state);
        let baseline = self
            .writable
            .lock()
            .map_err(|_| "writable session lock poisoned")?
            .as_ref()
            .map_or(startup.service_tier.persisted, |writable| {
                writable.state().preferences.service_tier
            });
        let choice = trogonai_harness_types::service_tier::ServiceTierSelection {
            persisted: baseline,
            process_override: startup.service_tier.process_override,
        };
        self.worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned")?
            .sync_queued_prompt_service_tier(choice.effective());
        Ok((route, permission))
    }

    /// Writes one preference to the settings file, returning the line worth
    /// saying about the write itself.
    ///
    /// A write that landed and was asked to stay quiet returns nothing: the
    /// command already said what changed, and "saved to user settings" after
    /// it is noise. A failure always returns a line, because a change the
    /// person will lose is not something to be quiet about.
    async fn write_preference(&self, write: NativePreferenceWrite) -> Option<SemanticNotice> {
        self.write_preference_reporting(write).await.0
    }

    /// [`Self::write_preference`], also saying whether the file now holds the
    /// change (it was written, or already said so).
    async fn write_preference_reporting(&self, write: NativePreferenceWrite) -> (Option<SemanticNotice>, bool) {
        let Some(store) = self.settings_store else {
            return (None, false);
        };
        let attempt = store.lock().await.attempt_user_patch(write.patch.clone()).await;
        let on_disk = matches!(attempt, CommitAttempt::Answered(_));
        let detailed = self.reread_settings().await;
        let notice = trogonai_harness_interaction::app_commands::persist_user_preferences(
            write.label,
            &write.patch,
            &attempt,
            write.runtime_changed,
            write.announce_commit,
            detailed.as_ref().map_err(|error| *error),
        )
        .into_iter()
        .next();
        (notice, on_disk)
    }

    /// Makes saved sound preferences take effect now: the next turn's bells
    /// read them from the startup state, and the App's attention bell and cues
    /// from the queue, on the next loop pass.
    fn apply_notification_preferences(&self, preferences: Preferences) {
        let mut slot = self.startup.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(startup) = slot.as_ref() {
            let mut updated = StartupState::clone(startup);
            updated.notification_turn_end = preferences.turn_end;
            updated.notification_attention_required = preferences.attention_required;
            updated.notification_max = preferences.max;
            *slot = Some(Arc::new(updated));
        }
        drop(slot);
        *self
            .pending_notification_preferences
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(preferences);
    }

    /// Every setting in force, read back through the store a change was
    /// written to.
    async fn reread_settings(&self) -> Result<DetailedSettings, ReportedFailure> {
        let paths = ConfigPaths::discover(self.environment.as_ref(), &self.workspace_root)
            .map_err(|_| ReportedFailure::named("SettingsStoreUnavailable"))?;
        let loader = SettingsLoader::new(&paths, Arc::clone(&self.files));
        let failed = |_| ReportedFailure::from(ResolutionFailure::InvalidSettingsFormat);
        match self.settings_store {
            Some(store) => {
                let store = store.lock().await;
                loader
                    .reading_profile(&store)
                    .detailed(self.environment.as_ref())
                    .await
                    .map_err(failed)
            }
            None => loader.detailed(self.environment.as_ref()).await.map_err(failed),
        }
    }

    /// Deletes the snapshot files written down since the last pass.
    ///
    /// Nothing is reported: by the time a snapshot is unreferenced the turn
    /// that owned it is gone, and a file that will not delete is litter rather
    /// than a failure anybody can act on.
    pub(crate) async fn drain_discarded_snapshots(&self) {
        let paths = self.snapshot_discarder.take();
        if paths.is_empty() {
            return;
        }
        let admission = NativeImageAdmission::new(self);
        let Ok(snapshots) = admission.snapshots().await else {
            return;
        };
        let orphans: Vec<trogonai_harness_types::ImageAttachment> = paths
            .into_iter()
            .map(|path| trogonai_harness_types::ImageAttachment {
                id: 0,
                path: String::new(),
                media_type: String::new(),
                snapshot_path: Some(path),
                snapshot_sha256: None,
            })
            .collect();
        snapshots.delete_unreferenced(&orphans, &[]).await;
    }

    /// Reads the live session from the turn slot, or from persistence while it is parked there.
    fn with_live_session<T>(&self, read: impl Fn(&trogonai_harness_session::NativeWritableSession) -> T) -> Option<T> {
        let turn_slot = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(&read);
        turn_slot.or_else(|| {
            self.session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .writable()
                .map(&read)
        })
    }

    fn live_session_id(&self) -> Option<SessionId> {
        self.with_live_session(|writable| writable.active_id().clone())
    }

    /// The name the terminal's status record shows for this run: the session
    /// title once one exists, else the workspace directory's name.
    ///
    /// Takes the persistence the frame already holds; locking it again here
    /// would never succeed while a frame is being drawn.
    fn program_status_title(&self, persistence: &SessionPersistence) -> Option<program_status::Title> {
        persistence
            .cached_session_title()
            .and_then(program_status::Title::new)
            .or_else(|| {
                self.workspace_root
                    .file_name()
                    .and_then(|name| program_status::Title::new(&name.to_string_lossy()))
            })
    }

    /// The live session and whether a log of it is on disk to resume from.
    ///
    /// A session nothing has happened in is discarded when the shell exits, so
    /// `trogonai-agent --resume` cannot find it until the first prompt is written.
    fn live_session_record(&self) -> Option<(SessionId, bool)> {
        self.with_live_session(|writable| (writable.active_id().clone(), !writable.is_pristine_started()))
    }

    async fn fork_live_session(
        &self,
        source: &SessionId,
        turn: trogonai_harness_session::fork::ForkTurn,
    ) -> Result<trogonai_harness_session::fork::SessionFork, String> {
        let host = self.session_host();
        let snapshots = EntryRecoveredSnapshots {
            repair: &self.image_repair,
        };
        let support = RecoverySupport {
            snapshots: &snapshots,
            replay: &EntryRecoveredReplay,
        };
        let forked = self
            .session_store
            .fork_session_before_turn(source, turn, &SessionLogOptions::default(), &support, &host)
            .await
            .map_err(|error| error.to_string())?;
        self.prepare_live_session_transition();
        // Only once the fork exists, so a failed fork leaves the current session's history.
        self.change_tracker.lock().await.clear();
        drop(
            self.writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        drop(
            self.session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .replace_writable(None),
        );
        let wait = HeldCommitWait {
            within: Duration::from_secs(5),
            clock: Arc::clone(&self.clock_handle),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        };
        let options = session_resume_options().map_err(|error| error.to_string())?;
        let writable = self
            .session_store
            .resume_target_for_write(
                &trogonai_harness_session::ResumeTarget::Id(forked.forked_session_id.clone()),
                &options,
                self.image_repair.as_ref(),
                &wait,
                &host,
            )
            .await
            .map_err(|error| error.to_string())?;
        *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
            trogonai_harness_session::NativeWritableSession::from_conversation(writable),
        );
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::finish_live_session_resume(self).await?;
        self.record_lifecycle("fork_live_session");
        Ok(forked)
    }

    pub(crate) async fn start_fresh_writable(&self) -> Result<(), String> {
        self.start_fresh_writable_observing_latest(false).await
    }

    pub(crate) async fn start_fresh_writable_for_bootstrap(&self) -> Result<(), String> {
        self.start_fresh_writable_observing_latest(true).await
    }

    async fn start_fresh_writable_observing_latest(&self, observe: bool) -> Result<(), String> {
        self.prepare_live_session_transition();
        self.change_tracker.lock().await.clear();
        let _previous = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let (conversation_language, permissions) = {
            let mut session = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            session.reset();
            (session.conversation_language().clone(), session.permissions().clone())
        };
        let mut state = trogonai_harness_cli::ask::run::fresh_ask_state(
            self.clock,
            self.entropy.as_ref(),
            &self.workspace_root,
            &conversation_language,
            &permissions,
            trogonai_harness_session::DurableSessionPreferences::new(
                ModelId::new(DEFAULT_MODEL).map_err(|error| error.to_string())?,
            ),
        );
        if let Some(startup) = self.startup() {
            state.preferences.service_tier = startup.service_tier.persisted;
            record_starting_route(&mut state.preferences, &startup);
        }
        let wait = HeldCommitWait {
            within: Duration::from_secs(5),
            clock: Arc::clone(&self.clock_handle),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        };
        let host = self.session_host();
        let started = trogonai_harness_session::start::start_writable_session_observing_latest(
            &self.session_store,
            state,
            &SessionLogOptions::default(),
            wait,
            &host,
        )
        .await
        .map_err(|error| error.to_string())?;
        if observe && let Some(prior) = started.prior_latest {
            *self
                .interrupted_hint
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(InterruptedHint::Captured {
                prior,
                fresh_session: started.session.active_id().clone(),
            });
        }
        *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
            trogonai_harness_session::NativeWritableSession::from_conversation(started.session),
        );
        Ok(())
    }

    fn process_queued_prompt_sync(&self, prompt: QueuedPrompt) -> Result<(), String> {
        self.owned_turn_runtime().process_queued_prompt_sync(prompt)
    }

    fn accept_pending_presented_prompt(&self, turn_id: trogonai_harness_types::TurnId) {
        let Ok(mut submission) = self.submission.lock() else {
            return;
        };
        if submission.pending.is_some() {
            let _ = trogonai_harness_core::app_pending_submission_runtime::AppPendingSubmissionRuntime::accept_presented_prompt(
                &mut submission,
                turn_id,
            );
        }
    }

    fn report_working_status(&self) -> Result<(), String> {
        let _transcript = self.transcript.lock().map_err(|_| "transcript runtime lock poisoned")?;
        let _ = self
            .program_status
            .lock()
            .map_err(|_| "program status lock poisoned")?
            .write_to(self.output, program_status::Activity::Working);
        Ok(())
    }

    fn write_worker_error(&self, error: &str) {
        self.program_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .note_worker_failure();
        let Ok(mut transcript) = self.transcript.lock() else {
            return;
        };
        transcript.write_transcript(format!("\nError: {error}\n").as_bytes(), true);
    }

    /// Where this run's session keeps results too large for its transcript.
    ///
    /// `None` when no session is open yet, or when the open one has no hold
    /// on what it keeps beside its log (a reader of somebody else's session,
    /// which carries no [`trogonai_harness_session::child_store::SessionChildCapability`]).
    /// A fresh read is taken from the capability each call rather than cached,
    /// the same as [`trogonai_harness_tools::result_store::SessionToolResults`] itself takes
    /// a fresh hold per read: a cached path would go stale the moment the
    /// session it was read from is replaced.
    fn tool_result_store(&self) -> Option<Arc<dyn ToolResultStore>> {
        let mut writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let writable = writable.as_mut()?;
        let display_session_path = writable.child_capability().ok()?.display_session_path().to_owned();
        let session_dir = Arc::clone(writable.store().handle());
        let store: Arc<dyn ToolResultStore> = Arc::new(trogonai_harness_tools::result_store::SessionToolResults::new(
            session_dir,
            display_session_path,
        ));
        Some(store)
    }
}

/// Retints the transcript from the theme on screen to the target before the target
/// becomes active, so a custom pair rewrites its own escapes rather than the builtins.
fn retheme_transcript(
    transcript: &mut TranscriptRuntime,
    render_theme: &mut RenderTheme,
    target: trogonai_harness_text::theme::Theme,
    terminal_background: Option<trogonai_harness_render::facade::TerminalRgb>,
) -> Result<(), String> {
    transcript
        .retint_entries_for_theme(&render_theme.theme, &target)
        .map_err(|error| error.to_string())?;
    render_theme.apply_theme(target, terminal_background);
    Ok(())
}

/// The footer's view of the session picker.
fn session_menu_projection(
    picker: &trogonai_harness_interaction::app_session_runtime::SessionPicker,
    now_ms: i64,
) -> SessionMenuProjection<'_> {
    SessionMenuProjection {
        active: picker.is_active(),
        load_state: picker.load_state(),
        summaries: picker.summaries(),
        has_more: picker.has_more(),
        loading_more: picker.is_loading_more(),
        scope: picker.scope(),
        selected_index: picker.selected(),
        window_start: picker.window_start(),
        query: picker.query(),
        now_ms,
        selection_failure: picker.selection_failure(),
        resuming: picker.is_resuming(),
    }
}

/// Rows of the session picker the footer paints on a terminal of `terminal_rows` rows.
///
/// The picker's selection window has to match this, not the terminal's own row count, or the
/// selection scrolls past the rows the footer draws.
fn session_picker_painted_items(
    picker: &trogonai_harness_interaction::app_session_runtime::SessionPicker,
    terminal_rows: u16,
) -> u16 {
    trogonai_harness_render::footer_resume_menu::visible_navigation_items_for_terminal_rows(
        session_menu_projection(picker, 0),
        terminal_rows,
    )
}

/// Applies a listed page to the picker, or marks its request failed, and leaves the window on the
/// rows the footer paints.
fn finish_session_page(
    picker: &mut trogonai_harness_interaction::app_session_runtime::SessionPickerRuntime,
    generation: u64,
    outcome: Result<ResumableSessionPage, InvalidSessionListLimitError>,
    now: Duration,
    terminal_rows: u16,
) {
    match outcome {
        Ok(page) => {
            picker.complete(generation, &page, now, terminal_rows);
            sync_session_picker_to_painted_rows(picker, terminal_rows);
        }
        Err(_) => {
            picker.fail(generation);
        }
    }
}

/// Brings the picker's window back onto the rows the footer paints.
fn sync_session_picker_to_painted_rows(
    picker: &mut trogonai_harness_interaction::app_session_runtime::SessionPickerRuntime,
    terminal_rows: u16,
) {
    let painted = session_picker_painted_items(picker.picker(), terminal_rows);
    sync_session_picker_window_start(picker, painted);
}

impl NativeAppRuntimeComposition<'_> {
    /// Publishes a finished prompt's session write without recording its failures.
    ///
    /// A refused save is recorded by the interaction layer and cleared when its
    /// kept turn is written, so only the caller can decide what to record.
    fn append_finished_prompt_inner(&self, finished: FinishedPrompt) -> Result<(), PromptAppendFailure> {
        let failed = |message: &str| PromptAppendFailure::Failed(message.to_owned());
        let (persistence_failure, committed_session) = {
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| failed("session persistence lock poisoned"))?;
            let committed_session = persistence.writable().map(|writable| writable.active_id().clone());
            let (total_input_tokens, total_output_tokens) = persistence
                .writable()
                .map(|writable| {
                    let state = writable.state();
                    (state.total_input_tokens, state.total_output_tokens)
                })
                .unwrap_or((0, 0));
            let mut session = self
                .session
                .lock()
                .map_err(|_| failed("session runtime lock poisoned"))?;
            let timestamp = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
            let host = self.session_host();
            let failure = match block_on(persistence.append_finished_prompt(
                &mut session,
                &finished,
                total_input_tokens,
                total_output_tokens,
                None,
                timestamp,
                HistoryAppendMode::FinishedPrompt,
                &host,
            ))
            .map_err(|error| PromptAppendFailure::Failed(error.to_string()))?
            {
                HistoryAppendOutcome::Committed => None,
                HistoryAppendOutcome::CommittedWithPersistenceFailure(reason) => Some(reason),
                HistoryAppendOutcome::Uncommitted => {
                    return Err(failed("finished prompt was not committed"));
                }
            };
            (failure, committed_session)
        };
        if let Some(reason) = persistence_failure {
            return Err(PromptAppendFailure::SaveRefused(reason));
        }
        if let (Some(session), Some(turn_id)) = (committed_session, finished.queued_turn_id) {
            self.confirm_queue_history_commit(&session, turn_id)
                .map_err(PromptAppendFailure::Failed)?;
        }
        self.watch_plan_after_turn();
        Ok(())
    }

    /// Rows of the terminal window, or a classic 24 when it cannot say.
    fn terminal_rows(&self) -> u16 {
        self.window
            .size(TerminalStream::StandardOutput)
            .map(|size| size.rows())
            .unwrap_or(24)
    }

    async fn resume_requested_session(&self) -> Result<bool, SessionResumeError> {
        let target = match self
            .launch
            .lock()
            .map_err(|_| "launch lock poisoned".to_owned())?
            .requested_resume
            .clone()
        {
            Some(LaunchResumeTarget::Last) => trogonai_harness_session::ResumeTarget::Last,
            Some(LaunchResumeTarget::Id(id)) => {
                trogonai_harness_session::ResumeTarget::Id(SessionId::new(id).map_err(|error| error.to_string())?)
            }
            Some(LaunchResumeTarget::Pick) | None => return Ok(false),
        };
        let refusal = self
            .resume_view_refusal
            .lock()
            .map_err(|_| "resume view refusal lock poisoned".to_owned())?
            .take();
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        let admission = self
            .resume_view_admission
            .lock()
            .map_err(|_| "resume view admission lock poisoned".to_owned())?
            .take();
        self.resume_session_for_write(&target, admission).await
    }

    fn session_host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock_handle,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// Opens a saved session for writing and installs it as the live one.
    async fn resume_session_for_write(
        &self,
        target: &trogonai_harness_session::ResumeTarget,
        admission: Option<trogonai_harness_session::writable::ResumeViewAdmission>,
    ) -> Result<bool, SessionResumeError> {
        let writable = open_session_for_write(
            &self.session_store,
            &self.image_repair,
            target,
            admission,
            &self.timer,
            &self.session_host(),
        )
        .await?;
        self.install_resumed_session(writable).await
    }

    /// Installs an opened session as the live one.
    async fn install_resumed_session(
        &self,
        writable: trogonai_harness_session::LoadedWritableSession,
    ) -> Result<bool, SessionResumeError> {
        trogonai_harness_core::app::AppRuntimeComposition::prepare_live_session_resume(
            self,
            &SessionLogOptions::default(),
        )
        .await?;
        *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
            trogonai_harness_session::NativeWritableSession::from_conversation(writable),
        );
        trogonai_harness_core::app::AppRuntimeComposition::finish_live_session_resume(self).await?;
        self.record_lifecycle("resume_selected_session");
        Ok(true)
    }

    /// Opens the picker's chosen session on its own thread.
    fn spawn_session_menu_choice(&self, id: SessionId) -> io::Result<SessionMenuChoiceTask> {
        let store = self.session_store.clone();
        let image_repair = Arc::clone(&self.image_repair);
        let clock = Arc::clone(&self.clock_handle);
        let timer = Arc::clone(&self.timer);
        let entropy = Arc::clone(&self.entropy);
        let cancel = self.cancel.clone();
        let tracer = Arc::clone(&self.tracer);
        std::thread::Builder::new()
            .name("trogonai-session-resume".to_owned())
            .spawn(move || {
                let host = SessionHost {
                    clock: &clock,
                    timer: timer.as_ref(),
                    entropy: entropy.as_ref(),
                    cancel: &cancel,
                    tracer: &tracer,
                };
                block_on(open_session_for_write(
                    &store,
                    &image_repair,
                    &trogonai_harness_session::ResumeTarget::Id(id),
                    None,
                    &timer,
                    &host,
                ))
            })
    }

    /// Lists the picker's queued page on the catalog thread, unless a listing is already
    /// running: the poll starts the queued one when that lands.
    fn dispatch_session_page_request(&self) {
        let warmup = self
            .session_catalog_warmup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if warmup.is_some() {
            return;
        }
        drop(warmup);
        let request = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_picker_mut()
            .take_page_request();
        if let Some(request) = request {
            self.launch_session_catalog_request(request);
        }
    }

    /// Runs one step on the full-transcript screen against the live terminal.
    fn with_full_transcript_surface<T>(
        &self,
        step: impl FnOnce(
            &mut trogonai_harness_core::full_transcript_surface::FullTranscriptSurface,
            &mut TranscriptRuntime,
            &mut Metrics,
        ) -> T,
    ) -> Result<T, String> {
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?;
        let NativeFrameState {
            metrics,
            full_transcript,
            ..
        } = &mut *frame;
        Ok(step(full_transcript, &mut transcript, metrics))
    }

    /// Paints the full-transcript screen when it is open.
    ///
    /// Returns whether it is open, in which case the inline frame must not be
    /// painted. An approval or a question closes the screen first, because
    /// neither can be answered while it hides them.
    fn flush_full_transcript_screen(&self) -> Result<bool, String> {
        if !trogonai_harness_core::app::AppRuntimeComposition::full_transcript_screen_active(self) {
            return Ok(false);
        }
        let approval_active = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?
            .is_active();
        if approval_active || NativeAppRuntimeComposition::question_prompt_active(self) {
            trogonai_harness_core::app::AppRuntimeComposition::close_full_transcript(self)?;
            return Ok(false);
        }
        self.with_full_transcript_surface(|surface, transcript, metrics| {
            surface.paint(self.output, transcript, metrics)
        })?
        .map_err(|error| format!("full transcript: {error}"))
    }
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_core::app::AppRuntimeComposition for NativeAppRuntimeComposition<'_> {
    fn install_lifecycle_view(&self, view: HookRuntimeView) {
        *self
            .lifecycle_view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = view;
        // The session warmup has already chosen the live session by now.
        self.sync_session_hooks();
    }

    fn lifecycle_scope(&self) -> Scope {
        self.lifecycle_scope.clone()
    }

    fn monotonic_elapsed(&self) -> Duration {
        self.clock.elapsed()
    }

    fn native_clear_probe_eligible(&self, _byte: u8) -> bool {
        let full_transcript_active = self
            .transcript
            .lock()
            .map(|transcript| transcript.full_transcript_active())
            .unwrap_or(true);
        let approval_active = self
            .approval_prompt
            .lock()
            .map(|approval| approval.is_active())
            .unwrap_or(true);
        let session_picker_active = self
            .session_persistence
            .lock()
            .map(|persistence| persistence.session_picker().picker().is_active())
            .unwrap_or(true);
        !full_transcript_active && !approval_active && !session_picker_active
    }

    fn native_clear_probe_expected_row(&self) -> Option<u16> {
        let mut frame = self.frame.lock().ok()?;
        native_clear_probe_expected_row(&mut frame, self.clock.elapsed())
    }

    fn reset_visual_epoch_for_native_clear(&self) -> Result<(), String> {
        let render_theme = self
            .render_theme
            .lock()
            .map_err(|_| "render theme lock poisoned".to_owned())?;
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?;
        reset_native_visual_epoch(&mut transcript, &mut frame, &render_theme);
        Ok(())
    }

    fn initialize_frame_rendering(&self, rows: u16, cols: u16, version: &str) -> Result<bool, String> {
        self.configure_frame_geometry(rows, cols)?;
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let _ = version;
        transcript.render_requests.request(Reason::FirstFrame);
        transcript.render_requests.request(Reason::Footer);
        Ok(true)
    }

    fn update_frame_composer(&self, text: &str) -> Result<bool, String> {
        self.update_frame_composer_at(text, text.len())
    }

    fn supports_composer_editing(&self) -> bool {
        true
    }

    fn update_frame_composer_at(&self, text: &str, cursor: usize) -> Result<bool, String> {
        self.update_frame_composer_state(text, cursor, None)
    }

    fn update_frame_composer_state(
        &self,
        text: &str,
        cursor: usize,
        selection: Option<trogonai_harness_types::Span>,
    ) -> Result<bool, String> {
        if !text.is_char_boundary(cursor) {
            return Err("composer cursor is outside its text".to_owned());
        }
        if selection.is_some_and(|span| !text.is_char_boundary(span.start()) || !text.is_char_boundary(span.end())) {
            return Err("composer selection is outside its text".to_owned());
        }
        {
            let mut frame = self
                .frame
                .lock()
                .map_err(|_| "native frame state lock poisoned".to_owned())?;
            frame.composer = text.to_owned();
            frame.composer_cursor = cursor;
            frame.composer_selection = selection;
            frame.file_picker = None;
        }
        self.skills
            .lock()
            .map_err(|_| "skills lock poisoned".to_owned())?
            .reconcile_mention_query(text, cursor);
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .render_requests
            .request(Reason::Footer);
        Ok(true)
    }

    fn apply_theme_update(&self, light: bool, rgb: Option<trogonai_harness_tui::color::Rgb>) -> Result<(), String> {
        let terminal_background = rgb.map(|color| TerminalRgb::new(color.red(), color.green(), color.blue()));
        let mut render_theme = self
            .render_theme
            .lock()
            .map_err(|_| "render theme lock poisoned".to_owned())?;
        if !render_theme.theme_needs_update(light, terminal_background) {
            return Ok(());
        }
        let settings_theme = self.startup().and_then(|startup| startup.theme.clone());
        let parse_options = ParseOptions {
            truecolor: render_theme.truecolor_enabled(),
        };
        let themes_dir = trogonai_harness_host::selected_profile(self.environment.as_ref())
            .ok()
            .flatten()
            .map(|profile| profile.themes_dir());
        let resolved = source_name()
            .or(settings_theme)
            .zip(themes_dir)
            .and_then(|(name, themes_dir)| {
                let reader = ProfileThemeReader::new(Arc::clone(&self.files), themes_dir);
                resolve_named(&reader, &name, light, parse_options)
            });
        retheme_transcript(
            &mut *self
                .transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned".to_owned())?,
            &mut render_theme,
            resolved.unwrap_or_else(|| builtin(light)),
            terminal_background,
        )?;
        drop(render_theme);
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?;
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        transcript.request_terminal_reset(&mut frame.footer_viewport);
        transcript.render_requests.request(Reason::Transcript);
        Ok(())
    }

    fn flush_requested_frame(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<(), String> {
        self.flush_requested_frame_with_outcome(ctrl_c_pending, esc_clear_armed, esc_interrupt_armed)
            .map(|_| ())
    }

    fn flush_requested_frame_with_outcome(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<trogonai_harness_core::app_render_runtime::FrameFlush, String> {
        self.refresh_file_picker_after_index();
        // Every session change shows up in a frame, so this is the one place
        // that notices them all; it fires nothing when nothing changed.
        self.sync_session_hooks();
        let status_open = self
            .info_panel
            .lock()
            .map_err(|_| "info panel lock poisoned".to_owned())?
            .panel()
            .is_some_and(|panel| panel.title() == "Status");
        let live_session_record = if status_open { self.live_session_record() } else { None };
        let session = self
            .session_commands
            .lock()
            .map_err(|_| "session command state lock poisoned".to_owned())?
            .clone();
        self.sync_approval_from_worker();
        let size = self
            .window
            .size(TerminalStream::StandardOutput)
            .map_err(|error| error.to_string())?;
        self.configure_frame_geometry(size.rows(), size.cols())?;
        if self.flush_full_transcript_screen()? {
            return Ok(trogonai_harness_core::app_render_runtime::FrameFlush::Skipped);
        }
        let (stream, pending_prompt_activity, now_ms) = self.turn_render_context();
        let (busy, compaction) = {
            let worker = self.worker.lock().map_err(|_| "worker runtime lock poisoned")?;
            (
                worker.is_processing() || worker.queued_prompt_count() > 0,
                worker.compaction_activity_snapshot(),
            )
        };
        if stream.active || pending_prompt_activity {
            // Keep the thinking row alive across poll ticks while a turn runs.
            if let Ok(mut transcript) = self.transcript.lock() {
                transcript.render_requests.request(Reason::Animation);
            }
        }
        let approval = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned".to_owned())?;
        self.sync_question_from_worker();
        let question_prompt = self
            .question_prompt
            .lock()
            .map_err(|_| "question prompt lock poisoned".to_owned())?;
        let question_prompt_projection = question_prompt.projection();
        // The panel borrows its option labels, and the prompt owns them behind
        // a lock. So the row the frame paints is built here, where the guard
        // and the labels it lends out live as long as the frame does.
        let question_options: Vec<QuestionPanelOption<'_>> = question_prompt_projection
            .and_then(|projection| projection.current)
            .map(|entry| {
                entry
                    .choices
                    .iter()
                    .map(|choice| QuestionPanelOption {
                        label: choice.label(),
                        description: choice.description(),
                        is_freeform: choice.is_freeform(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let question = question_prompt_projection.map(|projection| QuestionProjection {
            current_entry: projection.current.map(|entry| QuestionPanelEntry {
                question: entry.question,
                options: &question_options,
                choice_index: entry.choice_index,
                freeform_buffer: entry.draft,
                freeform_cursor: entry.cursor,
            }),
            current_index: projection.index,
            entry_count: projection.count,
        });
        let session_persistence = self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned".to_owned())?;
        let session_picker = session_persistence.session_picker().picker();
        let session_menu = session_menu_projection(session_picker, now_ms);
        let settings_menu = {
            let menu = self
                .settings_menu
                .lock()
                .map_err(|_| "settings menu lock poisoned".to_owned())?;
            let state = self
                .settings_catalog
                .lock()
                .map_err(|_| "settings catalog lock poisoned".to_owned())?;
            settings_menu_projection(&menu, state.clone(), "")
        };
        let statusline_menu = {
            let menu = self
                .statusline_menu
                .lock()
                .map_err(|_| "statusline menu lock poisoned".to_owned())?;
            let state = self
                .settings_catalog
                .lock()
                .map_err(|_| "settings catalog lock poisoned".to_owned())?;
            statusline_menu_projection(&menu, state.clone())
        };
        let workspace_access_guard = self
            .workspace_access
            .lock()
            .map_err(|_| "workspace access lock poisoned".to_owned())?;
        let workspace_menu = {
            let menu = self
                .workspace_menu
                .lock()
                .map_err(|_| "workspace menu lock poisoned".to_owned())?;
            workspace_menu_projection(
                &menu,
                self.workspace_root.to_str().unwrap_or_default(),
                &workspace_access_guard,
            )
        };
        let help_menu = {
            let menu = self
                .help_menu
                .lock()
                .map_err(|_| "help menu lock poisoned".to_owned())?;
            help_menu_projection(&menu, SLASH_REGISTRY, "")
        };
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?;
        let skills = self.skills.lock().map_err(|_| "skills lock poisoned".to_owned())?;
        let skills_menu = skills_menu_projection(&skills);
        let usage = self
            .usage_menu
            .lock()
            .map_err(|_| "usage menu lock poisoned".to_owned())?;
        let usage_menu = usage_menu_projection(&usage);
        let mut model_cache = self
            .model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned".to_owned())?;
        frame.model_capabilities = ModelId::new(session.model.as_str())
            .ok()
            .and_then(|model| {
                model_cache
                    .metadata_for_model(&model)
                    .map(|metadata| trogonai_harness_gateway::Capabilities::resolve(model.as_str(), Some(&metadata)))
            })
            .unwrap_or_default();
        let model_menu_items = render_model_menu_items(&model_cache.menu.items);
        let model_menu_options = model_cache.menu.options_view();
        let model_menu = model_menu_projection(ModelMenuSource {
            active: model_cache.menu.active,
            load_state: render_model_menu_load_state(model_cache.menu.load_state),
            catalog_state: render_model_menu_catalog_state(model_cache.menu.catalog_state),
            items: &model_menu_items,
            provider_index: model_cache.menu.provider_index(),
            selected_index: model_cache.menu.selected_index,
            window_start: model_cache.menu.window_start,
            query: model_cache.menu.query(),
            options: render_model_menu_options(model_menu_options.as_ref()),
        });
        let mcp_menu_state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(
            &*self.mcp_menu.lock().map_err(|_| "mcp menu lock poisoned".to_owned())?,
        );
        frame.mcp_menu_health = mcp_menu_state.active.then(|| self.mcp_health_snapshot());
        let mcp_menu_view = self
            .mcp_menu_view
            .lock()
            .map_err(|_| "mcp menu view lock poisoned".to_owned())?;
        let mcp_menu_rows = frame
            .mcp_menu_health
            .as_ref()
            .map(|health| {
                compose_native_mcp_menu_rows(
                    mcp_menu_state,
                    &mcp_menu_view,
                    health,
                    transcript.layout.rows(),
                    transcript.layout.cols(),
                )
            })
            .unwrap_or_default();
        drop(mcp_menu_view);
        let mcp_menu_rows = {
            let fork_menu = self
                .fork_menu
                .lock()
                .map_err(|_| "fork menu lock poisoned".to_owned())?;
            if fork_menu.is_open() {
                fork_menu.rows(
                    &RenderTheme::default(),
                    transcript.layout.cols(),
                    trogonai_harness_tui::mcp_menu_presentation::inline_row_budget(transcript.layout.rows()),
                )
            } else {
                mcp_menu_rows
            }
        };
        let auth_picker = self
            .auth_picker
            .lock()
            .map_err(|_| "auth picker lock poisoned".to_owned())?;
        let (info_panel_lines, info_panel_scroll) = {
            let mut panel = self
                .info_panel
                .lock()
                .map_err(|_| "info panel lock poisoned".to_owned())?;
            if let Some((id, saved)) = live_session_record.as_ref() {
                panel.refresh_status_session(id, *saved);
            }
            (panel.lines(transcript.layout.cols()), panel.scroll())
        };
        let committed_at_ms = i64::try_from(self.clock.elapsed().as_millis()).unwrap_or(i64::MAX);
        let status_title = self.program_status_title(&session_persistence);
        let mut reporter = self.program_status.lock().map_err(|_| "program status lock poisoned")?;
        reporter.set_title(status_title);
        reporter.note_compaction(&compaction);
        if transcript.terminal_reset_pending {
            reporter.invalidate();
        }
        let activity = if let Some(projection) = approval.projection() {
            program_status::Activity::Permission(program_status::Message::new(projection.request().label().as_bytes()))
        } else if let Some(projection) = question_prompt_projection {
            program_status::Activity::Question(program_status::Message::new(
                projection.current.map_or("", |entry| entry.question).as_bytes(),
            ))
        } else if reporter.has_pending_result() || reporter.has_settled_turn() {
            program_status::Activity::Settled
        } else if stream.active
            || pending_prompt_activity
            || busy
            || compaction
                .operation
                .as_ref()
                .is_some_and(|operation| operation.active())
        {
            program_status::Activity::Working
        } else {
            program_status::Activity::Settled
        };
        let outcome = flush_native_frame(
            self.output,
            &mut transcript,
            &mut frame,
            &session,
            committed_at_ms,
            stream,
            pending_prompt_activity,
            now_ms,
            approval.projection(),
            question,
            ctrl_c_pending,
            esc_clear_armed,
            esc_interrupt_armed,
            session_menu,
            settings_menu,
            statusline_menu,
            workspace_menu,
            help_menu,
            skills_menu,
            usage_menu,
            model_menu,
            McpMenuRows { rows: &mcp_menu_rows },
            auth_picker.view(),
            InfoPanelRows {
                lines: &info_panel_lines,
                scroll: info_panel_scroll,
            },
        )?;
        let _ = reporter.write_to(self.output, activity);
        Ok(outcome)
    }

    fn collect_loop_facts(&self) -> Result<(), String> {
        if let Some(upgrade) = self.upgrade.upgrade()
            && upgrade.take_render_dirty()
        {
            self.frame
                .lock()
                .map_err(|_| "native frame state lock poisoned")?
                .upgrade_status = upgrade.status_label();
            self.transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned")?
                .render_requests
                .request(Reason::Footer);
        }
        self.poll_pending_skills();
        self.poll_native_login();
        self.poll_mcp_configuration_on_use()?;
        self.poll_native_mcp_reload()?;
        self.poll_mcp_commands_after_refresh()?;
        self.poll_added_mcp_authentication()?;
        self.poll_native_mcp_sign_in()?;
        self.poll_pending_credential();
        self.poll_session_catalog_warmup();
        self.poll_interrupted_hint()?;
        self.poll_model_catalog();
        self.poll_usage_dashboard();
        self.write_plan_warnings()?;
        self.refresh_plan_status()?;
        if self
            .resizes
            .lock()
            .map_err(|_| "terminal resize watch lock poisoned".to_owned())?
            .as_mut()
            .is_some_and(|watch| watch.take_resized())
        {
            trogonai_harness_core::app::RESIZE_INTERLOCK.note_resize_signal();
        }
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::collect_pending_submission_facts(self);
        self.repaint_mcp_menu_on_health_change()?;
        if let Some(notice) = self.take_mcp_startup_health_notice() {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                SemanticNotice::new("mcp", trogonai_harness_types::NoticeTone::Warning, notice),
                true,
            )?;
        }
        if let Some(notice) = trogonai_harness_interaction::app_commands::shell_snapshot_notice(
            trogonai_harness_tooling::shell_snapshot::installed(),
        ) {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        if let Some(completion) =
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::take_mcp_authentication_completion(self)?
        {
            let notice = match completion {
                trogonai_harness_core::app::McpAuthenticationCompletion::Authenticated { server_name } => {
                    SemanticNotice::new(
                        "mcp",
                        trogonai_harness_types::NoticeTone::Information,
                        format!("Authenticated MCP server '{server_name}'."),
                    )
                }
                trogonai_harness_core::app::McpAuthenticationCompletion::IssuerMismatch { server_name, mismatch } => {
                    SemanticNotice::new(
                        "mcp",
                        trogonai_harness_types::NoticeTone::Warning,
                        trogonai_harness_mcp::command::issuer_mismatch_message(&server_name, &mismatch),
                    )
                }
                trogonai_harness_core::app::McpAuthenticationCompletion::Failed { server_name, error } => {
                    SemanticNotice::new(
                        "mcp",
                        trogonai_harness_types::NoticeTone::Warning,
                        format!("MCP authentication for '{server_name}' failed: {error}."),
                    )
                }
            };
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        Ok(())
    }

    fn collect_worker_events(&self, notifications: &dyn NotificationProvider) -> Result<(), String> {
        apply_pending_notification_preferences(&self.pending_notification_preferences, notifications);
        let result = native_worker::collect(self, notifications);
        play_queued_attention(&self.attention_queued, notifications);
        self.flush_durable_queue_commits()?;
        result
    }

    async fn suspend_to_job_control(&self) -> Result<(), String> {
        let result = trogonai_harness_host_native::job_control::NativeJobControl::new()
            .suspend()
            .map_err(|error| error.to_string());
        self.program_status
            .lock()
            .map_err(|_| "program status lock poisoned")?
            .invalidate();
        self.frame
            .lock()
            .map_err(|_| "native frame state lock poisoned")?
            .shadow = None;
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned")?
            .render_requests
            .request(Reason::Footer);
        result
    }

    fn direct_terminal_available(&self) -> bool {
        trogonai_harness_terminal::host::is_supported()
    }

    fn submit_direct_terminal(&self, command: &str) -> Result<(), String> {
        let command_text =
            trogonai_harness_terminal::text::CommandText::new(command).map_err(|error| error.to_string())?;
        let route = PromptRoute {
            model: ModelId::new(DEFAULT_MODEL).map_err(|error| error.to_string())?,
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        };
        let mut prompt = QueuedPrompt::new(
            format!("!{command}"),
            route,
            PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        prompt.turn_id = trogonai_harness_types::TurnId::new(self.tracer.next_turn().get());
        let turn_id = prompt.turn_id;
        let mut direct = self
            .direct_commands
            .lock()
            .map_err(|_| "direct command lock poisoned")?;
        direct.insert(turn_id, command_text);
        let result = self.enqueue_durable_input(prompt, None, native_turn_queue::InputKind::TerminalCommand);
        if result.is_err() {
            direct.remove(&turn_id);
        }
        drop(direct);
        result?;
        Ok(())
    }

    fn admit_submitted_text_prompt(
        &self,
        prompt: &str,
        images: &[trogonai_harness_types::ImageAttachment],
    ) -> Result<bool, String> {
        let mut submission = self
            .submission
            .lock()
            .map_err(|_| "submission state lock poisoned".to_owned())?;
        let mut effects = NativeSubmissionEffects { runtime: self };
        // The images arrive with the prompt they were attached to: the
        // application has been carrying them since `/image` handed them over,
        // and the submission is what takes responsibility for their snapshots
        // from here.
        let installed = trogonai_harness_core::app_submission_composition::Runtime::install_pending_submission(
            &mut submission,
            &mut effects,
            &self.tracer,
            prompt,
            images,
            &[],
        )
        .map_err(|error| error.to_string())?;
        if installed == trogonai_harness_core::app_pending_submission_runtime::PendingInstall::Installed {
            if let Some(pending) = submission.pending.as_ref() {
                trogonai_harness_core::app_pending_submission_runtime::PendingSubmissionEffects::adopt_pending_user_prompt(
                    &mut effects, &pending.draft,
                )?;
            }
            return Ok(true);
        }
        drop(submission);
        // This prompt cannot wait behind the one already waiting, and has no
        // route before the key arrives. Refusing it keeps it in the composer.
        if self.awaiting_prompt_credential() {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                self,
                SemanticNotice::new(
                    "prompt",
                    trogonai_harness_types::NoticeTone::Warning,
                    "The provider key is still loading. Send this prompt again in a moment.",
                ),
                true,
            )?;
            return Ok(false);
        }
        let queued =
            trogonai_harness_core::app_submission_composition::Runtime::snapshot_and_admit_interactive_prompt_with_skill_bindings(
                &mut effects,
                prompt,
                images,
                &[],
            )?;
        Ok(queued)
    }

    fn note_submitted_prompt_frame_committed(&self) {
        let Ok(mut submission) = self.submission.lock() else {
            return;
        };
        let mut effects = NativeSubmissionEffects { runtime: self };
        trogonai_harness_core::app_pending_submission_runtime::AppPendingSubmissionRuntime::note_committed_frame(
            &mut submission,
            &mut effects,
            &self.tracer,
        );
    }

    fn collect_pending_submission_facts(&self) {
        let Ok(mut submission) = self.submission.lock() else {
            return;
        };
        let mut effects = NativeSubmissionEffects { runtime: self };
        trogonai_harness_core::app_submission_composition::Runtime::collect_pending_submission_facts(
            &mut submission,
            &mut effects,
            &self.tracer,
            &NativeImageAdmission::new(self),
        );
    }

    fn rebind_after_init(&self) {
        self.record_lifecycle("rebind_after_init");
    }

    fn start_worker_loop(&self) -> Result<(), String> {
        if self.worker_started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.worker_shutdown.store(false, Ordering::SeqCst);
        {
            let join = self
                .worker_join
                .lock()
                .map_err(|_| "worker join lock poisoned".to_owned())?;
            if join.is_none() {
                drop(join);
                spawn_native_worker_thread(self)?;
            }
        }
        self.record_lifecycle("start_worker_loop");
        Ok(())
    }

    fn cancel_active_turn(&self) {
        NativeAppRuntimeComposition::cancel_active_turn(self);
    }

    fn route_approval_byte(&self, byte: u8) -> Result<bool, String> {
        NativeAppRuntimeComposition::route_approval_byte(self, byte)
    }

    fn route_approval_action(&self, action: InputAction) -> Result<bool, String> {
        NativeAppRuntimeComposition::route_approval_action(self, action)
    }

    fn question_prompt_active(&self) -> bool {
        NativeAppRuntimeComposition::question_prompt_active(self)
    }

    fn question_freeform_selected(&self) -> bool {
        NativeAppRuntimeComposition::question_freeform_selected(self)
    }

    fn route_question_byte(&self, byte: u8, question: Option<QuestionAction>) -> Result<bool, String> {
        NativeAppRuntimeComposition::route_question_byte(self, byte, question)
    }

    fn route_question_action(&self, action: InputAction, question: Option<QuestionAction>) -> Result<bool, String> {
        NativeAppRuntimeComposition::route_question_action(self, action, question)
    }

    fn has_active_turn(&self) -> bool {
        NativeAppRuntimeComposition::has_active_turn(self)
    }

    fn cancel_pending_submission_from_ctrl_c(&self) -> bool {
        let Ok(mut submission) = self.submission.lock() else {
            return false;
        };
        let mut effects = NativeSubmissionEffects { runtime: self };
        trogonai_harness_core::app_pending_submission_runtime::AppPendingSubmissionRuntime::cancel_pending_submission(
            &mut submission,
            &mut effects,
            &self.tracer,
            &NativeImageAdmission::new(self),
        )
    }

    fn apply_launch(&self, launch: &AppliedInteractiveLaunch) -> Result<(), String> {
        *self.launch.lock().map_err(|_| "launch lock poisoned".to_owned())? = launch.clone();
        let mut provider_selection = self
            .provider_selection
            .lock()
            .map_err(|_| "provider selection lock poisoned".to_owned())?;
        gateway_pool::ensure_and_warm_for_selection(
            &mut provider_selection,
            Arc::clone(&self.gateway_pool) as Arc<dyn trogonai_harness_host::GatewayHttpPool>,
            self.environment.as_ref(),
            ChatUrl::default().as_str(),
            None,
        );
        self.record_lifecycle("apply_launch");
        Ok(())
    }

    fn start_auto_upgrade(
        &self,
        upgrade: Arc<trogonai_harness_upgrade::AutoUpgrade>,
        build: trogonai_harness_upgrade::CurrentBuild<'_>,
    ) {
        self.record_lifecycle("start_auto_upgrade");
        let Some(startup) = self.startup() else {
            return;
        };
        let executable = Arc::new(NativeRunningExecutable::new());
        if !startup.auto_upgrade
            || self.environment.var("TROGONAI_AGENT_AUTO_UPGRADE").as_deref() == Some("0")
            || !trogonai_harness_upgrade::should_enable_for(executable.as_ref())
        {
            return;
        }
        if let Err(error) = self.upgrade.start(
            upgrade,
            build,
            startup.update_channel,
            native_upgrade::OwnedHost {
                host: self.host.clone(),
                entropy: Arc::clone(&self.entropy),
                environment: Arc::clone(&self.environment),
                executable,
                timer: Arc::clone(&self.timer),
            },
        ) {
            let _ = self.write_domain_notice(
                SemanticNotice::new("upgrade", trogonai_harness_types::NoticeTone::Error, error),
                true,
            );
        }
    }

    async fn apply_ready_upgrade_shortcut(
        &self,
        mut readiness: trogonai_harness_upgrade::UpgradeReadiness,
    ) -> Result<trogonai_harness_upgrade::ApplyOutcome, String> {
        let Some(upgrade) = self.upgrade.upgrade() else {
            self.write_domain_notice(
                SemanticNotice::new(
                    "upgrade",
                    trogonai_harness_types::NoticeTone::Neutral,
                    "auto-upgrade is disabled",
                ),
                true,
            )?;
            return Ok(trogonai_harness_upgrade::ApplyOutcome::NotReady);
        };
        readiness.response_active = self.has_active_turn();
        readiness.queued_prompt_count = self
            .worker
            .lock()
            .map_err(|_| "worker runtime lock poisoned")?
            .queued_prompt_count();
        readiness.question_open = self.question_prompt_active();
        readiness.approval_open = self
            .approval_prompt
            .lock()
            .map_err(|_| "approval prompt lock poisoned")?
            .is_active();
        readiness.session_picker_active = self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned")?
            .session_picker()
            .picker()
            .is_active();
        readiness.transcript_view_active = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned")?
            .full_transcript_active();
        if readiness == trogonai_harness_upgrade::UpgradeReadiness::default()
            && upgrade.state() == trogonai_harness_upgrade::State::Ready
            && !self.upgrade.confirm_apply()
        {
            self.write_domain_notice(
                SemanticNotice::new(
                    "upgrade",
                    trogonai_harness_types::NoticeTone::Neutral,
                    "update ready: press ctrl+g again to reload this conversation; any other key cancels",
                ),
                true,
            )?;
            self.transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned")?
                .render_requests
                .request(Reason::Footer);
            return Ok(trogonai_harness_upgrade::ApplyOutcome::ConfirmationRequested);
        }
        self.upgrade.cancel_confirmation();
        let executable = self
            .upgrade
            .executable()
            .ok_or_else(|| "upgrade executable capability is unavailable".to_owned())?;
        let mut app = native_upgrade::Apply {
            runtime: self,
            prepared: if readiness == trogonai_harness_upgrade::UpgradeReadiness::default()
                && upgrade.state() == trogonai_harness_upgrade::State::Ready
            {
                self.prepare_upgrade_handoff().await
            } else {
                Ok(())
            },
            upgrade,
            readiness,
        };
        trogonai_harness_upgrade::apply_ready_upgrade(&mut app, executable.as_ref()).map_err(|error| error.to_string())
    }

    fn cancel_upgrade_confirmation(&self) -> Result<(), String> {
        if self.upgrade.cancel_confirmation() {
            self.write_domain_notice(
                SemanticNotice::new(
                    "upgrade",
                    trogonai_harness_types::NoticeTone::Neutral,
                    "upgrade reload cancelled",
                ),
                true,
            )?;
            self.transcript
                .lock()
                .map_err(|_| "transcript runtime lock poisoned")?
                .render_requests
                .request(Reason::Footer);
        }
        Ok(())
    }

    async fn prepare_resume_handoff_for_upgrade(&self) -> Result<(), String> {
        self.prepare_upgrade_handoff().await
    }

    fn request_resume_handoff_for_upgrade(&self) {
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .request_upgrade_resume_handoff();
    }

    fn start_resumed_session_warmup(&self) {
        let requested = self
            .launch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requested_resume
            .clone();
        if let Some(LaunchResumeTarget::Pick) = requested {
            // A `--pick` launch is the `/resume` menu opened before the first frame.
            let _ = block_on(self.open_session_menu(SessionPickerScope::CurrentWorkspace, ""));
            if let Ok(mut transcript) = self.transcript.lock() {
                transcript.render_requests.request(Reason::Footer);
            }
        } else if requested.is_some()
            && let Err(failure) = block_on(self.resume_requested_session())
        {
            let _ = block_on(self.start_fresh_writable());
            // Only "there is nothing to go back to" is an ordinary reason to open a blank
            // session unannounced. A session that exists but was refused (a record from a newer
            // log, a lock held elsewhere) is left as found, and the person is told why the
            // screen is empty.
            if !failure.is_nothing_saved()
                && let Ok(mut transcript) = self.transcript.lock()
            {
                transcript.write_notice(
                    SemanticNotice::new(
                        "resume",
                        trogonai_harness_types::NoticeTone::Error,
                        format!("Could not resume the session: {failure}. The saved session was left as it was."),
                    ),
                    true,
                );
            }
        }
        self.record_lifecycle("start_resumed_session_warmup");
    }

    fn start_model_cache_warmup(&self) {
        self.record_lifecycle("start_model_cache_warmup");
        let startup_snapshot = self.startup();
        let (Some(source), Some(startup)) = (self.model_catalog_warmup.as_ref(), startup_snapshot.as_ref()) else {
            return;
        };
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        if let Ok(mut model_cache) = self.model_cache.lock() {
            model_cache.start_warmup(Arc::clone(source), startup.model_catalog_access(now));
        }
    }

    async fn start_file_index(&self) -> Result<(), String> {
        self.record_lifecycle("start_file_index");
        if let Some(workspace) = &self.file_workspace {
            workspace.start_index_in_background(self.file_index_waker());
        }
        Ok(())
    }

    async fn file_completions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<trogonai_harness_workspace::FileCompletion>, String> {
        let Some(workspace) = self.file_workspace.clone() else {
            return Ok(Vec::new());
        };
        workspace
            .file_completions(query, limit)
            .await
            .map_err(|error| error.to_string())
    }

    fn file_index_state(&self) -> trogonai_harness_workspace::IndexState {
        self.file_workspace()
            .map_or(trogonai_harness_workspace::IndexState::Idle, |workspace| {
                workspace.index_state()
            })
    }

    fn file_workspace(&self) -> Option<std::sync::MutexGuard<'_, trogonai_harness_workspace::WorkspaceRuntime>> {
        self.file_workspace.as_ref().map(|workspace| workspace.lock())
    }

    fn update_frame_file_picker(
        &self,
        picker: Option<trogonai_harness_core::file_picker_frame::FilePickerFrame>,
    ) -> Result<bool, String> {
        self.frame
            .lock()
            .map_err(|_| "native frame state lock poisoned".to_owned())?
            .file_picker = picker;
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .render_requests
            .request(Reason::Footer);
        Ok(true)
    }

    fn painted_file_picker_rows(&self) -> Option<u16> {
        self.frame.lock().ok().and_then(|frame| frame.painted_file_picker_rows)
    }

    fn shutdown(&self, capture_resume_handoff: bool) -> Option<ResumeHandoff> {
        *self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.upgrade.stop();
        self.record_lifecycle("shutdown");
        trogonai_harness_cli::hook_component_selection::retire_after_session_end();
        self.end_session_hooks();
        // Measured from here, so a hook releasing what it claimed (bounded by
        // its own deadline) does not eat into the time the worker has to stop.
        let shutdown_deadline = std::time::Instant::now() + Duration::from_millis(1500);
        let started = self.clock.elapsed();
        let mut previous = started;
        let mut step = 0_u8;
        let mut stages = Vec::new();
        let mut mark = |stage: &'static str| {
            step = step.saturating_add(1);
            let now = self.clock.elapsed();
            let step_ms = i64::try_from(now.saturating_sub(previous).as_millis()).unwrap_or(i64::MAX);
            let total_ms = i64::try_from(now.saturating_sub(started).as_millis()).unwrap_or(i64::MAX);
            trace_log!(
                *self.tracer,
                "shutdown",
                "event=shutdown_stage stage={stage} step={step} step_ms={step_ms} total_ms={total_ms}"
            );
            if stages.len() < trace_report::LAST_SHUTDOWN_MAX_STAGES {
                stages.push(ShutdownStage {
                    name: stage,
                    step_ms,
                    total_ms,
                });
            }
            previous = now;
        };
        // Cancel the in-flight turn before joining so Ctrl-C does not hang on
        // a blocked HTTP stream until the gateway finishes.
        self.cancel_active_turn();
        self.discard_interrupted_hint();
        mark("cancel_active_turn");
        if let Some(pending) = self
            .mcp_authentication_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pending.shutdown(shutdown_deadline);
        }
        mark("cancel_mcp_authentication");

        // A still-running skill discovery is joined, not abandoned, before
        // terminal input ownership is released: the thread still owns
        // filesystem handles, and a half-finished catalog is no longer
        // useful once the session is tearing down.
        if let Some(pending) = self
            .pending_skills
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pending.join_for_shutdown();
        }
        mark("join_pending_skills");
        // A still-running stored-credential read is joined the same way: it
        // still owns `SecretStore`/session handles, and a half-finished
        // resolution is no longer useful once the session is tearing down.
        if let Some(pending) = self
            .pending_credential
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pending.join_for_shutdown();
        }
        mark("join_pending_credential");
        self.worker_shutdown.store(true, Ordering::SeqCst);
        // A direct command the worker already took off the queue is no longer
        // in `queued_prompt_drafts`, and the worker may stop before it takes
        // the registration. Clear every accepted registration here instead of
        // matching only prompts still queued.
        self.direct_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        {
            let mut worker = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            worker.request_shutdown();
        }
        mark("request_worker_shutdown");
        self.worker_cv.notify_all();
        mark("notify_worker");
        let mut worker_detached = false;
        if let Some(handle) = self
            .worker_join
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            // ureq reads are not interruptible by CancelToken while blocked, so
            // a cooperative cancel may not finish promptly. Bound the join so
            // Ctrl-C can leave the process instead of hanging until the socket
            // produces the next byte.
            let finished = Arc::new(AtomicBool::new(false));
            let done = Arc::clone(&finished);
            std::thread::spawn(move || {
                let _ = handle.join();
                done.store(true, Ordering::SeqCst);
            });
            let deadline = shutdown_deadline;
            while !finished.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            worker_detached = !finished.load(Ordering::SeqCst);
        }
        mark("join_worker");
        let mcp = self.mcp_seams.shutdown_runtime(&self.mcp);
        if let Some(mut mcp) = mcp {
            mcp.retire(
                &trogonai_harness_mcp::legacy_url_registry::Waiters::default(),
                &self.tracer,
            );
            block_on(mcp.close(
                &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
                trogonai_harness_mcp::streamable_http::PostSeams {
                    http: self.mcp_seams.http.as_ref(),
                    clock: self.clock,
                    timer: self.timer.as_ref(),
                },
            ));
        }
        self.mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown(&self.mcp, shutdown_deadline);
        mark("close_mcp");
        self.worker_started.store(false, Ordering::SeqCst);
        mark("worker_stopped");
        if worker_detached {
            // The worker owns any admitted writer operation and its completion
            // receipt. Taking its persistence/queue locks here defeats bounded join.
            return None;
        }
        self.park_turn_writable();
        self.settle_finished_prompts_for_shutdown();
        mark("settle_finished_prompts");
        if capture_resume_handoff {
            let host = self.session_host();
            let mut persistence = self
                .session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *self.handoff.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                block_on(persistence.close_native_session(&host));
        }
        let handoff = if capture_resume_handoff {
            let handoff = self
                .handoff
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            mark("capture_resume_handoff");
            handoff
        } else {
            mark("shutdown_complete");
            None
        };
        self.persist_last_shutdown_report(&stages);
        handoff
    }

    async fn snapshot_and_queue_prompt(
        &self,
        prompt: &str,
        _skill_spans: &[trogonai_harness_agent::prompt_queue::SkillDisplaySpan],
        _review_draft: Option<&trogonai_harness_agent::prompt_queue::QueueReviewDraft>,
        recovery_checkpoint: Option<&trogonai_harness_session::durable_state::RecoveryCheckpoint>,
    ) -> Result<bool, String> {
        self.record_lifecycle("snapshot_and_queue_prompt");
        match recovery_checkpoint {
            Some(checkpoint) => self.queue_recovery_checkpoint(checkpoint),
            None => self.queue_prompt_text(prompt),
        }
    }

    fn sync_worker_after_prompt_queue(&self) {
        self.record_lifecycle("sync_worker_after_prompt_queue");
    }

    async fn process_next_cooperative_prompt(&self) -> Result<(), String> {
        self.record_lifecycle("process_next_cooperative_prompt");
        self.worker_cv.notify_one();
        Ok(())
    }

    async fn handle_command(&self, command: &str) -> Result<(), String> {
        let mut handlers = NativeCommandHandlers::new(self);
        AppCommandHandlers::<NativeCommandHandlers<'_, '_>>::route(&mut handlers, command)?;
        handlers.finish().await
    }

    /// Refuses a prompt before it is shown as started when the selected
    /// configured provider reads a key and none resolved, naming the key.
    ///
    /// A credential still loading in the background is not a missing one,
    /// so the prompt goes ahead and waits for that read once it is submitted.
    async fn ensure_prompt_credential(&self) -> Result<bool, String> {
        if self.credential_resolution_pending() {
            return Ok(true);
        }
        let Some(startup) = self.startup() else {
            return Ok(true);
        };
        let Some(notice) = trogonai_harness_core::app_auth_composition::missing_prompt_credential_refusal(
            startup.active_provider,
            startup.credential.is_some(),
            &startup.configured_providers,
        ) else {
            return Ok(true);
        };
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        Ok(false)
    }

    async fn open_setup_hub(&self) -> Result<(), String> {
        self.native_setup_hub().await
    }

    async fn run_login_command(&self) -> Result<(), String> {
        self.native_open_login_picker().await
    }

    async fn run_logout_command(&self) -> Result<(), String> {
        self.native_gateway_logout().await
    }

    async fn process_queued_prompt(
        &self,
        prompt: QueuedPrompt,
    ) -> Result<(), trogonai_harness_agent::turn_execution::TurnExecutionError> {
        self.process_queued_prompt_sync(prompt)
            .map_err(trogonai_harness_agent::turn_execution::TurnExecutionError::Composition)
    }

    fn has_prior_session_turns(&self) -> bool {
        !self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .history()
            .is_empty()
    }

    async fn clear_session(&self) -> Result<(), String> {
        self.start_fresh_writable().await?;
        self.change_tracker.lock().await.clear();
        self.record_lifecycle("clear_session");
        Ok(())
    }

    async fn new_session(&self) -> Result<(), String> {
        self.start_fresh_writable().await?;
        self.change_tracker.lock().await.clear();
        self.record_lifecycle("new_session");
        Ok(())
    }

    async fn reset_session(&self) -> Result<(), String> {
        self.start_fresh_writable().await?;
        self.change_tracker.lock().await.clear();
        *self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned".to_owned())? = SessionPersistence::default();
        self.record_lifecycle("reset_session");
        Ok(())
    }

    async fn prepare_live_session_resume(&self, _options: &SessionLogOptions) -> Result<(), String> {
        self.record_lifecycle("prepare_live_session_resume");
        Ok(())
    }

    async fn finish_live_session_resume(&self) -> Result<(), String> {
        let state = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .ok_or_else(|| "resumed writable session is unavailable".to_owned())?
            .state()
            .clone();
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restore(
                RestoredSession::new(state.conversation_language.clone(), state.history.turns().to_vec())
                    .with_context_history_start(state.history.context_start())
                    .with_permissions(state.permission_state.clone()),
            )
            .map_err(|error| error.to_string())?;
        {
            trogonai_harness_session::update_stale_shell_handles(
                &mut self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                state.history.turns(),
                &self.managed_executions,
            );
        }
        // Before the queue and a paused turn are taken up again: both are
        // routed through the provider and credential in force.
        self.restore_saved_route(&state.preferences).await?;
        self.restore_durable_queue()?;
        native_worker::replay_saved_session(self, &state).await?;
        self.continue_paused_recovery(&state);
        self.change_tracker.lock().await.clear();
        self.record_lifecycle("finish_live_session_resume");
        Ok(())
    }

    async fn resume_selected_session(&self) -> Result<bool, SessionResumeError> {
        self.resume_requested_session().await
    }

    fn start_session_menu_choice(&self) -> Option<Result<bool, SessionResumeError>> {
        if !self.session_menu_active() {
            return Some(block_on(self.resume_requested_session()));
        }
        let mut choice = self
            .session_menu_choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A session still opening from this picker's choice: this Enter waits on it.
        // Closing the picker detaches an open, so the slot never holds a cancelled one.
        if choice.is_some() {
            return None;
        }
        let chosen = {
            let mut persistence = self
                .session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let picker = persistence.session_picker_mut();
            // The load-more row, or a menu still loading, names no session.
            let Some(id) = picker.picker().selected_id().cloned() else {
                return Some(Ok(false));
            };
            picker.begin_resume().then_some(id)
        };
        let id = chosen?;
        match self.spawn_session_menu_choice(id) {
            Ok(task) => *choice = Some(task),
            Err(error) => return Some(Err(SessionResumeError::Failed(error.to_string()))),
        }
        drop(choice);
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
        self.record_lifecycle("start_session_menu_choice");
        None
    }

    fn take_session_menu_choice(&self) -> Option<Result<bool, SessionResumeError>> {
        let task = self
            .session_menu_choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_if(|task| task.is_finished())?;
        let opened = task
            .join()
            .unwrap_or_else(|_| Err(SessionResumeError::Failed("session resume thread panicked".to_owned())));
        let still_wanted = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_picker()
            .picker()
            .is_resuming();
        // Esc closed the picker while the session opened: dropping it lets the session go.
        if !still_wanted {
            return None;
        }
        Some(opened.and_then(|writable| block_on(self.install_resumed_session(writable))))
    }

    fn session_menu_active(&self) -> bool {
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_picker()
            .picker()
            .is_active()
    }

    fn refuse_session_menu_choice(&self, failure: trogonai_harness_session::ResumeFailure) {
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_picker_mut()
            .refuse_selection(failure);
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
        self.record_lifecycle("refuse_session_menu_choice");
    }

    async fn open_session_menu(&self, scope: SessionPickerScope, query: &str) -> Result<(), String> {
        let rows = self.terminal_rows();
        let turn_active_id = self
            .writable
            .lock()
            .map_err(|_| "writable session lock poisoned".to_owned())?
            .as_ref()
            .map(|writable| writable.active_id().clone());
        let now = self.clock.elapsed();
        let request = {
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            let active_id = persistence.active_session_id().cloned().or(turn_active_id);
            persistence
                .session_picker_mut()
                .open(scope, query, active_id.as_ref(), rows, now);
            persistence.session_picker_mut().take_page_request()
        };
        if let Some(request) = request {
            let host = self.session_host();
            let generation = request.generation();
            let outcome = list_resumable_page_for_scope(&self.session_store, &request, &host).await;
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            finish_session_page(persistence.session_picker_mut(), generation, outcome, now, rows);
        }
        self.record_lifecycle("open_session_menu");
        Ok(())
    }

    fn search_session_menu(&self, query: &str) -> Result<(), String> {
        let rows = self.terminal_rows();
        let now = self.clock.elapsed();
        let request = {
            let mut persistence = self
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            let picker = persistence.session_picker_mut();
            if !picker.picker().is_active() || picker.picker().query() == query {
                return Ok(());
            }
            picker.search(query, now);
            picker.take_page_request()
        };
        let Some(request) = request else {
            return Ok(());
        };
        let host = self.session_host();
        let generation = request.generation();
        let outcome = block_on(list_resumable_page_for_scope(&self.session_store, &request, &host));
        let mut persistence = self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned".to_owned())?;
        finish_session_page(persistence.session_picker_mut(), generation, outcome, now, rows);
        Ok(())
    }

    async fn load_more_session_picker(&self) -> Result<bool, String> {
        let chosen = self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned".to_owned())?
            .session_picker_mut()
            .load_more();
        self.dispatch_session_page_request();
        if chosen && let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
        self.record_lifecycle("load_more_session_picker");
        Ok(chosen)
    }

    fn move_session_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let rows = self.terminal_rows();
        let stream_active = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active;
        let mut persistence = self
            .session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let painted = session_picker_painted_items(persistence.session_picker().picker(), rows);
        let moved = route_session_picker_move(persistence.session_picker_mut(), stream_active, step, painted);
        sync_session_picker_to_painted_rows(persistence.session_picker_mut(), rows);
        drop(persistence);
        // Moving onto the last loaded session queues the next page.
        self.dispatch_session_page_request();
        moved
    }

    fn close_session_menu(&self) {
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session_picker_mut()
            .cancel();
        // A session still opening is detached, not waited on: a reopened picker can choose
        // again at once, and nothing is left to join the stale open, so its result (and any
        // session it opens, which its thread drops) never reaches the app (#3250).
        drop(
            self.session_menu_choice
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        self.record_lifecycle("close_session_menu");
    }

    fn open_settings_menu(&self, _query: &str) -> Result<(), String> {
        let startup_scrollback = self
            .settings_catalog
            .lock()
            .map_err(|_| "settings catalog lock poisoned".to_owned())?
            .startup_scrollback;
        self.settings_menu
            .lock()
            .map_err(|_| "settings menu lock poisoned".to_owned())?
            .open(startup_scrollback);
        self.record_lifecycle("open_settings_menu");
        Ok(())
    }

    fn move_settings_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let rows = self.terminal_rows();
        let Ok(state) = self.settings_catalog.lock() else {
            return false;
        };
        let snapshot = state.clone();
        drop(state);
        let Ok(mut menu) = self.settings_menu.lock() else {
            return false;
        };
        menu.move_selection(&snapshot, "", step, rows)
    }

    fn close_settings_menu(&self) {
        if let Ok(mut menu) = self.settings_menu.lock() {
            menu.close();
        }
        self.record_lifecycle("close_settings_menu");
    }

    fn open_statusline_menu(&self) -> Result<(), String> {
        self.statusline_menu
            .lock()
            .map_err(|_| "statusline menu lock poisoned".to_owned())?
            .open();
        self.record_lifecycle("open_statusline_menu");
        Ok(())
    }

    fn move_statusline_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let Ok(mut menu) = self.statusline_menu.lock() else {
            return false;
        };
        menu.move_selection(step)
    }

    fn close_statusline_menu(&self) {
        if let Ok(mut menu) = self.statusline_menu.lock() {
            menu.close();
        }
        self.record_lifecycle("close_statusline_menu");
    }

    fn open_workspace_menu(&self) -> Result<(), String> {
        self.workspace_menu
            .lock()
            .map_err(|_| "workspace menu lock poisoned".to_owned())?
            .open();
        self.record_lifecycle("open_workspace_menu");
        Ok(())
    }

    fn move_workspace_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let Ok(mut menu) = self.workspace_menu.lock() else {
            return false;
        };
        let Ok(access) = self.workspace_access.lock() else {
            return false;
        };
        menu.step(step, access.directories())
    }

    fn close_workspace_menu(&self) {
        if let Ok(mut menu) = self.workspace_menu.lock() {
            menu.close();
        }
        self.record_lifecycle("close_workspace_menu");
    }

    fn open_mcp_menu(&self) -> Result<(), String> {
        self.mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
            .request(Arc::clone(&self.load_mcp_runtime));
        let server_count = self
            .mcp
            .lock()
            .map_err(|_| "mcp runtime lock poisoned".to_owned())?
            .as_ref()
            .map_or(0, |runtime| runtime.servers.len());
        self.mcp_menu_view
            .lock()
            .map_err(|_| "mcp menu view lock poisoned".to_owned())?
            .reset();
        let mut menu = self.mcp_menu.lock().map_err(|_| "mcp menu lock poisoned".to_owned())?;
        match trogonai_harness_mcp::menu_state::apply(
            &mut menu,
            trogonai_harness_mcp::menu_state::Event::Open(server_count),
        ) {
            None => {}
            Some(effect) => debug_assert!(false, "Event::Open never asks for an effect, got {effect:?}"),
        }
        drop(menu);
        self.request_mcp_menu_render();
        self.record_lifecycle("open_mcp_menu");
        Ok(())
    }

    fn move_mcp_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let size = self.window.size(TerminalStream::StandardOutput).ok();
        let rows = size.map_or(24, |size| size.rows());
        let cols = size.map_or(80, |size| size.cols());
        let visible_count = trogonai_harness_tui::mcp_menu_presentation::visible_items_for_budget(
            trogonai_harness_tui::mcp_menu_presentation::inline_row_budget(rows),
        );
        let health = self.mcp_health_snapshot();
        let authorities = self
            .mcp
            .lock()
            .ok()
            .and_then(|runtime| {
                runtime.as_ref().map(|runtime| {
                    runtime
                        .servers
                        .iter()
                        .map(|server| {
                            (
                                server.config.name.clone(),
                                server.config.source,
                                server.authority.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();
        let Ok(mut view) = self.mcp_menu_view.lock() else {
            return false;
        };
        let Ok(mut menu) = self.mcp_menu.lock() else {
            return false;
        };
        if !menu.active {
            return false;
        }
        let delta: i8 = match step {
            trogonai_harness_types::MenuStep::Next => 1,
            trogonai_harness_types::MenuStep::Previous => -1,
        };
        let navigating_details =
            menu.screen == trogonai_harness_mcp::menu_state::Screen::Details && !view.has_sign_in();
        if navigating_details {
            let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*menu);
            menu.selected_server_index =
                view.with_projection(state, &health, |projection| projection.state.selected_server_index);
            menu.selected_index = menu.selected_server_index;
        }
        let event = if menu.screen == trogonai_harness_mcp::menu_state::Screen::Preview {
            trogonai_harness_mcp::menu_state::Event::ScrollPreview {
                delta,
                row_count: usize::from(trogonai_harness_tui::mcp_menu_presentation::preview_visual_row_count(
                    view.preview_display(),
                    cols,
                )),
            }
        } else if menu.screen == trogonai_harness_mcp::menu_state::Screen::Details && view.has_sign_in() {
            let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*menu);
            let row_count = view.with_projection(state, &health, |projection| {
                trogonai_harness_tui::mcp_menu_presentation::server_screen_visual_row_count(projection, cols)
            });
            trogonai_harness_mcp::menu_state::Event::ScrollPreview {
                delta,
                row_count: usize::from(row_count),
            }
        } else {
            let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*menu);
            let item_count = view.with_projection(state, &health, |projection| projection.item_count());
            if item_count == 0 {
                return false;
            }
            trogonai_harness_mcp::menu_state::Event::Move(trogonai_harness_mcp::menu_state::Move {
                delta,
                item_count,
                visible_count: usize::from(visible_count),
            })
        };
        match trogonai_harness_mcp::menu_state::apply(&mut menu, event) {
            None => {}
            Some(effect) => debug_assert!(false, "moving or scrolling never asks for an effect, got {effect:?}"),
        }
        if navigating_details {
            view.details_target =
                native_mcp_menu::NativeMcpMenuView::snapshot_index(&health, menu.selected_server_index)
                    .map(|index| health.servers[index].clone());
            view.details_authority = view.details_target.as_ref().and_then(|target| {
                authorities
                    .iter()
                    .find(|(name, source, _)| *name == target.configured_name && *source == target.source)
                    .map(|(_, _, authority)| authority.clone())
            });
        }
        drop(menu);
        drop(view);
        self.request_mcp_menu_render();
        true
    }

    async fn cycle_mcp_menu_section(&self, step: trogonai_harness_types::MenuStep) -> Result<(), String> {
        let delta: i8 = match step {
            trogonai_harness_types::MenuStep::Next => 1,
            trogonai_harness_types::MenuStep::Previous => -1,
        };
        let effect = trogonai_harness_mcp::menu_state::apply(
            &mut *self.mcp_menu.lock().map_err(|_| "mcp menu lock poisoned".to_owned())?,
            trogonai_harness_mcp::menu_state::Event::CycleSection(delta),
        );
        if let Some(effect) = effect {
            self.run_mcp_menu_effect(effect).await;
        }
        self.request_mcp_menu_render();
        Ok(())
    }

    async fn submit_mcp_menu(&self) -> Result<(), String> {
        let state = self
            .mcp_menu
            .lock()
            .map_err(|_| "mcp menu lock poisoned".to_owned())?
            .clone();
        if !state.active {
            return Ok(());
        }
        if state.screen == menu_state::Screen::Details {
            if self
                .mcp_authentication_pending
                .lock()
                .map_err(|_| "MCP authentication state lock poisoned".to_owned())?
                .is_some()
            {
                return Ok(());
            }
            self.request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::Authenticate);
            return Ok(());
        }
        if state.screen != menu_state::Screen::Browse {
            return Ok(());
        }
        let item_count = self.mcp_menu_item_count();
        if item_count == 0 {
            return Ok(());
        }
        let event = if state.section == menu_state::Section::Servers {
            let health = self.mcp_health_snapshot();
            let Some(index) = native_mcp_menu::NativeMcpMenuView::snapshot_index(&health, state.selected_server_index)
            else {
                return Ok(());
            };
            let target = health.servers[index].clone();
            let authority = self
                .mcp
                .lock()
                .map_err(|_| "MCP runtime lock poisoned".to_owned())?
                .as_ref()
                .and_then(|runtime| {
                    runtime
                        .servers
                        .iter()
                        .find(|server| {
                            server.config.name == target.configured_name && server.config.source == target.source
                        })
                        .map(|server| server.authority.clone())
                });
            let mut view = self
                .mcp_menu_view
                .lock()
                .map_err(|_| "MCP menu view lock poisoned".to_owned())?;
            view.details_target = Some(target);
            view.details_authority = authority;
            menu_state::Event::ShowDetails
        } else {
            menu_state::Event::BeginPreview
        };
        let effect = trogonai_harness_mcp::menu_state::apply(
            &mut *self.mcp_menu.lock().map_err(|_| "mcp menu lock poisoned".to_owned())?,
            event,
        );
        if let Some(effect) = effect {
            self.run_mcp_menu_effect(effect).await;
        }
        self.request_mcp_menu_render();
        Ok(())
    }

    fn request_mcp_menu_confirmation(&self, action: trogonai_harness_mcp::menu_state::Action) {
        if !matches!(
            action,
            menu_state::Action::Authenticate
                | menu_state::Action::Remove
                | menu_state::Action::TrustReject
                | menu_state::Action::TrustApproveAll
        ) {
            return;
        }
        let approval = if action == menu_state::Action::TrustApproveAll {
            let Ok(runtime) = self.mcp.lock() else {
                return;
            };
            let Some(runtime) = runtime.as_ref() else {
                return;
            };
            let names = runtime
                .servers
                .iter()
                .filter(|server| server.config.source == trogonai_harness_mcp::contract::ConfigSource::Workspace)
                .map(|server| trogonai_harness_types::McpServerId::new(server.config.name.clone()))
                .collect::<Result<Vec<_>, _>>();
            let Ok(names) = names else {
                return;
            };
            Some(trogonai_harness_mcp::project_config::ProjectMcpApprovalSnapshot::new(
                names,
            ))
        } else {
            None
        };
        let health = self.mcp_health_snapshot();
        let Ok(mut view) = self.mcp_menu_view.lock() else {
            return;
        };
        let Ok(mut menu) = self.mcp_menu.lock() else {
            return;
        };
        let available_screen = if action == menu_state::Action::TrustApproveAll {
            matches!(menu.screen, menu_state::Screen::Browse | menu_state::Screen::Details)
        } else {
            menu.screen == menu_state::Screen::Details
        };
        if !menu.active || menu.section != menu_state::Section::Servers || !available_screen {
            return;
        }
        if action == menu_state::Action::Authenticate
            && view
                .details_authority
                .as_ref()
                .is_none_or(|authority| authority.is_retiring())
        {
            return;
        }
        let index = if menu.screen == menu_state::Screen::Details && view.details_target.is_some() {
            view.details_target.as_ref().and_then(|target| {
                health.servers.iter().position(|server| {
                    server.configured_name == target.configured_name && server.source == target.source
                })
            })
        } else {
            native_mcp_menu::NativeMcpMenuView::snapshot_index(&health, menu.selected_server_index)
        };
        let Some(index) = index else {
            return;
        };
        if !trogonai_harness_mcp::menu_state::server_action_available(action, &health.servers[index]) {
            return;
        }
        view.confirmation_authority = if action == menu_state::Action::Authenticate {
            view.details_authority.clone()
        } else {
            None
        };
        view.confirmation_target = Some(health.servers[index].clone());
        view.confirmation_approval = approval;
        let _ = trogonai_harness_mcp::menu_state::apply(&mut menu, menu_state::Event::ShowConfirmation(action));
        drop(menu);
        drop(view);
        self.request_mcp_menu_render();
    }

    fn answer_mcp_menu_confirmation(
        &self,
        key: trogonai_harness_core::app_mcp_menu_runtime::McpConfirmationKey,
    ) -> bool {
        let Ok(mut menu) = self.mcp_menu.lock() else {
            return false;
        };
        if !menu.active || menu.screen != menu_state::Screen::Confirm {
            return false;
        }
        let Some(event) = trogonai_harness_core::app_mcp_menu_runtime::confirmation_event(&menu, key) else {
            return true;
        };
        match trogonai_harness_mcp::menu_state::apply(&mut menu, event) {
            None | Some(menu_state::Effect::Cancel(_)) => {}
            Some(menu_state::Effect::Action(request)) => {
                drop(menu);
                block_on(self.run_confirmed_mcp_menu_action(request));
                self.request_mcp_menu_render();
                return true;
            }
            Some(other) => debug_assert!(
                false,
                "answering a question only ever asks for an action or a cancel, got {other:?}"
            ),
        }
        let closed = menu.screen != menu_state::Screen::Confirm;
        drop(menu);
        if closed && let Ok(mut view) = self.mcp_menu_view.lock() {
            view.confirmation_target = None;
            view.confirmation_approval = None;
            view.confirmation_authority = None;
        }
        self.request_mcp_menu_render();
        true
    }

    fn back_mcp_menu(&self) {
        let Ok(mut menu) = self.mcp_menu.lock() else {
            return;
        };
        if menu.screen == trogonai_harness_mcp::menu_state::Screen::Browse {
            drop(menu);
            self.close_mcp_menu();
            return;
        }
        match trogonai_harness_mcp::menu_state::apply(&mut menu, trogonai_harness_mcp::menu_state::Event::Back) {
            None | Some(trogonai_harness_mcp::menu_state::Effect::Cancel(_)) => {}
            Some(other) => debug_assert!(false, "Event::Back only ever asks for Cancel, got {other:?}"),
        }
        drop(menu);
        if let Ok(mut view) = self.mcp_menu_view.lock() {
            view.confirmation_target = None;
            view.confirmation_approval = None;
            view.confirmation_authority = None;
        }
        self.request_mcp_menu_render();
    }

    fn take_mcp_menu_insert(&self) -> Option<String> {
        let insert = self.mcp_menu_view.lock().ok()?.insert()?.to_owned();
        match trogonai_harness_mcp::menu_state::apply(
            &mut *self.mcp_menu.lock().ok()?,
            trogonai_harness_mcp::menu_state::Event::RequestAction(
                trogonai_harness_mcp::menu_state::Action::InsertPreview,
            ),
        ) {
            Some(trogonai_harness_mcp::menu_state::Effect::Action(request))
                if request.action == trogonai_harness_mcp::menu_state::Action::InsertPreview =>
            {
                Some(insert)
            }
            _ => None,
        }
    }

    fn close_mcp_menu(&self) {
        if let Ok(mut menu) = self.mcp_menu.lock() {
            match trogonai_harness_mcp::menu_state::apply(&mut menu, trogonai_harness_mcp::menu_state::Event::Close) {
                None => {}
                // Effects run to completion before the next key is read, so a
                // pending generation here never has work still in flight.
                Some(trogonai_harness_mcp::menu_state::Effect::Cancel(_generation)) => {}
                Some(other) => debug_assert!(false, "Event::Close only ever asks for Cancel, got {other:?}"),
            }
        }
        self.request_mcp_menu_render();
        self.record_lifecycle("close_mcp_menu");
    }

    fn mcp_menu_active(&self) -> bool {
        self.mcp_menu.lock().is_ok_and(|menu| menu.active)
    }

    fn open_help_menu(&self) -> Result<(), String> {
        self.help_menu
            .lock()
            .map_err(|_| "help menu lock poisoned".to_owned())?
            .open();
        self.record_lifecycle("open_help_menu");
        Ok(())
    }

    fn move_help_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let rows = self.terminal_rows();
        let Ok(mut menu) = self.help_menu.lock() else {
            return false;
        };
        menu.step(SLASH_REGISTRY, "", step, rows)
    }

    fn close_help_menu(&self) {
        if let Ok(mut menu) = self.help_menu.lock() {
            menu.close();
        }
        self.record_lifecycle("close_help_menu");
    }

    fn open_skills_menu(&self) -> Result<(), String> {
        self.skills
            .lock()
            .map_err(|_| "skills lock poisoned".to_owned())?
            .open_menu();
        self.record_lifecycle("open_skills_menu");
        Ok(())
    }

    fn move_skills_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let delta: i32 = match step {
            trogonai_harness_types::MenuStep::Next => 1,
            trogonai_harness_types::MenuStep::Previous => -1,
        };
        let Ok(mut skills) = self.skills.lock() else {
            return false;
        };
        skills.move_menu_selection(delta)
    }

    fn close_skills_menu(&self) {
        if let Ok(mut skills) = self.skills.lock() {
            skills.close_menu();
        }
        self.record_lifecycle("close_skills_menu");
    }

    fn open_skills_menu_with_query(&self, target: trogonai_harness_types::Span, query: &str) -> Result<(), String> {
        self.skills
            .lock()
            .map_err(|_| "skills lock poisoned".to_owned())?
            .open_menu_with_query(trogonai_harness_skills::menu::MenuOrigin::Dollar, Some(target), query);
        self.record_lifecycle("open_skills_menu_with_query");
        Ok(())
    }

    fn skills_menu_active(&self) -> bool {
        self.skills.lock().is_ok_and(|skills| skills.menu_visible())
    }

    fn skills_menu_completion(&self) -> Option<trogonai_harness_skills::menu::MentionCompletion> {
        self.skills.lock().ok()?.mention_completion()
    }

    fn open_model_menu(&self) -> Result<(), String> {
        if let Ok(mut skills) = self.skills.lock() {
            skills.close_menu();
        }
        self.revalidate_model_catalog_with(ModelCatalogRevalidation::PickerOpen);
        self.model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned".to_owned())?
            .open_menu();
        self.record_lifecycle("open_model_menu");
        self.request_usage_render();
        Ok(())
    }

    fn close_model_menu(&self) -> Result<(), String> {
        self.model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned".to_owned())?
            .close_menu();
        self.record_lifecycle("close_model_menu");
        self.request_usage_render();
        Ok(())
    }

    fn effort_menu_active(&self) -> bool {
        self.model_cache
            .lock()
            .is_ok_and(|cache| cache.menu.active && cache.menu.effort_only())
    }

    fn effort_menu_inline(&self) -> bool {
        self.model_cache
            .lock()
            .is_ok_and(|cache| cache.menu.active && cache.menu.effort_inline())
    }

    fn highlighted_effort(&self) -> Option<ReasoningEffort> {
        let cache = self.model_cache.lock().ok()?;
        if !cache.menu.effort_only() {
            return None;
        }
        let view = cache.menu.options_view()?;
        view.labels.get(view.selected_index)?.parse().ok()
    }

    async fn open_effort_completion(&self, query: &str) -> Result<(), String> {
        self.finish_effort(query, true).await
    }

    fn model_menu_active(&self) -> bool {
        let Ok(model_cache) = self.model_cache.lock() else {
            return false;
        };
        model_cache.menu.active
    }

    fn model_menu_query(&self) -> String {
        self.model_cache
            .lock()
            .map(|model_cache| model_cache.menu.query().to_owned())
            .unwrap_or_default()
    }

    fn set_model_menu_query(&self, query: &str) -> Result<(), String> {
        self.model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned".to_owned())?
            .set_menu_query(query);
        self.request_usage_render();
        Ok(())
    }

    fn move_model_menu(&self, step: trogonai_harness_types::MenuStep) -> bool {
        let rows = self.terminal_rows();
        let Ok(mut model_cache) = self.model_cache.lock() else {
            return false;
        };
        let items = render_model_menu_items(&model_cache.menu.items);
        let options = model_cache.menu.options_view();
        let visible_items = trogonai_harness_render::footer_model_menu::visible_navigation_items_for_budget(
            model_menu_projection(ModelMenuSource {
                active: model_cache.menu.active,
                load_state: render_model_menu_load_state(model_cache.menu.load_state),
                catalog_state: render_model_menu_catalog_state(model_cache.menu.catalog_state),
                items: &items,
                provider_index: model_cache.menu.provider_index(),
                selected_index: model_cache.menu.selected_index,
                window_start: model_cache.menu.window_start,
                query: model_cache.menu.query(),
                options: render_model_menu_options(options.as_ref()),
            }),
            rows.saturating_sub(3),
        );
        drop(options);
        let moved = model_cache.menu.move_visible_items(step, visible_items);
        drop(model_cache);
        if moved {
            self.request_usage_render();
        }
        moved
    }

    fn model_menu_stage(&self) -> ModelPickerStage {
        self.model_cache
            .lock()
            .map(|model_cache| model_cache.menu.stage())
            .unwrap_or(ModelPickerStage::Model)
    }

    fn step_back_model_menu(&self) -> bool {
        let moved = self
            .model_cache
            .lock()
            .is_ok_and(|mut model_cache| model_cache.menu.step_back());
        if moved {
            self.request_usage_render();
        }
        moved
    }

    async fn accept_model_menu(&self) -> Result<ModelMenuAcceptance, String> {
        let step = self
            .model_cache
            .lock()
            .map_err(|_| "model cache lock poisoned".to_owned())?
            .menu
            .accept();
        let choice = match step {
            ModelMenuStep::NothingSelected => return Ok(ModelMenuAcceptance::NothingSelected),
            ModelMenuStep::Advanced => {
                self.request_usage_render();
                return Ok(ModelMenuAcceptance::Advanced);
            }
            ModelMenuStep::Chosen(choice) => choice,
        };
        let notices = match choice {
            ModelMenuChoice::EffortOnly { model, effort } => {
                let state = self
                    .session_commands
                    .lock()
                    .map_err(|_| "session command state lock poisoned")?
                    .clone();
                if state.model.as_str() != model.as_str() {
                    return Err("current model changed; reopen /effort".to_owned());
                }
                match self.current_effort_request(effort.display_label())? {
                    trogonai_harness_commands::session::EffortRequest::Apply(effort) => {
                        self.apply_current_effort(effort).await?
                    }
                    trogonai_harness_commands::session::EffortRequest::Notice(notice) => {
                        <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(
                            self, notice, true,
                        )?
                    }
                    trogonai_harness_commands::session::EffortRequest::Menu { .. } => {}
                }
                Vec::new()
            }
            ModelMenuChoice::ModelOnly(model) => {
                let model = SettingsModel::new(model.as_str()).map_err(|error| error.to_string())?;
                let mut host = NativeSessionCommandHost::borrow(self).await?;
                let notices = select_catalog_model(&mut host, &model).await;
                host.commit(self)?;
                notices
            }
            ModelMenuChoice::WithOptions {
                model,
                effort,
                fast_mode,
            } => {
                let model = SettingsModel::new(model.as_str()).map_err(|error| error.to_string())?;
                let mut host = NativeSessionCommandHost::borrow(self).await?;
                let effort = effort.unwrap_or_else(|| host.state.effort.clone());
                let fast_mode = fast_mode.unwrap_or(host.state.fast_mode);
                let notices = select_model_from_picker(&mut host, &model, effort, fast_mode).await;
                host.commit(self)?;
                notices
            }
        };
        for notice in notices {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        Ok(ModelMenuAcceptance::Applied)
    }

    fn auth_picker_active(&self) -> bool {
        self.auth_picker.lock().is_ok_and(|state| state.view().active)
    }

    fn move_auth_picker(&self, step: trogonai_harness_types::MenuStep) {
        if let Ok(mut state) = self.auth_picker.lock() {
            let native_auth_picker::NativeAuthPicker { auth, picker, .. } = &mut *state;
            let direction = match step {
                trogonai_harness_types::MenuStep::Previous => trogonai_harness_auth::PickerMove::Previous,
                trogonai_harness_types::MenuStep::Next => trogonai_harness_auth::PickerMove::Next,
            };
            picker.move_selection(auth, direction);
        }
        self.request_usage_render();
    }

    fn back_auth_picker(&self) {
        if let Ok(mut state) = self.auth_picker.lock() {
            if state.picker.sign_in_entry_active()
                && let Some(pending) = state.login.as_ref()
            {
                pending.cancel();
            }
            if state.view().stage == trogonai_harness_auth::PickerStage::Connections {
                state.picker.close();
            } else {
                state.picker.back();
            }
        }
        self.request_usage_render();
    }

    async fn accept_auth_picker(&self) -> Result<(), String> {
        let signing_in = self
            .auth_picker
            .lock()
            .map_err(|_| "auth picker lock poisoned".to_owned())?
            .picker
            .sign_in_entry_active();
        if signing_in {
            self.open_native_sign_in_browser().await;
            return Ok(());
        }
        let choice = {
            let mut state = self
                .auth_picker
                .lock()
                .map_err(|_| "auth picker lock poisoned".to_owned())?;
            let native_auth_picker::NativeAuthPicker { auth, picker, .. } = &mut *state;
            picker.take_choice(auth)
        };
        self.request_usage_render();
        match choice {
            Some(choice) => self.native_apply_auth_choice(choice).await,
            None => Ok(()),
        }
    }

    fn info_panel_active(&self) -> bool {
        self.info_panel.lock().is_ok_and(|panel| panel.is_open())
    }

    fn approval_prompt_active(&self) -> bool {
        self.sync_approval_from_worker();
        self.approval_prompt.lock().is_ok_and(|approval| approval.is_active())
    }

    // A native terminal always has an alternate buffer to give the full
    // transcript, so the screen never has to share the inline frame.
    fn full_transcript_screen_available(&self) -> bool {
        true
    }

    fn full_transcript_screen_active(&self) -> bool {
        self.frame.lock().is_ok_and(|frame| frame.full_transcript.is_open())
    }

    fn transcript_depth(&self) -> trogonai_harness_output::Depth {
        self.transcript
            .lock()
            .map_or(trogonai_harness_output::Depth::Inline, |transcript| {
                transcript.transcript_presentation_depth()
            })
    }

    fn open_full_transcript(&self) -> Result<(), String> {
        self.with_full_transcript_surface(|surface, transcript, metrics| {
            surface.open(self.output, transcript, metrics)
        })?
        .map_err(|error| error.to_string())
    }

    fn close_full_transcript(&self) -> Result<(), String> {
        self.with_full_transcript_surface(|surface, transcript, metrics| {
            surface.close(self.output, transcript, metrics)
        })?
        .map_err(|error| error.to_string())
    }

    fn set_full_transcript_depth(&self, depth: trogonai_harness_output::Depth) -> Result<(), String> {
        self.with_full_transcript_surface(|surface, transcript, _| {
            surface.set_depth(transcript, depth);
        })
    }

    fn scroll_full_transcript(
        &self,
        direction: trogonai_harness_input::MouseWheel,
        step: trogonai_harness_core::input_full_transcript_runtime::ScrollStep,
    ) {
        if let Ok(mut transcript) = self.transcript.lock() {
            trogonai_harness_core::full_transcript_surface::FullTranscriptSurface::scroll(
                &mut transcript,
                direction,
                step,
            );
        }
    }

    fn request_full_transcript_frame(&self) {
        if let Ok(mut frame) = self.frame.lock() {
            frame.full_transcript.invalidate();
        }
    }

    fn request_footer_frame(&self) {
        if let Ok(mut transcript) = self.transcript.lock() {
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn scroll_info_panel(&self, step: trogonai_harness_types::MenuStep) {
        let (rows, cols) = self.transcript.lock().map_or((0, 0), |transcript| {
            (transcript.layout.rows(), transcript.layout.cols())
        });
        if let Ok(mut panel) = self.info_panel.lock() {
            let line_count = panel.lines(cols).len();
            panel.step(step, line_count, rows);
        }
        self.request_usage_render();
    }

    fn take_info_panel_frame_boundary(&self) -> bool {
        self.info_panel.lock().is_ok_and(|panel| panel.take_frame_boundary())
    }

    fn close_info_panel(&self) {
        if let Ok(mut panel) = self.info_panel.lock() {
            panel.close();
        }
        self.request_usage_render();
    }

    fn fork_menu_active(&self) -> bool {
        self.fork_menu.lock().is_ok_and(|menu| menu.is_open())
    }

    fn move_fork_menu(&self, step: trogonai_harness_types::MenuStep) {
        if let Ok(mut menu) = self.fork_menu.lock() {
            menu.step(step);
        }
        self.request_usage_render();
    }

    fn close_fork_menu(&self) {
        if let Ok(mut menu) = self.fork_menu.lock() {
            menu.close();
        }
        self.request_usage_render();
    }

    async fn accept_fork_menu(&self) -> Result<Option<String>, String> {
        let Some((source, turn, prompt)) = self
            .fork_menu
            .lock()
            .map_err(|_| "fork menu lock poisoned".to_owned())?
            .choice()
            .map(|(source, point)| (source.clone(), point.turn(), point.prompt().to_owned()))
        else {
            return Ok(None);
        };
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::close_fork_menu(self);
        let forked = self.fork_live_session(&source, turn).await;
        let notice = match &forked {
            Ok(forked) => SemanticNotice::new(
                "fork",
                trogonai_harness_types::NoticeTone::Neutral,
                format!(
                    "Forked before prompt {turn}. The original session is unchanged: trogonai-agent --resume {}",
                    forked.source_session_id
                ),
            ),
            Err(error) => SemanticNotice::new(
                "fork",
                trogonai_harness_types::NoticeTone::Error,
                format!("Could not fork the session: {error}"),
            ),
        };
        <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        Ok(forked.is_ok().then_some(prompt))
    }

    fn open_usage_menu(&self) {
        let Some(dashboard) = self.usage_dashboard.as_ref() else {
            return;
        };
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let selected = self.startup().and_then(|startup| startup.credential.clone());
        let credential = selected
            .as_ref()
            .filter(|selected| !selected.needs_refresh_at(now))
            .and_then(trogonai_harness_usage::credential::Credential::from_selected);
        match credential {
            Some(credential) => dashboard.open(Some(&credential)),
            None => {
                let source = selected.as_ref().map(|selected| selected.source);
                let provider = self
                    .startup()
                    .map_or(ProviderId::Gateway, |startup| startup.active_provider);
                dashboard.open_unreported(
                    source,
                    provider,
                    trogonai_harness_usage::credential::Unavailable::missing(source),
                    self.startup()
                        .and_then(|startup| trogonai_harness_cli::surface::support::plan_usage_for(&startup)),
                );
            }
        }
        self.install_usage_snapshot();
        self.record_lifecycle("open_usage_menu");
    }

    fn close_usage_menu(&self) {
        if let Ok(mut menu) = self.usage_menu.lock() {
            menu.close();
        }
        if let Some(dashboard) = self.usage_dashboard.as_ref() {
            dashboard.close();
        }
        self.record_lifecycle("close_usage_menu");
    }

    fn usage_menu_active(&self) -> bool {
        self.usage_menu.lock().is_ok_and(|menu| menu.active)
    }

    fn cycle_usage_menu_period(&self, step: trogonai_harness_types::MenuStep) {
        let changed = self.usage_menu.lock().is_ok_and(|mut menu| {
            let period = match step {
                trogonai_harness_types::MenuStep::Next => menu.period.next(),
                trogonai_harness_types::MenuStep::Previous => menu.period.previous(),
            };
            menu.set_period(period)
        });
        if changed {
            self.request_usage_render();
        }
    }

    fn move_usage_menu(&self, step: trogonai_harness_types::MenuStep) {
        let delta = match step {
            trogonai_harness_types::MenuStep::Next => 1,
            trogonai_harness_types::MenuStep::Previous => -1,
        };
        let Some(layout) = self.terminal_layout() else {
            return;
        };
        let moved = self.usage_menu.lock().is_ok_and(|mut menu| {
            let visible = usage_visible_model_items(&menu, layout);
            menu.move_model(delta, visible)
        });
        if moved {
            self.request_usage_render();
        }
    }

    fn open_usage_menu_detail(&self) {
        if self.usage_menu.lock().is_ok_and(|mut menu| menu.open_detail()) {
            self.request_usage_render();
        }
    }

    fn back_usage_menu(&self) {
        let closed_detail = self.usage_menu.lock().is_ok_and(|mut menu| menu.close_detail());
        if !closed_detail {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::close_usage_menu(self);
        }
        self.request_usage_render();
    }

    fn refresh_usage_menu(&self) {
        if let Some(dashboard) = self.usage_dashboard.as_ref() {
            dashboard.refresh();
        }
        self.install_usage_snapshot();
        self.record_lifecycle("refresh_usage_menu");
    }

    fn begin_resume_projection(&self) -> Result<trogonai_harness_render::resume_projection::ResumeProjection, String> {
        let transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript lock poisoned".to_owned())?;
        let created_at_ms = self
            .clock
            .now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(i64::MAX as u128) as i64;
        self.record_lifecycle("begin_resume_projection");
        Ok(trogonai_harness_render::resume_projection::ResumeProjection::init(
            &transcript,
            created_at_ms,
            1,
        ))
    }

    fn install_resume_projection(
        &self,
        mut projection: trogonai_harness_render::resume_projection::ResumeProjection,
    ) -> Result<(), String> {
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript lock poisoned".to_owned())?;
        projection.install(&mut transcript);
        self.record_lifecycle("install_resume_projection");
        Ok(())
    }

    fn persist_resume_view_after_frame(&self) {
        let stale = {
            let writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(writable) = writable.as_ref() {
                writable.resume_view_stale()
            } else {
                drop(writable);
                self.session_persistence
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .writable()
                    .is_some_and(|writable| writable.resume_view_stale())
            }
        };
        if !stale {
            self.record_lifecycle("persist_resume_view_after_frame");
            return;
        }
        let snapshot = {
            let mut transcript = self
                .transcript
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let source = transcript.cached_transcript_source();
            std::str::from_utf8(&source.bytes)
                .ok()
                .and_then(|source| trogonai_harness_session::resume_view::RenderedText::capture(source).ok())
                .and_then(|text| {
                    Some((
                        trogonai_harness_session::Capture {
                            terminal_rows: NonZeroU16::new(transcript.layout.rows())?,
                            terminal_cols: NonZeroU16::new(transcript.layout.cols())?,
                            complete: text.complete(),
                        },
                        text.into_text(),
                    ))
                })
        };
        let mut writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((capture, text)) = snapshot {
            if let Some(writable) = writable.as_mut() {
                let stale = writable.resume_view_stale();
                let result = if stale {
                    block_on(writable.write_resume_view(capture, text))
                } else {
                    Ok(())
                };
                if stale && result.is_ok() {
                    writable.mark_resume_view_current();
                }
            } else {
                drop(writable);
                let mut persistence = self
                    .session_persistence
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(writable) = persistence.writable_mut() {
                    let stale = writable.resume_view_stale();
                    let result = if stale {
                        block_on(writable.write_resume_view(capture, text))
                    } else {
                        Ok(())
                    };
                    if stale && result.is_ok() {
                        writable.mark_resume_view_current();
                    }
                }
            }
        }
        self.record_lifecycle("persist_resume_view_after_frame");
    }

    async fn execute_tool_call(
        &self,
        request: trogonai_harness_agent::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<
        trogonai_harness_agent::tool_contracts::ToolExecutionResult,
        trogonai_harness_agent::parallel_execution::ToolRunError,
    > {
        let call = request.call.clone();
        let limit = OutputLimit {
            max_bytes: request.max_tool_result_bytes,
        };
        let mut result_writer = {
            let mut writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            writable
                .as_mut()
                .and_then(|session| session.child_capability().ok())
                .and_then(|capability| capability.tool_results_writer().ok())
        };
        let gate = Arc::new(
            RuleGate::new(
                self.permission_rules
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            )
            .with_grants(request.session_grants.clone()),
        );
        let dispatcher = Dispatcher::new(self.tool_registry.clone(), gate).with_cancel_deadline(
            Arc::clone(&self.timer),
            trogonai_harness_tooling::dispatch::DEFAULT_TOOL_CANCEL_DEADLINE,
        );
        let context = ToolContext {
            cancel: self.cancel.clone(),
            trace_parent: None,
            host: self.host.clone(),
            session_id: SessionId::new("native-interactive")
                .map_err(|error| trogonai_harness_agent::parallel_execution::ToolRunError::Failed(error.to_string()))?,
            call_id: request.call.id.clone(),
            mode: PermissionMode::Ask,
            workspace_roots: vec![self.workspace_root.clone()],
            home: None,
            tool_result_store: self.tool_result_store(),
        };
        let tracked_change = trogonai_harness_tooling::tracked_mutations::capture(&call, &context).await;
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "AskMcpSeams is Rc-shared with the interactive worker; this caller is used on that same thread"
        )]
        let mcp_caller: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCaller> =
            Arc::new(trogonai_harness_cli::ask::mcp_bridge::NativeLiveMcpCaller {
                runtime: Arc::clone(&self.mcp),
                seams: Rc::clone(&self.mcp_seams),
                cancel: self.cancel.clone(),
                environment: Arc::clone(&self.environment),
                host: self.host.clone(),
                clock: Arc::clone(&self.clock_handle),
                timer: Arc::clone(&self.timer),
                tracer: Arc::clone(&self.tracer),
                app_version: env!("CARGO_PKG_VERSION").to_owned(),
                max_result_bytes: request.max_tool_result_bytes,
                worker: Arc::clone(&self.worker),
                wake_ui: self.question_surface_waker(),
                advertised: request.advertised_mcp_binding(),
                lifecycle_id: request.lifecycle_id.clone(),
            });
        let journal: &dyn ToolCallJournal = &*self.diagnostics;
        // Without this, `run_request` refuses every native `write_file` and
        // `edit_file` that permission allowed, since it has nothing to commit
        // the change with.
        let file_mutations =
            context.host.directories().map(
                |directories| trogonai_harness_agent::tool_runtime::FileMutationMachine {
                    environment: trogonai_harness_tooling::mutation_commit::ApplyEnvironment {
                        directories,
                        entropy: self.entropy.as_ref(),
                        clock: self.clock,
                        cancel: &context.cancel,
                    },
                    tracer: self.tracer.as_ref(),
                },
            );
        let machine = ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: self.clock,
            dynamic_tools: Some(&mcp_caller),
            admission: None,
            directory: None,
            approver: request.approver,
            mutations: file_mutations.as_ref(),
            journal: Some(journal),
            script_replay: None,
            turn_source: request
                .lifecycle_id
                .as_ref()
                .map_or(trogonai_harness_types::TurnSource::Process, |id| {
                    self.tracer.turn_source(id.turn)
                }),
            subagent: None,
        };
        let mut result = execute_authorized(&machine, request).await?;
        if result.status == trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success {
            if let Some(change) = tracked_change {
                let mut guard = self.change_tracker.lock().await;
                trogonai_harness_tooling::tracked_mutations::record(
                    &mut guard,
                    context.host.clock().now(),
                    change,
                    context.host.files(),
                )
                .await;
            }
            if let Some(handoff) = &result.committed_file_handoff {
                let mut guard = self.change_tracker.lock().await;
                handoff.tracker.record_change(&mut guard, context.host.files()).await;
            }
        }
        trogonai_harness_agent::runtime_execution_memory::retain_durable_tool_text(
            result_writer.as_mut(),
            &call,
            &mut result,
            limit,
        )
        .await;
        Ok(result)
    }

    fn request_tool_permission_sync<'request>(
        &self,
        request: trogonai_harness_core::app::ToolPermissionRequest<'request>,
    ) -> Result<trogonai_harness_tooling::command_admission::PermissionOutcome<'request>, String> {
        self.record_lifecycle("request_tool_permission_sync");
        self.with_permission_admission(
            request.call,
            request.permission_mode,
            request.local_grants,
            request.live_authority,
            request.advertised_dynamic_tool_names,
            |admission, arguments| {
                block_on(
                    trogonai_harness_acp::prompt::tool_permission::AcpAdmission::new(admission, None).tool_permission(
                        request.call,
                        arguments,
                        None,
                        request.revalidation,
                    ),
                )
            },
        )?
        .map_err(|error| error.to_string())
    }

    fn request_prepared_file_mutation_permission_sync<'request>(
        &self,
        request: trogonai_harness_core::app::PreparedFileMutationPermissionRequest<'request>,
    ) -> Result<trogonai_harness_tooling::command_admission::PermissionOutcome<'request>, String> {
        self.record_lifecycle("request_prepared_file_mutation_permission_sync");
        self.with_permission_admission(
            request.call,
            request.permission_mode,
            request.local_grants,
            request.live_authority,
            request.advertised_dynamic_tool_names,
            |admission, _arguments| {
                block_on(trogonai_harness_tooling::prepared_file_mutation_permission(
                    &admission,
                    request.call,
                    request.prepared.clone(),
                    request.held,
                    Some(request.review_turn),
                    None,
                ))
            },
        )?
        .map_err(|error| error.to_string())
    }

    fn install_initial_mcp_runtime(&self, runtime: Option<trogonai_harness_core::app::McpRuntimeToken>) {
        if runtime.is_none() {
            self.mcp_seams.replace_runtime(&self.mcp, None);
        }
        self.record_lifecycle("install_initial_mcp_runtime");
    }

    fn acquire_mcp_runtime(&self) -> Option<trogonai_harness_core::app::McpRuntimeToken> {
        self.mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|runtime| trogonai_harness_core::app::McpRuntimeToken {
                generation: runtime.generation().get(),
            })
    }

    async fn begin_mcp_reload(&self) -> Result<(), String> {
        let candidate = (self.load_mcp_runtime)(INTERACTIVE_ELICITATION).map_err(|error| error.to_string())?;
        self.mcp_on_use
            .lock()
            .map_err(|_| "MCP configuration state lock poisoned".to_owned())?
            .invalidate();
        self.publish_mcp_configuration(candidate, true)
    }

    fn take_mcp_reload_completion(&self) -> Result<Option<trogonai_harness_core::app::McpReloadCompletion>, String> {
        if let Some(completion) = self
            .mcp_reload_pending
            .lock()
            .map_err(|_| "MCP reload state lock poisoned".to_owned())?
            .take()
        {
            return Ok(Some(completion));
        }
        Ok(self
            .mcp_seams
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .poll(&self.mcp, self.mcp_seams.as_ref())?
            .map(native_reload_completion))
    }

    fn take_mcp_authentication_completion(
        &self,
    ) -> Result<Option<trogonai_harness_core::app::McpAuthenticationCompletion>, String> {
        let (completion, notices) = {
            let mut slot = self
                .mcp_authentication_pending
                .lock()
                .map_err(|_| "MCP authentication state lock poisoned".to_owned())?;
            if let Some(pending) = slot.as_ref() {
                pending.cancel_if_retired();
            }
            let Some(pending) = slot.as_ref().filter(|pending| pending.is_done()) else {
                return Ok(None);
            };
            let mut guard = self.mcp.lock().map_err(|_| "MCP runtime lock poisoned".to_owned())?;
            if guard.is_none() && pending.can_announce() {
                return Ok(None);
            }
            let server_name = pending.server_name().to_owned();
            let runtime = guard.as_mut().filter(|runtime| pending.belongs_to(runtime));
            let urls = pending.take_announcements();
            let notices = if runtime.is_some() {
                urls.iter()
                    .map(|url| native_mcp_sign_in_notice(&server_name, url))
                    .collect()
            } else {
                Vec::new()
            };
            let pending = slot
                .take()
                .ok_or_else(|| "the completed MCP authentication attempt is gone".to_owned())?;
            if let Ok(mut view) = self.mcp_menu_view.lock() {
                view.set_sign_in(None);
            }
            let outcome = pending
                .join_and_take()
                .ok_or_else(|| "the MCP authentication thread ended without an outcome".to_owned())?;
            let completion = if let Some(runtime) = runtime {
                if let Some(slot) = runtime
                    .servers
                    .iter_mut()
                    .find(|candidate| candidate.config.name == server_name)
                {
                    self.mcp_seams.forget_authority_lease(outcome.server.authority.id());
                    *slot = outcome.server;
                }
                match outcome.result {
                    Ok(trogonai_harness_mcp::auth::AuthenticationResult::Authenticated) => {
                        trogonai_harness_core::app::McpAuthenticationCompletion::Authenticated { server_name }
                    }
                    Ok(trogonai_harness_mcp::auth::AuthenticationResult::IssuerMismatch(mismatch)) => {
                        trogonai_harness_core::app::McpAuthenticationCompletion::IssuerMismatch {
                            server_name,
                            mismatch,
                        }
                    }
                    Err(error) => {
                        trogonai_harness_core::app::McpAuthenticationCompletion::Failed { server_name, error }
                    }
                }
            } else {
                self.mcp_seams.return_retired_server(outcome.server);
                trogonai_harness_core::app::McpAuthenticationCompletion::Failed {
                    server_name,
                    error: "MCP configuration changed during authentication".to_owned(),
                }
            };
            (completion, notices)
        };
        for notice in notices {
            <Self as trogonai_harness_core::app::AppRuntimeComposition>::write_domain_notice(self, notice, true)?;
        }
        Ok(Some(completion))
    }

    async fn call_mcp_tool(
        &self,
        name: &str,
        arguments_json: &str,
        max_result_bytes: usize,
        access: trogonai_harness_core::app::McpAccess,
    ) -> Result<Option<trogonai_harness_core::app::McpCallResult>, String> {
        self.record_lifecycle("call_mcp_tool");
        match access {
            trogonai_harness_core::app::McpAccess::Disabled => return Ok(None),
            trogonai_harness_core::app::McpAccess::Scoped => {
                return Err("scoped MCP calls require a captured child access view".to_owned());
            }
            trogonai_harness_core::app::McpAccess::Unrestricted => {}
        }
        let wake_ui = self.question_surface_waker();
        let result = trogonai_harness_cli::ask::mcp_bridge::call_live_mcp_tool(
            trogonai_harness_cli::ask::mcp_bridge::LiveMcpCall {
                runtime: &self.mcp,
                seams: self.mcp_seams.as_ref(),
                cancel: &self.cancel,
                environment: self.environment.as_ref(),
                host: &self.host,
                clock: self.clock,
                timer: self.timer.as_ref(),
                tracer: &self.tracer,
                app_version: env!("CARGO_PKG_VERSION"),
                worker: self.worker.as_ref(),
                wake_ui: wake_ui.as_ref(),
                lifecycle_id: None,
                meta: trogonai_harness_mcp::runtime::CallMeta::default(),
            },
            name,
            None,
            arguments_json,
            OutputLimit {
                max_bytes: max_result_bytes,
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
        Ok(result.map(|result| trogonai_harness_core::app::McpCallResult {
            content: result.model_output,
        }))
    }

    fn start_mcp_discovery(&self) {
        *self
            .mcp_startup_notice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = McpStartupNotice::Owed;
        self.record_lifecycle("start_mcp_discovery");
    }

    fn has_mcp_tool(&self, name: &str, access: trogonai_harness_core::app::McpAccess) -> bool {
        if matches!(access, trogonai_harness_core::app::McpAccess::Disabled) {
            return false;
        }
        self.mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|runtime| {
                runtime.servers.iter().any(|server| {
                    server
                        .connection
                        .tool_catalog
                        .tools
                        .iter()
                        .any(|tool| tool.prefixed_name == name)
                })
            })
    }

    fn snapshot_mcp_tool_names(&self) -> Result<Vec<String>, String> {
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(runtime.as_ref().map_or_else(Vec::new, |runtime| {
            trogonai_harness_mcp::server_runtime::access_view::snapshot_tool_names(
                &runtime.servers,
                &trogonai_harness_mcp::server_runtime::access_view::NothingRevoked,
                runtime.discovery == trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading,
            )
        }))
    }

    fn snapshot_mcp_model_catalog(
        &self,
        _policy: trogonai_harness_core::app::PermissionPolicySnapshot,
        _include_ask_deferred: bool,
    ) -> Result<trogonai_harness_core::app::McpModelCatalog, String> {
        Ok(trogonai_harness_core::app::McpModelCatalog {
            model_ids: Vec::new(),
            tool_names: self.snapshot_mcp_tool_names()?,
        })
    }

    async fn wait_for_required_mcp(&self) -> Result<Option<String>, String> {
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(runtime.as_ref().and_then(|runtime| {
            runtime
                .servers
                .iter()
                .find(|server| {
                    server.config.required
                        && server.state == trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed
                })
                .map(|server| server.config.name.clone())
        }))
    }

    fn validate_mcp_tool(
        &self,
        name: &str,
        arguments_json: &str,
        access: trogonai_harness_core::app::McpAccess,
    ) -> Result<trogonai_harness_core::app::McpValidation, String> {
        if !self.has_mcp_tool(name, access) {
            return Err(format!("MCP tool is unavailable: {name}"));
        }
        serde_json::from_str::<serde_json::Value>(arguments_json).map_err(|error| error.to_string())?;
        Ok(trogonai_harness_core::app::McpValidation {
            arguments_json: arguments_json.to_owned(),
        })
    }

    fn search_mcp_tools(
        &self,
        query: &str,
        limit: usize,
        _policy: trogonai_harness_core::app::PermissionPolicySnapshot,
        access: trogonai_harness_core::app::McpAccess,
    ) -> Result<trogonai_harness_core::app::McpSearchResult, String> {
        if matches!(access, trogonai_harness_core::app::McpAccess::Disabled) {
            return Ok(trogonai_harness_core::app::McpSearchResult::default());
        }
        let mut tool_names = self.snapshot_mcp_tool_names()?;
        tool_names.retain(|name| name.contains(query));
        if limit != 0 {
            tool_names.truncate(limit);
        }
        Ok(trogonai_harness_core::app::McpSearchResult { tool_names })
    }

    fn mcp_tool_schema_json(
        &self,
        name: &str,
        _policy: trogonai_harness_core::app::PermissionPolicySnapshot,
        access: trogonai_harness_core::app::McpAccess,
    ) -> Result<Option<trogonai_harness_core::app::McpToolSchema>, String> {
        if matches!(access, trogonai_harness_core::app::McpAccess::Disabled) {
            return Ok(None);
        }
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(runtime.as_ref().and_then(|runtime| {
            runtime
                .servers
                .iter()
                .flat_map(|server| server.connection.tool_catalog.tools.iter())
                .find(|tool| tool.prefixed_name == name)
                .map(|tool| trogonai_harness_core::app::McpToolSchema {
                    schema_json: tool.input_schema_json.clone(),
                })
        }))
    }

    fn list_mcp_servers_and_tools(&self) -> Result<String, String> {
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(runtime) = runtime.as_ref() else {
            return Ok("No MCP servers configured.\n".to_owned());
        };
        if runtime.servers.is_empty() {
            return Ok("No MCP servers configured.\n".to_owned());
        }
        Ok(runtime
            .servers
            .iter()
            .map(|server| format!("{}: {}", server.config.name, server.state.label()))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn summarize_mcp_servers(&self) -> Result<String, String> {
        let runtime = self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(runtime.as_ref().map_or_else(
            || "0 MCP servers".to_owned(),
            |runtime| format!("{} MCP servers", runtime.servers.len()),
        ))
    }

    fn snapshot_mcp_access_view(
        &self,
        _owner_id: &str,
        _parent_id: &str,
        _policy: trogonai_harness_core::app::PermissionPolicySnapshot,
        features_visible: bool,
    ) -> Result<Option<trogonai_harness_core::app::McpAccessView>, String> {
        if !features_visible {
            return Ok(None);
        }
        Ok(Some(trogonai_harness_core::app::McpAccessView {
            tool_names: self.snapshot_mcp_tool_names()?,
        }))
    }

    fn write_transcript(&self, text: &[u8], record: bool) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_transcript(text, record);
        Ok(())
    }

    fn write_transcript_classified(&self, text: &[u8], record: bool, class: RawEntryClass) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_transcript_classified(text, record, class);
        Ok(())
    }

    fn write_completed_tool_status(&self, kind: ToolOutcomeKind, text: &[u8], record: bool) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_completed_tool_status(kind, text, record);
        Ok(())
    }

    fn write_completed_tool_status_returning_entry_id(
        &self,
        kind: ToolOutcomeKind,
        text: &[u8],
        record: bool,
    ) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_completed_tool_status_returning_entry_id(kind, text, record))
    }

    fn attach_historical_tool_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), String> {
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        transcript.attach_historical_tool_detail(entry_id, call, activity_kind, result);
        self.attach_command_display(&mut transcript, entry_id, call, result);
        Ok(())
    }

    fn attach_historical_tool_detail_with_lifecycle(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
        lifecycle_id: &ToolLifecycleId,
    ) -> Result<(), String> {
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        transcript.attach_historical_tool_detail_with_lifecycle(
            entry_id,
            call,
            activity_kind,
            result,
            Some(lifecycle_id),
        );
        self.attach_command_display(&mut transcript, entry_id, call, result);
        Ok(())
    }

    fn attach_historical_tool_detail_after_command_output(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), String> {
        let mut transcript = self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?;
        transcript.attach_historical_tool_detail_after_command_output(entry_id, call, activity_kind, result);
        self.attach_command_display(&mut transcript, entry_id, call, result);
        Ok(())
    }

    fn append_replaceable_transcript_line(&self, text: &[u8]) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_replaceable_transcript_line(text))
    }

    fn replace_trailing_transcript_line(&self, text: &[u8]) -> Result<bool, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .replace_trailing_transcript_line(text))
    }

    fn append_replaceable_transcript_line_classified(&self, text: &[u8], class: RawEntryClass) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_replaceable_transcript_line_classified(text, class))
    }

    fn append_replaceable_transcript_line_silent(&self, text: &[u8]) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_replaceable_transcript_line_silent(text))
    }

    fn append_replaceable_transcript_line_silent_classified(
        &self,
        text: &[u8],
        class: RawEntryClass,
    ) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_replaceable_transcript_line_silent_classified(text, class))
    }

    fn replace_trailing_transcript_line_silent(&self, text: &[u8]) -> Result<bool, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .replace_trailing_transcript_line_silent(text))
    }

    fn write_domain_notice(&self, notice: SemanticNotice, record: bool) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_notice(notice, record);
        Ok(())
    }

    fn append_domain_notice(&self, notice: SemanticNotice) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_semantic_notice(notice))
    }

    fn append_replaceable_domain_notice(&self, notice: SemanticNotice) -> Result<u32, String> {
        Ok(self
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_replaceable_semantic_notice(notice))
    }

    fn replace_domain_notice(&self, entry_id: u32, notice: SemanticNotice) -> Result<bool, String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .replace_semantic_notice(entry_id, notice)
            .map_err(|error| error.to_string())
    }

    fn append_history_turn(&self, turn: HistoryTurn) -> Result<(), String> {
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .append_history_entry(turn);
        Ok(())
    }

    fn append_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), String> {
        // A refused save is recorded by the interaction layer and cleared when its
        // kept turn is written; every other failure stays recorded for shutdown.
        match self.append_finished_prompt_inner(finished) {
            Err(PromptAppendFailure::SaveRefused(reason)) => {
                self.write_domain_notice(
                    SemanticNotice::new(
                        "session",
                        trogonai_harness_types::NoticeTone::Error,
                        format!(
                            "Turn completed, but trogonai could not save it ({reason}). \
                             Further turns are blocked; this turn may be missing after a resume."
                        ),
                    ),
                    true,
                )?;
                Err(format!("finished turn could not be saved: {reason}"))
            }
            Err(PromptAppendFailure::Failed(error)) => {
                self.session_persistence
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_shutdown_failure(error.clone());
                Err(error)
            }
            Ok(()) => Ok(()),
        }
    }

    fn take_shutdown_failure(&self) -> Option<String> {
        self.session_persistence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_shutdown_failure()
    }

    fn write_command_output_chunk(&self, stream: CommandOutputStream, text: &[u8], record: bool) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_command_output_chunk(TranscriptStyles::default(), stream, text, record)
            .map_err(|error| error.to_string())
    }

    fn write_command_output_chunk_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: CommandOutputStream,
        text: &[u8],
        record: bool,
    ) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_command_output_chunk_for_lifecycle(TranscriptStyles::default(), lifecycle_id, stream, text, record)
            .map_err(|error| error.to_string())
    }

    fn flush_command_output_summary(&self, record: bool) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .flush_command_output_summary(TranscriptStyles::default(), record)
            .map_err(|error| error.to_string())
    }

    fn flush_command_output_summary_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        record: bool,
    ) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .flush_command_output_summary_for_lifecycle(TranscriptStyles::default(), lifecycle_id, record)
            .map_err(|error| error.to_string())
    }

    fn append_assistant_table(&self, table: TablePayload) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_assistant_table_owned(table);
        Ok(())
    }

    fn append_assistant_code_block(&self, block: CodeBlockPayload) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_assistant_code_block_owned(block);
        Ok(())
    }

    fn append_assistant_thematic_rule(&self) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_assistant_thematic_rule();
        Ok(())
    }

    fn attach_historical_tool_call_without_result(&self, entry_id: u32, call: &ToolCall) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .attach_historical_tool_call_without_result(entry_id, call);
        Ok(())
    }

    fn attach_historical_command_output(&self, entry_id: u32) {
        self.transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attach_historical_command_output(entry_id);
    }

    fn attach_historical_cancelled_command_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        command_artifact_handle: Option<&str>,
        replayed_output: bool,
    ) -> Result<(), String> {
        self.transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .attach_historical_cancelled_command_detail(entry_id, call, command_artifact_handle, replayed_output);
        Ok(())
    }

    async fn cooperative_transport_pulse(&self) -> Result<(), String> {
        if self.worker_started.load(Ordering::SeqCst) {
            self.worker_cv.notify_one();
        }
        self.drain_discarded_snapshots().await;
        Ok(())
    }

    async fn attach_pasted_image_paths(
        &self,
        text: &str,
    ) -> Result<Option<trogonai_harness_core::app::PastedImages>, String> {
        let composer = NativeImageComposer::new(self);
        let reader = ImageReader::new(Arc::clone(&self.files));
        let root = WorkspaceRoot::new(self.workspace_root.to_string_lossy().into_owned())
            .map_err(|error| error.to_string())?;
        let promoted = match composer.peek_next_image_id() {
            Some(first_id) => {
                trogonai_harness_images::promote_pasted_image_paths(&composer, &reader, &root, first_id, text).await
            }
            None => Err(trogonai_harness_images::PastePromotionError::NoIdsLeft),
        };
        if let Ok(promoted) = &promoted {
            for _ in &promoted.images {
                composer.take_next_image_id();
            }
        }
        composer.finish(self)?;
        let promoted = promoted.map_err(|error| error.to_string())?;
        if promoted.attached_nothing() {
            return Ok(None);
        }
        Ok(Some(trogonai_harness_core::app::PastedImages {
            text: promoted.text,
            images: promoted.images,
        }))
    }

    fn take_command_attachment(&self) -> trogonai_harness_core::app::CommandAttachment {
        let mut frame = self.frame.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if frame.pending_images.is_empty() {
            return trogonai_harness_core::app::CommandAttachment::default();
        }
        trogonai_harness_core::app::CommandAttachment {
            composer_text: frame.composer.clone(),
            images: std::mem::take(&mut frame.pending_images),
        }
    }
}

/// Applies per-launch model-route overrides to startup state before the interactive composition
/// reads it.
fn apply_interactive_launch_model_modifiers(startup: &mut startup_state::StartupState, launch: &InteractiveLaunch) {
    if let Some(model) = &launch.modifiers.model_override {
        startup.selected_model = model.clone();
        startup.model_source = trogonai_harness_config::layers::ConfigSource::ProcessOverride;
    }
    if let Some(effort) = launch.modifiers.effort_override.clone() {
        startup.effort = effort;
    }
    startup.service_tier.process_override = launch
        .modifiers
        .service_tier_override
        .or(startup.service_tier.process_override);
    if let Some(fast) = launch.modifiers.fast_override {
        startup.fast_mode = fast;
    } else if launch.modifiers.model_override.is_some()
        && launch.requested_resume.is_none()
        && startup.model_source == trogonai_harness_config::layers::ConfigSource::CompiledDefault
    {
        startup.fast_mode = false;
    }
}

/// The provider and model a launch asks for, which startup selects through
/// without saving either.
fn launch_run_route(launch: &InteractiveLaunch) -> startup_state::RunRoute {
    let mut route = startup_state::RunRoute::saved();
    if let Some(provider) = launch.modifiers.provider_override {
        route = route.on_provider(provider);
    }
    if let Some(model) = launch
        .modifiers
        .model_override
        .as_deref()
        .and_then(|model| trogonai_harness_types::ModelId::new(model).ok())
    {
        route = route.with_model(model);
    }
    route
}

fn applied_interactive_launch(launch: &InteractiveLaunch) -> AppliedInteractiveLaunch {
    AppliedInteractiveLaunch {
        requested_resume: launch.requested_resume.as_ref().map(|target| match target {
            trogonai_harness_cli::surface::parse::ResumeTarget::Pick => LaunchResumeTarget::Pick,
            trogonai_harness_cli::surface::parse::ResumeTarget::Last => LaunchResumeTarget::Last,
            trogonai_harness_cli::surface::parse::ResumeTarget::Id(id) => LaunchResumeTarget::Id(id.clone()),
        }),
        upgrade_relaunch: launch.upgrade_relaunch,
        record_requested: launch.record_requested,
        additional_directories: launch.modifiers.additional_directories.clone(),
        saved_directories_suppressed: launch.modifiers.saved_directories_suppressed,
        provider_named: launch.modifiers.provider_override.is_some(),
    }
}

fn discover_interactive_skill_runtime(
    environment: &dyn Environment,
    host: SkillHost<'_>,
    workspace_root: &std::path::Path,
    tracer: &Tracer,
    authorities: &trogonai_harness_skills::SymlinkAuthorities,
) -> trogonai_harness_skills::runtime::SkillRuntime {
    let loaded = futures_executor::block_on(trogonai_harness_agent::startup_skills::load_skills(
        environment,
        host,
        workspace_root,
        &ROOT_POLICY,
        authorities,
    ));
    trace_diagnostics(tracer, "interactive_startup", &loaded.diagnostics);
    let mut runtime = trogonai_harness_skills::runtime::SkillRuntime::new();
    runtime.replace_loaded(Some(loaded.dir), loaded.skills, loaded.diagnostics);
    runtime
}

/// Runs the interactive application on the process's own terminal for `launch` on `machine`, returning the
/// process exit code. `trogonai-tui` hands this to the CLI entry point.
pub fn run_native(launch: InteractiveLaunch, machine: &Machine) -> u8 {
    run_native_interactive(
        launch,
        machine,
        &trogonai_harness_host_native::terminal_mode::NativeTerminalMode::new(),
        &NativeTerminalInput::new(),
        &trogonai_harness_host_native::terminal_output::NativeTerminalOutput::new(),
        &trogonai_harness_host_native::terminal_window::NativeTerminalWindow::new(),
        &trogonai_harness_host_native::terminal_title::NativeTerminalTitle::new(),
    )
}

/// Records the provider a session starts on, and the model it starts on
/// with it: a provider recorded beside another route's default model could
/// not be resumed.
fn record_starting_route(
    preferences: &mut trogonai_harness_session::DurableSessionPreferences,
    startup: &StartupState,
) {
    if let Ok(model) = ModelId::new(startup.selected_model.as_str()) {
        preferences.model = model;
        preferences.provider = Some(Box::new(startup.active_provider));
    }
}

fn run_native_interactive(
    launch: InteractiveLaunch,
    machine: &Machine,
    mode: &dyn trogonai_harness_host::terminal_mode::TerminalMode,
    input: &dyn TerminalInput,
    output: &dyn trogonai_harness_host::terminal_output::TerminalOutput,
    window: &dyn trogonai_harness_host::terminal_window::TerminalWindow,
    title: &dyn trogonai_harness_host::TerminalTitle,
) -> u8 {
    let profile = match ProfileSeams::open(machine) {
        Ok(profile) => profile,
        Err(error) => return write_entry_error(&error),
    };
    let clipboard = ProgramClipboard::for_current_target(machine.process.clone());
    let bell = OutputBell;
    let notifications = NativeNotifications::new(machine, &bell);
    let applied_launch = applied_interactive_launch(&launch);
    let session = SessionRuntime::new(500);
    let usage_dashboard =
        trogonai_harness_usage::dashboard::Dashboard::new(usage_host(machine, Some(profile.store.clone())));
    let store_host = StoreHost::new(machine.clock.clone(), machine.timer.clone(), machine.entropy.clone());
    let migration_settings = Arc::new(WorkspaceMigrationSettings::new(
        profile.store.clone(),
        profile.parent.clone(),
        machine.files.clone(),
        store_host,
    ));
    let sessions_root = match block_on(SessionsRoot::from_profile(
        profile.handle.as_ref(),
        &profile.profile,
        SessionOpenMode::Writable,
    )) {
        Ok(root) => root,
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    };
    let writable_sessions = match sessions_root.require_writable() {
        Ok(store) => store.clone(),
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    };
    let Some(workspace_root) = SessionWorkspaceRoot::new(&machine.working_directory.to_string_lossy()) else {
        let _ = write_real_stderr("trogonai-agent: the working directory is not an absolute session workspace\n");
        return 1;
    };
    let session_store =
        trogonai_harness_session::store::SessionStore::new(sessions_root, workspace_root, migration_settings);
    let session_tracer = Arc::new(machine.tracer());
    let session_cancel = CancelToken::new();
    let session_host = SessionHost {
        clock: &machine.clock,
        timer: machine.timer.as_ref(),
        entropy: machine.entropy.as_ref(),
        cancel: &session_cancel,
        tracer: &session_tracer,
    };
    // Workspace startup is resolved once for the TUI session, before the
    // stored credential is known: reading `SecretStore` (or OS keychain
    // calls backing it) must never hold up the first frame. The credential
    // itself resolves on its own thread; see `startup_credential_task`
    // below. Reloading any of this on every Enter was a ~15s silent stall
    // (RefreshIfNeeded), which is also why the deferred resolution below
    // stays on the cheap `LoadMode::Stored` path.
    let mut interactive_startup = {
        let paths = match machine.config_paths() {
            Ok(paths) => paths,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        };
        let settings_store = profile.settings_store(machine);
        match block_on(startup_state::load_startup_state_for_run(
            &paths,
            settings_store.as_ref(),
            machine.files.clone(),
            machine.environment.as_ref(),
            DEFAULT_MODEL,
            MaxAgentSteps::default(),
            AuthMode::Local,
            None,
            &launch_run_route(&launch),
        )) {
            Ok(mut startup) => {
                if let Ok(preferences) = launch.modifiers.run_settings.settings() {
                    startup_state::apply_run_settings(&mut startup, &preferences, machine.environment.as_ref());
                }
                if let Some(permission) = launch.modifiers.permission_override {
                    startup.permission_mode = permission;
                }
                apply_interactive_launch_model_modifiers(&mut startup, &launch);
                startup
            }
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        }
    };
    // Startup is loaded before the session it opens, so the session can
    // record the provider and model it starts on.
    let mut initial_state = trogonai_harness_cli::ask::run::fresh_ask_state(
        machine.clock.as_ref(),
        machine.entropy.as_ref(),
        &machine.working_directory,
        session.conversation_language(),
        session.permissions(),
        trogonai_harness_session::DurableSessionPreferences::new(match ModelId::new(DEFAULT_MODEL) {
            Ok(model) => model,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        }),
    );
    record_starting_route(&mut initial_state.preferences, &interactive_startup);
    let mut interrupted_hint = None;
    let writable = if applied_launch.requested_resume.is_some() {
        None
    } else {
        match block_on(
            trogonai_harness_session::start::start_writable_session_observing_latest(
                &session_store,
                initial_state,
                &SessionLogOptions::default(),
                HeldCommitWait {
                    within: Duration::from_secs(5),
                    clock: machine.clock.clone(),
                    timer: machine.timer.clone(),
                    cancel: session_cancel.clone(),
                },
                &session_host,
            ),
        ) {
            Ok(started) => {
                interrupted_hint = started.prior_latest.map(|prior| InterruptedHint::Captured {
                    prior,
                    fresh_session: started.session.active_id().clone(),
                });
                Some(trogonai_harness_session::NativeWritableSession::from_conversation(
                    started.session,
                ))
            }
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        }
    };
    let session = Arc::new(Mutex::new(session));
    let writable = Arc::new(Mutex::new(writable));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let skill_locks = match machine.managed_skill_locks() {
        Ok(locks) => locks,
        Err(error) => return write_entry_error(&error),
    };
    let skill_cancel = CancelToken::new();
    let skill_fetcher = NativeSkillFetcher::new(machine.process.clone(), machine.files.clone(), skill_cancel.clone());
    let skill_scratch_root = std::env::temp_dir();
    let skills_commands = ManagedSkills::new(InstallHost {
        files: machine.files.as_ref(),
        locks: &skill_locks,
        entropy: machine.entropy.as_ref(),
        clock: machine.clock.as_ref(),
        timer: machine.timer.as_ref(),
        cancel: &skill_cancel,
        fetcher: &skill_fetcher,
        scratch_root: &skill_scratch_root,
    });
    let command_shell = block_on(
        trogonai_harness_cli::command_shell::NativeCommandShell::for_environment(
            machine.environment.as_ref(),
            machine.process.clone(),
        )
        .command_shell(),
    );
    let provider_tracer = Arc::new(machine.tracer());
    let context = ContextRegistry::new(Arc::new(
        DefaultContextProvider::new(
            Arc::new(machine.interactive_host()),
            machine.environment.clone(),
            provider_tracer,
            trogonai_harness_permissions::command_effect::TargetOs::current(),
            profile_home(machine.environment.as_ref()).map(HomeDirectory::into_string),
        )
        .with_command_shell(Arc::new(command_shell.clone())),
    ));
    let devbox = machine.devbox_provider();
    let mcp_commands = McpCommands::new(machine.files.clone()).with_profile(profile.profile.clone());
    let url_opener: Arc<dyn UrlOpener> = Arc::new(machine.url_opener());
    let credits_handle = gateway_pool::GatewayPoolHandle::install(
        machine.environment.as_ref(),
        ChatUrl::default().as_str(),
        ResolvedCredential::unresolved(),
        None,
        false,
    );
    let gateway_pool = credits_handle.pool();
    let credits = credits_handle.provider().clone();
    // Hoisted out of the `NativeAppRuntimeComposition` struct literal below
    // (their usual construction site) so `ask_user_question`'s interactive
    // asker, wired into `tool_registry` a few lines down, shares the exact
    // worker, transcript, tracer and cancel token the rest of the running
    // composition ends up holding, rather than a look-alike copy: the same
    // entanglement `register_install_skill` already relies on for its own
    // seams.
    let interactive_transcript = Arc::new(std::sync::Mutex::new(TranscriptRuntime::default()));
    let interactive_worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let interactive_cancel = CancelToken::new();
    let interactive_tracer = Arc::new(machine.tracer());
    let skill_authorities = trogonai_harness_skills::SharedSymlinkAuthorities::default();
    let managed_executions = trogonai_harness_cli::ask::run::new_managed_executions(
        Some(Arc::new(trogonai_harness_host_native::NativeProcessSpawn::new())),
        Arc::clone(&machine.clock),
        Arc::clone(&machine.timer),
    );
    let login_shell = command_shell.configured().map(Path::to_path_buf);
    let load_mcp_runtime = native_mcp_configuration::loader(machine, &profile);
    let initial_mcp = load_mcp_runtime(INTERACTIVE_ELICITATION).ok().flatten();
    let mcp_seams = Rc::new(
        trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
            profile.handle.clone(),
            Arc::new(NativeHttpTransport::new()),
            profile.secrets.clone(),
            machine.clock.clone(),
            machine.timer.clone(),
            machine.entropy.clone(),
            env!("CARGO_PKG_VERSION"),
        )
        .with_profile_directory(profile.store.profile_directory()),
    );
    let session_title_generation = {
        let paths = match machine.config_paths() {
            Ok(paths) => paths,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        };
        let settings_store = profile.settings_store(machine);
        let loader = SettingsLoader::new(&paths, machine.files.clone());
        let environment = machine.environment.as_ref();
        let detailed = match settings_store.as_ref() {
            Some(store) => block_on(loader.reading_profile(store).detailed(environment)),
            None => block_on(loader.detailed(environment)),
        };
        let detailed = match detailed {
            Ok(detailed) => detailed,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        };
        launch
            .modifiers
            .run_settings
            .settings()
            .ok()
            .and_then(|settings| settings.session_titles)
            .or(detailed.settings.session_titles)
            .unwrap_or(true)
    };
    let startup_credential_preferred_source = {
        let paths = match machine.config_paths() {
            Ok(paths) => paths,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        };
        let settings_store = profile.settings_store(machine);
        match block_on(startup_state::startup_credential_source_preference(
            &paths,
            settings_store.as_ref(),
            machine.files.clone(),
            machine.environment.as_ref(),
        )) {
            Ok(preferred_source) => preferred_source,
            Err(error) => {
                let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
                return 1;
            }
        }
    };
    let mut provider_selection = trogonai_harness_core::app_provider_runtime::Runtime::new();
    provider_selection.adopt_owned(
        interactive_startup.active_provider,
        interactive_startup.selected_model.clone(),
    );
    let theme_probe = trogonai_harness_render::facade::ThemeProbe {
        environment: machine.environment.as_ref(),
        clock: machine.clock.as_ref(),
        input,
        output,
    };
    interactive_startup.theme_monitor_enabled = trogonai_harness_render::theme_loader::theme_monitor_enabled_for_probe(
        &theme_probe,
        interactive_startup.theme.as_deref(),
    );
    let render_theme = trogonai_harness_render::theme_loader::render_theme_from_environment(
        machine.files.clone(),
        &profile.profile.themes_dir(),
        &theme_probe,
        interactive_startup.theme.as_deref(),
    );
    let interactive_startup = Arc::new(interactive_startup);
    {
        let mut transcript = interactive_transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        transcript.store.collapse_tool_calls = interactive_startup.collapse_tool_calls;
        if interactive_startup.collapse_tool_calls {
            transcript.store.presentation_mode = trogonai_harness_render::retired_settings::PresentationMode::Minimal;
        }
    }
    // Shared with `runtime.startup` below rather than each holding its own
    // `Mutex`: `install_resolved_credential` only ever swaps the one cell it
    // was handed, so the search provider registered just below has to read
    // from this exact `Arc` to see a credential that resolves after it.
    let startup_cell: Arc<Mutex<Option<Arc<StartupState>>>> =
        Arc::new(Mutex::new(Some(Arc::clone(&interactive_startup))));
    skill_authorities.replace(interactive_startup.skill_symlink_authorities.clone());
    let interactive_skill_runtime = discover_interactive_skill_runtime(
        machine.environment.as_ref(),
        SkillHost::new(machine.files.as_ref(), Some(&NativeDirectoryTree::new())),
        &machine.working_directory,
        &session_tracer,
        &interactive_startup.skill_symlink_authorities,
    );
    let registry_factory = owned_worker::InteractiveRegistryFactory {
        managed_skills_dir: profile.managed_skills_dir(),
        working_directory: machine.working_directory.clone(),
        skill_authorities: skill_authorities.clone(),
        install: install_skill_seams(machine, skill_locks.clone()),
        managed_executions: Arc::clone(&managed_executions),
        writable: Arc::clone(&writable),
        sessions_root: session_store.root().display_root().to_path_buf(),
        entropy: Arc::clone(&machine.entropy),
        clock: Arc::clone(&machine.clock),
        login_shell: login_shell.clone(),
        worker: Arc::clone(&interactive_worker),
        transcript: Arc::clone(&interactive_transcript),
        timer: Arc::clone(&machine.timer),
        tracer: Arc::clone(&interactive_tracer),
        cancel: interactive_cancel.clone(),
        startup: Arc::clone(&startup_cell),
    };
    let (tool_registry, _) = match registry_factory.build() {
        Ok(built) => built,
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    };
    // The automatic reviewer itself is rebuilt from live startup state on
    // each admission check (see `automatic_reviewer`), so only its fixed
    // destination needs to be captured here.
    let review_endpoint = credits.endpoint().clone();
    // The stored credential itself resolves on its own thread rather than
    // blocking here: `interactive_startup` above was loaded without one, so
    // the search tool and the automatic reviewer just built start without a
    // token and keep running that way for this session if the resolution
    // settles after they were built. `native_bootstrap::PendingCredential`
    // installs the resolved credential into `runtime.startup` once it
    // finishes, which is what onboarding, the status line and the next
    // turn's live `credential_resolver` read; see
    // `NativeBootstrapApplication::install_resolved_credential`.
    let startup_credential_task = native_bootstrap::PendingCredential::new(spawn_startup_credential_task(
        credential_resolver_seams(&profile, machine),
        interactive_startup.active_provider,
        startup_credential_preferred_source,
    ));
    let run_turn = {
        let load_mcp_runtime = Arc::clone(&load_mcp_runtime);
        let context = context.clone();
        let runner_factory = registry_factory;
        let runner_background_processes = NativeBackgroundProcesses::new(machine.tracer());
        let runner_credentials = credential_resolver_seams(&profile, machine);
        let runner_credits = credits.clone();
        let runner_secrets = profile.secrets.clone();
        let runner_url_opener = machine.url_opener();
        let runner_command_shell = command_shell.clone();
        let skill_authorities = skill_authorities.clone();
        Arc::new(
            move |queued: &QueuedPrompt,
                  live: trogonai_harness_cli::ask::run::LiveTurnState,
                  startup: Arc<StartupState>| {
                let (tool_registry, subagent_provider) = runner_factory.build()?;
                let modes = builtin_mode_set(read_only_tools());

                let credential_resolver = runner_credentials.resolver();
                let mut turn_startup = StartupState::clone(&startup);
                // The turn runs on the model the prompt was queued with, which
                // follows `/model`, not the model the run started on.
                turn_startup.selected_model = queued.route.model.as_str().to_owned();
                turn_startup.effort = queued.agent_settings.effort.clone();
                turn_startup.fast_mode = queued.agent_settings.fast_mode;
                let limits = ToolLimits::FULL;
                let gateway_chat_url = ChatUrl::default();
                let config = trogonai_harness_cli::ask::run::Config {
                    command_usage: "ask [options] <prompt>",
                    default_model: queued.route.model.as_str(),
                    default_agent_step_limit: MaxAgentSteps::default(),
                    gateway_retry_count: GATEWAY_RETRY_COUNT,
                    gateway_chat_url: gateway_chat_url.as_str(),
                    gateway_models_path: MODELS_PATH,
                    gateway_provider: &runner_credits,
                    session_title_generation,
                    run_modifiers: LaunchModifiers::default(),
                    secret_store: runner_secrets.as_ref(),
                    prompt_policy: trogonai_harness_cli::definitions_selection::policy(),
                    ignored_list_entries: IGNORED_LIST_ENTRIES.map(str::to_owned).to_vec(),
                    max_list_entries: limits.max_list_entries,
                    max_read_file_bytes: limits.max_read_file_bytes,
                    max_read_file_lines: limits.max_read_file_lines,
                    max_read_file_line_len: limits.max_read_file_line_len,
                    max_command_output_bytes: limits.max_command_output_bytes.max_bytes,
                    max_tool_result_bytes: limits.max_tool_result_bytes.max_bytes,
                    max_history_turns: limits.max_history_turns,
                    load_mcp_runtime: Arc::clone(&load_mcp_runtime),
                    context_limit_overrides: Vec::new(),
                    additional_directories: Vec::new(),
                    saved_directories_suppressed: false,
                    url_opener: &runner_url_opener,
                    mode_registry: &modes,
                    background_process_provider: &runner_background_processes,
                    credential_resolver: &credential_resolver,
                    search_provider: Arc::new(native_web::NativeGatewaySearchProvider::new(
                        startup.credential.as_ref().map(|credential| credential.token.clone()),
                        startup
                            .credential
                            .as_ref()
                            .and_then(|credential| credential.gateway_team().map(str::to_owned)),
                        NativeHttpTransport::new(),
                    )),
                    gateway_credential: None,
                    command_shell: Arc::new(runner_command_shell.clone()),
                    skill_symlink_authorities: skill_authorities.clone(),
                    skill_load_log: trogonai_harness_skills::SkillLoadLog::default(),
                };
                match trogonai_harness_cli::ask::run::run_prompt_live(
                    queued,
                    config,
                    context.clone(),
                    tool_registry.clone(),
                    live,
                    turn_startup,
                    Arc::clone(&subagent_provider),
                ) {
                    Ok(result)
                        if result.exit_code == 0
                            || result.recovery.as_ref().is_some_and(|status| {
                                matches!(
                                    &status.kind,
                                    trogonai_harness_types::RouteRecoveryKind::TerminalProviderError(paused)
                                        if paused.action == Some(trogonai_harness_types::ModelRecoveryAction::Paused)
                                )
                            }) =>
                    {
                        Ok(())
                    }
                    // The cause-specific codes `ask` ends a headless process with
                    // are for a script reading its exit status; a person in the
                    // terminal reads the turn's own error, so this line keeps
                    // saying only that the turn failed.
                    Ok(_) => Err("turn exited with status 1".to_owned()),
                    Err(error) => Err(error.to_string()),
                }
            },
        ) as QueuedPromptRunner
    };
    let load_mcp_runtime_for_bootstrap = Arc::clone(&load_mcp_runtime);
    let mcp_seams_for_bootstrap = std::rc::Rc::clone(&mcp_seams);
    let interactive_settings_store = profile
        .settings_store_with_mode(machine, OpenMode::Writable)
        .map(futures_util::lock::Mutex::new);
    let tmux_reset = NativeTmuxReset {
        process: Arc::clone(&machine.process) as Arc<dyn ProcessSpawn>,
        timer: Arc::clone(&machine.timer),
        environment: Arc::clone(&machine.environment),
        tracer: Arc::clone(&interactive_tracer),
    };
    let diagnostics = SessionTraceJournal::new(SessionTraceDiagnostics::new());
    interactive_worker
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set_compaction_journal(Arc::clone(&diagnostics) as Arc<dyn CompactionJournal>);
    {
        let mut worker = interactive_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        worker.sync_queued_prompt_effort(&interactive_startup.effort);
        worker.sync_queued_prompt_fast_mode(interactive_startup.fast_mode);
    }
    let session_commands = match NativeSessionCommandState::from_startup(&interactive_startup) {
        Ok(state) => state,
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    };
    let runtime = NativeAppRuntimeComposition {
        program_status: Arc::new(Mutex::default()),
        clock: machine.clock.as_ref(),
        output,
        window,
        clock_handle: Arc::clone(&machine.clock),
        model_cache: Arc::new(std::sync::Mutex::new(
            trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime::new(
                MODELS_PATH,
                Arc::clone(&machine.clock),
            )
            .with_trail(trogonai_harness_gateway::CatalogTrail::new(
                Arc::clone(&diagnostics) as Arc<dyn trogonai_harness_gateway::ModelCatalogJournal>,
                Arc::clone(&machine.clock),
            )),
        )),
        timer: Arc::clone(&machine.timer),
        entropy: Arc::clone(&machine.entropy),
        cancel: interactive_cancel,
        session,
        session_persistence: Arc::new({
            let mut persistence = SessionPersistence::default();
            persistence.install_store(session_store.clone());
            std::sync::Mutex::new(persistence)
        }),
        session_store,
        session_catalog_warmup: Mutex::new(None),
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(interrupted_hint),
        writable,
        image_repair: Arc::new(SessionImageRepair::new(
            writable_sessions,
            ImageReader::new(machine.files.clone()),
        )),
        transcript: interactive_transcript,
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener),
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(initial_mcp)),
        mcp_commands: &mcp_commands,
        skills_commands: Some(&skills_commands),
        credits: Some(&credits),
        model_catalog: Some(&credits),
        model_catalog_warmup: Some(Arc::new(gateway_pool::BlockingModelCatalogSource::new(credits.clone()))),
        session_commands: std::sync::Mutex::new(session_commands),
        settings_catalog: std::sync::Mutex::new(native_settings_catalog(&interactive_startup)),
        settings_menu: std::sync::Mutex::new(SettingsMenu::default()),
        statusline_menu: std::sync::Mutex::new(trogonai_harness_config::menu::statusline_menu()),
        workspace_menu: std::sync::Mutex::new(DirectoryMenu::closed()),
        mcp_menu: std::sync::Mutex::new(trogonai_harness_mcp::menu_state::State::default()),
        mcp_menu_view: std::sync::Mutex::new(native_mcp_menu::NativeMcpMenuView::default()),
        help_menu: std::sync::Mutex::new(trogonai_harness_commands::HelpMenu::default()),
        usage_menu: std::sync::Mutex::new(UsageMenu::default()),
        fork_menu: std::sync::Mutex::default(),
        info_panel: std::sync::Mutex::default(),
        auth_picker: std::sync::Mutex::default(),
        usage_dashboard: Some(usage_dashboard),
        skills: std::sync::Mutex::new(interactive_skill_runtime),
        settings_store: interactive_settings_store.as_ref(),
        snapshot_discarder: Arc::clone(&snapshot_discarder),
        auth_home: Some(profile.store().clone()),
        auth_secrets: profile.secrets.clone(),
        auth_transport: profile.transport.clone(),
        auth_loopback: Arc::new(trogonai_harness_host_native::NativeLoopback),
        mcp_seams: std::rc::Rc::clone(&mcp_seams_for_bootstrap),
        load_mcp_runtime: Arc::clone(&load_mcp_runtime_for_bootstrap),
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: std::sync::Mutex::new(None),
        mcp_authentication_pending: std::sync::Mutex::new(None),
        mcp_startup_notice: std::sync::Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: machine.environment.clone(),
        host: machine.interactive_host(),
        files: machine.files.clone(),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry: tool_registry.clone(),
        permission_rules: std::sync::Mutex::new(PermissionRuleSet::default()),
        review_endpoint,
        workspace_root: machine.working_directory.clone(),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: native_file_workspace(machine),
        login_shell,
        run_queued_prompt: run_turn,
        resizes: std::sync::Mutex::new(NativeTerminalResize::new().watch().ok()),
        lifecycle_view: std::sync::Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive(machine.working_directory.clone()),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
        attention_queued: std::sync::atomic::AtomicBool::new(false),
        worker: interactive_worker,
        diagnostics,
        durable_queue: Arc::new(Mutex::new(native_turn_queue::NativeTurnQueue::required())),
        worker_cv: Arc::new(Condvar::new()),
        worker_shutdown: Arc::new(AtomicBool::new(false)),
        worker_join: Mutex::new(None),
        publication: Arc::new(Mutex::new(false)),
        publication_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        pending_finished_prompt: Arc::new(Mutex::new(None)),
        direct_commands: Arc::new(Mutex::new(std::collections::HashMap::new())),
        active_turn_cancel: Arc::new(Mutex::new(None)),
        approval_prompt: Mutex::new(ApprovalPrompt::new()),
        question_prompt: Mutex::new(QuestionPrompt::new()),
        input_limit_rejection: Mutex::new(RejectionNotice::new()),
        stream: Arc::new(Mutex::new(StreamState::default())),
        submission: Arc::new(Mutex::new(SubmissionState::default())),
        tracer: interactive_tracer,
        worker_started: AtomicBool::new(false),
        launch: std::sync::Mutex::new(applied_launch.clone()),
        handoff: std::sync::Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(std::sync::Mutex::new(Vec::new())),
        processed_prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new(
                machine.working_directory.to_string_lossy(),
            ),
        ),
        frame: std::sync::Mutex::new(NativeFrameState {
            no_color: machine
                .environment
                .var(NO_COLOR_VARIABLE)
                .is_some_and(|value| !value.is_empty()),
            tmux_reset: Some(tmux_reset),
            ..NativeFrameState::default()
        }),
        managed_executions,
        gateway_pool,
        provider_selection: std::sync::Mutex::new(provider_selection),
        render_theme: Arc::new(std::sync::Mutex::new(render_theme)),
        startup: startup_cell,
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(Some(startup_credential_task)),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    let bootstrap_config = BootstrapConfig {
        footer_rows: FOOTER_ROWS,
        default_model: DEFAULT_MODEL,
        default_agent_step_limit: MaxAgentSteps::default(),
        trogonai_version: env!("CARGO_PKG_VERSION"),
        record_requested: applied_launch.record_requested,
    };
    let tracer = runtime.tracer.as_ref();
    let deps = InteractiveDeps {
        start_worker: Rc::new(|app: &mut InteractiveApp| {
            app.start_worker_loop()
                .map_err(|error| InteractiveAppError::Runtime(error.to_string()))
        }),
        write_stderr: Rc::new(|text| write_real_stderr(text).map_err(|error| error.to_string())),
        write_stdout: Rc::new(|text| write_real_stdout(text).map_err(|error| error.to_string())),
        format_unexpected_error: Rc::new(|error| Some(format!("trogonai-agent: {error}\n"))),
        replace_process: Rc::new(replace_process_default),
    };
    let mut abnormal_exit = trogonai_harness_host_native::abnormal_exit::NativeAbnormalExitHandlers::new();
    let code = crate::interactive_entry::run(BeforeInteractiveResult::Interactive(launch), &deps, |launch| {
        let mut app = InteractiveApp::init(
            mode,
            input,
            output,
            window,
            title,
            tracer,
            InteractiveProviders {
                secrets: profile.secrets.as_ref(),
                clipboard: &clipboard,
                devbox: Some(devbox.as_ref()),
                context: &context,
                workspace_host: None,
                workspace_executor: None,
                mcp_commands: &mcp_commands,
                skills_commands: &skills_commands,
                urls: url_opener.as_ref(),
                credits: &credits,
                agent_stream: &credits,
                title_model: Some(trogonai_harness_gateway::TITLE_MODEL),
                notifications: &notifications,
                snapshot_discarder: snapshot_discarder.as_ref(),
                environment: &ProcessEnvironment,
                runtime: &runtime,
            },
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|error| match error {
            InteractiveAppError::Mode(trogonai_harness_host::terminal_mode::TerminalModeError::NotATerminal) => {
                InteractiveInitError::NotATerminal
            }
            InteractiveAppError::TerminalTooSmallError => InteractiveInitError::TerminalTooSmallError,
            other => InteractiveInitError::Unexpected(other),
        })?;
        trogonai_harness_host::abnormal_exit::AbnormalExitHandlers::install(
            &mut abnormal_exit,
            trogonai_harness_render::terminal::abnormal_exit_restore_sequence(
                runtime.environment.var("TMUX").as_deref(),
            ),
        )
        .map_err(|error| InteractiveInitError::Unexpected(InteractiveAppError::Runtime(error.to_string())))?;
        let mut bootstrap_providers = native_bootstrap::NativeBootstrapProviders::new(
            Arc::clone(&interactive_startup),
            machine.environment.clone(),
            machine.files.clone(),
            Arc::clone(&load_mcp_runtime_for_bootstrap),
            std::rc::Rc::clone(&mcp_seams_for_bootstrap),
            runtime.cancel.clone(),
            runtime.host.clone(),
            Arc::clone(&runtime.clock_handle),
            Arc::clone(&runtime.timer),
            Arc::clone(&runtime.tracer),
            Arc::clone(&runtime.render_theme),
            applied_launch.record_requested,
        );
        native_bootstrap::bootstrap_native_application(&mut app, &runtime, &mut bootstrap_providers, bootstrap_config)
            .map_err(|error| InteractiveInitError::Unexpected(InteractiveAppError::Runtime(error)))?;
        app.apply_launch(&applied_interactive_launch(launch))
            .map_err(InteractiveInitError::Unexpected)?;
        runtime.start_session_catalog_warmup();
        runtime.start_interrupted_hint();
        Ok(app)
    })
    .unwrap_or(1);
    let _ = trogonai_harness_host::abnormal_exit::AbnormalExitHandlers::uninstall(&mut abnormal_exit);
    skill_cancel.cancel();
    trogonai_harness_cli::lsp_component_selection::shutdown_session();
    trogonai_harness_cli::hook_component_selection::shutdown();
    code
}

impl NativeAppRuntimeComposition<'_> {
    fn owned_turn_runtime(&self) -> Arc<owned_turn_runtime::NativeTurnRuntime> {
        Arc::new(owned_turn_runtime::NativeTurnRuntime {
            program_status: self.program_status.clone(),
            clock_handle: self.clock_handle.clone(),
            timer: self.timer.clone(),
            entropy: self.entropy.clone(),
            environment: self.environment.clone(),
            workspace_root: self.workspace_root.clone(),
            login_shell: self.login_shell.clone(),
            session: self.session.clone(),
            session_persistence: self.session_persistence.clone(),
            session_store: self.session_store.clone(),
            writable: self.writable.clone(),
            change_tracker: self.change_tracker.clone(),
            transcript: self.transcript.clone(),
            mcp: self.mcp.clone(),
            mcp_availability: self.mcp_availability.clone(),
            worker: self.worker.clone(),
            diagnostics: self.diagnostics.clone(),
            durable_queue: self.durable_queue.clone(),
            worker_cv: self.worker_cv.clone(),
            worker_shutdown: self.worker_shutdown.clone(),
            pending_finished_prompt: self.pending_finished_prompt.clone(),
            direct_commands: self.direct_commands.clone(),
            active_turn_cancel: self.active_turn_cancel.clone(),
            stream: self.stream.clone(),
            submission: self.submission.clone(),
            tracer: self.tracer.clone(),
            lifecycle_events: self.lifecycle_events.clone(),
            processed_prompts: self.processed_prompts.clone(),
            managed_executions: self.managed_executions.clone(),
            model_cache: self.model_cache.clone(),
            startup: self.startup.clone(),
            run_queued_prompt: self.run_queued_prompt.clone(),
            cancel: self.cancel.clone(),
            publication: self.publication.clone(),
            publication_generation: self.publication_generation.clone(),
            mcp_leases: Arc::clone(&self.mcp_seams.leases),
        })
    }
}

#[cfg(test)]
mod tests;
