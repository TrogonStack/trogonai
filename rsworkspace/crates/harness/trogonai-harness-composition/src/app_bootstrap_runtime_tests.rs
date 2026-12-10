use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_auth::StoredKeyReadStatus;
use trogonai_harness_config::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use trogonai_harness_config::layers::ConfigSource;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_skills::{InvalidMetadataCause, SkillDiagnostic, SkillDiagnosticCause, SkillDiagnosticScope};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_types::{NoticeVisibility, ReasoningEffort};
use trogonai_harness_workspace::{WorkspaceAccess, WorkspaceRoot};

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Providers {
    fail_bootstrap: bool,
    skill_diagnostic: bool,
    config_diagnostics: bool,
    events: Vec<&'static str>,
    /// Simulates a slow SecretStore round trip inside bootstrap.
    secret_store_delay: std::time::Duration,
    /// Simulates slow skill discovery on the workspace filesystem.
    skill_discovery_delay: std::time::Duration,
}

#[async_trait(?Send)]
impl CapabilityProviders for Providers {
    type McpRuntime = &'static str;
    type Error = &'static str;

    async fn bootstrap_interactive_app(&mut self, _: BootstrapConfig<'_>) -> Result<StartupState, Self::Error> {
        self.events.push("bootstrap");
        if !self.secret_store_delay.is_zero() {
            std::thread::sleep(self.secret_store_delay);
        }
        if self.fail_bootstrap {
            return Err("layout");
        }
        let mut state = startup_state();
        if self.config_diagnostics {
            state.config_diagnostics = vec![
                ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::MalformedSettings),
                ConfigDiagnostic::new(ConfigLayer::Project, ConfigDiagnosticCause::SettingsTooLarge),
            ];
        }
        Ok(state)
    }

    async fn load_mcp_runtime(&mut self) -> Result<Self::McpRuntime, Self::Error> {
        self.events.push("load_mcp");
        Ok("mcp")
    }

    fn load_skills(&mut self, workspace_root: &Path) -> BackgroundTask<LoadedSkills> {
        assert_eq!(workspace_root, Path::new("/workspace"));
        self.events.push("load_skills");
        let diagnostic = self.skill_diagnostic;
        let delay = self.skill_discovery_delay;
        let discover = move || LoadedSkills {
            dir: PathBuf::from("/skills"),
            diagnostics: if diagnostic {
                vec![SkillDiagnostic::new(
                    PathBuf::from("/skills/hostile\npath/body-sentinel"),
                    trogonai_harness_skills::SkillSource::GlobalTrogonai,
                    SkillDiagnosticScope::Candidate,
                    SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MissingName),
                )]
            } else {
                Vec::new()
            },
            ..LoadedSkills::default()
        };
        if delay.is_zero() {
            BackgroundTask::ready(discover())
        } else {
            BackgroundTask::spawn(move || {
                std::thread::sleep(delay);
                discover()
            })
        }
    }

    fn welcome_message(&mut self, _: &str) -> String {
        self.events.push("welcome");
        "welcome\n".to_owned()
    }
}

#[derive(Default)]
struct App {
    resume: bool,
    onboarding: bool,
    selected_model: String,
    effort_label: String,
    events: Vec<String>,
    notices: Vec<SemanticNotice>,
    full_detail_records: Vec<SemanticNotice>,
    failed: usize,
    first_frame: bool,
    suspend_io: bool,
    missing_resume: bool,
    fail_fresh: bool,
    /// When set, records the instant `request_first_frame` fires.
    first_frame_at: Option<std::time::Instant>,
}

impl App {
    fn installed_skills(&self) -> bool {
        self.events.iter().any(|event| event.starts_with("install_skills:"))
    }
}

#[async_trait(?Send)]
impl BootstrapApplication<&'static str> for App {
    type Error = &'static str;

    fn install_startup_state(&mut self, state: StartupState) -> Result<(), Self::Error> {
        self.selected_model = state.selected_model;
        self.effort_label = state.effort.label().to_owned();
        self.events.push("install_state".into());
        Ok(())
    }

    fn requested_resume(&self) -> bool {
        self.resume
    }

    fn auth_needs_onboarding(&self) -> bool {
        self.onboarding
    }

    fn stored_key_unavailable(&self) -> bool {
        false
    }

    fn open_auth_onboarding(&mut self) -> Result<(), Self::Error> {
        self.events.push("onboarding".into());
        Ok(())
    }

    fn start_theme_monitor(&mut self) -> Result<(), Self::Error> {
        self.events.push("theme".into());
        Ok(())
    }

    fn initialize_prompt_history(&mut self, _: bool, _: bool) -> Result<PromptHistoryStartup, Self::Error> {
        Ok(PromptHistoryStartup::Available)
    }

    fn initialize_persistence(&mut self, required: bool) -> Result<(), Self::Error> {
        self.events.push(format!("persistence:{required}"));
        Ok(())
    }

    async fn stage_requested_resume_view(&mut self) -> ResumeViewStage {
        if self.suspend_io {
            self.events.push("resume_stage_pending".into());
            suspend_once().await;
        }
        self.events.push("resume_stage".into());
        if self.missing_resume {
            ResumeViewStage::None
        } else {
            ResumeViewStage::Ready(7)
        }
    }

    fn install_mcp_runtime(&mut self, runtime: &'static str) {
        self.events.push(format!("install_{runtime}"));
    }

    fn install_skills(&mut self, loaded: LoadedSkills) {
        self.events.push(format!("install_skills:{}", loaded.diagnostics.len()));
    }

    fn write_startup_transcript(&mut self, text: &str) -> Result<(), Self::Error> {
        self.events.push(format!("transcript:{text}"));
        Ok(())
    }

    fn claim_context_notice(&mut self, _: &str) -> Result<(), Self::Error> {
        self.events.push("claim_context".into());
        Ok(())
    }

    fn write_startup_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.events.push(format!("notice:{}", notice.topic));
        self.notices.push(notice);
        Ok(())
    }

    fn append_full_detail_record(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.events.push(format!("full_detail:{}", notice.topic));
        self.full_detail_records.push(notice);
        Ok(())
    }

    fn session_assembly_provider_label(&self) -> String {
        "gateway".to_owned()
    }

    fn session_assembly_model(&self) -> String {
        self.selected_model.clone()
    }

    fn session_assembly_effort_label(&self) -> String {
        self.effort_label.clone()
    }

    fn load_prompt_history(&mut self) -> Result<(), Self::Error> {
        self.events.push("history".into());
        Ok(())
    }

    fn disable_prompt_history_writes(&mut self) {
        self.events.push("history_disabled".into());
    }

    async fn begin_fresh_persisted_session(&mut self) -> Result<(), Self::Error> {
        if self.suspend_io {
            self.events.push("begin_fresh_pending".into());
            suspend_once().await;
        }
        self.events.push("begin_fresh".into());
        if self.fail_fresh {
            Err("fresh persistence")
        } else {
            Ok(())
        }
    }

    fn enable_session_stores(&mut self) {
        self.events.push("enable_stores".into());
    }

    fn sync_terminal_title(&mut self) {
        self.events.push("title:v0.2.10-test | workspace".into());
    }

    fn publish_staged_resume_view(&mut self, entry_id: u32) -> Result<(), Self::Error> {
        self.events.push(format!("resume_publish:{entry_id}"));
        Ok(())
    }

    fn request_first_frame(&mut self) {
        self.first_frame = true;
        self.first_frame_at = Some(std::time::Instant::now());
        self.events.push("first_frame".into());
    }

    fn bootstrap_failed(&mut self) {
        self.failed += 1;
    }
}

async fn suspend_once() {
    let mut suspended = false;
    std::future::poll_fn(|cx| {
        if suspended {
            std::task::Poll::Ready(())
        } else {
            suspended = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

fn config() -> BootstrapConfig<'static> {
    BootstrapConfig {
        footer_rows: 4,
        default_model: "default-model",
        default_agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps::from_count(24),
        trogonai_version: "0.2.10-test",
        record_requested: false,
    }
}

fn startup_state() -> StartupState {
    StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: WorkspaceRoot::new("/workspace").unwrap(),
        workspace_access: WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: true,
        session_titles: true,
        stored_key_status: StoredKeyReadStatus::NotFound,
        active_provider: trogonai_harness_types::ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: "rust-model-x".to_owned(),
        configured_model: "configured-model".to_owned(),
        model_source: ConfigSource::ProcessOverride,
        permission_mode: PermissionMode::Auto,
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            trogonai_harness_types::ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).unwrap(),
        ),
        yolo_acknowledged: false,
        permission_rules: PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: trogonai_harness_config::steps::MaxAgentSteps::from_count(19),
        subagent_step_limit: Default::default(),
        turn_tokens: Default::default(),
        running_subagent_limit: Default::default(),
        session_tokens: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: OutputLimit::resolved(Some(131_072)),
        context_limits: trogonai_harness_config::context_limits::Limits::default(),
        context_enabled: false,
        fast_mode: true,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: false,
        update_channel: trogonai_harness_types::Channel::Dev,
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: true,
        config_diagnostics: Vec::new(),
        effort: "high".parse::<ReasoningEffort>().unwrap(),
        first_call_tool_choice: ToolChoice::None,
        statusline_context: false,
        statusline_session: false,
        statusline_workspace: false,
        statusline_plan: false,
        notification_turn_end: false,
        notification_attention_required: false,
        notification_max: false,
        theme: None,
        theme_monitor_enabled: false,
        skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities::default(),
        language_servers: None,
        language_server_timings: Default::default(),
    }
}

#[test]
fn fresh_startup_installs_capabilities_before_session_and_first_frame() {
    let mut app = App::default();
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    assert_eq!(providers.events, ["bootstrap", "load_mcp", "welcome", "load_skills"]);
    assert_eq!(
        &app.events[app.events.len() - 4..],
        [
            "begin_fresh",
            "enable_stores",
            "title:v0.2.10-test | workspace",
            "first_frame"
        ]
    );
    assert!(app.first_frame);
    assert_eq!(app.failed, 0);
}

#[test]
fn requested_resume_is_staged_before_loading_and_published_after_notices() {
    let mut app = App {
        resume: true,
        ..App::default()
    };
    let mut providers = Providers {
        skill_diagnostic: true,
        ..Providers::default()
    };

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    let stage = app.events.iter().position(|event| event == "resume_stage").unwrap();
    let notice = app.events.iter().rposition(|event| event == "notice:skills").unwrap();
    let publish = app.events.iter().position(|event| event == "resume_publish:7").unwrap();
    assert!(stage < notice && notice < publish);
    assert!(!app.events.iter().any(|event| event.starts_with("transcript:")));
    assert!(!app.events.iter().any(|event| event == "begin_fresh"));
    assert_eq!(app.notices[0].visibility, NoticeVisibility::CompactAndFull);
    assert_eq!(app.notices[1].visibility, NoticeVisibility::FullOnly);
}

#[test]
fn onboarding_opens_before_the_first_frame() {
    let mut app = App {
        onboarding: true,
        ..App::default()
    };
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    let onboarding = app.events.iter().position(|event| event == "onboarding").unwrap();
    let frame = app.events.iter().position(|event| event == "first_frame").unwrap();
    assert!(onboarding < frame);
}

#[test]
fn dependency_failure_releases_partially_initialized_application_state() {
    let mut app = App::default();
    let mut providers = Providers {
        fail_bootstrap: true,
        ..Providers::default()
    };

    assert!(matches!(
        block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config(),)),
        Err(BootstrapError::Dependency("layout"))
    ));
    assert_eq!(app.failed, 1);
    assert!(!app.first_frame);
}

#[test]
fn suspended_resume_admission_finishes_before_capabilities_and_publication() {
    let mut app = App {
        resume: true,
        suspend_io: true,
        ..App::default()
    };
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    let position = |event: &str| app.events.iter().position(|item| item == event).unwrap();
    assert!(position("persistence:true") < position("resume_stage_pending"));
    assert!(position("resume_stage_pending") < position("resume_stage"));
    assert!(position("resume_stage") < position("install_mcp"));
    assert!(position("install_mcp") < position("resume_publish:7"));
    assert!(position("resume_publish:7") < position("first_frame"));
    assert!(!app.events.iter().any(|event| event == "begin_fresh"));
    assert_eq!(app.failed, 0);
}

#[test]
fn missing_resume_after_suspended_admission_does_not_start_a_fresh_session() {
    let mut app = App {
        resume: true,
        suspend_io: true,
        missing_resume: true,
        ..App::default()
    };
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    assert!(app.first_frame);
    assert!(!app.events.iter().any(|event| event == "begin_fresh"));
    assert!(!app.events.iter().any(|event| event.starts_with("resume_publish:")));
    assert_eq!(app.failed, 0);
}

#[test]
fn suspended_fresh_session_failure_releases_resources_before_any_first_frame() {
    let mut app = App {
        suspend_io: true,
        fail_fresh: true,
        ..App::default()
    };
    let mut providers = Providers::default();

    assert!(matches!(
        block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config(),)),
        Err(BootstrapError::Application("fresh persistence"))
    ));

    assert_eq!(app.failed, 1);
    assert!(!app.first_frame);
    assert_eq!(app.events.last().unwrap(), "begin_fresh");
    assert!(app.events.iter().any(|event| event == "begin_fresh_pending"));
    assert!(!app.events.iter().any(|event| event == "enable_stores"));
}

#[test]
fn fresh_startup_records_a_full_only_session_assembly_record() {
    let mut app = App::default();
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    assert_eq!(app.full_detail_records.len(), 1);
    let record = &app.full_detail_records[0];
    assert_eq!(record.topic, "session");
    assert_eq!(record.tone, NoticeTone::Neutral);
    assert_eq!(record.visibility, NoticeVisibility::FullOnly);
    assert!(record.body.contains("provider: gateway"));
    assert!(record.body.contains("model: rust-model-x"));
    assert!(record.body.contains("effort: high"));
    assert!(record.body.contains("skills: 0 in catalog"));
    assert!(record.body.contains("mcp: none"));
    assert!(app.events.iter().any(|event| event.starts_with("transcript:")));
    assert!(!app.notices.iter().any(|notice| notice.topic == "session"));
}

#[test]
fn requested_resume_skips_the_session_assembly_record() {
    let mut app = App {
        resume: true,
        ..App::default()
    };
    let mut providers = Providers::default();

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    assert!(app.full_detail_records.is_empty());
}

#[test]
fn skill_and_config_diagnostics_are_collapsed_with_full_detail() {
    let mut app = App::default();
    let mut providers = Providers {
        skill_diagnostic: true,
        config_diagnostics: true,
        ..Providers::default()
    };

    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();

    assert_eq!(app.notices.len(), 4);
    assert_eq!(
        app.notices[0].body,
        "1 discovery issue; some skills may be missing (ctrl+o to view)"
    );
    assert!(app.notices[1].body.contains("hostile&#x0a;path/body-sentinel"));
    assert_eq!(app.notices[2].body, "2 configuration issues (ctrl+o to view)");
    assert_eq!(
        app.notices[3].body,
        "user: malformed_settings\nproject: settings_too_large"
    );
}

/// First-useful-frame budget for a cold start with no slow host services.
///
/// `bootstrap_inner` performs no real I/O when every provider call
/// resolves immediately in memory, so the whole chain is pure
/// composition. 50ms is generous headroom over the sub-millisecond time
/// this takes in `--release`; it exists to catch an accidental blocking
/// call creeping into the bootstrap chain, not to characterize hardware.
const WARM_STARTUP_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

#[test]
fn warm_startup_with_fast_providers_meets_the_first_frame_budget() {
    let mut app = App::default();
    let mut providers = Providers::default();

    let start = std::time::Instant::now();
    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();
    let elapsed = app.first_frame_at.expect("first frame requested") - start;
    eprintln!("warm_startup_with_fast_providers_meets_the_first_frame_budget: {elapsed:?}");

    assert!(
        elapsed <= WARM_STARTUP_BUDGET,
        "warm startup took {elapsed:?}, budget is {WARM_STARTUP_BUDGET:?}"
    );
}

/// First-useful-frame budget for a cold start with slow skill discovery.
///
/// `load_skills` now returns a background task rather than an awaited
/// value, so `request_first_frame` no longer waits on it: before this
/// change, this measured at least the full injected delay (observed
/// ~80ms+ for an 80ms injected delay); it now meets the same budget as
/// the warm path, with skills installed moments later once the
/// background discovery finishes.
#[test]
fn cold_startup_with_slow_skill_discovery_meets_the_first_frame_budget() {
    let skill_discovery_delay = std::time::Duration::from_millis(80);

    let mut app = App::default();
    let mut providers = Providers {
        skill_discovery_delay,
        ..Providers::default()
    };

    let start = std::time::Instant::now();
    let pending = block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();
    let elapsed = app.first_frame_at.expect("first frame requested") - start;
    eprintln!("cold_startup_with_slow_skill_discovery_meets_the_first_frame_budget: {elapsed:?}");

    assert!(
        elapsed <= WARM_STARTUP_BUDGET,
        "first frame took {elapsed:?} despite deferred skill discovery, budget is {WARM_STARTUP_BUDGET:?}"
    );
    let pending = pending.expect("skill discovery was still running when first frame fired");
    assert!(
        !app.installed_skills(),
        "skills must not install before discovery finishes"
    );
    pending.join(&mut app).expect("settling deferred skills");
    assert!(app.installed_skills(), "skills must install once discovery finishes");
}

/// Not a product-decision block: a scoped, flagged follow-up.
#[test]
fn cold_startup_with_slow_secret_store_still_blocks_first_frame_pending_credential_deferral() {
    let secret_store_delay = std::time::Duration::from_millis(80);

    let mut app = App::default();
    let mut providers = Providers {
        secret_store_delay,
        ..Providers::default()
    };

    let start = std::time::Instant::now();
    block_on(AppBootstrapRuntime::bootstrap(&mut app, &mut providers, config())).unwrap();
    let elapsed = app.first_frame_at.expect("first frame requested") - start;
    eprintln!(
        "cold_startup_with_slow_secret_store_still_blocks_first_frame_pending_credential_deferral: {elapsed:?} (injected {secret_store_delay:?})"
    );

    assert!(
        elapsed >= secret_store_delay,
        "first frame fired after {elapsed:?}, expected at least the full \
             injected SecretStore delay of {secret_store_delay:?}: credential \
             resolution is not yet deferred at this seam"
    );
}

/// Quit, suspend, and restart all tear down through the same path: drop
/// or explicitly join whatever startup worker is still outstanding
/// before giving up terminal input ownership. A still-running discovery
/// thread must finish and be joined, never abandoned, even when the
/// session never waits on its result.
#[test]
fn quitting_while_skill_discovery_is_still_running_joins_the_thread_before_releasing_ownership() {
    let observed = Arc::new(AtomicBool::new(false));
    let observed_in_thread = Arc::clone(&observed);
    let task = BackgroundTask::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        observed_in_thread.store(true, Ordering::Release);
        LoadedSkills::default()
    });
    let pending = PendingSkills {
        task,
        resume_requested: false,
    };

    assert!(
        !observed.load(Ordering::Acquire),
        "discovery must still be in flight when the quit path runs"
    );
    pending.join_for_shutdown();
    assert!(
        observed.load(Ordering::Acquire),
        "quit must join the discovery thread rather than abandon it, \
             a filesystem walk cannot be cancelled mid-flight"
    );
}
