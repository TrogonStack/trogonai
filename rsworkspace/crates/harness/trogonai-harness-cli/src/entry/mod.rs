//! The process entry point.
//!
//! This composes the production [`Config`] and [`RunDeps`] the command
//! surface runs against (`fullEntryConfig`, `localEntryConfig`,
//! `emptyEntryConfig` and the seams `app_entry_runtime` fills from the native
//! host), and makes the launch decisions `mainC` makes before the surface
//! runs: the argument-less benchmark, the `--record` rejection, the fast
//! top-level help, and the mapping of what the surface answered onto an exit
//! code.
//!
//! The interactive application is composed from `trogonai-harness-core` and native host
//! capabilities. Hidden terminal-host modes remain selected before ordinary
//! command dispatch.
#![expect(
    dead_code,
    reason = "DispatchError::UnknownCliCommand and DispatchError::Failed are part of \
              RunIfRequestedFn's contract but surface::run::run_if_requested never \
              constructs either today (its own doc says so): UnknownCliCommand is folded \
              into dispatch_unknown's ordinary HandledFailure instead, and Failed awaits \
              a dispatch arm that can genuinely propagate an error once surface-run wires \
              a real command past dispatch_not_yet_wired. Stays fulfilled while either \
              variant is unconstructed."
)]

mod constants;

pub mod embedded;
pub mod gateway_pool;
pub mod hosted;
mod model_call_component;
#[cfg(unix)]
mod native_child_output;
mod native_config;
pub mod native_mcp_configuration;
mod native_profile;
pub mod supervisor;
// `pub(crate)`: `ask::run`'s tests reach `register_native_web_tools_fetching`
// through this module to drive the shipped tool registration directly.
pub mod native_web;
mod provider_auth;
pub mod subscription_login;

use std::cell::RefCell;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink, Reader};
use trogonai_harness_acp::mcp_session_seams::McpSessionSeams;
use trogonai_harness_acp::native_sessions::{McpSeams, NativeSessionBackend};
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ProfileHome, ServerHost, ServerState};
use trogonai_harness_acp::session_backend::SessionBackend;
use trogonai_harness_acp::stdio::StandardOutput;
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::project_context::DefaultContextProvider;
use trogonai_harness_agent::question_tool::AskUserQuestionTool;
use trogonai_harness_agent::startup_state::{self, StartupState, StartupStateError, StartupStatus};
use trogonai_harness_auth::{BrowserRequest, CredentialResolver, OAuthTransport, SessionStore};
use trogonai_harness_commands::help::{HelpStyle, render_top_level_help_with_style};
use trogonai_harness_commands::{TOP_LEVEL_REGISTRY, TopLevelKind};
use trogonai_harness_config::DurablePath;
use trogonai_harness_config::configured_provider::Registry as ConfiguredProviderRegistry;
use trogonai_harness_config::loader::{SettingsLoader, load_configured_providers};
use trogonai_harness_config::settings_patch::ProjectMcpMutation;
use trogonai_harness_config::settings_store::{CommitAttempt, Store, StoreHost};
use trogonai_harness_config::workspace_directories::WorkspaceDirectories;
use trogonai_harness_config::{CommandFailureError, ConfigPaths, MaxAgentSteps, OpenMode, PromptPolicy};
use trogonai_harness_gateway::{ChatUrl, CredentialSeam, DEFAULT_MODEL, HostOAuthTransport};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::trace::TraceSink;
use trogonai_harness_host::{
    CancelToken, Capabilities, Clock, Entropy, Environment, FileSystem, ForegroundSupervisor, HomeDirectory, Host,
    HttpTransport, LauncherUrlOpener, Pipeline, PipelineEvent, PipelineSpawn, PrivateDirHandle, PrivateStore,
    SecretStore, Timer, Tracer, profile_home,
};
#[cfg(not(all(target_os = "macos", not(test))))]
use trogonai_harness_host_native::ProfileSecretStore;
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
#[cfg(all(target_os = "macos", not(test)))]
use trogonai_harness_host_native::platform_secret_store;
use trogonai_harness_host_native::process_lineage::NativeProcessLineage;
use trogonai_harness_host_native::terminal_input::NativeTerminalInput;
use trogonai_harness_host_native::{
    BlockingTimer, FileTraceSink, NativeDirectoryTree, NativeFileSystem, NativeForegroundSupervisor,
    NativeProcessAttach, NativeProcessSpawn, NativeRunningExecutable, OpenDirError, ProcessEnvironment, SystemClock,
    SystemEntropy,
};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_images::source::ImageReader;
use trogonai_harness_mcp::authorization::{Authorizer, CommandGrantSource};
use trogonai_harness_mcp::command::McpCommands;
use trogonai_harness_mcp::config_store::StoreError;
use trogonai_harness_mcp::contract::ProfileConfigDiagnostic;
use trogonai_harness_mcp::credential_store::CredentialStore;
#[cfg(test)]
use trogonai_harness_mcp::elicitation::Capabilities as ElicitationCapabilities;
use trogonai_harness_mcp::features::tools::Limits as ToolCatalogLimits;
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames;
use trogonai_harness_permissions::CommandShellSource;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_session::doctor::Inspection;
use trogonai_harness_session::layout::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::log::{Options as SessionLogOptions, SessionOpenError};
use trogonai_harness_session::log_markers::OpenMode as SessionOpenMode;
use trogonai_harness_session::recover_copy::{
    RecoveredReplay, RecoveredSnapshots, RecoverySupport, SessionRecoveryError,
};
use trogonai_harness_session::resume::{LegacyImageRepair, SessionImageRepair, WritableResumeError};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::DoctorInspectionOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{
    DurableSessionState, HeldCommitWait, InvalidSessionListLimitError, MigrationOptions, NoLatestSessionError,
    ResumableSessionContinuation, ResumeOptions, SessionListPage, SessionListScope, SessionMigrationResult,
    SessionRecoveryResult, SessionSummary, SessionTokenUsage, StoredSession, list_resumable_sessions_page,
};
use trogonai_harness_skills::roots::ROOT_POLICY;
use trogonai_harness_skills::{FetchFailedError, SkillFetcher};
use trogonai_harness_tooling::devbox_vercel::{HttpVercelTransport, VercelSandbox, VercelToken};
use trogonai_harness_tooling::foreground_session::{
    SupervisorSeams, is_foreground_session_invocation, run_foreground_session_bootstrap,
};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    DevboxProvider, Progress, ProviderRequest, ProviderResponse, Registry, SearchProvider, SearchProviderError,
    WebSearchPolicy, builtin_mode_set,
};
use trogonai_harness_tools::builtin_tools::{builtin_registry_sharing, read_only_tools};
use trogonai_harness_tools::install_skill::{InstallSeams, InstallSkillTool};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Channel, CommandOutputReplayDescriptor, ImageAttachment, ModelId, Profile, SessionId};
use trogonai_harness_upgrade::{CurrentBuild, RunResult as UpgradeRunResult, UpgradeHost};
use trogonai_harness_workspace::{
    Action, CloneUrl, CommandOutcome, FailurePhase, GitProgram, WorkspaceAccess, clone_command,
};

use crate::doctor::{self, DoctorSeams, SessionDiagnostics};
use crate::session_seams::WorkspaceMigrationSettings;
use crate::surface::parse::LanguageServerTrustRequest as Request;
use crate::surface::parse::{
    AcpOptions, Command, Config, InteractiveLaunch, InteractiveLaunchParseResult, LaunchModifiers, LintGuidanceError,
    LoadMcpRuntimeError, LoadMcpRuntimeFn, RECORD_MODIFIER_USAGE, RunDeps, RunResult, SessionRecoveryFailure, WriteFn,
    command_after_global_launch_args, parse, parse_interactive_launch, record_requested,
};
use crate::surface::run::{
    MaskedKeyError, read_masked_key_default, run_if_requested, setup_terminal_available_default, write_real_stderr,
    write_real_stdout,
};
use crate::surface::support;
pub(crate) use constants::INTERACTIVE_UNAVAILABLE_MESSAGE;
use constants::{
    BENCH_VARIABLE, COLUMNS_VARIABLE, DUMB_TERMINAL, FULL_CONFIG_COMMANDS, HELD_COMMIT_WAIT, INTERACTIVE_AVAILABLE,
    MCP_CREDENTIAL_BUDGET, TERM_VARIABLE, USAGE_CHATGPT_ORIGIN_ENV, USAGE_GROK_ORIGIN_ENV, USAGE_REQUEST_TIMEOUT,
    VERCEL_OIDC_TOKEN_VARIABLE, VERCEL_TOKEN_VARIABLE,
};
pub use constants::{
    GATEWAY_RETRY_COUNT, IGNORED_LIST_ENTRIES, INTERACTIVE_ELICITATION, MODELS_PATH, NO_COLOR_VARIABLE,
};
use trogonai_harness_config::ProjectMcpAction as CliAction;
use trogonai_harness_config::{LanguageServerTrustAction as TrustAction, LanguageServerTrustMutation};
#[cfg(test)]
use trogonai_harness_mcp::config_store::load_config_from_path;
use trogonai_harness_mcp::project_config::ProjectMcpAction as StoreAction;
#[cfg(test)]
use trogonai_harness_mcp::server_runtime::roster::servers_from_configs;
#[cfg(test)]
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;

/// What identifies this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Build {
    pub(crate) version: String,
    pub(crate) revision: String,
    pub(crate) channel: Channel,
}

impl Build {
    pub(crate) fn current() -> Self {
        const CHANNEL: Channel = compiled_update_channel();
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            revision: trogonai_harness_upgrade::BUILD_REVISION.to_owned(),
            channel: CHANNEL,
        }
    }
}

#[expect(
    clippy::panic,
    reason = "only evaluated in a `const`, so an unknown compiled channel stops the build"
)]
const fn compiled_update_channel() -> Channel {
    match option_env!("TROGONAI_AGENT_UPDATE_CHANNEL") {
        None => Channel::Stable,
        Some(raw) => {
            let bytes = raw.as_bytes();
            if const_eq_ignore_ascii_case(bytes, b"stable") {
                Channel::Stable
            } else if const_eq_ignore_ascii_case(bytes, b"dev") {
                Channel::Dev
            } else {
                panic!("invalid compiled update channel")
            }
        }
    }
}

const fn const_eq_ignore_ascii_case(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if !a[i].eq_ignore_ascii_case(&b[i]) {
            return false;
        }
        i += 1;
    }
    true
}

/// Which entry config a command line needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryConfigKind {
    /// No arguments at all: nothing the config carries is read before the
    /// interactive launch is refused.
    Empty,
    /// A command that runs without the gateway prompt, tool limits or the
    /// permission reviewer.
    Local,
    /// `ask`, `acp`, `pr` or `issue`, which run the full agent.
    Full,
}

impl EntryConfigKind {
    pub(crate) fn for_args(args: &[String]) -> Self {
        if args.is_empty() {
            Self::Empty
        } else if needs_full_entry_config(args) {
            Self::Full
        } else {
            Self::Local
        }
    }

    fn prompt_policy(self) -> PromptPolicy {
        match self {
            Self::Full => crate::definitions_selection::policy(),
            Self::Local | Self::Empty => PromptPolicy::new(""),
        }
    }

    fn limits(self) -> ToolLimits {
        match self {
            Self::Full => ToolLimits::FULL,
            Self::Local | Self::Empty => ToolLimits::NONE,
        }
    }

    fn gateway(self) -> GatewayDefaults {
        match self {
            Self::Full | Self::Local => GatewayDefaults::production(),
            Self::Empty => GatewayDefaults::empty(),
        }
    }
}

pub(crate) fn needs_full_entry_config(args: &[String]) -> bool {
    command_after_global_launch_args(args).is_some_and(|command| FULL_CONFIG_COMMANDS.contains(&command))
}

/// The tool limits one entry config carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolLimits {
    /// Most entries one directory listing returns.
    pub max_list_entries: usize,
    /// Most bytes one file read returns.
    pub max_read_file_bytes: usize,
    /// Most lines one file read returns.
    pub max_read_file_lines: usize,
    /// Longest line a file read returns before truncating it.
    pub max_read_file_line_len: usize,
    /// Output budget for one command run.
    pub max_command_output_bytes: OutputLimit,
    /// Output budget for one tool result.
    pub max_tool_result_bytes: OutputLimit,
    /// How many earlier turns are kept in the model's history.
    pub max_history_turns: usize,
}

impl ToolLimits {
    /// The limits a full entry config (`ask`, `acp`, `pr`, `issue`) runs with.
    pub const FULL: Self = Self {
        max_list_entries: 100,
        max_read_file_bytes: 50 * 1024,
        max_read_file_lines: 400,
        max_read_file_line_len: 2000,
        max_command_output_bytes: OutputLimit { max_bytes: 64 * 1024 },
        max_tool_result_bytes: OutputLimit { max_bytes: 64 * 1024 },
        max_history_turns: 8,
    };

    /// The limits for commands that run no agent tools: every budget is zero.
    pub const NONE: Self = Self {
        max_list_entries: 0,
        max_read_file_bytes: 0,
        max_read_file_lines: 0,
        max_read_file_line_len: 0,
        max_command_output_bytes: OutputLimit { max_bytes: 0 },
        max_tool_result_bytes: OutputLimit { max_bytes: 0 },
        max_history_turns: 0,
    };
}

/// The gateway defaults one entry config carries.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GatewayDefaults {
    default_model: ModelId,
    default_agent_step_limit: MaxAgentSteps,
    gateway_retry_count: usize,
    gateway_chat_url: ChatUrl,
    models_path: &'static str,
}

impl GatewayDefaults {
    fn production() -> Self {
        Self {
            default_model: default_model(),
            default_agent_step_limit: MaxAgentSteps::from_count(0),
            gateway_retry_count: GATEWAY_RETRY_COUNT,
            gateway_chat_url: ChatUrl::default(),
            models_path: MODELS_PATH,
        }
    }

    fn empty() -> Self {
        Self {
            default_model: default_model(),
            default_agent_step_limit: MaxAgentSteps::from_count(0),
            gateway_retry_count: 0,
            gateway_chat_url: ChatUrl::default(),
            models_path: "",
        }
    }
}

fn default_model() -> ModelId {
    const { ModelId::from_static(DEFAULT_MODEL) }
}

/// Why the entry could not stand the machine up.
#[derive(Debug, thiserror::Error)]
pub enum EntryError {
    /// The current working directory could not be read.
    #[error("the working directory is unavailable: {0}")]
    WorkingDirectory(io::Error),
    /// The system entropy source could not be opened.
    #[error("the entropy source is unavailable: {0}")]
    Entropy(io::Error),
    /// No home directory is known, so no profile can be selected.
    #[error("HOME is not set, so the profile directory is unavailable")]
    NoHome,
    /// The profile's parent directory could not be opened.
    #[error("the home directory could not be opened: {0}")]
    Home(OpenDirError),
    /// The selected profile root is not valid.
    #[error(transparent)]
    InvalidProfile(trogonai_harness_host::InvalidProfileRootError),
    /// The managed skill store could not be opened; carries the cause's message.
    #[error("the managed skill store could not be opened: {0}")]
    SkillStore(String),
}

/// Where `run_acp_server` reads its client and writes its replies.
///
/// Each connection owns its streams so a pending client read can be driven
/// alongside provider work without sharing mutable input between connections.
pub trait AcpStandardStreams {
    /// A source over whatever this host calls standard input.
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String>;
    /// A sink over whatever this host calls standard output.
    fn acp_writer(&self) -> Box<dyn FrameSink>;
}

/// The real process streams, as an [`AcpStandardStreams`].
struct NativeAcpStreams;

struct NativeAcpInput(trogonai_harness_host_native::NativeAsyncStandardInput);

#[async_trait(?Send)]
impl AsyncByteSource for NativeAcpInput {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        trogonai_harness_host::standard_input::StandardInput::read(&mut self.0, destination)
            .await
            .unwrap_or(0)
    }
}

impl AcpStandardStreams for NativeAcpStreams {
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String> {
        trogonai_harness_host_native::NativeAsyncStandardInput::new()
            .map(|input| Box::new(NativeAcpInput(input)) as Box<dyn AsyncByteSource>)
            .map_err(|error| error.to_string())
    }

    fn acp_writer(&self) -> Box<dyn FrameSink> {
        Box::new(StandardOutput::new())
    }
}

/// The native host every production seam is built over.
pub struct Machine {
    /// Wall-clock time source.
    pub clock: Arc<dyn Clock>,
    /// Sleeps and timeouts.
    pub timer: Arc<dyn Timer>,
    /// Randomness source.
    pub entropy: Arc<dyn Entropy>,
    /// The native file system.
    pub files: Arc<dyn FileSystem>,
    /// Process environment variables.
    pub environment: Arc<dyn Environment>,
    /// Starts child processes.
    pub process: Arc<NativeProcessSpawn>,
    /// The directory the process was started in.
    pub working_directory: PathBuf,
    streams: Arc<dyn AcpStandardStreams>,
}

impl Machine {
    /// Opens the native host over the real process environment and working directory.
    pub fn open() -> Result<Self, EntryError> {
        let working_directory = std::env::current_dir().map_err(EntryError::WorkingDirectory)?;
        let entropy = SystemEntropy::open().map_err(EntryError::Entropy)?;
        Ok(Self::over(
            Arc::new(ProcessEnvironment),
            working_directory,
            entropy,
            Arc::new(NativeAcpStreams),
        ))
    }

    /// Builds the native host over the given environment, working directory, entropy and ACP streams.
    pub fn over(
        environment: Arc<dyn Environment>,
        working_directory: PathBuf,
        entropy: SystemEntropy,
        streams: Arc<dyn AcpStandardStreams>,
    ) -> Self {
        Self {
            clock: Arc::new(SystemClock::new()),
            timer: Arc::new(BlockingTimer),
            entropy: Arc::new(entropy),
            files: Arc::new(NativeFileSystem::new()),
            environment,
            process: Arc::new(NativeProcessSpawn::new()),
            working_directory,
            streams,
        }
    }

    /// Builds the tracer the environment selects, writing to a trace file when one is configured.
    pub fn tracer(&self) -> Tracer {
        configured_tracer(self.clock.clone(), self.environment.as_ref(), &self.working_directory)
    }

    /// The URL opener for the current platform.
    pub fn url_opener(&self) -> LauncherUrlOpener {
        LauncherUrlOpener::for_current_target(self.process.clone())
    }

    /// The Vercel sandbox provider, authenticated with whichever Vercel token the environment carries.
    pub fn devbox_provider(&self) -> Box<dyn DevboxProvider> {
        let token = VercelToken::preferred(
            self.environment.var(VERCEL_OIDC_TOKEN_VARIABLE).as_deref(),
            self.environment.var(VERCEL_TOKEN_VARIABLE).as_deref(),
        );
        Box::new(VercelSandbox::new(
            HttpVercelTransport::new(NativeHttpTransport::new(), self.clock.clone(), self.timer.clone()),
            token,
            self.clock.clone(),
        ))
    }

    /// Opens the selected profile's private store, where managed skill install locks are kept.
    pub fn managed_skill_locks(&self) -> Result<PrivateStore, EntryError> {
        let profile = trogonai_harness_host::selected_profile(self.environment.as_ref())
            .map_err(EntryError::InvalidProfile)?
            .ok_or(EntryError::NoHome)?;
        let actual_home = profile_home(self.environment.as_ref());
        let handle = trogonai_harness_host_native::open_profile_parent(
            &profile,
            actual_home.as_ref().map(|home| home.as_path()),
            true,
        )
        .map_err(EntryError::Home)?
        .ok_or(EntryError::NoHome)?;
        let parent = PrivateStore::new(handle)
            .with_profile(&profile)
            .map_err(|error| EntryError::SkillStore(error.to_string()))?;
        block_on(parent.child(&parent.profile_directory())).map_err(|error| EntryError::SkillStore(error.to_string()))
    }

    /// Discovers the configuration file paths for this environment and working directory.
    pub fn config_paths(&self) -> Result<ConfigPaths, StartupStateError> {
        Ok(ConfigPaths::discover(
            self.environment.as_ref(),
            &self.working_directory,
        )?)
    }
}

/// Fetches a skill repository by running a trusted `git clone`.
pub struct NativeSkillFetcher {
    processes: Arc<dyn PipelineSpawn>,
    files: Arc<dyn FileSystem>,
    cancel: CancelToken,
}

impl NativeSkillFetcher {
    /// Builds a fetcher that starts `git` through `processes` and stops it when `cancel` fires.
    pub fn new(processes: Arc<dyn PipelineSpawn>, files: Arc<dyn FileSystem>, cancel: CancelToken) -> Self {
        Self {
            processes,
            files,
            cancel,
        }
    }
}

#[async_trait]
impl SkillFetcher for NativeSkillFetcher {
    async fn clone_into(&self, url: &str, destination: &Path) -> Result<(), FetchFailedError> {
        let url = CloneUrl::new(url).map_err(|error| FetchFailedError(error.to_string()))?;
        let program = GitProgram::trusted(self.files.as_ref())
            .await
            .ok_or_else(|| FetchFailedError("no trusted git was found".to_owned()))?;
        let command = clone_command(&program, &url, destination);
        let pipeline = Pipeline::of(vec![command]).stopped_by(self.cancel.clone());
        let mut events = self
            .processes
            .start(pipeline)
            .await
            .map_err(|error| FetchFailedError(error.to_string()))?;
        while let Some(event) = events.next().await {
            match event.map_err(|error| FetchFailedError(error.to_string()))? {
                PipelineEvent::Wrote { .. } => {}
                PipelineEvent::Ended { status, .. } if status.is_success() => return Ok(()),
                PipelineEvent::Ended { status, .. } => {
                    return Err(FetchFailedError(format!("git clone ended with {status:?}")));
                }
            }
        }
        Err(FetchFailedError(
            "git clone ended without reporting its status".to_owned(),
        ))
    }
}

/// The host [`InstallSkillTool`] needs, over the same machine seams the
/// `trogonai skill install` command already reaches through
/// [`Machine::managed_skill_locks`] and [`NativeSkillFetcher`].
///
/// A separate [`CancelToken`] from the CLI subcommand's: an install started
/// by a model mid-turn is stopped the way a tool call is stopped, not the way
/// a `skill install` invocation is stopped, even though both run the same
/// fetcher.
pub fn install_skill_seams(machine: &Machine, locks: PrivateStore) -> InstallSeams {
    InstallSeams {
        locks,
        entropy: machine.entropy.clone(),
        timer: machine.timer.clone(),
        fetcher: Arc::new(NativeSkillFetcher::new(
            machine.process.clone(),
            machine.files.clone(),
            CancelToken::new(),
        )),
        scratch_root: std::env::temp_dir(),
    }
}

/// Registers `install_skill` the one way it is ever registered.
///
/// Both [`EntryDeps::native_tool_registry`] (headless) and
/// [`run_native_interactive`] call this directly rather than each building
/// the tool inline, so a test that calls it is exercising the same
/// production code both composition roots run, not a copy of it.
///
/// # Panics
///
/// Never: `install_skill` is a distinct shipped name.
fn register_install_skill(
    registry: &mut Registry,
    machine: &Machine,
    managed_skills_dir: PathBuf,
    locks: PrivateStore,
) {
    register_install_skill_with_seams(registry, managed_skills_dir, install_skill_seams(machine, locks));
}

/// Registers `install_skill` over seams the caller already built.
#[expect(
    clippy::expect_used,
    reason = "install_skill has a shipped name distinct from every other tool's"
)]
pub fn register_install_skill_with_seams(registry: &mut Registry, managed_skills_dir: PathBuf, seams: InstallSeams) {
    registry
        .register(Arc::new(InstallSkillTool::new(Some(managed_skills_dir), seams)))
        .expect("install_skill has a distinct shipped name");
}

/// The E2E origins only move to loopback.
pub fn usage_host(machine: &Machine, home: Option<PrivateStore>) -> trogonai_harness_usage::dashboard::Host {
    let environment = machine.environment.as_ref();
    let issuer = trogonai_harness_auth::configured_issuer_url(environment)
        .ok()
        .filter(|issuer| trogonai_harness_auth::is_loopback_e2e_issuer(issuer));
    let local = home.clone().map(|home| {
        Arc::new(trogonai_harness_usage_ledger::local::SignInLedger::new(
            home,
            Arc::clone(&machine.clock),
            Arc::clone(&machine.timer),
            Arc::clone(&machine.entropy),
        )) as Arc<dyn trogonai_harness_usage::local::Ledger>
    });
    trogonai_harness_usage::dashboard::Host {
        transport: Arc::new(NativeHttpTransport::with_timeout(USAGE_REQUEST_TIMEOUT)),
        clock: Arc::clone(&machine.clock),
        timer: Arc::clone(&machine.timer),
        home,
        local,
        origins: trogonai_harness_usage::fetch::Origins::resolve(
            trogonai_harness_gateway::GatewayEndpoint::resolve(
                environment.var(trogonai_harness_gateway::BASE_URL_ENV).as_deref(),
            ),
            issuer.as_deref(),
            environment.var(USAGE_CHATGPT_ORIGIN_ENV).as_deref(),
            environment.var(USAGE_GROK_ORIGIN_ENV).as_deref(),
        ),
    }
}

/// The profile directory, opened once, and the credential seams that read it.
pub struct ProfileSeams {
    /// Handle to the profile's opened parent directory.
    pub handle: Arc<dyn PrivateDirHandle>,
    /// Private store scoped to the selected profile.
    pub store: PrivateStore,
    /// Path of the directory that holds the profile root.
    pub parent: PathBuf,
    actual_home: Option<PathBuf>,
    /// The selected profile.
    pub profile: Profile,
    /// Saved provider sign-in sessions.
    pub sessions: Arc<SessionStore>,
    /// Secret store for the profile's credentials.
    pub secrets: Arc<dyn SecretStore>,
    /// Transport OAuth sign-in and renewal requests go out through.
    pub transport: Arc<dyn OAuthTransport>,
    http: Arc<dyn HttpTransport>,
    /// Providers configured in the profile's settings.
    pub configured_providers: Arc<ConfiguredProviderRegistry>,
}

impl ProfileSeams {
    /// Opens the selected profile under the machine's home directory and builds its seams.
    pub fn open(machine: &Machine) -> Result<Self, EntryError> {
        let actual_home = profile_home(machine.environment.as_ref()).map(HomeDirectory::into_path_buf);
        let profile = trogonai_harness_host::selected_profile(machine.environment.as_ref())
            .map_err(EntryError::InvalidProfile)?
            .ok_or(EntryError::NoHome)?;
        let parent = profile.root().parent().ok_or(EntryError::NoHome)?.to_path_buf();
        let handle = trogonai_harness_host_native::open_profile_parent(&profile, actual_home.as_deref(), true)
            .map_err(EntryError::Home)?
            .ok_or(EntryError::NoHome)?;
        Ok(Self::over_selected_with_seams(
            machine,
            handle,
            parent,
            actual_home,
            profile,
            Arc::new(HostOAuthTransport::new(
                NativeHttpTransport::new(),
                machine.timer.clone(),
            )),
            Arc::new(NativeHttpTransport::new()),
        ))
    }

    /// Seams over the profile directory `handle` at `home`, with this machine's
    /// real transports.
    #[cfg(any(test, feature = "test-support"))]
    pub fn over(machine: &Machine, handle: Arc<dyn PrivateDirHandle>, home: PathBuf) -> Self {
        Self::over_with_seams(
            machine,
            handle,
            home,
            Arc::new(HostOAuthTransport::new(
                NativeHttpTransport::new(),
                machine.timer.clone(),
            )),
            Arc::new(NativeHttpTransport::new()),
        )
    }

    /// The same construction as [`Self::over`], with the OAuth transport and
    /// the HTTP transport swapped for the given seams.
    ///
    /// `http` is the same story one layer down: the model catalog a signed-in provider is validated against (`CatalogSources` in `entry/provider_auth.rs`) reads it from here rather than constructing its own `NativeHttpTransport`, so a substitute given here reaches sign-in *and* the catalog check that follows it. Production always goes through [`Self::over`] with the real transports above; this exists so a test can substitute either without touching `run_login`, `run_logout`, `run_teams` or anything that composes them.
    #[cfg(any(test, feature = "test-support"))]
    pub fn over_with_seams(
        machine: &Machine,
        handle: Arc<dyn PrivateDirHandle>,
        home: PathBuf,
        transport: Arc<dyn OAuthTransport>,
        http: Arc<dyn HttpTransport>,
    ) -> Self {
        let profile = Profile::in_home(&home);
        Self::over_selected_with_seams(machine, handle, home.clone(), Some(home), profile, transport, http)
    }

    fn over_selected_with_seams(
        machine: &Machine,
        handle: Arc<dyn PrivateDirHandle>,
        parent: PathBuf,
        actual_home: Option<PathBuf>,
        profile: Profile,
        transport: Arc<dyn OAuthTransport>,
        http: Arc<dyn HttpTransport>,
    ) -> Self {
        #[expect(
            clippy::expect_used,
            reason = "a selected profile is validated before the entry opens a store on it"
        )]
        let store = PrivateStore::new(handle.clone())
            .with_profile(&profile)
            .expect("a selected profile is validated");
        let configured_providers = {
            let host = StoreHost::new(machine.clock.clone(), machine.timer.clone(), machine.entropy.clone());
            block_on(Store::from_profile(handle.as_ref(), &profile, OpenMode::ReadOnly, host))
                .ok()
                .and_then(|settings| block_on(load_configured_providers(&settings)).ok())
                .unwrap_or_default()
        };
        Self {
            sessions: Arc::new(SessionStore::new(
                store.clone(),
                machine.clock.clone(),
                machine.timer.clone(),
            )),
            secrets: Arc::from(Self::boxed_secret_store(machine, &store)),
            transport,
            http,
            configured_providers: Arc::new(configured_providers),
            handle,
            store,
            parent,
            actual_home,
            profile,
        }
    }

    fn boxed_secret_store(machine: &Machine, store: &PrivateStore) -> Box<dyn SecretStore> {
        // Unit tests keep the profile-file store so they never reach the real Keychain.
        #[cfg(all(target_os = "macos", not(test)))]
        {
            platform_secret_store(
                store.clone(),
                Arc::clone(&machine.process) as Arc<dyn trogonai_harness_host::ProcessSpawn>,
                machine.environment.clone(),
                machine.tracer(),
            )
        }
        #[cfg(not(all(target_os = "macos", not(test))))]
        {
            Box::new(ProfileSecretStore::new(
                store.clone(),
                machine.environment.clone(),
                machine.tracer(),
            ))
        }
    }

    fn resolver<'run>(&'run self, machine: &'run Machine) -> CredentialResolver<'run> {
        CredentialResolver::new(
            &self.sessions,
            self.secrets.as_ref(),
            self.transport.as_ref(),
            machine.environment.as_ref(),
            machine.clock.as_ref(),
        )
        .with_configured_providers(self.configured_providers.as_ref())
    }

    /// Configured-provider definitions loaded from the profile settings store.
    pub(crate) fn configured_providers(&self) -> &ConfiguredProviderRegistry {
        &self.configured_providers
    }

    fn home_string(&self) -> Option<String> {
        self.actual_home
            .as_ref()
            .map(|home| home.to_string_lossy().into_owned())
    }

    pub(crate) fn selected_profile(&self) -> &Profile {
        &self.profile
    }

    /// Where the profile keeps managed skills.
    pub fn managed_skills_dir(&self) -> PathBuf {
        self.profile.managed_skills_dir()
    }

    /// The profile's secret store.
    pub fn profile_secret_store(&self) -> Arc<dyn SecretStore> {
        Arc::clone(&self.secrets)
    }

    pub(crate) fn home(&self) -> &Path {
        &self.parent
    }

    pub(crate) fn handle(&self) -> &Arc<dyn PrivateDirHandle> {
        &self.handle
    }

    /// The private store scoped to the selected profile.
    pub fn store(&self) -> &PrivateStore {
        &self.store
    }

    /// Saved provider sign-in sessions.
    pub fn sessions(&self) -> &SessionStore {
        &self.sessions
    }

    pub(crate) fn transport(&self) -> &dyn OAuthTransport {
        self.transport.as_ref()
    }

    /// The HTTP transport model-catalog and provider fetches go out through.
    ///
    /// Returned owned rather than borrowed: every caller (`CatalogSources`,
    /// the Codex/Grok catalog sources) stores it beside seams it already
    /// clones out of `Machine`, and `Arc::clone` is what makes that cheap.
    pub(crate) fn http(&self) -> Arc<dyn HttpTransport> {
        Arc::clone(&self.http)
    }

    /// Opens the profile's settings store read-only, or `None` when it cannot be opened.
    pub fn settings_store(&self, machine: &Machine) -> Option<Store> {
        self.settings_store_with_mode(machine, OpenMode::ReadOnly)
    }

    /// Opens the profile's settings store in `mode`, or `None` when it cannot be opened.
    pub fn settings_store_with_mode(&self, machine: &Machine, mode: OpenMode) -> Option<Store> {
        let host = StoreHost::new(machine.clock.clone(), machine.timer.clone(), machine.entropy.clone());
        block_on(Store::from_profile(self.handle.as_ref(), &self.profile, mode, host)).ok()
    }
}

/// The production [`RecoveredSnapshots`]: wraps the same [`SessionImageRepair`]
/// [`EntryDeps::native_session_backend`] already builds for an ordinary
/// resume, since a recovery copy needs exactly the same capture behavior.
/// [`RecoveredSnapshots::copy`] is synchronous where [`LegacyImageRepair`]'s
/// own method is async, so this only bridges the two with `block_on`, the
/// same way every other `RunDeps` closure in this file does.
pub struct EntryRecoveredSnapshots<'a> {
    /// The image repair a recovery copy captures through.
    pub repair: &'a SessionImageRepair,
}

impl RecoveredSnapshots for EntryRecoveredSnapshots<'_> {
    fn copy(
        &self,
        images_dir: &std::path::Path,
        attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        block_on(self.repair.capture(images_dir, attachment))
    }
}

/// The production [`RecoveredReplay`]: reads the just-copied command replay
/// back through [`trogonai_harness_tooling::command_replay::frames`], the same framed-output
/// decoder the capture side writes, and reports whether every frame decoded.
pub struct EntryRecoveredReplay;

#[async_trait::async_trait]
impl RecoveredReplay for EntryRecoveredReplay {
    async fn reads_through(
        &self,
        target: &mut SessionChildCapability,
        descriptor: &CommandOutputReplayDescriptor,
    ) -> bool {
        let Ok(name) = ManagedName::new(&descriptor.handle) else {
            return false;
        };
        let Ok(file) = target
            .open_file_read_only(ManagedChildKind::CommandArtifacts, &name)
            .await
        else {
            return false;
        };
        let Ok(bytes) = file.read_to_end(descriptor.framed_bytes).await else {
            return false;
        };
        if bytes.len() != descriptor.framed_bytes {
            return false;
        }
        trogonai_harness_tooling::command_replay::frames(&bytes)
            .is_ok_and(|frames| frames.into_iter().all(|frame| frame.is_ok()))
    }
}

/// The name [`recover_session`][EntryDeps::recover_session]'s closure reports
/// for a [`SessionRecoveryError`], the way every other lookup in
/// `crate::surface::support` names its own error.
///
/// [`SessionRecoveryError::name`] does not exist (see
/// [`SessionRecoveryFailure`]'s own doc comment), so this is that
/// name lookup, kept here rather than in `support` because it is this file's
/// own composition, [`EntryRecoveredSnapshots`] and [`EntryRecoveredReplay`]
/// included, that can produce every variant.
fn session_recovery_failure_name(error: &SessionRecoveryError) -> &'static str {
    match error {
        SessionRecoveryError::RequiresCurrentSchema => "SessionRecoveryRequiresCurrentSchema",
        SessionRecoveryError::UnsupportedSchema => "SessionRecoveryUnsupportedSchema",
        SessionRecoveryError::BoundaryInvalid => "SessionRecoveryBoundaryInvalid",
        SessionRecoveryError::Indeterminate => "SessionRecoveryIndeterminate",
        SessionRecoveryError::NotNeeded => "SessionRecoveryNotNeeded",
        SessionRecoveryError::SessionBusy => "SessionBusy",
        SessionRecoveryError::AuthorityBoundaryUnavailable => "SessionAuthorityBoundaryUnavailable",
        SessionRecoveryError::CommitBoundaryUnavailable => "SessionCommitBoundaryUnavailable",
        SessionRecoveryError::CommitLockCancelled => "SessionCommitLockCancelled",
        SessionRecoveryError::Open(_) => "SessionOpenFailed",
        SessionRecoveryError::Resume(_) => "SessionResumeFailed",
        SessionRecoveryError::Authority(_) => "SessionAuthorityFailed",
        SessionRecoveryError::Staging(_) => "SessionRecoveryStagingFailed",
        SessionRecoveryError::Start(_) => "SessionRecoveryStartFailed",
        SessionRecoveryError::ChildStore(_) => "SessionRecoveryChildStoreFailed",
        SessionRecoveryError::ChildCapability(_) => "SessionRecoveryChildCapabilityFailed",
        SessionRecoveryError::Format(_) => "SessionRecoveryFormatFailed",
        SessionRecoveryError::Unavailable(_) => "SessionRecoveryUnavailable",
    }
}

/// The user-facing text for a settings store failure.
pub fn store_error_name(error: StoreError) -> String {
    match error {
        StoreError::Config(config) => config.to_string(),
        StoreError::Invalid(invalid) => invalid.to_string(),
        StoreError::File(file) => file.to_string(),
        StoreError::Roster(roster) => roster.to_string(),
        StoreError::AmbiguousServerKey => error.to_string(),
        StoreError::ExistingServerConflict => error.to_string(),
        StoreError::Durable(error) => error.to_string(),
        StoreError::InvalidEntries => error.to_string(),
        StoreError::Lock(_) => error.to_string(),
    }
}

fn project_mcp_action_for_store(
    action: trogonai_harness_config::ProjectMcpAction,
    snapshot: trogonai_harness_mcp::project_config::ProjectMcpApprovalSnapshot,
) -> trogonai_harness_mcp::project_config::ProjectMcpAction {
    match action {
        CliAction::Approve(name) => StoreAction::Approve(name),
        CliAction::Reject(name) => StoreAction::Reject(name),
        CliAction::ApproveAll => StoreAction::ApproveAll(snapshot),
        CliAction::Reset => StoreAction::Reset,
    }
}

/// Everything the production `Config` and `RunDeps` are composed from.
pub struct EntryDeps {
    /// The native host.
    pub machine: Machine,
    /// The opened profile and its credential seams.
    pub profile: ProfileSeams,
    command_shell: Arc<crate::command_shell::NativeCommandShell>,
}

impl EntryDeps {
    /// How an ACP session opens its language servers, when the person
    /// configured any and a language-server component was selected.
    ///
    /// The configured servers are read once here, for the workspace the server
    /// was started in: the person's own, and that workspace's they approved.
    /// Each session then opens its own servers for its own workspace.
    fn acp_language_opener(&self) -> Option<trogonai_harness_acp::server::LanguageOpener> {
        let paths = self.machine.config_paths().ok()?;
        let mut loader = SettingsLoader::new(&paths, self.machine.files.clone());
        let store = self.profile.settings_store(&self.machine);
        if let Some(store) = store.as_ref() {
            loader = loader.reading_profile(store);
        }
        let settings = block_on(loader.merged(self.machine.environment.as_ref())).ok()?;
        let mut servers = settings.admitted_language_servers()?;
        // Told once here; the long-lived opener below has no use for them.
        crate::lsp_component_selection::announce_pending(&std::mem::take(&mut servers.pending), |notice| {
            let _ = write_real_stderr(&format!("trogonai-agent: {notice}\n"));
        });
        let timings = settings.language_server_timings.unwrap_or_default();
        let environment = Arc::clone(&self.machine.environment);
        let told = std::cell::Cell::new(false);
        Some(Rc::new(
            move |roots: &[PathBuf]| match crate::lsp_component_selection::open_uncached(
                Some(&servers),
                timings,
                roots,
                environment.as_ref(),
            ) {
                Ok(handle) => Some(trogonai_harness_acp::server::OpenedLanguage {
                    services: handle.services,
                    deadline: handle.deadline,
                }),
                Err(missing) => {
                    if let Some(notice) = missing.notice()
                        && !told.replace(true)
                    {
                        let _ = write_real_stderr(&format!("trogonai-agent: {notice}\n"));
                    }
                    None
                }
            },
        ))
    }

    /// Opens the selected profile on `machine` and composes the dependencies over it.
    pub fn open(machine: Machine) -> Result<Self, EntryError> {
        let profile = ProfileSeams::open(&machine)?;
        Ok(Self::over(machine, profile))
    }

    /// Composes the dependencies over an already opened machine and profile.
    pub fn over(machine: Machine, profile: ProfileSeams) -> Self {
        let command_shell = Arc::new(crate::command_shell::NativeCommandShell::for_environment(
            machine.environment.as_ref(),
            machine.process.clone(),
        ));
        Self {
            machine,
            profile,
            command_shell,
        }
    }

    /// The shell every reader in this run reports, judges and starts.
    pub fn command_shell(&self) -> Arc<dyn CommandShellSource> {
        self.command_shell.clone()
    }

    /// The native host.
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// The opened profile and its credential seams.
    pub fn profile(&self) -> &ProfileSeams {
        &self.profile
    }

    /// The full host, assembled fresh from this run's seams.
    ///
    /// Crate-visible so `config()`'s surface `Config` (and, downstream,
    /// `ask::run::Config`/`RunDeps`) can build the same `Host` a caller
    /// outside `entry` needs, rather than each re-deriving it from `Machine`
    /// and `ProfileSeams` by hand. Returns an owned `Host` rather than an
    /// `Arc<Host>`: one call site (`ServerHost::platform`) wants to own it
    /// outright, the other (`DefaultContextProvider::new`) wraps it itself.
    pub(crate) fn host(&self) -> Host {
        Host::builder(
            Capabilities::current(),
            self.machine.clock.clone(),
            self.machine.files.clone(),
            Arc::new(NativeHttpTransport::new()),
            self.profile.secrets.clone(),
            Arc::new(self.machine.url_opener()),
        )
        .with_process(self.machine.process.clone())
        .with_directories(Arc::new(NativeDirectoryTree::new()))
        .with_profile(self.profile.profile.clone())
        .with_optional_script_sandbox(crate::script_sandbox_selection::selected())
        .build()
    }

    /// The profile's home directory. Crate-visible for the same reason
    /// [`Self::host`] is: `ask::run::RunDeps::home` needs it, and
    /// `ProfileSeams` is private to this module.
    pub(crate) fn home(&self) -> &Path {
        &self.profile.parent
    }

    /// The profile's settings store, shaped for `ask::run::RunDeps::settings_store`.
    /// `ProfileSeams::settings_store` stays the one place a `Store` is opened;
    /// this only adds the `Rc<RefCell<_>>` sharing shape callers outside
    /// `entry` need for it.
    pub fn settings_store(&self) -> Option<Rc<RefCell<Store>>> {
        self.profile
            .settings_store(&self.machine)
            .map(|store| Rc::new(RefCell::new(store)))
    }

    /// The `LaunchConfig` one entry config carries, sharing `credential` with whoever resolves it later.
    fn launch_config(
        &self,
        kind: EntryConfigKind,
        credential: ResolvedCredential,
    ) -> LaunchConfig<NativeHttpTransport> {
        let gateway = kind.gateway();
        let limits = kind.limits();
        let context_provider = DefaultContextProvider::new(
            Arc::new(self.host()),
            self.machine.environment.clone(),
            Arc::new(self.machine.tracer()),
            TargetOs::current(),
            self.profile.home_string(),
        )
        .with_command_shell(self.command_shell());
        let ignored_list_entries = match kind {
            EntryConfigKind::Full => IGNORED_LIST_ENTRIES.map(str::to_owned).to_vec(),
            EntryConfigKind::Local | EntryConfigKind::Empty => Vec::new(),
        };
        let gateway_provider = gateway_pool::GatewayPoolHandle::install(
            self.machine.environment.as_ref(),
            gateway.gateway_chat_url.as_str(),
            credential.clone(),
            None,
            self.machine.environment.var("TROGONAI_AGENT_BENCH").is_none(),
        )
        .provider()
        .clone();
        let launch = LaunchConfig::new(
            gateway.default_model,
            gateway.default_agent_step_limit,
            gateway.gateway_retry_count,
            gateway.gateway_chat_url,
            gateway.models_path,
            gateway_provider,
            ProfileSeams::boxed_secret_store(&self.machine, &self.profile.store),
            kind.prompt_policy(),
            ContextRegistry::new(Arc::new(context_provider)),
            builtin_mode_set(read_only_tools()),
            limits.max_list_entries,
            limits.max_read_file_bytes,
            limits.max_read_file_lines,
            limits.max_read_file_line_len,
            limits.max_command_output_bytes,
            limits.max_tool_result_bytes,
            limits.max_history_turns,
        )
        .with_ignored_list_entries(ignored_list_entries);
        let tool_registry = self.native_tool_registry(
            Arc::new(credential.clone()),
            launch.skill_symlink_authorities().clone(),
            launch.skill_load_log().clone(),
        );
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "the rebound components are cached per root on the session thread, and their tools are not `Send`"
        )]
        let workspace_tools = Arc::new(crate::tool_component_selection::ComponentWorkspaceTools::new(
            Arc::clone(&self.machine.clock),
            Arc::new(self.machine.tracer()),
        ));
        launch
            .with_tool_registry(tool_registry)
            .with_workspace_tools(
                workspace_tools,
                // Session roots arrive canonical, so compare against the same
                // spelling: a symlinked cwd would otherwise rebind once for nothing.
                std::fs::canonicalize(&self.machine.working_directory)
                    .unwrap_or_else(|_| self.machine.working_directory.clone()),
            )
            .with_background_process_provider(
                if crate::execution_backend::is_docker(self.machine.environment.as_ref()) {
                    Box::new(trogonai_harness_host::background_process::UnavailableProcesses)
                } else {
                    Box::new(NativeBackgroundProcesses::new(self.machine.tracer()))
                },
            )
            .with_devbox_provider(self.devbox_provider())
    }

    /// A HOME-less process (`trogonai-agent acp` run with no `HOME` set, among others) has nowhere to lock a managed skills directory, so `install_skill` is left out of the registry this returns rather than the whole call aborting: every other native tool, `ask_user_question` included, is still registered.
    pub fn native_tool_registry(
        &self,
        credentials: Arc<dyn CredentialSeam>,
        skill_authorities: trogonai_harness_skills::SharedSymlinkAuthorities,
        skill_load_log: trogonai_harness_skills::SkillLoadLog,
    ) -> Registry {
        let mut registry =
            builtin_registry_sharing(self.profile.managed_skills_dir(), skill_authorities, skill_load_log);
        native_web::register_native_web_tools(
            &mut registry,
            Arc::new(native_web::NativeGatewaySearchProvider::from_seam(
                credentials,
                NativeHttpTransport::new(),
            )),
            Arc::new(self.machine.tracer()),
            Arc::clone(&self.machine.clock),
            Arc::clone(&self.machine.timer),
        );
        if let Ok(install_skill_locks) = self.machine.managed_skill_locks() {
            register_install_skill(
                &mut registry,
                &self.machine,
                self.profile.managed_skills_dir(),
                install_skill_locks,
            );
        }
        // A selected component has no native fallback: when it cannot serve
        // this workspace its tool is simply not offered, and the person is told.
        if let Err(error) = crate::tool_component_selection::register(
            &mut registry,
            &self.machine.working_directory,
            Arc::clone(&self.machine.clock),
            Arc::new(self.machine.tracer()),
        ) {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        }
        // Declared checks are the person's own; a project file cannot add one.
        if let Err(error) = crate::check_component::register(
            &mut registry,
            self.declared_checks().as_ref(),
            &self.machine.working_directory,
            trogonai_harness_host::selected_profile(self.machine.environment.as_ref())
                .ok()
                .flatten()
                .as_ref()
                .map(|profile| profile.root()),
            self.machine.environment.as_ref(),
            Arc::clone(&self.machine.clock),
            Arc::new(self.machine.tracer()),
        ) {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        }
        // A headless `trogonai-agent ask` run has nobody to ask, so it registers the tool the same unconditional way with nobody handed to `.asking(...)`: [`AskUserQuestionTool::call`] already answers [`trogonai_harness_agent::question_tool::NOT_AVAILABLE_SENTINEL`] for that case without touching the arguments.
        #[expect(
            clippy::expect_used,
            reason = "ask_user_question has a shipped name distinct from every other tool's"
        )]
        registry
            .register(Arc::new(AskUserQuestionTool::new()))
            .expect("ask_user_question has a distinct shipped name");
        registry
    }

    /// The checks the person's settings declare for `run_check`, if any.
    fn declared_checks(&self) -> Option<trogonai_harness_config::Checks> {
        let paths = self.machine.config_paths().ok()?;
        let mut loader = SettingsLoader::new(&paths, self.machine.files.clone());
        let store = self.profile.settings_store(&self.machine);
        if let Some(store) = store.as_ref() {
            loader = loader.reading_profile(store);
        }
        block_on(loader.merged(self.machine.environment.as_ref())).ok()?.checks
    }

    /// `fullEntryConfig`, `localEntryConfig` and `emptyEntryConfig` all carry this provider; only the credential differs, and a workload identity token always wins over a personal one when both are set.
    pub fn devbox_provider(&self) -> Box<dyn DevboxProvider> {
        self.machine.devbox_provider()
    }

    /// The surface `Config` for `kind`, or why the settings it is assembled from
    /// could not be read. Settings are a file a person edits, so a mistake in
    /// one is reported to them rather than treated as a broken invariant.
    pub fn config<'cfg>(
        &self,
        kind: EntryConfigKind,
        credential_resolver: &'cfg CredentialResolver<'cfg>,
    ) -> Result<Config<'cfg, NativeHttpTransport>, trogonai_harness_config::LoadError> {
        let build = Build::current();
        let app_version = build.version.clone();
        #[expect(
            clippy::expect_used,
            reason = "the working directory resolved at startup is never an empty workspace root"
        )]
        let paths = self
            .machine
            .config_paths()
            .expect("the working directory resolved at startup is never an empty workspace root");
        let profile = self.profile.settings_store(&self.machine);
        let loader = SettingsLoader::new(&paths, self.machine.files.clone());
        let environment = self.machine.environment.as_ref();
        let detailed = match profile.as_ref() {
            Some(profile) => block_on(loader.reading_profile(profile).detailed(environment))?,
            None => block_on(loader.detailed(environment))?,
        };
        let gateway_credential = ResolvedCredential::unresolved();
        Ok(Config {
            launch: self.launch_config(kind, gateway_credential.clone()),
            version: build.version,
            revision: build.revision,
            build_channel: build.channel,
            session_titles: detailed.settings.session_titles.unwrap_or(true),
            command_catalog: TOP_LEVEL_REGISTRY,
            mcp_tracer: self.machine.tracer(),
            config_command: Some(native_config::handler(&self.machine)),
            url_opener: Box::new(self.machine.url_opener()),
            skill_root_policy: ROOT_POLICY,
            inspect_mcp_profile_config: Box::new(
                McpCommands::new(self.machine.files.clone()).with_profile(self.profile.profile.clone()),
            ),
            load_mcp_runtime: self.load_mcp_runtime(),
            add_mcp_profile_server: self.add_mcp_profile_server(),
            remove_mcp_profile_server: self.remove_mcp_profile_server(),
            attempt_project_mcp_mutation: self.attempt_project_mcp_mutation(),
            language_server_trust: self.language_server_trust(),
            credential_resolver,
            search_provider: Arc::new(native_web::NativeGatewaySearchProvider::from_seam(
                Arc::new(gateway_credential.clone()),
                NativeHttpTransport::new(),
            )),
            gateway_credential: Some(gateway_credential),
            environment: self.machine.environment.clone(),
            command_shell: self.command_shell(),
            mcp_seams: Rc::new(
                crate::ask::mcp_seams::AskMcpSeams::new(
                    self.profile.handle.clone(),
                    Arc::new(NativeHttpTransport::new()),
                    self.profile.secrets.clone(),
                    self.machine.clock.clone(),
                    self.machine.timer.clone(),
                    self.machine.entropy.clone(),
                    app_version,
                )
                .with_profile_directory(self.profile.store.profile_directory()),
            ),
        })
    }

    fn add_mcp_profile_server(&self) -> crate::surface::parse::AddMcpProfileServerFn {
        let files = self.machine.files.clone();
        let selected = self.profile.profile.clone();
        Rc::new(move |intent| {
            let path = selected.mcp_config();
            block_on(crate::surface::mcp_dispatch::add_profile_server_at_path(
                files.as_ref(),
                &path,
                intent,
            ))
            .map_err(store_error_name)
        })
    }

    fn remove_mcp_profile_server(&self) -> crate::surface::parse::RemoveMcpProfileServerFn {
        let files = self.machine.files.clone();
        let selected = self.profile.profile.clone();
        Rc::new(move |name| {
            let path = selected.mcp_config();
            block_on(crate::surface::mcp_dispatch::remove_profile_server_at_path(
                files.as_ref(),
                &path,
                &name,
            ))
            .map_err(store_error_name)
        })
    }

    /// Answers `trogonai-agent lsp` from the person's settings and the
    /// workspace's own file, writing decisions to the person's settings.
    fn language_server_trust(&self) -> crate::surface::parse::LanguageServerTrustFn {
        let selected = self.profile.profile.clone();
        let profile_handle = Arc::clone(&self.profile.handle);
        let files = Arc::clone(&self.machine.files);
        let environment = Arc::clone(&self.machine.environment);
        let clock = Arc::clone(&self.machine.clock);
        let timer = Arc::clone(&self.machine.timer);
        let entropy = Arc::clone(&self.machine.entropy);
        Rc::new(move |workspace_root, request| {
            let paths =
                ConfigPaths::discover(environment.as_ref(), workspace_root).map_err(|error| error.to_string())?;
            let host = StoreHost::new(clock.clone(), timer.clone(), entropy.clone());
            let open = |mode| {
                block_on(Store::from_profile(
                    profile_handle.as_ref(),
                    &selected,
                    mode,
                    host.clone(),
                ))
                .map_err(|error| error.to_string())
            };
            let settings = || {
                let store = open(OpenMode::ReadOnly)?;
                block_on(
                    SettingsLoader::new(&paths, files.clone())
                        .reading_profile(&store)
                        .merged(environment.as_ref()),
                )
                .map_err(|error| error.to_string())
            };
            let workspace = paths.workspace_root().display().to_string();
            let (action, said) = match request {
                Request::List => {
                    return Ok(crate::lsp_component_selection::render_trust(&settings()?));
                }
                Request::Approve(name) => {
                    let settings = settings()?;
                    let server = settings
                        .workspace_language_servers
                        .as_ref()
                        .and_then(|servers| servers.servers.iter().find(|server| server.name == name))
                        .ok_or_else(|| {
                            format!(
                                "this workspace's .trogonai-agent.json configures no language server named '{name}'"
                            )
                        })?;
                    let said = format!(
                        "Approved language server '{name}' ({}) for {workspace}.\n",
                        server.command_line()
                    );
                    let fingerprint = server.fingerprint();
                    (TrustAction::Approve { fingerprint, name }, said)
                }
                Request::Reject(name) => {
                    let said = format!("Declined language server '{name}' for {workspace}.\n");
                    (TrustAction::Reject { name }, said)
                }
                Request::Forget(name) => {
                    let said = format!("Forgot the decision about language server '{name}' for {workspace}.\n");
                    (TrustAction::Forget { name }, said)
                }
            };
            let mutation = LanguageServerTrustMutation::new(
                DurablePath::new(paths.workspace_root()).map_err(|error| error.to_string())?,
                action,
            )
            .map_err(|error| error.to_string())?;
            let mut store = open(OpenMode::Writable)?;
            block_on(store.apply_language_server_trust(mutation)).map_err(|error| error.to_string())?;
            Ok(said)
        })
    }

    /// Builds the seam that changes which workspace MCP servers are trusted.
    pub fn attempt_project_mcp_mutation(&self) -> crate::surface::parse::AttemptProjectMcpMutationFn {
        let selected = self.profile.profile.clone();
        let profile_handle = Arc::clone(&self.profile.handle);
        let files = Arc::clone(&self.machine.files);
        let environment = Arc::clone(&self.machine.environment);
        let clock = Arc::clone(&self.machine.clock);
        let timer = Arc::clone(&self.machine.timer);
        let entropy = Arc::clone(&self.machine.entropy);
        Rc::new(move |workspace_root, action| {
            let snapshot = if matches!(action, trogonai_harness_config::ProjectMcpAction::ApproveAll) {
                block_on(trogonai_harness_mcp::config_runtime::capture_workspace_approval(
                    files.as_ref(),
                    environment.as_ref(),
                    &selected.mcp_config(),
                    workspace_root,
                ))
                .map_err(|error| error.to_string())?
            } else {
                trogonai_harness_mcp::project_config::ProjectMcpApprovalSnapshot::default()
            };
            let mutation = ProjectMcpMutation::new(
                DurablePath::new(workspace_root).map_err(|error| error.to_string())?,
                project_mcp_action_for_store(action, snapshot),
            )
            .map_err(|error| error.to_string())?;
            let host = StoreHost::new(clock.clone(), timer.clone(), entropy.clone());
            let mut store = block_on(Store::from_profile(
                profile_handle.as_ref(),
                &selected,
                OpenMode::Writable,
                host,
            ))
            .map_err(|error| error.to_string())?;
            match block_on(store.attempt_project_mcp_mutation(mutation)) {
                CommitAttempt::Answered(_) => Ok(()),
                CommitAttempt::Failed(failure) => Err(failure.error.to_string()),
            }
        })
    }

    fn load_mcp_runtime(&self) -> LoadMcpRuntimeFn {
        native_mcp_configuration::loader(&self.machine, &self.profile)
    }

    fn load_startup_state(
        &self,
        default_model: &str,
        default_agent_step_limit: MaxAgentSteps,
    ) -> Result<StartupState, StartupStateError> {
        let paths = self.machine.config_paths()?;
        let profile = self.profile.settings_store(&self.machine);
        let resolver = self.profile.resolver(&self.machine);
        block_on(startup_state::load_startup_state(
            &paths,
            profile.as_ref(),
            self.machine.files.clone(),
            self.machine.environment.as_ref(),
            default_model,
            default_agent_step_limit,
            &resolver,
        ))
    }

    fn load_startup_state_without_credentials(
        &self,
        default_model: &str,
        default_agent_step_limit: MaxAgentSteps,
    ) -> Result<StartupState, StartupStateError> {
        let paths = self.machine.config_paths()?;
        let profile = self.profile.settings_store(&self.machine);
        block_on(startup_state::load_startup_state_without_credentials(
            &paths,
            profile.as_ref(),
            self.machine.files.clone(),
            self.machine.environment.as_ref(),
            default_model,
            default_agent_step_limit,
        ))
    }

    fn load_catalog_startup_state(
        &self,
        default_model: &str,
        default_agent_step_limit: MaxAgentSteps,
    ) -> Result<StartupState, StartupStateError> {
        let paths = self.machine.config_paths()?;
        let resolver = self.profile.resolver(&self.machine);
        block_on(startup_state::load_catalog_startup_state(
            &paths,
            self.machine.files.clone(),
            self.machine.environment.as_ref(),
            default_model,
            default_agent_step_limit,
            &resolver,
        ))
    }

    fn load_startup_status(
        &self,
        default_model: &str,
        default_agent_step_limit: MaxAgentSteps,
    ) -> Result<StartupStatus, StartupStateError> {
        let paths = self.machine.config_paths()?;
        let profile = self.profile.settings_store(&self.machine);
        let resolver = self.profile.resolver(&self.machine);
        block_on(startup_state::load_startup_status(
            &paths,
            profile.as_ref(),
            self.machine.files.clone(),
            self.machine.environment.as_ref(),
            default_model,
            default_agent_step_limit,
            &resolver,
        ))
    }

    /// The host an ACP session runs over: this binary's native seams, the
    /// profile's home and sign-in ledger, and the search tools sharing
    /// `credential`.
    fn server_host(&self, credential: &ResolvedCredential) -> ServerHost {
        let login_shell = block_on(self.command_shell().command_shell())
            .configured()
            .map(Path::to_path_buf);
        let language = self.acp_language_opener();
        ServerHost {
            clock: self.machine.clock.clone(),
            timer: self.machine.timer.clone(),
            entropy: self.machine.entropy.clone(),
            files: self.machine.files.clone(),
            environment: self.machine.environment.clone(),
            cancel: CancelToken::new(),
            tracer: Arc::new(self.machine.tracer()),
            home: Some(ProfileHome {
                store: self.profile.store.clone(),
                path: self.profile.parent.clone(),
                actual_home: self.profile.actual_home.clone(),
            }),
            search: Arc::new(native_web::NativeGatewaySearchProvider::from_seam(
                Arc::new(credential.clone()),
                NativeHttpTransport::new(),
            )),
            log_options: SessionLogOptions::default(),
            platform: self.host(),
            managed_executions: crate::ask::run::new_managed_executions(
                Some(Arc::new(trogonai_harness_host_native::NativeProcessSpawn::new())),
                Arc::clone(&self.machine.clock),
                Arc::clone(&self.machine.timer),
            ),
            login_shell,
            usage_ledger: Some(Arc::new(trogonai_harness_usage_ledger::local::SignInLedger::new(
                self.profile.store.clone(),
                Arc::clone(&self.machine.clock),
                Arc::clone(&self.machine.timer),
                Arc::clone(&self.machine.entropy),
            ))),
            language,
            contract_checker: crate::contract_checker_selection::available().then(|| {
                std::rc::Rc::new(crate::contract_checker_selection::checker)
                    as trogonai_harness_acp::server::ContractCheckerOpener
            }),
            telemetry: crate::otlp_export_selection::sink(),
        }
    }

    fn acp_launch_config(
        &self,
        options: AcpOptions,
        modifiers: LaunchModifiers,
        credential: &ResolvedCredential,
        model_call: Option<trogonai_harness_agent::model_call_plugin::ModelCallPlugin>,
    ) -> LaunchConfig<NativeHttpTransport> {
        let mut cfg = self
            .launch_config(EntryConfigKind::Full, credential.clone())
            .with_context_limit_overrides(modifiers.context_limit_overrides)
            .with_additional_directories(modifiers.additional_directories)
            .with_saved_directories_suppressed(modifiers.saved_directories_suppressed);
        cfg.provider_override = options.run_modifiers.provider_override.or(modifiers.provider_override);
        cfg.run_settings = modifiers.run_settings.clone();
        cfg.run_settings.overlay(&options.run_modifiers.run_settings);
        cfg.permission_override = options
            .run_modifiers
            .permission_override
            .or(modifiers.permission_override);
        cfg.effort_override = options.run_modifiers.effort_override.or(modifiers.effort_override);
        cfg.fast_override = options.run_modifiers.fast_override.or(modifiers.fast_override);
        if let Some(model) = options
            .model
            .as_deref()
            .or(options.run_modifiers.model_override.as_deref())
            .or(modifiers.model_override.as_deref())
            .and_then(|model| ModelId::new(model).ok())
        {
            cfg = cfg.with_model_override(model);
        }
        if let Some(preference) = options
            .service_tier_override
            .or(options.run_modifiers.service_tier_override)
            .or(modifiers.service_tier_override)
        {
            cfg = cfg.with_service_tier_override(preference);
        }
        if let Some(log_file) = options.log_file {
            cfg = cfg.with_log_file(PathBuf::from(log_file));
        }
        model_call_component::install(cfg, model_call)
    }

    fn run_acp_server(&self, options: AcpOptions, modifiers: LaunchModifiers) -> RunResult {
        let model_call = match model_call_component::select(self.machine.environment.as_ref()) {
            Ok(plugin) => plugin,
            Err(error) => return write_failure(&format!("trogonai-agent: {error}\n")),
        };
        let reader = match self.machine.streams.acp_reader() {
            Ok(reader) => reader,
            Err(error) => return write_failure(&format!("trogonai-agent: {error}\n")),
        };
        // Held until the server returns: it keeps the journal's connection open.
        let journal = match crate::session_journal_selection::select(
            self.machine.environment.as_ref(),
            self.machine.clock.clone(),
        ) {
            Ok(journal) => journal,
            Err(error) => return write_failure(&format!("trogonai-agent: {error}\n")),
        };
        let backend = match self.native_session_backend(journal.as_ref().map(|journal| journal.store())) {
            Ok(backend) => backend,
            Err(error) => return write_failure(&format!("trogonai-agent: {error}\n")),
        };
        let credential = ResolvedCredential::unresolved();
        let cfg = self.acp_launch_config(options, modifiers, &credential, model_call);
        let host = self.server_host(&credential);
        let mut state =
            ServerState::new_with_resolved_credential(cfg, self.machine.streams.acp_writer(), host, credential)
                .with_libtrogonai_capabilities();
        block_on(state.serve_async(Reader::new(reader), backend, Rc::new(AcpPromptHandler)));
        block_on(state.shutdown());
        RunResult::HandledSuccess
    }

    fn run_logout(self: &Rc<Self>, provider: Option<ProviderId>, deps: &RunDeps) -> RunResult {
        provider_auth::run_logout(Rc::clone(self), deps, provider)
    }

    fn run_teams(self: &Rc<Self>, deps: &RunDeps) -> RunResult {
        provider_auth::run_teams(Rc::clone(self), deps)
    }

    fn run_provider(self: &Rc<Self>, target: ProviderId, model: Option<&str>, deps: &RunDeps) -> RunResult {
        provider_auth::run_provider(Rc::clone(self), deps, target, model)
    }

    /// Runs `trogonai-agent login`, optionally for one provider.
    pub fn run_login(self: &Rc<Self>, provider: Option<ProviderId>, deps: &RunDeps) -> RunResult {
        provider_auth::run_login(Rc::clone(self), deps, provider)
    }

    fn execute_workspace_command(
        &self,
        current: &WorkspaceAccess,
        action: &Action,
    ) -> Result<CommandOutcome, CommandFailureError> {
        #[expect(
            clippy::expect_used,
            reason = "the working directory resolved at startup is never an empty workspace root"
        )]
        let paths = self
            .machine
            .config_paths()
            .expect("the working directory resolved at startup is never an empty workspace root");
        let host = StoreHost::new(
            self.machine.clock.clone(),
            self.machine.timer.clone(),
            self.machine.entropy.clone(),
        );
        let mut store = block_on(Store::from_profile(
            self.profile.handle.as_ref(),
            &self.profile.profile,
            OpenMode::Writable,
            host,
        ))
        .map_err(|error| CommandFailureError {
            phase: FailurePhase::Commit,
            error: error.into(),
        })?;
        block_on(WorkspaceDirectories::new(&paths, self.machine.files.clone()).execute(
            self.machine.environment.as_ref(),
            &mut store,
            current,
            action,
        ))
    }

    /// Lints the workspace's instruction and skill files, reading through the
    /// same host file system a run does. Relative paths are taken from the
    /// working directory, the way a shell would.
    fn lint_guidance(&self, paths: &[String]) -> Result<trogonai_harness_guidance::Report, LintGuidanceError> {
        let config = self.machine.config_paths()?;
        // The size check is only true if it uses the limit a run would: the
        // same settings layers `doctor` reads, with no command-line override.
        let profile = self.profile.settings_store(&self.machine);
        let loader = SettingsLoader::new(&config, self.machine.files.clone());
        let environment = self.machine.environment.as_ref();
        let detailed = match profile.as_ref() {
            Some(profile) => block_on(loader.reading_profile(profile).detailed(environment)),
            None => block_on(loader.detailed(environment)),
        }?;
        let options = trogonai_harness_guidance::Options::from_limits(&detailed.settings.resolve_context_limits(&[]));
        let explicit: Vec<std::path::PathBuf> = paths
            .iter()
            .map(|path| self.machine.working_directory.join(path))
            .collect();
        // The directories a run lets linked skills resolve into, from the same
        // settings and environment, so lint checks the skills a run loads.
        let authorities = block_on(trogonai_harness_skills::SymlinkAuthorities::resolve(
            self.machine.files.as_ref(),
            detailed.settings.skill_symlink_authorities.as_ref(),
            environment,
        ));
        Ok(block_on(trogonai_harness_guidance::lint_workspace(
            self.machine.files.as_ref(),
            &NativeDirectoryTree::new(),
            config.workspace_root(),
            &explicit,
            &authorities,
            options,
            trogonai_harness_guidance::GatherLimits::default(),
        ))?)
    }

    fn collect_doctor(
        &self,
        default_model: &str,
        default_agent_step_limit: MaxAgentSteps,
        mcp_config_diagnostic: &ProfileConfigDiagnostic,
    ) -> doctor::Snapshot {
        #[expect(
            clippy::expect_used,
            reason = "the working directory resolved at startup is never an empty workspace root"
        )]
        let paths = self
            .machine
            .config_paths()
            .expect("the working directory resolved at startup is never an empty workspace root");
        let profile = self.profile.settings_store(&self.machine);
        let loader = SettingsLoader::new(&paths, self.machine.files.clone());
        let environment = self.machine.environment.as_ref();
        #[expect(
            clippy::expect_used,
            reason = "the entry loaded these same settings moments earlier and stopped on a failure; only an edit in between can fail here"
        )]
        let detailed = match profile.as_ref() {
            Some(profile) => {
                let loader = loader.reading_profile(profile);
                block_on(loader.detailed(environment)).expect("settings load succeeds for doctor")
            }
            None => block_on(loader.detailed(environment)).expect("settings load succeeds for doctor"),
        };

        let cancel = CancelToken::new();
        let resolver = self.profile.resolver(&self.machine);
        let seams = DoctorSeams {
            environment: self.machine.environment.as_ref(),
            files: self.machine.files.as_ref(),
            cancel: &cancel,
            credentials: &resolver,
            extra_tls_roots: crate::tls_roots_selection::report(),
        };

        let store_host = StoreHost::new(
            self.machine.clock.clone(),
            self.machine.timer.clone(),
            self.machine.entropy.clone(),
        );
        let migration_settings = Arc::new(WorkspaceMigrationSettings::new(
            self.profile.store.clone(),
            self.profile.parent.clone(),
            self.machine.files.clone(),
            store_host,
        ));
        let sessions_dir = self.profile.profile.sessions_dir();
        let sessions_root = block_on(SessionsRoot::from_profile(
            self.profile.handle.as_ref(),
            &self.profile.profile,
            SessionOpenMode::Writable,
        ))
        .unwrap_or_else(|_| SessionsRoot::absent(sessions_dir));
        #[expect(
            clippy::expect_used,
            reason = "the working directory resolved at startup is an absolute path"
        )]
        let workspace_root = SessionWorkspaceRoot::new(&self.machine.working_directory.to_string_lossy())
            .expect("the working directory resolved at startup is an absolute path");
        let store = trogonai_harness_session::store::SessionStore::new(
            sessions_root.clone(),
            workspace_root,
            migration_settings,
        );

        let tracer = Arc::new(self.machine.tracer());
        let session_host = SessionHost {
            clock: &self.machine.clock,
            timer: self.machine.timer.as_ref(),
            entropy: self.machine.entropy.as_ref(),
            cancel: &cancel,
            tracer: &tracer,
        };
        let inspection = Inspection {
            options: DoctorInspectionOptions::default(),
            host: &session_host,
        };
        let sessions = SessionDiagnostics {
            store: &store,
            inspection: &inspection,
            cleanup_root: &sessions_root,
        };

        block_on(doctor::collect(
            &self.machine.working_directory,
            &paths,
            &detailed,
            default_model,
            default_agent_step_limit,
            mcp_config_diagnostic,
            &seams,
            &sessions,
        ))
    }

    /// The host `trogonai-agent usage` reads provider usage through.
    pub fn usage_host(&self, _home: &str) -> trogonai_harness_usage::dashboard::Host {
        usage_host(&self.machine, Some(self.profile.store.clone()))
    }

    fn run_upgrade(&self, channel: Channel) -> UpgradeRunResult {
        let build = Build::current();
        let http = NativeHttpTransport::new();
        let executable = NativeRunningExecutable::new();
        let host = UpgradeHost {
            http: &http,
            files: self.machine.files.as_ref(),
            processes: self.machine.process.as_ref(),
            entropy: self.machine.entropy.as_ref(),
            environment: self.machine.environment.as_ref(),
            executable: &executable,
            timer: self.machine.timer.as_ref(),
        };
        let current = CurrentBuild::new(build.channel, &build.version, &build.revision);
        block_on(trogonai_harness_upgrade::run(&host, &current, channel, None))
    }

    fn run_replay(&self, args: &[String]) -> Result<u8, crate::replay::ReplayError> {
        block_on(crate::replay::run(
            args,
            self.machine.files.as_ref(),
            &self.machine.tracer(),
        ))
    }

    /// A read-only [`trogonai_harness_session::store::SessionStore`] rooted at `workspace_root`.
    ///
    /// Same composition [`Self::collect_doctor`] uses for its own session
    /// store, except rooted at whatever workspace the run surface resolved
    /// rather than always the process's own working directory: a background,
    /// session or sessions-page lookup is asked of the workspace the caller
    /// named, which a test fixture can set to anything.
    fn workspace_session_store(
        &self,
        workspace_root: &std::path::Path,
    ) -> trogonai_harness_session::store::SessionStore {
        let store_host = StoreHost::new(
            self.machine.clock.clone(),
            self.machine.timer.clone(),
            self.machine.entropy.clone(),
        );
        let migration_settings = Arc::new(WorkspaceMigrationSettings::new(
            self.profile.store.clone(),
            self.profile.parent.clone(),
            self.machine.files.clone(),
            store_host,
        ));
        let sessions_dir = self.profile.profile.sessions_dir();
        let sessions_root = block_on(SessionsRoot::from_profile(
            self.profile.handle.as_ref(),
            &self.profile.profile,
            SessionOpenMode::Writable,
        ))
        .unwrap_or_else(|_| SessionsRoot::absent(sessions_dir));
        #[expect(
            clippy::expect_used,
            reason = "the run surface hands over a workspace root it already resolved to an absolute path"
        )]
        let session_workspace_root = SessionWorkspaceRoot::new(&workspace_root.to_string_lossy())
            .expect("the workspace root the run surface resolved is an absolute path");
        trogonai_harness_session::store::SessionStore::new(sessions_root, session_workspace_root, migration_settings)
    }

    /// The same store [`Self::workspace_session_store`] composes, plus the
    /// writable sessions root's own [`PrivateStore`] a recovery's
    /// [`SessionImageRepair`] needs. Unlike [`Self::workspace_session_store`],
    /// a sessions root this run cannot write is reported rather than swapped
    /// for an absent one: a recovery or migration that cannot write has
    /// nothing to do.
    fn writable_workspace_session(
        &self,
        workspace_root: &std::path::Path,
    ) -> Result<(trogonai_harness_session::store::SessionStore, PrivateStore), SessionOpenError> {
        let store_host = StoreHost::new(
            self.machine.clock.clone(),
            self.machine.timer.clone(),
            self.machine.entropy.clone(),
        );
        let migration_settings = Arc::new(WorkspaceMigrationSettings::new(
            self.profile.store.clone(),
            self.profile.parent.clone(),
            self.machine.files.clone(),
            store_host,
        ));
        let sessions_root = block_on(SessionsRoot::from_profile(
            self.profile.handle.as_ref(),
            &self.profile.profile,
            SessionOpenMode::Writable,
        ))?;
        let sessions = sessions_root.require_writable()?.clone();
        #[expect(
            clippy::expect_used,
            reason = "the run surface hands over a workspace root it already resolved to an absolute path"
        )]
        let session_workspace_root = SessionWorkspaceRoot::new(&workspace_root.to_string_lossy())
            .expect("the workspace root the run surface resolved is an absolute path");
        let store = trogonai_harness_session::store::SessionStore::new(
            sessions_root,
            session_workspace_root,
            migration_settings,
        );
        Ok((store, sessions))
    }

    /// A [`SessionHost`] borrowing `cancel` and `tracer`, composed the same
    /// way [`Self::collect_doctor`]'s own does.
    fn session_host<'call>(&'call self, cancel: &'call CancelToken, tracer: &'call Arc<Tracer>) -> SessionHost<'call> {
        SessionHost {
            clock: &self.machine.clock,
            timer: self.machine.timer.as_ref(),
            entropy: self.machine.entropy.as_ref(),
            cancel,
            tracer,
        }
    }

    fn load_latest_session_summary(
        &self,
        workspace_root: &std::path::Path,
    ) -> Result<SessionSummary, NoLatestSessionError> {
        let store = self.workspace_session_store(workspace_root);
        let cancel = CancelToken::new();
        let tracer = Arc::new(self.machine.tracer());
        let host = self.session_host(&cancel, &tracer);
        block_on(support::load_latest_workspace_session_summary(&store, &host))
    }

    fn load_session_detail(
        &self,
        workspace_root: &std::path::Path,
        id: &str,
    ) -> Result<StoredSession, support::SessionDetailLookupError> {
        let session_id = SessionId::new(id)?;
        let store = self.workspace_session_store(workspace_root);
        let cancel = CancelToken::new();
        let tracer = Arc::new(self.machine.tracer());
        let host = self.session_host(&cancel, &tracer);
        let detail = block_on(store.load_read_only_detail(&session_id, &ResumeOptions::default(), &host))?;
        let DurableSessionState {
            id,
            workspace_root,
            created_at,
            updated_at,
            conversation_language,
            history,
            ..
        } = detail.state;
        Ok(StoredSession {
            id,
            workspace_root: Some(workspace_root),
            created_at,
            updated_at,
            conversation_language,
            history: history.into_turns(),
            token_usage: SessionTokenUsage::default(),
        })
    }

    fn recover_session(
        &self,
        workspace_root: &std::path::Path,
        id: &str,
    ) -> Result<SessionRecoveryResult, SessionRecoveryFailure> {
        let session_id = SessionId::new(id).map_err(|error| SessionRecoveryFailure {
            name: "InvalidSessionId",
            message: error.to_string(),
        })?;
        let (store, sessions) =
            self.writable_workspace_session(workspace_root)
                .map_err(|error| SessionRecoveryFailure {
                    name: "SessionOpenFailed",
                    message: error.to_string(),
                })?;
        let cancel = CancelToken::new();
        let tracer = Arc::new(self.machine.tracer());
        let host = self.session_host(&cancel, &tracer);
        let repair = SessionImageRepair::new(sessions, ImageReader::new(self.machine.files.clone()));
        let snapshots = EntryRecoveredSnapshots { repair: &repair };
        let replay = EntryRecoveredReplay;
        let support_seams = RecoverySupport {
            snapshots: &snapshots,
            replay: &replay,
        };
        let wait = HeldCommitWait {
            within: HELD_COMMIT_WAIT,
            clock: self.machine.clock.clone(),
            timer: self.machine.timer.clone(),
            cancel: cancel.clone(),
        };
        block_on(store.recover_session_copy(&session_id, &SessionLogOptions::default(), &support_seams, &wait, &host))
            .map_err(|error| SessionRecoveryFailure {
                name: session_recovery_failure_name(&error),
                message: error.to_string(),
            })
    }

    fn migrate_session(
        &self,
        workspace_root: &std::path::Path,
        id: &str,
        allow_large: bool,
    ) -> Result<SessionMigrationResult, WritableResumeError> {
        let session_id = SessionId::new(id).map_err(|_| WritableResumeError::Open(SessionOpenError::NotFound))?;
        let (store, _sessions) = self
            .writable_workspace_session(workspace_root)
            .map_err(WritableResumeError::Open)?;
        let cancel = CancelToken::new();
        let tracer = Arc::new(self.machine.tracer());
        let host = self.session_host(&cancel, &tracer);
        let wait = HeldCommitWait {
            within: HELD_COMMIT_WAIT,
            clock: self.machine.clock.clone(),
            timer: self.machine.timer.clone(),
            cancel: cancel.clone(),
        };
        let options = MigrationOptions {
            allow_large,
            ..MigrationOptions::default()
        };
        block_on(store.migrate_legacy_storage_only(&session_id, &options, &wait, &host))
    }

    fn list_sessions_page(
        &self,
        workspace_root: &std::path::Path,
        scope: SessionListScope,
        continuation: Option<ResumableSessionContinuation>,
        limit: usize,
    ) -> Result<SessionListPage, InvalidSessionListLimitError> {
        let store = self.workspace_session_store(workspace_root);
        let cancel = CancelToken::new();
        let tracer = Arc::new(self.machine.tracer());
        let host = self.session_host(&cancel, &tracer);
        block_on(list_resumable_sessions_page(&store, scope, continuation, limit, &host))
    }

    /// The production `RunDeps`.
    pub(crate) fn run_deps(self: &Rc<Self>) -> RunDeps {
        let environment = self.machine.environment.clone();
        RunDeps {
            process: self.machine.process.clone(),
            write_stdout: Rc::new(write_real_stdout),
            write_stderr: Rc::new(write_real_stderr),
            load_startup_state: {
                let deps = self.clone();
                Rc::new(move |model, steps| deps.load_startup_state(model, steps))
            },
            load_catalog_startup_state: {
                let deps = self.clone();
                Rc::new(move |model, steps| deps.load_catalog_startup_state(model, steps))
            },
            load_startup_state_without_credentials: {
                let deps = self.clone();
                Rc::new(move |model, steps| deps.load_startup_state_without_credentials(model, steps))
            },
            load_startup_status: {
                let deps = self.clone();
                Rc::new(move |model, steps| deps.load_startup_status(model, steps))
            },
            getenv: Rc::new(move |name| environment.var(name)),
            read_masked_key: Rc::new(read_masked_key),
            setup_terminal_available: Rc::new(setup_terminal_available_default),
            run_login: {
                let entry = self.clone();
                let process = self.machine.process.clone();
                Rc::new(move |provider| {
                    let deps = provider_auth::activation_run_deps(process.clone());
                    entry.run_login(provider, &deps)
                })
            },
            run_logout: {
                let entry = self.clone();
                let process = self.machine.process.clone();
                Rc::new(move |provider| {
                    let deps = provider_auth::activation_run_deps(process.clone());
                    entry.run_logout(provider, &deps)
                })
            },
            run_teams: {
                let entry = self.clone();
                let process = self.machine.process.clone();
                Rc::new(move || {
                    let deps = provider_auth::activation_run_deps(process.clone());
                    entry.run_teams(&deps)
                })
            },
            run_provider: {
                let entry = self.clone();
                let process = self.machine.process.clone();
                Rc::new(move |target, model| {
                    let deps = provider_auth::activation_run_deps(process.clone());
                    entry.run_provider(target, model.as_deref(), &deps)
                })
            },
            run_acp_server: {
                let deps = self.clone();
                Rc::new(move |options, modifiers| deps.run_acp_server(options, modifiers))
            },
            execute_workspace_command: {
                let deps = self.clone();
                Rc::new(move |current, action| deps.execute_workspace_command(current, action))
            },
            collect_doctor: {
                let deps = self.clone();
                Rc::new(move |default_model, default_agent_step_limit, mcp_config_diagnostic| {
                    deps.collect_doctor(default_model, default_agent_step_limit, mcp_config_diagnostic)
                })
            },
            lint_guidance: {
                let deps = self.clone();
                Rc::new(move |paths| deps.lint_guidance(paths))
            },
            usage_host: {
                let deps = self.clone();
                Rc::new(move |home| deps.usage_host(home))
            },
            set_user_preferences: Rc::new(|_channel| Ok(())),
            run_upgrade: {
                let deps = self.clone();
                Rc::new(move |channel| deps.run_upgrade(channel))
            },
            run_replay: {
                let deps = self.clone();
                Rc::new(move |args| deps.run_replay(args))
            },
            realpath_cwd: Rc::new(std::env::current_dir),
            load_latest_session_summary: {
                let deps = self.clone();
                Rc::new(move |workspace_root| deps.load_latest_session_summary(workspace_root))
            },
            load_session_detail: {
                let deps = self.clone();
                Rc::new(move |workspace_root, id| deps.load_session_detail(workspace_root, id))
            },
            recover_session: {
                let deps = self.clone();
                Rc::new(move |workspace_root, id| deps.recover_session(workspace_root, id))
            },
            migrate_session: {
                let deps = self.clone();
                Rc::new(move |workspace_root, id, allow_large| deps.migrate_session(workspace_root, id, allow_large))
            },
            list_sessions_page: {
                let deps = self.clone();
                Rc::new(move |workspace_root, scope, continuation, limit| {
                    deps.list_sessions_page(workspace_root, scope, continuation, limit)
                })
            },
            run_ask: {
                let deps = self.clone();
                Rc::new(move |args, cfg, context_registry, tool_registry| {
                    let model_call = model_call_component::select(deps.machine.environment.as_ref())
                        .map_err(io::Error::other)?
                        .map(|plugin| plugin.hook(None));
                    crate::ask::run::run(
                        args,
                        cfg,
                        context_registry,
                        tool_registry,
                        Some(crate::ask::subagent_provider::AskSubagentProvider::new()),
                        model_call,
                    )
                })
            },
        }
    }
}

impl EntryDeps {
    /// The native `SessionBackend`: [`WorkspaceMigrationSettings`] over the
    /// profile's own home store, [`SessionImageRepair`] over its sessions
    /// directory, and the MCP seams a session's server connections need,
    /// composed the way [`native_sessions::backend`]'s own test fixture
    /// composes them but over production implementors throughout.
    ///
    /// [`native_sessions::backend`]: trogonai_harness_acp::native_sessions
    fn native_session_backend(
        &self,
        journal: Option<Arc<dyn trogonai_harness_host::journal::JournalStore>>,
    ) -> Result<Rc<dyn SessionBackend<NativeHttpTransport>>, SessionOpenError> {
        let host = StoreHost::new(
            self.machine.clock.clone(),
            self.machine.timer.clone(),
            self.machine.entropy.clone(),
        );
        let settings = Arc::new(WorkspaceMigrationSettings::new(
            self.profile.store.clone(),
            self.profile.parent.clone(),
            self.machine.files.clone(),
            host,
        ));
        let sessions_root = block_on(SessionsRoot::from_profile(
            self.profile.handle.as_ref(),
            &self.profile.profile,
            SessionOpenMode::Writable,
        ))?;
        let sessions = sessions_root.require_writable()?.clone();
        let images = Box::new(SessionImageRepair::new(
            sessions,
            ImageReader::new(self.machine.files.clone()),
        ));
        let mcp = McpSeams {
            attach: Box::new(NativeProcessAttach::new()),
            http: Arc::new(NativeHttpTransport::new()),
            session: Rc::new(McpSessionSeams {
                authorizer: Authorizer::new(
                    Arc::new(NativeHttpTransport::new()),
                    self.machine.clock.clone(),
                    self.machine.timer.clone(),
                    self.machine.entropy.clone(),
                )
                .with_workload_grant_source(Arc::new(CommandGrantSource::new(self.machine.process.clone()))),
                credentials: CredentialStore::new(
                    self.profile.store.clone(),
                    self.profile.secrets.clone(),
                    self.machine.clock.clone(),
                    self.machine.timer.clone(),
                ),
                credential_budget: MCP_CREDENTIAL_BUDGET,
                limits: ToolCatalogLimits::default(),
                app_version: Build::current().version,
            }),
            reserved: Box::new(NoReservedToolNames),
            diagnostic: Box::new(BareProtocolDiagnostic),
        };
        let backend = NativeSessionBackend::new(settings, images, mcp);
        Ok(Rc::new(match journal {
            Some(store) => backend.with_journal(store),
            None => backend,
        }))
    }
}

fn write_failure(message: &str) -> RunResult {
    let _ = write_real_stderr(message);
    RunResult::HandledFailure
}

/// Watches the native terminal for the Enter that asks to open the browser.
struct NativeBrowserRequest;

#[async_trait]
impl BrowserRequest for NativeBrowserRequest {
    async fn asked_within(&self, slice: Duration) -> bool {
        browser_requested_within(&NativeTerminalInput::new(), slice)
    }
}

fn browser_requested_within(input: &dyn TerminalInput, slice: Duration) -> bool {
    let Ok(poll) = input.poll_input(PollTimeout::Until(slice)) else {
        return false;
    };
    if !poll.is_readable() {
        return false;
    }
    let mut bytes = [0u8; 256];
    loop {
        let Ok(read) = input.read(&mut bytes) else {
            return false;
        };
        if read == 0 || bytes[..read].contains(&b'\n') {
            return true;
        }
    }
}

fn read_masked_key(write: WriteFn) -> io::Result<String> {
    let mut write_mask = |text: &str| write(text);
    let bytes = read_masked_key_default(&mut write_mask).map_err(masked_key_io_error)?;
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn masked_key_io_error(error: MaskedKeyError) -> io::Error {
    let kind = match error {
        MaskedKeyError::NotATerminal => io::ErrorKind::Unsupported,
        MaskedKeyError::Cancelled => io::ErrorKind::Interrupted,
        MaskedKeyError::TooLong => io::ErrorKind::InvalidInput,
        MaskedKeyError::Io => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

/// A web search provider for a host that has none. Mirrors the one the
/// wasm entry composes.
#[derive(Debug, Clone, Default)]
pub struct UnavailableSearchProvider {
    policy: WebSearchPolicy,
}

#[async_trait]
impl SearchProvider for UnavailableSearchProvider {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::ProviderUnavailable)
    }
}

pub(crate) fn parse_column_count(raw: &str) -> Option<NonZeroUsize> {
    let trimmed = raw.trim_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<usize>().ok().and_then(NonZeroUsize::new)
}

pub(crate) fn top_level_help_columns(environment: &dyn Environment) -> Option<NonZeroUsize> {
    let terminal = rustix::termios::tcgetwinsize(io::stdout())
        .ok()
        .and_then(|size| NonZeroUsize::new(usize::from(size.ws_col)));
    if terminal.is_some() {
        return terminal;
    }
    environment
        .var(COLUMNS_VARIABLE)
        .and_then(|raw| parse_column_count(&raw))
}

pub(crate) const fn top_level_help_style_for_values(
    is_terminal: bool,
    no_color: bool,
    dumb_terminal: bool,
) -> HelpStyle {
    if is_terminal && !no_color && !dumb_terminal {
        HelpStyle::Ansi
    } else {
        HelpStyle::Plain
    }
}

fn top_level_help_style(environment: &dyn Environment) -> HelpStyle {
    top_level_help_style_for_values(
        rustix::termios::isatty(io::stdout()),
        environment
            .var(NO_COLOR_VARIABLE)
            .is_some_and(|value| !value.is_empty()),
        environment.var(TERM_VARIABLE).is_some_and(|term| term == DUMB_TERMINAL),
    )
}

/// The overview this process shows: a binary without the interactive terminal
/// UI describes only what it can run. Parsing uses [`TOP_LEVEL_REGISTRY`]
/// either way.
fn help_registry() -> trogonai_harness_commands::TopLevelRegistry {
    if interactive_available() {
        TOP_LEVEL_REGISTRY
    } else {
        trogonai_harness_commands::HEADLESS_TOP_LEVEL_REGISTRY
    }
}

fn render_top_level_help(environment: &dyn Environment, version: &str) -> String {
    render_top_level_help_with_style(
        help_registry(),
        top_level_help_columns(environment),
        version,
        top_level_help_style(environment),
    )
}

fn write_top_level_help_fast(environment: &dyn Environment) -> io::Result<()> {
    write_real_stdout(&render_top_level_help(environment, &Build::current().version))
}

pub(crate) fn is_top_level_help(args: &[String]) -> bool {
    args.first()
        .is_some_and(|first| TOP_LEVEL_REGISTRY.matches(first, TopLevelKind::Help))
}

pub(crate) fn should_run_benchmark_no_arg(raw_args: &[String], environment: &dyn Environment) -> bool {
    raw_args.len() <= 1 && environment.var(BENCH_VARIABLE).is_some()
}

fn benchmark_no_arg_exit_code() -> u8 {
    match parse(TOP_LEVEL_REGISTRY, &[]) {
        Command::Interactive => 0,
        _ => 1,
    }
}

fn cli_args_from_raw(raw_args: &[String]) -> &[String] {
    raw_args.get(1..).unwrap_or_default()
}

/// Removes the Rust CLI's explicit interactive-session selector.
fn explicit_tui_args(cli_args: &[String]) -> &[String] {
    match cli_args.first() {
        Some(command) if command == "tui" => &cli_args[1..],
        Some(_) | None => cli_args,
    }
}

/// Why `runIfRequested` could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    /// `error.UnknownCliCommand`: the surface has already said so.
    UnknownCliCommand,
    /// `error.RetiredSandboxValue`: use the stable sandbox migration message.
    RetiredSandbox,
    /// `error.UnsupportedSandboxValue`: use the stable host-support message.
    UnsupportedSandbox,
    /// Any other failure, with what `tryWriteErrorMessage` prints.
    Failed(String),
}

/// `cli_surface.runIfRequested` as the entry calls it.
pub(crate) type RunIfRequestedFn<'run> =
    &'run dyn for<'cfg> Fn(&[String], &Config<'cfg, NativeHttpTransport>, &RunDeps) -> Result<RunResult, DispatchError>;

/// What `runBeforeInteractive` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum BeforeInteractiveResult {
    /// CLI dispatch yielded an interactive launch.
    Interactive(InteractiveLaunch),
    /// CLI dispatch completed without requesting process termination.
    Returned,
    /// CLI dispatch requested this process exit code.
    Exit(u8),
}

/// What an app-entry operation asks the process to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Control returned to the caller without requesting process exit.
    Returned,
    /// The caller should terminate the process with this status code.
    Exit(u8),
}

pub(crate) fn before_interactive_result(run_result: RunResult, bench: bool) -> BeforeInteractiveResult {
    match run_result {
        RunResult::Interactive(launch) => {
            if bench {
                BeforeInteractiveResult::Returned
            } else {
                BeforeInteractiveResult::Interactive(launch)
            }
        }
        RunResult::HandledSuccess => BeforeInteractiveResult::Returned,
        RunResult::HandledFailure => BeforeInteractiveResult::Exit(1),
        RunResult::HandledExit(0) => BeforeInteractiveResult::Returned,
        RunResult::HandledExit(code) => BeforeInteractiveResult::Exit(code),
    }
}

fn run_before_interactive(
    deps: &Rc<EntryDeps>,
    args: &[String],
    kind: EntryConfigKind,
    run_if_requested: RunIfRequestedFn<'_>,
) -> BeforeInteractiveResult {
    if record_requested(args).is_err() {
        let _ = write_real_stderr(RECORD_MODIFIER_USAGE);
        return BeforeInteractiveResult::Exit(1);
    }
    let resolver = deps.profile.resolver(&deps.machine);
    let cfg = match deps.config(kind, &resolver) {
        Ok(cfg) => cfg,
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: settings: {error}\n"));
            return BeforeInteractiveResult::Exit(1);
        }
    };
    let run_deps = deps.run_deps();
    match run_if_requested(args, &cfg, &run_deps) {
        Ok(run_result) => {
            let bench = deps.machine.environment.var(BENCH_VARIABLE).is_some();
            before_interactive_result(run_result, bench)
        }
        Err(DispatchError::UnknownCliCommand) => BeforeInteractiveResult::Exit(1),
        Err(error) => {
            try_write_error_message(&run_deps.write_stderr, &error);
            BeforeInteractiveResult::Exit(1)
        }
    }
}

/// Best-effort counterpart of `tryWriteErrorMessage`.
fn try_write_error_message(write: &WriteFn, error: &DispatchError) {
    let detail = match error {
        DispatchError::RetiredSandbox => {
            "sandbox values `vercel` and `just-bash` are not supported as public sandbox modes in this build. Choose `os` or `none`."
        }
        DispatchError::UnsupportedSandbox => {
            "operating system sandbox is not available on this host because Trogonai has no OS sandbox implementation here. Choose `none` to run commands without sandbox isolation."
        }
        DispatchError::Failed(message) => message,
        DispatchError::UnknownCliCommand => {
            unreachable!("unknown commands are handled before error reporting")
        }
    };
    let _ = write("trogonai-agent: ");
    let _ = write(detail);
    let _ = write("\n");
}

pub(crate) fn run(raw_args: &[String], run_if_requested: RunIfRequestedFn<'_>) -> u8 {
    run_with_interactive(raw_args, run_if_requested, &|_, _| {
        let _ = write_real_stderr(INTERACTIVE_UNAVAILABLE_MESSAGE);
        1
    })
}

fn run_with_interactive(
    raw_args: &[String],
    run_if_requested: RunIfRequestedFn<'_>,
    run_interactive: &dyn Fn(InteractiveLaunch, &Machine) -> u8,
) -> u8 {
    let machine = match Machine::open() {
        Ok(machine) => machine,
        Err(error) => return write_entry_error(&error),
    };
    let cli_args = explicit_tui_args(cli_args_from_raw(raw_args));
    let write_stdout: crate::surface::parse::WriteFn = Rc::new(write_real_stdout);
    let write_stderr: crate::surface::parse::WriteFn = Rc::new(write_real_stderr);
    let local_result = match parse(TOP_LEVEL_REGISTRY, cli_args) {
        Command::Config(rest) => {
            let handler = native_config::handler(&machine);
            Some(crate::surface::config::dispatch(
                &rest,
                Some(&handler),
                &write_stdout,
                &write_stderr,
            ))
        }
        #[cfg(unix)]
        Command::ChildOutput(rest) => return native_child_output::dispatch(&rest),
        #[cfg(not(unix))]
        Command::ChildOutput(_) => {
            let _ = write_real_stderr("trogonai-agent child-output: native operator host unavailable\n");
            return 1;
        }
        Command::Completion(rest) => Some(crate::surface::completion::dispatch(
            &rest,
            TOP_LEVEL_REGISTRY,
            &write_stdout,
            &write_stderr,
        )),
        _ => None,
    };
    if let Some(result) = local_result {
        return match result {
            RunResult::HandledSuccess => 0,
            RunResult::HandledFailure => 1,
            RunResult::HandledExit(code) => code,
            RunResult::Interactive(_) => unreachable!("local configuration never starts a session"),
        };
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "startup refuses a non-Unicode value of this variable by name; the injected `Environment` reports such a value only as unset, so the process environment is probed directly and the read is not rerouted"
        )
    )]
    if matches!(
        std::env::var("TROGONAI_AGENT_EXECUTION_BACKEND"),
        Err(std::env::VarError::NotUnicode(_))
    ) {
        let _ = write_real_stderr("trogonai-agent: TROGONAI_AGENT_EXECUTION_BACKEND must be direct or docker\n");
        return 1;
    }
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "startup refuses a non-Unicode value of this variable by name; the injected `Environment` reports such a value only as unset, so the process environment is probed directly and the read is not rerouted"
        )
    )]
    if matches!(
        std::env::var("TROGONAI_AGENT_EGRESS_POLICY"),
        Err(std::env::VarError::NotUnicode(_))
    ) {
        let _ = write_real_stderr("trogonai-agent: TROGONAI_AGENT_EGRESS_POLICY must be valid UTF-8\n");
        return 1;
    }
    if let Err(error) = crate::definitions_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::script_sandbox_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    // Before any transport or pool is built: a pool fixes its trust when it is
    // created.
    if let Err(error) = crate::tls_roots_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::lsp_component_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::contract_approver_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::contract_checker_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::hook_component_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) = crate::tool_component_selection::select(machine.environment.as_ref()) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    if let Err(error) =
        crate::otlp_export_selection::select(machine.environment.as_ref(), machine.entropy.as_ref(), || {
            Arc::new(machine.tracer())
        })
    {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    let execution_selection = match crate::execution_backend::Selection::read(machine.environment.as_ref()) {
        Ok(selection) => selection,
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    };
    if let Err(error) = crate::execution_backend::admit_surface(execution_selection, cli_args) {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    let pre_profile = pre_profile_action(raw_args, cli_args, machine.environment.as_ref());
    if machine.environment.var(TERM_VARIABLE).as_deref() == Some(DUMB_TERMINAL)
        && matches!(
            parse_interactive_launch(cli_args, TOP_LEVEL_REGISTRY),
            Ok(InteractiveLaunchParseResult::Interactive(_))
        )
        && pre_profile != PreProfileAction::WriteHelp
    {
        let _ = write_real_stderr(
            "trogonai-agent: TERM=dumb does not support interactive sessions; use trogonai-agent ask or a capable terminal.\n",
        );
        return 2;
    }
    if pre_profile == PreProfileAction::ReturnBenchmark {
        return benchmark_no_arg_exit_code();
    }
    if pre_profile == PreProfileAction::WriteHelp {
        let _ = write_top_level_help_fast(machine.environment.as_ref());
        return 0;
    }
    if let Err(error) = (|| -> Result<(), String> {
        if let Some(profile) =
            trogonai_harness_host::selected_profile(machine.environment.as_ref()).map_err(|error| error.to_string())?
        {
            let actual_home = profile_home(machine.environment.as_ref());
            trogonai_harness_host_native::open_profile_parent(
                &profile,
                actual_home.as_ref().map(|home| home.as_path()),
                false,
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    })() {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    match native_profile::absent_mcp_read(&machine, cli_args) {
        Ok(Some(output)) => {
            let _ = write_real_stdout(&output.stdout);
            let _ = write_real_stderr(&output.stderr);
            return 0;
        }
        Ok(None) => {}
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    }
    if is_foreground_session_invocation(cli_args) {
        return run_foreground_session(cli_args, &machine);
    }
    if execution_selection == crate::execution_backend::Selection::Direct {
        let _ = trogonai_harness_tools::shell::install_native_shell_snapshots(
            profile_home(machine.environment.as_ref()).map(HomeDirectory::into_path_buf),
            machine.environment.var("ZDOTDIR").map(PathBuf::from),
            TargetOs::current(),
            Arc::new(machine.tracer()),
        );
    }
    match pre_profile {
        PreProfileAction::RejectRecord => {
            let _ = write_real_stderr(RECORD_MODIFIER_USAGE);
            return 1;
        }
        PreProfileAction::WriteHelp => {
            let _ = write_top_level_help_fast(machine.environment.as_ref());
            return 0;
        }
        PreProfileAction::RejectInteractive => {
            return match parse_interactive_launch(cli_args, TOP_LEVEL_REGISTRY) {
                Ok(InteractiveLaunchParseResult::Interactive(launch)) => run_interactive(launch, &machine),
                Ok(InteractiveLaunchParseResult::NonInteractive(_)) | Err(_) => 1,
            };
        }
        PreProfileAction::ReturnBenchmark => {
            unreachable!("benchmark mode returned before foreground-session dispatch")
        }
        PreProfileAction::Continue => {}
    }
    let deps = match EntryDeps::open(machine) {
        Ok(deps) => Rc::new(deps),
        Err(error) => return write_entry_error(&error),
    };
    let kind = EntryConfigKind::for_args(cli_args);
    match run_before_interactive(&deps, cli_args, kind, run_if_requested) {
        BeforeInteractiveResult::Interactive(launch) => run_interactive(launch, &deps.machine),
        BeforeInteractiveResult::Returned => 0,
        BeforeInteractiveResult::Exit(code) => code,
    }
}

/// Runs this process as a foreground-session supervisor and never returns.
///
/// Only [`trogonai_harness_tooling::foreground_session::BootstrapError`] returns normally, because every other outcome ends
/// the process through [`trogonai_harness_host::ForegroundSupervisor::end`] before this
/// function can.
fn run_foreground_session(cli_args: &[String], machine: &Machine) -> u8 {
    let supervisor = NativeForegroundSupervisor::new();
    if let Err(error) = supervisor.bind_lifetime_to_parent() {
        let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
        return 1;
    }
    let lineage = NativeProcessLineage::new();
    let tracer = machine.tracer();
    let seams = SupervisorSeams {
        host: &supervisor,
        lineage: &lineage,
        clock: machine.clock.as_ref(),
        timer: machine.timer.as_ref(),
        tracer: &tracer,
        target_os: TargetOs::current(),
    };
    match block_on(run_foreground_session_bootstrap(cli_args, None, seams)) {
        Ok(exit) => supervisor.end(exit),
        Err(error) => {
            let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
            return 1;
        }
    }
    unreachable!("a supervisor always ends the process itself")
}

impl Machine {
    /// The host an interactive session runs against on this machine.
    pub fn interactive_host(&self) -> Host {
        let host = Host::builder(
            Capabilities::current(),
            self.clock.clone(),
            self.files.clone(),
            Arc::new(NativeHttpTransport::new()),
            Arc::new(trogonai_harness_host::NoSecretStore),
            Arc::new(self.url_opener()),
        )
        .with_process(self.process.clone())
        .with_directories(Arc::new(NativeDirectoryTree::new()))
        .with_optional_script_sandbox(crate::script_sandbox_selection::selected())
        .build();
        match trogonai_harness_host::selected_profile(self.environment.as_ref())
            .ok()
            .flatten()
        {
            Some(profile) => host.with_profile(profile),
            None => host,
        }
    }
}

/// Runs one interactive session: the launch the command line asked for, on
/// this machine, returning the process exit code.
pub type InteractiveRunner = dyn Fn(InteractiveLaunch, &Machine) -> u8;

/// Whether this process can run the interactive application.
pub(crate) fn interactive_available() -> bool {
    INTERACTIVE_AVAILABLE.get().copied().unwrap_or(false)
}

/// The Rust process entry has already converted `argv` into owned strings;
/// every special terminal/session branch and ordinary CLI branch still runs
/// before interactive construction in the same order.
///
/// Without `interactive` every command but the interactive one runs, and
/// asking for the interactive mode names the binary that has it.
pub fn main_c(raw_args: &[String], interactive: Option<&InteractiveRunner>) -> u8 {
    match interactive {
        Some(interactive) => run_with_interactive(raw_args, &run_if_requested, interactive),
        None => run(raw_args, &run_if_requested),
    }
}

/// The `trogonai-agent` binary's entry point: every command but the
/// interactive application.
pub fn main(raw_args: &[String]) -> u8 {
    main_with(raw_args, None)
}

/// A binary's entry point, with the interactive application when the binary
/// carries one.
///
/// A binary that runs the interactive application changes the terminal's
/// modes, so it installs its own restore-on-panic before calling this.
pub fn main_with(raw_args: &[String], interactive: Option<&InteractiveRunner>) -> u8 {
    let _ = INTERACTIVE_AVAILABLE.set(interactive.is_some());
    if let Err(error) = crate::http_capture::initialize_capture() {
        let _ = crate::surface::run::write_real_stderr(&format!(
            "trogonai-agent: cannot initialize HTTP capture: {error}\n"
        ));
        return 1;
    }
    let exit = main_c(raw_args, interactive);
    // Both binaries end here, so the last telemetry is sent here: bounded, so
    // an unreachable collector delays exit by at most the flush window.
    crate::otlp_export_selection::shutdown();
    if let Err(error) = crate::http_capture::flush_capture() {
        let _ =
            crate::surface::run::write_real_stderr(&format!("trogonai-agent: HTTP capture is incomplete: {error}\n"));
    }
    exit
}

#[cfg(test)]
pub(crate) fn load_native_mcp_runtime(
    files: Arc<dyn FileSystem>,
    path: PathBuf,
    capabilities: ElicitationCapabilities,
) -> Result<Option<trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime>, LoadMcpRuntimeError> {
    let configs = std::thread::spawn(move || block_on(load_config_from_path(files.as_ref(), &path)))
        .join()
        .map_err(|_| LoadMcpRuntimeError {
            message: "MCP configuration loader panicked".to_owned(),
        })?
        .map_err(|error| LoadMcpRuntimeError {
            message: error.to_string(),
        })?;
    let servers = servers_from_configs(configs).map_err(|error| LoadMcpRuntimeError {
        message: error.to_string(),
    })?;
    Ok(servers.map(|servers| {
        let mut runtime = McpRuntime::new(capabilities);
        runtime.servers = servers;
        runtime
    }))
}

/// Whether `cli_args` parses to the interactive launch, the one decision
/// `run` makes before it needs a profile. Needs no `Environment`: the
/// command catalog `parse_interactive_launch` matches against is a static.
fn interactive_launch_requested(cli_args: &[String]) -> bool {
    matches!(
        parse_interactive_launch(cli_args, TOP_LEVEL_REGISTRY),
        Ok(InteractiveLaunchParseResult::Interactive(_))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreProfileAction {
    RejectRecord,
    WriteHelp,
    ReturnBenchmark,
    RejectInteractive,
    Continue,
}

/// The decisions `mainC` makes before `runNonBenchmark` opens the profile.
///
/// The order is observable when flags conflict: benchmark mode wins for a
/// no-argument launch; an invalid `--record` use is rejected before top-level
/// help; top-level help is written before interactive startup is considered.
fn pre_profile_action(raw_args: &[String], cli_args: &[String], environment: &dyn Environment) -> PreProfileAction {
    if should_run_benchmark_no_arg(raw_args, environment) {
        return PreProfileAction::ReturnBenchmark;
    }
    if raw_args.len() <= 1 {
        return PreProfileAction::WriteHelp;
    }
    if record_requested(cli_args).is_err() {
        return PreProfileAction::RejectRecord;
    }
    if !cli_args.is_empty() && is_top_level_help(cli_args) {
        return PreProfileAction::WriteHelp;
    }
    if interactive_launch_requested(cli_args) {
        return if environment.var(BENCH_VARIABLE).is_some() {
            PreProfileAction::ReturnBenchmark
        } else {
            PreProfileAction::RejectInteractive
        };
    }
    PreProfileAction::Continue
}

/// Writes an entry failure to standard error and returns the exit code to end with.
pub fn write_entry_error(error: &EntryError) -> u8 {
    let _ = write_real_stderr(&format!("trogonai-agent: {error}\n"));
    1
}

/// The tracer `TROGONAI_AGENT_TRACE_LOG` and its siblings ask for, writing to a trace file when one
/// is configured.
///
/// A relative log path is read against `working_directory`, so every consumer built from the same
/// directory writes to the same file. Each call opens its own sink; `FileTraceSink` appends and
/// locks per line, so several sinks on one file are safe.
#[must_use]
pub fn configured_tracer(clock: Arc<dyn Clock>, environment: &dyn Environment, working_directory: &Path) -> Tracer {
    Tracer::from_environment(clock, environment, working_directory, |path| {
        FileTraceSink::create(path)
            .ok()
            .map(|sink| Arc::new(sink) as Arc<dyn TraceSink>)
    })
}

// These lived with the interactive application's tests while it was a child of
// this module; they exercise the entry point itself.
#[cfg(test)]
mod tests;
