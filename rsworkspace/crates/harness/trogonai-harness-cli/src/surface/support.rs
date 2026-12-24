//! Loaders and pure helpers the surface writers and dispatch share.

use std::io;
use std::sync::Arc;

use trogonai_harness_auth::provider_catalog;
use trogonai_harness_commands::{TopLevelKind, TopLevelRegistry};
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogFailureError, FailureCategory};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_output::CommandFailureSnapshot;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{
    NoLatestSessionError, ReadError, SessionFormatError, SessionStore, SessionSummary, latest_workspace_summary,
};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{IdError, OutputFormat};
use trogonai_harness_workspace::Reconciliation;
use trogonai_harness_workspace::commands::WorkspaceRefusal;

use crate::surface::parse::WriteFn;

/// Why [`parse_login_provider`] refused the trailing words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidLoginProviderArgs;

/// Parses an optional provider name from the words after `trogonai-agent login` or `trogonai
/// logout`.
///
/// Accepts the published slugs and aliases from [`provider_catalog`], not only the spellings [`ProviderId::parse`] reads from persisted settings.
///
/// # Errors
///
/// [`InvalidLoginProviderArgs`] when more than one word was given or the one
/// word is not a known provider name.
pub(crate) fn parse_login_provider(rest: &[String]) -> Result<Option<ProviderId>, InvalidLoginProviderArgs> {
    if rest.is_empty() {
        return Ok(None);
    }
    if rest.len() != 1 {
        return Err(InvalidLoginProviderArgs);
    }
    match provider_catalog::parse(&rest[0]) {
        Some(provider) => Ok(Some(provider)),
        None => Err(InvalidLoginProviderArgs),
    }
}

/// Picks the model id to activate from a fetched catalog and an optional saved
/// preference.
///
/// When `saved` names a model the catalog still offers, that id wins; otherwise the first catalog entry is taken, or nothing when the catalog is empty.
///
/// Call sites that mean "the model saved for whichever provider is being
/// activated" should pass the active route's saved model through
/// `Settings::active_model`, not a direct map lookup on `settings.models`.
#[must_use]
pub(crate) fn select_catalog_model<'a>(entries: &'a [CatalogEntry], saved: Option<&'a str>) -> Option<&'a str> {
    if let Some(candidate) = saved
        && entries.iter().any(|entry| entry.id.as_str() == candidate)
    {
        return Some(candidate);
    }
    entries.first().map(|entry| entry.id.as_str())
}

/// Where the active configured provider reports plan limits, with the key it
/// reads them with, when its definition says it has a plan and a key is set.
#[must_use]
pub fn plan_usage_for(
    startup: &trogonai_harness_agent::startup_state::StartupState,
) -> Option<trogonai_harness_usage::opencode::PlanUsage> {
    if !matches!(startup.active_provider, ProviderId::Configured(_)) {
        return None;
    }
    let url = startup
        .configured_providers
        .get(startup.active_provider.label())?
        .plan_usage_url()?;
    let token = startup.credential.as_ref()?.token.clone();
    (!token.expose().is_empty()).then(|| trogonai_harness_usage::opencode::PlanUsage::new(url, token))
}

/// Whether any argument asks for JSON output.
#[must_use]
pub fn args_contain_json<A: AsRef<str>>(args: &[A]) -> bool {
    args.iter().any(|arg| arg.as_ref() == "--json")
}

/// The error code the model catalog reports for one failure category.
#[must_use]
pub fn catalog_failure_detail(failure: &CatalogFailureError) -> &'static str {
    match failure.category {
        FailureCategory::Authentication => "AuthenticationRejected",
        FailureCategory::Cancellation => "the request was cancelled",
        FailureCategory::MalformedResponse => "MalformedResponse",
        FailureCategory::ResourceExhausted => "OutOfMemory",
        FailureCategory::RateLimited
        | FailureCategory::GatewayUnavailable
        | FailureCategory::Transport
        | FailureCategory::HttpStatus
        | FailureCategory::Runtime => "Unavailable",
    }
}

/// The error name `trogonai-agent models`'s JSON failure document reports for one
/// failure category.
///
/// Distinct from [`catalog_failure_detail`]: that one is the human-readable clause the same arm's plain-text message ends with, and the two categories do not always agree (`RateLimited` and `GatewayUnavailable` both read `Unavailable` in text, but keep their own names in the JSON `code`).
#[must_use]
pub fn catalog_failure_error_name(failure: &CatalogFailureError) -> &'static str {
    match failure.category {
        FailureCategory::Authentication => "AuthenticationRejected",
        FailureCategory::RateLimited => "RateLimited",
        FailureCategory::GatewayUnavailable => "GatewayUnavailable",
        FailureCategory::Cancellation => "Cancelled",
        FailureCategory::Transport => "TransportFailure",
        FailureCategory::MalformedResponse => "MalformedResponse",
        FailureCategory::ResourceExhausted => "OutOfMemory",
        FailureCategory::HttpStatus | FailureCategory::Runtime => "Unavailable",
    }
}

/// The message a usage-report failure shows, keyed by its error name.
#[must_use]
pub fn usage_failure_message(name: &str) -> &'static str {
    match name {
        "HomeNotSet" => "HOME is not set",
        "DurablePathUnsafe" | "PrivateStatePermissionsUnsupported" => "the ~/.trogonai-agent folder is unsafe",
        _ => "couldn't load the trogonai profile",
    }
}

/// The message a session lookup failure shows, keyed by its error name.
#[must_use]
pub fn lookup_failure_message(name: &str) -> Option<&'static str> {
    Some(match name {
        "NoSavedSessions" => "no saved sessions for this workspace",
        "NoReadableSessions" => "saved sessions are unreadable; run `trogonai-agent doctor` for recovery guidance",
        "SessionNotFound" => "record not found",
        "InvalidSessionFormat"
        | "InvalidPermissionState"
        | "PermissionStateTooLarge"
        | "InvalidRecoveryCheckpoint"
        | "InvalidUsageSidecar" => "record is corrupt; run `trogonai-agent doctor` for recovery guidance",
        "UnsupportedSessionSchema" => "record uses an unsupported session version",
        "InvalidSessionId" => "invalid session id",
        "LegacySessionTooLarge" => {
            "legacy session is too large for automatic loading; run `trogonai-agent session migrate <id> --allow-large`"
        }
        "LegacySessionReadResourceExhausted" => "legacy session could not be loaded with available resources",
        "LegacySessionMigrationResourceExhausted" => {
            "migration did not complete because resources were exhausted; the original session remains authoritative"
        }
        "LegacySessionMigrationFailed" | "LegacySessionChanged" => {
            "migration did not complete; the original session remains authoritative"
        }
        "LegacySessionMigrationIndeterminate" => {
            "migration outcome is indeterminate and will be resolved by the next exact writable load"
        }
        "SessionRecoveryNotNeeded" => {
            "recovery was refused because the session has a valid commit boundary; resume it normally"
        }
        "SessionRecoveryRequiresCurrentSchema" => {
            "recovery supports conversation logs and schema-v3 event logs; migrate snapshot sessions first"
        }
        "SessionRecoveryUnsupportedSchema" => "recovery is unavailable for this unsupported session version",
        "SessionRecoveryBoundaryInvalid" => {
            "no exact trustworthy recovery boundary was found; the source was left unchanged"
        }
        "SessionRecoveryIndeterminate" => "the recovery copy could not be confirmed; the source was left unchanged",
        "SessionAuthorityBoundaryUnavailable" | "SessionCommitBoundaryUnavailable" => {
            "session authority is temporarily unavailable while an incomplete commit is resolved"
        }
        "SessionAuthorityIntentCleanupPending" => {
            "session authority is confirmed but transition cleanup is still pending"
        }
        "SessionBusy" | "SessionLockUnsupported" => {
            "session is busy or the filesystem cannot provide the required lock"
        }
        "SessionPathUnsafe" | "DurablePathUnsafe" | "PrivateStatePermissionsUnsupported" => {
            "durable session storage is unsafe or does not support required private permissions"
        }
        "DurableLayoutFailed" | "SessionStoreUnavailable" => "durable session store is unavailable",
        "HomeNotSet" => "HOME is not set",
        _ => return None,
    })
}

/// The message a subcommand failure shows, keyed by its error name.
#[must_use]
pub fn command_failure_message(name: &str) -> Option<&'static str> {
    if let Some(message) = lookup_failure_message(name) {
        return Some(message);
    }
    match name {
        "InvalidLocalSurfaceArgs"
        | "InvalidUsageArgs"
        | "InvalidPersistedRecordArgs"
        | "InvalidSessionDetailArgs"
        | "InvalidSessionMigrationArgs"
        | "InvalidSessionRecoveryArgs"
        | "InvalidResumeArgs" => Some("invalid arguments"),
        _ => None,
    }
}

fn no_latest_session_name(error: &NoLatestSessionError) -> &'static str {
    match error {
        NoLatestSessionError::NoneSaved => "NoSavedSessions",
        NoLatestSessionError::NoneReadable => "NoReadableSessions",
    }
}

fn session_format_error_name(error: &SessionFormatError) -> &'static str {
    match error {
        SessionFormatError::Malformed => "InvalidSessionFormat",
        SessionFormatError::UnsupportedSchema { .. } => "UnsupportedSessionSchema",
    }
}

fn read_error_name(error: &ReadError) -> &'static str {
    match error {
        ReadError::Open(inner) => inner.name(),
        ReadError::Boundary(inner) => inner.name(),
        ReadError::Authority(inner) => inner.name(),
        ReadError::Malformed(inner) => session_format_error_name(inner),
        ReadError::TooLarge => "LegacySessionTooLarge",
        ReadError::ConversationHistoryUnavailable => "ConversationHistoryUnavailable",
        ReadError::MigrationRequired => "MigrationRequired",
    }
}

/// Why the latest session detail or summary for a workspace could not be
/// loaded.
#[derive(Debug, thiserror::Error)]
pub enum SessionDetailLookupError {
    /// No session qualifies as this workspace's latest.
    #[error(transparent)]
    Latest(#[from] NoLatestSessionError),
    /// A session qualified, but it could not be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The requested id is not a well-formed session id.
    #[error(transparent)]
    InvalidId(#[from] IdError),
}

impl SessionDetailLookupError {
    /// Stable error name used by command-line diagnostics.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Latest(inner) => no_latest_session_name(inner),
            Self::Read(inner) => read_error_name(inner),
            Self::InvalidId(_) => "InvalidSessionId",
        }
    }
}

/// The most recent session summary this workspace has saved.
///
/// # Errors
///
/// Returns [`NoLatestSessionError`] when no session qualifies.
pub async fn load_latest_workspace_session_summary(
    store: &SessionStore,
    host: &SessionHost<'_>,
) -> Result<SessionSummary, NoLatestSessionError> {
    latest_workspace_summary(store, store.workspace_root(), host).await
}

/// Writes `text` followed by a newline through `stdout`, in one write call.
///
/// This always issues one `stdout` call with `text` and the newline already joined, matching `surface::run::write_json_line`'s contract so a `RunDeps`-based caller can delegate here by passing `&deps.write_stdout`.
pub(crate) fn write_json_line(stdout: &WriteFn, text: &str) -> io::Result<()> {
    stdout(&format!("{text}\n"))
}

/// Writes the full usage line for one top-level command to `stderr`.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_top_level_usage(stderr: &WriteFn, catalog: TopLevelRegistry, kind: TopLevelKind) -> io::Result<()> {
    stderr("usage: trogonai-agent ")?;
    stderr(catalog.usage(kind).unwrap_or_default())?;
    stderr("\n")
}

/// Reports a parse failure either as a JSON command failure or as the failing
/// command's usage line, depending on whether `--json` was requested.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_usage_or_json_error<A: AsRef<str>>(
    stdout: &WriteFn,
    stderr: &WriteFn,
    catalog: TopLevelRegistry,
    usage_kind: TopLevelKind,
    output_kind: &str,
    error_name: &str,
    args: &[A],
) -> io::Result<bool> {
    if args_contain_json(args) {
        write_command_failure(stdout, output_kind, error_name, OutputFormat::Json)
    } else {
        write_top_level_usage(stderr, catalog, usage_kind)?;
        Ok(true)
    }
}

/// Reports a usage-report command's failure.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_usage_command_failure(
    stdout: &WriteFn,
    stderr: &WriteFn,
    error_name: &str,
    format: OutputFormat,
) -> io::Result<()> {
    let message = usage_failure_message(error_name);
    if format == OutputFormat::Json {
        return write_json_command_failure(stdout, "usage", error_name, message);
    }
    stderr("trogonai-agent usage: ")?;
    stderr(message)?;
    stderr("\n")
}

/// Kept local because `WorkspaceRefusal` belongs to `trogonai-harness-workspace`,
/// and this file only needs the name at the surface, not a method the rest of
/// that crate would carry.
fn workspace_refusal_name(refusal: WorkspaceRefusal) -> &'static str {
    match refusal {
        WorkspaceRefusal::InvalidPath => "InvalidPath",
        WorkspaceRefusal::PathNotFound => "PathNotFound",
        WorkspaceRefusal::NotDirectory => "NotDirectory",
        WorkspaceRefusal::UnknownAdditionalDirectory => "UnknownAdditionalDirectory",
        WorkspaceRefusal::PrimaryDirectory => "PrimaryDirectory",
        WorkspaceRefusal::TooManyDirectories => "TooManyDirectories",
        WorkspaceRefusal::HomeNotSet => "HomeNotSet",
        WorkspaceRefusal::SettingsStoreUnavailable => "SettingsStoreUnavailable",
        WorkspaceRefusal::SettingsPathUnsafe => "SettingsPathUnsafe",
        WorkspaceRefusal::Unexplained => "Unexplained",
    }
}

/// Reports a workspace command's failure, either as the refusal's own
/// message or, when the arguments could not be parsed as a workspace command
/// at all, as that command's usage line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_workspace_command_error<A: AsRef<str>>(
    stdout: &WriteFn,
    stderr: &WriteFn,
    catalog: TopLevelRegistry,
    args: &[A],
    refusal: Option<WorkspaceRefusal>,
) -> io::Result<()> {
    if !args_contain_json(args) {
        if let Some(refusal) = refusal {
            stderr("trogonai-agent workspace: ")?;
            stderr(refusal.reason())?;
            return stderr("\n");
        }
        return write_top_level_usage(stderr, catalog, TopLevelKind::Workspace);
    }

    let message = refusal.map_or("invalid arguments", WorkspaceRefusal::reason);
    let code = refusal.map_or("InvalidWorkspaceArgs", workspace_refusal_name);
    let json = CommandFailureSnapshot::new("workspace", message, code).render_json();
    write_json_line(stdout, &json)
}

/// Reports that a workspace settings write could not be confirmed durable.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_workspace_indeterminate_error<A: AsRef<str>>(
    stdout: &WriteFn,
    stderr: &WriteFn,
    args: &[A],
    reconciliation: &Reconciliation,
) -> io::Result<()> {
    let message = match reconciliation {
        Reconciliation::Intended(_) => "settings durability is uncertain; reloaded settings match the requested update",
        Reconciliation::Previous(_) => {
            "settings durability is uncertain; reloaded settings match the previous state, \
             so the update was not applied"
        }
        Reconciliation::Unconfirmed => {
            "settings durability is uncertain; reloaded settings match neither the requested \
             nor previous state"
        }
    };

    if !args_contain_json(args) {
        stderr("trogonai-agent workspace: ")?;
        stderr(message)?;
        return stderr("\n");
    }

    let json = CommandFailureSnapshot::new("workspace", message, "SettingsCommitIndeterminate").render_json();
    write_json_line(stdout, &json)
}

/// Reports a subcommand's failure as one JSON document, when `format` asks
/// for JSON and this crate has a message for `error_name`.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_command_failure(
    stdout: &WriteFn,
    kind: &str,
    error_name: &str,
    format: OutputFormat,
) -> io::Result<bool> {
    if format != OutputFormat::Json {
        return Ok(false);
    }
    let Some(message) = command_failure_message(error_name) else {
        return Ok(false);
    };
    write_json_command_failure(stdout, kind, error_name, message)?;
    Ok(true)
}

/// Writes one command-failure JSON document, keyed by `error_name`.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_json_command_failure(
    stdout: &WriteFn,
    kind: &str,
    error_name: &str,
    message: &str,
) -> io::Result<()> {
    write_json_command_failure_code(stdout, kind, error_name, message)
}

/// Writes one command-failure JSON document, keyed by an explicit `code`
/// rather than a resolved error name.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_json_command_failure_code(
    stdout: &WriteFn,
    kind: &str,
    code: &str,
    message: &str,
) -> io::Result<()> {
    let json = CommandFailureSnapshot::new(kind, message, code).render_json();
    write_json_line(stdout, &json)
}

/// Whether `name` reports a failure whose text-mode message is prefixed with
/// the caller-supplied `kind` rather than a fixed one.
fn lookup_failure_uses_dynamic_kind(name: &str) -> bool {
    matches!(name, "HomeNotSet")
}

/// Reports a session lookup failure.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_lookup_failure(
    stdout: &WriteFn,
    stderr: &WriteFn,
    kind: &str,
    error_name: &str,
    format: OutputFormat,
) -> io::Result<bool> {
    if format == OutputFormat::Json {
        return write_command_failure(stdout, kind, error_name, format);
    }

    let Some(message) = lookup_failure_message(error_name) else {
        return Ok(false);
    };
    let effective_kind = if lookup_failure_uses_dynamic_kind(error_name) {
        kind
    } else {
        "session"
    };
    stderr("trogonai-agent ")?;
    stderr(effective_kind)?;
    stderr(": ")?;
    stderr(message)?;
    stderr("\n")?;
    Ok(true)
}

/// Reports that a session's detail could not be loaded, with a message that
/// names the session for the two failures a person can act on directly, and
/// falls back to [`write_lookup_failure`] for every other failure.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_session_detail_failure(
    stdout: &WriteFn,
    stderr: &WriteFn,
    session_id: &str,
    error_name: &str,
    format: OutputFormat,
) -> io::Result<bool> {
    let message = match error_name {
        "InvalidSessionFormat" => {
            format!("session {session_id} is corrupt; run `trogonai-agent session recover {session_id}`")
        }
        "UnsupportedSessionSchema" => {
            format!("session {session_id} uses an unsupported session version")
        }
        _ => return write_lookup_failure(stdout, stderr, "session", error_name, format),
    };

    if format == OutputFormat::Json {
        write_json_command_failure(stdout, "session", error_name, &message)?;
        return Ok(true);
    }
    stderr("trogonai-agent session: ")?;
    stderr(&message)?;
    stderr("\n")?;
    Ok(true)
}

/// Composes the `trogonai-agent ask` runner's configuration from this surface's own.
///
/// This borrows that already-resolved value straight through.
pub(crate) fn workflow_config<'cfg, 'skill, T: HttpTransport + Clone + 'static>(
    cfg: &'cfg crate::surface::parse::Config<'skill, T>,
) -> crate::ask::run::Config<'cfg, T> {
    crate::ask::run::Config {
        command_usage: cfg.command_catalog.usage(TopLevelKind::Ask).unwrap_or_default(),
        default_model: cfg.launch.default_model.as_str(),
        // Nobody watches a headless run, so it never goes uncapped by default.
        default_agent_step_limit: cfg
            .launch
            .default_agent_step_limit
            .tighter(trogonai_harness_config::DEFAULT_HEADLESS_STEPS),
        gateway_retry_count: cfg.launch.gateway_retry_count,
        gateway_chat_url: cfg.launch.gateway_chat_url.as_str(),
        gateway_models_path: cfg.launch.gateway_models_path.as_str(),
        gateway_provider: &cfg.launch.gateway_provider,
        session_title_generation: cfg.session_titles,
        run_modifiers: crate::surface::parse::LaunchModifiers::default(),
        secret_store: &*cfg.launch.secret_store,
        prompt_policy: cfg.launch.prompt_policy.clone(),
        ignored_list_entries: cfg.launch.ignored_list_entries.clone(),
        max_list_entries: cfg.launch.max_list_entries,
        max_read_file_bytes: cfg.launch.max_read_file_bytes,
        max_read_file_lines: cfg.launch.max_read_file_lines,
        max_read_file_line_len: cfg.launch.max_read_file_line_len,
        max_command_output_bytes: cfg.launch.max_command_output_bytes.max_bytes,
        max_tool_result_bytes: cfg.launch.max_tool_result_bytes.max_bytes,
        max_history_turns: cfg.launch.max_history_turns,
        load_mcp_runtime: cfg.load_mcp_runtime.clone(),
        context_limit_overrides: Vec::new(),
        additional_directories: Vec::new(),
        saved_directories_suppressed: false,
        url_opener: &*cfg.url_opener,
        mode_registry: &cfg.launch.mode_registry,
        background_process_provider: &*cfg.launch.background_process_provider,
        credential_resolver: cfg.credential_resolver,
        search_provider: Arc::clone(&cfg.search_provider),
        gateway_credential: cfg.gateway_credential.clone(),
        command_shell: Arc::clone(&cfg.command_shell),
        skill_symlink_authorities: cfg.launch.skill_symlink_authorities().clone(),
        skill_load_log: cfg.launch.skill_load_log().clone(),
    }
}

/// Both production call sites apply this over [`workflow_config`] to fill in the three fields that function's own literal leaves at their empty defaults.
pub(crate) fn workflow_config_with_launch_modifiers<'cfg, 'skill, T: HttpTransport + Clone + 'static>(
    cfg: &'cfg crate::surface::parse::Config<'skill, T>,
    modifiers: &crate::surface::parse::LaunchModifiers,
) -> crate::ask::run::Config<'cfg, T> {
    let mut result = workflow_config(cfg);
    result.run_modifiers = modifiers.clone();
    result.context_limit_overrides = modifiers.context_limit_overrides.clone();
    result.additional_directories = modifiers.additional_directories.clone();
    result.saved_directories_suppressed = modifiers.saved_directories_suppressed;
    result
}

#[cfg(test)]
mod tests;
