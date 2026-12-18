//! Non-interactive command dispatch and its shared output writers.

#![expect(
    dead_code,
    reason = "dispatch_* and their exclusive rendering helpers have no \
              external caller yet; run_non_interactive_with_deps, once \
              landed here, calls into all of them"
)]

mod constants;

use std::io::{self, Write as _};

use rustix::termios::{self, ControlModes, InputModes, LocalModes, OptionalActions, SpecialCodeIndex};
use zeroize::Zeroize;

use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use trogonai_harness_agent::startup_state::{ProviderSelectionError, StartupStateError, StartupStatus};
use trogonai_harness_auth::MissingHelpSurface;
use trogonai_harness_commands::{TopLevelKind, TopLevelRegistry, render_top_level_command_help, render_top_level_help};
use trogonai_harness_config::diagnostics::ConfigDiagnostic;
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_config::{CommandError as WorkspaceCommandError, StoreError};
use trogonai_harness_gateway::{
    CatalogLoader, CatalogOutcome, CatalogRequest, CatalogSource, CatalogView, CreditsRequest, CreditsSnapshot,
    CreditsSource, ModelListSnapshot, model_ids,
};
use trogonai_harness_host::Clock;
use trogonai_harness_host::secrets::SecretStore;
use trogonai_harness_host_native::SystemClock;
use trogonai_harness_mcp::contract::{ProfileConfigDiagnostic, ProfileConfigInspector};
use trogonai_harness_output::doctor::DoctorSnapshot;
use trogonai_harness_output::status::StatusSnapshot;
use trogonai_harness_output::upgrade::{UpgradeReport, UpgradeSnapshot, UpgradeStatus};
use trogonai_harness_permissions::{PermissionsSnapshot, SessionGrants};
use trogonai_harness_session::snapshot::{
    Continuation, SessionDetailSnapshot, SessionListSnapshot, SessionMigrationSnapshot, SessionRecoverySnapshot,
    SessionSummarySnapshot,
};
use trogonai_harness_session::{NoLatestSessionError, SessionRecoveryStatus, SessionSummary};
use trogonai_harness_types::provider::ProviderBindError;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Channel, OutputFormat, Profile, TeamId, UnixMillis};
use trogonai_harness_upgrade::Outcome as UpgradeOutcome;
use trogonai_harness_upgrade::RunResult as UpgradeRunResult;
use trogonai_harness_usage::credential::{Credential as UsageCredential, Unavailable as UsageUnavailable};
use trogonai_harness_usage::dashboard::{Dashboard, Status as UsageStatus};
use trogonai_harness_usage::output::Document as UsageDocument;
use trogonai_harness_workspace::commands::WorkspaceRefusal;
use trogonai_harness_workspace::{CommandOutcome as WorkspaceCommandOutcome, WorkspaceSnapshot};

use super::parse::{
    Command, Config, InteractiveLaunchParseResult, InvalidAcpArgsError, InvalidLocalSurfaceArgsError,
    InvalidSessionDetailArgsError, LaunchModifiers, NonInteractiveLaunch, ParseInteractiveLaunchError,
    RECORD_MODIFIER_USAGE, RunDeps, RunResult, SessionDetailTarget, global_launch_error_message, is_version_flag,
    parse_acp_args, parse_interactive_launch, parse_local_surface_args, parse_session_detail_args,
    parse_session_list_args, parse_session_migration_args, parse_session_recovery_args, parse_upgrade_args,
    parse_usage_args, parse_workspace_args, top_level_help_request,
};
use super::support::{
    catalog_failure_detail, catalog_failure_error_name, parse_login_provider, write_json_command_failure,
    write_json_command_failure_code, write_lookup_failure, write_session_detail_failure, write_top_level_usage,
    write_usage_command_failure, write_usage_or_json_error, write_workspace_command_error,
    write_workspace_indeterminate_error,
};

mod dialogue;

use constants::{MASKED_KEY_LIMIT, VERSION_USAGE};
pub(crate) use dialogue::{
    ArmOutcome, DialogueSeam, SignInAbort, SignInFinish, TeamRowError, run_logout, run_sign_in, team_row,
};
use trogonai_harness_auth::configured_credentials::{ConfiguredCredentialSlot, ConfiguredProviderCredentials};

/// Writes `text` through `deps`'s standard output seam.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_stdout(deps: &RunDeps, text: &str) -> io::Result<()> {
    (deps.write_stdout)(text)
}

/// Writes `text` through `deps`'s standard error seam.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_stderr(deps: &RunDeps, text: &str) -> io::Result<()> {
    (deps.write_stderr)(text)
}

/// Writes one already-rendered JSON value to `deps`'s standard output,
/// followed by a newline.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_json_line(deps: &RunDeps, text: &str) -> io::Result<()> {
    super::support::write_json_line(&deps.write_stdout, text)
}

/// Where `writeTopLevelHelp` sends the rendered help text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopLevelHelpDestination {
    /// The command asked for help; answering is not a fault.
    Stdout,
    /// Nothing else answered the command, so the help goes to an error
    /// stream even though the text written is the same either way.
    Stderr,
}

/// Writes every byte of `text` to this process's own standard output.
///
/// `writeFdAll`'s retry-on-partial-write loop is folded in here: it is what [`io::Write::write_all`] already does for a caller that only needs to know whether every byte landed, not how many `write` calls that took.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub fn write_real_stdout(text: &str) -> io::Result<()> {
    io::stdout().write_all(text.as_bytes())
}

/// Writes every byte of `text` to this process's own standard error.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub fn write_real_stderr(text: &str) -> io::Result<()> {
    io::stderr().write_all(text.as_bytes())
}

/// Whether standard input and standard error both name a real terminal.
///
/// `trogonai-agent setup`'s masked key prompt needs both ends: a keyboard to read from, and somewhere to draw the mask that is not itself being redirected into the very file the key would leak into.
#[must_use]
pub fn setup_terminal_available_default() -> bool {
    termios::isatty(io::stdin()) && termios::isatty(io::stderr())
}

/// Why a masked key could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MaskedKeyError {
    /// Standard input or standard error is not a terminal.
    #[error("an interactive terminal is required to paste an API key")]
    NotATerminal,
    /// The person cancelled (`Ctrl-C`, `Ctrl-D` or `Esc`), or stdin ended.
    #[error("setup was cancelled")]
    Cancelled,
    /// More than 8 KiB came in before a newline did.
    #[error("the pasted key was too long")]
    TooLong,
    /// Reading from, or writing the mask to, the terminal failed outright.
    #[error("the terminal could not be read")]
    Io,
}

impl From<io::Error> for MaskedKeyError {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

/// Puts standard input into the one-keystroke-at-a-time, unechoed mode a
/// masked key prompt reads under, and restores it once dropped.
pub struct MaskedKeyRawMode {
    original: termios::Termios,
}

impl MaskedKeyRawMode {
    /// Switches standard input to raw mode.
    ///
    /// # Errors
    ///
    /// Returns [`MaskedKeyError::NotATerminal`] when standard input or
    /// standard error is not a terminal, and [`MaskedKeyError::Io`] when the
    /// terminal attributes could not be read or set.
    pub fn enable() -> Result<Self, MaskedKeyError> {
        if !setup_terminal_available_default() {
            return Err(MaskedKeyError::NotATerminal);
        }

        let stdin = io::stdin();
        let original = termios::tcgetattr(&stdin).map_err(|_| MaskedKeyError::Io)?;
        let mut raw = original.clone();
        raw.input_modes.remove(
            InputModes::BRKINT
                | InputModes::ICRNL
                | InputModes::INPCK
                | InputModes::ISTRIP
                | InputModes::IXON
                | InputModes::IXOFF,
        );
        raw.control_modes.remove(ControlModes::CSIZE);
        raw.control_modes.insert(ControlModes::CS8);
        raw.local_modes
            .remove(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN | LocalModes::ISIG);
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        termios::tcsetattr(&stdin, OptionalActions::Flush, &raw).map_err(|_| MaskedKeyError::Io)?;
        Ok(Self { original })
    }
}

impl Drop for MaskedKeyRawMode {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Flush, &self.original);
    }
}

/// Reads a key pasted or typed at a masked prompt, writing `\u{2022}` through
/// `write_mask` for every character kept, and backing the mask up on a
/// backspace or delete.
///
/// # Errors
///
/// Returns [`MaskedKeyError::Cancelled`] on `Ctrl-C`, `Ctrl-D`, `Esc`, or
/// standard input ending before a newline does;
/// [`MaskedKeyError::TooLong`] past 8 KiB; and whatever
/// [`MaskedKeyRawMode::enable`] or `write_mask` returned otherwise.
pub fn read_masked_key_default(write_mask: &mut dyn FnMut(&str) -> io::Result<()>) -> Result<Vec<u8>, MaskedKeyError> {
    let _raw = MaskedKeyRawMode::enable()?;

    let mut input: Vec<u8> = Vec::new();
    let stdin = io::stdin();
    while input.len() < MASKED_KEY_LIMIT {
        let mut byte = [0u8; 1];
        let read = rustix::io::read(&stdin, &mut byte).map_err(|_| MaskedKeyError::Io)?;
        if read == 0 {
            input.zeroize();
            return Err(MaskedKeyError::Cancelled);
        }
        match byte[0] {
            b'\r' | b'\n' => {
                if input.is_empty() {
                    continue;
                }
                return Ok(input);
            }
            3 | 4 | 0x1b => {
                input.zeroize();
                return Err(MaskedKeyError::Cancelled);
            }
            8 | 127 => {
                if input.pop().is_some() {
                    write_mask("\u{8} \u{8}")?;
                }
            }
            0x20..=0x7e => {
                input.push(byte[0]);
                write_mask("\u{2022}")?;
            }
            _ => {}
        }
    }
    input.zeroize();
    Err(MaskedKeyError::TooLong)
}

/// Writes the rendered top-level help to whichever stream `destination`
/// names.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
fn write_top_level_help(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    version: &str,
    destination: TopLevelHelpDestination,
) -> io::Result<()> {
    let text = render_top_level_help(command_catalog, None, version);
    match destination {
        TopLevelHelpDestination::Stdout => write_stdout(deps, &text),
        TopLevelHelpDestination::Stderr => write_stderr(deps, &text),
    }
}

/// Writes every diagnostic worth reporting at startup to standard error, one
/// line each.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_config_diagnostics(deps: &RunDeps, diagnostics: &[ConfigDiagnostic]) -> io::Result<()> {
    for diagnostic in diagnostics {
        if !diagnostic.reports_at_startup() {
            continue;
        }
        let mut notice = format!(
            "trogonai-agent: config {}: {}",
            diagnostic.layer().label(),
            diagnostic.cause().label()
        );
        diagnostic.write_metadata(&mut notice);
        notice.push('\n');
        write_stderr(deps, &notice)?;
    }
    Ok(())
}

/// Writes `text` to standard output as-is, or as one JSON line, depending on
/// `format`.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
fn write_formatted_output(deps: &RunDeps, text: &str, format: OutputFormat) -> io::Result<()> {
    match format {
        OutputFormat::Text => write_stdout(deps, text),
        OutputFormat::Json => write_json_line(deps, text),
    }
}

/// Builds the `trogonai-agent status` snapshot from a run's starting state, this build's
/// identity, and what looking at the MCP profile configuration found.
fn status_snapshot_from_startup_with_build<'a>(
    startup: &'a StartupStatus,
    workspace_root: &'a str,
    build_channel: Channel,
    revision: &'a str,
    mcp_config_diagnostic: &'a ProfileConfigDiagnostic,
) -> StatusSnapshot<'a> {
    let mut snapshot = StatusSnapshot::new(&startup.selected_model, startup.permission_mode, workspace_root)
        .with_model_origin(startup.model_origin)
        .with_effort(startup.effort.clone())
        .with_provider(startup.provider)
        .with_channels(startup.update_channel, build_channel)
        .with_build_revision(revision)
        .with_auth(startup.auth.clone())
        .with_counts(0, 0, startup.agent_step_limit.count());

    if let Some(help) = startup.auth.missing_help(MissingHelpSurface::Cli) {
        snapshot = snapshot.with_auth_help(help);
    }
    if let ProfileConfigDiagnostic::Failed(failure) = mcp_config_diagnostic {
        snapshot = snapshot.with_mcp_config_error(failure.name());
    }
    snapshot
}

/// Writes an `trogonai-agent status --json` snapshot as one JSON line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
fn write_status_json_line(deps: &RunDeps, snapshot: &StatusSnapshot<'_>) -> io::Result<()> {
    write_json_line(deps, &snapshot.render_json())
}

/// Builds the `trogonai-agent doctor` snapshot from a collected doctor runtime report.
fn doctor_snapshot_from_runtime<'a>(
    snapshot: &'a crate::doctor::Snapshot,
    workspace_root: &'a str,
) -> DoctorSnapshot<'a> {
    DoctorSnapshot::new(
        workspace_root,
        &snapshot.model,
        snapshot.permission_mode,
        snapshot.agent_step_limit,
    )
    .with_auth(snapshot.auth.clone())
    .with_checks(&snapshot.checks)
}

/// Writes an `trogonai-agent doctor --json` snapshot as one JSON line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
fn write_doctor_json_line(deps: &RunDeps, snapshot: &DoctorSnapshot<'_>) -> io::Result<()> {
    write_json_line(deps, &snapshot.render_json())
}

/// Prompts for, and stores, an AI Gateway API key at an interactive
/// terminal, for `trogonai-agent setup`.
///
/// # Errors
///
/// Returns `false` when stored API keys are disabled, no interactive
/// terminal is available, the key was cancelled or could not be read, or the
/// store itself failed; `true` once the key is saved.
fn run_paste_setup(deps: &RunDeps, secret_store: &dyn SecretStore) -> bool {
    run_paste_setup_for(deps, secret_store, Profile::API_KEY_FILE, "AI Gateway API key")
}

/// Prompts for, and stores, one named key at an interactive terminal.
/// `what` is how the prompt names it.
fn run_paste_setup_for(deps: &RunDeps, secret_store: &dyn SecretStore, key_name: &str, what: &str) -> bool {
    if secret_store.is_disabled() {
        let _ = write_stderr(
            deps,
            "trogonai-agent setup: stored API keys are disabled by TROGONAI_AGENT_DISABLE_KEYCHAIN\n",
        );
        return false;
    }
    if !(deps.setup_terminal_available)() {
        let _ = write_stderr(
            deps,
            "trogonai-agent setup: an interactive terminal is required to paste an API key\n",
        );
        return false;
    }

    let _ = write_stderr(deps, &format!("Paste {what} (input hidden): "));

    let stored_interactively = match futures_executor::block_on(secret_store.store_interactive(key_name)) {
        Ok(stored) => stored,
        Err(_) => {
            let _ = write_stderr(deps, "\ntrogonai-agent setup: API key was not saved\n");
            return false;
        }
    };

    if !stored_interactively {
        let mut key = match (deps.read_masked_key)(deps.write_stderr.clone()) {
            Ok(key) => key,
            Err(_) => {
                let _ = write_stderr(deps, "\ntrogonai-agent setup: API key was not saved\n");
                return false;
            }
        };
        let _ = write_stderr(deps, "\n");
        let stored = futures_executor::block_on(secret_store.store(key_name, &key));
        key.zeroize();
        if stored.is_err() {
            let _ = write_stderr(deps, "trogonai-agent setup: API key was not saved\n");
            return false;
        }
    }

    let _ = write_stdout(deps, &format!("Saved API key to {}.\n", secret_store.backend_label()));
    true
}

/// Dispatches `trogonai-agent help`.
pub(crate) fn dispatch_help(deps: &RunDeps, command_catalog: TopLevelRegistry, version: &str) -> RunResult {
    let _ = write_top_level_help(deps, command_catalog, version, TopLevelHelpDestination::Stdout);
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent login`.
///
/// The usage guard lives here rather than in [`run_login`], per `dialogue.rs`'s own module documentation: `run_login` is a lower-level composition a production `RunDeps.run_login` wraps, and has no `Command` to check against.
pub(crate) fn dispatch_login(deps: &RunDeps, rest: &[String]) -> RunResult {
    let provider = match parse_login_provider(rest) {
        Ok(provider) => provider,
        Err(_) => {
            let _ = write_stderr(deps, "usage: trogonai-agent login [vercel|codex|grok]\n");
            return RunResult::HandledFailure;
        }
    };
    (deps.run_login)(provider)
}

/// Dispatches `trogonai-agent logout`.
pub(crate) fn dispatch_logout(deps: &RunDeps, rest: &[String]) -> RunResult {
    let provider = match parse_login_provider(rest) {
        Ok(provider) => provider,
        Err(_) => {
            let _ = write_stderr(deps, "usage: trogonai-agent logout [vercel|codex|grok]\n");
            return RunResult::HandledFailure;
        }
    };
    (deps.run_logout)(provider)
}

/// Dispatches `trogonai-agent teams`.
pub(crate) fn dispatch_teams(deps: &RunDeps, rest: &[String]) -> RunResult {
    if !rest.is_empty() {
        let _ = write_stderr(deps, "usage: trogonai-agent teams\n");
        return RunResult::HandledFailure;
    }
    (deps.run_teams)()
}

/// Dispatches `trogonai-agent provider`.
pub(crate) fn dispatch_provider(deps: &RunDeps, rest: &[String]) -> RunResult {
    let (name, model) = match rest {
        [name] => (name, None),
        [name, model] => (name, Some(model.clone())),
        _ => {
            let _ = write_stderr(deps, "usage: trogonai-agent provider <name> [<model>]\n");
            return RunResult::HandledFailure;
        }
    };
    let target = match ProviderId::parse(name) {
        Some(target) => target,
        None => {
            let _ = write_stderr(
                deps,
                "trogonai-agent provider: expected gateway, codex, grok, or a configured name\n",
            );
            return RunResult::HandledFailure;
        }
    };
    // The sign-in routes choose their model from their own catalog.
    if model.is_some() && !matches!(target, ProviderId::Configured(_)) {
        let _ = write_stderr(
            deps,
            "trogonai-agent provider: a model can be named only for a configured provider\n",
        );
        return RunResult::HandledFailure;
    }
    (deps.run_provider)(target, model)
}

/// Dispatches `trogonai-agent acp`.
pub(crate) fn dispatch_acp(deps: &RunDeps, rest: &[String], modifiers: LaunchModifiers) -> RunResult {
    let options = match parse_acp_args(rest) {
        Ok(options) => options,
        Err(InvalidAcpArgsError) => {
            let _ = write_stderr(deps, "usage: trogonai-agent acp [--model <id>] [--log-file <path>]\n");
            return RunResult::HandledFailure;
        }
    };
    (deps.run_acp_server)(options, modifiers)
}

/// Dispatches `trogonai-agent setup`.
pub(crate) fn dispatch_setup(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    secret_store: &dyn SecretStore,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    rest: &[String],
) -> RunResult {
    let saved = match rest {
        [] => run_paste_setup(deps, secret_store),
        [provider] => run_provider_key_setup(deps, secret_store, provider, default_model, default_agent_step_limit),
        _ => {
            let _ = write_top_level_usage(&deps.write_stderr, command_catalog, TopLevelKind::Setup);
            false
        }
    };
    if saved {
        RunResult::HandledSuccess
    } else {
        RunResult::HandledFailure
    }
}

/// Saves a key for one configured provider, for `trogonai-agent setup <provider>`.
///
/// The provider must exist and must read a credential: a key saved for a
/// provider that would never send it helps nobody.
fn run_provider_key_setup(
    deps: &RunDeps,
    secret_store: &dyn SecretStore,
    provider: &str,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
) -> bool {
    let registry = match (deps.load_startup_state_without_credentials)(default_model, default_agent_step_limit) {
        Ok(startup) => startup.configured_providers,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent setup: {error}\n"));
            return false;
        }
    };
    match registry.credential_slot(provider) {
        None => {
            let _ = write_stderr(
                deps,
                &format!(
                    "trogonai-agent setup: {provider} is not a provider that takes a saved key. Run trogonai-agent setup with no name for the AI Gateway key.\n"
                ),
            );
            false
        }
        Some(ConfiguredCredentialSlot::None) => {
            let _ = write_stderr(
                deps,
                &format!("trogonai-agent setup: provider {provider} sends no credential\n"),
            );
            false
        }
        Some(ConfiguredCredentialSlot::Bearer { .. } | ConfiguredCredentialSlot::ApiKeyHeader { .. }) => {
            run_paste_setup_for(
                deps,
                secret_store,
                &Profile::provider_api_key_file(provider),
                &format!("API key for {provider}"),
            )
        }
    }
}

/// Dispatches `trogonai-agent status`.
#[expect(
    clippy::too_many_arguments,
    reason = "Mirrors the fields the .status arm reads off Config."
)]
pub(crate) fn dispatch_status(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    build_channel: Channel,
    revision: &str,
    inspect_mcp_profile_config: &dyn ProfileConfigInspector,
    mode_registry: &trogonai_harness_tooling::Modes,
    rest: &[String],
) -> RunResult {
    let options = match parse_local_surface_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Status,
                "status",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let startup = match (deps.load_startup_status)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &startup.config_diagnostics);

    let home = deps.profile_home();
    let mcp_config_diagnostic = futures_executor::block_on(
        inspect_mcp_profile_config.inspect(home.as_ref().map(trogonai_harness_host::HomeDirectory::as_str)),
    );

    let workspace_root = startup.workspace_root.to_string();
    let snapshot = status_snapshot_from_startup_with_build(
        &startup,
        &workspace_root,
        build_channel,
        revision,
        &mcp_config_diagnostic,
    );
    let snapshot = match snapshot.with_modes(mode_registry) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };

    if options.format == OutputFormat::Json {
        let _ = write_status_json_line(deps, &snapshot);
        return RunResult::HandledSuccess;
    }

    let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent permissions`.
///
/// Same `StartupStateError` reporting choice as [`dispatch_status`].
pub(crate) fn dispatch_permissions(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    rest: &[String],
) -> RunResult {
    let options = match parse_local_surface_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Permissions,
                "permissions",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let startup = match (deps.load_startup_state_without_credentials)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &startup.config_diagnostics);

    let grants = SessionGrants::new();
    let snapshot = PermissionsSnapshot::new(
        &startup.workspace_root,
        startup.permission_mode,
        &grants,
        &startup.permission_rules,
    )
    .without_runtime_grants();

    let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);
    RunResult::HandledSuccess
}

/// Dispatches an unrecognized subcommand.
pub(crate) fn dispatch_unknown(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    version: &str,
    command: &str,
) -> RunResult {
    let _ = write_stderr(deps, "trogonai-agent: unknown subcommand: ");
    let _ = write_stderr(deps, command);
    let _ = write_stderr(deps, "\n\n");
    let _ = write_top_level_help(deps, command_catalog, version, TopLevelHelpDestination::Stderr);
    RunResult::HandledFailure
}

/// Asks a configured provider which models it serves right now, given its
/// credential when one resolved.
pub(crate) type LiveModels<'a> = dyn Fn(
        &trogonai_harness_gateway::ConfiguredProviderBundle,
        Option<&str>,
    ) -> Result<
        Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>,
        trogonai_harness_gateway::model_catalog::CatalogFailureError,
    > + 'a;

/// Dispatches `trogonai-agent models`.
#[expect(
    clippy::too_many_arguments,
    reason = "Mirrors the fields the .models arm reads off Config."
)]
pub(crate) fn dispatch_models(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    models_path: &str,
    catalog_source: &dyn CatalogSource,
    live_models: &LiveModels<'_>,
    clock: &dyn Clock,
    rest: &[String],
) -> RunResult {
    let options = match parse_local_surface_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Models,
                "models",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    // The selected route decides whose models these are. A configured
    // provider lists its own; the gateway catalog says nothing about them.
    let configured = (deps.load_startup_state_without_credentials)(default_model, default_agent_step_limit)
        .ok()
        .and_then(|selected| {
            trogonai_harness_agent::configured_route::bundle(selected.active_provider, &selected.configured_providers)
                .map(|bundle| (bundle, selected))
        });
    let outcome = match configured {
        Some((bundle, selected)) => {
            // Only this route needs a credential, and only this provider's.
            // Without one, the provider's own definition can still answer.
            let mut resolved = (deps.load_startup_state)(default_model, default_agent_step_limit).ok();
            let credential = resolved
                .as_mut()
                .and_then(|startup| startup.credential.take())
                .map(|credential| credential.token);
            let startup = resolved.unwrap_or(selected);
            let _ = write_config_diagnostics(deps, &startup.config_diagnostics);
            let request = CatalogRequest {
                access: startup.model_catalog_access(now),
                endpoint: models_path,
                view: CatalogView::Full,
            };
            let key = credential
                .as_ref()
                .map(trogonai_harness_types::Credential::expose)
                .filter(|key| !key.is_empty());
            let listed = live_models(&bundle, key)
            .or_else(|failure| {
                // The provider's own definition still says what it offers.
                let _ = write_stderr(
                    deps,
                    &format!(
                        "trogonai-agent models: could not fetch the model list ({}); showing the models this provider declares\n",
                        catalog_failure_detail(&failure)
                    ),
                );
                bundle.fetch_catalog(request)
            });
            match listed {
                Ok(catalog) => CatalogOutcome::Loaded {
                    catalog,
                    provenance: trogonai_harness_gateway::model_catalog::Provenance {
                        // Nothing here is hidden behind a gateway sign-in.
                        access: trogonai_harness_gateway::model_catalog::AccessMetadata {
                            level: trogonai_harness_gateway::model_catalog::AccessLevel::Authenticated,
                            source: Some(trogonai_harness_types::CredentialSource::Configured),
                            public_only_reason: None,
                            private_models_may_be_hidden: false,
                        },
                        anonymous_fallback_used: false,
                        fallback_failure: None,
                    },
                },
                Err(failure) => CatalogOutcome::Failed(trogonai_harness_gateway::model_catalog::FailedOutcome {
                    access: trogonai_harness_gateway::model_catalog::AccessMetadata::of(request.access),
                    anonymous_fallback_used: false,
                    failure,
                }),
            }
        }
        None => {
            let startup = match (deps.load_catalog_startup_state)(default_model, default_agent_step_limit) {
                Ok(startup) => startup,
                Err(error) => {
                    let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
                    return RunResult::HandledFailure;
                }
            };
            let _ = write_config_diagnostics(deps, &startup.config_diagnostics);
            let request = CatalogRequest {
                access: startup.model_catalog_access(now),
                endpoint: models_path,
                view: CatalogView::Full,
            };
            futures_executor::block_on(CatalogLoader::new(catalog_source).load(&request))
        }
    };

    let (catalog, access) = match outcome {
        CatalogOutcome::Loaded { catalog, provenance } => (catalog, provenance.access),
        CatalogOutcome::Failed(failed) => {
            let error_name = catalog_failure_error_name(&failed.failure);
            let message = format!("could not list models: {}", catalog_failure_detail(&failed.failure));
            if options.format == OutputFormat::Json {
                let _ = write_json_command_failure_code(&deps.write_stdout, "models", error_name, &message);
            } else {
                let _ = write_stderr(deps, "trogonai-agent models: ");
                let _ = write_stderr(deps, &message);
                let _ = write_stderr(deps, "\n");
            }
            return RunResult::HandledFailure;
        }
    };

    let ids = model_ids(&catalog);
    let details: Vec<_> = catalog
        .iter()
        .map(trogonai_harness_gateway::model_list::ModelDetail::from_catalog_entry)
        .collect();
    let snapshot = ModelListSnapshot::new(&ids, access).with_details(&details);
    let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent credits`.
///
/// Same `StartupStateError` reporting choice as [`dispatch_status`].
pub(crate) fn dispatch_credits(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    credits_source: &dyn CreditsSource,
    clock: &dyn Clock,
    rest: &[String],
) -> RunResult {
    let options = match parse_local_surface_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Credits,
                "credits",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let startup = match (deps.load_startup_state)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &startup.config_diagnostics);

    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    let credential = startup
        .credential
        .as_ref()
        .filter(|credential| !credential.needs_refresh_at(now))
        .map(|credential| &credential.token);
    let tenant = startup.gateway_team(now).and_then(|team| TeamId::parse(team).ok());

    let request = CreditsRequest {
        credential,
        tenant: tenant.as_ref(),
    };
    // Credits are an AI Gateway balance. A configured provider's key belongs
    // to that provider's host and is never sent to the gateway to ask.
    let credits_source: &dyn CreditsSource = if matches!(startup.active_provider, ProviderId::Configured(_)) {
        &trogonai_harness_gateway::NoCredits
    } else {
        credits_source
    };
    let report = futures_executor::block_on(credits_source.look_up(&request));
    let snapshot = report.snapshot();
    let text = snapshot.render(options.format);

    if matches!(snapshot, CreditsSnapshot::Failed { .. }) {
        if options.format == OutputFormat::Json {
            let _ = write_formatted_output(deps, &text, options.format);
        } else {
            let _ = write_stderr(deps, &text);
        }
        return RunResult::HandledFailure;
    }

    let _ = write_formatted_output(deps, &text, options.format);
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent doctor`.
pub(crate) fn dispatch_doctor(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    inspect_mcp_profile_config: &dyn ProfileConfigInspector,
    rest: &[String],
) -> RunResult {
    let options = match parse_local_surface_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Doctor,
                "doctor",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let home = deps.profile_home();
    let mcp_config_diagnostic = futures_executor::block_on(
        inspect_mcp_profile_config.inspect(home.as_ref().map(trogonai_harness_host::HomeDirectory::as_str)),
    );

    let snapshot = (deps.collect_doctor)(default_model, default_agent_step_limit, &mcp_config_diagnostic);
    let workspace_root = snapshot.workspace_root.to_string_lossy().into_owned();
    let output_snapshot = doctor_snapshot_from_runtime(&snapshot, &workspace_root);

    if options.format == OutputFormat::Json {
        let _ = write_doctor_json_line(deps, &output_snapshot);
        return RunResult::HandledSuccess;
    }

    let _ = write_formatted_output(deps, &output_snapshot.render(options.format), options.format);
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent lint`.
///
/// Exits non-zero when any finding is an error, so it can gate CI; warnings
/// are printed and leave the exit status alone.
pub(crate) fn dispatch_lint(deps: &RunDeps, command_catalog: TopLevelRegistry, rest: &[String]) -> RunResult {
    let mut format = OutputFormat::Text;
    let mut paths = Vec::new();
    for arg in rest {
        if arg == "--json" {
            format = OutputFormat::Json;
        } else if arg.starts_with('-') {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Lint,
                "lint",
                InvalidLocalSurfaceArgsError.name(),
                rest,
            );
            return RunResult::HandledFailure;
        } else {
            paths.push(arg.clone());
        }
    }

    let report = match (deps.lint_guidance)(&paths) {
        Ok(report) => report,
        Err(message) => {
            let _ = write_stderr(deps, &format!("trogonai-agent lint: {message}\n"));
            return RunResult::HandledFailure;
        }
    };

    let written = if format == OutputFormat::Json {
        write_json_line(deps, &trogonai_harness_guidance::render::json(&report).to_string())
    } else {
        (deps.write_stdout)(&trogonai_harness_guidance::render::text(&report))
    };
    if written.is_err() || report.has_errors() {
        RunResult::HandledFailure
    } else {
        RunResult::HandledSuccess
    }
}

/// Dispatches `trogonai-agent usage`.
pub(crate) fn dispatch_usage(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    rest: &[String],
) -> RunResult {
    let options = match parse_usage_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Usage,
                "usage",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let Some(home) = deps.profile_home() else {
        let _ = write_usage_command_failure(&deps.write_stdout, &deps.write_stderr, "HomeNotSet", options.format);
        return RunResult::HandledFailure;
    };

    let startup = match (deps.load_startup_state)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            let _ = write_usage_command_failure(
                &deps.write_stdout,
                &deps.write_stderr,
                startup_state_error_code(&error),
                options.format,
            );
            return RunResult::HandledFailure;
        }
    };

    let snapshot = {
        let dashboard = Dashboard::new((deps.usage_host)(home.as_str()));
        match startup.credential.as_ref() {
            Some(selected) => match UsageCredential::from_selected(selected) {
                Some(credential) => dashboard.open(Some(&credential)),
                None => dashboard.open_unreported(
                    Some(selected.source),
                    startup.active_provider,
                    UsageUnavailable::UnsupportedProvider,
                    super::support::plan_usage_for(&startup),
                ),
            },
            None => dashboard.open_unavailable(UsageUnavailable::NoGatewaySignIn),
        }
        dashboard.wait_for_fetch();
        dashboard.snapshot()
    };

    let document = UsageDocument::new(&snapshot, options.period);
    let text = match options.format {
        OutputFormat::Text => document.text(),
        OutputFormat::Json => document.json(),
    };
    let _ = write_formatted_output(deps, &text, options.format);
    if snapshot.status == UsageStatus::Ready {
        RunResult::HandledSuccess
    } else {
        RunResult::HandledFailure
    }
}

/// Kept local for the same reason [`workspace_refusal_name`] in
/// `support.rs` is: `StartupStateError` belongs to `trogonai-harness-agent`, which carries
/// no such name of its own, and this file only needs one at the surface, for
/// the `--json` failure document `dispatch_upgrade`'s first failure writes.
fn startup_state_error_code(error: &StartupStateError) -> &'static str {
    match error {
        StartupStateError::Paths(_) => "Paths",
        StartupStateError::Settings(_) => "Settings",
        StartupStateError::Access(_) => "Access",
        StartupStateError::Credential(_) => "Credential",
        StartupStateError::ProviderSelection(selection) => match selection {
            ProviderSelectionError::CodexModelNotSelected => "CodexModelNotSelected",
            ProviderSelectionError::GrokModelNotSelected => "GrokModelNotSelected",
            ProviderSelectionError::ConfiguredModelNotSelected(_) => "ConfiguredModelNotSelected",
        },
        StartupStateError::ProviderBind(bind) => match bind {
            ProviderBindError::UnknownConfiguredProvider => "UnknownConfiguredProvider",
            ProviderBindError::ConfiguredProviderChanged => "ConfiguredProviderChanged",
        },
    }
}

/// Builds an `trogonai-agent upgrade` snapshot from one completed run.
fn upgrade_snapshot_from_run_result(result: &UpgradeRunResult) -> UpgradeSnapshot<'_> {
    if let Some(message) = result.failure_message() {
        return UpgradeSnapshot::Failed { message };
    }

    let status = match result.outcome {
        UpgradeOutcome::Upgraded => UpgradeStatus::Upgraded,
        UpgradeOutcome::UpToDate => UpgradeStatus::UpToDate,
        UpgradeOutcome::Failed(_) => UpgradeStatus::Failed,
    };

    UpgradeSnapshot::Reported(
        UpgradeReport::new(&result.current, &result.latest, status)
            .with_channels(result.channel, result.current_channel)
            .with_revisions(&result.current_revision, &result.latest_revision),
    )
}

/// Dispatches `trogonai-agent upgrade`.
///
/// The save-channel failure always reports as `SetUserPreferencesFailed`, the seam's one variant; see [`super::parse::SetUserPreferencesFailedError`] for why that seam has nothing real behind it yet.
pub(crate) fn dispatch_upgrade(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    rest: &[String],
) -> RunResult {
    let options = match parse_upgrade_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Upgrade,
                "upgrade",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let startup = match (deps.load_startup_state_without_credentials)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            if options.format == OutputFormat::Json {
                let _ = write_json_command_failure(
                    &deps.write_stdout,
                    "upgrade",
                    startup_state_error_code(&error),
                    "failed to load update settings",
                );
            } else {
                let _ = write_stderr(deps, "trogonai-agent upgrade: failed to load update settings\n");
            }
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &startup.config_diagnostics);

    let channel = options.channel.unwrap_or(startup.update_channel);
    if let Some(selected) = options.channel
        && (deps.set_user_preferences)(selected).is_err()
    {
        if options.format == OutputFormat::Json {
            let _ = write_json_command_failure(
                &deps.write_stdout,
                "upgrade",
                "SetUserPreferencesFailed",
                "failed to save update channel",
            );
        } else {
            let _ = write_stderr(deps, "trogonai-agent upgrade: failed to save update channel\n");
        }
        return RunResult::HandledFailure;
    }

    let result = (deps.run_upgrade)(channel);
    let snapshot = upgrade_snapshot_from_run_result(&result);
    let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);

    if matches!(result.outcome, UpgradeOutcome::Failed(_)) {
        RunResult::HandledFailure
    } else {
        RunResult::HandledSuccess
    }
}

/// Dispatches `trogonai-agent replay`.
///
/// Only reachable when the terminal engine itself fails replaying an already-accepted tape, not for a missing or malformed one: see [`crate::replay::run_with_output`]'s own documentation.
pub(crate) fn dispatch_replay(deps: &RunDeps, rest: &[String]) -> RunResult {
    match (deps.run_replay)(rest) {
        Ok(0) => RunResult::HandledSuccess,
        Ok(_) => RunResult::HandledFailure,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            RunResult::HandledFailure
        }
    }
}

/// What refused a workspace command that failed loading startup state.
///
/// [`trogonai_harness_workspace::WorkspaceRefusal`]'s `From<&AccessError>` covers the one case that also reaches the workspace command itself; the rest of `StartupStateError`'s variants have no workspace-shaped fault to report, so they fall back to [`WorkspaceRefusal::Unexplained`], the same fallback `workspaceErrorMessage`'s own `else` branch uses.
fn workspace_refusal_from_startup_error(error: &StartupStateError) -> WorkspaceRefusal {
    match error {
        StartupStateError::Access(access) => WorkspaceRefusal::from(access),
        StartupStateError::Paths(_)
        | StartupStateError::Settings(_)
        | StartupStateError::Credential(_)
        | StartupStateError::ProviderSelection(_)
        | StartupStateError::ProviderBind(_) => WorkspaceRefusal::Unexplained,
    }
}

/// What refused a workspace command that ran and failed.
fn workspace_refusal_from_command_error(error: &WorkspaceCommandError) -> WorkspaceRefusal {
    match error {
        WorkspaceCommandError::Access(access) => WorkspaceRefusal::from(access),
        WorkspaceCommandError::Committed(committed) => WorkspaceRefusal::from(committed),
        WorkspaceCommandError::UnknownDirectory => WorkspaceRefusal::UnknownAdditionalDirectory,
        WorkspaceCommandError::Store(store) => match store {
            StoreError::PathUnsafe | StoreError::PermissionsUnsupported => WorkspaceRefusal::SettingsPathUnsafe,
            StoreError::Unavailable => WorkspaceRefusal::SettingsStoreUnavailable,
            _ => WorkspaceRefusal::Unexplained,
        },
        WorkspaceCommandError::Root(_) | WorkspaceCommandError::Field(_) => WorkspaceRefusal::Unexplained,
    }
}

/// Dispatches `trogonai-agent workspace`.
pub(crate) fn dispatch_workspace(
    deps: &RunDeps,
    command_catalog: TopLevelRegistry,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    rest: &[String],
) -> RunResult {
    let options = match parse_workspace_args(rest) {
        Ok(options) => options,
        Err(_) => {
            let _ = write_workspace_command_error(&deps.write_stdout, &deps.write_stderr, command_catalog, rest, None);
            return RunResult::HandledFailure;
        }
    };

    let startup = match (deps.load_startup_state_without_credentials)(default_model, default_agent_step_limit) {
        Ok(startup) => startup,
        Err(error) => {
            let refusal = workspace_refusal_from_startup_error(&error);
            let _ = write_workspace_command_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                rest,
                Some(refusal),
            );
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &startup.config_diagnostics);

    let workspace_root = startup.workspace_root.as_path();

    let Some(action) = options.action.as_ref() else {
        let snapshot = WorkspaceSnapshot::from_access(workspace_root, &startup.workspace_access);
        let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);
        return RunResult::HandledSuccess;
    };

    match (deps.execute_workspace_command)(&startup.workspace_access, action) {
        Ok(WorkspaceCommandOutcome::Applied { access, mutation }) => {
            let snapshot = WorkspaceSnapshot::from_access(workspace_root, &access).with_mutation(&mutation);
            let _ = write_formatted_output(deps, &snapshot.render(options.format), options.format);
            RunResult::HandledSuccess
        }
        Ok(WorkspaceCommandOutcome::Indeterminate(reconciliation)) => {
            let _ = write_workspace_indeterminate_error(&deps.write_stdout, &deps.write_stderr, rest, &reconciliation);
            RunResult::HandledFailure
        }
        Err(failure) => {
            let refusal = workspace_refusal_from_command_error(&failure.error);
            let _ = write_workspace_command_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                rest,
                Some(refusal),
            );
            RunResult::HandledFailure
        }
    }
}

/// Whether `command` may carry `--add-dir` or `--no-additional-dirs`.
#[must_use]
fn command_supports_workspace_modifiers(command: &Command) -> bool {
    matches!(
        command,
        Command::Interactive
            | Command::Ask(_)
            | Command::Acp(_)
            | Command::Pr(_)
            | Command::Issue(_)
            | Command::ResumeSession(_)
    )
}

/// Reports that a workspace-launch modifier was given to a command with no
/// workspace to open it in.
fn write_workspace_modifier_usage(deps: &RunDeps) -> io::Result<()> {
    write_stderr(
        deps,
        "trogonai-agent: --add-dir and --no-additional-dirs are only supported for \
         interactive, resume, ask, ACP, PR, and issue launches\n",
    )
}

/// Reports that a model-route launch modifier was given to a non-interactive
/// command.
fn write_model_modifier_usage(deps: &RunDeps) -> io::Result<()> {
    write_stderr(
        deps,
        "trogonai-agent: --provider, --model, --effort, --fast, and --ultrafast apply to interactive \
         sessions; for one-shot runs pass model flags after `trogonai-agent ask`\n",
    )
}

/// Reports a session or background record lookup failure, falling back to
/// `error`'s own `Display` when [`write_lookup_failure`] has no message for
/// its name.
fn report_lookup_failure(
    deps: &RunDeps,
    kind: &str,
    error_name: &str,
    error: &impl std::fmt::Display,
    format: OutputFormat,
) -> RunResult {
    if let Ok(false) = write_lookup_failure(&deps.write_stdout, &deps.write_stderr, kind, error_name, format) {
        let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
    }
    RunResult::HandledFailure
}

fn no_latest_session_name(error: &NoLatestSessionError) -> &'static str {
    match error {
        NoLatestSessionError::NoneSaved => "NoSavedSessions",
        NoLatestSessionError::NoneReadable => "NoReadableSessions",
    }
}

/// Encodes a session-list continuation cursor.
///
/// Mirrors the exact `v1:<updated at ms>:<id>` shape `super::parse::parse_session_list_args`'s cursor parser round-trips, since no shared formatter exists for the encode direction.
fn format_session_list_cursor(summary: &SessionSummary) -> String {
    format!("v1:{}:{}", summary.updated_at_ms.as_millis(), summary.id)
}

/// Dispatches `trogonai-agent session`.
pub(crate) fn dispatch_session(deps: &RunDeps, command_catalog: TopLevelRegistry, rest: &[String]) -> RunResult {
    if rest.first().map(String::as_str) == Some("recover") {
        let recovery = match parse_session_recovery_args(&rest[1..]) {
            Ok(options) => options,
            Err(err) => {
                let _ = write_usage_or_json_error(
                    &deps.write_stdout,
                    &deps.write_stderr,
                    command_catalog,
                    TopLevelKind::Session,
                    "session",
                    err.name(),
                    &rest[1..],
                );
                return RunResult::HandledFailure;
            }
        };

        let workspace_root = match (deps.realpath_cwd)() {
            Ok(path) => path,
            Err(error) => {
                let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
                return RunResult::HandledFailure;
            }
        };

        let result = match (deps.recover_session)(&workspace_root, &recovery.session_id) {
            Ok(result) => result,
            Err(error) => {
                return report_lookup_failure(deps, "session", error.name(), &error, recovery.format);
            }
        };

        let text = SessionRecoverySnapshot::new(&result).render(recovery.format);
        let _ = write_formatted_output(deps, &text, recovery.format);
        return if result.status == SessionRecoveryStatus::Recovered {
            RunResult::HandledSuccess
        } else {
            RunResult::HandledFailure
        };
    }

    if rest.first().map(String::as_str) == Some("migrate") {
        let migration = match parse_session_migration_args(&rest[1..]) {
            Ok(options) => options,
            Err(err) => {
                let _ = write_usage_or_json_error(
                    &deps.write_stdout,
                    &deps.write_stderr,
                    command_catalog,
                    TopLevelKind::Session,
                    "session",
                    err.name(),
                    &rest[1..],
                );
                return RunResult::HandledFailure;
            }
        };

        let workspace_root = match (deps.realpath_cwd)() {
            Ok(path) => path,
            Err(error) => {
                let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
                return RunResult::HandledFailure;
            }
        };

        let result = match (deps.migrate_session)(&workspace_root, &migration.session_id, migration.allow_large) {
            Ok(result) => result,
            Err(error) => {
                return report_lookup_failure(deps, "session", error.name(), &error, migration.format);
            }
        };

        let text = SessionMigrationSnapshot::new(&result).render(migration.format);
        let _ = write_formatted_output(deps, &text, migration.format);
        return RunResult::HandledSuccess;
    }

    let options = match parse_session_detail_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Session,
                "session",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let Some(target) = options.target else {
        let _ = write_usage_or_json_error(
            &deps.write_stdout,
            &deps.write_stderr,
            command_catalog,
            TopLevelKind::Session,
            "session",
            InvalidSessionDetailArgsError.name(),
            rest,
        );
        return RunResult::HandledFailure;
    };

    let workspace_root = match (deps.realpath_cwd)() {
        Ok(path) => path,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };

    match target {
        SessionDetailTarget::Last => match (deps.load_latest_session_summary)(&workspace_root) {
            Ok(summary) => {
                let text = SessionSummarySnapshot::new(&summary).render(options.format);
                let _ = write_formatted_output(deps, &text, options.format);
                RunResult::HandledSuccess
            }
            Err(error) => {
                report_lookup_failure(deps, "session", no_latest_session_name(&error), &error, options.format)
            }
        },
        SessionDetailTarget::Id(id) => match (deps.load_session_detail)(&workspace_root, &id) {
            Ok(session) => {
                let text = SessionDetailSnapshot::new(&session).render(options.format);
                let _ = write_formatted_output(deps, &text, options.format);
                RunResult::HandledSuccess
            }
            Err(error) => {
                if let Ok(false) = write_session_detail_failure(
                    &deps.write_stdout,
                    &deps.write_stderr,
                    &id,
                    error.name(),
                    options.format,
                ) {
                    let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
                }
                RunResult::HandledFailure
            }
        },
    }
}

/// Dispatches `trogonai-agent sessions`.
pub(crate) fn dispatch_sessions(deps: &RunDeps, command_catalog: TopLevelRegistry, rest: &[String]) -> RunResult {
    let options = match parse_session_list_args(rest) {
        Ok(options) => options,
        Err(err) => {
            let _ = write_usage_or_json_error(
                &deps.write_stdout,
                &deps.write_stderr,
                command_catalog,
                TopLevelKind::Sessions,
                "sessions",
                err.name(),
                rest,
            );
            return RunResult::HandledFailure;
        }
    };

    let workspace_root = match (deps.realpath_cwd)() {
        Ok(path) => path,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };

    let page = match (deps.list_sessions_page)(&workspace_root, options.scope, options.continuation, options.limit) {
        Ok(page) => page,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent: {error}\n"));
            return RunResult::HandledFailure;
        }
    };

    let next_cursor = page.summaries.last().map(format_session_list_cursor);
    let listing = SessionListSnapshot::new(&page.summaries);
    let listing = match (page.has_more, next_cursor.as_deref()) {
        (false, _) => listing,
        (true, Some(cursor)) => listing.with_more(Continuation::From(cursor)),
        (true, None) => listing.with_more(Continuation::Unavailable),
    };

    let snapshot = listing
        .with_skipped_invalid(page.skipped_invalid)
        .for_scope(options.scope);
    let text = snapshot.render(options.format);
    let _ = write_formatted_output(deps, &text, options.format);
    RunResult::HandledSuccess
}

/// Dispatches a command whose `RunDeps` seam, or whose sibling module's entry
/// point, has not landed in this workspace yet.
///
/// This keeps every arm of [`run_non_interactive_with_deps`]'s match dispatching something, rather than a placeholder that would need touching again the moment any single arm above is ready; replace each call site with the real dispatch as its seam lands, in place, without waiting for every other one.
fn dispatch_not_yet_wired(deps: &RunDeps, command_name: &str) -> RunResult {
    let _ = write_stderr(
        deps,
        &format!("trogonai-agent {command_name}: not yet available in this build\n"),
    );
    RunResult::HandledFailure
}

/// Builds the drafting prompt for a `.pr` or `.issue` workflow invocation.
///
/// Called by [`run_github_workflow`].
#[allow(clippy::result_large_err)]
fn github_workflow_prompt(
    deps: &RunDeps,
    workflow: trogonai_harness_tools::github::Workflow,
    context: &str,
) -> Result<String, RunResult> {
    let snapshot = futures_executor::block_on(trogonai_harness_tools::github::git_snapshot(&*deps.process));
    trogonai_harness_tools::github::build_prompt(workflow, context, &snapshot).map_err(|_not_git_repository| {
        let _ = write_stderr(deps, "trogonai-agent pr: requires running inside a git repository\n");
        RunResult::HandledFailure
    })
}

/// Parses the draft from the completed final response only, so text the model
/// wrote before a tool call never becomes the title or body.
///
/// Called by [`run_github_workflow`].
#[allow(clippy::result_large_err)]
fn parse_github_draft(
    deps: &RunDeps,
    workflow: trogonai_harness_tools::github::Workflow,
    run_result: &crate::ask::run::PromptRunResult,
) -> Result<trogonai_harness_tools::github::Draft, RunResult> {
    draft_from_run(run_result).map_err(|malformed| {
        let message = match workflow {
            trogonai_harness_tools::github::Workflow::PullRequest => {
                "trogonai-agent pr: failed to parse drafted PR title/body"
            }
            trogonai_harness_tools::github::Workflow::Issue => {
                "trogonai-agent issue: failed to parse drafted issue title/body"
            }
        };
        let _ = write_stderr(deps, &format!("{message}: {malformed}\n"));
        RunResult::HandledFailure
    })
}

fn draft_from_run(
    run_result: &crate::ask::run::PromptRunResult,
) -> Result<trogonai_harness_tools::github::Draft, trogonai_harness_tools::github::MalformedDraftError> {
    trogonai_harness_tools::github::Draft::parse(run_result.final_source.as_deref().unwrap_or_default())
}

/// Reports what `gh` did with a finished draft.
///
/// Called by [`run_github_workflow`].
fn report_github_publish(
    deps: &RunDeps,
    workflow: trogonai_harness_tools::github::Workflow,
    published: trogonai_harness_tools::github::Published,
) -> RunResult {
    match published {
        trogonai_harness_tools::github::Published::Created { detail } => {
            let _ = write_stdout(deps, &detail);
            let _ = write_stdout(deps, "\n");
            RunResult::HandledSuccess
        }
        trogonai_harness_tools::github::Published::Refused { reason } => {
            let prefix = match workflow {
                trogonai_harness_tools::github::Workflow::PullRequest => "trogonai-agent pr: ",
                trogonai_harness_tools::github::Workflow::Issue => "trogonai-agent issue: ",
            };
            let _ = write_stderr(deps, prefix);
            let _ = write_stderr(deps, &reason);
            let _ = write_stderr(deps, "\n");
            RunResult::HandledFailure
        }
    }
}

/// Runs a `.pr` or `.issue` workflow end to end: drafts a prompt, runs it
/// through the ask agent loop, and either publishes the captured draft or
/// streams the direct answer straight through.
///
/// Composes [`github_workflow_prompt`], [`parse_github_draft`] and [`report_github_publish`] around `crate::ask::run::run_prompt` and `run_prompt_capture`, both of which have since landed; the `.pr` and `.issue` arms of [`run_non_interactive_with_deps`] call straight into this function.
fn run_github_workflow(
    deps: &RunDeps,
    cfg: &Config<'_, NativeHttpTransport>,
    modifiers: &LaunchModifiers,
    workflow: trogonai_harness_tools::github::Workflow,
    rest: &[String],
) -> RunResult {
    let opts = super::parse::parse_workflow_args(rest);

    let prompt = match github_workflow_prompt(deps, workflow, &opts.context) {
        Ok(prompt) => prompt,
        Err(result) => return result,
    };

    let workflow_cfg = super::support::workflow_config_with_launch_modifiers(cfg, modifiers);

    if !opts.create {
        return match crate::ask::run::run_prompt(
            &prompt,
            opts.auto_permission,
            workflow_cfg,
            cfg.launch.context_registry.clone(),
            cfg.launch.tool_registry.clone(),
        ) {
            Ok(0) => RunResult::HandledSuccess,
            Ok(_nonzero_exit_code) => RunResult::HandledFailure,
            Err(error) => {
                let _ = write_stderr(deps, &format!("trogonai-agent {}: {error}\n", workflow.subcommand()));
                RunResult::HandledFailure
            }
        };
    }

    let run_result = match crate::ask::run::run_prompt_capture(
        &prompt,
        opts.auto_permission,
        workflow_cfg,
        cfg.launch.context_registry.clone(),
        cfg.launch.tool_registry.clone(),
    ) {
        Ok(run_result) => run_result,
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent {}: {error}\n", workflow.subcommand()));
            return RunResult::HandledFailure;
        }
    };

    if run_result.exit_code != 0 {
        return RunResult::HandledFailure;
    }

    let draft = match parse_github_draft(deps, workflow, &run_result) {
        Ok(draft) => draft,
        Err(result) => return result,
    };

    match futures_executor::block_on(trogonai_harness_tools::github::publish(
        &*deps.process,
        workflow,
        &draft,
    )) {
        Ok(published) => report_github_publish(deps, workflow, published),
        Err(error) => {
            let _ = write_stderr(deps, &format!("trogonai-agent {}: {error}\n", workflow.subcommand()));
            RunResult::HandledFailure
        }
    }
}

/// Dispatches a fully parsed non-interactive command.
///
/// See [`dispatch_not_yet_wired`] for the arms still waiting on a seam or a sibling module's entry point.
pub(crate) fn run_non_interactive_with_deps(
    launch: &NonInteractiveLaunch,
    cfg: &Config<'_, NativeHttpTransport>,
    deps: &RunDeps,
) -> RunResult {
    let command_catalog = cfg.command_catalog;
    let modifiers = &launch.global_args.modifiers;

    if modifiers.has_workspace_modifiers() && !command_supports_workspace_modifiers(&launch.command) {
        let _ = write_workspace_modifier_usage(deps);
        return RunResult::HandledFailure;
    }

    if (modifiers.has_model_overrides()
        || !modifiers.run_settings.is_empty()
        || modifiers.permission_override.is_some())
        && !matches!(
            launch.command,
            Command::Ask(_) | Command::Pr(_) | Command::Issue(_) | Command::Acp(_)
        )
    {
        let _ = write_model_modifier_usage(deps);
        return RunResult::HandledFailure;
    }

    if is_version_flag(&launch.effective_args[0]) {
        if launch.effective_args.len() != 1 {
            let _ = write_stderr(deps, VERSION_USAGE);
            return RunResult::HandledFailure;
        }
        let _ = write_stdout(deps, &cfg.version);
        let _ = write_stdout(deps, "\n");
        return RunResult::HandledSuccess;
    }

    if let Some(kind) = top_level_help_request(command_catalog, &launch.effective_args) {
        if let Some(text) = render_top_level_command_help(command_catalog, kind) {
            let _ = write_stdout(deps, &text);
        }
        return RunResult::HandledSuccess;
    }

    match &launch.command {
        Command::Interactive | Command::ResumeSession(_) => unreachable!(
            "parse_interactive_launch only returns a NonInteractiveLaunch for \
             a command other than these two"
        ),
        Command::Help => dispatch_help(deps, command_catalog, &cfg.version),
        Command::Config(rest) => super::config::dispatch(
            rest,
            cfg.config_command.as_ref(),
            &deps.write_stdout,
            &deps.write_stderr,
        ),
        Command::ChildOutput(_) => {
            let _ = write_stderr(deps, "trogonai-agent child-output: native operator host unavailable\n");
            RunResult::HandledFailure
        }
        Command::Completion(rest) => {
            super::completion::dispatch(rest, command_catalog, &deps.write_stdout, &deps.write_stderr)
        }
        Command::Login(rest) => dispatch_login(deps, rest),
        Command::Logout(rest) => dispatch_logout(deps, rest),
        Command::Teams(rest) => dispatch_teams(deps, rest),
        Command::Provider(rest) => dispatch_provider(deps, rest),
        Command::Acp(rest) => dispatch_acp(deps, rest, modifiers.clone()),
        Command::Setup(rest) => dispatch_setup(
            deps,
            command_catalog,
            cfg.launch.secret_store.as_ref(),
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            rest,
        ),
        Command::Status(rest) => dispatch_status(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            cfg.build_channel,
            &cfg.revision,
            cfg.inspect_mcp_profile_config.as_ref(),
            &cfg.launch.mode_registry,
            rest,
        ),
        Command::Permissions(rest) => dispatch_permissions(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            rest,
        ),
        Command::Models(rest) => dispatch_models(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            cfg.launch.gateway_models_path.as_str(),
            &cfg.launch.gateway_provider,
            &|bundle, credential| {
                let timing = trogonai_harness_gateway::ConfiguredStreamTiming::new(
                    std::sync::Arc::new(SystemClock::new()),
                    std::sync::Arc::new(trogonai_harness_host_native::BlockingTimer),
                );
                futures_executor::block_on(bundle.live_catalog(
                    cfg.launch.gateway_provider.transport(),
                    &timing,
                    credential,
                    &trogonai_harness_host::cancel::CancelToken::new(),
                ))
            },
            &SystemClock::new(),
            rest,
        ),
        Command::Credits(rest) => dispatch_credits(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            &cfg.launch.gateway_provider,
            &SystemClock::new(),
            rest,
        ),
        Command::Unknown(name) => dispatch_unknown(deps, command_catalog, &cfg.version, name),
        Command::Ask(rest) => {
            let ask_cfg = super::support::workflow_config_with_launch_modifiers(cfg, modifiers);
            match (deps.run_ask)(
                rest,
                ask_cfg,
                cfg.launch.context_registry.clone(),
                cfg.launch.tool_registry.clone(),
            ) {
                Ok(0) => RunResult::HandledSuccess,
                // A headless run's code says why it failed; a script reads it,
                // so it reaches the process unchanged.
                Ok(exit_code) => RunResult::HandledExit(exit_code),
                Err(error) => {
                    let _ = write_stderr(deps, &format!("trogonai-agent ask: {error}\n"));
                    RunResult::HandledFailure
                }
            }
        }
        Command::Pr(rest) => run_github_workflow(
            deps,
            cfg,
            modifiers,
            trogonai_harness_tools::github::Workflow::PullRequest,
            rest,
        ),
        Command::Issue(rest) => run_github_workflow(
            deps,
            cfg,
            modifiers,
            trogonai_harness_tools::github::Workflow::Issue,
            rest,
        ),
        Command::Doctor(rest) => dispatch_doctor(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            cfg.inspect_mcp_profile_config.as_ref(),
            rest,
        ),
        Command::Lint(rest) => dispatch_lint(deps, command_catalog, rest),
        Command::Session(rest) => dispatch_session(deps, command_catalog, rest),
        Command::Sessions(rest) => dispatch_sessions(deps, command_catalog, rest),
        Command::Usage(rest) => dispatch_usage(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            rest,
        ),
        Command::Upgrade(rest) => dispatch_upgrade(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            rest,
        ),
        Command::Replay(rest) => dispatch_replay(deps, rest),
        Command::Workspace(rest) => dispatch_workspace(
            deps,
            command_catalog,
            cfg.launch.default_model.as_str(),
            cfg.launch.default_agent_step_limit,
            rest,
        ),
        Command::Mcp(rest) => super::mcp_dispatch::run_top_level_mcp(rest, cfg, deps),
        Command::Lsp(rest) => super::lsp_dispatch::run_top_level_lsp(rest, cfg, deps),
    }
}

/// Parses `args`, then dispatches straight through when it names a
/// non-interactive command, so a caller only ever gets back an interactive
/// launch left to start.
///
/// `entry::run_before_interactive` reaches the same exit code either way, so nothing observes the difference.
///
/// # Errors
///
/// Never returns `Err` today; the signature matches
/// `crate::entry::RunIfRequestedFn`, which entry.rs owns and calls this
/// through.
pub fn run_if_requested(
    args: &[String],
    cfg: &Config<'_, NativeHttpTransport>,
    deps: &RunDeps,
) -> Result<RunResult, crate::entry::DispatchError> {
    match parse_interactive_launch(args, cfg.command_catalog) {
        Ok(InteractiveLaunchParseResult::Interactive(launch)) => Ok(RunResult::Interactive(launch)),
        Ok(InteractiveLaunchParseResult::NonInteractive(launch)) => {
            Ok(run_non_interactive_with_deps(&launch, cfg, deps))
        }
        Err(ParseInteractiveLaunchError::RecordRequested(_)) => {
            let _ = write_stderr(deps, RECORD_MODIFIER_USAGE);
            Ok(RunResult::HandledFailure)
        }
        Err(ParseInteractiveLaunchError::Resume(_)) => {
            let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Resume);
            Ok(RunResult::HandledFailure)
        }
        Err(ParseInteractiveLaunchError::GlobalLaunchArgs(inner)) => {
            let detail = global_launch_error_message(&inner).map_or_else(
                || format!("invalid global launch option: {}", inner.name()),
                ToOwned::to_owned,
            );
            let _ = write_stderr(deps, &format!("trogonai-agent: {detail}\n"));
            let _ = write_stderr(
                deps,
                "usage: trogonai-agent [--context-limit NAME=BYTES|off] [--add-dir PATH]... \
                 [--no-additional-dirs] [--provider <name>] [--model <id>] \
                 [--effort <level>] [--fast|--no-fast] [--ultrafast|--no-ultrafast] <command>\n",
            );
            Ok(RunResult::HandledFailure)
        }
    }
}

#[cfg(test)]
mod tests;
