//! Whether a settings file the runtime is about to write is one the runtime can read back.

use serde_json::{Map, Value};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_mcp::project_config::parse_choices;
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_types::{Channel, CredentialSource, ProviderId, ReasoningEffort};
use trogonai_harness_workspace::MAX_ADDITIONAL_DIRECTORIES;

use crate::context_limits::{ContextLimitError, parse_json_object};
use crate::settings_patch::{
    DurablePath, InvalidFieldError, SettingsModel, SettingsMutation, StatuslineItem, WorkspaceDirectoryPatch,
};

mod constants;
pub use constants::MAX_SETTINGS_BYTES;
use constants::{BOOLEAN_KEYS, DIRECTORIES_KEY, PROMPT_HISTORY_KEY, STATUSLINE_KEY, WORKSPACES_KEY};

/// Why a settings file the runtime was about to write would not have loaded.
///
/// They are kept apart because a refused change is reported to the person who asked for it, and
/// the file they have to go fix is easier to fix when something says which key in it is the
/// problem.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CandidateError {
    /// The bytes are not JSON.
    #[error("a settings file holds JSON, and this does not parse: {0}")]
    NotJson(String),
    /// The document is not an object.
    #[error("a settings file holds an object")]
    NotAnObject,
    /// A model name is not one a settings file can hold.
    #[error(transparent)]
    Model(#[from] InvalidFieldError),
    /// A key that holds one of a fixed set of words holds something else.
    #[error("`{key}` in a settings file does not hold {holding}")]
    NotOneOf {
        /// The key.
        key: &'static str,
        /// What it holds, as JSON.
        holding: String,
    },
    /// A key that holds true or false holds something else.
    #[error("`{key}` in a settings file holds true or false")]
    NotABoolean {
        /// The key.
        key: &'static str,
    },
    /// A key that holds a whole number holds something else.
    #[error("`{key}` in a settings file holds a whole number that is not negative")]
    NotAWholeNumber {
        /// The key.
        key: &'static str,
    },
    /// A number is below the least the runtime accepts there.
    #[error("`{key}` in a settings file holds at least {least}, and this holds {holding}")]
    Below {
        /// The key.
        key: &'static str,
        /// What it holds.
        holding: i64,
        /// The least the runtime accepts.
        least: i64,
    },
    /// The context limits do not read.
    #[error(transparent)]
    ContextLimits(#[from] ContextLimitError),
    /// The gateway provider order does not read.
    #[error("`provider_order` in a settings file: {0}")]
    ProviderOrder(String),
    /// A key that holds an object holds something else.
    #[error("`{key}` in a settings file holds an object")]
    NotAContainer {
        /// The key.
        key: &'static str,
    },
    /// A key that holds a list holds something else.
    #[error("`{key}` in a settings file holds a list")]
    NotAList {
        /// The key.
        key: &'static str,
    },
    /// More directories are saved than the runtime tracks.
    #[error(
        "a workspace reaches at most {MAX_ADDITIONAL_DIRECTORIES} additional directories, and this saves {holding}"
    )]
    TooManyDirectories {
        /// How many are saved.
        holding: usize,
    },
    /// A saved directory is not an absolute path.
    #[error("`{0}` is saved as an additional directory, and it is not an absolute path")]
    NotADirectory(String),
    /// A directory is saved twice.
    #[error("`{0}` is saved as an additional directory twice")]
    DirectoryTwice(String),
    /// The workspace the change is about is not in the file.
    #[error("the change is about `{0}`, and the settings file says nothing about it")]
    WorkspaceMissing(String),
    /// The workspace the change is about is not an object.
    #[error("`{0}` in the settings file holds an object")]
    WorkspaceNotAnObject(String),
}

/// Whether a leftover copy of a user container may be something other than an
/// object.
///
/// A workspace section is allowed to hold nonsense under `prompt_history` and `statusLine`
/// because nothing reads them there any more, and refusing the file would strand a person
/// behind a key they were told to stop using.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserContainers {
    /// Where they are read, so they have to be objects.
    Read,
    /// Where they are only left over, so anything may sit there.
    Ignored,
}

/// Whether the candidate the runtime assembled is one the next run can load.
///
/// The whole document is checked, and so is the workspace section the change is
/// about, because a change to one workspace is written into a file whose other
/// sections somebody may have hand-edited since it was last read.
///
/// # Errors
///
/// Returns [`CandidateError`] naming the first key that would not have loaded.
pub fn validate_candidate(bytes: &str, mutation: &SettingsMutation) -> Result<(), CandidateError> {
    let root: Value = serde_json::from_str(bytes).map_err(|error| CandidateError::NotJson(error.to_string()))?;
    let root = root.as_object().ok_or(CandidateError::NotAnObject)?;
    validate_known_settings(root, UserContainers::Read)?;

    let workspace_root = match mutation {
        SettingsMutation::User(_) | SettingsMutation::ConfigSetting(_) => return Ok(()),
        SettingsMutation::WorkspaceDirectory(mutation) => mutation.workspace_root(),
        SettingsMutation::Permission(mutation) => match mutation.scope.workspace_root() {
            Some(workspace_root) => workspace_root,
            None => return Ok(()),
        },
        SettingsMutation::ProjectMcp(mutation) => mutation.workspace_root(),
        SettingsMutation::LanguageServerTrust(mutation) => mutation.workspace_root(),
    };

    let Some(section) = section_being_changed(root, workspace_root, may_be_absent(mutation))? else {
        return Ok(());
    };
    validate_known_settings(section, UserContainers::Ignored)?;
    if matches!(mutation, SettingsMutation::LanguageServerTrust(_)) {
        crate::language_servers::LanguageServerApprovals::parse(section)
            .map_err(|_| CandidateError::WorkspaceNotAnObject(workspace_root.as_str().to_owned()))?;
    }
    if matches!(mutation, SettingsMutation::ProjectMcp(_)) {
        let mut diagnostics = Vec::new();
        parse_choices(Some(&Value::Object(section.clone())), &mut diagnostics)
            .map_err(|_| CandidateError::WorkspaceNotAnObject(workspace_root.as_str().to_owned()))?;
    }
    Ok(())
}

/// The workspace section a change is about, when the file has to hold one.
///
/// A change that only takes something away is content to find nothing there:
/// there is nothing to take away, and saying so is not a reason to refuse the
/// file.
fn section_being_changed<'a>(
    root: &'a Map<String, Value>,
    workspace_root: &DurablePath,
    may_be_absent: bool,
) -> Result<Option<&'a Map<String, Value>>, CandidateError> {
    let missing = || {
        if may_be_absent {
            Ok(None)
        } else {
            Err(CandidateError::WorkspaceMissing(workspace_root.as_str().to_owned()))
        }
    };

    let Some(workspaces) = root.get(WORKSPACES_KEY) else {
        return missing();
    };
    let workspaces = workspaces
        .as_object()
        .ok_or(CandidateError::NotAContainer { key: WORKSPACES_KEY })?;
    let Some(section) = workspaces.get(workspace_root.as_str()) else {
        return missing();
    };
    section
        .as_object()
        .ok_or_else(|| CandidateError::WorkspaceNotAnObject(workspace_root.as_str().to_owned()))
        .map(Some)
}

/// Whether the change is one that can leave the workspace unmentioned.
fn may_be_absent(mutation: &SettingsMutation) -> bool {
    match mutation {
        SettingsMutation::WorkspaceDirectory(mutation) => !matches!(mutation.patch(), WorkspaceDirectoryPatch::Add(_)),
        SettingsMutation::ProjectMcp(mutation) => {
            matches!(
                mutation.action(),
                trogonai_harness_mcp::project_config::ProjectMcpAction::Reset
            )
        }
        SettingsMutation::LanguageServerTrust(mutation) => matches!(
            mutation.action(),
            crate::settings_patch::LanguageServerTrustAction::Forget { .. }
        ),
        _ => false,
    }
}

/// Whether every key the runtime knows how to read holds what the runtime will read it as.
///
/// A key the runtime does not know is left alone: a settings file belongs to the person,
/// and something the runtime has never heard of is not a reason to refuse to save what
/// they asked for.
fn validate_known_settings(object: &Map<String, Value>, containers: UserContainers) -> Result<(), CandidateError> {
    if let Some(value) = object.get("model") {
        SettingsModel::new(text(value, "model")?)?;
    }
    if let Some(value) = object.get("provider") {
        let raw = value.as_str().unwrap_or_default();
        if ProviderId::parse(raw).is_none() {
            return Err(not_one_of("provider", value));
        }
    }
    if let Some(value) = object.get("models") {
        let models = value
            .as_object()
            .ok_or(CandidateError::NotAContainer { key: "models" })?;
        for (key, model_value) in models {
            let provider = ProviderId::parse(key).ok_or_else(|| CandidateError::NotOneOf {
                key: "models",
                holding: key.clone(),
            })?;
            if key != provider.label() {
                return Err(CandidateError::NotOneOf {
                    key: "models",
                    holding: key.clone(),
                });
            }
            if !model_value.is_string() {
                return Err(CandidateError::NotOneOf {
                    key: "models",
                    holding: model_value.to_string(),
                });
            }
            SettingsModel::new(model_value.as_str().unwrap_or_default())?;
        }
    }
    if let Some(value) = object.get("permission_mode") {
        let raw = value.as_str().unwrap_or_default();
        if !names_a_permission_mode(raw) {
            return Err(not_one_of("permission_mode", value));
        }
    }
    if let Some(value) = object.get("credential_source")
        && value
            .as_str()
            .and_then(|raw| raw.parse::<CredentialSource>().ok())
            .is_none()
    {
        return Err(not_one_of("credential_source", value));
    }
    if let Some(value) = object.get("theme")
        && !value.is_string()
    {
        return Err(not_one_of("theme", value));
    }
    if let Some(value) = object.get("max_agent_steps") {
        at_least("max_agent_steps", value, 0)?;
    }
    if let Some(value) = object.get("max_subagent_steps") {
        at_least("max_subagent_steps", value, 0)?;
    }
    if let Some(value) = object.get("max_turn_tokens") {
        at_least("max_turn_tokens", value, 0)?;
    }
    if let Some(value) = object.get("max_running_subagents") {
        at_least("max_running_subagents", value, 0)?;
    }
    if let Some(value) = object.get("max_session_tokens") {
        at_least("max_session_tokens", value, 0)?;
    }
    if let Some(value) = object.get("max_tool_result_bytes") {
        at_least(
            "max_tool_result_bytes",
            value,
            i64::try_from(OutputLimit::MIN_CONFIGURED_BYTES).unwrap_or(i64::MAX),
        )?;
    }
    if let Some(value) = object.get("skill_match_fuzzy") {
        boolean(value, "skill_match_fuzzy")?;
    }
    if let Some(value) = object.get("context_limits") {
        parse_json_object(value)?;
    }
    if let Some(value) = object.get("provider_order") {
        crate::settings_parse::read_provider_order(value)
            .map_err(|error| CandidateError::ProviderOrder(error.to_string()))?;
    }
    for key in BOOLEAN_KEYS {
        if let Some(value) = object.get(key) {
            boolean(value, key)?;
        }
    }
    if let Some(value) = object.get("update_channel")
        && value.as_str().and_then(Channel::parse).is_none()
    {
        return Err(not_one_of("update_channel", value));
    }
    if let Some(value) = object.get("effort")
        && !value.is_null()
        && value
            .as_str()
            .and_then(|raw| raw.parse::<ReasoningEffort>().ok())
            .is_none()
    {
        return Err(not_one_of("effort", value));
    }
    if let Some(value) = object.get(DIRECTORIES_KEY) {
        validate_saved_directories(value)?;
    }
    if let Some(value) = object.get(PROMPT_HISTORY_KEY) {
        validate_container(value, PROMPT_HISTORY_KEY, &["enabled"], containers)?;
    }
    for key in [STATUSLINE_KEY, "status_line"] {
        if let Some(value) = object.get(key) {
            let mut items = vec![StatuslineItem::Context.label(), StatuslineItem::Session.label()];
            if containers == UserContainers::Read {
                items.push(StatuslineItem::Workspace.label());
                items.push(StatuslineItem::Plan.label());
            }
            validate_container(value, key, &items, containers)?;
        }
    }
    for key in ["notifications", "sound"] {
        if let Some(value) = object.get(key) {
            validate_container(value, key, &["turn_end", "attention_required", "max"], containers)?;
        }
    }
    Ok(())
}

/// Whether a container the runtime reads holds what the runtime reads out of it.
fn validate_container(
    value: &Value,
    key: &'static str,
    leaves: &[&str],
    containers: UserContainers,
) -> Result<(), CandidateError> {
    let Some(object) = value.as_object() else {
        if containers == UserContainers::Ignored {
            return Ok(());
        }
        return Err(CandidateError::NotAContainer { key });
    };
    for leaf in leaves {
        if let Some(leaf) = object.get(*leaf)
            && !leaf.is_boolean()
        {
            return Err(CandidateError::NotABoolean { key });
        }
    }
    Ok(())
}

/// Whether the saved directories are absolute paths, each named once.
fn validate_saved_directories(value: &Value) -> Result<(), CandidateError> {
    let saved = value
        .as_array()
        .ok_or(CandidateError::NotAList { key: DIRECTORIES_KEY })?;
    if saved.len() > MAX_ADDITIONAL_DIRECTORIES {
        return Err(CandidateError::TooManyDirectories { holding: saved.len() });
    }
    for (index, entry) in saved.iter().enumerate() {
        let path = entry
            .as_str()
            .ok_or_else(|| CandidateError::NotADirectory(entry.to_string()))?;
        DurablePath::check(std::path::Path::new(path)).map_err(|_| CandidateError::NotADirectory(path.to_owned()))?;
        if saved[..index].iter().any(|earlier| earlier.as_str() == Some(path)) {
            return Err(CandidateError::DirectoryTwice(path.to_owned()));
        }
    }
    Ok(())
}

/// Whether this is one of the three modes, however it is capitalized.
fn names_a_permission_mode(raw: &str) -> bool {
    PermissionMode::parse(raw).is_some()
}

/// The text a key holds.
fn text<'a>(value: &'a Value, key: &'static str) -> Result<&'a str, CandidateError> {
    value.as_str().ok_or_else(|| not_one_of(key, value))
}

/// Refuses a key that does not hold one of the words the runtime knows.
fn not_one_of(key: &'static str, value: &Value) -> CandidateError {
    CandidateError::NotOneOf {
        key,
        holding: value.to_string(),
    }
}

/// Refuses a key that does not hold true or false.
fn boolean(value: &Value, key: &'static str) -> Result<(), CandidateError> {
    if value.is_boolean() {
        return Ok(());
    }
    Err(CandidateError::NotABoolean { key })
}

/// Refuses a key that does not hold a whole number at or above a floor.
fn at_least(key: &'static str, value: &Value, least: i64) -> Result<(), CandidateError> {
    let holding = value.as_i64().ok_or(CandidateError::NotAWholeNumber { key })?;
    if holding < least {
        return Err(CandidateError::Below { key, holding, least });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
