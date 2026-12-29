//! Process-native bootstrap for the standalone component runner.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::StreamExt;
use trogonai_harness_config::{OpenMode as ConfigOpenMode, PrimaryLoad, SettingsLayer, SettingsReader, StoreHost};
use trogonai_harness_host::{
    CancelToken, Capabilities, Clipboard, Command, Environment, ExitStatus, Host, LauncherUrlOpener, NoSecretStore,
    NoUrlOpener, Pipeline, PipelineEvent, PipelineSpawn, PipelineStream, PrivateStore, ProcessError, ProcessSpawn,
    SecretStore, Timer, UrlOpener,
};
use trogonai_harness_host_native::{
    BlockingTimer, NativeFileSystem, NativeHttpTransport, NativeProcessSpawn, ProcessEnvironment, SystemClock,
    SystemEntropy, platform_secret_store,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::log_markers::OpenMode as SessionOpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{
    DurableSessionPreferences, NativeEmbedSessionStore, PromptHistoryStore, SessionStore, WorkspaceRoot,
};
use trogonai_harness_types::{ModelId, ProviderId};

use crate::core::trogonstack::trogonai::{url_opener, workspace};
use crate::desktop_service::DesktopAdmission;
use crate::native_provider::NativeCredentialProvider;
use crate::native_tool_roles::{CompiledToolRoles, NativeToolRoles, ToolComponentPath};
use crate::process_service::{HostEnvironment, ProcessAdmission, ProcessLimits};
use crate::pty_service::{PtyAdmission, PtyLimits};
use crate::{
    Capability, ConfigBackend, ConfigProjection, HistoryBackend, HostProviderLease, HostProviderService, HostState,
    HostStores, InMemoryConfigBackend, InMemoryHistoryBackend, InMemoryOauthBackend, InMemoryResultBackend,
    InMemorySessionBackend, LeaseGeneration, LockedRevisionedSecretStore, NativeCapabilityOptions, NativeConfigBackend,
    NativeHistoryBackend, NativeOauthBackend, NativeSessionBackend, NativeTerminal, NativeUrlOpener,
    NativeWorkspaceExecutor, NetworkGrant, OauthBackend, ProviderLeaseBinding, ResultBackend, SessionBackend,
    TrogonaiConfigWriter, UnavailableConfigBackend, UnavailableHistoryBackend, UnavailableOauthBackend,
    UnavailableResultBackend, UnavailableSessionBackend, WorkspaceProcessRequest,
};

pub(crate) use trogonai_harness_tool_roles::MAX_CAPTURE_BYTES;

mod constants;
pub use constants::{FILE_TOOL_COMPONENTS, FILE_TOOL_COMPONENTS_ENV};

/// Independent store implementation for one WIT import.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StoreSelection {
    /// Native file-backed store for this slot.
    #[default]
    Native,
    /// Isolated volatile store for this host process.
    Memory,
    /// A slot that reports `unavailable`.
    None,
}

/// Session-store implementation selected independently from the other native stores.
pub type SessionStoreSelection = StoreSelection;

/// Explicit optional capabilities for the standalone native runner.
#[derive(Debug, Clone, Default)]
pub struct NativeBootstrapOptions {
    /// Selects only the session-store slot.
    pub session_store: StoreSelection,
    /// Selects only the oauth-store slot.
    pub oauth_store: StoreSelection,
    /// Selects only the config-store slot.
    pub config_store: StoreSelection,
    /// Selects only the prompt-history slot.
    pub prompt_history: StoreSelection,
    /// Selects only the result-store slot. Native results stay in-memory.
    pub result_store: StoreSelection,
    /// Enables writes to the system text clipboard.
    pub clipboard: bool,
    /// Enables shell command execution in the current workspace.
    pub workspace_execute: bool,
    /// Serves the file tools, confined to the current workspace, from the
    /// components in [`Self::file_tool_components`].
    pub workspace_files: bool,
    /// The directory holding the file tool components `workspace_files` serves:
    /// the workspace read, write and edit tools. The host reads and writes no
    /// workspace file of its own; these components do.
    pub file_tool_components: Option<PathBuf>,
    /// Admits the workspace root to tool components. `workspace_files` admits
    /// it too.
    pub admit_workspace: bool,
    /// Lets `process-tool` components run commands in the admitted workspace
    /// without advertising the native `workspace_execute` tool. Needs a
    /// workspace admitted by `workspace_files` or `admit_workspace`.
    pub admit_process: bool,
    /// Whether `pty-tool` components may run commands on a pseudo-terminal in the admitted
    /// workspace.
    pub admit_pty: bool,
    /// Whether `desktop-tool` components may open the URL or path the core
    /// approved for a call, through the system launcher. Needs a workspace
    /// admitted by `workspace_files` or `admit_workspace`.
    pub admit_desktop: bool,
    /// Lets `http-tool` components send requests under `network`, without
    /// granting the same reach to the hosted component's own `wasi:http`.
    /// Needs `network`.
    pub admit_network: bool,
    /// Tool-role components loaded at startup and served as host tools.
    pub tool_components: Vec<ToolComponentPath>,
    /// Budget for each invocation store of this host's tool-role components.
    pub tool_role_budget: crate::ResourceBudget,
    /// Enables opening URLs through the system launcher.
    pub open_url: bool,
    /// Installs real terminal size, polling, title, and raw-mode operations.
    pub terminal: bool,
    /// Grants outbound HTTPS; `None` leaves every `wasi:http` request denied.
    pub network: Option<NetworkGrant>,
    /// Allows credential-free terminal report requests through host-owned usage authority.
    pub usage_reports: bool,
    /// Serves the guest's agent definition parts from the Markdown files in
    /// this directory, over the built-in text for parts with no file; `None`
    /// serves no definition, so the guest runs with no system prompt or turn
    /// guidance.
    pub definitions: Option<PathBuf>,
}

/// The file tool components in `directory`, each of which must be there.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the fallback directory is a startup flag default read once from the process environment, not a setting resolved through the host environment provider"
    )
)]
fn file_tool_components(directory: Option<&Path>) -> anyhow::Result<Vec<ToolComponentPath>> {
    let directory = match directory {
        Some(directory) => directory.to_path_buf(),
        None => std::env::var_os(FILE_TOOL_COMPONENTS_ENV).map(PathBuf::from).context(
            "--allow-workspace-files needs the file tool components: pass \
                 --file-tool-components <dir> or set TROGONAI_FILE_TOOL_COMPONENTS",
        )?,
    };
    FILE_TOOL_COMPONENTS
        .iter()
        .map(|name| {
            let path = directory.join(name);
            if !path.is_file() {
                bail!("--allow-workspace-files needs {name} in {}", directory.display());
            }
            Ok(ToolComponentPath::new(path)?)
        })
        .collect()
}

/// Builds native host state with caller-supplied compiled tool code.
///
/// Admissions and process context come from this call's options and environment.
/// Returns an error if `options.tool_components` also supplies component paths.
pub async fn native_host_state_with_compiled_tools(
    options: NativeBootstrapOptions,
    compiled: Arc<CompiledToolRoles>,
) -> anyhow::Result<HostState> {
    if !options.tool_components.is_empty() {
        bail!("compiled tool code cannot be combined with tool component paths");
    }
    native_host_state_with_tool_code(options, ToolCodeSource::Compiled(compiled), None).await
}

/// Builds production native host state from `HOME` and the process working directory.
pub async fn native_host_state(options: NativeBootstrapOptions) -> anyhow::Result<HostState> {
    native_host_state_with_tool_code(options, ToolCodeSource::Paths, None).await
}

/// Grants one native terminal session a private journal in the selected profile.
pub async fn native_terminal_with_journal(
    options: NativeBootstrapOptions,
    root: trogonai_harness_types::SessionId,
) -> anyhow::Result<HostState> {
    if !options.terminal || options.session_store != StoreSelection::Native {
        bail!("--terminal-journal requires a native terminal and the native session store");
    }
    native_host_state_with_tool_code(options, ToolCodeSource::Paths, Some(root)).await
}

enum ToolCodeSource {
    Paths,
    Compiled(Arc<CompiledToolRoles>),
}

#[expect(
    clippy::expect_used,
    reason = "native settings are loaded whenever a native store is selected"
)]
async fn native_host_state_with_tool_code(
    options: NativeBootstrapOptions,
    tool_code: ToolCodeSource,
    journal_root: Option<trogonai_harness_types::SessionId>,
) -> anyhow::Result<HostState> {
    if options.usage_reports && !matches!(options.oauth_store, StoreSelection::Native) {
        bail!("usage reports require native host credential resolution");
    }
    let store_capabilities = selected_store_capabilities(&options);
    let actual_home = trogonai_harness_host::profile_home(&ProcessEnvironment)
        .map(trogonai_harness_host::HomeDirectory::into_path_buf);
    let profile =
        trogonai_harness_host::selected_profile(&ProcessEnvironment)?.context("native mode requires a profile")?;
    let cwd = std::env::current_dir().context("native mode requires a current directory")?;
    let home_handle = trogonai_harness_host_native::open_profile_parent(&profile, actual_home.as_deref(), true)?
        .context("selected profile parent is absent")?;
    let home_store = PrivateStore::new(home_handle.clone()).with_profile(&profile)?;

    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(SystemClock::new());
    let timer: Arc<dyn Timer> = Arc::new(BlockingTimer);
    let entropy: Arc<dyn trogonai_harness_host::Entropy> =
        Arc::new(SystemEntropy::open().context("failed to open system entropy")?);
    let cancel = CancelToken::new();
    let tracer = Arc::new(trogonai_harness_host::Tracer::disabled());
    let store_host = StoreHost::new(clock.clone(), timer.clone(), entropy);
    let environment: Arc<dyn Environment> = Arc::new(ProcessEnvironment);
    let spawn: Arc<dyn ProcessSpawn> = Arc::new(NativeProcessSpawn::new());
    let profile_secrets: Arc<dyn SecretStore> = Arc::from(platform_secret_store(
        home_store.clone(),
        spawn,
        Arc::clone(&environment),
        trogonai_harness_host::Tracer::disabled(),
    ));
    let mut usage_grant = None;
    let provider = matches!(options.oauth_store, StoreSelection::Native).then(|| {
        let lease = HostProviderLease::new(ProviderLeaseBinding::new(
            ProviderId::Gateway,
            LeaseGeneration::new(1),
            None,
        ));
        let backend = Arc::new(NativeCredentialProvider::new(
            home_store.clone(),
            Arc::clone(&profile_secrets),
            Arc::clone(&environment),
            Arc::clone(&clock),
            Arc::clone(&timer),
            cancel.clone(),
            lease.clone(),
        ));
        if options.usage_reports {
            let authority: Arc<dyn crate::usage_http::UsageAuthority> = backend.clone();
            usage_grant = Some(
                crate::usage_http::UsageHttpGrant::new(
                    authority,
                    Arc::new(NativeHttpTransport::new()),
                    Arc::clone(&timer),
                )
                .with_cancellation(cancel.clone()),
            );
        }
        Arc::new(HostProviderService::new(
            ProviderId::Gateway,
            backend,
            lease,
            Arc::clone(&clock),
        ))
    });

    let needs_settings = matches!(options.session_store, StoreSelection::Native)
        || matches!(options.config_store, StoreSelection::Native);
    let settings = if needs_settings {
        let settings_store = trogonai_harness_config::Store::from_profile(
            home_handle.as_ref(),
            &profile,
            ConfigOpenMode::Writable,
            store_host,
        )
        .await
        .context("failed to open native settings")?;
        let settings = load_settings(&settings_store).await?;
        Some((settings, settings_store))
    } else {
        None
    };

    let sessions: Arc<dyn SessionBackend> = match options.session_store {
        StoreSelection::Native => {
            let settings = &settings.as_ref().expect("native sessions load native settings").0;
            let workspace_root = WorkspaceRoot::new(&cwd.to_string_lossy())
                .ok_or_else(|| anyhow::anyhow!("current directory is not an absolute workspace root"))?;
            let sessions_root = SessionsRoot::from_profile(home_handle.as_ref(), &profile, SessionOpenMode::Writable)
                .await
                .context("failed to open native sessions")?;
            let migration = Arc::new(BootstrapMigrationSettings::from_settings(settings)?);
            Arc::new(NativeSessionBackend::new(NativeEmbedSessionStore::new(
                SessionStore::new(sessions_root, workspace_root, migration),
                clock.clone(),
                timer.clone(),
                cancel.clone(),
                tracer.clone(),
            )))
        }
        StoreSelection::Memory => Arc::new(InMemorySessionBackend::new()),
        StoreSelection::None => Arc::new(UnavailableSessionBackend),
    };

    let oauth: Arc<dyn OauthBackend> = match options.oauth_store {
        StoreSelection::Native => {
            let profile = home_store
                .child(&home_store.profile_directory())
                .await
                .context("failed to open native profile")?;
            Arc::new(NativeOauthBackend::new(Arc::new(LockedRevisionedSecretStore::new(
                profile,
                Arc::clone(&profile_secrets),
                clock.clone(),
                timer.clone(),
                cancel.clone(),
            ))))
        }
        StoreSelection::Memory => Arc::new(InMemoryOauthBackend::new()),
        StoreSelection::None => Arc::new(UnavailableOauthBackend),
    };

    let config: Arc<dyn ConfigBackend> = match options.config_store {
        StoreSelection::Native => {
            let (loaded, settings_store) = settings.expect("native config loads native settings");
            Arc::new(NativeConfigBackend::new(
                ConfigProjection::from_settings(&loaded),
                Arc::new(TrogonaiConfigWriter::new(settings_store)),
            ))
        }
        StoreSelection::Memory => {
            drop(settings);
            Arc::new(InMemoryConfigBackend::new())
        }
        StoreSelection::None => {
            drop(settings);
            Arc::new(UnavailableConfigBackend)
        }
    };

    let history: Arc<dyn HistoryBackend> = match options.prompt_history {
        StoreSelection::Native => {
            let history =
                PromptHistoryStore::open(&home_store, profile.prompt_history().to_string_lossy().into_owned())
                    .await
                    .context("failed to open native prompt history")?;
            Arc::new(NativeHistoryBackend::new(
                history,
                clock.clone(),
                timer.clone(),
                cancel.clone(),
            ))
        }
        StoreSelection::Memory => Arc::new(InMemoryHistoryBackend::new()),
        StoreSelection::None => Arc::new(UnavailableHistoryBackend),
    };

    let results: Arc<dyn ResultBackend> = match options.result_store {
        StoreSelection::Native | StoreSelection::Memory => Arc::new(InMemoryResultBackend::new()),
        StoreSelection::None => Arc::new(UnavailableResultBackend),
    };

    let stores = HostStores {
        sessions,
        oauth,
        config,
        history,
        results,
    };
    let workspace = native_workspace_info_optional(actual_home.as_deref(), &cwd);
    let context_host = Arc::new(
        Host::builder(
            Capabilities::current(),
            Arc::clone(&clock),
            Arc::new(NativeFileSystem),
            Arc::new(NativeHttpTransport::new()),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_working_directory(cwd.clone())
        .with_profile(profile.clone())
        .build(),
    );
    let context_provider = Arc::new(trogonai_harness_agent::project_context::DefaultContextProvider::new(
        Arc::clone(&context_host),
        Arc::clone(&environment),
        Arc::clone(&tracer),
        match std::env::consts::OS {
            "macos" => TargetOs::MacOs,
            "linux" => TargetOs::Linux,
            _ => TargetOs::Other,
        },
        actual_home.as_ref().map(|home| home.to_string_lossy().into_owned()),
    ));
    let network = options.network.clone();
    // The file tools are tool components like any other: `workspace_files`
    // names them, and the role loader serves them beside the rest.
    let mut tool_components = Vec::new();
    if options.workspace_files {
        if matches!(&tool_code, ToolCodeSource::Compiled(_)) {
            bail!(
                "--allow-workspace-files loads its file tools from --file-tool-components, \
                 which compiled tool code cannot be combined with"
            );
        }
        tool_components.extend(file_tool_components(options.file_tool_components.as_deref())?);
    }
    tool_components.extend(options.tool_components.iter().cloned());
    let tool_roles = if matches!(&tool_code, ToolCodeSource::Paths) && tool_components.is_empty() {
        None
    } else {
        let admitted = (options.workspace_files || options.admit_workspace).then_some(cwd.as_path());
        let admitted_network = if options.admit_network {
            Some(
                options
                    .network
                    .as_ref()
                    .context("--admit-network needs a network grant; pass --allow-network or --allow-network-to")?,
            )
        } else {
            None
        };
        let process = options.admit_process.then(|| ProcessAdmission {
            environment: HostEnvironment::from_environment(&ProcessEnvironment),
            limits: ProcessLimits::default(),
        });
        let pty = options.admit_pty.then(|| PtyAdmission {
            environment: HostEnvironment::from_environment(&ProcessEnvironment),
            limits: PtyLimits {
                sessions: 4,
                timeout: Duration::from_secs(600),
                output_bytes: 8 * 1024 * 1024,
                ..PtyLimits::default()
            },
        });
        let desktop = options.admit_desktop.then(|| DesktopAdmission {
            opener: Arc::new(LauncherUrlOpener::for_current_target(Arc::new(
                NativeProcessSpawn::new(),
            ))),
            home: actual_home.clone(),
        });
        let roles = match tool_code {
            ToolCodeSource::Paths => {
                NativeToolRoles::load_admitted(
                    &tool_components,
                    admitted,
                    process.as_ref(),
                    admitted_network,
                    pty.as_ref(),
                    desktop.as_ref(),
                )
                .await?
            }
            ToolCodeSource::Compiled(compiled) => NativeToolRoles::from_compiled_admitted(
                compiled,
                admitted,
                process.as_ref(),
                admitted_network,
                pty.as_ref(),
                desktop.as_ref(),
            )?,
        };
        Some(Arc::new(roles.with_budget(options.tool_role_budget)))
    };
    let definitions = options.definitions.clone();
    let mut capabilities = native_capabilities_optional(options, actual_home, cwd.clone());
    if let Some(roles) = tool_roles {
        capabilities = capabilities.with_tool_roles(roles);
        capabilities.check_tool_roles()?;
    }
    let mut state = HostState::native(stores, capabilities).with_available_capabilities(store_capabilities);
    if let Some(root) = journal_root {
        use trogonai_harness_host::journal::JournalId;
        use trogonai_harness_host::private_state::LeafName;
        use trogonai_harness_types::ContentHash;

        state.admit_session_root(root.clone())?;
        let directory = home_store
            .child(&home_store.profile_directory())
            .await?
            .child(&LeafName::from_static("terminal-journals"))
            .await?;
        let backend = Arc::new(crate::native_journal::NativeJournalStore::new(
            directory, clock, timer, cancel,
        ));
        let mut key = cwd.as_os_str().as_encoded_bytes().to_vec();
        key.push(0);
        key.extend_from_slice(root.as_str().as_bytes());
        let id = JournalId::new(ContentHash::of(&key).to_string())?;
        let grant = crate::guest_journal::JournalAuthority::new(state.store_scope.clone(), root, backend, id).await?;
        state.grant_journal_authority(grant);
    }
    if let Some(directory) = definitions {
        if !directory.is_dir() {
            bail!(
                "--definitions needs a directory, and {} is not one",
                directory.display()
            );
        }
        state = state.with_definitions(Arc::new(crate::DirectoryDefinitions::new(directory)));
    }
    let state = state.with_context_service(context_provider, cwd, workspace, context_host, environment);
    let state = match provider {
        Some(provider) => state.with_provider_service(provider),
        None => state,
    };
    Ok(match (usage_grant, network) {
        (Some(usage), Some(network)) => state.with_http_hooks(usage.with_network(network)),
        (Some(usage), None) => state.with_http_hooks(usage),
        (None, Some(network)) => state.with_http_hooks(network),
        (None, None) => state,
    })
}

fn selected_store_capabilities(options: &NativeBootstrapOptions) -> Vec<Capability> {
    [
        (options.config_store, Capability::ConfigStore),
        (options.prompt_history, Capability::PromptHistory),
        (options.session_store, Capability::SessionStore),
        (options.oauth_store, Capability::OauthStore),
        (options.result_store, Capability::ResultStore),
    ]
    .into_iter()
    .filter_map(|(selection, capability)| (selection != StoreSelection::None).then_some(capability))
    .collect()
}

async fn load_settings(store: &trogonai_harness_config::Store) -> anyhow::Result<trogonai_harness_config::Settings> {
    match store.load_primary().await.context("failed to read native settings")? {
        PrimaryLoad::Absent => Ok(trogonai_harness_config::Settings::default()),
        PrimaryLoad::Valid(bytes) => {
            let text = std::str::from_utf8(&bytes).context("native settings are not UTF-8")?;
            SettingsReader::new(SettingsLayer::Profile)
                .read_json(text)
                .context("native settings are invalid")
        }
        PrimaryLoad::Invalid => bail!("native settings are not a JSON settings document"),
        PrimaryLoad::Oversized => bail!("native settings exceed the supported size"),
    }
}

#[derive(Debug)]
struct BootstrapMigrationSettings {
    preferences: DurableSessionPreferences,
}

impl BootstrapMigrationSettings {
    fn from_settings(settings: &trogonai_harness_config::Settings) -> anyhow::Result<Self> {
        let model = settings
            .active_model()
            .map(|model| model.as_str())
            .unwrap_or(trogonai_harness_gateway::DEFAULT_MODEL);
        let mut preferences = DurableSessionPreferences::new(
            ModelId::new(model).map_err(|_| anyhow::anyhow!("native model is invalid"))?,
        );
        preferences.effort = settings.effort.clone().unwrap_or_default();
        preferences.fast_mode = settings.fast_mode.unwrap_or(false);
        preferences.service_tier = settings.service_tier.unwrap_or_default();
        Ok(Self { preferences })
    }
}

#[async_trait::async_trait]
impl MigrationSettings for BootstrapMigrationSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        self.preferences.clone()
    }
}

fn native_workspace_info_optional(home: Option<&Path>, cwd: &Path) -> workspace::WorkspaceInfo {
    workspace::WorkspaceInfo {
        root: cwd.to_string_lossy().into_owned(),
        cwd: cwd.to_string_lossy().into_owned(),
        home: home.map(|home| home.to_string_lossy().into_owned()).unwrap_or_default(),
        git_available: cwd.join(".git").exists(),
        ephemeral: false,
        permission: workspace::CommandPermission::Prompt,
    }
}

#[cfg(test)]
fn native_capabilities(options: NativeBootstrapOptions, home: PathBuf, cwd: PathBuf) -> NativeCapabilityOptions {
    native_capabilities_optional(options, Some(home), cwd)
}

fn native_capabilities_optional(
    options: NativeBootstrapOptions,
    home: Option<PathBuf>,
    cwd: PathBuf,
) -> NativeCapabilityOptions {
    let native_process = Arc::new(NativeProcessSpawn::new());
    let process: Arc<dyn ProcessSpawn> = native_process.clone();
    let mut capabilities =
        NativeCapabilityOptions::default().with_workspace_info(native_workspace_info_optional(home.as_deref(), &cwd));
    if options.clipboard {
        let clipboard: Arc<dyn Clipboard> = Arc::new(trogonai_harness_host::ProgramClipboard::for_current_target(
            process.clone(),
        ));
        capabilities = capabilities.with_clipboard(clipboard);
    }
    if options.workspace_execute {
        capabilities = capabilities.with_workspace_executor(Arc::new(ProcessWorkspace {
            pipelines: native_process,
            home,
            cwd,
        }));
    }
    if options.open_url {
        capabilities = capabilities.with_url_opener(Arc::new(ProcessUrlOpener(LauncherUrlOpener::for_current_target(
            process,
        ))));
    }
    if options.terminal {
        capabilities = capabilities.with_terminal(Arc::new(NativeTerminal::new()));
    }
    capabilities
}

struct ProcessUrlOpener(LauncherUrlOpener);

impl NativeUrlOpener for ProcessUrlOpener {
    fn open(&self, url: String) -> url_opener::OpenOutcome {
        match futures_executor::block_on(self.0.launch(&url)) {
            trogonai_harness_host::LaunchOutcome::Opened => url_opener::OpenOutcome::Opened,
            trogonai_harness_host::LaunchOutcome::Unsupported => url_opener::OpenOutcome::Unsupported,
            trogonai_harness_host::LaunchOutcome::Ended(_) | trogonai_harness_host::LaunchOutcome::NotLaunched => {
                url_opener::OpenOutcome::Failed
            }
        }
    }
}

struct ProcessWorkspace {
    pipelines: Arc<dyn PipelineSpawn>,
    home: Option<PathBuf>,
    cwd: PathBuf,
}

impl NativeWorkspaceExecutor for ProcessWorkspace {
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Ok(Some(native_workspace_info_optional(self.home.as_deref(), &self.cwd)))
    }

    fn execute(&self, command: String, timeout_ms: u32) -> Result<workspace::CommandResult, workspace::WorkspaceError> {
        if command.is_empty() {
            return Err(workspace::WorkspaceError::InvalidInput);
        }
        let shell = Command::new("/bin/sh").arg("-lc").arg(command).current_dir(&self.cwd);
        let pipeline = Pipeline::of(vec![shell]).within(Duration::from_millis(u64::from(timeout_ms)));
        futures_executor::block_on(run_bounded(self.pipelines.as_ref(), pipeline)).map_err(workspace_error)
    }

    fn execute_admitted(
        &self,
        request: WorkspaceProcessRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<workspace::CommandResult, workspace::WorkspaceError>> {
        Box::pin(async move {
            if request.command.is_empty() {
                return Err(workspace::WorkspaceError::InvalidInput);
            }
            let deadline = request
                .deadline
                .map_or(request.timeout, |turn| turn.min(request.timeout));
            let shell = Command::new("/bin/sh")
                .arg("-lc")
                .arg(request.command)
                .current_dir(&self.cwd);
            let pipeline = Pipeline::of(vec![shell]).within(deadline).stopped_by(request.cancel);
            run_bounded(self.pipelines.as_ref(), pipeline)
                .await
                .map_err(workspace_error)
        })
    }
}

fn workspace_error(error: ProcessError) -> workspace::WorkspaceError {
    match error {
        ProcessError::Timeout(_) => workspace::WorkspaceError::Deadline,
        ProcessError::Cancelled => workspace::WorkspaceError::Cancelled,
        ProcessError::NotFound(_) | ProcessError::SpawnFailed(_) => workspace::WorkspaceError::Failed,
    }
}

/// Runs `pipeline` to its end, keeping at most [`MAX_CAPTURE_BYTES`] of each
/// stream while it runs.
///
/// Output past the cap is counted and dropped as it arrives, so a command that
/// writes without end costs a bounded amount of memory for as long as its
/// deadline lets it run. The deadline and cancellation are the pipeline's own,
/// so a run that is ended early reports why instead of a result.
async fn run_bounded(spawn: &dyn PipelineSpawn, pipeline: Pipeline) -> Result<workspace::CommandResult, ProcessError> {
    let mut events = spawn.start(pipeline).await?;
    let mut stdout = BoundedCapture::default();
    let mut stderr = BoundedCapture::default();
    let mut live = crate::terminal_output::capture();
    while let Some(event) = events.next().await {
        match event? {
            PipelineEvent::Wrote { stream, bytes, .. } => {
                if let Some(output) = &mut live {
                    output.write(&stream, &bytes).await?;
                }
                match stream {
                    PipelineStream::Stdout => stdout.take(&bytes),
                    PipelineStream::Stderr => stderr.take(&bytes),
                }
            }
            PipelineEvent::Ended { status, .. } => {
                return Ok(workspace::CommandResult {
                    exit_code: match status {
                        ExitStatus::Code(code) => code,
                        ExitStatus::Signal(signal) => 128 + signal,
                    },
                    stdout: stdout.into_captured(),
                    stderr: stderr.into_captured(),
                });
            }
        }
    }
    Err(ProcessError::SpawnFailed(
        "the command ended without reporting a status".to_owned(),
    ))
}

/// The first [`MAX_CAPTURE_BYTES`] of a stream, and how much the stream wrote.
#[derive(Debug, Default)]
struct BoundedCapture {
    kept: Vec<u8>,
    total_bytes: u64,
}

impl BoundedCapture {
    fn take(&mut self, bytes: &[u8]) {
        self.total_bytes += bytes.len() as u64;
        let room = MAX_CAPTURE_BYTES - self.kept.len();
        self.kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    fn into_captured(self) -> workspace::CapturedOutput {
        workspace::CapturedOutput {
            truncated: self.total_bytes > self.kept.len() as u64,
            bytes: self.kept,
            total_bytes: self.total_bytes,
        }
    }
}

/// Opens the language servers the person's settings configure for a workspace,
/// in `component`, the way the native CLI does: their own servers, and the
/// workspace's that they approved for its current command. A workspace server
/// still waiting for approval is named once on stderr with the command that
/// approves it.
///
/// # Errors
///
/// Returns an error when there is no profile to read settings from.
pub fn settings_language_opener(
    component: trogonai_harness_host_native::language_services::LspComponent,
) -> anyhow::Result<crate::LanguageOpenFn> {
    let actual_home = trogonai_harness_host::profile_home(&ProcessEnvironment)
        .map(trogonai_harness_host::HomeDirectory::into_path_buf);
    let profile =
        trogonai_harness_host::selected_profile(&ProcessEnvironment)?.context("language servers require a profile")?;
    let home_handle = trogonai_harness_host_native::open_profile_parent(&profile, actual_home.as_deref(), true)?
        .context("selected profile parent is absent")?;
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(SystemClock::new());
    let timer: Arc<dyn Timer> = Arc::new(BlockingTimer);
    let entropy: Arc<dyn trogonai_harness_host::Entropy> =
        Arc::new(SystemEntropy::open().context("failed to open system entropy")?);
    let store_host = StoreHost::new(clock, timer, entropy);
    let told = std::sync::Mutex::new(std::collections::BTreeSet::new());
    Ok(Arc::new(move |roots: &[PathBuf]| {
        let environment = ProcessEnvironment;
        let root = roots.first()?;
        let paths = trogonai_harness_config::ConfigPaths::discover(&environment, root).ok()?;
        let store = futures_executor::block_on(trogonai_harness_config::Store::from_profile(
            home_handle.as_ref(),
            &profile,
            ConfigOpenMode::ReadOnly,
            store_host.clone(),
        ))
        .ok()?;
        let files: Arc<dyn trogonai_harness_host::fs::FileSystem> = Arc::new(NativeFileSystem);
        let settings = futures_executor::block_on(
            trogonai_harness_config::loader::SettingsLoader::new(&paths, files)
                .reading_profile(&store)
                .merged(&environment),
        )
        .ok()?;
        let servers = settings.admitted_language_servers()?;
        if let Ok(mut told) = told.lock() {
            for pending in &servers.pending {
                if told.insert(pending.name.clone()) {
                    let _ = writeln!(std::io::stderr().lock(), "trogonai-agent: {}", pending.notice());
                }
            }
        }
        let timings = settings.language_server_timings.unwrap_or_default();
        let config = servers.lsp_config(timings, roots)?;
        Some((
            component.open_session(config),
            Duration::from_millis(u64::from(timings.deadline_ms)),
        ))
    }))
}

#[cfg(test)]
mod tests;
