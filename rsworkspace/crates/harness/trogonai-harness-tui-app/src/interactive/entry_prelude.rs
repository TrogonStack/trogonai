//! Names the interactive application still uses unqualified from `entry`.

pub(crate) use async_trait::async_trait;
pub(crate) use futures_executor::block_on;
pub(crate) use futures_util::StreamExt;
pub(crate) use std::cell::RefCell;
pub(crate) use std::io;
pub(crate) use std::num::NonZeroUsize;
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::rc::Rc;
pub(crate) use std::sync::Arc;
pub(crate) use std::time::Duration;
pub(crate) use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink, Reader};
pub(crate) use trogonai_harness_acp::mcp_session_seams::McpSessionSeams;
pub(crate) use trogonai_harness_acp::native_sessions::{McpSeams, NativeSessionBackend};
pub(crate) use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
pub(crate) use trogonai_harness_acp::resolved_credential::ResolvedCredential;
pub(crate) use trogonai_harness_acp::server::{ProfileHome, ServerHost, ServerState};
pub(crate) use trogonai_harness_acp::session_backend::SessionBackend;
pub(crate) use trogonai_harness_acp::stdio::StandardOutput;
pub(crate) use trogonai_harness_agent::builtin_prompt;
pub(crate) use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
pub(crate) use trogonai_harness_agent::launch_config::LaunchConfig;
pub(crate) use trogonai_harness_agent::project_context::DefaultContextProvider;
pub(crate) use trogonai_harness_agent::question_tool::AskUserQuestionTool;
pub(crate) use trogonai_harness_agent::startup_state::{self, StartupState, StartupStateError, StartupStatus};
pub(crate) use trogonai_harness_auth::{BrowserRequest, CredentialResolver, OAuthTransport, SessionStore};
pub(crate) use trogonai_harness_cli::ask::run::{LoadMcpRuntimeError, LoadMcpRuntimeFn};
pub(crate) use trogonai_harness_cli::doctor::{self, DoctorSeams, SessionDiagnostics};
pub(crate) use trogonai_harness_cli::http_capture::ObservedHttpTransport as NativeHttpTransport;
pub(crate) use trogonai_harness_cli::session_seams::WorkspaceMigrationSettings;
pub(crate) use trogonai_harness_cli::surface::parse::{
    AcpOptions, Command, Config, InteractiveLaunch, InteractiveLaunchParseResult, LaunchModifiers,
    RECORD_MODIFIER_USAGE, RunDeps, RunResult, SessionRecoveryFailure, WriteFn, command_after_global_launch_args,
    parse, parse_interactive_launch, record_requested,
};
pub(crate) use trogonai_harness_cli::surface::run::{
    MaskedKeyError, read_masked_key_default, run_if_requested, setup_terminal_available_default, write_real_stderr,
    write_real_stdout,
};
pub(crate) use trogonai_harness_cli::surface::support;
pub(crate) use trogonai_harness_commands::help::{HelpStyle, render_top_level_help_with_style};
pub(crate) use trogonai_harness_commands::{TOP_LEVEL_REGISTRY, TopLevelKind};
pub(crate) use trogonai_harness_config::DurablePath;
pub(crate) use trogonai_harness_config::configured_provider::Registry as ConfiguredProviderRegistry;
pub(crate) use trogonai_harness_config::loader::{SettingsLoader, load_configured_providers};
pub(crate) use trogonai_harness_config::settings_patch::ProjectMcpMutation;
pub(crate) use trogonai_harness_config::settings_store::{CommitAttempt, Store, StoreHost};
pub(crate) use trogonai_harness_config::workspace_directories::WorkspaceDirectories;
pub(crate) use trogonai_harness_config::{CommandFailureError, ConfigPaths, MaxAgentSteps, OpenMode, PromptPolicy};
pub(crate) use trogonai_harness_gateway::{ChatUrl, CredentialSeam, DEFAULT_MODEL, HostOAuthTransport};
pub(crate) use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
pub(crate) use trogonai_harness_host::trace::TraceSink;
pub(crate) use trogonai_harness_host::{
    CancelToken, Capabilities, Clock, Entropy, Environment, FileSystem, ForegroundSupervisor, HomeDirectory, Host,
    HttpTransport, LauncherUrlOpener, Pipeline, PipelineEvent, PipelineSpawn, PrivateDirHandle, PrivateStore,
    SecretStore, Timer, Tracer, profile_home,
};
#[cfg(not(all(target_os = "macos", not(test))))]
pub(crate) use trogonai_harness_host_native::ProfileSecretStore;
pub(crate) use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use trogonai_harness_host_native::platform_secret_store;
pub(crate) use trogonai_harness_host_native::process_lineage::NativeProcessLineage;
pub(crate) use trogonai_harness_host_native::terminal_input::NativeTerminalInput;
pub(crate) use trogonai_harness_host_native::{
    BlockingTimer, FileTraceSink, NativeDirectoryTree, NativeFileSystem, NativeForegroundSupervisor,
    NativeProcessAttach, NativeProcessSpawn, NativeRunningExecutable, OpenDirError, ProcessEnvironment, SystemClock,
    SystemEntropy,
};
pub(crate) use trogonai_harness_images::SnapshotUnavailableError;
pub(crate) use trogonai_harness_images::source::ImageReader;
pub(crate) use trogonai_harness_mcp::authorization::Authorizer;
pub(crate) use trogonai_harness_mcp::command::McpCommands;
pub(crate) use trogonai_harness_mcp::config_store::StoreError;
pub(crate) use trogonai_harness_mcp::contract::ProfileConfigDiagnostic;
pub(crate) use trogonai_harness_mcp::credential_store::CredentialStore;
pub(crate) use trogonai_harness_mcp::elicitation::Capabilities as ElicitationCapabilities;
pub(crate) use trogonai_harness_mcp::features::tools::Limits as ToolCatalogLimits;
pub(crate) use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
pub(crate) use trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames;
pub(crate) use trogonai_harness_permissions::CommandShellSource;
pub(crate) use trogonai_harness_permissions::command_effect::TargetOs;
pub(crate) use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SessionChildCapability};
pub(crate) use trogonai_harness_session::doctor::Inspection;
pub(crate) use trogonai_harness_session::layout::WorkspaceRoot as SessionWorkspaceRoot;
pub(crate) use trogonai_harness_session::log::{Options as SessionLogOptions, SessionOpenError};
pub(crate) use trogonai_harness_session::log_markers::OpenMode as SessionOpenMode;
pub(crate) use trogonai_harness_session::recover_copy::{
    RecoveredReplay, RecoveredSnapshots, RecoverySupport, SessionRecoveryError,
};
pub(crate) use trogonai_harness_session::resume::{LegacyImageRepair, SessionImageRepair, WritableResumeError};
pub(crate) use trogonai_harness_session::root::SessionsRoot;
pub(crate) use trogonai_harness_session::store_types::DoctorInspectionOptions;
pub(crate) use trogonai_harness_session::writable::SessionHost;
pub(crate) use trogonai_harness_session::{
    DurableSessionState, HeldCommitWait, InvalidSessionListLimitError, MigrationOptions, NoLatestSessionError,
    ResumableSessionContinuation, ResumeOptions, SessionListPage, SessionListScope, SessionMigrationResult,
    SessionRecoveryResult, SessionSummary, SessionTokenUsage, StoredSession, list_page,
};
pub(crate) use trogonai_harness_skills::roots::ROOT_POLICY;
pub(crate) use trogonai_harness_skills::{FetchFailedError, SkillFetcher};
pub(crate) use trogonai_harness_tooling::devbox_vercel::{HttpVercelTransport, VercelSandbox, VercelToken};
pub(crate) use trogonai_harness_tooling::foreground_session::{
    SupervisorSeams, is_foreground_session_invocation, run_foreground_session_bootstrap,
};
pub(crate) use trogonai_harness_tooling::limits::OutputLimit;
pub(crate) use trogonai_harness_tooling::{
    DevboxProvider, Progress, ProviderRequest, ProviderResponse, Registry, SearchProvider, SearchProviderError,
    WebSearchPolicy, builtin_mode_set,
};
pub(crate) use trogonai_harness_tools::builtin_tools::{builtin_registry_sharing, read_only_tools};
pub(crate) use trogonai_harness_tools::install_skill::{InstallSeams, InstallSkillTool};
pub(crate) use trogonai_harness_types::provider::ProviderId;
pub(crate) use trogonai_harness_types::{
    Channel, CommandOutputReplayDescriptor, ImageAttachment, ModelId, Profile, SessionId,
};
pub(crate) use trogonai_harness_upgrade::{CurrentBuild, RunResult as UpgradeRunResult, UpgradeHost};
pub(crate) use trogonai_harness_workspace::{
    Action, CloneUrl, CommandOutcome, FailurePhase, GitProgram, WorkspaceAccess, clone_command,
};
