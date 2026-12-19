//! Workspace and profile diagnostics for `trogonai-agent doctor`.
//!
//! The caller owns startup discovery and storage lifetimes. [`collect`] receives discovered
//! [`ConfigPaths`], loaded [`DetailedSettings`], an open [`SessionStore`], and a
//! [`CredentialResolver`] so diagnostics use the same state as the command being diagnosed.

mod constants;

use std::path::{Path, PathBuf};

use constants::DEFAULT_SESSION_DIAGNOSTICS_LIMIT;
use trogonai_harness_agent::startup_state::{configured_provider_selection, model_env_override};
use trogonai_harness_auth::configured_credentials::credential_remedy;
use trogonai_harness_auth::{AuthStatus, CredentialResolver, MissingHelpSurface};
use trogonai_harness_config::detailed::DetailedSettings;
use trogonai_harness_config::diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
use trogonai_harness_config::paths::ConfigPaths;
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::{CancelToken, Environment, FileSystem};
use trogonai_harness_mcp::contract::ProfileConfigDiagnostic;
use trogonai_harness_output::doctor::{Check, CheckStatus};
use trogonai_harness_session::doctor::{Inspection, cleanup_for_doctor, remove_staged_leftover};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::{DoctorDiagnostic, DoctorIssueKind};
use trogonai_harness_types::SessionId;

/// The seams `collect` reads the world and the profile's credential through.
pub struct DoctorSeams<'a> {
    /// Where `TROGONAI_AGENT_MODEL`, `TROGONAI_AGENT_PERMISSION_MODE`, `TROGONAI_AGENT_MAX_AGENT_STEPS`,
    /// `TROGONAI_AGENT_MAX_TURN_TOKENS` and `PATH` are read from.
    pub environment: &'a dyn Environment,
    /// Where config files and git metadata are looked for.
    pub files: &'a dyn FileSystem,
    /// How a caller stops a credential resolution that is taking too long.
    pub cancel: &'a CancelToken,
    /// What would answer if a turn asked for a credential right now.
    pub credentials: &'a CredentialResolver<'a>,
    /// The extra TLS roots this process trusts, when a variable named some.
    pub extra_tls_roots: Option<ExtraTlsRootsReport<'a>>,
}

/// Extra certificate authorities trusted beside the bundled public roots.
///
/// Only a usable file reaches doctor: one that is not usable fails startup.
#[derive(Debug, Clone, Copy)]
pub struct ExtraTlsRootsReport<'a> {
    /// The variable that named the file.
    pub variable: &'a str,
    /// The file the roots were read from.
    pub path: &'a Path,
    /// How many certificates it held.
    pub certificates: usize,
}

/// What `collect` reads the saved sessions through.
pub struct SessionDiagnostics<'a> {
    /// The already-open store the profile's sessions live under.
    pub store: &'a SessionStore,
    /// The checks this crate cannot make itself, and what a walk over a
    /// session's directory reads the rest of the world through.
    pub inspection: &'a Inspection<'a>,
    /// The writable root a cleanup candidate is swept through.
    ///
    /// Separate from `store`'s own root because a store read from does not
    /// keep a handle to home: sweeping a session's leftovers needs a root
    /// opened for writing, which the caller holds and this walk does not.
    pub cleanup_root: &'a SessionsRoot,
}

/// What `trogonai-agent doctor` found, at the moment it was asked.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The directory a turn would be rooted at.
    pub workspace_root: PathBuf,
    /// The model a turn would go to.
    pub model: String,
    /// How trogonai is signed in.
    pub auth: AuthStatus,
    /// What trogonai confirms before doing.
    pub permission_mode: PermissionMode,
    /// How many steps a turn is allowed.
    pub agent_step_limit: usize,
    /// Everything that was looked at.
    pub checks: Vec<Check>,
}

/// Collects one `trogonai-agent doctor` report.
#[allow(clippy::too_many_arguments)]
pub async fn collect(
    workspace_root: &Path,
    paths: &ConfigPaths,
    detailed: &DetailedSettings,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    mcp_config_diagnostic: &ProfileConfigDiagnostic,
    seams: &DoctorSeams<'_>,
    sessions: &SessionDiagnostics<'_>,
) -> Snapshot {
    let mut checks = Vec::new();
    checks.push(Check::new(
        "workspace",
        CheckStatus::Ok,
        format!("using workspace {}", workspace_root.display()),
    ));

    let auth = seams
        .credentials
        .status_snapshot_for_provider(
            Some(detailed.settings.active_provider()),
            detailed.settings.credential_source,
            seams.cancel,
        )
        .await;

    append_config_check(&mut checks, seams.files, paths, &detailed.diagnostics).await;
    append_config_diagnostic_checks(&mut checks, &detailed.diagnostics);
    append_mcp_config_check(&mut checks, mcp_config_diagnostic);
    append_auth_check(
        &mut checks,
        &auth,
        configured_credential_variable(&detailed.settings).as_deref(),
    );
    let (model, permission_mode, agent_step_limit) = append_resolved_startup_check(
        &mut checks,
        seams.environment,
        &detailed.settings,
        default_model,
        default_agent_step_limit,
    );
    append_tls_roots_check(&mut checks, seams.extra_tls_roots);
    append_state_checks(&mut checks, seams.files, sessions).await;
    append_git_check(&mut checks, seams.files, workspace_root).await;
    append_gh_check(&mut checks, seams.environment, seams.files).await;

    Snapshot {
        workspace_root: workspace_root.to_path_buf(),
        model,
        auth,
        permission_mode,
        agent_step_limit,
        checks,
    }
}

async fn append_config_check(
    checks: &mut Vec<Check>,
    files: &dyn FileSystem,
    paths: &ConfigPaths,
    diagnostics: &[ConfigDiagnostic],
) {
    let user_exists = match paths.user_settings() {
        Some(path) => files.exists(&path).await && !config_layer_rejected(diagnostics, ConfigLayer::User),
        None => false,
    };
    let repo_exists =
        files.exists(&paths.workspace_settings()).await && !config_layer_rejected(diagnostics, ConfigLayer::Project);

    if !user_exists && !repo_exists {
        checks.push(Check::new(
            "config",
            CheckStatus::Warn,
            "no config files found; using defaults and env overrides",
        ));
        return;
    }

    checks.push(Check::new(
        "config",
        CheckStatus::Ok,
        format_config_presence(user_exists, repo_exists),
    ));
}

fn config_layer_rejected(diagnostics: &[ConfigDiagnostic], layer: ConfigLayer) -> bool {
    diagnostics.iter().any(|diagnostic| {
        diagnostic.layer() == layer
            && matches!(
                diagnostic.cause(),
                ConfigDiagnosticCause::MalformedSettings
                    | ConfigDiagnosticCause::SettingsTooLarge
                    | ConfigDiagnosticCause::DurablePathUnsafe
                    | ConfigDiagnosticCause::PrivateStatePermissionsUnsupported
                    | ConfigDiagnosticCause::InvalidModelId
                    | ConfigDiagnosticCause::RetiredSkillMatchFuzzy
                    | ConfigDiagnosticCause::InvalidContextLimits
                    | ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities
            )
    })
}

fn format_config_presence(user_exists: bool, repo_exists: bool) -> String {
    let mut out = String::from("loaded config from ");
    let mut first = true;
    if user_exists {
        out.push_str("~/.trogonai-agent/settings.json");
        first = false;
    }
    if repo_exists {
        if !first {
            out.push_str(", ");
        }
        out.push_str(".trogonai-agent.json");
    }
    out
}

fn append_config_diagnostic_checks(checks: &mut Vec<Check>, diagnostics: &[ConfigDiagnostic]) {
    for diagnostic in diagnostics {
        let mut detail = format!(
            "{} config diagnostic: {}",
            diagnostic.layer().label(),
            diagnostic.cause().label()
        );
        diagnostic.write_metadata(&mut detail);
        checks.push(Check::new("config", CheckStatus::Warn, detail));
    }
}

fn append_mcp_config_check(checks: &mut Vec<Check>, diagnostic: &ProfileConfigDiagnostic) {
    let ProfileConfigDiagnostic::Failed(failure) = diagnostic else {
        return;
    };
    checks.push(Check::new(
        "mcp_config",
        CheckStatus::Fail,
        format!("failed to load ~/.trogonai-agent/mcp.json: {}", failure.name()),
    ));
}

/// How to give the selected configured provider its credential, when it
/// reads one: the variable its definition names, or a key saved for it.
fn configured_credential_variable(settings: &trogonai_harness_config::settings::Settings) -> Option<String> {
    let empty = trogonai_harness_config::Registry::default();
    let registry = settings.providers.as_ref().unwrap_or(&empty);
    credential_remedy(settings.active_provider(), registry)
}

fn append_auth_check(checks: &mut Vec<Check>, auth: &AuthStatus, remedy: Option<&str>) {
    let missing = auth.missing_help(MissingHelpSurface::Cli).is_some();
    let status = if missing {
        CheckStatus::Fail
    } else if auth.is_expired() {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    };
    // The provider's own definition says where its credential comes from,
    // so the check can say what to do instead of pointing at the settings file.
    let detail = match remedy {
        Some(remedy) if missing => format!("{} {remedy}", auth.doctor_detail()),
        _ => auth.doctor_detail(),
    };
    checks.push(Check::new("auth", status, detail));
}

fn resolve_permission_mode(environment: &dyn Environment, configured: Option<PermissionMode>) -> PermissionMode {
    let fallback = configured.unwrap_or_default();
    match environment.var("TROGONAI_AGENT_PERMISSION_MODE") {
        Some(raw) => PermissionMode::parse(&raw).unwrap_or(fallback),
        None => fallback,
    }
}

fn resolve_agent_step_limit(
    environment: &dyn Environment,
    default_agent_step_limit: MaxAgentSteps,
    configured: Option<MaxAgentSteps>,
) -> MaxAgentSteps {
    MaxAgentSteps::resolve(
        configured,
        default_agent_step_limit,
        environment.var("TROGONAI_AGENT_MAX_AGENT_STEPS").as_deref(),
    )
}

fn append_resolved_startup_check(
    checks: &mut Vec<Check>,
    environment: &dyn Environment,
    settings: &trogonai_harness_config::settings::Settings,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> (String, PermissionMode, usize) {
    let permission_mode = resolve_permission_mode(environment, settings.permission_mode);
    let agent_step_limit =
        resolve_agent_step_limit(environment, default_agent_step_limit, settings.max_agent_steps).count();
    let run_model = model_env_override(environment);
    let model = match configured_provider_selection(default_model, settings, None, run_model.as_ref()) {
        Ok(selected) => run_model.unwrap_or(selected.model).as_str().to_owned(),
        Err(refusal) => {
            checks.push(Check::new("startup", CheckStatus::Fail, refusal.to_string()));
            return (String::new(), permission_mode, agent_step_limit);
        }
    };

    let mut resolved = format!(
        "resolved model={model}, permission_mode={}, agent_step_limit={agent_step_limit}",
        permission_mode.label()
    );
    let turn_tokens = trogonai_harness_config::MaxTurnTokens::resolve(
        settings.max_turn_tokens,
        trogonai_harness_config::MaxTurnTokens::Unbounded,
        environment.var("TROGONAI_AGENT_MAX_TURN_TOKENS").as_deref(),
    );
    if turn_tokens != trogonai_harness_config::MaxTurnTokens::Unbounded {
        resolved.push_str(&format!(", max_turn_tokens={}", turn_tokens.count()));
    }
    checks.push(Check::new("startup", CheckStatus::Ok, resolved));

    (model, permission_mode, agent_step_limit)
}

fn append_tls_roots_check(checks: &mut Vec<Check>, extra: Option<ExtraTlsRootsReport<'_>>) {
    let detail = match extra {
        None => "bundled public roots only".to_owned(),
        Some(extra) => format!(
            "bundled public roots plus {} extra {} from {} ({})",
            extra.certificates,
            if extra.certificates == 1 { "root" } else { "roots" },
            extra.path.display(),
            extra.variable,
        ),
    };
    checks.push(Check::new("tls-roots", CheckStatus::Ok, detail));
}

async fn append_state_checks(checks: &mut Vec<Check>, files: &dyn FileSystem, sessions: &SessionDiagnostics<'_>) {
    let Some(store_sessions) = sessions.store.root().sessions() else {
        checks.push(Check::new(
            "state",
            CheckStatus::Warn,
            "durable state is not initialized",
        ));
        checks.push(Check::new("sessions", CheckStatus::Warn, "no saved sessions yet"));
        return;
    };
    let _ = store_sessions;

    checks.push(Check::new(
        "state",
        CheckStatus::Ok,
        format!(
            "state dir ready at {} (per-session managed state created on demand)",
            sessions.store.root().display_root().display()
        ),
    ));

    let result = trogonai_harness_session::doctor::inspect(
        sessions.store,
        sessions.inspection,
        Some(DEFAULT_SESSION_DIAGNOSTICS_LIMIT),
    )
    .await;
    append_session_diagnostic_checks(checks, sessions, &result.diagnostics).await;
    append_staged_leftover_checks(checks, sessions, &result.staged_leftovers).await;
    if result.truncated {
        append_session_diagnostics_truncated_check(checks, result.inspected_count);
    }

    match sessions.store.read_state_summary(files).await {
        Some(summary) => append_sessions_count_check(checks, summary.count, summary.latest_id),
        None => append_sessions_count_unavailable_check(checks),
    }
}

fn append_session_diagnostics_truncated_check(checks: &mut Vec<Check>, inspected_count: usize) {
    checks.push(Check::new(
        "session",
        CheckStatus::Warn,
        format!(
            "session diagnostics truncated after {inspected_count} session director{} to keep doctor bounded",
            if inspected_count == 1 { "y" } else { "ies" }
        ),
    ));
}

fn append_sessions_count_unavailable_check(checks: &mut Vec<Check>) {
    checks.push(Check::new(
        "sessions",
        CheckStatus::Warn,
        "exact saved-session count unavailable without a full session scan",
    ));
}

fn append_sessions_count_check(checks: &mut Vec<Check>, count: usize, latest_id: Option<SessionId>) {
    if count == 0 {
        checks.push(Check::new("sessions", CheckStatus::Warn, "no saved sessions yet"));
        return;
    }
    let latest = latest_id.map_or_else(String::new, |id| id.to_string());
    checks.push(Check::new(
        "sessions",
        CheckStatus::Ok,
        format!("{count} saved session(s); latest={latest}"),
    ));
}

/// Removes the staging directories of session starts that died before publishing.
///
/// The library only removes one no live run holds, so a start in progress is left alone and
/// shows up here as a directory that was not removed.
async fn append_staged_leftover_checks(
    checks: &mut Vec<Check>,
    sessions: &SessionDiagnostics<'_>,
    leftovers: &[trogonai_harness_host::LeafName],
) {
    for name in leftovers {
        let (status, detail) = match remove_staged_leftover(sessions.cleanup_root, name, sessions.inspection.host).await
        {
            Ok(true) => (
                CheckStatus::Ok,
                format!("staged session {name}: leftover from a start that died; cleanup_removed=1"),
            ),
            Ok(false) => (
                CheckStatus::Warn,
                format!("staged session {name}: leftover held by a running start; cleanup_removed=0"),
            ),
            Err(error) => (
                CheckStatus::Warn,
                format!("staged session {name}: leftover from a start that died; report_only=true error={error}"),
            ),
        };
        checks.push(Check::new("session", status, detail));
    }
}

async fn append_session_diagnostic_checks(
    checks: &mut Vec<Check>,
    sessions: &SessionDiagnostics<'_>,
    diagnostics: &[DoctorDiagnostic],
) {
    for diagnostic in diagnostics {
        if diagnostic.kind == DoctorIssueKind::CleanupCandidate {
            match cleanup_for_doctor(sessions.cleanup_root, &diagnostic.session_id, sessions.inspection.host).await {
                Ok(report) => {
                    let status = if report.removed > 0 {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Warn
                    };
                    checks.push(Check::new(
                        "session",
                        status,
                        format!(
                            "session {}: cleanup_candidate cleanup_removed={} report_only={} ignored={}",
                            diagnostic.session_id, report.removed, report.report_only, report.ignored
                        ),
                    ));
                }
                Err(error) => {
                    checks.push(Check::new(
                        "session",
                        CheckStatus::Warn,
                        format!(
                            "session {}: cleanup_candidate report_only=true error={error}",
                            diagnostic.session_id
                        ),
                    ));
                }
            }
            continue;
        }

        let status = session_issue_status(diagnostic.kind);
        let recovery = recovery_action_for_session_diagnostic(diagnostic.kind, &diagnostic.session_id);
        let kind_name = session_issue_kind_label(diagnostic.kind);
        #[expect(
            clippy::expect_used,
            reason = "a growth diagnostic always carries the byte count it grew from and a paired frame count"
        )]
        let detail = if let Some(growth_bytes) = diagnostic.growth_bytes {
            format!(
                "session {}: {kind_name} bytes={} growth_bytes={growth_bytes} growth_frames={}; recovery={recovery}",
                diagnostic.session_id,
                diagnostic
                    .bytes
                    .expect("a growth diagnostic always carries the byte count it grew from"),
                diagnostic
                    .growth_frames
                    .expect("a growth diagnostic always carries a paired frame count"),
            )
        } else if let Some(bytes) = diagnostic.bytes {
            format!(
                "session {}: {kind_name} bytes={bytes}; recovery={recovery}",
                diagnostic.session_id
            )
        } else {
            let report_only_suffix = if diagnostic.kind == DoctorIssueKind::AuthorityTransitionPending {
                " report_only=true"
            } else {
                ""
            };
            format!(
                "session {}: {kind_name}{report_only_suffix}; recovery={recovery}",
                diagnostic.session_id
            )
        };
        checks.push(Check::new("session", status, detail));
    }
}

fn session_issue_status(kind: DoctorIssueKind) -> CheckStatus {
    match kind {
        DoctorIssueKind::AuthorityLessCreationOrphan
        | DoctorIssueKind::AuthorityTransitionPending
        | DoctorIssueKind::CommitIntentPending
        | DoctorIssueKind::OversizedLegacySnapshot
        | DoctorIssueKind::ProjectionMissing
        | DoctorIssueKind::ProjectionStale
        | DoctorIssueKind::CanonicalLogLarge
        | DoctorIssueKind::CanonicalLogCompactionOverdue
        | DoctorIssueKind::CanonicalLogCompactionFailed
        | DoctorIssueKind::CleanupCandidate
        | DoctorIssueKind::RecoveredCopyUnreferenced => CheckStatus::Warn,
        DoctorIssueKind::InvalidAuthorityTransition
        | DoctorIssueKind::MissingAuthority
        | DoctorIssueKind::InvalidAuthority
        | DoctorIssueKind::InvalidCommitIntent
        | DoctorIssueKind::ProjectionInvalid
        | DoctorIssueKind::CommitWatermarkMissing
        | DoctorIssueKind::CommitWatermarkInvalid
        | DoctorIssueKind::CommitWatermarkMismatched
        | DoctorIssueKind::CanonicalStateInvalid
        | DoctorIssueKind::UnsafePath => CheckStatus::Fail,
    }
}

fn session_issue_kind_label(kind: DoctorIssueKind) -> &'static str {
    match kind {
        DoctorIssueKind::AuthorityLessCreationOrphan => "authority_less_creation_orphan",
        DoctorIssueKind::AuthorityTransitionPending => "authority_transition_pending",
        DoctorIssueKind::InvalidAuthorityTransition => "invalid_authority_transition",
        DoctorIssueKind::MissingAuthority => "missing_authority",
        DoctorIssueKind::InvalidAuthority => "invalid_authority",
        DoctorIssueKind::CommitIntentPending => "commit_intent_pending",
        DoctorIssueKind::InvalidCommitIntent => "invalid_commit_intent",
        DoctorIssueKind::OversizedLegacySnapshot => "oversized_legacy_snapshot",
        DoctorIssueKind::ProjectionMissing => "projection_missing",
        DoctorIssueKind::ProjectionInvalid => "projection_invalid",
        DoctorIssueKind::ProjectionStale => "projection_stale",
        DoctorIssueKind::CommitWatermarkMissing => "commit_watermark_missing",
        DoctorIssueKind::CommitWatermarkInvalid => "commit_watermark_invalid",
        DoctorIssueKind::CommitWatermarkMismatched => "commit_watermark_mismatched",
        DoctorIssueKind::CanonicalStateInvalid => "canonical_state_invalid",
        DoctorIssueKind::CanonicalLogLarge => "canonical_log_large",
        DoctorIssueKind::CanonicalLogCompactionOverdue => "canonical_log_compaction_overdue",
        DoctorIssueKind::CanonicalLogCompactionFailed => "canonical_log_compaction_failed",
        DoctorIssueKind::CleanupCandidate => "cleanup_candidate",
        DoctorIssueKind::UnsafePath => "unsafe_path",
        DoctorIssueKind::RecoveredCopyUnreferenced => "recovered_copy_unreferenced",
    }
}

fn recovery_action_for_session_diagnostic(kind: DoctorIssueKind, session_id: &SessionId) -> String {
    match kind {
        DoctorIssueKind::AuthorityLessCreationOrphan
        | DoctorIssueKind::AuthorityTransitionPending
        | DoctorIssueKind::CommitIntentPending
        | DoctorIssueKind::CleanupCandidate => {
            "rerun trogonai-agent doctor after active writers exit; cleanup is guarded".to_string()
        }
        DoctorIssueKind::CanonicalLogLarge | DoctorIssueKind::CanonicalLogCompactionOverdue => {
            "resume or update the session to trigger compaction".to_string()
        }
        DoctorIssueKind::CanonicalLogCompactionFailed => {
            "inspect the failed compaction artifact; keep it until no writer is active".to_string()
        }
        DoctorIssueKind::RecoveredCopyUnreferenced => format!(
            "keep {session_id}: a stopped recovery left this whole copy and nothing points at it; recovering the same session again takes it up, and doctor never removes it"
        ),
        DoctorIssueKind::OversizedLegacySnapshot => {
            "rerun migration with --allow-large only after verifying the legacy snapshot".to_string()
        }
        DoctorIssueKind::ProjectionMissing | DoctorIssueKind::ProjectionStale => {
            "open the session detail or resume it to rebuild projections".to_string()
        }
        DoctorIssueKind::CommitWatermarkMissing
        | DoctorIssueKind::CommitWatermarkInvalid
        | DoctorIssueKind::CommitWatermarkMismatched => format!(
            "run trogonai-agent session recover {session_id}; it creates a separate resumable copy and leaves the source unchanged"
        ),
        DoctorIssueKind::ProjectionInvalid
        | DoctorIssueKind::CanonicalStateInvalid
        | DoctorIssueKind::InvalidCommitIntent => format!(
            "back up ~/.trogonai-agent/sessions, then inspect this session with trogonai-agent session {session_id} --json"
        ),
        DoctorIssueKind::MissingAuthority
        | DoctorIssueKind::InvalidAuthority
        | DoctorIssueKind::InvalidAuthorityTransition
        | DoctorIssueKind::UnsafePath => {
            "back up ~/.trogonai-agent/sessions and avoid opening this session until the path is repaired".to_string()
        }
    }
}

async fn append_git_check(checks: &mut Vec<Check>, files: &dyn FileSystem, workspace_root: &Path) {
    if has_git_metadata(files, workspace_root).await {
        checks.push(Check::new(
            "git",
            CheckStatus::Ok,
            "git metadata detected for this workspace",
        ));
        return;
    }
    checks.push(Check::new(
        "git",
        CheckStatus::Warn,
        "not a git repository; pr/issue workflows will be limited",
    ));
}

async fn append_gh_check(checks: &mut Vec<Check>, environment: &dyn Environment, files: &dyn FileSystem) {
    if command_in_path(environment, files, "gh").await {
        checks.push(Check::new("gh", CheckStatus::Ok, "GitHub CLI found in PATH"));
        return;
    }
    checks.push(Check::new(
        "gh",
        CheckStatus::Warn,
        "GitHub CLI not found in PATH; publish workflows unavailable",
    ));
}

async fn has_git_metadata(files: &dyn FileSystem, workspace_root: &Path) -> bool {
    files.exists(&workspace_root.join(".git")).await
}

async fn command_in_path(environment: &dyn Environment, files: &dyn FileSystem, command_name: &str) -> bool {
    let Some(path_value) = environment.var("PATH") else {
        return false;
    };
    for directory in std::env::split_paths(&path_value) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        if files.exists(&directory.join(command_name)).await {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
