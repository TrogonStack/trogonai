//! What was typed, before anything runs.
//!
//! [`Config`] is the CLI's own entry-point configuration.

#![expect(
    dead_code,
    reason = "Types and parsers are retained for command-dispatch integration."
)]

mod constants;

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub(crate) use crate::ask::run::{LoadMcpRuntimeError, LoadMcpRuntimeFn};

/// Adds one MCP profile server.
pub(crate) type AddMcpProfileServerFn = Rc<dyn Fn(AddIntent) -> Result<ProfileAddResult, String>>;

/// Removes one MCP profile server.
pub(crate) type RemoveMcpProfileServerFn = Rc<dyn Fn(String) -> Result<ProfileRemoveResult, String>>;

/// Changes project-scoped MCP trust.
/// What `trogonai-agent lsp` asks about the workspace's language servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LanguageServerTrustRequest {
    /// Lists the configured servers and whether each runs.
    List,
    /// Approves a workspace server's current command.
    Approve(String),
    /// Declines a workspace server.
    Reject(String),
    /// Forgets the decision about a workspace server.
    Forget(String),
}

/// Answers `trogonai-agent lsp` for one workspace, with the text to print.
pub(crate) type LanguageServerTrustFn = Rc<dyn Fn(&Path, LanguageServerTrustRequest) -> Result<String, String>>;

pub(crate) type AttemptProjectMcpMutationFn =
    Rc<dyn Fn(&Path, trogonai_harness_config::ProjectMcpAction) -> Result<(), String>>;
use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use crate::surface::support::SessionDetailLookupError;
pub use constants::RECORD_MODIFIER_USAGE;
pub(crate) use constants::UPGRADE_RELAUNCH_ARG;
use constants::{RESUME_ID_ALIAS_PREFIX, RESUME_PICKER_ALIAS};
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::startup_state::{StartupState, StartupStateError, StartupStatus};
use trogonai_harness_commands::{TopLevelKind, TopLevelRegistry};
use trogonai_harness_config::CommandFailureError as WorkspaceCommandFailure;
use trogonai_harness_config::LimitOverride;
use trogonai_harness_config::context_limits::ContextLimitError;
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_host::Environment;
use trogonai_harness_host::HomeDirectory;
use trogonai_harness_host::ProcessSpawn;
use trogonai_harness_host::secrets::UrlOpener;
use trogonai_harness_mcp::command_provider::{AddIntent, ProfileAddResult, ProfileRemoveResult};
use trogonai_harness_mcp::contract::{ProfileConfigDiagnostic, ProfileConfigInspector};
use trogonai_harness_session::resume::WritableResumeError;
use trogonai_harness_session::{
    InvalidSessionListLimitError, NoLatestSessionError, ResumableSessionContinuation, SessionListPage,
    SessionListScope, SessionMigrationResult, SessionRecoveryResult, SessionSummary, StoredSession,
};
use trogonai_harness_skills::contract::RootPolicy;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Channel, OutputFormat, SessionId, UnixMillis};
use trogonai_harness_upgrade::RunResult as UpgradeRunResult;
use trogonai_harness_usage::view::Period as UsagePeriod;
use trogonai_harness_workspace::{Action, CommandOutcome as WorkspaceCommandOutcome, WorkspaceAccess};

/// What was typed on the command line, before any of it has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// No subcommand, or one that only names the interactive launch.
    Interactive,
    /// `trogonai-agent help`.
    Help,
    /// `trogonai-agent config`.
    Config(Vec<String>),
    /// `trogonai-agent child-output`.
    ChildOutput(Vec<String>),
    /// `trogonai-agent completion`.
    Completion(Vec<String>),
    /// `trogonai-agent ask`.
    Ask(Vec<String>),
    /// `trogonai-agent acp`.
    Acp(Vec<String>),
    /// `trogonai-agent pr`.
    Pr(Vec<String>),
    /// `trogonai-agent issue`.
    Issue(Vec<String>),
    /// `trogonai-agent login`.
    Login(Vec<String>),
    /// `trogonai-agent logout`.
    Logout(Vec<String>),
    /// `trogonai-agent setup`.
    Setup(Vec<String>),
    /// `trogonai-agent status`.
    Status(Vec<String>),
    /// `trogonai-agent permissions`.
    Permissions(Vec<String>),
    /// `trogonai-agent models`.
    Models(Vec<String>),
    /// `trogonai-agent doctor`.
    Doctor(Vec<String>),
    /// `trogonai-agent lint`.
    Lint(Vec<String>),
    /// `trogonai-agent teams`.
    Teams(Vec<String>),
    /// `trogonai-agent session`.
    Session(Vec<String>),
    /// `trogonai-agent sessions`.
    Sessions(Vec<String>),
    /// `trogonai-agent resume`, the top-level resume alias, or a bare `--resume`.
    ResumeSession(ResumeInvocation),
    /// `trogonai-agent credits`.
    Credits(Vec<String>),
    /// `trogonai-agent usage`.
    Usage(Vec<String>),
    /// `trogonai-agent upgrade`.
    Upgrade(Vec<String>),
    /// `trogonai-agent replay`.
    Replay(Vec<String>),
    /// `trogonai-agent workspace`.
    Workspace(Vec<String>),
    /// `trogonai-agent mcp`.
    Mcp(Vec<String>),
    /// `trogonai-agent lsp`.
    Lsp(Vec<String>),
    /// `trogonai-agent provider`.
    Provider(Vec<String>),
    /// A token that named no known command.
    Unknown(String),
}

/// A resume request and whether it arrived through the top-level alias
/// (`trogonai-agent --resume-<id>`, `trogonai-agent -r`) rather than the `trogonai-agent resume` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeInvocation {
    pub(crate) args: Vec<String>,
    pub(crate) top_level_alias: bool,
}

/// Which session an interactive launch should resume, and how it was asked
/// for.
///
/// This is not [`trogonai_harness_session::ResumeTarget`]: that type names a session once one has already been chosen, so it has no way to say "open the picker". This type is the earlier, richer question parsing itself has to answer, [`ResumeTarget::Pick`] included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeTarget {
    /// Open the picker and let a person choose.
    Pick,
    /// Whichever session was written last.
    Last,
    /// A particular session, named by the argument text as given.
    Id(String),
}

/// Launch-time overrides parsed off the global argument list, ahead of
/// whichever command runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaunchModifiers {
    /// Validated process-only preferences, never durable authority.
    pub run_settings: trogonai_harness_config::settings_registry::RunSettings,
    /// Explicit typed permission mode for this run.
    pub permission_override: Option<trogonai_harness_contracts::permission::PermissionMode>,
    /// Context-window limit overrides from the global argument list.
    pub context_limit_overrides: Vec<LimitOverride>,
    /// Extra workspace directories from `--add-dir`.
    pub additional_directories: Vec<PathBuf>,
    /// Whether saved directories should be ignored for this launch.
    pub saved_directories_suppressed: bool,
    /// Provider route named before the command, when any.
    pub provider_override: Option<ProviderId>,
    /// Model named before the command, when any.
    pub model_override: Option<String>,
    /// Reasoning effort named before the command, when any.
    pub effort_override: Option<ReasoningEffort>,
    /// Fast mode named before the command, when any.
    pub fast_override: Option<bool>,
    /// Process-only premium latency override.
    pub service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
}

impl LaunchModifiers {
    /// Whether any modifier here reaches beyond the workspace root itself.
    #[must_use]
    pub(crate) fn has_workspace_modifiers(&self) -> bool {
        !self.additional_directories.is_empty() || self.saved_directories_suppressed
    }

    /// Whether any model-route modifier was parsed ahead of the command.
    #[must_use]
    pub(crate) fn has_model_overrides(&self) -> bool {
        self.provider_override.is_some()
            || self.model_override.is_some()
            || self.effort_override.is_some()
            || self.fast_override.is_some()
            || self.service_tier_override.is_some()
    }
}

/// Everything parsed for a launch that will hand off to the interactive
/// terminal UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InteractiveLaunch {
    /// Session the launch asked to resume, when any.
    pub requested_resume: Option<ResumeTarget>,
    /// Whether this process is the post-upgrade relaunch.
    pub upgrade_relaunch: bool,
    /// Whether session recording was requested.
    pub record_requested: bool,
    /// Global launch modifiers parsed ahead of the command.
    pub modifiers: LaunchModifiers,
}

/// What came of asking whether a non-interactive command should run before
/// interactive startup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum RunResult {
    /// No non-interactive command ran; here is the interactive launch that
    /// was parsed instead.
    Interactive(InteractiveLaunch),
    /// A non-interactive command ran and succeeded.
    HandledSuccess,
    /// A non-interactive command ran and failed.
    HandledFailure,
    /// A non-interactive command asked to exit with a specific code.
    HandledExit(u8),
}

/// Why [`record_requested`] could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordRequestedError {
    /// `--record` appeared, but not in a shape that only makes sense for an
    /// interactive startup (bare, or trailing a bare `resume`/`--resume`).
    #[error("record modifier requires interactive startup")]
    RecordModifierRequiresInteractive,
}

/// Whether the global argument list asks to open a new session recording.
pub fn record_requested(args: &[String]) -> Result<bool, RecordRequestedError> {
    let count = args.iter().filter(|arg| arg.as_str() == "--record").count();
    if count == 0 {
        return Ok(false);
    }
    if count != 1 {
        return Err(RecordRequestedError::RecordModifierRequiresInteractive);
    }
    if args.len() == 1 && args[0] == "--record" {
        return Ok(true);
    }
    if args.len() >= 2 && (args[0] == "resume" || args[0] == "--resume") && args[args.len() - 1] == "--record" {
        return Ok(true);
    }
    Err(RecordRequestedError::RecordModifierRequiresInteractive)
}

/// The CLI's own entry-point configuration.
///
/// See the module doc for why this composes
/// [`trogonai_harness_agent::launch_config::LaunchConfig`] rather than re-declaring its
/// fields.
pub struct Config<'cfg, Transport> {
    /// The launch configuration this run's interactive session, if any, would open with.
    pub(crate) launch: LaunchConfig<Transport>,
    /// The version banner.
    pub(crate) version: String,
    /// The build's source revision.
    pub(crate) revision: String,
    /// Which update channel this build was published on.
    pub(crate) build_channel: Channel,
    /// Whether first prompts may generate session titles.
    pub(crate) session_titles: bool,
    /// Every top-level command, for parsing and for help rendering.
    pub(crate) command_catalog: TopLevelRegistry,
    pub(crate) mcp_tracer: trogonai_harness_host::Tracer,
    pub(crate) config_command: Option<crate::surface::config::CommandFn>,
    /// Opens a URL in whatever the host considers a browser.
    pub url_opener: Box<dyn UrlOpener>,
    /// Which roots `trogonai` looks for skills under.
    pub(crate) skill_root_policy: RootPolicy<'cfg>,
    /// Looks at the user-level MCP profile configuration without connecting
    /// to anything, for `trogonai-agent doctor`.
    pub(crate) inspect_mcp_profile_config: Box<dyn ProfileConfigInspector>,
    /// Loads the MCP runtime this run should talk to, if any.
    pub load_mcp_runtime: LoadMcpRuntimeFn,
    /// Adds one server to the profile MCP document.
    pub(crate) add_mcp_profile_server: AddMcpProfileServerFn,
    /// Removes one server from the profile MCP document.
    pub(crate) remove_mcp_profile_server: RemoveMcpProfileServerFn,
    /// Changes which workspace MCP servers are trusted.
    pub(crate) attempt_project_mcp_mutation: AttemptProjectMcpMutationFn,
    /// Lists and changes which workspace language servers are trusted.
    pub(crate) language_server_trust: LanguageServerTrustFn,
    /// Resolves which credential a run authenticates with.
    pub credential_resolver: &'cfg trogonai_harness_auth::credentials::CredentialResolver<'cfg>,
    /// Answers the web search tool's queries.
    pub search_provider: Arc<dyn trogonai_harness_tooling::web_search_provider::SearchProvider>,
    /// Credential cell shared by the Gateway stream and web-search providers.
    pub gateway_credential: Option<trogonai_harness_acp::resolved_credential::ResolvedCredential>,
    /// Host environment for top-level MCP connect and authentication.
    pub(crate) environment: Arc<dyn Environment>,
    /// The shell native commands start in, shared by every reader.
    pub command_shell: Arc<dyn trogonai_harness_permissions::CommandShellSource>,
    /// Credential, attach, and catalog seams shared by `trogonai-agent mcp list`, `auth`
    /// and `logout`.
    pub(crate) mcp_seams: Rc<crate::ask::mcp_seams::AskMcpSeams>,
}

/// `trogonai-agent <command>` with no options of its own beyond `--json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalSurfaceOptions {
    pub(crate) format: OutputFormat,
}

impl Default for LocalSurfaceOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
        }
    }
}

/// Parsed `trogonai-agent upgrade` options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UpgradeOptions {
    pub(crate) format: OutputFormat,
    pub(crate) channel: Option<Channel>,
}

impl Default for UpgradeOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            channel: None,
        }
    }
}

/// Parsed `trogonai-agent sessions` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionListOptions {
    pub(crate) format: OutputFormat,
    pub(crate) scope: SessionListScope,
    pub(crate) limit: usize,
    pub(crate) continuation: Option<ResumableSessionContinuation>,
}

impl Default for SessionListOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            scope: SessionListScope::default(),
            limit: trogonai_harness_session::SESSION_LIST_MAX_LIMIT,
            continuation: None,
        }
    }
}

/// Parsed `trogonai-agent usage` options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UsageOptions {
    pub(crate) format: OutputFormat,
    pub(crate) period: UsagePeriod,
}

impl Default for UsageOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            period: UsagePeriod::Month,
        }
    }
}

/// Parsed `trogonai-agent workspace` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceOptions {
    pub(crate) format: OutputFormat,
    pub(crate) action: Option<Action>,
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            action: None,
        }
    }
}

/// Which session `trogonai-agent session` should read.
///
/// `trogonai-agent session` names one saved session and reads it, so it has no reach for
/// the picker `ResumeTarget` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionDetailTarget {
    /// Whichever session was written last.
    Last,
    /// A particular session, named by the argument text as given.
    Id(String),
}

/// Parsed `trogonai-agent session` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionDetailOptions {
    pub(crate) format: OutputFormat,
    pub(crate) target: Option<SessionDetailTarget>,
}

impl Default for SessionDetailOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            target: None,
        }
    }
}

/// Parsed options for the session migration command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionMigrationOptions {
    pub(crate) format: OutputFormat,
    pub(crate) session_id: String,
    pub(crate) allow_large: bool,
}

/// Parsed options for the session recovery command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionRecoveryOptions {
    pub(crate) format: OutputFormat,
    pub(crate) session_id: String,
}

/// Parsed `trogonai-agent acp` options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpOptions {
    pub(crate) run_modifiers: LaunchModifiers,
    pub(crate) service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    pub(crate) model: Option<String>,
    pub(crate) log_file: Option<String>,
}

/// Parsed options for the GitHub workflow setup command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowOptions {
    pub(crate) auto_permission: bool,
    pub(crate) create: bool,
    pub(crate) context: String,
}

/// Writes one blob of text to a stream.
pub type WriteFn = Rc<dyn Fn(&str) -> std::io::Result<()>>;

/// Loads what a run has decided before its first turn, with credentials resolved.
pub(crate) type LoadStartupStateFn = Rc<dyn Fn(&str, MaxAgentSteps) -> Result<StartupState, StartupStateError>>;

/// Loads startup state for the model catalog path, which has no profile to read.
pub(crate) type LoadCatalogStartupStateFn = Rc<dyn Fn(&str, MaxAgentSteps) -> Result<StartupState, StartupStateError>>;

/// Loads startup state without resolving a credential.
pub(crate) type LoadStartupStateWithoutCredentialsFn =
    Rc<dyn Fn(&str, MaxAgentSteps) -> Result<StartupState, StartupStateError>>;

/// Lints the workspace's instruction and skill files for `trogonai-agent lint`:
/// the paths named (none for all of them) to the report, or why it could not run.
pub(crate) type LintGuidanceFn = Rc<dyn Fn(&[String]) -> Result<trogonai_harness_guidance::Report, LintGuidanceError>>;

/// Why `trogonai-agent lint` could not run at all.
#[derive(Debug, thiserror::Error)]
pub enum LintGuidanceError {
    /// The workspace and its configuration directories could not be found.
    #[error(transparent)]
    Workspace(#[from] trogonai_harness_agent::startup_state::StartupStateError),
    /// Settings could not be read, so the limits files are held to are unknown.
    #[error(transparent)]
    Settings(#[from] trogonai_harness_config::LoadError),
    /// The workspace or a named path could not be read.
    #[error(transparent)]
    Gather(#[from] trogonai_harness_guidance::GatherError),
}

/// Loads the startup status snapshot `trogonai-agent status` and `trogonai-agent doctor` report.
pub(crate) type LoadStartupStatusFn = Rc<dyn Fn(&str, MaxAgentSteps) -> Result<StartupStatus, StartupStateError>>;

/// Reads one environment variable.
pub(crate) type GetenvFn = Rc<dyn Fn(&str) -> Option<String>>;

/// Reads a secret key from the terminal without echoing it, writing prompts through the given [`WriteFn`].
pub(crate) type ReadMaskedKeyFn = Rc<dyn Fn(WriteFn) -> std::io::Result<String>>;

/// Reports whether masked terminal input is available on this host.
pub(crate) type SetupTerminalAvailableFn = Rc<dyn Fn() -> bool>;

/// Loads startup state with an explicit auth mode.
pub(crate) type LoadStartupStateWithAuthModeFn = LoadStartupStateFn;

/// Runs `trogonai-agent login`, signing in through the OAuth device flow and saving the session.
pub(crate) type RunLoginFn = Rc<dyn Fn(Option<trogonai_harness_types::provider::ProviderId>) -> RunResult>;

/// Runs `trogonai-agent logout`. The optional provider is parsed the same way as login.
pub(crate) type RunLogoutFn = Rc<dyn Fn(Option<trogonai_harness_types::provider::ProviderId>) -> RunResult>;

/// Runs `trogonai-agent teams`, letting the person switch which team a session authenticates as.
pub(crate) type RunTeamsFn = Rc<dyn Fn() -> RunResult>;

/// Activates one provider route, with the model named for it, if any.
pub(crate) type RunProviderFn = Rc<dyn Fn(trogonai_harness_types::provider::ProviderId, Option<String>) -> RunResult>;

/// Runs the ACP server for one invocation.
pub(crate) type RunAcpServerFn = Rc<dyn Fn(AcpOptions, LaunchModifiers) -> RunResult>;

/// Runs one workspace directory command (`add`, `remove` or `clear`) and reports what it changed. The arm supplies only the two arguments that vary per call, the session this run currently reaches and what was asked for; the production closure captures the config paths, filesystem and target OS the way `LoadStartupStateFn`'s does.
pub(crate) type ExecuteWorkspaceCommandFn =
    Rc<dyn Fn(&WorkspaceAccess, &Action) -> Result<WorkspaceCommandOutcome, WorkspaceCommandFailure>>;

/// Collects one `trogonai-agent doctor` snapshot. The arm supplies the same default model and step limit every other `Fn(&str, MaxAgentSteps, ..)` seam here takes off `Config`, plus the MCP profile config diagnostic it already computed through `Config::inspect_mcp_profile_config`; the production closure captures every other parameter `crate::doctor::collect` needs (the workspace root, config paths, detailed settings and session diagnostics), the same way `LoadStartupStateFn`'s production closure captures its own paths and resolver.
pub(crate) type CollectDoctorFn = Rc<dyn Fn(&str, MaxAgentSteps, &ProfileConfigDiagnostic) -> crate::doctor::Snapshot>;

/// The host `trogonai-agent usage` reads provider usage through, for a profile at the
/// given absolute `HOME`: its HTTP transport, clock, timer, cache directory
/// and service origins.
pub(crate) type UsageHostFn = Rc<dyn Fn(&str) -> trogonai_harness_usage::dashboard::Host>;

/// Why [`SetUserPreferencesFn`] could not save the requested update channel.
///
/// A production `RunDeps` has nothing real to run yet, so its closure is an honest no-op that reports success without writing anything, keeping the rest of the upgrade arm (help text, validation, channel resolution and printing) working; it never actually returns this variant until the real seam lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("failed to save update channel")]
pub struct SetUserPreferencesFailedError;

/// The former name of [`SetUserPreferencesFailedError`].
pub type SetUserPreferencesFailed = SetUserPreferencesFailedError;

/// Saves `channel` as the remembered update channel. See [`SetUserPreferencesFailedError`] for why this seam has nothing real behind it yet.
pub(crate) type SetUserPreferencesFn = Rc<dyn Fn(Channel) -> Result<(), SetUserPreferencesFailedError>>;

/// Runs one `trogonai-agent upgrade` attempt for the given channel. The production closure captures the upgrade host and the build trogonai is currently running, the way `LoadStartupStateFn`'s production closure captures its own paths.
pub(crate) type RunUpgradeFn = Rc<dyn Fn(Channel) -> UpgradeRunResult>;

/// Runs `trogonai-agent replay` over the given arguments. The production closure captures the filesystem and tracer it needs.
pub(crate) type RunReplayFn = Rc<dyn Fn(&[String]) -> Result<u8, crate::replay::ReplayError>>;

/// The realpath of the current working directory. The production closure is `std::env::current_dir`.
pub(crate) type RealpathCwdFn = Rc<dyn Fn() -> io::Result<PathBuf>>;

/// The most recent session summary the workspace at the given path has saved. The production closure opens a read-only `trogonai_harness_session::SessionStore` rooted at the given path.
pub(crate) type LoadLatestSessionSummaryFn = Rc<dyn Fn(&Path) -> Result<SessionSummary, NoLatestSessionError>>;

/// One session's full detail, by id, from the workspace at the given path. `trogonai_harness_session::snapshot::SessionDetailSnapshot` renders a [`StoredSession`], not the `trogonai_harness_session::DurableSessionState` that call returns, so the production closure performs that conversion itself, the same way it performs every other piece of real session-store composition this file's seams keep out of `run.rs`.
pub(crate) type LoadSessionDetailFn = Rc<dyn Fn(&Path, &str) -> Result<StoredSession, SessionDetailLookupError>>;

/// Why [`RecoverSessionFn`] could not name its failure the way every other
/// lookup here does.
///
/// Stands in for `trogonai_harness_session::recover_copy::SessionRecoveryError::name`,
/// which does not exist: unlike every error type this crate names elsewhere,
/// that one only derives `Display` through `thiserror`. The production
/// closure matches on the concrete error to fill this in, the same way
/// `crate::surface::support`'s own private name-resolving helpers do for the
/// errors it already knows how to name.
#[derive(Debug, Clone)]
pub struct SessionRecoveryFailure {
    pub(crate) name: &'static str,
    pub(crate) message: String,
}

impl std::fmt::Display for SessionRecoveryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl SessionRecoveryFailure {
    #[must_use]
    pub(crate) fn name(&self) -> &'static str {
        self.name
    }
}

/// Recovers one session, from the workspace at the given path, into a fresh copy. The production closure opens a writable `trogonai_harness_session::SessionStore` rooted at the given path and composes the recovery support, held-commit wait and session host `trogonai_harness_session::store::SessionStore::recover_session_copy` needs.
pub(crate) type RecoverSessionFn = Rc<dyn Fn(&Path, &str) -> Result<SessionRecoveryResult, SessionRecoveryFailure>>;

/// Migrates one legacy session, from the workspace at the given path, in place. Same production-closure shape as [`RecoverSessionFn`], but this operation's error already names itself, so no stand-in error is needed.
pub(crate) type MigrateSessionFn = Rc<dyn Fn(&Path, &str, bool) -> Result<SessionMigrationResult, WritableResumeError>>;

/// One page of the session list for the workspace at the given path.
pub(crate) type ListSessionsPageFn = Rc<
    dyn Fn(
        &Path,
        SessionListScope,
        Option<ResumableSessionContinuation>,
        usize,
    ) -> Result<SessionListPage, InvalidSessionListLimitError>,
>;

/// Dependencies `runIfRequested` and `runNoConfigIfRequested` need beyond
/// [`Config`] itself, so tests can swap in fixtures for the ones that touch
/// the outside world.
///
/// Rust closures capture their own state, so no context field is carried here; a production `RunDeps` closes over whatever `writeRealStdout`, `getenvDefault` and the rest reach for directly.
pub struct RunDeps {
    /// Not a closure seam like the rest: `runGithubWorkflow`'s two reaches
    /// into the outside world, `trogonai_harness_tools::github::git_snapshot` and
    /// `trogonai_harness_tools::github::publish`, are both async and both already take a
    /// `&dyn ProcessSpawn`, so one trait object serves both where two
    /// boxed-future closures would not. Mirrors `ask::run::RunDeps`, which
    /// holds `clock`, `timer`, `files` and `host` the same way.
    pub process: Arc<dyn ProcessSpawn>,
    /// Writes to standard output.
    pub write_stdout: WriteFn,
    /// Writes to standard error.
    pub write_stderr: WriteFn,
    /// Loads startup state with credentials resolved.
    pub load_startup_state: LoadStartupStateFn,
    /// Loads startup state for the model catalog path.
    pub load_catalog_startup_state: LoadCatalogStartupStateFn,
    /// Loads startup state without resolving a credential.
    pub load_startup_state_without_credentials: LoadStartupStateWithoutCredentialsFn,
    /// Loads the startup status snapshot `status` and `doctor` report.
    pub load_startup_status: LoadStartupStatusFn,
    /// Reads one environment variable.
    pub getenv: GetenvFn,
    /// Reads a secret key from the terminal without echoing it.
    pub read_masked_key: ReadMaskedKeyFn,
    /// Reports whether masked terminal input is available.
    pub setup_terminal_available: SetupTerminalAvailableFn,
    /// Runs `trogonai-agent login`.
    pub run_login: RunLoginFn,
    /// Runs `trogonai-agent logout`.
    pub run_logout: RunLogoutFn,
    /// Runs `trogonai-agent teams`.
    pub run_teams: RunTeamsFn,
    /// Activates one provider route.
    pub run_provider: RunProviderFn,
    /// Runs the ACP server.
    pub run_acp_server: RunAcpServerFn,
    /// Runs one workspace directory command.
    pub execute_workspace_command: ExecuteWorkspaceCommandFn,
    /// Collects one `trogonai-agent doctor` snapshot.
    pub collect_doctor: CollectDoctorFn,
    /// Lints the workspace's instruction and skill files.
    pub lint_guidance: LintGuidanceFn,
    /// Builds the host `trogonai-agent usage` reads provider usage through.
    pub usage_host: UsageHostFn,
    /// Saves the remembered update channel.
    pub set_user_preferences: SetUserPreferencesFn,
    /// Runs one `trogonai-agent upgrade` attempt.
    pub run_upgrade: RunUpgradeFn,
    /// Runs `trogonai-agent replay`.
    pub run_replay: RunReplayFn,
    /// The realpath of the current working directory.
    pub realpath_cwd: RealpathCwdFn,
    /// Loads the most recent session summary for a workspace.
    pub load_latest_session_summary: LoadLatestSessionSummaryFn,
    /// Loads one session's full detail by id.
    pub load_session_detail: LoadSessionDetailFn,
    /// Recovers one session into a fresh copy.
    pub recover_session: RecoverSessionFn,
    /// Migrates one legacy session in place.
    pub migrate_session: MigrateSessionFn,
    /// Lists one page of a workspace's sessions.
    pub list_sessions_page: ListSessionsPageFn,
    /// Runs `trogonai-agent ask` with production seams.
    pub run_ask: RunAskFn,
}

impl RunDeps {
    /// The home directory trogonai keeps its own files under, asked through the
    /// `getenv` seam so a test's environment is the one that answers.
    pub(crate) fn profile_home(&self) -> Option<HomeDirectory> {
        (self.getenv)("HOME").and_then(HomeDirectory::new)
    }
}

/// Runs one headless `trogonai-agent ask` invocation with production dependencies.
pub(crate) type RunAskFn = Rc<
    dyn Fn(
        &[String],
        crate::ask::run::Config<'_, NativeHttpTransport>,
        ContextRegistry,
        trogonai_harness_tooling::Registry,
    ) -> io::Result<u8>,
>;

/// The global launch modifiers left after `parseGlobalLaunchArgs` has taken
/// its share of the argument list, and what remains for a command to parse.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GlobalLaunchArgs {
    pub(crate) remaining: Vec<String>,
    pub(crate) modifiers: LaunchModifiers,
}

impl GlobalLaunchArgs {
    /// Takes the modifiers, leaving the default (empty) ones behind.
    fn take_modifiers(&mut self) -> LaunchModifiers {
        std::mem::take(&mut self.modifiers)
    }
}

/// Why [`parse_global_launch_args`] could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobalLaunchArgsError {
    /// A process-only preference was not admitted.
    #[error("--config requires an admitted KEY=VALUE preference; use config schema")]
    InvalidConfigSetting,
    /// The dedicated permission mode was not admitted.
    #[error("--permission-mode requires ask, auto, or full-access")]
    InvalidPermissionMode,
    /// `--context-limit` named no value.
    #[error("--context-limit requires a value")]
    MissingContextLimitValue,
    /// A `--context-limit` value did not parse.
    #[error(transparent)]
    ContextLimit(#[from] ContextLimitError),
    /// `--add-dir` named no path, or an empty one.
    #[error("--add-dir requires a directory path")]
    MissingAddDirectoryValue,
    /// `--no-additional-dirs` appeared more than once.
    #[error("--no-additional-dirs may only be specified once")]
    DuplicateAdditionalDirectorySuppression,
    /// `--model` named no value, or the value was empty.
    #[error("--model requires a model id")]
    MissingModelValue,
    /// `--effort` named no value.
    #[error("--effort requires a value")]
    MissingEffortValue,
    /// `--effort` named a value that did not parse.
    #[error("--effort value is not a valid reasoning effort")]
    InvalidEffortValue,
    /// Both `--fast` and `--no-fast` were given.
    #[error("--fast and --no-fast cannot be used together")]
    ConflictingFastFlags,
    /// Conflicting premium latency switches.
    #[error("--ultrafast and --no-ultrafast cannot be used together")]
    ConflictingUltrafastFlags,
    /// `--provider` named no value.
    #[error("--provider requires a provider name")]
    MissingProviderValue,
    /// `--provider` named a value that did not parse.
    #[error("--provider accepts gateway, codex, grok, or a configured provider name")]
    InvalidProviderValue,
}

impl GlobalLaunchArgsError {
    #[must_use]
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::InvalidConfigSetting => "InvalidConfigSetting",
            Self::InvalidPermissionMode => "InvalidPermissionMode",
            Self::MissingContextLimitValue => "MissingContextLimitValue",
            Self::ContextLimit(inner) => match inner {
                ContextLimitError::Malformed(_) => "InvalidContextLimitOverride",
                ContextLimitError::UnknownName(_) => "UnknownContextLimit",
                ContextLimitError::NotALimit(_) => "InvalidContextLimitValue",
                ContextLimitError::NotAnObject => "InvalidContextLimitsType",
            },
            Self::MissingAddDirectoryValue => "MissingAddDirectoryValue",
            Self::DuplicateAdditionalDirectorySuppression => "DuplicateAdditionalDirectorySuppression",
            Self::MissingModelValue => "MissingModelValue",
            Self::MissingEffortValue => "MissingEffortValue",
            Self::InvalidEffortValue => "InvalidEffortValue",
            Self::ConflictingFastFlags => "ConflictingFastFlags",
            Self::ConflictingUltrafastFlags => "ConflictingUltrafastFlags",
            Self::MissingProviderValue => "MissingProviderValue",
            Self::InvalidProviderValue => "InvalidProviderValue",
        }
    }
}

/// The message [`GlobalLaunchArgsError`] shows for the two failures with
/// their own wording; every other failure falls back to `.name()`.
#[must_use]
pub(crate) fn global_launch_error_message(error: &GlobalLaunchArgsError) -> Option<&'static str> {
    match error {
        GlobalLaunchArgsError::MissingAddDirectoryValue => Some("--add-dir requires a directory path"),
        GlobalLaunchArgsError::DuplicateAdditionalDirectorySuppression => {
            Some("--no-additional-dirs may only be specified once")
        }
        GlobalLaunchArgsError::MissingModelValue => Some("--model requires a model id"),
        GlobalLaunchArgsError::MissingEffortValue => Some("--effort requires a value"),
        GlobalLaunchArgsError::InvalidEffortValue => Some("--effort value is not a valid reasoning effort"),
        GlobalLaunchArgsError::ConflictingFastFlags => Some("--fast and --no-fast cannot be used together"),
        GlobalLaunchArgsError::ConflictingUltrafastFlags => {
            Some("--ultrafast and --no-ultrafast cannot be used together")
        }
        GlobalLaunchArgsError::MissingProviderValue => Some("--provider requires a provider name"),
        GlobalLaunchArgsError::InvalidProviderValue => {
            Some("--provider accepts gateway, codex, grok, or a configured provider name")
        }
        _ => None,
    }
}

/// Parses the launch modifiers (`--context-limit`, `--add-dir`,
/// `--no-additional-dirs`) that precede a command, if any are present.
pub(crate) fn parse_global_launch_args(args: &[String]) -> Result<GlobalLaunchArgs, GlobalLaunchArgsError> {
    let mut run_settings = trogonai_harness_config::settings_registry::RunSettings::default();
    let mut permission_override = None;
    let mut overrides = Vec::new();
    let mut directories = Vec::new();
    let mut suppress_saved = false;
    let mut provider_override = None;
    let mut model_override = None;
    let mut effort_override = None;
    let mut fast_override = None;
    let mut service_tier_override = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--config" || arg.starts_with("--config=") {
            let value = if let Some(value) = arg.strip_prefix("--config=") {
                value
            } else {
                index += 1;
                args.get(index).ok_or(GlobalLaunchArgsError::InvalidConfigSetting)?
            };
            run_settings
                .push_assignment(value)
                .map_err(|_| GlobalLaunchArgsError::InvalidConfigSetting)?;
        } else if arg == "--permission-mode" || arg.starts_with("--permission-mode=") || arg == "--full-access" {
            let value = if arg == "--full-access" {
                "full-access"
            } else if let Some(value) = arg.strip_prefix("--permission-mode=") {
                value
            } else {
                index += 1;
                args.get(index).ok_or(GlobalLaunchArgsError::InvalidPermissionMode)?
            };
            let mode = trogonai_harness_contracts::permission::PermissionMode::parse(value)
                .ok_or(GlobalLaunchArgsError::InvalidPermissionMode)?;
            if permission_override.is_some_and(|current| current != mode) {
                return Err(GlobalLaunchArgsError::InvalidPermissionMode);
            }
            permission_override = Some(mode);
        } else if arg == "--context-limit" {
            index += 1;
            let value = args.get(index).ok_or(GlobalLaunchArgsError::MissingContextLimitValue)?;
            overrides.push(trogonai_harness_config::context_limits::parse_override(value)?);
        } else if let Some(value) = arg.strip_prefix("--context-limit=") {
            overrides.push(trogonai_harness_config::context_limits::parse_override(value)?);
        } else if arg == "--add-dir" {
            index += 1;
            let value = args
                .get(index)
                .filter(|value| !value.is_empty())
                .ok_or(GlobalLaunchArgsError::MissingAddDirectoryValue)?;
            directories.push(PathBuf::from(value));
        } else if let Some(value) = arg.strip_prefix("--add-dir=") {
            if value.is_empty() {
                return Err(GlobalLaunchArgsError::MissingAddDirectoryValue);
            }
            directories.push(PathBuf::from(value));
        } else if arg == "--no-additional-dirs" {
            if suppress_saved {
                return Err(GlobalLaunchArgsError::DuplicateAdditionalDirectorySuppression);
            }
            suppress_saved = true;
        } else if arg == "--provider" {
            index += 1;
            let value = args.get(index).ok_or(GlobalLaunchArgsError::MissingProviderValue)?;
            provider_override = Some(ProviderId::parse(value).ok_or(GlobalLaunchArgsError::InvalidProviderValue)?);
        } else if let Some(value) = arg.strip_prefix("--provider=") {
            provider_override = Some(ProviderId::parse(value).ok_or(GlobalLaunchArgsError::InvalidProviderValue)?);
        } else if arg == "--model" {
            index += 1;
            let value = args.get(index).ok_or(GlobalLaunchArgsError::MissingModelValue)?;
            let model = value.trim_matches([' ', '\t', '\r', '\n']);
            if model.is_empty() {
                return Err(GlobalLaunchArgsError::MissingModelValue);
            }
            model_override = Some(model.to_owned());
        } else if let Some(value) = arg.strip_prefix("--model=") {
            let model = value.trim_matches([' ', '\t', '\r', '\n']);
            if model.is_empty() {
                return Err(GlobalLaunchArgsError::MissingModelValue);
            }
            model_override = Some(model.to_owned());
        } else if arg == "--effort" {
            index += 1;
            let value = args.get(index).ok_or(GlobalLaunchArgsError::MissingEffortValue)?;
            effort_override = Some(
                value
                    .parse::<ReasoningEffort>()
                    .map_err(|_| GlobalLaunchArgsError::InvalidEffortValue)?,
            );
        } else if let Some(value) = arg.strip_prefix("--effort=") {
            effort_override = Some(
                value
                    .parse::<ReasoningEffort>()
                    .map_err(|_| GlobalLaunchArgsError::InvalidEffortValue)?,
            );
        } else if arg == "--ultrafast" || arg == "--no-ultrafast" {
            let tier = trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(arg == "--ultrafast");
            if service_tier_override.is_some_and(|current| current != tier) {
                return Err(GlobalLaunchArgsError::ConflictingUltrafastFlags);
            }
            service_tier_override = Some(tier);
            if tier.enabled() {
                fast_override = Some(false);
            }
        } else if arg == "--fast" || arg == "--no-fast" {
            let enabled = arg == "--fast";
            if fast_override.is_some_and(|current| current != enabled) {
                return Err(GlobalLaunchArgsError::ConflictingFastFlags);
            }
            fast_override = Some(enabled);
            if enabled {
                service_tier_override = Some(trogonai_harness_types::service_tier::ServiceTierPreference::Off);
            }
        } else {
            break;
        }
        index += 1;
    }

    Ok(GlobalLaunchArgs {
        remaining: args[index..].to_vec(),
        modifiers: LaunchModifiers {
            run_settings,
            permission_override,
            context_limit_overrides: overrides,
            additional_directories: directories,
            saved_directories_suppressed: suppress_saved,
            provider_override,
            model_override,
            effort_override,
            fast_override,
            service_tier_override,
        },
    })
}

/// Everything that follows the supported global launch modifiers.
#[must_use]
pub(crate) fn args_after_global_launch_args(args: &[String]) -> &[String] {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--context-limit"
            || arg == "--add-dir"
            || arg == "--provider"
            || arg == "--model"
            || arg == "--effort"
            || arg == "--config"
            || arg == "--permission-mode"
        {
            index += 1;
            if index >= args.len() {
                return &[];
            }
        } else if !arg.starts_with("--context-limit=")
            && !arg.starts_with("--add-dir=")
            && !arg.starts_with("--provider=")
            && !arg.starts_with("--model=")
            && !arg.starts_with("--config=")
            && !arg.starts_with("--permission-mode=")
            && arg != "--full-access"
            && !arg.starts_with("--effort=")
            && arg != "--no-additional-dirs"
            && arg != "--ultrafast"
            && arg != "--no-ultrafast"
            && arg != "--fast"
            && arg != "--no-fast"
        {
            return &args[index..];
        }
        index += 1;
    }
    &[]
}

/// The command that follows the supported global launch modifiers, without
/// allocating. Startup uses this to select the full runtime configuration
/// before the allocating parser runs.
#[must_use]
pub fn command_after_global_launch_args(args: &[String]) -> Option<&str> {
    args_after_global_launch_args(args).first().map(String::as_str)
}

/// Reads the subcommand token and returns the [`Command`] it names.
#[must_use]
pub fn parse(command_catalog: TopLevelRegistry, args: &[String]) -> Command {
    if args.is_empty() {
        return Command::Interactive;
    }

    let command = args[0].as_str();
    if command.is_empty() {
        return Command::Unknown(command.to_owned());
    }
    let rest = || args[1..].to_vec();

    match command.as_bytes()[0] {
        b'-' | b'h' => {
            if command_catalog.matches(command, TopLevelKind::Help) {
                return Command::Help;
            }
            if command_catalog.matches(command, TopLevelKind::Resume) || command.starts_with(RESUME_ID_ALIAS_PREFIX) {
                return Command::ResumeSession(ResumeInvocation {
                    args: args.to_vec(),
                    top_level_alias: true,
                });
            }
        }
        b'a' => {
            if command_catalog.matches(command, TopLevelKind::Ask) {
                return Command::Ask(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Acp) {
                return Command::Acp(rest());
            }
        }
        b'b' => {
            if command_catalog.matches(command, TopLevelKind::Credits) {
                return Command::Credits(rest());
            }
        }
        b'c' => {
            if command_catalog.matches(command, TopLevelKind::Config) {
                return Command::Config(rest());
            }
            if command_catalog.matches(command, TopLevelKind::ChildOutput) {
                return Command::ChildOutput(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Completion) {
                return Command::Completion(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Credits) {
                return Command::Credits(rest());
            }
        }
        b'd' => {
            if command_catalog.matches(command, TopLevelKind::Doctor) {
                return Command::Doctor(rest());
            }
        }
        b'i' => {
            if command_catalog.matches(command, TopLevelKind::Issue) {
                return Command::Issue(rest());
            }
        }
        b'l' => {
            if command_catalog.matches(command, TopLevelKind::Login) {
                return Command::Login(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Logout) {
                return Command::Logout(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Lsp) {
                return Command::Lsp(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Lint) {
                return Command::Lint(rest());
            }
        }
        b'm' => {
            if command_catalog.matches(command, TopLevelKind::Mcp) {
                return Command::Mcp(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Models) {
                return Command::Models(rest());
            }
        }
        b'p' => {
            if command_catalog.matches(command, TopLevelKind::Provider) {
                return Command::Provider(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Pr) {
                return Command::Pr(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Permissions) {
                return Command::Permissions(rest());
            }
        }
        b'r' => {
            if command_catalog.matches(command, TopLevelKind::Resume) {
                return Command::ResumeSession(ResumeInvocation {
                    args: rest(),
                    top_level_alias: false,
                });
            }
            if command_catalog.matches(command, TopLevelKind::Replay) {
                return Command::Replay(rest());
            }
        }
        b's' => {
            if command_catalog.matches(command, TopLevelKind::Setup) {
                return Command::Setup(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Status) {
                return Command::Status(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Sessions) {
                return Command::Sessions(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Session) {
                return Command::Session(rest());
            }
        }
        b't' => {
            if command_catalog.matches(command, TopLevelKind::Teams) {
                return Command::Teams(rest());
            }
        }
        b'u' => {
            if command_catalog.matches(command, TopLevelKind::Usage) {
                return Command::Usage(rest());
            }
            if command_catalog.matches(command, TopLevelKind::Upgrade) {
                return Command::Upgrade(rest());
            }
        }
        b'w' if command_catalog.matches(command, TopLevelKind::Workspace) => {
            return Command::Workspace(rest());
        }
        _ => {}
    }
    Command::Unknown(command.to_owned())
}

/// A parsed launch bound for a non-interactive command, with the global
/// launch arguments it was parsed alongside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonInteractiveLaunch {
    pub(crate) global_args: GlobalLaunchArgs,
    pub(crate) effective_args: Vec<String>,
    pub(crate) command: Command,
}

/// What [`parse_interactive_launch`] found: either the interactive launch
/// itself, or a non-interactive command ready to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractiveLaunchParseResult {
    /// Arguments selected the interactive terminal.
    Interactive(InteractiveLaunch),
    /// Arguments selected a non-interactive command.
    NonInteractive(NonInteractiveLaunch),
}

/// Why [`parse_interactive_launch`] could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseInteractiveLaunchError {
    /// The global launch arguments were invalid.
    #[error(transparent)]
    GlobalLaunchArgs(#[from] GlobalLaunchArgsError),
    /// The record request was invalid.
    #[error(transparent)]
    RecordRequested(#[from] RecordRequestedError),
    /// The resume arguments were invalid.
    #[error(transparent)]
    Resume(#[from] ResumeArgsError),
}

/// Parses the shared interactive launch language without dispatching
/// commands.
pub fn parse_interactive_launch(
    args: &[String],
    command_catalog: TopLevelRegistry,
) -> Result<InteractiveLaunchParseResult, ParseInteractiveLaunchError> {
    let mut global_args = parse_global_launch_args(args)?;
    let effective_args = global_args.remaining.clone();

    if effective_args.is_empty() {
        return Ok(InteractiveLaunchParseResult::Interactive(InteractiveLaunch {
            modifiers: global_args.take_modifiers(),
            ..InteractiveLaunch::default()
        }));
    }

    let was_record_requested = record_requested(&effective_args)?;
    if was_record_requested && effective_args.len() == 1 {
        return Ok(InteractiveLaunchParseResult::Interactive(InteractiveLaunch {
            record_requested: true,
            modifiers: global_args.take_modifiers(),
            ..InteractiveLaunch::default()
        }));
    }

    let command = parse(command_catalog, &effective_args);
    match command {
        Command::Interactive => Ok(InteractiveLaunchParseResult::Interactive(InteractiveLaunch {
            record_requested: was_record_requested,
            modifiers: global_args.take_modifiers(),
            ..InteractiveLaunch::default()
        })),
        Command::ResumeSession(invocation) => {
            let resume_args: &[String] = if was_record_requested {
                &invocation.args[..invocation.args.len() - 1]
            } else {
                &invocation.args
            };
            let upgrade_relaunch =
                !invocation.top_level_alias && resume_args.len() == 2 && resume_args[1] == UPGRADE_RELAUNCH_ARG;
            let target_args: &[String] = if upgrade_relaunch {
                &resume_args[0..1]
            } else {
                resume_args
            };
            let target = parse_resume_args(command_catalog, target_args, invocation.top_level_alias)?;
            Ok(InteractiveLaunchParseResult::Interactive(InteractiveLaunch {
                requested_resume: Some(target),
                upgrade_relaunch,
                record_requested: was_record_requested,
                modifiers: global_args.take_modifiers(),
            }))
        }
        other => Ok(InteractiveLaunchParseResult::NonInteractive(NonInteractiveLaunch {
            global_args,
            effective_args,
            command: other,
        })),
    }
}

/// Detects `trogonai <subcommand> --help` / `-h` and returns the subcommand kind so
/// the caller can render command-specific help. Top-level `trogonai-agent --help`/
/// `trogonai-agent help` are handled separately and intentionally excluded here.
#[must_use]
pub(crate) fn top_level_help_request(command_catalog: TopLevelRegistry, args: &[String]) -> Option<TopLevelKind> {
    if args.len() < 2 {
        return None;
    }
    let kind = command_catalog.kind_from_token(&args[0])?;
    if kind == TopLevelKind::Help {
        return None;
    }
    if args[1..].iter().any(|arg| arg == "--help" || arg == "-h") {
        return Some(kind);
    }
    None
}

/// Why [`parse_resume_args`] could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid resume arguments")]
pub struct ResumeArgsError;

impl ResumeArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidResumeArgs"
    }
}

/// Parses the operand(s) after `trogonai-agent resume`, the top-level resume alias, or a
/// bare `--resume`.
pub(crate) fn parse_resume_args(
    command_catalog: TopLevelRegistry,
    args: &[String],
    top_level_alias: bool,
) -> Result<ResumeTarget, ResumeArgsError> {
    if args.is_empty() {
        return Ok(ResumeTarget::Last);
    }

    if top_level_alias {
        if args[0] == "--resume" {
            if args.len() == 1 {
                return Ok(ResumeTarget::Last);
            }
            if args.len() != 2 {
                return Err(ResumeArgsError);
            }
            let id = args[1].trim();
            if id.is_empty() {
                return Err(ResumeArgsError);
            }
            if id == "last" {
                return Ok(ResumeTarget::Last);
            }
            return Ok(ResumeTarget::Id(id.to_owned()));
        }
        if args.len() != 1 {
            return Err(ResumeArgsError);
        }
        if args[0] == RESUME_PICKER_ALIAS {
            return Ok(ResumeTarget::Pick);
        }
        if command_catalog.matches(&args[0], TopLevelKind::Resume) {
            return Ok(ResumeTarget::Last);
        }
        if !args[0].starts_with(RESUME_ID_ALIAS_PREFIX) {
            return Err(ResumeArgsError);
        }
        let id = &args[0][RESUME_ID_ALIAS_PREFIX.len()..];
        if id.is_empty() {
            return Err(ResumeArgsError);
        }
        return Ok(ResumeTarget::Id(id.to_owned()));
    }

    if args[0] == "--resume" {
        if args.len() == 2 && args[1] == "--last" {
            return Ok(ResumeTarget::Last);
        }
        return Err(ResumeArgsError);
    }

    let exact_id = args[0] == "--id";
    let operand_index = usize::from(exact_id);
    if args.len() != operand_index + 1 {
        return Err(ResumeArgsError);
    }

    let trimmed = args[operand_index].trim();
    if trimmed.is_empty() {
        return Err(ResumeArgsError);
    }
    if !exact_id && trimmed == "last" {
        return Ok(ResumeTarget::Last);
    }
    Ok(ResumeTarget::Id(trimmed.to_owned()))
}

/// Why `parseAcpArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidAcpArgsError;

impl InvalidAcpArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidAcpArgs"
    }
}

/// Parses `trogonai-agent acp` options.
pub(crate) fn parse_acp_args(args: &[String]) -> Result<AcpOptions, InvalidAcpArgsError> {
    let mut options = AcpOptions::default();
    let mut shared = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--model" {
            if options.model.is_some() || index + 1 >= args.len() {
                return Err(InvalidAcpArgsError);
            }
            index += 1;
            options.model = Some(args[index].clone());
        } else if args[index] == "--ultrafast" || args[index] == "--no-ultrafast" {
            let preference =
                trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(args[index] == "--ultrafast");
            if options
                .service_tier_override
                .is_some_and(|current| current != preference)
            {
                return Err(InvalidAcpArgsError);
            }
            options.service_tier_override = Some(preference);
        } else if args[index] == "--log-file" {
            if options.log_file.is_some() || index + 1 >= args.len() {
                return Err(InvalidAcpArgsError);
            }
            index += 1;
            options.log_file = Some(args[index].clone());
        } else {
            let parsed = parse_global_launch_args(&args[index..]).map_err(|_| InvalidAcpArgsError)?;
            let consumed = args.len() - index - parsed.remaining.len();
            if consumed == 0 {
                return Err(InvalidAcpArgsError);
            }
            shared.extend_from_slice(&args[index..index + consumed]);
            index += consumed - 1;
        }
        index += 1;
    }
    options.run_modifiers = parse_global_launch_args(&shared)
        .map_err(|_| InvalidAcpArgsError)?
        .modifiers;
    Ok(options)
}

/// Why `parseLocalSurfaceArgs`, `parseSessionListArgs` and the session list cursor codec could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidLocalSurfaceArgsError;

impl InvalidLocalSurfaceArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidLocalSurfaceArgs"
    }
}

/// Parses `trogonai-agent <command>` options that support only `--json`.
pub(crate) fn parse_local_surface_args(args: &[String]) -> Result<LocalSurfaceOptions, InvalidLocalSurfaceArgsError> {
    let mut options = LocalSurfaceOptions::default();
    for arg in args {
        if arg == "--json" {
            options.format = OutputFormat::Json;
            continue;
        }
        return Err(InvalidLocalSurfaceArgsError);
    }
    Ok(options)
}

/// Why `parseUpgradeArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidUpgradeArgsError;

impl InvalidUpgradeArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidUpgradeArgs"
    }
}

/// Parses `trogonai-agent upgrade` options.
pub(crate) fn parse_upgrade_args(args: &[String]) -> Result<UpgradeOptions, InvalidUpgradeArgsError> {
    let mut options = UpgradeOptions::default();
    let mut format_seen = false;
    let mut channel_seen = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            if format_seen {
                return Err(InvalidUpgradeArgsError);
            }
            format_seen = true;
            options.format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if arg == "--channel" {
            if channel_seen || index + 1 >= args.len() {
                return Err(InvalidUpgradeArgsError);
            }
            channel_seen = true;
            index += 1;
            options.channel = Some(Channel::parse(&args[index]).ok_or(InvalidUpgradeArgsError)?);
            index += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--channel=") {
            if channel_seen {
                return Err(InvalidUpgradeArgsError);
            }
            channel_seen = true;
            options.channel = Some(Channel::parse(value).ok_or(InvalidUpgradeArgsError)?);
            index += 1;
            continue;
        }
        return Err(InvalidUpgradeArgsError);
    }
    Ok(options)
}

/// Parses `trogonai-agent sessions` options.
pub(crate) fn parse_session_list_args(args: &[String]) -> Result<SessionListOptions, InvalidLocalSurfaceArgsError> {
    let mut options = SessionListOptions::default();
    let mut format_seen = false;
    let mut limit_seen = false;
    let mut cursor_seen = false;
    let mut scope_seen = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            if format_seen {
                return Err(InvalidLocalSurfaceArgsError);
            }
            format_seen = true;
            options.format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if arg == "--all" {
            if scope_seen {
                return Err(InvalidLocalSurfaceArgsError);
            }
            scope_seen = true;
            options.scope = SessionListScope::AllWorkspaces;
            index += 1;
            continue;
        }
        if arg == "--limit" {
            if limit_seen || index + 1 >= args.len() {
                return Err(InvalidLocalSurfaceArgsError);
            }
            limit_seen = true;
            index += 1;
            let limit: usize = args[index].parse().map_err(|_| InvalidLocalSurfaceArgsError)?;
            if limit == 0 || limit > trogonai_harness_session::SESSION_LIST_MAX_LIMIT {
                return Err(InvalidLocalSurfaceArgsError);
            }
            options.limit = limit;
            index += 1;
            continue;
        }
        if arg == "--cursor" {
            if cursor_seen || index + 1 >= args.len() {
                return Err(InvalidLocalSurfaceArgsError);
            }
            cursor_seen = true;
            index += 1;
            options.continuation = Some(parse_session_list_cursor(&args[index])?);
            index += 1;
            continue;
        }
        return Err(InvalidLocalSurfaceArgsError);
    }
    Ok(options)
}

/// Decodes a session list continuation cursor (`v1:<updated_at_ms>:<id>`),
/// rejecting anything that would not re-encode to the exact text given.
fn parse_session_list_cursor(raw: &str) -> Result<ResumableSessionContinuation, InvalidLocalSurfaceArgsError> {
    if raw.is_empty() || raw.len() > 320 {
        return Err(InvalidLocalSurfaceArgsError);
    }
    let mut fields = raw.split(':');
    if fields.next() != Some("v1") {
        return Err(InvalidLocalSurfaceArgsError);
    }
    let updated_text = fields.next().ok_or(InvalidLocalSurfaceArgsError)?;
    let id = fields.next().ok_or(InvalidLocalSurfaceArgsError)?;
    if fields.next().is_some() {
        return Err(InvalidLocalSurfaceArgsError);
    }
    let session_id = SessionId::new(id).map_err(|_| InvalidLocalSurfaceArgsError)?;
    let updated_at_ms: i64 = updated_text.parse().map_err(|_| InvalidLocalSurfaceArgsError)?;
    if format!("v1:{updated_at_ms}:{id}") != raw {
        return Err(InvalidLocalSurfaceArgsError);
    }
    Ok(ResumableSessionContinuation {
        updated_at_ms: UnixMillis::new(updated_at_ms),
        id: session_id,
    })
}

/// Why `parseUsageArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidUsageArgsError;

impl InvalidUsageArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidUsageArgs"
    }
}

/// Parses `trogonai-agent usage` options.
pub(crate) fn parse_usage_args(args: &[String]) -> Result<UsageOptions, InvalidUsageArgsError> {
    let mut options = UsageOptions::default();
    let mut period_seen = false;
    let mut json_seen = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            if json_seen {
                return Err(InvalidUsageArgsError);
            }
            json_seen = true;
            options.format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if arg == "--period" {
            if period_seen || index + 1 >= args.len() {
                return Err(InvalidUsageArgsError);
            }
            period_seen = true;
            index += 1;
            options.period = UsagePeriod::from_label(&args[index]).ok_or(InvalidUsageArgsError)?;
            index += 1;
            continue;
        }
        return Err(InvalidUsageArgsError);
    }
    Ok(options)
}

/// Why `parseWorkspaceArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidWorkspaceArgsError;

impl InvalidWorkspaceArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidWorkspaceArgs"
    }
}

/// Parses `trogonai-agent workspace` options.
pub(crate) fn parse_workspace_args(args: &[String]) -> Result<WorkspaceOptions, InvalidWorkspaceArgsError> {
    let mut positional: Vec<&str> = Vec::with_capacity(2);
    let mut options = WorkspaceOptions::default();
    for arg in args {
        if arg == "--json" {
            if options.format == OutputFormat::Json {
                return Err(InvalidWorkspaceArgsError);
            }
            options.format = OutputFormat::Json;
            continue;
        }
        if positional.len() >= 2 {
            return Err(InvalidWorkspaceArgsError);
        }
        positional.push(arg.as_str());
    }

    let Some(&action_token) = positional.first() else {
        return Ok(options);
    };
    match action_token {
        "list" if positional.len() == 1 => Ok(options),
        "clear" if positional.len() == 1 => {
            options.action = Some(Action::Clear);
            Ok(options)
        }
        "add" if positional.len() == 2 && !positional[1].is_empty() => {
            options.action = Some(Action::Add(PathBuf::from(positional[1])));
            Ok(options)
        }
        "remove" if positional.len() == 2 && !positional[1].is_empty() => {
            options.action = Some(Action::Remove(PathBuf::from(positional[1])));
            Ok(options)
        }
        _ => Err(InvalidWorkspaceArgsError),
    }
}

/// Why `parseSessionDetailArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidSessionDetailArgsError;

impl InvalidSessionDetailArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidSessionDetailArgs"
    }
}

/// Parses `trogonai-agent session` options.
pub(crate) fn parse_session_detail_args(
    args: &[String],
) -> Result<SessionDetailOptions, InvalidSessionDetailArgsError> {
    let mut options = SessionDetailOptions::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            options.format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if options.target.is_some() {
            return Err(InvalidSessionDetailArgsError);
        }
        let exact_id = arg == "--id";
        if exact_id {
            index += 1;
            if index >= args.len() {
                return Err(InvalidSessionDetailArgsError);
            }
        }
        let trimmed = args[index].trim();
        if trimmed.is_empty() {
            return Err(InvalidSessionDetailArgsError);
        }
        if !exact_id && trimmed == "last" {
            options.target = Some(SessionDetailTarget::Last);
            index += 1;
            continue;
        }
        options.target = Some(SessionDetailTarget::Id(trimmed.to_owned()));
        index += 1;
    }
    Ok(options)
}

/// Why `parseSessionMigrationArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidSessionMigrationArgsError;

impl InvalidSessionMigrationArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidSessionMigrationArgs"
    }
}

/// Parses the session migration command's options.
pub(crate) fn parse_session_migration_args(
    args: &[String],
) -> Result<SessionMigrationOptions, InvalidSessionMigrationArgsError> {
    let mut format = OutputFormat::Text;
    let mut allow_large = false;
    let mut session_id: Option<String> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if arg == "--allow-large" {
            allow_large = true;
            index += 1;
            continue;
        }
        if session_id.is_some() {
            return Err(InvalidSessionMigrationArgsError);
        }
        let exact_id = arg == "--id";
        if exact_id {
            index += 1;
            if index >= args.len() {
                return Err(InvalidSessionMigrationArgsError);
            }
        }
        let trimmed = args[index].trim();
        if trimmed.is_empty() {
            return Err(InvalidSessionMigrationArgsError);
        }
        session_id = Some(trimmed.to_owned());
        index += 1;
    }

    Ok(SessionMigrationOptions {
        format,
        session_id: session_id.ok_or(InvalidSessionMigrationArgsError)?,
        allow_large,
    })
}

/// Why `parseSessionRecoveryArgs` could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid arguments")]
pub(crate) struct InvalidSessionRecoveryArgsError;

impl InvalidSessionRecoveryArgsError {
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        "InvalidSessionRecoveryArgs"
    }
}

/// Parses the session recovery command's options.
pub(crate) fn parse_session_recovery_args(
    args: &[String],
) -> Result<SessionRecoveryOptions, InvalidSessionRecoveryArgsError> {
    let mut format = OutputFormat::Text;
    let mut session_id: Option<String> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            format = OutputFormat::Json;
            index += 1;
            continue;
        }
        if session_id.is_some() {
            return Err(InvalidSessionRecoveryArgsError);
        }
        let exact_id = arg == "--id";
        if exact_id {
            index += 1;
            if index >= args.len() {
                return Err(InvalidSessionRecoveryArgsError);
            }
        }
        let trimmed = args[index].trim();
        if trimmed.is_empty() {
            return Err(InvalidSessionRecoveryArgsError);
        }
        session_id = Some(trimmed.to_owned());
        index += 1;
    }

    Ok(SessionRecoveryOptions {
        format,
        session_id: session_id.ok_or(InvalidSessionRecoveryArgsError)?,
    })
}

/// Parses the GitHub workflow setup command's options. Every argument up to
/// the first one that is not `--auto` or `--create` is a flag; everything
/// from there on is free-form context text, joined with single spaces.
#[must_use]
pub(crate) fn parse_workflow_args(args: &[String]) -> WorkflowOptions {
    let mut auto_permission = false;
    let mut create = false;
    let mut start_index = 0;
    while start_index < args.len() {
        if args[start_index] == "--auto" {
            auto_permission = true;
            start_index += 1;
            continue;
        }
        if args[start_index] == "--create" {
            create = true;
            start_index += 1;
            continue;
        }
        break;
    }

    WorkflowOptions {
        auto_permission,
        create,
        context: join_args(&args[start_index..]),
    }
}

/// Joins argument tokens back into one string with single spaces, exactly as
/// they would have appeared on the command line quoting aside.
#[must_use]
fn join_args(args: &[String]) -> String {
    args.join(" ")
}

/// Whether an argument spells the version flag (`--version` or `-v`).
#[must_use]
pub(crate) fn is_version_flag(arg: &str) -> bool {
    arg == "--version" || arg == "-v"
}

#[cfg(test)]
mod tests;
