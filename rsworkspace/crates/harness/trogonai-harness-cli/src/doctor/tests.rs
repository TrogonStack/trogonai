//! Unit tests for the `doctor` module.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, MapEnvironment, NoEnvironment};
use trogonai_harness_session::doctor::Inspection;
use trogonai_harness_session::layout::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::store_types::DoctorInspectionOptions;
use trogonai_harness_session::writable::SessionHost;

use super::*;

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(3);
    }
}

#[derive(Debug)]
struct NoMigration;

#[async_trait]
impl MigrationSettings for NoMigration {
    async fn for_workspace(
        &self,
        _workspace_root: &SessionWorkspaceRoot,
    ) -> trogonai_harness_session::durable_state::DurableSessionPreferences {
        trogonai_harness_session::durable_state::DurableSessionPreferences::new(
            trogonai_harness_types::ModelId::new("r-model").expect("a model name"),
        )
    }
}

struct Harness {
    clock: Arc<dyn trogonai_harness_host::Clock>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    pub fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

fn empty_store() -> SessionStore {
    SessionStore::new(
        SessionsRoot::absent("/home/ada/.trogonai-agent/sessions"),
        SessionWorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        Arc::new(NoMigration),
    )
}

fn diagnostic(kind: DoctorIssueKind) -> DoctorDiagnostic {
    DoctorDiagnostic::new(SessionId::new("session-a").expect("a session id"), kind)
}

#[test]
fn doctor_reports_extra_roots_and_their_source() {
    let mut checks = Vec::new();
    append_tls_roots_check(
        &mut checks,
        Some(ExtraTlsRootsReport {
            variable: "SSL_CERT_FILE",
            path: Path::new("/etc/ssl/proxy-ca.pem"),
            certificates: 2,
        }),
    );
    append_tls_roots_check(&mut checks, None);
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].name(), "tls-roots");
    assert_eq!(checks[0].status(), CheckStatus::Ok);
    assert_eq!(
        checks[0].detail(),
        "bundled public roots plus 2 extra roots from /etc/ssl/proxy-ca.pem (SSL_CERT_FILE)"
    );
    assert_eq!(checks[1].detail(), "bundled public roots only");
}

#[test]
fn format_config_presence_names_existing_layers() {
    assert_eq!(
        format_config_presence(true, true),
        "loaded config from ~/.trogonai-agent/settings.json, .trogonai-agent.json"
    );
    assert_eq!(
        format_config_presence(true, false),
        "loaded config from ~/.trogonai-agent/settings.json"
    );
    assert_eq!(
        format_config_presence(false, true),
        "loaded config from .trogonai-agent.json"
    );
}

#[test]
fn mcp_config_diagnostic_maps_only_failures_to_one_doctor_check() {
    let mut checks = Vec::new();
    append_mcp_config_check(&mut checks, &ProfileConfigDiagnostic::Clear);
    assert!(checks.is_empty());

    append_mcp_config_check(
        &mut checks,
        &ProfileConfigDiagnostic::Failed(trogonai_harness_mcp::contract::ProfileConfigError::new(
            "file not found",
        )),
    );
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status(), CheckStatus::Fail);
    assert_eq!(
        checks[0].detail(),
        "failed to load ~/.trogonai-agent/mcp.json: file not found"
    );
}

#[test]
fn config_check_handles_user_and_workspace_config_files_together() {
    let files = MemoryFileSystem::new()
        .with_file("/home/ada/.trogonai-agent/settings.json", "{}")
        .with_file("/projects/trogonai/.trogonai-agent.json", "{}");
    let paths = ConfigPaths::in_home("/home/ada", "/projects/trogonai").expect("valid paths");

    let mut checks = Vec::new();
    futures_executor::block_on(append_config_check(&mut checks, &files, &paths, &[]));

    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status(), CheckStatus::Ok);
    assert_eq!(
        checks[0].detail(),
        "loaded config from ~/.trogonai-agent/settings.json, .trogonai-agent.json"
    );
}

#[test]
fn config_check_does_not_claim_rejected_user_settings_loaded() {
    let files = MemoryFileSystem::new().with_file("/home/ada/.trogonai-agent/settings.json", "{}");
    let paths = ConfigPaths::in_home("/home/ada", "/projects/trogonai").expect("valid paths");
    let diagnostics = vec![ConfigDiagnostic::new(
        ConfigLayer::User,
        ConfigDiagnosticCause::MalformedSettings,
    )];

    let mut checks = Vec::new();
    futures_executor::block_on(append_config_check(&mut checks, &files, &paths, &diagnostics));

    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status(), CheckStatus::Warn);
    assert_eq!(
        checks[0].detail(),
        "no config files found; using defaults and env overrides"
    );
}

#[test]
fn doctor_startup_check_fails_when_the_provider_has_no_model_to_run() {
    let mut settings = trogonai_harness_config::settings::Settings::new();
    settings.provider = Some(trogonai_harness_types::ProviderId::Codex);
    settings.max_agent_steps = Some(MaxAgentSteps::from_count(7));
    let mut checks = Vec::new();

    let (model, _, agent_step_limit) = append_resolved_startup_check(
        &mut checks,
        &NoEnvironment,
        &settings,
        "default/model",
        MaxAgentSteps::from_count(25),
    );
    assert_eq!(model, "");
    assert_eq!(agent_step_limit, 7);
    assert_eq!(checks[0].name(), "startup");
    assert_eq!(checks[0].status(), CheckStatus::Fail);
    assert!(
        checks[0].detail().starts_with("no Codex model is selected;"),
        "{}",
        checks[0].detail()
    );

    let (model, ..) = append_resolved_startup_check(
        &mut checks,
        &MapEnvironment::new().with("TROGONAI_AGENT_MODEL", "gpt-env"),
        &settings,
        "default/model",
        MaxAgentSteps::from_count(25),
    );
    assert_eq!(model, "gpt-env");
    assert_eq!(checks[1].status(), CheckStatus::Ok);

    settings
        .models
        .set(
            trogonai_harness_types::ProviderId::Codex,
            trogonai_harness_config::settings_patch::SettingsModel::new("gpt-saved").expect("a model"),
        )
        .expect("room for a model");
    let (model, ..) = append_resolved_startup_check(
        &mut checks,
        &NoEnvironment,
        &settings,
        "default/model",
        MaxAgentSteps::from_count(25),
    );
    assert_eq!(model, "gpt-saved");
    assert_eq!(checks[2].status(), CheckStatus::Ok);
}

#[test]
fn session_count_check_preserves_empty_and_latest_details() {
    let mut checks = Vec::new();
    append_sessions_count_check(&mut checks, 0, None);
    assert_eq!(checks[0].detail(), "no saved sessions yet");

    let mut checks = Vec::new();
    let id = SessionId::new("session-a").expect("a session id");
    append_sessions_count_check(&mut checks, 3, Some(id));
    assert_eq!(checks[0].detail(), "3 saved session(s); latest=session-a");
}

#[test]
fn bounded_doctor_warnings_use_existing_check_stream() {
    let mut checks = Vec::new();
    append_session_diagnostics_truncated_check(&mut checks, 1);
    assert_eq!(
        checks[0].detail(),
        "session diagnostics truncated after 1 session directory to keep doctor bounded"
    );

    let mut checks = Vec::new();
    append_session_diagnostics_truncated_check(&mut checks, 5);
    assert_eq!(
        checks[0].detail(),
        "session diagnostics truncated after 5 session directories to keep doctor bounded"
    );
}

#[test]
fn session_doctor_renders_precise_watermark_and_compaction_diagnostics() {
    let store = empty_store();
    let harness = Harness::new();
    let host = harness.host();
    let cleanup_root = SessionsRoot::absent("/home/ada/.trogonai-agent/sessions");
    let inspection = Inspection {
        options: DoctorInspectionOptions::default(),
        host: &host,
    };
    let sessions = SessionDiagnostics {
        store: &store,
        inspection: &inspection,
        cleanup_root: &cleanup_root,
    };

    let diagnostics = vec![
        diagnostic(DoctorIssueKind::CommitWatermarkMismatched).with_bytes(10),
        diagnostic(DoctorIssueKind::CanonicalLogCompactionOverdue)
            .with_bytes(1024)
            .with_growth(1024, 4),
        diagnostic(DoctorIssueKind::AuthorityTransitionPending),
    ];

    let mut checks = Vec::new();
    futures_executor::block_on(append_session_diagnostic_checks(&mut checks, &sessions, &diagnostics));

    assert_eq!(checks.len(), 3);
    assert_eq!(checks[0].status(), CheckStatus::Fail);
    assert!(checks[0].detail().contains("commit_watermark_mismatched bytes=10"));
    assert!(
        checks[0]
            .detail()
            .contains("run trogonai-agent session recover session-a")
    );

    assert_eq!(checks[1].status(), CheckStatus::Warn);
    assert!(checks[1].detail().contains("canonical_log_compaction_overdue"));
    assert!(checks[1].detail().contains("growth_bytes=1024"));
    assert!(checks[1].detail().contains("growth_frames=4"));

    assert_eq!(checks[2].status(), CheckStatus::Warn);
    assert!(
        checks[2]
            .detail()
            .contains("authority_transition_pending report_only=true")
    );
}

#[test]
fn a_staged_leftover_that_cannot_be_removed_is_reported_as_report_only() {
    let store = empty_store();
    let harness = Harness::new();
    let host = harness.host();
    let cleanup_root = SessionsRoot::absent("/home/ada/.trogonai-agent/sessions");
    let inspection = Inspection {
        options: DoctorInspectionOptions::default(),
        host: &host,
    };
    let sessions = SessionDiagnostics {
        store: &store,
        inspection: &inspection,
        cleanup_root: &cleanup_root,
    };
    let leftovers = vec![trogonai_harness_host::LeafName::new("creating+abc").expect("a plain name")];

    let mut checks = Vec::new();
    futures_executor::block_on(append_staged_leftover_checks(&mut checks, &sessions, &leftovers));

    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status(), CheckStatus::Warn);
    assert!(
        checks[0]
            .detail()
            .contains("staged session creating+abc: leftover from a start that died; report_only=true")
    );
}

#[test]
fn has_git_metadata_detects_git_file_or_directory() {
    let files = MemoryFileSystem::new().with_directory("/projects/trogonai/.git");
    assert!(futures_executor::block_on(has_git_metadata(
        &files,
        Path::new("/projects/trogonai")
    )));

    let files = MemoryFileSystem::new();
    assert!(!futures_executor::block_on(has_git_metadata(
        &files,
        Path::new("/projects/trogonai")
    )));
}

#[test]
fn command_in_path_checks_explicit_path_entries() {
    let environment = MapEnvironment::new().with("PATH", "/usr/bin:/opt/gh/bin");
    let files = MemoryFileSystem::new().with_file("/opt/gh/bin/gh", "");

    assert!(futures_executor::block_on(command_in_path(&environment, &files, "gh")));

    let empty_environment = NoEnvironment;
    assert!(!futures_executor::block_on(command_in_path(
        &empty_environment,
        &files,
        "gh"
    )));
}
