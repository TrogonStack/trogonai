//! What a change to the durable settings says, before anything writes it.
//!
//! Nothing here touches a file. The store that does is a separate concern, and
//! keeping the vocabulary apart from it is what lets a caller describe a change
//! without being able to open anything.

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_mcp::project_config::ProjectMcpAction;
use trogonai_harness_permissions::{GlobPattern, PermissionRule};
use trogonai_harness_types::{Channel, CredentialSource, ProviderId, ReasoningEffort};
use trogonai_harness_workspace::{MAX_ADDITIONAL_DIRECTORIES, MAX_PATH_BYTES, SavedSource};

mod constants;
pub use constants::MAX_MCP_SERVER_NAME_BYTES;
use constants::PATH_WAS_CHECKED;

use crate::settings_model::MODEL_PADDING;
pub use crate::settings_model::{InvalidField, InvalidFieldError, MAX_MODEL_BYTES, SettingsModel};

/// An absolute path a settings file can hold.
///
/// Unlike [`trogonai_harness_workspace::WorkspaceRoot`] this does not normalize. A settings
/// file is keyed by the spelling a person configured, so rewriting the spelling
/// on the way in would file the entry under a key they cannot find again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DurablePath(PathBuf);

impl DurablePath {
    /// Wraps a path a settings file can hold.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::Path`] when the path is empty, relative, longer
    /// than [`MAX_PATH_BYTES`], not text, or holds a NUL byte.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, InvalidFieldError> {
        let path = path.into();
        Self::check(&path)?;
        Ok(Self(path))
    }

    /// Whether a path could be held without wrapping it.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::Path`] for the same reasons [`Self::new`] does.
    pub fn check(path: &Path) -> Result<(), InvalidFieldError> {
        let refuse = || InvalidFieldError::Path(path.to_path_buf());
        let text = path.to_str().ok_or_else(refuse)?;
        if text.is_empty() || text.len() > MAX_PATH_BYTES || !path.is_absolute() || text.contains('\0') {
            return Err(refuse());
        }
        Ok(())
    }

    /// The path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// The path as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.to_str().expect(PATH_WAS_CHECKED)
    }

    /// The path, consuming the wrapper.
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        self.0
    }
}

/// Whether the settings file may be written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Read what is there and change nothing.
    ReadOnly,
    /// Read and write.
    Writable,
}

/// What a settings store can do for the session that opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// Nothing is saved yet and this session will not save anything either.
    ReadOnlyAbsent,
    /// Changes can be written.
    Writable,
    /// Neither reading nor writing is possible.
    Unavailable,
}

/// One line the statusline can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatuslineItem {
    /// How much of the context window is used.
    Context,
    /// Which session this is.
    Session,
    /// Where the session is rooted.
    Workspace,
    /// How much of the provider plan's fullest limit window is used.
    Plan,
}

impl StatuslineItem {
    /// The key this line is stored under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Session => "session",
            Self::Workspace => "workspace",
            Self::Plan => "plan",
        }
    }
}

/// Turning one statusline line on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatuslineItemPatch {
    /// Which line.
    pub item: StatuslineItem,
    /// Whether it is shown.
    pub enabled: bool,
}

/// How much of the saved allowlist a reset clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowlistResetScope {
    /// Every stored rule.
    All,
    /// Rules about running commands.
    Commands,
    /// Rules about tools other than commands, URLs and fetches.
    Tools,
    /// Rules about opening URLs.
    Urls,
    /// Rules about the domains a fetch may reach.
    WebFetchDomains,
}

/// A change to the saved permission rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionPatch {
    /// Store one rule.
    Add(PermissionRule),
    /// Drop the stored rule with this key, whatever action it carried.
    Remove {
        /// The category or tool the rule was filed under.
        category: GlobPattern,
        /// The targets within it the rule named.
        pattern: GlobPattern,
    },
    /// Drop everything a scope covers.
    Reset(AllowlistResetScope),
}

/// A change to which workspace MCP servers a person trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMcpMutation {
    workspace_root: DurablePath,
    action: ProjectMcpAction,
}

impl ProjectMcpMutation {
    /// A change to one workspace's saved MCP choices.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::Path`] when the workspace root is not one a
    /// settings file can hold, and [`InvalidFieldError::McpServerName`] when an
    /// approve or reject action names a server that cannot be saved.
    pub fn new(workspace_root: DurablePath, action: ProjectMcpAction) -> Result<Self, InvalidFieldError> {
        match &action {
            ProjectMcpAction::Approve(name) | ProjectMcpAction::Reject(name) => {
                validate_mcp_server_name(name)?;
            }
            ProjectMcpAction::ApproveAll(snapshot) => {
                for name in snapshot.names() {
                    validate_mcp_server_name(name.as_str())?;
                }
            }
            ProjectMcpAction::Reset => {}
        }
        Ok(Self { workspace_root, action })
    }

    /// Which workspace the change is about.
    #[must_use]
    pub fn workspace_root(&self) -> &DurablePath {
        &self.workspace_root
    }

    /// What to do to the saved choices.
    #[must_use]
    pub fn action(&self) -> &ProjectMcpAction {
        &self.action
    }
}

/// What a person decided about one workspace language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageServerTrustAction {
    /// Run it, for as long as its command is the one with this fingerprint.
    Approve {
        /// The server's name in the project file.
        name: String,
        /// The fingerprint of the command approved.
        fingerprint: String,
    },
    /// Never run it in this workspace.
    Reject {
        /// The server's name in the project file.
        name: String,
    },
    /// Forget any decision about it, so it is pending again.
    Forget {
        /// The server's name in the project file.
        name: String,
    },
}

impl LanguageServerTrustAction {
    /// The server the decision is about.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Approve { name, .. } | Self::Reject { name } | Self::Forget { name } => name,
        }
    }
}

/// A change to which workspace language servers a person trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageServerTrustMutation {
    workspace_root: DurablePath,
    action: LanguageServerTrustAction,
}

impl LanguageServerTrustMutation {
    /// A change to one workspace's saved language-server choices.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::McpServerName`] when the server's name cannot be
    /// saved, under the same rule as an MCP server's.
    pub fn new(workspace_root: DurablePath, action: LanguageServerTrustAction) -> Result<Self, InvalidFieldError> {
        validate_mcp_server_name(action.name())?;
        Ok(Self { workspace_root, action })
    }

    /// Which workspace the change is about.
    #[must_use]
    pub fn workspace_root(&self) -> &DurablePath {
        &self.workspace_root
    }

    /// What to do to the saved choices.
    #[must_use]
    pub fn action(&self) -> &LanguageServerTrustAction {
        &self.action
    }
}

/// Whether a workspace MCP server name can be saved.
///
/// # Errors
///
/// Returns [`InvalidFieldError::McpServerName`] when the name is empty, longer than
/// [`MAX_MCP_SERVER_NAME_BYTES`], or holds a control character or NUL byte.
pub fn validate_mcp_server_name(name: &str) -> Result<(), InvalidFieldError> {
    if name.is_empty()
        || name.len() > MAX_MCP_SERVER_NAME_BYTES
        || name.contains('\0')
        || name.trim_matches(MODEL_PADDING).len() != name.len()
        || name.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(InvalidFieldError::McpServerName);
    }
    Ok(())
}

/// Whose permission rules a change is about.
///
/// Carrying the root in the arm that needs it means neither combination can be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionScope {
    /// Rules that follow the person everywhere.
    User,
    /// Rules that apply only inside one workspace.
    Local(DurablePath),
}

impl PermissionScope {
    /// Which settings file the change lands in.
    #[must_use]
    pub const fn settings_scope(&self) -> SettingsScope {
        match self {
            Self::User => SettingsScope::User,
            Self::Local(_) => SettingsScope::Local,
        }
    }

    /// The workspace the change is about, when it is about one.
    #[must_use]
    pub const fn workspace_root(&self) -> Option<&DurablePath> {
        match self {
            Self::User => None,
            Self::Local(root) => Some(root),
        }
    }
}

/// A change to the saved permission rules, and where it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionMutation {
    /// Whose rules.
    pub scope: PermissionScope,
    /// What changes about them.
    pub patch: PermissionPatch,
}

/// A change to the directories a workspace can reach beyond its own root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceDirectoryPatch {
    /// Grant access to one more directory.
    Add(DurablePath),
    /// Withdraw access to one.
    Remove(DurablePath),
    /// Withdraw access to all of them.
    Clear,
}

/// A change to a workspace's additional directories, with what the caller saw
/// when it decided to make the change.
///
/// The observed state travels with the change so the store can tell a stale
/// decision from a current one rather than overwriting whatever it finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDirectoryMutation {
    workspace_root: DurablePath,
    patch: WorkspaceDirectoryPatch,
    observed_sources: Vec<SavedSource>,
    command_line_directories: Vec<DurablePath>,
}

impl WorkspaceDirectoryMutation {
    /// A change to one workspace's additional directories.
    #[must_use]
    pub const fn new(workspace_root: DurablePath, patch: WorkspaceDirectoryPatch) -> Self {
        Self {
            workspace_root,
            patch,
            observed_sources: Vec::new(),
            command_line_directories: Vec::new(),
        }
    }

    /// Records what was saved when the caller decided.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::TooManyDirectories`] past
    /// [`MAX_ADDITIONAL_DIRECTORIES`], [`InvalidFieldError::Path`] for a spelling or
    /// identity a file cannot hold, and [`InvalidFieldError::DuplicateSource`] when
    /// one spelling is named twice, which is not a state anyone observed.
    pub fn with_observed_sources(mut self, sources: Vec<SavedSource>) -> Result<Self, InvalidFieldError> {
        if sources.len() > MAX_ADDITIONAL_DIRECTORIES {
            return Err(InvalidFieldError::TooManyDirectories);
        }
        for (index, source) in sources.iter().enumerate() {
            DurablePath::check(source.source())?;
            DurablePath::check(source.identity().as_path())?;
            if sources[..index]
                .iter()
                .any(|previous| previous.source() == source.source())
            {
                return Err(InvalidFieldError::DuplicateSource(source.source().to_path_buf()));
            }
        }
        self.observed_sources = sources;
        Ok(self)
    }

    /// Records the directories this run was launched with.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::TooManyDirectories`] past
    /// [`MAX_ADDITIONAL_DIRECTORIES`].
    pub fn with_command_line_directories(mut self, directories: Vec<DurablePath>) -> Result<Self, InvalidFieldError> {
        if directories.len() > MAX_ADDITIONAL_DIRECTORIES {
            return Err(InvalidFieldError::TooManyDirectories);
        }
        self.command_line_directories = directories;
        Ok(self)
    }

    /// The workspace the change is about.
    #[must_use]
    pub const fn workspace_root(&self) -> &DurablePath {
        &self.workspace_root
    }

    /// What changes.
    #[must_use]
    pub const fn patch(&self) -> &WorkspaceDirectoryPatch {
        &self.patch
    }

    /// What was saved when the caller decided.
    #[must_use]
    pub fn observed_sources(&self) -> &[SavedSource] {
        &self.observed_sources
    }

    /// The directories this run was launched with.
    #[must_use]
    pub fn command_line_directories(&self) -> &[DurablePath] {
        &self.command_line_directories
    }
}

/// Whether a saved credential choice is being left alone, set, or removed.
///
/// One value cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialSourcePatch {
    /// Leave whatever is stored.
    #[default]
    Unchanged,
    /// Store this choice.
    Set(CredentialSource),
    /// Remove the key, so resolution goes back to plain precedence.
    Clear,
}

/// Which provider a model preference is stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPreferencePatch {
    /// The provider the model is reached through.
    pub provider: ProviderId,
    /// The model selected on that provider.
    pub model: SettingsModel,
}

impl ModelPreferencePatch {
    /// Wraps a provider and model name a settings file can hold.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::Model`] when the name is not one a file can hold.
    pub fn new(provider: ProviderId, model: impl Into<String>) -> Result<Self, InvalidFieldError> {
        Ok(Self {
            provider,
            model: SettingsModel::new(model)?,
        })
    }
}

/// A change to the settings that follow a person across workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserSettingsPatch {
    /// Which provider new turns are routed through.
    pub provider: Option<ProviderId>,
    /// The model new turns run on, on the provider it is stored under.
    pub model_preference: Option<ModelPreferencePatch>,
    /// What the runtime asks before it acts.
    pub permission_mode: Option<PermissionMode>,
    /// Which credential the runtime signs in with.
    pub credential_source: CredentialSourcePatch,
    /// Whether the person has been told what the unrestricted mode does.
    pub yolo_acknowledged: Option<bool>,
    /// How hard the model is asked to think.
    pub effort: Option<ReasoningEffort>,
    /// Whether faster inference is asked for.
    pub fast_mode: Option<bool>,
    /// Whether the slash menu groups its commands.
    pub slash_menu_categories: Option<bool>,
    /// Whether a group of tool calls is shown as one line.
    pub collapse_tool_calls: Option<bool>,
    /// Which channel upgrades are taken from.
    pub update_channel: Option<Channel>,
    /// Whether a new session replays what the last one showed.
    pub startup_scrollback: Option<bool>,
    /// Whether typed prompts are remembered between sessions.
    pub prompt_history_enabled: Option<bool>,
    /// Whether one statusline line is shown.
    pub statusline_item: Option<StatuslineItemPatch>,
    /// Whether the runtime names a session from its first prompt.
    pub session_titles: Option<bool>,
    /// Whether the runtime says something when a turn ends.
    pub notification_turn_end: Option<bool>,
    /// Whether the runtime says something when it needs an answer.
    pub notification_attention_required: Option<bool>,
    /// Whether the runtime says as much as it can.
    pub notification_max: Option<bool>,
}

impl UserSettingsPatch {
    /// Whether this asks for nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Which settings file a change lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsScope {
    /// The one that follows the person.
    User,
    /// The one that stays with the workspace.
    Local,
}

impl SettingsScope {
    /// The word a trace line names this with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Local => "local",
        }
    }
}

/// Whether a change takes effect before or after it is written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationMode {
    /// Write first, and only act once the file agrees.
    ///
    /// What is being changed is what the runtime is allowed to do, or what it keeps
    /// about the person. Acting on it before the file holds it would mean a
    /// crash leaves the run doing something nobody can see it was told to do.
    CommitFirst,
    /// Act first, and write it down after.
    ///
    /// A preference that fails to save is still a preference this run should
    /// honour, so the person is not made to type it twice.
    RuntimeFirst,
}

impl MutationMode {
    /// The word a trace line names this with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CommitFirst => "commit_first",
            Self::RuntimeFirst => "runtime_first",
        }
    }
}

/// Any one change to the durable settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsMutation {
    /// A change to what follows the person.
    User(UserSettingsPatch),
    /// A validated preference from the restricted configuration surface.
    ConfigSetting(crate::settings_registry::ConfigSettingMutation),
    /// A change to a workspace's additional directories.
    WorkspaceDirectory(WorkspaceDirectoryMutation),
    /// A change to the saved permission rules.
    Permission(PermissionMutation),
    /// A change to which workspace MCP servers are trusted.
    ProjectMcp(ProjectMcpMutation),
    /// A change to which workspace language servers are trusted.
    LanguageServerTrust(LanguageServerTrustMutation),
}

impl SettingsMutation {
    /// The word a trace line names this kind of change with.
    #[must_use]
    pub const fn operation(&self) -> &'static str {
        match self {
            Self::User(_) => "user_patch",
            Self::ConfigSetting(_) => "config_setting_patch",
            Self::WorkspaceDirectory(_) => "workspace_directory_patch",
            Self::Permission(_) => "permission_patch",
            Self::ProjectMcp(_) => "project_mcp_patch",
            Self::LanguageServerTrust(_) => "language_server_trust_patch",
        }
    }

    /// Which settings file it lands in.
    #[must_use]
    pub const fn scope(&self) -> SettingsScope {
        match self {
            Self::User(_) | Self::ConfigSetting(_) => SettingsScope::User,
            Self::WorkspaceDirectory(_) => SettingsScope::Local,
            Self::Permission(mutation) => mutation.scope.settings_scope(),
            Self::ProjectMcp(_) | Self::LanguageServerTrust(_) => SettingsScope::Local,
        }
    }

    /// Whether it takes effect before or after it is written down.
    #[must_use]
    pub const fn mutation_mode(&self) -> MutationMode {
        match self {
            Self::User(patch) => {
                if patch.prompt_history_enabled.is_some() {
                    MutationMode::CommitFirst
                } else {
                    MutationMode::RuntimeFirst
                }
            }
            Self::ConfigSetting(_)
            | Self::WorkspaceDirectory(_)
            | Self::Permission(_)
            | Self::ProjectMcp(_)
            | Self::LanguageServerTrust(_) => MutationMode::CommitFirst,
        }
    }

    /// Whether it asks for nothing.
    ///
    /// A directory or permission change always asks for something: there is no
    /// way to spell one that names no directory and no rule.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::User(patch) => patch.is_empty(),
            Self::ConfigSetting(_)
            | Self::WorkspaceDirectory(_)
            | Self::Permission(_)
            | Self::ProjectMcp(_)
            | Self::LanguageServerTrust(_) => false,
        }
    }
}

#[cfg(test)]
mod tests;
