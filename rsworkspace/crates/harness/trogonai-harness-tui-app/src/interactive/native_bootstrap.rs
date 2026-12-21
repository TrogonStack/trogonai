//! Production wiring for [`AppBootstrapRuntime`] on the native interactive path.
//!
//! Here `InteractiveApp::init` owns terminal setup and this module supplies the `BootstrapApplication` and `CapabilityProviders` implementations that delegate to [`NativeAppRuntimeComposition`].

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_agent::startup_skills::{LoadedSkills, load_skills};
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_auth::StoredKeyReadStatus;
use trogonai_harness_core::app::{App as InteractiveApp, AppRuntimeComposition};
use trogonai_harness_core::app::{LaunchResumeTarget, SessionResumeError};
use trogonai_harness_core::app_bootstrap_runtime::{
    AppBootstrapRuntime, BootstrapApplication, BootstrapConfig, CapabilityProviders, PromptHistoryStartup,
    stored_key_unavailable_notice,
};
use trogonai_harness_core::app_session_runtime::{AppSessionRuntime, ResumeViewSurface, sync_terminal_title};
use trogonai_harness_core::background_task::BackgroundTask;
use trogonai_harness_core::session_assembly::SessionAssemblyMcpServer;
use trogonai_harness_host::terminal_window::TerminalStream;
use trogonai_harness_host::trace_log;
use trogonai_harness_interaction::app_session_runtime::ResumeViewStage;
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::render_request::Reason;
use trogonai_harness_render::transcript_blocks::RawEntryClass;
use trogonai_harness_session::DurableSessionPreferences;
use trogonai_harness_session::ResumeTarget;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_skills::SkillHost;
use trogonai_harness_skills::roots::ROOT_POLICY;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::{ModelId, SemanticNotice};
use trogonai_harness_workspace::record_tape::{TapeStartupDestination, TapeStartupInput, tape_startup_policy};

use super::{INTERACTIVE_ELICITATION, NativeAppRuntimeComposition, StartupCredentialOutcome};
use trogonai_harness_cli::ask::mcp_seams::AskMcpSeams;
use trogonai_harness_cli::ask::run::LoadMcpRuntimeFn;
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;

/// A stored-credential resolution still running after the first frame was
/// requested.
///
/// Settling it once it finishes applies the same onboarding/notice side
/// effects bootstrap would have written, had the first frame waited on it;
/// see [`NativeBootstrapApplication::install_resolved_credential`]. Mirrors
/// [`trogonai_harness_core::app_bootstrap_runtime::PendingSkills`]'s poll/join-for-shutdown
/// shape for the same reason: a background thread that keeps running
/// alongside the rest of startup instead of being joined right after it.
pub(super) struct PendingCredential {
    task: BackgroundTask<StartupCredentialOutcome>,
    /// A resumed session's interrupted response continues, or asks for sign-in, once the read settles.
    pub(super) recovery_waits: bool,
}

impl PendingCredential {
    pub(super) const fn new(task: BackgroundTask<StartupCredentialOutcome>) -> Self {
        Self {
            task,
            recovery_waits: false,
        }
    }

    /// Installs the resolution and writes its notices once it finishes.
    ///
    /// Returns the task unchanged in `Ok(Some(..))` while it is still
    /// running.
    pub(super) fn poll(self, app: &mut NativeBootstrapApplication<'_, '_>) -> Result<Option<Self>, String> {
        match self.task.try_take() {
            Ok(outcome) => {
                app.install_resolved_credential(outcome)?;
                Ok(None)
            }
            Err(task) => Ok(Some(Self { task, ..self })),
        }
    }

    /// Joins the resolution thread without installing its result.
    ///
    /// Called on quit, suspend, and restart: a half-finished credential read
    /// is no longer useful once the session is tearing down or handing the
    /// terminal to another process, but the resolution thread still owns
    /// `SecretStore`/session handles and must be joined, never abandoned,
    /// before terminal input ownership is released.
    pub(super) fn join_for_shutdown(self) {
        drop(self.task);
    }
}

struct TranscriptResumeSurface<'a>(&'a mut TranscriptRuntime);

impl ResumeViewSurface for TranscriptResumeSurface<'_> {
    fn append_cached_view(&mut self, text: &str) -> u32 {
        self.0.append_raw_bytes_entry(text.as_bytes())
    }
}

/// Host capabilities used while bootstrapping the native interactive application.
pub struct NativeBootstrapProviders {
    startup: Arc<StartupState>,
    environment: Arc<dyn trogonai_harness_host::Environment>,
    files: Arc<dyn trogonai_harness_host::FileSystem>,
    load_mcp_runtime: LoadMcpRuntimeFn,
    pending_optional_mcp: bool,
    mcp_seams: std::rc::Rc<AskMcpSeams>,
    cancel: trogonai_harness_host::CancelToken,
    host: trogonai_harness_host::Host,
    clock: Arc<dyn trogonai_harness_host::Clock>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
    render_theme: Arc<Mutex<RenderTheme>>,
    record_requested: bool,
}

impl NativeBootstrapProviders {
    /// Builds the provider bundle for one native interactive session.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "bootstrap providers share the native entry startup lifetime; splitting would scatter one owned startup bundle across structs"
    )]
    pub fn new(
        startup: Arc<StartupState>,
        environment: Arc<dyn trogonai_harness_host::Environment>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
        load_mcp_runtime: LoadMcpRuntimeFn,
        mcp_seams: std::rc::Rc<AskMcpSeams>,
        cancel: trogonai_harness_host::CancelToken,
        host: trogonai_harness_host::Host,
        clock: Arc<dyn trogonai_harness_host::Clock>,
        timer: Arc<dyn trogonai_harness_host::Timer>,
        tracer: Arc<trogonai_harness_host::trace::Tracer>,
        render_theme: Arc<Mutex<RenderTheme>>,
        record_requested: bool,
    ) -> Self {
        Self {
            startup,
            environment,
            files,
            load_mcp_runtime,
            pending_optional_mcp: false,
            mcp_seams,
            cancel,
            host,
            clock,
            timer,
            tracer,
            render_theme,
            record_requested,
        }
    }
}

#[async_trait(?Send)]
impl CapabilityProviders for NativeBootstrapProviders {
    type McpRuntime = Option<McpRuntime>;
    type Error = String;

    async fn bootstrap_interactive_app(&mut self, _config: BootstrapConfig<'_>) -> Result<StartupState, Self::Error> {
        Ok(StartupState::clone(self.startup.as_ref()))
    }

    async fn load_mcp_runtime(&mut self) -> Result<Self::McpRuntime, Self::Error> {
        self.pending_optional_mcp = false;
        let mut candidate = (self.load_mcp_runtime)(INTERACTIVE_ELICITATION).map_err(|error| error.to_string())?;
        if let Some(runtime) = candidate.as_mut() {
            if runtime.servers.iter().all(|server| !server.config.required) {
                self.pending_optional_mcp = true;
                return Ok(candidate);
            }
            // Awaited rather than driven on an executor of its own: bootstrap
            // is already running under one, and `futures_executor::block_on`
            // panics when entered from inside another.
            trogonai_harness_cli::ask::mcp_bridge::prepare_live_mcp_runtime(
                runtime,
                trogonai_harness_cli::ask::mcp_bridge::LiveMcpConnect {
                    seams: self.mcp_seams.as_ref(),
                    cancel: &self.cancel,
                    environment: self.environment.as_ref(),
                    host: &self.host,
                    clock: self.clock.as_ref(),
                    timer: self.timer.as_ref(),
                    tracer: &self.tracer,
                    app_version: env!("CARGO_PKG_VERSION"),
                },
            )
            .await?;
        }
        Ok(candidate)
    }

    fn load_skills(&mut self, workspace_root: &std::path::Path) -> BackgroundTask<LoadedSkills> {
        let environment = Arc::clone(&self.environment);
        let files = Arc::clone(&self.files);
        let host = self.host.clone();
        let workspace_root = workspace_root.to_path_buf();
        let authorities = self.startup.skill_symlink_authorities.clone();
        BackgroundTask::spawn(move || {
            futures_executor::block_on(load_skills(
                environment.as_ref(),
                SkillHost::new(files.as_ref(), host.directories()),
                &workspace_root,
                &ROOT_POLICY,
                &authorities,
            ))
        })
    }

    fn welcome_message(&mut self, version: &str) -> String {
        let theme = self
            .render_theme
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        trogonai_harness_render::facade::welcome_message(version, &theme)
    }

    fn recording_path(&mut self) -> Option<String> {
        if !self.record_requested {
            return None;
        }
        let policy = tape_startup_policy(TapeStartupInput {
            debug_record: self.environment.var("TROGONAI_AGENT_DEBUG_RECORD").as_deref(),
            configured_path: self.environment.var("TROGONAI_AGENT_RECORD").as_deref(),
            record_input: self.environment.var("TROGONAI_AGENT_RECORD_INPUT").as_deref(),
            silent_banner: self
                .environment
                .var("TROGONAI_AGENT_DEBUG_RECORD_SILENT_BANNER")
                .as_deref(),
        });
        match policy.destination {
            TapeStartupDestination::Explicit(path) => Some(path.display().to_string()),
            TapeStartupDestination::Automatic => Some("automatic trogonai recording".to_owned()),
            TapeStartupDestination::Inactive => None,
        }
    }
}

/// Application effects coordinated by [`AppBootstrapRuntime`] on native hosts.
///
/// `app` is absent when this is constructed to poll a [`PendingSkills`]
/// result from the render tick loop rather than to drive bootstrap itself:
/// everything a late skill-discovery result needs to install
/// ([`BootstrapApplication::install_skills`], the session-assembly notices,
/// the context-notice claim) only ever touches `runtime`, never the terminal
/// application. The three effects that do need the application
/// (`install_startup_state`, `start_theme_monitor`, `sync_terminal_title`)
/// only run during bootstrap proper, where `app` is always present.
pub struct NativeBootstrapApplication<'app, 'host> {
    app: Option<&'app mut InteractiveApp<'host>>,
    runtime: &'app NativeAppRuntimeComposition<'host>,
    trogonai_version: &'app str,
    skill_count: Cell<usize>,
    staged_resume_entry: Cell<Option<u32>>,
}

impl<'app, 'host> NativeBootstrapApplication<'app, 'host> {
    /// Binds one initialized application to its native runtime composition.
    #[must_use]
    pub const fn new(
        app: &'app mut InteractiveApp<'host>,
        runtime: &'app NativeAppRuntimeComposition<'host>,
        trogonai_version: &'app str,
    ) -> Self {
        Self {
            app: Some(app),
            runtime,
            trogonai_version,
            skill_count: Cell::new(0),
            staged_resume_entry: Cell::new(None),
        }
    }

    /// Binds a runtime-only application for polling a [`PendingSkills`]
    /// result outside bootstrap, when no `&mut InteractiveApp` is available
    /// (or needed; see the struct documentation).
    #[must_use]
    pub const fn for_pending_skills_poll(
        runtime: &'app NativeAppRuntimeComposition<'host>,
        trogonai_version: &'app str,
    ) -> Self {
        Self {
            app: None,
            runtime,
            trogonai_version,
            skill_count: Cell::new(0),
            staged_resume_entry: Cell::new(None),
        }
    }

    fn app_mut(&mut self) -> Result<&mut InteractiveApp<'host>, String> {
        self.app
            .as_deref_mut()
            .ok_or_else(|| "this effect requires bootstrap's InteractiveApp, not a tick-time poll".to_owned())
    }

    fn startup(&self) -> Result<Arc<StartupState>, String> {
        self.runtime
            .startup()
            .ok_or_else(|| "startup state is unavailable after bootstrap".to_owned())
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.runtime.clock.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    /// Applies a deferred stored-credential resolution, once it finishes.
    ///
    /// Writes exactly the onboarding and stored-key notice side effects
    /// `bootstrap_inner` would have, had the first frame waited on this
    /// read: see [`super::NativeAppRuntimeComposition::credential_resolution_pending`]
    /// for why `auth_needs_onboarding`/`stored_key_unavailable` answer
    /// `false` instead of making that call themselves while this is still
    /// running.
    ///
    /// Guarded so a resolution that finishes late can never clobber a newer
    /// auth action: applied only while the startup snapshot still has no
    /// credential installed. Nothing on the native interactive path writes
    /// a credential into `runtime.startup` any other way, so this is the
    /// only source of truth that needs to stay off by the time this runs.
    fn install_resolved_credential(&mut self, outcome: StartupCredentialOutcome) -> Result<(), String> {
        let applied = {
            let mut guard = self
                .runtime
                .startup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(current) = guard.as_ref() else {
                return Ok(());
            };
            if current.credential.is_some() {
                return Ok(());
            }
            let mut updated = StartupState::clone(current);
            updated.credential = outcome.credential;
            updated.stored_key_status = outcome.stored_key_status;
            let updated = Arc::new(updated);
            *guard = Some(Arc::clone(&updated));
            updated
        };
        trace_log!(
            *self.runtime.tracer,
            "auth",
            "event=stored_credential_resolved found={}",
            applied.credential.is_some()
        );
        if applied.credential.is_none() && !applied.credential_onboarding_skipped {
            self.open_auth_onboarding()?;
        }
        if applied.stored_key_status == StoredKeyReadStatus::Unavailable && applied.credential.is_none() {
            self.write_startup_notice(stored_key_unavailable_notice())?;
        }
        Ok(())
    }
}

#[async_trait(?Send)]
impl BootstrapApplication<Option<McpRuntime>> for NativeBootstrapApplication<'_, '_> {
    type Error = String;

    fn install_startup_state(&mut self, state: StartupState) -> Result<(), Self::Error> {
        let selected_model = ModelId::new(state.selected_model.clone()).map_err(|error| error.to_string())?;
        {
            let mut provider_selection = self
                .runtime
                .provider_selection
                .lock()
                .map_err(|_| "provider selection lock poisoned".to_owned())?;
            provider_selection.adopt_owned(state.active_provider, state.selected_model.clone());
        }
        *self
            .runtime
            .permission_rules
            .lock()
            .map_err(|_| "permission rules lock poisoned".to_owned())? = state.permission_rules.clone();
        {
            let mut persistence = self
                .runtime
                .session_persistence
                .lock()
                .map_err(|_| "session persistence lock poisoned".to_owned())?;
            let preferences = DurableSessionPreferences::new(selected_model.clone());
            persistence.configure_startup_preferences(preferences, state.model_source, selected_model);
        }
        self.app_mut()?.set_notification_preferences(
            state.notification_turn_end,
            state.notification_attention_required,
            state.notification_max,
        );
        Ok(())
    }

    fn requested_resume(&self) -> bool {
        self.runtime
            .launch
            .lock()
            .map(|launch| launch.requested_resume.is_some())
            .unwrap_or(false)
    }

    fn auth_needs_onboarding(&self) -> bool {
        if self.runtime.credential_resolution_pending() {
            return false;
        }
        self.startup()
            .is_ok_and(|startup| startup.credential.is_none() && !startup.credential_onboarding_skipped)
    }

    fn stored_key_unavailable(&self) -> bool {
        if self.runtime.credential_resolution_pending() {
            return false;
        }
        self.startup().is_ok_and(|startup| {
            startup.stored_key_status == StoredKeyReadStatus::Unavailable && startup.credential.is_none()
        })
    }

    fn open_auth_onboarding(&mut self) -> Result<(), Self::Error> {
        self.runtime.record_lifecycle("open_auth_onboarding");
        Ok(())
    }

    fn start_theme_monitor(&mut self) -> Result<(), Self::Error> {
        let enabled = self.startup()?.theme_monitor_enabled;
        self.app_mut()?
            .start_bootstrap_theme_monitor(enabled)
            .map_err(|error| error.to_string())
    }

    fn initialize_prompt_history(
        &mut self,
        _enabled: bool,
        _store_allowed: bool,
    ) -> Result<PromptHistoryStartup, Self::Error> {
        Ok(PromptHistoryStartup::Available)
    }

    fn initialize_persistence(&mut self, _required: bool) -> Result<(), Self::Error> {
        let mut persistence = self
            .runtime
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned".to_owned())?;
        if persistence.store().is_none() {
            persistence.install_store(self.runtime.session_store.clone());
        }
        Ok(())
    }

    async fn stage_requested_resume_view(&mut self) -> ResumeViewStage {
        let target = match self
            .runtime
            .launch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requested_resume
            .clone()
        {
            Some(LaunchResumeTarget::Last) => ResumeTarget::Last,
            Some(LaunchResumeTarget::Id(id)) => {
                let Ok(session_id) = SessionId::new(id) else {
                    return ResumeViewStage::None;
                };
                ResumeTarget::Id(session_id)
            }
            Some(LaunchResumeTarget::Pick) | None => return ResumeViewStage::None,
        };
        let host = SessionHost {
            clock: &self.runtime.clock_handle,
            timer: self.runtime.timer.as_ref(),
            entropy: self.runtime.entropy.as_ref(),
            cancel: &self.runtime.cancel,
            tracer: &self.runtime.tracer,
        };
        let admission = match self.runtime.session_store.admit_resume_view(&target, &host).await {
            Ok(Some(admission)) => admission,
            // The project has never had a session: nothing to paint, and nothing to report.
            Ok(None) => return ResumeViewStage::None,
            Err(error) => {
                // No view is ordinary and the resume rebuilds one. A refusal or a read failure
                // is not, so it is kept for that resume to return: it reports the outcome once,
                // and admission is not asked a second time, where the answer could differ.
                let failure = SessionResumeError::from(error);
                if !failure.is_nothing_saved() {
                    *self
                        .runtime
                        .resume_view_refusal
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(failure);
                }
                return ResumeViewStage::None;
            }
        };
        let (rows, cols) = self
            .runtime
            .window
            .size(TerminalStream::StandardOutput)
            .map(|size| (size.rows(), size.cols()))
            .unwrap_or((24, 80));
        let mut transcript = self
            .runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut surface = TranscriptResumeSurface(&mut transcript);
        let staged = AppSessionRuntime::stage_resume_view(admission.view().clone(), rows, cols, &mut surface);
        match staged.stage {
            ResumeViewStage::Ready(entry_id) => {
                self.staged_resume_entry.set(Some(entry_id));
                *self
                    .runtime
                    .resume_view_admission
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(admission);
                if let Ok(mut transcript) = self.runtime.transcript.lock() {
                    transcript.render_requests.request(Reason::Transcript);
                }
                ResumeViewStage::Ready(entry_id)
            }
            ResumeViewStage::None => ResumeViewStage::None,
        }
    }

    fn install_mcp_runtime(&mut self, runtime: Option<McpRuntime>) {
        self.runtime.mcp_seams.replace_runtime(&self.runtime.mcp, runtime);
        self.runtime.record_lifecycle("install_mcp_runtime");
    }

    fn install_skills(&mut self, loaded: LoadedSkills) {
        self.skill_count.set(loaded.skills.len());
    }

    fn write_startup_transcript(&mut self, text: &str) -> Result<(), Self::Error> {
        self.runtime
            .write_transcript_classified(text.as_bytes(), true, RawEntryClass::Welcome)
    }

    fn claim_context_notice(&mut self, text: &str) -> Result<(), Self::Error> {
        self.runtime
            .session
            .lock()
            .map_err(|_| "session runtime lock poisoned".to_owned())?
            .claim_context_notice(text);
        Ok(())
    }

    fn write_startup_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .write_notice(notice, true);
        Ok(())
    }

    fn append_full_detail_record(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned".to_owned())?
            .append_full_detail_record(notice, self.now_ms());
        Ok(())
    }

    fn session_assembly_provider_label(&self) -> String {
        self.runtime
            .startup()
            .map(|startup| startup.active_provider.label().to_owned())
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn session_assembly_model(&self) -> String {
        self.runtime
            .startup()
            .map(|startup| startup.selected_model.clone())
            .unwrap_or_default()
    }

    fn session_assembly_effort_label(&self) -> String {
        self.runtime
            .startup()
            .map(|startup| startup.effort.label().to_owned())
            .unwrap_or_else(|| "auto".to_owned())
    }

    fn session_assembly_tool_names(&self) -> Vec<String> {
        self.runtime
            .tool_registry
            .names()
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    fn session_assembly_mcp_servers(&mut self) -> Vec<SessionAssemblyMcpServer> {
        self.runtime
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|runtime| {
                runtime
                    .servers
                    .iter()
                    .map(|server| SessionAssemblyMcpServer {
                        name: server.config.name.clone(),
                        connection: server.state.label().to_owned(),
                        tools: Some(server.connection.tool_catalog.tools.len()),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn load_prompt_history(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn disable_prompt_history_writes(&mut self) {}

    async fn begin_fresh_persisted_session(&mut self) -> Result<(), Self::Error> {
        if self
            .runtime
            .writable
            .lock()
            .map_err(|_| "writable session lock poisoned".to_owned())?
            .is_some()
        {
            return Ok(());
        }
        self.runtime.start_fresh_writable_for_bootstrap().await
    }

    fn enable_session_stores(&mut self) {
        let writable = self
            .runtime
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(writable) = writable {
            let mut persistence = self
                .runtime
                .session_persistence
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = persistence.replace_writable(Some(writable));
            *self
                .runtime
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = previous;
        }
        self.runtime.record_lifecycle("enable_session_stores");
    }

    fn sync_terminal_title(&mut self) {
        let workspace_root = self.runtime.workspace_root.clone();
        let trogonai_version = self.trogonai_version;
        let Ok(app) = self.app_mut() else {
            return;
        };
        sync_terminal_title(None, workspace_root.as_path(), trogonai_version, app.terminal_title());
    }

    fn publish_staged_resume_view(&mut self, entry_id: u32) -> Result<(), Self::Error> {
        if self.staged_resume_entry.get() == Some(entry_id) {
            self.runtime.record_lifecycle("publish_staged_resume_view");
        }
        Ok(())
    }

    fn request_first_frame(&mut self) {
        if let Ok(mut transcript) = self.runtime.transcript.lock() {
            transcript.render_requests.request(Reason::FirstFrame);
            transcript.render_requests.request(Reason::Footer);
        }
    }

    fn bootstrap_failed(&mut self) {
        self.runtime.record_lifecycle("bootstrap_failed");
    }
}

/// Runs the shared interactive bootstrap for one native application.
pub fn bootstrap_native_application<'app, 'host>(
    app: &'app mut InteractiveApp<'host>,
    runtime: &'app NativeAppRuntimeComposition<'host>,
    providers: &mut NativeBootstrapProviders,
    config: BootstrapConfig<'_>,
) -> Result<(), String> {
    let mut bootstrap_app = NativeBootstrapApplication::new(app, runtime, config.trogonai_version);
    let pending_skills =
        futures_executor::block_on(AppBootstrapRuntime::bootstrap(&mut bootstrap_app, providers, config))
            .map_err(|error| error.to_string())?;
    // Handed to the render tick loop instead of joined here: the background
    // discovery thread runs concurrently with the rest of bootstrap, and
    // `NativeAppRuntimeComposition::poll_pending_skills` lets a slow walk
    // finish after the first frame has already drawn, rather than holding
    // the first frame back for it.
    *runtime
        .pending_skills
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = pending_skills;
    if providers.pending_optional_mcp {
        let candidate = runtime
            .mcp
            .lock()
            .map_err(|_| "MCP runtime lock poisoned".to_owned())?
            .take();
        runtime.queue_mcp_reload(candidate, false)?;
        providers.pending_optional_mcp = false;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
