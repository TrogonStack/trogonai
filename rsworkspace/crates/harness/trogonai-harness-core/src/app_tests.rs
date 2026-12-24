use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    ContextProvider, InitialContextInput, ProviderContext, StaticContextInput, TransientContextInput,
};
use trogonai_harness_agent::run_command_tool::WorkspaceExecuteError;
use trogonai_harness_contracts::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_gateway::{CreditsReport, CreditsRequest};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::terminal_input::ScriptedTerminalInput;
use trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;
use trogonai_harness_host::terminal_window::FixedTerminalWindow;
use trogonai_harness_host::{ClipboardError, LaunchOutcome, NoClipboard, NoEnvironment, NoSecretStore, UrlOpener};
use trogonai_harness_mcp::command_provider::{
    Outcome as McpOutcome, ProviderError as McpProviderError, Request as McpRequest,
};
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_skills::{
    Command as SkillsCommand, CommandRequest as SkillsRequest, CommandResult as SkillsResult,
    ProviderError as SkillsProviderError,
};
use trogonai_harness_tooling::command_contract::RunCommandResult;
use trogonai_harness_tooling::{DevboxControl, DevboxError, DevboxOutcome, prepare_file_mutation_call};
use trogonai_harness_types::{
    AssistantHistoryTurn, CommittedFileKind, CommittedFileLine, Credential, DiffStat, ExecutionMemory, Message,
    ModelId, ModelRecoveryAction, ModelRecoveryCause, NoticeTone, PersistedToolStatus, ProviderId, SessionId, Span,
    ToolCallId, ToolName, WindowSize,
};
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::*;
use crate::app_render_runtime::FrameFlush;
use crate::input_full_transcript_runtime::ScrollStep;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute};
use trogonai_harness_input::MouseWheel;
use trogonai_harness_interaction::app_session_runtime::ResumeHandoffState;
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_render::terminal_diff::ShadowCommitState;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_skills::SkillName;
use trogonai_harness_text::diff::FullDiff;
use trogonai_harness_text::markdown_payload::TableRow;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;

#[derive(Default)]
struct Title {
    clears: AtomicUsize,
}

impl TerminalTitle for Title {
    fn set_model(&self, _model: &ModelId) {}

    fn clear(&self) {
        self.clears.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Debug)]
struct SilentContext;

#[async_trait]
impl ContextProvider for SilentContext {
    fn id(&self) -> &str {
        "test"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

#[derive(Default)]
struct Providers {
    initial_permission_mode: PermissionMode,
    notification_preferences: Mutex<Preferences>,
    configured: AtomicUsize,
    queued: Mutex<Vec<Notification>>,
    played: Mutex<Vec<Cue>>,
    presented: AtomicUsize,
    attention: Mutex<Vec<(TurnId, AttentionKind)>>,
    discarded_snapshots: Mutex<Vec<String>>,
    runtime_events: Mutex<Vec<String>>,
    refuse_selected_resume: std::sync::atomic::AtomicBool,
    shutdown_handoff: Mutex<Option<ResumeHandoff>>,
    installed_mcp: Mutex<Option<McpRuntimeToken>>,
    elapsed: Mutex<Duration>,
    submitted_prompts: Mutex<Vec<String>>,
    command_attachment: Mutex<CommandAttachment>,
    pasted_images: Mutex<Option<PastedImages>>,
    reject_submission: std::sync::atomic::AtomicBool,
    credentials_ready: std::sync::atomic::AtomicBool,
    last_flush_gesture_state: Mutex<(bool, bool, bool)>,
    flush_outcome: Mutex<Option<crate::app_render_runtime::FrameFlush>>,
    upgrade_apply_outcome: Mutex<Option<ApplyOutcome>>,
    upgrade_readiness: Mutex<Vec<UpgradeReadiness>>,
    model_menu: Mutex<FakeModelMenu>,
    mcp_menu: Mutex<FakeMcpMenu>,
    usage_menu: Mutex<FakeUsageMenu>,
    info_panel: Mutex<FakeInfoPanel>,
    full_transcript: Mutex<FakeFullTranscript>,
}

/// The host side of the full-transcript screen: whether it can open, whether
/// it is, and what it was asked to do, in order.
#[derive(Default)]
struct FakeFullTranscript {
    available: bool,
    open: bool,
    approval: bool,
    effects: Vec<&'static str>,
}

#[derive(Default)]
struct FakeInfoPanel {
    active: bool,
    scrolls: Vec<MenuStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageKey {
    Period(MenuStep),
    Move(MenuStep),
    Detail,
    Refresh,
}

#[derive(Default)]
struct FakeUsageMenu {
    active: bool,
    detail: bool,
    keys: Vec<UsageKey>,
}

#[derive(Default)]
struct FakeMcpMenu {
    active: bool,
    moves: Vec<MenuStep>,
    cycles: Vec<MenuStep>,
    preview: Option<String>,
}

#[derive(Default)]
struct FakeModelMenu {
    active: bool,
    query: String,
    highlighted: usize,
    catalog: Vec<&'static str>,
    switch_failure: Option<&'static str>,
    questions_per_model: usize,
    pending: Option<&'static str>,
    answers: Vec<usize>,
}

impl FakeModelMenu {
    const ANSWERS_PER_QUESTION: usize = 2;

    fn forget_pending(&mut self) {
        self.pending = None;
        self.answers.clear();
    }
}

#[async_trait]
impl DevboxProvider for Providers {
    async fn execute(
        &self,
        _command: &str,
        _cwd: &str,
        _control: &DevboxControl,
    ) -> Result<DevboxOutcome, DevboxError> {
        Ok(DevboxOutcome::NotThere)
    }
}

#[async_trait]
impl WorkspaceExecutor for Providers {
    async fn execute(
        &self,
        _command: &str,
        _cwd: &str,
        _timeout: Duration,
    ) -> Result<RunCommandResult, WorkspaceExecuteError> {
        Err(WorkspaceExecuteError::Unavailable)
    }
}

#[async_trait(?Send)]
impl McpCommandProvider for Providers {
    async fn handle(&self, _rest: &str, _request: &McpRequest<'_>) -> Result<McpOutcome, McpProviderError> {
        Err(McpProviderError::Unsupported)
    }
}

#[async_trait]
impl SkillsCommandProvider for Providers {
    fn parse<'input>(&self, rest: &'input str) -> SkillsCommand<'input> {
        SkillsCommand::parse(rest)
    }

    async fn execute(
        &self,
        _command: SkillsCommand<'_>,
        _request: SkillsRequest<'_>,
    ) -> Result<SkillsResult, SkillsProviderError> {
        Ok(SkillsResult::OpenMenu)
    }
}

#[async_trait]
impl CreditsSource for Providers {
    async fn look_up(&self, _request: &CreditsRequest<'_>) -> CreditsReport {
        CreditsReport::failed("unavailable")
    }
}

#[async_trait]
impl StreamProvider for Providers {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        Err(ProviderError::BadRequest("unavailable".to_owned()))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl UrlOpener for Providers {
    async fn launch(&self, _url: &str) -> LaunchOutcome {
        LaunchOutcome::Unsupported
    }
}

impl NotificationProvider for Providers {
    fn configure(&self) -> Result<(), DuplicateHandlerName> {
        self.configured.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn set_preferences(&self, preferences: Preferences) {
        *self.notification_preferences.lock().expect("notification preferences") = preferences;
    }

    fn preferences(&self) -> Preferences {
        *self.notification_preferences.lock().expect("notification preferences")
    }

    fn max_enabled(&self) -> bool {
        self.preferences().max
    }

    fn queue(&self, notification: Notification) {
        self.queued.lock().expect("queued notifications").push(notification);
    }

    fn presentation_finished(&self) {
        self.presented.fetch_add(1, Ordering::SeqCst);
    }

    fn flush(&self) {
        let queued = std::mem::take(&mut *self.queued.lock().expect("queued notifications"));
        self.played
            .lock()
            .expect("played notifications")
            .extend(queued.into_iter().map(|notification| notification.cue));
    }

    fn play_cue(&self, cue: Cue) {
        self.played.lock().expect("played notifications").push(cue);
    }

    fn play_max_cue(&self, cue: Cue) {
        if self.max_enabled() {
            self.play_cue(cue);
        }
    }

    fn dispatch_attention_required(&self, turn_id: TurnId, kind: AttentionKind) {
        self.attention.lock().expect("attention events").push((turn_id, kind));
    }
}

impl InteractiveNotificationProvider for Providers {
    fn configure_lifecycle(&self) -> Result<HookRuntimeView, DuplicateHandlerName> {
        self.configure()?;
        Ok(HookRuntimeView::empty())
    }
}

impl SnapshotDiscarder for Providers {
    fn discard(&self, path: &str) {
        self.discarded_snapshots
            .lock()
            .expect("discarded snapshots")
            .push(path.to_owned());
    }
}

#[async_trait(?Send)]
impl AppRuntimeComposition for Providers {
    fn supports_composer_editing(&self) -> bool {
        true
    }

    fn approval_prompt_active(&self) -> bool {
        self.full_transcript.lock().expect("full transcript").approval
    }

    fn full_transcript_screen_available(&self) -> bool {
        self.full_transcript.lock().expect("full transcript").available
    }

    fn full_transcript_screen_active(&self) -> bool {
        self.full_transcript.lock().expect("full transcript").open
    }

    fn transcript_depth(&self) -> trogonai_harness_output::Depth {
        if self.full_transcript_screen_active() {
            trogonai_harness_output::Depth::Full
        } else {
            trogonai_harness_output::Depth::Inline
        }
    }

    fn open_full_transcript(&self) -> Result<(), String> {
        let mut screen = self.full_transcript.lock().expect("full transcript");
        screen.open = true;
        screen.effects.push("open");
        Ok(())
    }

    fn close_full_transcript(&self) -> Result<(), String> {
        let mut screen = self.full_transcript.lock().expect("full transcript");
        screen.open = false;
        screen.effects.push("close");
        Ok(())
    }

    fn scroll_full_transcript(
        &self,
        direction: trogonai_harness_input::MouseWheel,
        step: crate::input_full_transcript_runtime::ScrollStep,
    ) {
        let effect = match (direction, step) {
            (MouseWheel::Up, ScrollStep::Page) => "page-up",
            (MouseWheel::Down, ScrollStep::Page) => "page-down",
            (MouseWheel::Up, ScrollStep::Wheel) => "wheel-up",
            (MouseWheel::Down, ScrollStep::Wheel) => "wheel-down",
        };
        self.full_transcript
            .lock()
            .expect("full transcript")
            .effects
            .push(effect);
    }

    fn request_full_transcript_frame(&self) {
        self.full_transcript
            .lock()
            .expect("full transcript")
            .effects
            .push("frame");
    }

    fn open_model_menu(&self) -> Result<(), String> {
        let mut menu = self.model_menu.lock().expect("model menu");
        menu.active = true;
        menu.query.clear();
        menu.highlighted = 0;
        Ok(())
    }

    fn close_model_menu(&self) -> Result<(), String> {
        let mut menu = self.model_menu.lock().expect("model menu");
        menu.active = false;
        menu.query.clear();
        menu.forget_pending();
        Ok(())
    }

    fn model_menu_active(&self) -> bool {
        self.model_menu.lock().expect("model menu").active
    }

    fn open_mcp_menu(&self) -> Result<(), String> {
        *self.mcp_menu.lock().expect("mcp menu") = FakeMcpMenu {
            active: true,
            ..FakeMcpMenu::default()
        };
        Ok(())
    }

    async fn cycle_mcp_menu_section(&self, step: MenuStep) -> Result<(), String> {
        self.mcp_menu.lock().expect("mcp menu").cycles.push(step);
        Ok(())
    }

    async fn submit_mcp_menu(&self) -> Result<(), String> {
        self.mcp_menu.lock().expect("mcp menu").preview =
            Some("{\"type\":\"object\"}\n  second line\u{1b}[31m".to_owned());
        Ok(())
    }

    fn back_mcp_menu(&self) {
        let mut menu = self.mcp_menu.lock().expect("mcp menu");
        if menu.preview.take().is_none() {
            menu.active = false;
        }
    }

    fn take_mcp_menu_insert(&self) -> Option<String> {
        self.mcp_menu.lock().expect("mcp menu").preview.clone()
    }

    fn move_mcp_menu(&self, step: MenuStep) -> bool {
        self.mcp_menu.lock().expect("mcp menu").moves.push(step);
        true
    }

    fn close_mcp_menu(&self) {
        self.mcp_menu.lock().expect("mcp menu").active = false;
    }

    fn mcp_menu_active(&self) -> bool {
        self.mcp_menu.lock().expect("mcp menu").active
    }

    fn info_panel_active(&self) -> bool {
        self.info_panel.lock().expect("info panel").active
    }

    fn scroll_info_panel(&self, step: MenuStep) {
        self.info_panel.lock().expect("info panel").scrolls.push(step);
    }

    fn close_info_panel(&self) {
        self.info_panel.lock().expect("info panel").active = false;
    }

    fn open_usage_menu(&self) {
        self.usage_menu.lock().expect("usage menu").active = true;
    }

    fn close_usage_menu(&self) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        menu.active = false;
        menu.detail = false;
    }

    fn usage_menu_active(&self) -> bool {
        self.usage_menu.lock().expect("usage menu").active
    }

    fn cycle_usage_menu_period(&self, step: MenuStep) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        menu.keys.push(UsageKey::Period(step));
    }

    fn move_usage_menu(&self, step: MenuStep) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        menu.keys.push(UsageKey::Move(step));
    }

    fn open_usage_menu_detail(&self) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        menu.keys.push(UsageKey::Detail);
        menu.detail = true;
    }

    fn back_usage_menu(&self) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        if menu.detail {
            menu.detail = false;
        } else {
            menu.active = false;
        }
    }

    fn refresh_usage_menu(&self) {
        let mut menu = self.usage_menu.lock().expect("usage menu");
        menu.keys.push(UsageKey::Refresh);
    }

    fn model_menu_query(&self) -> String {
        self.model_menu.lock().expect("model menu").query.clone()
    }

    fn set_model_menu_query(&self, query: &str) -> Result<(), String> {
        self.push_runtime_event(&format!("model-query:{query}"))?;
        let mut menu = self.model_menu.lock().expect("model menu");
        menu.query = query.to_owned();
        menu.highlighted = 0;
        Ok(())
    }

    fn move_model_menu(&self, step: MenuStep) -> bool {
        let mut menu = self.model_menu.lock().expect("model menu");
        let rows = if menu.pending.is_some() {
            FakeModelMenu::ANSWERS_PER_QUESTION
        } else {
            menu.catalog.len()
        };
        let Some(next) = step.wrapping_from(menu.highlighted, rows) else {
            return false;
        };
        menu.highlighted = next;
        true
    }

    fn model_menu_stage(&self) -> ModelPickerStage {
        let menu = self.model_menu.lock().expect("model menu");
        match (menu.pending, menu.answers.len()) {
            (None, _) => ModelPickerStage::Model,
            (Some(_), 0) => ModelPickerStage::Effort,
            (Some(_), _) => ModelPickerStage::Fast,
        }
    }

    fn step_back_model_menu(&self) -> bool {
        let mut menu = self.model_menu.lock().expect("model menu");
        if menu.pending.is_none() {
            return false;
        }
        if menu.answers.pop().is_none() {
            menu.pending = None;
        }
        true
    }

    async fn accept_model_menu(&self) -> Result<ModelMenuAcceptance, String> {
        let mut menu = self.model_menu.lock().expect("model menu");
        let model = match menu.pending {
            Some(model) => {
                let answer = menu.highlighted;
                menu.answers.push(answer);
                model
            }
            None => {
                let Some(model) = menu.catalog.get(menu.highlighted).copied() else {
                    return Ok(ModelMenuAcceptance::NothingSelected);
                };
                if menu.questions_per_model > 0 {
                    menu.pending = Some(model);
                }
                model
            }
        };
        if menu.pending.is_some() && menu.answers.len() < menu.questions_per_model {
            menu.highlighted = 0;
            return Ok(ModelMenuAcceptance::Advanced);
        }
        if let Some(failure) = menu.switch_failure {
            return Err(failure.to_owned());
        }
        let answers = menu
            .answers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        menu.forget_pending();
        drop(menu);
        let event = if answers.is_empty() {
            format!("model-switched:{model}")
        } else {
            format!("model-switched:{model}:{answers}")
        };
        self.push_runtime_event(&event)?;
        Ok(ModelMenuAcceptance::Applied)
    }

    fn open_skills_menu_with_query(&self, target: Span, query: &str) -> Result<(), String> {
        self.runtime_events.lock().expect("runtime events").push(format!(
            "skills-query:{}:{}:{query}",
            target.start(),
            target.end()
        ));
        Ok(())
    }

    fn initial_permission_mode(&self) -> PermissionMode {
        self.initial_permission_mode
    }

    fn restore_host_config(&self) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push("restore-host-config".to_owned());
        Ok(())
    }

    fn persist_accepted_model(&self, model: &ModelId) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("persist-model:{model}"));
        Ok(())
    }

    fn persist_accepted_permission_mode(&self, mode: PermissionMode) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("persist-mode:{mode}"));
        Ok(())
    }

    fn rebind_after_init(&self) {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push("rebind".to_owned());
    }

    fn start_auto_upgrade(&self, _upgrade: Arc<AutoUpgrade>, build: CurrentBuild<'_>) {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("start-upgrade:{}", build.version()));
    }

    async fn apply_ready_upgrade_shortcut(&self, readiness: UpgradeReadiness) -> Result<ApplyOutcome, String> {
        self.push_runtime_event("apply-upgrade")?;
        self.upgrade_readiness.lock().unwrap().push(readiness);
        Ok(self
            .upgrade_apply_outcome
            .lock()
            .unwrap()
            .unwrap_or(ApplyOutcome::NotReady))
    }

    fn cancel_upgrade_confirmation(&self) -> Result<(), String> {
        if *self.upgrade_apply_outcome.lock().unwrap() == Some(ApplyOutcome::ConfirmationRequested) {
            self.push_runtime_event("cancel-upgrade")?;
        }
        Ok(())
    }

    async fn prepare_resume_handoff_for_upgrade(&self) -> Result<(), String> {
        self.push_runtime_event("prepare-handoff")
    }

    fn request_resume_handoff_for_upgrade(&self) {
        self.push_runtime_event("request-handoff")
            .expect("record handoff request");
    }

    fn shutdown(&self, capture_resume_handoff: bool) -> Option<ResumeHandoff> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("shutdown:{capture_resume_handoff}"));
        capture_resume_handoff
            .then(|| self.shutdown_handoff.lock().expect("shutdown handoff").clone())
            .flatten()
    }

    async fn run_external_interactive(&self, argv: &[String]) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("external:{}", argv.join(" ")));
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
    ) -> Result<crate::app_render_runtime::FrameFlush, String> {
        *self.last_flush_gesture_state.lock().expect("last flush gesture state") =
            (ctrl_c_pending, esc_clear_armed, esc_interrupt_armed);
        self.push_runtime_event("flush-frame")?;
        if let Some(outcome) = self.flush_outcome.lock().unwrap().take() {
            self.push_runtime_event(&format!("flush-outcome:{outcome:?}"))?;
            Ok(outcome)
        } else {
            Ok(crate::app_render_runtime::FrameFlush::Committed)
        }
    }

    fn admit_submitted_text_prompt(&self, prompt: &str, images: &[ImageAttachment]) -> Result<bool, String> {
        self.push_runtime_event(&format!("submit-runtime:{prompt}:images={}", images.len()))?;
        if self.reject_submission.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.submitted_prompts
            .lock()
            .map_err(|_| "submitted prompts lock poisoned".to_owned())?
            .push(prompt.to_owned());
        Ok(true)
    }

    fn take_command_attachment(&self) -> CommandAttachment {
        std::mem::take(&mut self.command_attachment.lock().expect("command attachment"))
    }

    async fn attach_pasted_image_paths(&self, _text: &str) -> Result<Option<PastedImages>, String> {
        Ok(self.pasted_images.lock().expect("pasted images").clone())
    }

    fn note_submitted_prompt_frame_committed(&self) {
        self.push_runtime_event("submission-frame-committed")
            .expect("submission frame commit is recorded");
    }

    fn collect_pending_submission_facts(&self) {
        self.push_runtime_event("submission-facts")
            .expect("submission facts are recorded");
    }

    async fn suspend_to_job_control(&self) -> Result<(), String> {
        self.push_runtime_event("suspend")
    }

    async fn ensure_prompt_credential(&self) -> Result<bool, String> {
        self.push_runtime_event("ensure-credential")?;
        Ok(self.credentials_ready.load(Ordering::SeqCst))
    }

    async fn open_setup_hub(&self) -> Result<(), String> {
        self.push_runtime_event("setup")
    }

    async fn run_login_command(&self) -> Result<(), String> {
        self.push_runtime_event("login")
    }

    async fn run_logout_command(&self) -> Result<(), String> {
        self.push_runtime_event("logout")
    }

    async fn apply_auth_picker_choice(&self, choice: AuthChoice) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("auth-choice:{choice:?}"));
        Ok(())
    }

    async fn select_credential_source(&self, source: CredentialSource) -> Result<bool, String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("credential-source:{source}"));
        Ok(true)
    }

    async fn cooperative_transport_pulse(&self) -> Result<(), String> {
        self.push_runtime_event("transport-pulse")
    }

    async fn process_next_cooperative_prompt(&self) -> Result<(), String> {
        self.push_runtime_event("cooperative-prompt")
    }

    async fn handle_command(&self, command: &str) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("command:{command}"));
        Ok(())
    }

    async fn capture_image_attachment(&self, attachment: &mut ImageAttachment) -> Result<(), String> {
        self.runtime_events
            .lock()
            .expect("runtime events")
            .push(format!("capture-image:{}", attachment.id));
        Ok(())
    }

    fn has_prior_session_turns(&self) -> bool {
        true
    }

    async fn snapshot_and_queue_prompt(
        &self,
        prompt: &str,
        skill_spans: &[SkillDisplaySpan],
        review_draft: Option<&QueueReviewDraft>,
        recovery_checkpoint: Option<&RecoveryCheckpoint>,
    ) -> Result<bool, String> {
        self.runtime_events.lock().expect("runtime events").push(format!(
            "snapshot:{prompt}:skills={}:review={}:recovery={}",
            skill_spans.len(),
            review_draft.is_some(),
            recovery_checkpoint.is_some()
        ));
        Ok(prompt != "reject")
    }

    fn sync_worker_after_prompt_queue(&self) {
        self.push_runtime_event("sync-worker")
            .expect("worker synchronization is recorded");
    }

    fn write_user_prompt_card(
        &self,
        user: &UserTurn,
        has_prior_turns: bool,
        skill_spans: &[SkillDisplaySpan],
    ) -> Result<(), String> {
        self.runtime_events.lock().expect("runtime events").push(format!(
            "card:{}:prior={has_prior_turns}:skills={}",
            user.text,
            skill_spans.len()
        ));
        Ok(())
    }

    fn stop_stream(&self) {
        self.push_runtime_event("stop-stream")
            .expect("stream cancellation is recorded");
    }

    async fn clear_session(&self) -> Result<(), String> {
        self.push_runtime_event("clear-session")
    }

    async fn new_session(&self) -> Result<(), String> {
        self.push_runtime_event("new-session")
    }

    async fn reset_session(&self) -> Result<(), String> {
        self.push_runtime_event("reset-session")
    }

    async fn prepare_live_session_resume(&self, _options: &SessionLogOptions) -> Result<(), String> {
        self.push_runtime_event("prepare-resume")
    }

    async fn finish_live_session_resume(&self) -> Result<(), String> {
        self.push_runtime_event("finish-resume")
    }

    fn start_resumed_session_warmup(&self) {
        self.push_runtime_event("start-reconciliation")
            .expect("reconciliation is recorded");
    }

    async fn resume_selected_session(&self) -> Result<bool, SessionResumeError> {
        self.push_runtime_event("resume-selected")?;
        if self.refuse_selected_resume.load(Ordering::Acquire) {
            return Err(SessionResumeError::Failed("the session log is newer".to_owned()));
        }
        Ok(true)
    }

    async fn load_more_session_picker(&self) -> Result<bool, String> {
        self.push_runtime_event("load-more-sessions")?;
        Ok(true)
    }

    fn begin_resume_projection(&self) -> Result<ResumeProjection, String> {
        self.push_runtime_event("begin-projection")?;
        Ok(ResumeProjection::init(
            &trogonai_harness_render::transcript_runtime::TranscriptRuntime::default(),
            17,
            9,
        ))
    }

    fn install_resume_projection(&self, _projection: ResumeProjection) -> Result<(), String> {
        self.push_runtime_event("install-projection")
    }

    fn historical_tool_activity_kind(&self, call: &ToolCall) -> ToolActivityKind {
        self.push_runtime_event(&format!("historical-kind:{}", call.name))
            .expect("historical classification is recorded");
        ToolActivityKind::Read
    }

    fn persist_resume_view_after_frame(&self) {
        self.push_runtime_event("persist-resume-view")
            .expect("resume view persistence is recorded");
    }

    fn install_initial_mcp_runtime(&self, runtime: Option<McpRuntimeToken>) {
        *self.installed_mcp.lock().expect("installed MCP runtime") = runtime;
        self.push_runtime_event("mcp-install")
            .expect("MCP installation is recorded");
    }

    fn acquire_mcp_runtime(&self) -> Option<McpRuntimeToken> {
        self.push_runtime_event("mcp-acquire")
            .expect("MCP acquisition is recorded");
        *self.installed_mcp.lock().expect("installed MCP runtime")
    }

    fn snapshot_mcp_model_catalog(
        &self,
        policy: PermissionPolicySnapshot,
        include_ask_deferred: bool,
    ) -> Result<McpModelCatalog, String> {
        self.push_runtime_event(&format!("mcp-catalog:{}:{include_ask_deferred}", policy.generation))?;
        Ok(McpModelCatalog {
            model_ids: vec![ModelId::new("mcp-model").expect("model id")],
            tool_names: vec!["mcp.echo".to_owned()],
        })
    }

    async fn wait_for_required_mcp(&self) -> Result<Option<String>, String> {
        self.push_runtime_event("mcp-wait")?;
        Ok(Some("ready".to_owned()))
    }

    async fn begin_mcp_reload(&self) -> Result<(), String> {
        self.push_runtime_event("mcp-reload")
    }

    fn take_mcp_reload_completion(&self) -> Result<Option<McpReloadCompletion>, String> {
        self.push_runtime_event("mcp-take-reload")?;
        Ok(Some(McpReloadCompletion::Published(Some(12))))
    }

    fn start_mcp_discovery(&self) {
        self.push_runtime_event("mcp-discovery")
            .expect("MCP discovery is recorded");
    }

    fn has_mcp_tool(&self, name: &str, access: McpAccess) -> bool {
        self.push_runtime_event(&format!("mcp-has:{name}:{access:?}"))
            .expect("MCP lookup is recorded");
        name == "mcp.echo"
    }

    fn validate_mcp_tool(&self, name: &str, arguments_json: &str, access: McpAccess) -> Result<McpValidation, String> {
        self.push_runtime_event(&format!("mcp-validate:{name}:{access:?}"))?;
        Ok(McpValidation {
            arguments_json: arguments_json.to_owned(),
        })
    }

    async fn call_mcp_tool(
        &self,
        name: &str,
        arguments_json: &str,
        max_result_bytes: usize,
        access: McpAccess,
    ) -> Result<Option<McpCallResult>, String> {
        self.push_runtime_event(&format!(
            "mcp-call:{name}:{arguments_json}:{max_result_bytes}:{access:?}"
        ))?;
        Ok(Some(McpCallResult {
            content: "called".to_owned(),
        }))
    }

    fn search_mcp_tools(
        &self,
        query: &str,
        limit: usize,
        policy: PermissionPolicySnapshot,
        access: McpAccess,
    ) -> Result<McpSearchResult, String> {
        self.push_runtime_event(&format!("mcp-search:{query}:{limit}:{}:{access:?}", policy.generation))?;
        Ok(McpSearchResult {
            tool_names: vec!["mcp.echo".to_owned()],
        })
    }

    fn mcp_tool_schema_json(
        &self,
        name: &str,
        policy: PermissionPolicySnapshot,
        access: McpAccess,
    ) -> Result<Option<McpToolSchema>, String> {
        self.push_runtime_event(&format!("mcp-schema:{name}:{}:{access:?}", policy.generation))?;
        Ok(Some(McpToolSchema {
            schema_json: "{}".to_owned(),
        }))
    }

    fn list_mcp_servers_and_tools(&self) -> Result<String, String> {
        self.push_runtime_event("mcp-health")?;
        Ok("server: mcp.echo".to_owned())
    }

    fn summarize_mcp_servers(&self) -> Result<String, String> {
        self.push_runtime_event("mcp-summary")?;
        Ok("1 ready".to_owned())
    }

    fn snapshot_mcp_tool_names(&self) -> Result<Vec<String>, String> {
        self.push_runtime_event("mcp-names")?;
        Ok(vec!["mcp.echo".to_owned()])
    }

    fn snapshot_mcp_access_view(
        &self,
        owner_id: &str,
        parent_id: &str,
        policy: PermissionPolicySnapshot,
        features_visible: bool,
    ) -> Result<Option<McpAccessView>, String> {
        self.push_runtime_event(&format!(
            "mcp-access:{owner_id}:{parent_id}:{}:{features_visible}",
            policy.generation
        ))?;
        Ok(Some(McpAccessView {
            tool_names: vec!["mcp.echo".to_owned()],
        }))
    }

    fn snapshot_mcp_definition(&self, name: &str, known: McpToolBinding) -> Result<DefinitionSnapshot, String> {
        self.push_runtime_event(&format!("mcp-definition:{name}:{known:?}"))?;
        Ok(DefinitionSnapshot::Current)
    }

    fn snapshot_gateway_tool_projection(
        &self,
        tool_set: ToolSetSelection,
        permission_mode: PermissionMode,
        policy: PermissionPolicySnapshot,
    ) -> Result<GatewayToolProjection, String> {
        self.push_runtime_event(&format!(
            "gateway-tools:{tool_set:?}:{permission_mode}:{}",
            policy.generation
        ))?;
        Ok(GatewayToolProjection {
            tool_names: vec!["read_file".to_owned(), "mcp.echo".to_owned()],
            guidance: "guidance".to_owned(),
        })
    }

    fn subagent_tool_context_for_admission(&self, admission: &SubagentAdmission) -> SubagentToolContext {
        self.push_runtime_event(&format!(
            "subagent-context:{}:{}",
            admission.owner_id, admission.parent_id
        ))
        .expect("subagent context is recorded");
        SubagentToolContext {
            permission_generation: 44,
        }
    }

    async fn run_subagent_child(
        &self,
        admission: &SubagentAdmission,
        message: &str,
    ) -> Result<SubagentRunOutcome, String> {
        self.push_runtime_event(&format!(
            "subagent-run:{}:{}:{message}",
            admission.owner_id, admission.parent_id
        ))?;
        Ok(SubagentRunOutcome::Completed)
    }

    fn reload_skills(&self) -> Result<(), String> {
        self.push_runtime_event("reload-skills")
    }

    fn allow_tool_for_session(&self, tool_name: &str, target_path: &str) -> Result<(), String> {
        self.push_runtime_event(&format!("allow-tool:{tool_name}:{target_path}"))
    }

    fn permission_reviewer_provider(&self) -> Option<PermissionReviewerProvider> {
        self.push_runtime_event("permission-reviewer")
            .expect("permission reviewer lookup is recorded");
        Some(PermissionReviewerProvider::Gateway)
    }

    fn describe_tool_action(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        self.push_runtime_event(&format!(
            "describe:{}:{}:{}",
            call.name,
            file_display_path.unwrap_or(""),
            advertised_dynamic_tool_names.join(",")
        ))?;
        Ok("active".to_owned())
    }

    fn describe_tool_action_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        self.push_runtime_event(&format!(
            "describe-completed:{}:{}:{}",
            call.name,
            file_display_path.unwrap_or(""),
            advertised_dynamic_tool_names.join(",")
        ))?;
        Ok("completed".to_owned())
    }

    fn describe_tool_action_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        self.push_runtime_event(&format!(
            "describe-denied:{}:{}:{label}:{}",
            call.name,
            file_display_path.unwrap_or(""),
            advertised_dynamic_tool_names.join(",")
        ))?;
        Ok("denied".to_owned())
    }

    fn request_tool_permission_sync<'request>(
        &self,
        request: ToolPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, String> {
        self.push_runtime_event(&format!(
            "permission:{}:{}:{}:{}",
            request.call.name,
            request.permission_mode,
            request.local_grants.len(),
            request.advertised_dynamic_tool_names.join(",")
        ))?;
        Err("ordinary-refused".to_owned())
    }

    fn request_prepared_file_mutation_permission_sync<'request>(
        &self,
        request: PreparedFileMutationPermissionRequest<'request>,
    ) -> Result<PermissionOutcome<'request>, String> {
        self.push_runtime_event(&format!(
            "permission-prepared:{}:{}:{}",
            request.call.name,
            request.permission_mode,
            request.advertised_dynamic_tool_names.join(",")
        ))?;
        Err("prepared-refused".to_owned())
    }

    fn validate_tool_call(&self, call: &ToolCall) -> Result<ToolCallValidationResult, String> {
        self.push_runtime_event(&format!("validate:{}", call.name))?;
        Ok(ToolCallValidationResult::Failure("invalid".to_owned()))
    }

    fn check_tool_availability(&self, call: &ToolCall) -> Result<Option<String>, String> {
        self.push_runtime_event(&format!("availability:{}", call.name))?;
        Ok(Some("offline".to_owned()))
    }

    fn permission_target_for_call(
        &self,
        call: &ToolCall,
        advertised_dynamic_tool_names: &[String],
    ) -> Result<String, String> {
        self.push_runtime_event(&format!(
            "permission-target:{}:{}",
            call.name,
            advertised_dynamic_tool_names.join(",")
        ))?;
        Ok("/workspace/file".to_owned())
    }

    fn prepare_permission_state_action(&self, call: &ToolCall) -> Result<PermissionStateAction, String> {
        self.push_runtime_event(&format!("permission-state:{}", call.name))?;
        Err("state-refused".to_owned())
    }

    fn write_subagent_snapshot(&self) -> Result<(), String> {
        self.push_runtime_event("subagent-snapshot")
    }

    fn refresh_subagent_manager_projection(&self) -> Result<(), String> {
        self.push_runtime_event("subagent-refresh")
    }

    fn refresh_subagent_manager_projection_now(&self) -> Result<(), String> {
        self.push_runtime_event("subagent-refresh-now")
    }

    fn acknowledge_subagent_manager_selection(&self) -> Result<(), String> {
        self.push_runtime_event("subagent-ack-selection")
    }

    fn acknowledge_visible_subagent_child_before_close(&self) {
        self.push_runtime_event("subagent-ack-visible")
            .expect("visible acknowledgement is recorded");
    }

    fn fetch_model_ids(&self) -> Result<Vec<ModelId>, String> {
        self.push_runtime_event("model-fetch")?;
        Ok(vec![ModelId::new("rust/provider-model").expect("model id")])
    }

    fn start_model_cache_warmup(&self) {
        self.push_runtime_event("model-warmup").expect("warmup is recorded");
    }

    fn is_model_cache_loading(&self) -> bool {
        self.push_runtime_event("model-loading")
            .expect("loading lookup is recorded");
        true
    }

    fn is_model_cache_failed(&self) -> bool {
        self.push_runtime_event("model-failed")
            .expect("failure lookup is recorded");
        false
    }

    fn snapshot_cached_model_ids(&self) -> Option<Vec<ModelId>> {
        self.push_runtime_event("model-snapshot").expect("snapshot is recorded");
        Some(vec![ModelId::new("rust/provider-model").expect("model id")])
    }

    fn resolved_model_capabilities(&self, model: &ModelId) -> Capabilities {
        self.push_runtime_event(&format!("model-capabilities:{model}"))
            .expect("capability lookup is recorded");
        Capabilities::for_model(model.as_str())
    }

    fn resolve_model_capabilities_for_request(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.push_runtime_event(&format!("model-resolve:{model}"))
            .expect("request capability lookup is recorded");
        Ok(Capabilities::for_model(model.as_str()))
    }

    async fn start_file_index(&self) -> Result<(), String> {
        self.push_runtime_event("file-index-start")
    }

    async fn file_completions(&self, query: &str, limit: usize) -> Result<Vec<FileCompletion>, String> {
        self.push_runtime_event(&format!("file-completions:{query}:{limit}"))?;
        Ok(vec![FileCompletion {
            path: "src/main.rs".to_owned(),
            kind: CandidateKind::File,
            matched_spans: Vec::new(),
        }])
    }

    fn file_completions_depend_on_index(&self, query: &str) -> bool {
        self.push_runtime_event(&format!("file-index-dependency:{query}"))
            .expect("file-index dependency is recorded");
        query == "main"
    }

    fn file_index_state(&self) -> IndexState {
        self.push_runtime_event("file-index-state")
            .expect("file-index state is recorded");
        IndexState::Loading
    }

    async fn refresh_file_index(&self) -> Result<(), String> {
        self.push_runtime_event("file-index-refresh")
    }

    fn workspace_access(&self) -> WorkspaceAccess {
        self.push_runtime_event("workspace-access")
            .expect("workspace access is recorded");
        WorkspaceAccess::empty(false)
    }

    fn workspace_access_scope(&self) -> AccessScope {
        self.push_runtime_event("workspace-scope")
            .expect("workspace scope is recorded");
        WorkspaceAccess::empty(false).scope(WorkspaceRoot::new("/workspace").expect("workspace root"))
    }

    fn adopt_workspace_access(&self, access: WorkspaceAccess) {
        self.push_runtime_event(&format!("workspace-adopt:{}", access.directories().len()))
            .expect("workspace adoption is recorded");
    }

    async fn install_workspace_access(&self, access: WorkspaceAccess) -> Result<bool, String> {
        self.push_runtime_event(&format!("workspace-install:{}", access.directories().len()))?;
        Ok(true)
    }

    async fn refresh_workspace_access(&self) -> Result<bool, String> {
        self.push_runtime_event("workspace-refresh")?;
        Ok(true)
    }

    async fn is_current_file_completion(&self, query: &str, path: &str, kind: CandidateKind) -> bool {
        self.push_runtime_event(&format!("file-current:{query}:{path}:{kind:?}"))
            .expect("current completion is recorded");
        true
    }

    fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId> {
        self.push_runtime_event(&format!("model-completions:{query}:{limit}"))
            .expect("model completions are recorded");
        vec![ModelId::new("rust/provider-model").expect("model id")]
    }

    fn catalog_model_completion(&self, model: &str) -> Option<ModelId> {
        self.push_runtime_event(&format!("model-completion:{model}"))
            .expect("exact model completion is recorded");
        Some(ModelId::new(model).expect("model id"))
    }

    fn push_text(&self, text: &str) -> Result<(), String> {
        self.push_runtime_event(&format!("push-text:{text}"))
    }

    async fn process_queued_prompt(&self, prompt: QueuedPrompt) -> Result<(), TurnExecutionError> {
        self.push_runtime_event(&format!("process-prompt:{}", prompt.prompt))
            .expect("queued prompt is recorded");
        Ok(())
    }

    async fn execute_tool_call(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.push_runtime_event(&format!("execute-tool:{}", request.call.name))
            .expect("tool execution is recorded");
        Ok(ToolExecutionResult::success("executed"))
    }

    async fn append_runtime_context_message(&self, messages: &mut Vec<Message>) -> Result<(), String> {
        self.push_runtime_event("context-runtime")?;
        messages.push(Message::user("runtime"));
        Ok(())
    }

    fn append_static_context_message(&self, messages: &mut Vec<Message>) -> Result<(), String> {
        self.push_runtime_event("context-static")?;
        messages.push(Message::user("static"));
        Ok(())
    }

    fn write_transcript(&self, text: &[u8], record: bool) -> Result<(), String> {
        self.push_runtime_event(&format!("transcript:{}:{record}", String::from_utf8_lossy(text)))
    }

    fn write_transcript_classified(&self, text: &[u8], record: bool, class: RawEntryClass) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "transcript-classified:{}:{record}:{class:?}",
            String::from_utf8_lossy(text)
        ))
    }

    fn write_completed_tool_status(&self, kind: ToolOutcomeKind, text: &[u8], record: bool) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "tool-status:{kind:?}:{}:{record}",
            String::from_utf8_lossy(text)
        ))
    }

    fn write_completed_tool_status_returning_entry_id(
        &self,
        kind: ToolOutcomeKind,
        text: &[u8],
        record: bool,
    ) -> Result<u32, String> {
        self.push_runtime_event(&format!(
            "tool-status-id:{kind:?}:{}:{record}",
            String::from_utf8_lossy(text)
        ))?;
        Ok(41)
    }

    fn attach_historical_tool_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "historical:{entry_id}:{}:{activity_kind:?}:{}",
            call.name, result.output
        ))
    }

    fn attach_historical_tool_detail_with_lifecycle(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
        lifecycle_id: &ToolLifecycleId,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "historical-lifecycle:{entry_id}:{}:{activity_kind:?}:{}:{}",
            call.name, result.output, lifecycle_id.call
        ))
    }

    fn attach_historical_tool_detail_after_command_output(
        &self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "historical-after-output:{entry_id}:{}:{activity_kind:?}:{}",
            call.name, result.output
        ))
    }

    fn append_replaceable_transcript_line(&self, text: &[u8]) -> Result<u32, String> {
        self.push_runtime_event(&format!("transcript-replaceable:{}", String::from_utf8_lossy(text)))?;
        Ok(52)
    }

    fn append_replaceable_transcript_line_classified(&self, text: &[u8], class: RawEntryClass) -> Result<u32, String> {
        self.push_runtime_event(&format!(
            "transcript-replaceable-classified:{}:{class:?}",
            String::from_utf8_lossy(text)
        ))?;
        Ok(53)
    }

    fn append_replaceable_transcript_line_silent(&self, text: &[u8]) -> Result<u32, String> {
        self.push_runtime_event(&format!(
            "transcript-replaceable-silent:{}",
            String::from_utf8_lossy(text)
        ))?;
        Ok(54)
    }

    fn append_replaceable_transcript_line_silent_classified(
        &self,
        text: &[u8],
        class: RawEntryClass,
    ) -> Result<u32, String> {
        self.push_runtime_event(&format!(
            "transcript-replaceable-silent-classified:{}:{class:?}",
            String::from_utf8_lossy(text)
        ))?;
        Ok(55)
    }

    fn replace_trailing_transcript_line(&self, text: &[u8]) -> Result<bool, String> {
        self.push_runtime_event(&format!("transcript-replace:{}", String::from_utf8_lossy(text)))?;
        Ok(true)
    }

    fn replace_trailing_transcript_line_silent(&self, text: &[u8]) -> Result<bool, String> {
        self.push_runtime_event(&format!("transcript-replace-silent:{}", String::from_utf8_lossy(text)))?;
        Ok(true)
    }

    fn write_domain_notice(&self, notice: SemanticNotice, record: bool) -> Result<(), String> {
        self.push_runtime_event(&format!("notice-write:{}:{}:{record}", notice.topic, notice.body))
    }

    fn append_domain_notice(&self, notice: SemanticNotice) -> Result<u32, String> {
        self.push_runtime_event(&format!("notice-append:{}:{}", notice.topic, notice.body))?;
        Ok(56)
    }

    fn append_replaceable_domain_notice(&self, notice: SemanticNotice) -> Result<u32, String> {
        self.push_runtime_event(&format!("notice-append-replaceable:{}:{}", notice.topic, notice.body))?;
        Ok(57)
    }

    fn replace_domain_notice(&self, entry_id: u32, notice: SemanticNotice) -> Result<bool, String> {
        self.push_runtime_event(&format!("notice-replace:{entry_id}:{}:{}", notice.topic, notice.body))?;
        Ok(true)
    }

    fn write_command_output_chunk(&self, stream: CommandOutputStream, text: &[u8], record: bool) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "command-output:{}:{}:{record}",
            stream.label(),
            String::from_utf8_lossy(text)
        ))
    }

    fn write_command_output_chunk_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: CommandOutputStream,
        text: &[u8],
        record: bool,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "command-output-lifecycle:{}:{}:{}:{record}",
            lifecycle_id.map(|id| id.call.as_str()).unwrap_or("none"),
            stream.label(),
            String::from_utf8_lossy(text)
        ))
    }

    fn flush_command_output_summary(&self, record: bool) -> Result<(), String> {
        self.push_runtime_event(&format!("command-output-flush:{record}"))
    }

    fn flush_command_output_summary_for_lifecycle(
        &self,
        lifecycle_id: Option<&ToolLifecycleId>,
        record: bool,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "command-output-flush-lifecycle:{}:{record}",
            lifecycle_id.map(|id| id.call.as_str()).unwrap_or("none")
        ))
    }

    fn register_and_emit_diff_block(&self, payload: DiffEntryPayload) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "diff-register:{}:{}:{}:{}",
            String::from_utf8_lossy(&payload.preview),
            payload.additions,
            payload.deletions,
            payload.full.is_some()
        ))
    }

    fn full_diff_for_marker(&self, id: u32) -> Option<&[u8]> {
        self.push_runtime_event(&format!("diff-full:{id}"))
            .expect("full-diff lookup is recorded");
        (id == 7).then_some(b"full diff".as_slice())
    }

    fn has_full_diff_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool {
        self.push_runtime_event(&format!("diff-lifecycle:{}", lifecycle_id.call))
            .expect("full-diff lifecycle lookup is recorded");
        lifecycle_id.call.as_str() == "diff-call"
    }

    fn full_transcript_sidecar_capability(&self) -> Option<&SessionChildCapability> {
        self.push_runtime_event("transcript-sidecar")
            .expect("sidecar lookup is recorded");
        None
    }

    fn pacer_emit(&self, text: &[u8]) -> Result<(), String> {
        self.push_runtime_event(&format!("pacer-emit:{}", String::from_utf8_lossy(text)))
    }

    fn append_assistant_table(&self, table: TablePayload) -> Result<(), String> {
        self.push_runtime_event(&format!("assistant-table:{}:{}", table.rows.len(), table.column_count))
    }

    fn append_assistant_code_block(&self, block: CodeBlockPayload) -> Result<(), String> {
        self.push_runtime_event(&format!("assistant-code:{}:{}", block.language, block.code))
    }

    fn append_assistant_thematic_rule(&self) -> Result<(), String> {
        self.push_runtime_event("assistant-rule")
    }

    fn append_history_turn(&self, turn: HistoryTurn) -> Result<(), String> {
        let _ = turn;
        self.push_runtime_event("history-turn")
    }

    fn persist_runtime_preferences(&self, patch: SessionPreferencePatch) -> Result<PreferenceCommitResult, String> {
        self.push_runtime_event(&format!("preferences:{patch:?}"))?;
        Err("preference-probe".to_owned())
    }

    fn append_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "finished-prompt:{}:{}",
            finished.summary.is_some(),
            finished.snapshot_files.is_some()
        ))
    }

    fn native_clear_probe_eligible(&self, byte: u8) -> bool {
        self.push_runtime_event(&format!("native-clear-eligible:{byte}"))
            .expect("native-clear eligibility is recorded");
        byte == b'x'
    }

    fn native_clear_probe_expected_row(&self) -> Option<u16> {
        Some(7)
    }

    fn monotonic_elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("elapsed time")
    }

    fn reset_visual_epoch_for_native_clear(&self) -> Result<(), String> {
        self.push_runtime_event("native-clear-reset")
    }

    fn collect_loop_facts(&self) -> Result<(), String> {
        self.push_runtime_event("loop-facts")
    }

    fn request_footer_frame(&self) {
        self.push_runtime_event("request-footer-frame")
            .expect("the footer request is recorded");
    }

    fn settle_terminal_paste_delivery_epoch(&self) -> Result<(), String> {
        self.push_runtime_event("paste-settle")
    }

    fn admit_resize_signal(&self, source: &str) {
        self.push_runtime_event(&format!("resize:{source}"))
            .expect("resize is recorded");
    }

    fn prepare_api_key_input_boundary(&self) {
        self.push_runtime_event("api-key-input-boundary")
            .expect("API-key input boundary is recorded");
    }

    fn attach_historical_tool_call_without_result(&self, entry_id: u32, call: &ToolCall) -> Result<(), String> {
        self.push_runtime_event(&format!("historical-no-result:{entry_id}:{}", call.name))
    }

    fn attach_historical_command_output(&self, entry_id: u32) {
        self.push_runtime_event(&format!("historical-command-output:{entry_id}"))
            .expect("historical command output is recorded");
    }

    fn attach_historical_cancelled_command_detail(
        &self,
        entry_id: u32,
        call: &ToolCall,
        command_artifact_handle: Option<&str>,
        replayed_output: bool,
    ) -> Result<(), String> {
        self.push_runtime_event(&format!(
            "historical-cancelled:{entry_id}:{}:{}:{replayed_output}",
            call.name,
            command_artifact_handle.unwrap_or("")
        ))
    }
}

impl Providers {
    fn push_runtime_event(&self, event: &str) -> Result<(), String> {
        self.runtime_events
            .lock()
            .map_err(|_| "runtime event lock poisoned".to_owned())?
            .push(event.to_owned());
        Ok(())
    }
}

fn providers<'a>(fixture: &'a Providers, context: &'a ContextRegistry) -> AppProviders<'a> {
    AppProviders {
        secrets: &NoSecretStore,
        clipboard: &NoClipboard,
        devbox: Some(fixture),
        context,
        workspace_host: None,
        workspace_executor: Some(fixture),
        mcp_commands: fixture,
        skills_commands: fixture,
        urls: fixture,
        credits: fixture,
        agent_stream: fixture,
        title_model: Some("test/title"),
        notifications: fixture,
        snapshot_discarder: fixture,
        environment: &NoEnvironment,
        runtime: fixture,
    }
}

#[test]
fn transcript_terminal_diff_and_pacer_forwarders_preserve_order_and_payloads() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    assert_eq!(app.session_title_model(), Some("test/title"));
    provider.runtime_events.lock().expect("runtime events").clear();

    assert_eq!(
        app.append_replaceable_transcript_line(b"working")
            .expect("replaceable line"),
        52
    );
    assert_eq!(
        app.append_replaceable_transcript_line_classified(b"classified", RawEntryClass::SubagentStatus,)
            .expect("classified line"),
        53
    );
    assert_eq!(
        app.append_replaceable_transcript_line_silent(b"silent")
            .expect("silent line"),
        54
    );
    assert_eq!(
        app.append_replaceable_transcript_line_silent_classified(b"silent-classified", RawEntryClass::SubagentStatus,)
            .expect("silent classified line"),
        55
    );
    assert!(
        app.replace_trailing_transcript_line(b"replacement")
            .expect("replacement")
    );
    assert!(
        app.replace_trailing_transcript_line_silent(b"quiet replacement")
            .expect("silent replacement")
    );

    app.write_domain_notice(
        SemanticNotice::new("terminal", NoticeTone::Information, "starting"),
        true,
    )
    .expect("notice writes");
    assert_eq!(
        app.append_domain_notice(SemanticNotice::new("session", NoticeTone::Information, "saved",))
            .expect("notice appends"),
        56
    );
    assert_eq!(
        app.append_replaceable_domain_notice(SemanticNotice::new("session", NoticeTone::Information, "saving",))
            .expect("replaceable notice appends"),
        57
    );
    assert!(
        app.replace_domain_notice(57, SemanticNotice::new("session", NoticeTone::Information, "saved"),)
            .expect("notice replaces")
    );

    let lifecycle_id = ToolLifecycleId::new(TurnId::new(9), ToolCallId::new("diff-call").expect("call id"));
    app.write_command_output_chunk(CommandOutputStream::Stdout, b"one", true)
        .expect("command output writes");
    app.write_command_output_chunk_for_lifecycle(Some(&lifecycle_id), CommandOutputStream::Stderr, b"two", false)
        .expect("lifecycle output writes");
    app.flush_command_output_summary(true).expect("command output flushes");
    app.flush_command_output_summary_for_lifecycle(Some(&lifecycle_id), false)
        .expect("lifecycle output flushes");

    let persisted = CommittedFilePresentation::new(
        "src/main.rs",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::addition(1, "changed")],
        DiffStat {
            additions: 1,
            deletions: 0,
        },
    );
    let prepared = app
        .prepare_persisted_file_diff(&persisted)
        .expect("persisted diff formats");
    assert_eq!(prepared.additions, 1);
    assert!(prepared.preview.windows(7).any(|window| window == b"changed"));
    app.register_and_emit_diff_block(DiffEntryPayload {
        preview: b"preview".to_vec(),
        additions: 3,
        deletions: 2,
        full: Some(FullDiff::new(b"full".to_vec(), lifecycle_id.clone())),
    })
    .expect("diff registers");
    let resolver = app.full_transcript_diff_resolver();
    assert_eq!(resolver.full_for_marker(7), Some(b"full diff".as_slice()));
    assert!(resolver.has_full_for_lifecycle(&lifecycle_id));
    assert!(app.full_transcript_sidecar_capability().is_none());

    app.pacer_emit(b"paced").expect("paced text emits");
    app.append_assistant_table(TablePayload {
        rows: vec![TableRow {
            cells: vec!["cell".to_owned()],
        }],
        column_count: 1,
        ..TablePayload::default()
    })
    .expect("table appends");
    app.append_assistant_code_block(CodeBlockPayload {
        language: "rust".to_owned(),
        code: "fn main() {}".to_owned(),
    })
    .expect("code block appends");
    app.append_assistant_thematic_rule().expect("thematic rule appends");
    let history = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("question"), "answer")));
    app.append_history_turn(history.clone()).expect("history turn appends");
    assert!(matches!(
        app.persist_runtime_preferences(SessionPreferencePatch::default()),
        Err(AppError::Runtime(message)) if message == "preference-probe"
    ));
    app.append_finished_prompt(FinishedPrompt::new(history.clone()))
        .expect("finished prompt appends");

    let mut callbacks = app.pacer_callbacks();
    callbacks.emit(b"callback").expect("callback emits");
    callbacks
        .finish(FinishedPrompt::new(history))
        .expect("callback finishes");
    assert_eq!(provider.presented.load(Ordering::SeqCst), 1);
    assert!(app.native_clear_probe_eligible(b'x'));
    assert!(!app.native_clear_probe_eligible(b'y'));
    app.prepare_api_key_input_boundary();

    assert_eq!(
        provider.runtime_events.lock().expect("runtime events").as_slice(),
        [
            "transcript-replaceable:working",
            "transcript-replaceable-classified:classified:SubagentStatus",
            "transcript-replaceable-silent:silent",
            "transcript-replaceable-silent-classified:silent-classified:SubagentStatus",
            "transcript-replace:replacement",
            "transcript-replace-silent:quiet replacement",
            "notice-write:terminal:starting:true",
            "notice-append:session:saved",
            "notice-append-replaceable:session:saving",
            "notice-replace:57:session:saved",
            "command-output:stdout:one:true",
            "command-output-lifecycle:diff-call:stderr:two:false",
            "command-output-flush:true",
            "command-output-flush-lifecycle:diff-call:false",
            "diff-register:preview:3:2:true",
            "diff-full:7",
            "diff-lifecycle:diff-call",
            "transcript-sidecar",
            "pacer-emit:paced",
            "assistant-table:1:1",
            "assistant-code:rust:fn main() {}",
            "assistant-rule",
            "history-turn",
            "preferences:SessionPreferencePatch { model: None, effort: None, fast_mode: None }",
            "finished-prompt:false:false",
            "pacer-emit:callback",
            "finished-prompt:false:false",
            "native-clear-eligible:120",
            "native-clear-eligible:121",
            "api-key-input-boundary",
        ]
    );
}

#[test]
fn native_input_loop_owns_terminal_until_an_orderly_exit() {
    let input = ScriptedTerminalInput::closing(b"hello\r/quit\r");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    assert!(matches!(app.run(), Ok(ExitCause::RequestedExit)));
    app.release_terminal();
    app.release_terminal();

    let rendered = output.written_text().expect("terminal output is text");
    assert!(rendered.contains("v1.2.3"));
    assert!(rendered.contains("❯ hello"));
    assert_eq!(title.clears.load(Ordering::SeqCst), 1);
    assert_eq!(
        input.polled_timeouts().first(),
        Some(&PollTimeout::Until(ACTIVE_POLL_TIMEOUT))
    );
}

#[test]
fn native_ctrl_g_routes_the_upgrade_apply_action_without_changing_the_composer() {
    let input = ScriptedTerminalInput::closing(b"\x07\x04");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    assert!(matches!(app.run(), Ok(ExitCause::RequestedExit)));
    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "apply-upgrade")
    );
    assert!(app.input_text.is_empty());
}

#[test]
fn a_confirmed_upgrade_exits_the_native_input_loop_before_consuming_more_input() {
    let input = ScriptedTerminalInput::closing(b"\x07unsubmitted text");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    *provider.upgrade_apply_outcome.lock().unwrap() = Some(ApplyOutcome::RelaunchRequested);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("application initializes");

    assert!(matches!(app.run(), Ok(ExitCause::RequestedExit)));
    assert!(app.input_text.is_empty());
    assert_eq!(provider.upgrade_readiness.lock().unwrap().len(), 1);
}

#[test]
fn editing_cancels_upgrade_confirmation_without_losing_the_typed_input() {
    let input = ScriptedTerminalInput::closing(b"\x07keep typing\x04");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    *provider.upgrade_apply_outcome.lock().unwrap() = Some(ApplyOutcome::ConfirmationRequested);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("application initializes");
    app.run().expect("editing continues without relaunch");
    assert_eq!(app.input_text, b"keep typing");
    let events = provider.runtime_events.lock().unwrap();
    let applied = events.iter().position(|event| event == "apply-upgrade").unwrap();
    let cancelled = events.iter().position(|event| event == "cancel-upgrade").unwrap();
    assert!(applied < cancelled);
}

#[test]
fn an_upgrade_shortcut_carries_the_unsent_draft_in_its_readiness_check() {
    let input = ScriptedTerminalInput::closing(b"keep this\x07\x04");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("application initializes");

    let _ = app.run().expect("application runs");
    assert_eq!(app.input_text, b"keep this");
    assert!(provider.upgrade_readiness.lock().unwrap()[0].prompt_present);
}

#[test]
fn outcome_flush_preserves_legacy_provider_success_errors_and_gestures() {
    struct Legacy {
        failed: bool,
        gestures: Mutex<Option<(bool, bool, bool)>>,
    }
    #[async_trait(?Send)]
    impl AppRuntimeComposition for Legacy {
        fn flush_requested_frame(&self, ctrl_c: bool, esc_clear: bool, esc_interrupt: bool) -> Result<(), String> {
            *self.gestures.lock().unwrap() = Some((ctrl_c, esc_clear, esc_interrupt));
            if self.failed {
                Err("legacy frame failed".into())
            } else {
                Ok(())
            }
        }
    }
    for failed in [false, true] {
        let legacy = Legacy {
            failed,
            gestures: Mutex::new(None),
        };
        let result = legacy.flush_requested_frame_with_outcome(true, false, true);
        if failed {
            assert_eq!(result, Err("legacy frame failed".into()));
        } else {
            assert_eq!(result, Ok(crate::app_render_runtime::FrameFlush::Committed));
        }
        let observed = *legacy.gestures.lock().unwrap();
        assert_eq!(observed, Some((true, false, true)));
    }
}

#[test]
fn resume_view_persistence_requires_a_committed_frame() {
    for outcome in [
        FrameFlush::Skipped,
        FrameFlush::InputPending,
        FrameFlush::Retry(ShadowCommitState::TerminalPartialWrite),
        FrameFlush::Retry(ShadowCommitState::ShadowFeedFailed),
        FrameFlush::Committed,
    ] {
        let input = ScriptedTerminalInput::new(b"");
        let output = CapturingTerminalOutput::new();
        let title = Title::default();
        let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
        let tracer = Tracer::disabled();
        let provider = Providers::default();
        provider.credentials_ready.store(true, Ordering::SeqCst);
        let context = ContextRegistry::new(Arc::new(SilentContext));
        let app = App::init(
            &AlwaysRawTerminalMode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            providers(&provider, &context),
            "1.2.3",
        )
        .expect("the application initializes");
        provider.runtime_events.lock().unwrap().clear();
        *provider.flush_outcome.lock().unwrap() = Some(outcome);

        app.flush_requested_frame().expect("the attempt settles");

        let events = provider.runtime_events.lock().unwrap().clone();
        let persisted = events.iter().filter(|event| *event == "persist-resume-view").count();
        assert_eq!(
            persisted,
            usize::from(outcome == FrameFlush::Committed),
            "{outcome:?}: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event == &format!("flush-outcome:{outcome:?}"))
        );
    }
}

/// `App::flush_requested_frame` crosses the provider boundary with no
/// access to `App` itself, so the armed-gesture state has to travel as
/// explicit parameters. This starts from a real `Gestures::press_ctrl_c_exit`
/// and checks the provider actually received it, not a hand-set bool.
#[test]
fn flush_requested_frame_carries_a_real_armed_ctrl_c_gesture_across_the_provider_boundary() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    assert_eq!(app.gestures.press_ctrl_c_exit(UnixMillis::new(0)), Press::Armed);
    app.flush_requested_frame()
        .expect("flush succeeds with an armed gesture");

    assert_eq!(
        *provider
            .last_flush_gesture_state
            .lock()
            .expect("last flush gesture state"),
        (true, false, false)
    );

    app.release_terminal();
}

fn gesture_app<'host>(
    provider: &'host Providers,
    input: &'host ScriptedTerminalInput,
    output: &'host CapturingTerminalOutput,
    title: &'host Title,
    window: &'host FixedTerminalWindow,
    tracer: &'host Tracer,
    context: &'host ContextRegistry,
) -> App<'host> {
    App::init(
        &AlwaysRawTerminalMode,
        input,
        output,
        window,
        title,
        tracer,
        providers(provider, context),
        "1.2.3",
    )
    .expect("the application initializes")
}

fn footer_requested(provider: &Providers) -> bool {
    provider
        .runtime_events
        .lock()
        .expect("runtime events")
        .iter()
        .any(|event| event == "request-footer-frame")
}

/// A hint that lapses on a timer has no input event to carry its repaint, so
/// the loop's own facts pass has to take it down and ask for the footer. The
/// press after the lapsed window then arms a fresh window instead of exiting.
#[test]
fn a_lapsed_exit_hint_comes_down_without_input_and_the_next_press_arms_again() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = gesture_app(&provider, &input, &output, &title, &window, &tracer, &context);

    feed(&mut app, b"\x03");
    assert!(app.gestures.is_ctrl_c_exit_armed());
    assert!(!app.exit_requested);
    provider.runtime_events.lock().unwrap().clear();

    // One millisecond short of the window, the hint is still live and the
    // loop pass has nothing to repaint.
    *provider.elapsed.lock().unwrap() = Duration::from_millis(2_999);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(app.gestures.is_ctrl_c_exit_armed());
    assert!(
        !footer_requested(&provider),
        "a live hint needs no repaint from the facts pass"
    );

    // On the edge of the window the hint comes down with no input at all,
    // and the footer is asked to paint without it.
    *provider.elapsed.lock().unwrap() = Duration::from_millis(3_000);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(!app.gestures.is_ctrl_c_exit_armed());
    assert!(
        footer_requested(&provider),
        "taking the hint down asks the footer to repaint"
    );
    assert!(!app.exit_requested, "expiring the hint does not exit");

    // The next press starts a fresh window instead of exiting, and the press
    // after it, inside that new window, exits.
    *provider.elapsed.lock().unwrap() = Duration::from_millis(3_500);
    feed(&mut app, b"\x03");
    assert!(app.gestures.is_ctrl_c_exit_armed());
    assert!(!app.exit_requested, "a press after the lapsed window only arms again");
    *provider.elapsed.lock().unwrap() = Duration::from_millis(6_000);
    feed(&mut app, b"\x03");
    assert!(app.exit_requested, "a confirming press inside the new window exits");

    app.release_terminal();
}

/// The cooperative loop has no poll timeout to wake it, so its pump takes the
/// same lapsed hints down as the native loop's facts pass.
#[test]
fn the_cooperative_pump_takes_a_lapsed_exit_hint_down_without_input() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = gesture_app(&provider, &input, &output, &title, &window, &tracer, &context);

    feed(&mut app, b"\x03");
    assert!(app.gestures.is_ctrl_c_exit_armed());
    provider.runtime_events.lock().unwrap().clear();

    *provider.elapsed.lock().unwrap() = Duration::from_millis(3_000);
    assert!(app.pump_cooperative().expect("one cooperative pump").is_none());
    assert!(!app.gestures.is_ctrl_c_exit_armed());
    assert!(footer_requested(&provider));

    app.release_terminal();
}

/// Both Escape hints lapse by the same rule, each at the edge of its own
/// window, even though the current native surface arms neither of them.
#[test]
fn lapsed_escape_hints_come_down_at_their_own_windows() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = gesture_app(&provider, &input, &output, &title, &window, &tracer, &context);

    app.gestures.press_escape_clear(UnixMillis::new(0));
    app.gestures.press_escape_interrupt(UnixMillis::new(0));
    assert!(app.gestures.is_escape_clear_armed());
    assert!(app.gestures.is_escape_interrupt_armed());
    provider.runtime_events.lock().unwrap().clear();

    // The clear hint is inclusive through 500 ms and the interrupt hint
    // through 1000 ms.
    *provider.elapsed.lock().unwrap() = Duration::from_millis(500);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(app.gestures.is_escape_clear_armed());
    assert!(app.gestures.is_escape_interrupt_armed());
    assert!(!footer_requested(&provider));

    *provider.elapsed.lock().unwrap() = Duration::from_millis(501);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(!app.gestures.is_escape_clear_armed());
    assert!(app.gestures.is_escape_interrupt_armed());
    assert!(footer_requested(&provider));

    provider.runtime_events.lock().unwrap().clear();
    *provider.elapsed.lock().unwrap() = Duration::from_millis(1_000);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(app.gestures.is_escape_interrupt_armed());
    assert!(!footer_requested(&provider));

    *provider.elapsed.lock().unwrap() = Duration::from_millis(1_001);
    app.loop_collect_facts().expect("loop facts collect");
    assert!(!app.gestures.is_escape_interrupt_armed());
    assert!(footer_requested(&provider));

    app.release_terminal();
}

const CTRL_P: &[u8] = b"\x10";
const CTRL_O: &[u8] = b"\x0f";
const CTRL_O_CSI_U: &[u8] = b"\x1b[111;5u";
const PAGE_UP: &[u8] = b"\x1b[5~";

fn full_transcript_provider(available: bool) -> Providers {
    let provider = Providers::default();
    provider.full_transcript.lock().unwrap().available = available;
    provider
}

fn full_transcript_effects(provider: &Providers) -> Vec<&'static str> {
    provider.full_transcript.lock().unwrap().effects.clone()
}

fn with_full_transcript_app(provider: &Providers, scenario: impl FnOnce(&mut App<'_>)) {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    scenario(&mut app);
    app.release_terminal();
}

#[test]
fn ctrl_o_opens_the_full_transcript_and_escape_closes_it_without_touching_the_draft() {
    let provider = full_transcript_provider(true);
    with_full_transcript_app(&provider, |app| {
        feed(app, b"keep this");
        feed(app, CTRL_O);
        assert!(provider.full_transcript_screen_active());
        feed(app, ESCAPE);
        assert!(!provider.full_transcript_screen_active());
        assert_eq!(app.input_text, b"keep this");
    });
    assert_eq!(full_transcript_effects(&provider), ["open", "frame", "close"]);
}

#[test]
fn the_kitty_form_of_ctrl_o_opens_and_a_second_ctrl_o_closes() {
    let provider = full_transcript_provider(true);
    with_full_transcript_app(&provider, |app| {
        feed(app, CTRL_O_CSI_U);
        assert!(provider.full_transcript_screen_active());
        feed(app, CTRL_O);
        assert!(!provider.full_transcript_screen_active());
    });
    assert_eq!(full_transcript_effects(&provider), ["open", "frame", "close"]);
}

#[test]
fn ctrl_c_closes_the_full_transcript_instead_of_reaching_the_composer() {
    let provider = full_transcript_provider(true);
    with_full_transcript_app(&provider, |app| {
        feed(app, b"keep this");
        feed(app, CTRL_O);
        feed(app, b"\x03");
        assert!(!provider.full_transcript_screen_active());
        assert_eq!(app.input_text, b"keep this");
        assert!(!app.exit_requested);
    });
    assert_eq!(full_transcript_effects(&provider), ["open", "frame", "close"]);
}

#[test]
fn keys_pressed_while_the_full_transcript_is_open_scroll_it_and_never_reach_the_draft() {
    let provider = full_transcript_provider(true);
    with_full_transcript_app(&provider, |app| {
        feed(app, CTRL_O);
        feed(app, b"typed");
        feed(app, PAGE_UP);
        feed(app, CTRL_P);
        assert!(provider.full_transcript_screen_active());
        assert!(!provider.model_menu_active());
        assert!(app.input_text.is_empty());
    });
    assert_eq!(
        full_transcript_effects(&provider),
        ["open", "frame", "page-up", "frame"]
    );
}

#[test]
fn an_active_approval_keeps_ctrl_o_from_opening_the_full_transcript() {
    let provider = full_transcript_provider(true);
    provider.full_transcript.lock().unwrap().approval = true;
    with_full_transcript_app(&provider, |app| {
        feed(app, CTRL_O);
        assert!(!provider.full_transcript_screen_active());
    });
    assert!(full_transcript_effects(&provider).is_empty());
}

#[test]
fn a_host_without_a_full_transcript_screen_leaves_ctrl_o_inert() {
    let provider = full_transcript_provider(false);
    with_full_transcript_app(&provider, |app| {
        feed(app, b"keep this");
        feed(app, CTRL_O);
        assert!(!provider.full_transcript_screen_active());
        assert_eq!(app.input_text, b"keep this");
    });
    assert!(full_transcript_effects(&provider).is_empty());
}
const ESCAPE: &[u8] = b"\x1b[27u";
const ARROW_DOWN: &[u8] = b"\x1b[B";
const ARROW_LEFT: &[u8] = b"\x1b[D";

fn feed(app: &mut App<'_>, bytes: &[u8]) {
    for byte in bytes {
        app.loop_handle_byte(*byte).expect("input routes");
    }
}

fn held_image() -> ImageAttachment {
    ImageAttachment {
        id: 1,
        path: "draft.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("draft.snapshot".to_owned()),
        snapshot_sha256: Some("hash".to_owned()),
    }
}

fn model_menu_events(provider: &Providers) -> Vec<String> {
    provider
        .runtime_events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.starts_with("model-"))
        .cloned()
        .collect()
}

fn model_menu_provider(catalog: Vec<&'static str>) -> Providers {
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    provider.model_menu.lock().unwrap().catalog = catalog;
    provider
}

fn staged_model_menu_provider(catalog: Vec<&'static str>) -> Providers {
    let provider = model_menu_provider(catalog);
    provider.model_menu.lock().unwrap().questions_per_model = 2;
    provider
}

fn model_switches(provider: &Providers) -> Vec<String> {
    model_menu_events(provider)
        .into_iter()
        .filter(|event| event.starts_with("model-switched"))
        .collect()
}

#[test]
fn the_open_usage_menu_owns_periods_models_detail_and_escape_without_touching_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(Vec::new());
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    feed(&mut app, b"keep this");
    app.open_usage_menu();
    feed(&mut app, b"\t\x1b[Z\x1b[C\x1b[D");
    feed(&mut app, b"\x1b[B\x1b[A");
    feed(&mut app, b"typed r\r");

    assert_eq!(
        provider.usage_menu.lock().unwrap().keys,
        [
            UsageKey::Period(MenuStep::Next),
            UsageKey::Period(MenuStep::Previous),
            UsageKey::Period(MenuStep::Next),
            UsageKey::Period(MenuStep::Previous),
            UsageKey::Move(MenuStep::Next),
            UsageKey::Move(MenuStep::Previous),
            UsageKey::Refresh,
            UsageKey::Detail,
        ]
    );
    assert_eq!(app.input_text, b"keep this");
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());

    feed(&mut app, ESCAPE);
    assert!(provider.usage_menu_active(), "escape leaves the detail screen first");
    feed(&mut app, ESCAPE);
    assert!(!provider.usage_menu_active());

    app.open_usage_menu();
    feed(&mut app, b"\x03");
    assert!(!provider.usage_menu_active());
    assert_eq!(app.input_text, b"keep this");
}

#[test]
fn the_open_info_panel_scrolls_and_dismisses_without_sending_or_editing_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(Vec::new());
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    let open = || provider.info_panel.lock().unwrap().active = true;

    feed(&mut app, b"keep this");
    open();
    feed(&mut app, b"\x1b[B\x1b[A");
    assert_eq!(
        provider.info_panel.lock().unwrap().scrolls,
        [MenuStep::Next, MenuStep::Previous]
    );
    assert!(provider.info_panel_active());

    feed(&mut app, ESCAPE);
    assert!(!provider.info_panel_active());

    open();
    feed(&mut app, b"\r");
    assert!(!provider.info_panel_active());
    assert_eq!(app.input_text, b"keep this");
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());

    open();
    feed(&mut app, b"!");
    assert!(!provider.info_panel_active());
    assert_eq!(app.input_text, b"keep this!");
}

#[test]
fn the_open_mcp_menu_owns_navigation_and_escape_without_touching_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(Vec::new());
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    feed(&mut app, b"keep this");
    app.open_mcp_menu().expect("the mcp menu opens");
    feed(&mut app, b"\x1b[B\x1b[A");
    feed(&mut app, b"typed\r");

    assert!(provider.mcp_menu_active());
    assert_eq!(
        provider.mcp_menu.lock().unwrap().moves,
        [MenuStep::Next, MenuStep::Previous]
    );
    assert_eq!(app.input_text, b"keep this");
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());

    feed(&mut app, ESCAPE);
    assert!(provider.mcp_menu_active(), "escape leaves the preview first");
    feed(&mut app, ESCAPE);
    assert!(!provider.mcp_menu_active());

    app.open_mcp_menu().expect("the mcp menu reopens");
    feed(&mut app, b"\x03");
    assert!(!provider.mcp_menu_active());
    assert_eq!(app.input_text, b"keep this");
}

#[test]
fn the_open_mcp_menu_cycles_sections_previews_and_inserts_the_exact_preview() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(Vec::new());
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    feed(&mut app, b"keep ");
    app.open_mcp_menu().expect("the mcp menu opens");
    feed(&mut app, b"\t\x1b[D\x1b[C");
    assert_eq!(
        provider.mcp_menu.lock().unwrap().cycles,
        [MenuStep::Next, MenuStep::Previous, MenuStep::Next]
    );

    feed(&mut app, b"\r");
    feed(&mut app, ESCAPE);
    assert!(provider.mcp_menu_active(), "escape leaves the preview first");
    assert!(provider.mcp_menu.lock().unwrap().preview.is_none());

    feed(&mut app, b"\ri");
    assert!(!provider.mcp_menu_active(), "inserting closes the menu");
    assert_eq!(app.input_text, b"keep {\"type\":\"object\"}\n  second line\x1b[31m");
}

#[test]
fn keys_typed_into_the_open_model_menu_filter_it_and_never_reach_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    feed(&mut app, b"keep this");
    feed(&mut app, CTRL_P);
    feed(&mut app, b"/image");
    assert_eq!(provider.model_menu_query(), "/image");
    feed(&mut app, b"\x7f\x7f");
    assert_eq!(provider.model_menu_query(), "/ima");
    feed(&mut app, b"\x15");
    assert_eq!(provider.model_menu_query(), "");
    feed(&mut app, b"\x1b[200~gpt\x1b[201~");
    assert_eq!(provider.model_menu_query(), "gpt");

    assert!(provider.model_menu_active());
    assert_eq!(app.input_text, b"keep this");
    assert!(app.pending_images.is_empty());
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

fn pasting_an_image_path(promoted: PastedImages, keeping: &[u8]) -> (Providers, Vec<u8>, usize) {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    *provider.pasted_images.lock().unwrap() = Some(promoted);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, keeping);
    feed(&mut app, b"\x1b[200~/tmp/draft.png\x1b[201~");
    app.loop_settle_input_delivery_epoch().expect("the paste settles");
    let text = app.input_text.clone();
    let held = app.pending_images.len();
    drop(app);
    (provider, text, held)
}

#[test]
fn a_paste_keeps_its_text_and_never_runs_an_enter_that_arrived_right_behind_it() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"prior");

    feed(&mut app, b"\x1b[200~new\x1b[201~\r");
    app.loop_settle_input_delivery_epoch().expect("the paste settles");

    assert_eq!(app.input_text, b"priornew");
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
    let notices: Vec<String> = provider
        .runtime_events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.starts_with("notice-write:"))
        .cloned()
        .collect();
    assert_eq!(
        notices,
        ["notice-write:input:Input that arrived right after the paste was ignored.:true"]
    );
}

#[test]
fn a_pasted_image_path_becomes_a_placeholder_and_a_pending_image() {
    let promoted = PastedImages {
        text: "[Image #1]".to_owned(),
        images: vec![held_image()],
    };

    let (provider, text, held) = pasting_an_image_path(promoted, b"look ");

    assert_eq!(text, b"look [Image #1]");
    assert_eq!(held, 1);
    assert!(provider.discarded_snapshots.lock().unwrap().is_empty());
}

#[test]
fn a_paste_that_would_overflow_the_composer_changes_nothing_and_drops_its_copies() {
    let promoted = PastedImages {
        text: "x".repeat(App::INPUT_LIMITS.composer_bytes() + 1),
        images: vec![held_image()],
    };

    let (provider, text, held) = pasting_an_image_path(promoted, b"keep this");

    assert_eq!(text, b"keep this");
    assert_eq!(held, 0);
    assert_eq!(*provider.discarded_snapshots.lock().unwrap(), ["draft.snapshot"]);
}

#[test]
fn an_image_paste_while_the_model_menu_is_open_stays_text_in_the_menu() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\x16");
    feed(&mut app, b"\x1b[200~/tmp/pasted.png\x1b[201~");

    assert!(provider.model_menu_active());
    assert_eq!(provider.model_menu_query(), "/tmp/pasted.png");
    assert_eq!(app.pending_images, [held_image()]);

    feed(&mut app, ESCAPE);

    assert!(!provider.model_menu_active());
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn choosing_a_model_switches_it_once_and_hands_the_draft_back_whole() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, ARROW_DOWN);
    feed(&mut app, b"\r");

    assert!(!provider.model_menu_active());
    assert_eq!(model_menu_events(&provider), ["model-switched:beta"]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);

    feed(&mut app, b"\r");
    assert_eq!(
        provider.submitted_prompts.lock().unwrap().as_slice(),
        ["keep this"],
        "the draft goes out once, after the menu is gone"
    );
}

#[test]
fn escape_and_a_second_ctrl_p_leave_without_choosing_a_model() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    for leave in [ESCAPE, CTRL_P, b"\x03".as_slice()] {
        feed(&mut app, CTRL_P);
        feed(&mut app, b"be");
        feed(&mut app, ARROW_DOWN);
        feed(&mut app, leave);
        assert!(!provider.model_menu_active());
    }

    assert!(
        !model_menu_events(&provider)
            .iter()
            .any(|event| event.starts_with("model-switched")),
        "leaving the menu chooses nothing"
    );
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn a_model_with_effort_and_speed_applies_only_after_both_are_answered() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = staged_model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, ARROW_DOWN);
    feed(&mut app, b"\r");
    assert!(provider.model_menu_active());
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Effort);
    feed(&mut app, ARROW_DOWN);
    feed(&mut app, b"\r");
    assert!(provider.model_menu_active());
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Fast);
    assert!(model_switches(&provider).is_empty(), "nothing applies mid-way");
    assert_eq!(app.input_text, b"keep this");

    feed(&mut app, b"\r");

    assert!(!provider.model_menu_active());
    assert_eq!(model_switches(&provider), ["model-switched:beta:1,0"]);
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn leaving_part_way_through_the_effort_or_speed_question_applies_nothing() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = staged_model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    for leave in [ESCAPE, CTRL_P, b"\x03".as_slice(), b"\x15".as_slice()] {
        for answered in 1..=2 {
            feed(&mut app, CTRL_P);
            for _ in 0..answered {
                feed(&mut app, b"\r");
            }
            assert_ne!(provider.model_menu_stage(), ModelPickerStage::Model);
            feed(&mut app, leave);
            assert!(!provider.model_menu_active());
            assert_eq!(provider.model_menu_stage(), ModelPickerStage::Model);
        }
    }

    assert!(model_switches(&provider).is_empty(), "leaving chooses nothing");
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn backspace_on_an_empty_question_and_left_arrow_step_back_a_question() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = staged_model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\r\r");
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Fast);

    feed(&mut app, b"n\x7f");
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Fast);
    feed(&mut app, b"\x7f");
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Effort);
    feed(&mut app, ARROW_LEFT);
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Model);
    assert!(provider.model_menu_active());

    assert!(model_switches(&provider).is_empty());
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
}

#[test]
fn keys_typed_into_a_model_question_filter_it_and_never_reach_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = staged_model_menu_provider(vec!["alpha", "beta"]);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\r");
    feed(&mut app, b"high");

    assert_eq!(provider.model_menu_query(), "high");
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Effort);
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn a_failure_after_the_last_question_applies_nothing_says_why_and_keeps_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = staged_model_menu_provider(vec!["alpha"]);
    provider.model_menu.lock().unwrap().switch_failure = Some("settings are read-only");
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\r\r");
    assert!(provider.model_menu_active());
    feed(&mut app, b"\r");

    assert!(!provider.model_menu_active());
    assert_eq!(provider.model_menu_stage(), ModelPickerStage::Model);
    assert!(model_switches(&provider).is_empty());
    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "notice-write:model:settings are read-only:true")
    );
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn enter_before_the_catalog_offers_a_row_keeps_the_menu_open() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(Vec::new());
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\r");

    assert!(provider.model_menu_active());
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
    assert_eq!(app.input_text, b"keep this");
}

#[test]
fn a_model_switch_that_fails_closes_the_menu_says_why_and_keeps_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = model_menu_provider(vec!["alpha"]);
    provider.model_menu.lock().unwrap().switch_failure = Some("settings are read-only");
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"keep this");
    app.pending_images.push(held_image());

    feed(&mut app, CTRL_P);
    feed(&mut app, b"\r");

    assert!(!provider.model_menu_active());
    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "notice-write:model:settings are read-only:true")
    );
    assert_eq!(app.input_text, b"keep this");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
}

#[test]
fn enter_routes_text_and_slash_through_the_submission_transaction() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    provider.credentials_ready.store(true, Ordering::SeqCst);
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    provider.runtime_events.lock().unwrap().clear();

    for byte in b"hello\r" {
        app.loop_handle_byte(*byte).expect("prompt input routes");
    }
    assert_eq!(provider.submitted_prompts.lock().unwrap().as_slice(), ["hello"]);
    assert!(app.input_text.is_empty());
    assert_eq!(app.prompt_history().entry_text(0), Some("hello"));

    for byte in b"/help\r" {
        app.loop_handle_byte(*byte).expect("slash input routes");
    }
    assert_eq!(
        provider.submitted_prompts.lock().unwrap().as_slice(),
        ["hello"],
        "slash commands never enter prompt admission"
    );
    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "command:/help")
    );

    provider.reject_submission.store(true, Ordering::SeqCst);
    app.pending_images.push(held_image());
    for byte in b"keep me\r" {
        app.loop_handle_byte(*byte).expect("rejection is an outcome");
    }
    assert_eq!(app.input_text, b"keep me");
    assert_eq!(app.pending_images, [held_image()]);

    provider.reject_submission.store(false, Ordering::SeqCst);
    app.loop_handle_byte(b'\r').expect("the retry is accepted");
    assert!(app.input_text.is_empty());
    assert!(app.pending_images.is_empty());
    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "submit-runtime:keep me:images=1")
    );
}

#[test]
fn a_slash_command_behind_an_image_runs_and_keeps_the_image_in_the_draft() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"[Image #1] /help");
    app.pending_images.push(held_image());

    feed(&mut app, b"\r");

    assert!(
        provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "command:/help")
    );
    assert!(provider.submitted_prompts.lock().unwrap().is_empty());
    assert_eq!(app.input_text, b"[Image #1] ");
    assert_eq!(app.pending_images, [held_image()]);
}

#[test]
fn a_placeholder_for_an_image_that_is_not_held_does_not_turn_a_prompt_into_a_command() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    feed(&mut app, b"[Image #2] /help");
    app.pending_images.push(held_image());

    feed(&mut app, b"\r");

    assert!(
        !provider
            .runtime_events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "command:/help")
    );
}

#[test]
fn a_command_attachment_is_painted_by_the_fallback_composer() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    *provider.command_attachment.lock().unwrap() = CommandAttachment {
        composer_text: "[Image #1]".to_owned(),
        images: vec![held_image()],
    };
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    feed(&mut app, b"/image picture.png\r");

    assert_eq!(app.input_text, b"[Image #1]");
    assert_eq!(app.pending_images, [held_image()]);
    assert!(String::from_utf8_lossy(&output.written()).contains("[Image #1]"));
}

#[test]
fn hosted_profiles_load_no_mcp_runtime() {
    assert_eq!(load_no_mcp_runtime(), None);
}

#[test]
fn cooperative_input_expires_a_lone_escape_without_new_bytes() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).unwrap());
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .unwrap();
    provider.model_menu.lock().unwrap().active = true;
    app.loop_handle_byte(0x1b).unwrap();
    assert!(provider.model_menu.lock().unwrap().active);
    *provider.elapsed.lock().unwrap() = INPUT_ESCAPE_TIMEOUT + Duration::from_millis(1);

    assert!(app.pump_cooperative().unwrap().is_none());

    assert!(!provider.model_menu.lock().unwrap().active);
}

#[test]
fn native_clear_probe_retains_and_replays_input_after_timeout() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.loop_handle_byte(b'x').expect("the probe begins");
    assert!(app.terminal_input_runtime.native_clear_probe.active());
    *provider.elapsed.lock().expect("elapsed time") = Duration::from_millis(101);
    app.loop_collect_facts().expect("the probe times out");

    assert!(!app.terminal_input_runtime.native_clear_probe.active());
    assert_eq!(app.input_text, b"x");
    let query = trogonai_harness_tui::cursor_probe::query_bytes(Protocol::AnsiTagged).as_bytes();
    assert!(
        output
            .written()
            .windows(query.len())
            .any(|candidate| candidate == query)
    );
    assert!(output.written().ends_with(b"x"));
}

#[test]
fn native_clear_probe_timeout_holding_an_escape_prefix_clears_deferred_input() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.loop_handle_byte(b'x').expect("the probe begins");
    assert!(app.terminal_input_runtime.native_clear_probe.active());
    app.loop_handle_byte(0x1b).expect("the escape prefix is held");
    assert!(app.terminal_input_runtime.terminal_cursor_probe.has_pending_input());
    assert!(!app.terminal_input_runtime.terminal_cursor_probe.can_begin());
    *provider.elapsed.lock().expect("elapsed time") = Duration::from_millis(101);
    app.loop_collect_facts().expect("the probe times out");

    assert!(!app.terminal_input_runtime.native_clear_probe.active());
    assert_eq!(app.input_text, b"x");
    assert!(
        !app.terminal_input_runtime.terminal_cursor_probe.has_pending_input(),
        "the timed-out probe must not keep a deferred dispatch in flight"
    );
    assert!(
        app.terminal_input_runtime.has_pending_terminal_action(),
        "the held escape byte must reach the terminal action decoder"
    );

    *provider.elapsed.lock().expect("elapsed time") = Duration::from_millis(202);
    app.loop_collect_facts().expect("the late-response window expires");

    assert!(
        app.terminal_input_runtime.terminal_cursor_probe.can_begin(),
        "the next probe must be allowed once the late-response window closes"
    );
    assert!(!app.terminal_input_runtime.terminal_cursor_probe.intercepts_input());
}

#[test]
fn native_clear_probe_timeout_overflowing_retained_input_clears_deferred_input() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.loop_handle_byte(b'x').expect("the probe begins");
    let mut retained = Vec::from(b"x");
    while app.terminal_input_runtime.native_clear_probe.can_retain_bytes(1) {
        app.loop_handle_byte(b'a')
            .expect("input is retained while the probe waits");
        retained.push(b'a');
        assert!(retained.len() < 8_192, "the retained buffer is bounded");
    }
    app.loop_handle_byte(0x1b).expect("the escape prefix is held");
    app.loop_handle_byte(b'[').expect("the escape prefix is held");
    assert!(app.terminal_input_runtime.terminal_cursor_probe.has_pending_input());
    *provider.elapsed.lock().expect("elapsed time") = Duration::from_millis(101);
    app.loop_collect_facts().expect("the probe times out");

    assert!(!app.terminal_input_runtime.native_clear_probe.active());
    assert_eq!(app.input_text, retained);
    assert!(
        !app.terminal_input_runtime.terminal_cursor_probe.has_pending_input(),
        "the overflow replay must not keep a deferred dispatch in flight"
    );
    assert!(
        app.terminal_input_runtime.has_pending_terminal_action(),
        "the held escape prefix must reach the terminal action decoder"
    );

    *provider.elapsed.lock().expect("elapsed time") = Duration::from_millis(202);
    app.loop_collect_facts().expect("the late-response window expires");

    assert!(
        app.terminal_input_runtime.terminal_cursor_probe.can_begin(),
        "the next probe must be allowed once the late-response window closes"
    );
}

#[test]
fn native_clear_cpr_handoff_keeps_the_draft_and_queued_recovery() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    app.input_text.extend_from_slice(b"held draft");
    app.pending_images.push(trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "draft.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("draft.snapshot".to_owned()),
        snapshot_sha256: Some("hash".to_owned()),
    });
    app.append_history_turn(HistoryTurn::Assistant(Box::new(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::execution::UserTurn::new("canonical history"),
            "answer",
        ),
    )))
    .expect("canonical session history is recorded");
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(7).expect("a nonzero turn"),
        user: trogonai_harness_types::execution::UserTurn::new("recover me"),
        assistant_source: DurableBytes::default(),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("model").expect("a model")),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("a nonzero attempt budget")),
    };
    assert!(
        futures_executor::block_on(app.queue_recovery_checkpoint(&checkpoint)).expect("the recovery checkpoint queues")
    );

    app.loop_handle_byte(b'x').expect("the native-clear probe begins");
    assert!(app.terminal_input_runtime.native_clear_probe.active());
    for byte in b"\x1b[1;1R\x1b[1;2R" {
        app.loop_handle_byte(*byte).expect("the CPR response settles the probe");
    }

    assert!(!app.terminal_input_runtime.native_clear_probe.active());
    assert_eq!(app.input_text, b"held draftx");
    assert_eq!(app.pending_images.len(), 1);
    let events = provider.runtime_events.lock().expect("runtime events");
    assert!(events.iter().any(|event| event == "native-clear-reset"));
    assert!(events.iter().any(|event| event == "history-turn"));
    assert!(
        events
            .iter()
            .any(|event| event == "snapshot:recover me:skills=0:review=false:recovery=true")
    );
    let query = trogonai_harness_tui::cursor_probe::query_bytes(Protocol::AnsiTagged).as_bytes();
    assert!(
        output
            .written()
            .windows(query.len())
            .any(|candidate| candidate == query)
    );
}

#[test]
fn theme_monitor_forwards_keyboard_bytes_to_trogonai_input() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.terminal_input_runtime.terminal_theme_monitor.start();
    app.loop_handle_byte(b'a').expect("ordinary input is forwarded");

    assert_eq!(app.input_text, b"a");
}

#[test]
fn wasm_terminal_path_constructs_runs_and_releases_the_app() {
    let input = ScriptedTerminalInput::closing(b"/quit\r");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));

    run_wasm_terminal(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
        &AppliedInteractiveLaunch::default(),
    )
    .expect("the hosted terminal runs");

    assert_eq!(title.clears.load(Ordering::SeqCst), 1);
    assert_eq!(
        provider.configured.load(Ordering::SeqCst),
        1,
        "the notification hooks are installed once, as on the native path"
    );
    assert_eq!(
        *provider.played.lock().expect("played notifications"),
        vec![Cue::Bloom],
        "the launch greets the person the way the native launch does"
    );
}

#[test]
fn durable_prompt_history_is_owned_and_recalled_by_the_hosted_composer() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.install_prompt_history(&["older", "newer"]);
    app.input_text.extend_from_slice(b"unsent draft");

    app.navigate_prompt_history(HistoryDirection::Older)
        .expect("the newest prompt is recalled");
    assert_eq!(app.input_text, b"newer");
    assert_eq!(app.prompt_history().active_index(), Some(1));

    app.navigate_prompt_history(HistoryDirection::Newer)
        .expect("the draft is restored");
    assert_eq!(app.input_text, b"unsent draft");
    assert_eq!(app.prompt_history().active_index(), None);
}

#[test]
fn terminals_that_cannot_fit_the_footer_are_rejected_before_raw_mode() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(FOOTER_ROWS, 80).expect("a valid size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));

    assert!(matches!(
        App::init(
            &AlwaysRawTerminalMode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            providers(&provider, &context),
            "1.2.3",
        ),
        Err(AppError::TerminalTooSmallError)
    ));
    assert!(output.written().is_empty());
}

#[test]
fn application_constants_match_the_target_and_shared_input_contracts() {
    let expected_profile = if cfg!(target_arch = "wasm32") {
        RuntimeProfile::WASM
    } else {
        RuntimeProfile::NATIVE
    };

    assert_eq!(App::HOST_PROFILE, expected_profile);
    assert_eq!(App::INPUT_LIMITS, InputLimits::DEFAULT);
    assert_eq!(App::BUILD_REVISION, trogonai_harness_upgrade::BUILD_REVISION);
    assert_eq!(App::BUILD_UPDATE_CHANNEL, compiled_update_channel());
}

#[test]
fn wasm_skill_roots_exclude_native_discovery_sources() {
    assert!(WASM_SKILL_ROOT_POLICY.workspace_roots.is_empty());
    assert!(WASM_SKILL_ROOT_POLICY.managed_root_source.is_none());
    assert!(WASM_SKILL_ROOT_POLICY.global_roots.is_empty());
}

#[test]
fn interactive_startup_has_no_synthetic_resize_pending() {
    assert!(!RESIZE_INTERLOCK.resize_pending());
}

#[test]
fn application_accessors_return_the_shipped_prompt_and_commands() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers {
        initial_permission_mode: PermissionMode::Ask,
        ..Providers::default()
    };
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    assert_eq!(
        app.prompt_policy().shared().system_prompt(),
        builtin_prompt::gateway_system_prompt()
    );
    assert_eq!(app.slash_registry(), SLASH_REGISTRY);
    assert!(app.devbox_provider().is_some());
    assert!(Arc::ptr_eq(
        app.context_registry().default_provider(),
        context.default_provider()
    ));
    assert!(app.workspace_host_info().is_none());
    assert!(app.workspace_executor().is_some());
    assert!(std::ptr::eq(app.mcp_command_provider(), &provider));
    assert!(std::ptr::eq(app.skills_command_provider(), &provider));
    assert!(std::ptr::eq(app.url_opener(), &provider));
    assert!(std::ptr::eq(app.credits_provider(), &provider));
    assert!(std::ptr::eq(app.agent_stream_provider(), &provider));
    assert_eq!(app.secret_store().backend_label(), "none");
    assert_eq!(
        futures_executor::block_on(app.clipboard().copy("ignored")),
        Err(ClipboardError::Unsupported)
    );
    assert!(std::ptr::eq(app.terminal_title(), &title));
    assert_eq!(app.permission_mode(), PermissionMode::Ask);
}

#[test]
fn application_runtime_forwarders_preserve_arguments_and_state() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 72).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    app.persist_accepted_model(&ModelId::new("model").expect("model id"))
        .expect("model persists");
    app.persist_accepted_permission_mode(PermissionMode::Auto)
        .expect("mode persists");
    app.rebind_after_init();
    app.start_auto_upgrade("1.2.3");
    futures_executor::block_on(app.apply_ready_upgrade_shortcut()).expect("upgrade shortcut");
    futures_executor::block_on(app.prepare_resume_handoff_for_upgrade()).expect("handoff prepares");
    app.request_resume_handoff_for_upgrade();
    futures_executor::block_on(app.run_external_interactive(&["login".to_owned(), "--browser".to_owned()]))
        .expect("external command runs");
    futures_executor::block_on(app.suspend_to_job_control()).expect("suspends");
    assert!(!futures_executor::block_on(app.ensure_prompt_credential()).expect("credential decision"));
    futures_executor::block_on(app.open_setup_hub()).expect("setup opens");
    futures_executor::block_on(app.run_login_command()).expect("login runs");
    futures_executor::block_on(app.run_logout_command()).expect("logout runs");
    futures_executor::block_on(app.apply_auth_picker_choice(AuthChoice::Source(CredentialSource::StoredKey)))
        .expect("choice applies");
    assert!(
        futures_executor::block_on(app.select_credential_source(CredentialSource::AiGatewayApiKey))
            .expect("source selection")
    );
    futures_executor::block_on(app.cooperative_transport_pulse()).expect("transport pulses");
    futures_executor::block_on(app.process_next_cooperative_prompt()).expect("prompt processes");
    futures_executor::block_on(app.handle_command("/status")).expect("command routes");
    let mut captured = ImageAttachment {
        id: 8,
        path: "/tmp/captured.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    futures_executor::block_on(app.capture_image_attachment(&mut captured)).expect("image captures");

    app.configure_notifications().expect("notification handlers configure");
    app.set_notification_preferences(true, true, true);
    assert_eq!(
        app.notification_preferences(),
        Preferences {
            turn_end: true,
            attention_required: true,
            max: true,
        }
    );
    assert!(app.sound_max_enabled());

    app.queue_notification(Notification::new(
        trogonai_harness_background::notification::Kind::TurnEnd,
    ));
    app.notification_presentation_finished();
    app.flush_notifications();
    app.play_startup_sound();
    app.play_cancel_sound();
    app.play_interaction_sound();
    app.play_input_cleared_sound();
    app.play_slash_menu_sound();
    futures_executor::block_on(app.dispatch_attention_required(TurnId::new(9), AttentionKind::Question));

    assert_eq!(provider.configured.load(Ordering::SeqCst), 1);
    assert_eq!(provider.presented.load(Ordering::SeqCst), 1);
    assert_eq!(
        *provider.played.lock().expect("played notifications"),
        vec![
            Cue::Success,
            Cue::Bloom,
            Cue::Press,
            Cue::Click,
            Cue::Release,
            Cue::Toggle,
        ]
    );
    app.pending_images.push(ImageAttachment {
        id: 1,
        path: "/tmp/source.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/tmp/snapshot.png".to_owned()),
        snapshot_sha256: Some("digest".to_owned()),
    });
    assert_eq!(app.peek_next_image_id(), Some(1));
    assert_eq!(app.next_image_id(), Some(1));
    assert_eq!(app.peek_next_image_id(), Some(2));
    app.clear_pending_images();
    assert!(app.pending_images.is_empty());
    assert_eq!(
        *provider.discarded_snapshots.lock().expect("discarded snapshots"),
        vec!["/tmp/snapshot.png"]
    );

    app.pending_images.push(ImageAttachment {
        id: 2,
        path: "/tmp/source-two.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/tmp/transferred.png".to_owned()),
        snapshot_sha256: Some("digest".to_owned()),
    });
    app.release_pending_images();
    assert_eq!(
        *provider.discarded_snapshots.lock().expect("discarded snapshots"),
        vec!["/tmp/snapshot.png"]
    );

    app.request_upgrade_relaunch("/tmp/trogonai-next");
    assert_eq!(
        app.take_upgrade_relaunch_request()
            .expect("a relaunch request")
            .executable_path(),
        std::path::Path::new("/tmp/trogonai-next")
    );
    assert!(app.take_upgrade_relaunch_request().is_none());

    assert_eq!(app.resume_handoff_columns(), 72);
    assert!(App::format_resume_handoff("session-9", 72).contains("session-9"));

    *provider.shutdown_handoff.lock().expect("shutdown handoff") =
        ResumeHandoff::from_state(ResumeHandoffState::Ready {
            session_id: SessionId::new("session-9").expect("session id"),
        });
    let handoff = app
        .deinit_with_resume_handoff()
        .expect("validated handoff survives teardown");
    assert_eq!(handoff.session_id().as_str(), "session-9");
    assert_eq!(title.clears.load(Ordering::SeqCst), 1);

    let events = provider.runtime_events.lock().expect("runtime events").clone();
    assert_eq!(
        events.as_slice(),
        [
            "restore-host-config",
            "persist-model:model",
            "persist-mode:auto",
            "rebind",
            "start-upgrade:1.2.3",
            "apply-upgrade",
            "prepare-handoff",
            "request-handoff",
            "flush-frame",
            "persist-resume-view",
            "external:login --browser",
            "flush-frame",
            "persist-resume-view",
            "suspend",
            "flush-frame",
            "persist-resume-view",
            "ensure-credential",
            "setup",
            "login",
            "logout",
            "auth-choice:Source(StoredKey)",
            "credential-source:ai_gateway_api_key",
            "transport-pulse",
            "flush-frame",
            "persist-resume-view",
            "cooperative-prompt",
            "flush-frame",
            "persist-resume-view",
            "command:/status",
            "capture-image:8",
            "shutdown:true",
        ]
    );
}

#[test]
fn a_refused_selected_session_resume_reaches_the_caller_as_a_typed_error() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    provider.refuse_selected_resume.store(true, Ordering::Release);

    let refused = futures_executor::block_on(app.resume_selected_session()).expect_err("the resume is refused");

    assert!(
        matches!(&refused, AppError::Resume(SessionResumeError::Failed(message)) if message == "the session log is newer"),
        "{refused:?}"
    );
}

#[test]
fn only_no_saved_sessions_is_an_ordinary_resume_outcome() {
    let nothing = SessionResumeError::from(trogonai_harness_session::resume::WritableResumeError::NoSavedSessions);
    assert!(nothing.is_nothing_saved(), "{nothing:?}");
    assert!(!nothing.to_string().is_empty());
    let refused = SessionResumeError::from("lock held elsewhere".to_owned());
    assert!(!refused.is_nothing_saved());
    assert_eq!(refused.to_string(), "lock held elsewhere");
}

#[test]
fn prompt_cards_stream_and_session_forwarders_preserve_order_and_payloads() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    let skill = SkillBinding::new(SkillName::new("review").expect("a valid skill"), "/tmp/review");
    let skill_span = SkillDisplaySpan::new(Span::new(0, 7).expect("a valid span"), skill.clone());
    let review = QueueReviewDraft {
        input: "@review raw".to_owned(),
        skill_display_spans: vec![skill_span.clone()],
        ..QueueReviewDraft::default()
    };
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(7).expect("a nonzero turn"),
        user: UserTurn::new("recover me"),
        assistant_source: DurableBytes::default(),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("model").expect("a model")),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("a nonzero attempt budget")),
    };

    assert!(futures_executor::block_on(app.enqueue_prompt("plain")).expect("plain queues"));
    assert!(
        futures_executor::block_on(
            app.enqueue_prompt_with_skill_bindings("skilled", std::slice::from_ref(&skill_span))
        )
        .expect("skilled prompt queues")
    );
    assert!(
        futures_executor::block_on(app.enqueue_prompt_with_review_draft(
            "reviewed",
            std::slice::from_ref(&skill_span),
            &review,
        ))
        .expect("review prompt queues")
    );
    assert!(
        futures_executor::block_on(app.snapshot_and_queue_prompt_with_skill_bindings(
            "snapshot",
            std::slice::from_ref(&skill_span),
            Some(&review),
        ))
        .expect("snapshot queues")
    );
    assert!(!futures_executor::block_on(app.enqueue_prompt("reject")).expect("queue refusal"));

    let user = UserTurn::new("shown");
    app.write_user_prompt_card(&user).expect("default card");
    app.write_user_prompt_card_with_skill_bindings(
        &user,
        std::slice::from_ref(&skill),
        std::slice::from_ref(&skill_span),
    )
    .expect("skill card");
    app.write_user_prompt_card_with_spacing(&user, false)
        .expect("explicitly spaced card");
    app.stop_stream();

    futures_executor::block_on(app.clear_session()).expect("session clears");
    futures_executor::block_on(app.new_session()).expect("new session starts");
    futures_executor::block_on(app.reset_session()).expect("session resets");
    futures_executor::block_on(app.prepare_live_session_resume(&SessionLogOptions::default()))
        .expect("resume prepares");
    futures_executor::block_on(app.finish_live_session_resume()).expect("resume finishes");
    app.start_resumed_session_warmup();
    assert!(futures_executor::block_on(app.resume_selected_session()).expect("selected session resumes"));
    assert!(futures_executor::block_on(app.load_more_session_picker()).expect("picker page loads"));
    let projection = app.begin_resume_projection().expect("projection begins");
    app.install_resume_projection(projection).expect("projection installs");

    let call = ToolCall::local(
        ToolCallId::new("call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        "{}".to_owned(),
    );
    assert_eq!(app.historical_tool_activity_kind(&call), ToolActivityKind::Read);
    app.commit_startup_resume_replay_anchor().expect("anchor frame flushes");
    app.persist_resume_view_after_frame();
    app.flush_direct_terminal_shutdown_outcome()
        .expect("shutdown frame flushes");
    assert!(futures_executor::block_on(app.queue_recovery_checkpoint(&checkpoint)).expect("checkpoint queues"));

    let events = provider.runtime_events.lock().expect("runtime events").clone();
    assert_eq!(
        events.as_slice(),
        [
            "restore-host-config",
            "snapshot:plain:skills=0:review=false:recovery=false",
            "sync-worker",
            "snapshot:skilled:skills=1:review=false:recovery=false",
            "sync-worker",
            "snapshot:reviewed:skills=1:review=true:recovery=false",
            "sync-worker",
            "snapshot:snapshot:skills=1:review=true:recovery=false",
            "snapshot:reject:skills=0:review=false:recovery=false",
            "card:shown:prior=true:skills=0",
            "card:shown:prior=true:skills=1",
            "card:shown:prior=false:skills=0",
            "stop-stream",
            "clear-session",
            "new-session",
            "reset-session",
            "prepare-resume",
            "finish-resume",
            "start-reconciliation",
            "resume-selected",
            "load-more-sessions",
            "begin-projection",
            "install-projection",
            "historical-kind:read_file",
            "flush-frame",
            "persist-resume-view",
            "persist-resume-view",
            "flush-frame",
            "persist-resume-view",
            "snapshot:recover me:skills=0:review=false:recovery=true",
            "sync-worker",
        ]
    );
}

#[test]
fn mcp_skill_and_subagent_composition_preserves_projections_and_arguments() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    let policy = PermissionPolicySnapshot { generation: 23 };
    let runtime = McpRuntimeToken { generation: 11 };
    let admission = SubagentAdmission {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
    };

    app.install_initial_mcp_runtime(Some(runtime));
    assert_eq!(app.acquire_mcp_runtime(), Some(runtime));
    assert_eq!(
        app.snapshot_mcp_model_catalog(policy, true)
            .expect("catalog snapshots")
            .tool_names,
        ["mcp.echo"]
    );
    assert_eq!(
        futures_executor::block_on(app.wait_for_required_mcp())
            .expect("required servers settle")
            .as_deref(),
        Some("ready")
    );
    futures_executor::block_on(app.begin_mcp_reload()).expect("reload starts");
    assert_eq!(
        app.take_mcp_reload_completion().expect("reload completion reads"),
        Some(McpReloadCompletion::Published(Some(12)))
    );
    app.start_mcp_discovery();

    assert_eq!(app.tool_registry(), ToolSetSelection::Full);
    assert_eq!(app.tool_advertisement_set(), ToolSetSelection::Full);
    assert!(app.has_mcp_tool("mcp.echo", McpAccess::Scoped));
    assert_eq!(
        app.validate_mcp_tool("mcp.echo", r#"{"value":1}"#, McpAccess::Scoped)
            .expect("call validates")
            .arguments_json,
        r#"{"value":1}"#
    );
    assert_eq!(
        futures_executor::block_on(app.call_mcp_tool("mcp.echo", r#"{"value":1}"#, 4096, McpAccess::Scoped,))
            .expect("tool calls")
            .expect("tool exists")
            .content,
        "called"
    );
    assert_eq!(
        app.search_mcp_tools("echo", 3, policy, McpAccess::Scoped)
            .expect("tools search")
            .tool_names,
        ["mcp.echo"]
    );
    assert_eq!(
        app.mcp_tool_schema_json("mcp.echo", policy, McpAccess::Scoped)
            .expect("schema reads")
            .expect("schema exists")
            .schema_json,
        "{}"
    );
    assert_eq!(
        app.list_mcp_servers_and_tools().expect("health renders"),
        "server: mcp.echo"
    );
    assert_eq!(app.summarize_mcp_servers().expect("summary renders"), "1 ready");
    assert_eq!(app.snapshot_mcp_tool_names().expect("names snapshot"), ["mcp.echo"]);
    assert_eq!(
        app.snapshot_mcp_access_view("owner", "parent", policy, true)
            .expect("access snapshots")
            .expect("view exists")
            .tool_names,
        ["mcp.echo"]
    );
    let known = McpToolBinding {
        runtime_generation: 3,
        connection_generation: 2,
        catalog_generation: 1,
        auth_generation: 0,
        authority_id: 9,
        definition_digest: trogonai_harness_types::ContentHash::from_bytes([7; 32]),
    };
    assert_eq!(
        app.snapshot_mcp_definition("mcp.echo", known)
            .expect("definition snapshot"),
        DefinitionSnapshot::Current
    );

    let gateway = app
        .snapshot_gateway_tool_projection(PermissionMode::Auto)
        .expect("gateway projection");
    assert_eq!(gateway.tool_names, ["read_file", "mcp.echo"]);
    assert_eq!(gateway.guidance, "guidance");
    assert_eq!(
        app.snapshot_subagent_gateway_tool_projection(PermissionMode::Ask, policy)
            .expect("child gateway projection")
            .tool_names,
        ["read_file", "mcp.echo"]
    );
    assert_eq!(
        app.subagent_tool_context_for_admission(&admission),
        SubagentToolContext {
            permission_generation: 44,
        }
    );
    assert_eq!(
        futures_executor::block_on(app.run_subagent_child(&admission, "work")).expect("child runs"),
        SubagentRunOutcome::Completed
    );
    app.reload_skills().expect("skills reload");
    app.allow_tool_for_session("edit", "/workspace/file")
        .expect("session grant applies");
    assert_eq!(
        app.permission_reviewer_provider(),
        Some(PermissionReviewerProvider::Gateway)
    );

    assert_eq!(
        provider.runtime_events.lock().expect("runtime events").as_slice(),
        [
            "restore-host-config",
            "mcp-install",
            "mcp-acquire",
            "mcp-catalog:23:true",
            "mcp-wait",
            "mcp-reload",
            "mcp-take-reload",
            "mcp-discovery",
            "mcp-has:mcp.echo:Scoped",
            "mcp-validate:mcp.echo:Scoped",
            "mcp-call:mcp.echo:{\"value\":1}:4096:Scoped",
            "mcp-search:echo:3:23:Scoped",
            "mcp-schema:mcp.echo:23:Scoped",
            "mcp-health",
            "mcp-summary",
            "mcp-names",
            "mcp-access:owner:parent:23:true",
            "mcp-definition:mcp.echo:McpToolBinding { runtime_generation: 3, connection_generation: 2, catalog_generation: 1, auth_generation: 0, authority_id: 9, definition_digest: ContentHash(0707070707070707070707070707070707070707070707070707070707070707) }",
            "gateway-tools:Full:auto:0",
            "gateway-tools:Full:ask:23",
            "subagent-context:owner:parent",
            "subagent-run:owner:parent:work",
            "reload-skills",
            "allow-tool:edit:/workspace/file",
            "permission-reviewer",
        ]
    );
}

#[test]
fn permission_subagent_and_model_forwards_preserve_arguments_and_results() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");
    let call = ToolCall::local(
        ToolCallId::new("call").expect("call id"),
        ToolName::new("write_file").expect("tool name"),
        r#"{"path":"file","content":"after"}"#.to_owned(),
    );
    let advertised = vec!["mcp.echo".to_owned()];

    assert_eq!(
        app.describe_tool_action(&call, Some("file"), &advertised)
            .expect("active label"),
        "active"
    );
    assert_eq!(
        app.describe_tool_action_with_advertised(&call, Some("file"), &advertised)
            .expect("active alias"),
        "active"
    );
    assert_eq!(
        app.describe_tool_action_completed(&call, Some("file"), &advertised)
            .expect("completed label"),
        "completed"
    );
    assert_eq!(
        app.describe_tool_action_completed_with_advertised(&call, Some("file"), &advertised)
            .expect("completed alias"),
        "completed"
    );
    assert_eq!(
        app.describe_tool_action_denied(&call, Some("file"), "Denied", &advertised)
            .expect("denied label"),
        "denied"
    );
    assert_eq!(
        app.describe_tool_action_denied_with_advertised(&call, Some("file"), "Denied", &advertised)
            .expect("denied alias"),
        "denied"
    );

    let model = ModelId::new("rust/provider-model").expect("model id");
    let pending = Message::assistant(None, vec![call.clone()]);
    let review_turn = ReviewTurnContext {
        model: &model,
        pending_assistant: &pending,
        target_call_id: &call.id,
        origin: ReviewOrigin::Root,
        review_attempt_available: true,
        trusted_root_context: "",
        current_turn_untrusted_messages: &[],
        current_root_request: "write the file",
        calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
    };
    let grants = [SessionGrant::new("write", "/workspace/file")];
    let ordinary = || ToolPermissionRequest {
        call: &call,
        review_turn,
        permission_mode: PermissionMode::Ask,
        local_grants: &grants,
        live_authority: None,
        revalidation: None,
        advertised_dynamic_tool_names: &advertised,
    };
    assert!(matches!(
        app.request_tool_permission_sync(ordinary()),
        Err(AppError::Runtime(error)) if error == "ordinary-refused"
    ));
    assert!(matches!(
        app.request_tool_permission_sync_with_advertised(ordinary()),
        Err(AppError::Runtime(error)) if error == "ordinary-refused"
    ));

    let files = MemoryFileSystem::new().with_file("/workspace/file", "before");
    // The file tools are components: `write_file` is the real one.
    let mut registry = trogonai_harness_tools::builtin_registry("/tmp/skills");
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &["write_file"],
            std::path::Path::new("/workspace"),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "the file tools are components; run mise run components"
    );
    let prepared = futures_executor::block_on(prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(files)),
        &WorkspaceRoot::new("/workspace").expect("workspace root"),
        &call,
    ))
    .expect("write call prepares");
    assert!(matches!(
        app.request_prepared_file_mutation_permission_sync_with_advertised(
            PreparedFileMutationPermissionRequest {
                call: &call,
                prepared: &prepared,
                held: &trogonai_harness_tooling::HeldChange::new(),
                review_turn,
                permission_mode: PermissionMode::Ask,
                local_grants: &grants,
                live_authority: None,
                advertised_dynamic_tool_names: &advertised,
            }
        ),
        Err(AppError::Runtime(error)) if error == "prepared-refused"
    ));

    assert_eq!(
        app.validate_tool_call(&call).expect("validation answers"),
        ToolCallValidationResult::Failure("invalid".to_owned())
    );
    assert_eq!(
        app.check_tool_availability(&call)
            .expect("availability answers")
            .as_deref(),
        Some("offline")
    );
    assert_eq!(
        app.permission_target_for_call(&call, &advertised)
            .expect("target resolves"),
        "/workspace/file"
    );
    assert_eq!(
        app.permission_target_for_call_with_advertised(&call, &advertised)
            .expect("target alias resolves"),
        "/workspace/file"
    );
    assert!(matches!(
        app.prepare_permission_state_action(&call),
        Err(AppError::Runtime(error)) if error == "state-refused"
    ));

    app.write_subagent_snapshot().expect("snapshot writes");
    app.refresh_subagent_manager_projection().expect("projection refreshes");
    app.refresh_subagent_manager_projection_now()
        .expect("projection refreshes immediately");
    app.acknowledge_subagent_manager_selection()
        .expect("selection acknowledges");
    app.acknowledge_visible_subagent_child_before_close();

    assert_eq!(
        app.fetch_model_ids()
            .expect("models fetch")
            .iter()
            .map(ModelId::as_str)
            .collect::<Vec<_>>(),
        ["rust/provider-model"]
    );
    app.start_model_cache_warmup();
    app.ensure_model_cache();
    assert!(app.is_model_cache_loading());
    assert!(!app.is_model_cache_failed());
    assert_eq!(
        app.snapshot_cached_model_ids()
            .expect("cached models exist")
            .first()
            .map(ModelId::as_str),
        Some("rust/provider-model")
    );
    assert_eq!(
        app.resolved_model_capabilities(&model),
        Capabilities::for_model(model.as_str())
    );
    assert_eq!(
        app.resolve_model_capabilities_for_request(&model)
            .expect("request capabilities resolve"),
        Capabilities::for_model(model.as_str())
    );

    assert_eq!(
        provider.runtime_events.lock().expect("runtime events").as_slice(),
        [
            "restore-host-config",
            "describe:write_file:file:mcp.echo",
            "describe:write_file:file:mcp.echo",
            "describe-completed:write_file:file:mcp.echo",
            "describe-completed:write_file:file:mcp.echo",
            "describe-denied:write_file:file:Denied:mcp.echo",
            "describe-denied:write_file:file:Denied:mcp.echo",
            "permission:write_file:ask:1:mcp.echo",
            "permission:write_file:ask:1:mcp.echo",
            "permission-prepared:write_file:ask:mcp.echo",
            "validate:write_file",
            "availability:write_file",
            "permission-target:write_file:mcp.echo",
            "permission-target:write_file:mcp.echo",
            "permission-state:write_file",
            "subagent-snapshot",
            "subagent-refresh",
            "subagent-refresh-now",
            "subagent-ack-selection",
            "subagent-ack-visible",
            "model-fetch",
            "model-warmup",
            "model-warmup",
            "model-loading",
            "model-failed",
            "model-snapshot",
            "model-capabilities:rust/provider-model",
            "model-resolve:rust/provider-model",
        ]
    );
}

#[test]
fn workspace_turn_and_historical_forwarders_preserve_order_and_payloads() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("a valid terminal size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("the application initializes");

    futures_executor::block_on(app.start_file_index()).expect("file index starts");
    assert_eq!(
        futures_executor::block_on(app.file_completions("main", 8)).expect("files complete")[0].path,
        "src/main.rs"
    );
    assert!(app.file_completions_depend_on_index("main"));
    assert!(app.is_file_index_loading());
    assert!(!app.is_file_index_failed());
    futures_executor::block_on(app.refresh_file_index()).expect("file index refreshes");
    assert!(app.workspace_access().directories().is_empty());
    assert_eq!(
        app.workspace_access_scope().primary().as_path(),
        std::path::Path::new("/workspace")
    );
    app.adopt_workspace_access(WorkspaceAccess::empty(false));
    assert!(
        futures_executor::block_on(app.install_workspace_access(WorkspaceAccess::empty(false)))
            .expect("workspace installs")
    );
    assert!(futures_executor::block_on(app.refresh_workspace_access()).expect("workspace refreshes"));
    assert!(futures_executor::block_on(app.is_current_file_completion(
        "main",
        "src/main.rs",
        CandidateKind::File,
    )));

    assert_eq!(app.model_completions("MODEL", 3)[0].as_str(), "rust/provider-model");
    assert_eq!(
        app.catalog_model_completion("provider/exact")
            .expect("exact model")
            .as_str(),
        "provider/exact"
    );
    futures_executor::block_on(app.push_text("hello")).expect("text queues");

    let route = PromptRoute {
        model: ModelId::new("rust/provider-model").expect("model id"),
        authorization: Credential::new("secret").expect("credential").into(),
        credential_source: None,
    };
    let prompt = QueuedPrompt::new(
        "queued",
        route,
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    );
    futures_executor::block_on(app.process_queued_prompt(prompt)).expect("prompt runs");

    let call = ToolCall::local(
        ToolCallId::new("call").expect("call id"),
        ToolName::new("read_file").expect("tool name"),
        "{}".to_owned(),
    );
    let grants = SessionGrants::new();
    let request = || ToolExecutionRequest::new(call.clone(), ToolExecutionAuthority::Ordinary, &grants, &[], 4096);
    assert_eq!(
        futures_executor::block_on(app.execute_tool_call(request()))
            .expect("tool executes")
            .model_output,
        "executed"
    );
    assert_eq!(
        futures_executor::block_on(app.execute_tool_call_with_advertised(request()))
            .expect("advertised tool executes")
            .model_output,
        "executed"
    );
    let formatted =
        app.format_tool_execution_error_for_agent(&call.name, &ToolRunError::Failed("SyntaxError".to_owned()));
    assert!(formatted.contains("invalid JSON syntax"));

    let mut messages = Vec::new();
    futures_executor::block_on(app.append_runtime_context_message(&mut messages)).expect("runtime context appends");
    app.append_static_context_message(&mut messages)
        .expect("static context appends");
    assert_eq!(messages.len(), 2);

    app.write_transcript(b"plain", true).expect("transcript writes");
    app.write_transcript_classified(b"classified", false, RawEntryClass::ToolStatus)
        .expect("classified transcript writes");
    app.write_completed_tool_status(ToolOutcomeKind::Completed, b"done", true)
        .expect("tool status writes");
    assert_eq!(
        app.write_completed_tool_status_returning_entry_id(ToolOutcomeKind::Failed, b"failed", true,)
            .expect("tool status identity"),
        41
    );

    let persisted = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "result",
    );
    let lifecycle = ToolLifecycleId::new(TurnId::new(3), call.id.clone());
    app.attach_historical_tool_detail(41, &call, &persisted)
        .expect("historical detail attaches");
    app.attach_historical_tool_detail_with_lifecycle(42, &call, &persisted, &lifecycle)
        .expect("lifecycle detail attaches");
    app.attach_historical_tool_detail_after_command_output(43, &call, &persisted)
        .expect("command detail attaches");

    let answers = [QuestionAnswer::new("Backend?", "Rust")];
    let prepared = app.prepare_historical_question_resolution(&answers);
    assert!(prepared.contains("Backend?"));
    assert!(prepared.contains("Rust"));
    assert_eq!(
        app.write_historical_question_resolution(&answers)
            .expect("question resolution writes"),
        52
    );
    app.attach_historical_tool_call_without_result(44, &call)
        .expect("missing result attaches");
    app.attach_historical_command_output(44);
    app.attach_historical_cancelled_command_detail(45, &call, Some("artifact"), true)
        .expect("cancelled command attaches");

    let events = provider.runtime_events.lock().expect("runtime events");
    let expected = [
        "restore-host-config",
        "file-index-start",
        "file-completions:main:8",
        "file-index-dependency:main",
        "file-index-state",
        "file-index-state",
        "file-index-refresh",
        "workspace-access",
        "workspace-scope",
        "workspace-adopt:0",
        "workspace-install:0",
        "workspace-refresh",
        "file-current:main:src/main.rs:File",
        "model-warmup",
        "model-completions:MODEL:3",
        "model-warmup",
        "model-completion:provider/exact",
        "push-text:hello",
        "process-prompt:queued",
        "execute-tool:read_file",
        "execute-tool:read_file",
        "context-runtime",
        "context-static",
        "transcript:plain:true",
        "transcript-classified:classified:false:ToolStatus",
        "tool-status:Completed:done:true",
        "tool-status-id:Failed:failed:true",
        "historical-kind:read_file",
        "historical:41:read_file:Read:result",
        "historical-kind:read_file",
        "historical-lifecycle:42:read_file:Read:result:call",
        "historical-kind:read_file",
        "historical-after-output:43:read_file:Read:result",
    ];
    assert_eq!(&events[..expected.len()], expected);
    assert!(events[expected.len()].starts_with("transcript-replaceable:"));
    assert!(events[expected.len()].contains("Backend?"));
    assert_eq!(
        &events[expected.len() + 1..],
        [
            "historical-no-result:44:read_file",
            "historical-command-output:44",
            "historical-cancelled:45:read_file:artifact:true",
        ]
    );
}

#[test]
fn native_app_routes_keypad_navigation_deletion_and_newlines_to_the_composer() {
    for (bytes, expected) in [
        (
            b"\x1b[57400u\x1b[57401u\x1bOk\x1bOs\x1bOt\x1b[57417u\x1b[57426u\x1bOy".as_slice(),
            b"12+39".as_slice(),
        ),
        (b"abc\x1b[D\x7f".as_slice(), b"ac".as_slice()),
        (
            b"a\x1b[57414;2u\x1bOq\x1b[57414;3:1u\x1bOr".as_slice(),
            b"a\n1\n2".as_slice(),
        ),
        (b"a\x1b[57417;2u\x1bOp".as_slice(), b"0".as_slice()),
        (b"alpha beta\x1b[57417;5u\x1bOq".as_slice(), b"alpha 1beta".as_slice()),
    ] {
        let input = ScriptedTerminalInput::closing(bytes);
        let output = CapturingTerminalOutput::new();
        let title = Title::default();
        let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("valid size"));
        let tracer = Tracer::disabled();
        let provider = Providers::default();
        let context = ContextRegistry::new(Arc::new(SilentContext));
        let mut app = App::init(
            &AlwaysRawTerminalMode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            providers(&provider, &context),
            "1.2.3",
        )
        .expect("application initializes");
        app.run().expect("the input loop runs through the public boundary");
        assert_eq!(app.input_text, expected, "input {bytes:?}");
    }
}

#[test]
fn native_dollar_query_uses_the_accepted_replacement_span() {
    for bytes in [b"abc\x1b[97;9u$".as_slice(), b"abc\x1b[57423u\x1b[57418;2u$".as_slice()] {
        let input = ScriptedTerminalInput::closing(bytes);
        let output = CapturingTerminalOutput::new();
        let title = Title::default();
        let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("valid size"));
        let tracer = Tracer::disabled();
        let provider = Providers::default();
        let context = ContextRegistry::new(Arc::new(SilentContext));
        let mut app = App::init(
            &AlwaysRawTerminalMode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            providers(&provider, &context),
            "1.2.3",
        )
        .expect("application initializes");
        app.run().expect("public input loop runs");
        assert!(
            provider
                .runtime_events
                .lock()
                .expect("runtime events")
                .iter()
                .any(|event| event == "skills-query:0:1:"),
            "query must identify the inserted dollar at the replacement start"
        );
    }
}

#[test]
fn native_dollar_query_does_not_open_when_the_field_rejects_insertion() {
    let input = ScriptedTerminalInput::closing(b"$");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("valid size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("application initializes");
    app.input_text = vec![b'a'; App::INPUT_LIMITS.composer_bytes()];
    app.run().expect("public input loop runs");
    assert!(
        !provider
            .runtime_events
            .lock()
            .expect("runtime events")
            .iter()
            .any(|event| event.starts_with("skills-query:"))
    );
    assert_eq!(app.input_text.len(), App::INPUT_LIMITS.composer_bytes());
}

#[test]
fn native_history_recall_resets_a_same_text_selection() {
    let input = ScriptedTerminalInput::new(b"");
    let output = CapturingTerminalOutput::new();
    let title = Title::default();
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("valid size"));
    let tracer = Tracer::disabled();
    let provider = Providers::default();
    let context = ContextRegistry::new(Arc::new(SilentContext));
    let mut app = App::init(
        &AlwaysRawTerminalMode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        providers(&provider, &context),
        "1.2.3",
    )
    .expect("application initializes");
    app.install_prompt_history(&["abc"]);
    for &byte in b"abc\x1b[57417;2u" {
        app.loop_handle_byte(byte)
            .expect("public byte ingress creates the selection");
    }
    app.navigate_prompt_history(HistoryDirection::Older)
        .expect("history recalls the same text");
    app.loop_handle_byte(b'q')
        .expect("public byte ingress inserts after recall");
    assert_eq!(app.input_text, b"abcq");
}

#[test]
fn a_plain_runtime_preserves_composer_edits_it_can_display() {
    struct PlainRuntime;
    #[async_trait(?Send)]
    impl AppRuntimeComposition for PlainRuntime {}

    for bytes in [
        b"abc\x1b[57417;2uq".as_slice(),
        b"abc\x1b[57417uq".as_slice(),
        b"abc\x1b[97;9uq".as_slice(),
        b"abc\x1b[57414;2uq".as_slice(),
        b"abcz\x7f\x1b[57417;2uq".as_slice(),
    ] {
        let input = ScriptedTerminalInput::new(b"");
        let output = CapturingTerminalOutput::new();
        let title = Title::default();
        let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("valid size"));
        let tracer = Tracer::disabled();
        let provider = Providers::default();
        let context = ContextRegistry::new(Arc::new(SilentContext));
        let mut bindings = providers(&provider, &context);
        bindings.runtime = &PlainRuntime;
        let mut app = App::init(
            &AlwaysRawTerminalMode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            bindings,
            "1.2.3",
        )
        .expect("application initializes");
        for &byte in bytes {
            app.loop_handle_byte(byte)
                .expect("public byte ingress runs with a plain runtime");
        }
        assert_eq!(app.input_text, b"abcq", "input {bytes:?}");
        assert!(output.written().ends_with(b"abcq"));
    }
}
