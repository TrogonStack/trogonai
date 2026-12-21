//! Application composition for interactive startup.
//!
//! Lower crates own startup-state loading, terminal initialization, skills,
//! persistence, and rendering. This module preserves the application-wide
//! ordering between those operations and the notices they publish.

use std::fmt::Display;
use std::path::Path;

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_agent::startup_skills::LoadedSkills;
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_auth::STORED_KEY_BACKEND_LABEL;
use trogonai_harness_interaction::app_session_runtime::ResumeViewStage;
use trogonai_harness_types::{NoticeTone, SemanticNotice};

use crate::background_task::BackgroundTask;
use crate::session_assembly::{SessionAssemblyFacts, SessionAssemblyMcpServer, write_session_assembly_body};

/// Inputs fixed by the interactive entry point.
#[derive(Clone, Copy, Debug)]
pub struct BootstrapConfig<'a> {
    /// Footer rows reserved during terminal initialization.
    pub footer_rows: u16,
    /// Model used when no setting overrides it.
    pub default_model: &'a str,
    /// Default maximum number of agent steps.
    pub default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps,
    /// Application version recorded by startup.
    pub trogonai_version: &'a str,
    /// Whether terminal recording was explicitly requested.
    pub record_requested: bool,
}

/// Result of initializing durable prompt history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptHistoryStartup {
    /// The history backend is ready, or history is disabled.
    Available,
    /// The requested backend could not be opened.
    Unavailable,
}

/// Host and loader capabilities used during bootstrap.
///
/// Rust keeps the same replaceable boundary as behavior instead of function pointers plus
/// opaque contexts.
#[async_trait(?Send)]
pub trait CapabilityProviders {
    /// Loaded MCP runtime installed into the application.
    type McpRuntime;
    /// Failure from terminal/bootstrap or MCP loading.
    type Error;

    /// Loads startup state and initializes the interactive terminal.
    async fn bootstrap_interactive_app(&mut self, config: BootstrapConfig<'_>) -> Result<StartupState, Self::Error>;

    /// Loads the profile MCP runtime after persistence has initialized.
    async fn load_mcp_runtime(&mut self) -> Result<Self::McpRuntime, Self::Error>;

    /// Starts skills discovery for the resolved workspace.
    ///
    /// Returns a background task rather than the discovered skills so the
    /// first frame need not wait on it: slow discovery (a large workspace,
    /// a cold filesystem cache) no longer has to delay `request_first_frame`.
    fn load_skills(&mut self, workspace_root: &Path) -> BackgroundTask<LoadedSkills>;

    /// Builds the welcome message after the active render palette exists.
    fn welcome_message(&mut self, version: &str) -> String;

    /// Returns the active visual-capture path, when terminal recording is on.
    fn recording_path(&mut self) -> Option<String> {
        None
    }
}

/// Application effects coordinated during bootstrap.
#[async_trait(?Send)]
pub trait BootstrapApplication<McpRuntime> {
    /// Failure returned by an application-owned effect.
    type Error: Display;

    /// Installs every setting and owned value from startup state.
    fn install_startup_state(&mut self, state: StartupState) -> Result<(), Self::Error>;
    /// Whether a session was requested on the command line.
    fn requested_resume(&self) -> bool;
    /// Whether startup left authentication requiring first-run onboarding.
    fn auth_needs_onboarding(&self) -> bool;
    /// Whether no active credential exists because the stored-key backend failed.
    fn stored_key_unavailable(&self) -> bool;
    /// Opens the skippable first-run authentication picker.
    fn open_auth_onboarding(&mut self) -> Result<(), Self::Error>;
    /// Starts terminal theme protocol ownership and any enabled probe.
    fn start_theme_monitor(&mut self) -> Result<(), Self::Error>;
    /// Initializes prompt history.
    fn initialize_prompt_history(
        &mut self,
        enabled: bool,
        store_allowed: bool,
    ) -> Result<PromptHistoryStartup, Self::Error>;
    /// Initializes session persistence, requiring it for resume.
    fn initialize_persistence(&mut self, required: bool) -> Result<(), Self::Error>;
    /// Stages a requested session's trusted cached view.
    async fn stage_requested_resume_view(&mut self) -> ResumeViewStage;
    /// Installs the loaded MCP runtime.
    fn install_mcp_runtime(&mut self, runtime: McpRuntime);
    /// Installs a complete skills discovery result.
    fn install_skills(&mut self, loaded: LoadedSkills);
    /// Writes raw startup transcript content.
    fn write_startup_transcript(&mut self, text: &str) -> Result<(), Self::Error>;
    /// Claims a diagnostic as session context before presenting it.
    fn claim_context_notice(&mut self, text: &str) -> Result<(), Self::Error>;
    /// Writes one semantic startup notice.
    fn write_startup_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
    /// Appends one full-detail-only record outside the compact transcript.
    fn append_full_detail_record(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
    /// Provider label for the session assembly full-detail record.
    fn session_assembly_provider_label(&self) -> String;
    /// Model slug for the session assembly full-detail record.
    fn session_assembly_model(&self) -> String;
    /// Effort label for the session assembly full-detail record.
    fn session_assembly_effort_label(&self) -> String;
    /// System prompt size in bytes, when the active prompt policy is known.
    fn session_assembly_system_prompt_bytes(&self) -> Option<usize> {
        None
    }
    /// Advertised tool names for the session assembly full-detail record.
    fn session_assembly_tool_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// MCP servers summarized for the session assembly full-detail record.
    fn session_assembly_mcp_servers(&mut self) -> Vec<SessionAssemblyMcpServer> {
        Vec::new()
    }
    /// Loads and installs durable prompt history.
    fn load_prompt_history(&mut self) -> Result<(), Self::Error>;
    /// Prevents further durable prompt-history writes after a load failure.
    fn disable_prompt_history_writes(&mut self);
    /// Starts the fresh durable session.
    async fn begin_fresh_persisted_session(&mut self) -> Result<(), Self::Error>;
    /// Enables session stores after the fresh session exists.
    fn enable_session_stores(&mut self);
    /// Synchronizes the terminal title with the build and workspace label.
    fn sync_terminal_title(&mut self);
    /// Publishes the staged resume view after startup notices.
    fn publish_staged_resume_view(&mut self, entry_id: u32) -> Result<(), Self::Error>;
    /// Requests the first frame.
    fn request_first_frame(&mut self);
    /// Releases partially initialized application resources after failure.
    fn bootstrap_failed(&mut self) {}
}

/// Failure while composing interactive startup.
#[derive(Debug, Eq, PartialEq, Error)]
pub enum BootstrapError<AppError, DependencyError> {
    /// An application-owned effect failed.
    #[error("application bootstrap failed: {0}")]
    Application(AppError),
    /// A provider or lifecycle dependency failed.
    #[error("bootstrap dependency failed: {0}")]
    Dependency(DependencyError),
}

/// Coordinates one complete interactive bootstrap.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppBootstrapRuntime;

impl AppBootstrapRuntime {
    /// Boots an application and publishes its first frame request.
    ///
    /// Returns a still-running skills discovery when it had not finished by
    /// the time the first frame was requested. The caller polls or joins it
    /// later; see [`PendingSkills`].
    pub async fn bootstrap<App, Providers>(
        app: &mut App,
        providers: &mut Providers,
        config: BootstrapConfig<'_>,
    ) -> Result<Option<PendingSkills>, BootstrapError<App::Error, Providers::Error>>
    where
        Providers: CapabilityProviders,
        App: BootstrapApplication<Providers::McpRuntime>,
    {
        let result = Self::bootstrap_inner(app, providers, config).await;
        if result.is_err() {
            app.bootstrap_failed();
        }
        result
    }

    async fn bootstrap_inner<App, Providers>(
        app: &mut App,
        providers: &mut Providers,
        config: BootstrapConfig<'_>,
    ) -> Result<Option<PendingSkills>, BootstrapError<App::Error, Providers::Error>>
    where
        Providers: CapabilityProviders,
        App: BootstrapApplication<Providers::McpRuntime>,
    {
        let state = providers
            .bootstrap_interactive_app(config)
            .await
            .map_err(BootstrapError::Dependency)?;
        let workspace_root = state.workspace_root.as_path().to_path_buf();
        let prompt_history_enabled = state.prompt_history_enabled;
        let prompt_history_store_allowed = state.prompt_history_store_allowed;
        let config_diagnostics = state.config_diagnostics.clone();

        app.install_startup_state(state).map_err(BootstrapError::Application)?;
        if app.auth_needs_onboarding() {
            app.open_auth_onboarding().map_err(BootstrapError::Application)?;
        }
        app.start_theme_monitor().map_err(BootstrapError::Application)?;
        let prompt_history = app
            .initialize_prompt_history(prompt_history_enabled, prompt_history_store_allowed)
            .map_err(BootstrapError::Application)?;

        let resume_requested = app.requested_resume();
        app.initialize_persistence(resume_requested)
            .map_err(BootstrapError::Application)?;
        let staged_resume = if resume_requested {
            app.stage_requested_resume_view().await
        } else {
            ResumeViewStage::None
        };

        let mcp = providers.load_mcp_runtime().await.map_err(BootstrapError::Dependency)?;
        app.install_mcp_runtime(mcp);

        if !resume_requested {
            app.write_startup_transcript(&providers.welcome_message(config.trogonai_version))
                .map_err(BootstrapError::Application)?;
        }

        let pending_skills = match providers.load_skills(&workspace_root).try_take() {
            Ok(loaded) => {
                install_discovered_skills(app, loaded, resume_requested).map_err(BootstrapError::Application)?;
                None
            }
            Err(task) => Some(PendingSkills { task, resume_requested }),
        };
        if app.stored_key_unavailable() {
            app.write_startup_notice(stored_key_unavailable_notice())
                .map_err(BootstrapError::Application)?;
        }
        write_recording_notice(app, providers.recording_path()).map_err(BootstrapError::Application)?;
        write_config_diagnostics(app, &config_diagnostics).map_err(BootstrapError::Application)?;

        match prompt_history {
            PromptHistoryStartup::Unavailable => {
                app.write_startup_notice(SemanticNotice::new(
                    "history",
                    NoticeTone::Warning,
                    "durable prompt history unavailable",
                ))
                .map_err(BootstrapError::Application)?;
            }
            PromptHistoryStartup::Available => {
                if let Err(error) = app.load_prompt_history() {
                    app.disable_prompt_history_writes();
                    app.write_startup_notice(SemanticNotice::new(
                        "history",
                        NoticeTone::Warning,
                        format!("failed to load durable prompt history ({error})"),
                    ))
                    .map_err(BootstrapError::Application)?;
                }
            }
        }

        if !resume_requested {
            app.begin_fresh_persisted_session()
                .await
                .map_err(BootstrapError::Application)?;
            app.enable_session_stores();
            app.sync_terminal_title();
        }
        match staged_resume {
            ResumeViewStage::None => {}
            ResumeViewStage::Ready(entry_id) => app
                .publish_staged_resume_view(entry_id)
                .map_err(BootstrapError::Application)?,
        }
        app.request_first_frame();
        Ok(pending_skills)
    }
}

/// A skills discovery still running after the first frame was requested.
///
/// Settling it once it finishes requires the same resume-gated notices
/// [`AppBootstrapRuntime::bootstrap`] writes when discovery finishes before
/// the first frame would otherwise wait on it; see [`install_discovered_skills`].
pub struct PendingSkills {
    task: BackgroundTask<LoadedSkills>,
    resume_requested: bool,
}

impl PendingSkills {
    /// Installs the discovery and writes its notices once it finishes.
    ///
    /// Returns the task unchanged in `Ok(Some(..))` while it is still
    /// running.
    pub fn poll<App, McpRuntime>(self, app: &mut App) -> Result<Option<Self>, App::Error>
    where
        App: BootstrapApplication<McpRuntime>,
    {
        let resume_requested = self.resume_requested;
        match self.task.try_take() {
            Ok(loaded) => {
                install_discovered_skills(app, loaded, resume_requested)?;
                Ok(None)
            }
            Err(task) => Ok(Some(Self { task, resume_requested })),
        }
    }

    /// Blocks until the discovery finishes, then installs it.
    ///
    /// For hosts that have not yet wired a per-tick poll of [`poll`]: joins
    /// rather than leaving discovery results unapplied.
    pub fn join<App, McpRuntime>(self, app: &mut App) -> Result<(), App::Error>
    where
        App: BootstrapApplication<McpRuntime>,
    {
        install_discovered_skills(app, self.task.join(), self.resume_requested)
    }

    /// Joins the discovery thread without installing its result.
    ///
    /// Called on quit, suspend, and restart: a half-finished skill catalog
    /// is no longer useful once the session is tearing down or handing the
    /// terminal to another process, but the discovery thread still owns
    /// filesystem handles and must be joined, never abandoned, before
    /// terminal input ownership is released. `BackgroundTask`'s own `Drop`
    /// already joins rather than detaches; this method names that seam so
    /// quit/suspend/restart paths have a single, explicit place to call it.
    pub fn join_for_shutdown(self) {
        drop(self.task);
    }
}

/// Installs a completed skills discovery and writes its startup notices.
fn install_discovered_skills<App, McpRuntime>(
    app: &mut App,
    loaded: LoadedSkills,
    resume_requested: bool,
) -> Result<(), App::Error>
where
    App: BootstrapApplication<McpRuntime>,
{
    let skill_diagnostics = loaded.diagnostics.clone();
    let skill_count = loaded.skills.len();
    app.install_skills(loaded);
    if !resume_requested {
        write_session_assembly_notice(app, Some(skill_count))?;
    }
    if let Some(detail) = trogonai_harness_skills::diagnostic_summary(&skill_diagnostics, None) {
        app.claim_context_notice(&detail)?;
        write_collapsed_notice(
            app,
            "skills",
            &format!(
                "{} discovery issue{}; some skills may be missing",
                skill_diagnostics.len(),
                if skill_diagnostics.len() == 1 { "" } else { "s" }
            ),
            &detail,
        )?;
    }
    Ok(())
}

fn write_session_assembly_notice<App, McpRuntime>(app: &mut App, skill_count: Option<usize>) -> Result<(), App::Error>
where
    App: BootstrapApplication<McpRuntime>,
{
    let tool_names = app.session_assembly_tool_names();
    let tool_name_refs: Vec<&str> = tool_names.iter().map(String::as_str).collect();
    let mcp_servers = app.session_assembly_mcp_servers();
    let body = write_session_assembly_body(SessionAssemblyFacts {
        provider: &app.session_assembly_provider_label(),
        model: &app.session_assembly_model(),
        effort: &app.session_assembly_effort_label(),
        system_prompt_bytes: app.session_assembly_system_prompt_bytes(),
        tool_names: &tool_name_refs,
        skill_count,
        mcp_servers: &mcp_servers,
    });
    app.append_full_detail_record(SemanticNotice::new("session", NoticeTone::Neutral, body).only_in_full())
}

fn write_collapsed_notice<App, McpRuntime>(
    app: &mut App,
    topic: &str,
    summary: &str,
    detail: &str,
) -> Result<(), App::Error>
where
    App: BootstrapApplication<McpRuntime>,
{
    app.write_startup_notice(SemanticNotice::new(
        topic,
        NoticeTone::Neutral,
        format!("{summary} (ctrl+o to view)"),
    ))?;
    app.write_startup_notice(SemanticNotice::new(topic, NoticeTone::Neutral, detail).only_in_full())
}

fn write_recording_notice<App, McpRuntime>(app: &mut App, path: Option<String>) -> Result<(), App::Error>
where
    App: BootstrapApplication<McpRuntime>,
{
    let Some(path) = path else {
        return Ok(());
    };
    app.write_startup_notice(SemanticNotice::new(
        "recording",
        NoticeTone::Warning,
        format!("visual terminal capture: {path}\nvisible terminal content, including typed prompt text, is recorded"),
    ))
}

fn write_config_diagnostics<App, McpRuntime>(
    app: &mut App,
    diagnostics: &[trogonai_harness_config::ConfigDiagnostic],
) -> Result<(), App::Error>
where
    App: BootstrapApplication<McpRuntime>,
{
    let mut lines = Vec::new();
    for diagnostic in diagnostics.iter().filter(|diagnostic| diagnostic.reports_at_startup()) {
        lines.push(format!(
            "{}: {}{}",
            diagnostic.layer(),
            diagnostic.cause(),
            diagnostic.metadata()
        ));
    }
    if lines.is_empty() {
        return Ok(());
    }
    let count = lines.len();
    write_collapsed_notice(
        app,
        "config",
        &format!("{count} configuration issue{}", if count == 1 { "" } else { "s" }),
        &lines.join("\n"),
    )
}

/// Builds the warning emitted when the platform credential store is unavailable.
#[must_use]
pub fn stored_key_unavailable_notice() -> SemanticNotice {
    SemanticNotice::new(
        "keychain",
        NoticeTone::Warning,
        format!("trogonai-agent could not access {STORED_KEY_BACKEND_LABEL}. Continuing without an API key."),
    )
}

#[cfg(test)]
#[path = "app_bootstrap_runtime_tests.rs"]
mod tests;
