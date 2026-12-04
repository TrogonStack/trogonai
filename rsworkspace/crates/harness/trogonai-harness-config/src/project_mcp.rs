//! Reading saved workspace MCP trust choices.

use std::path::Path;

use serde_json::Value;
use trogonai_harness_host::Environment;
use trogonai_harness_mcp::project_config::{ProjectMcpChoices, WorkspaceDiagnostic, parse_choices};

use crate::paths::ConfigPaths;
use crate::settings_store::{PrimaryLoad, Store, StoreError};

/// Project-scoped trust mutation the settings store understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectMcpAction {
    /// Approves one workspace server.
    Approve(String),
    /// Rejects one workspace server.
    Reject(String),
    /// Approves every pending workspace server.
    ApproveAll,
    /// Clears saved project MCP choices.
    Reset,
}

/// Outcome of a project MCP settings mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMcpMutationOutcome {
    /// The on-disk choices already matched the request.
    Unchanged,
    /// Settings changed and may require MCP reload or authority reduction.
    Committed {
        /// Whether live MCP authority must be retired before reconnecting.
        authority_reduced: bool,
    },
}

/// Why saved project MCP choices could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadProjectMcpChoicesError {
    /// The settings store could not answer.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The settings file is there and is not settings.
    #[error("the settings file is not a settings file")]
    InvalidFormat,
    /// The settings file is longer than any settings file the runtime writes.
    #[error(
        "a settings file holds at most {} bytes",
        crate::settings_validation::MAX_SETTINGS_BYTES
    )]
    TooLarge,
}

/// Saved workspace MCP choices and any diagnostics from reading them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectMcpChoiceLoad {
    /// The choices the settings file states.
    pub choices: ProjectMcpChoices,
    /// Problems that did not stop the rest of the file from being read.
    pub diagnostics: Vec<WorkspaceDiagnostic>,
}

/// Reads saved project MCP choices for one workspace out of an open store.
///
/// # Errors
///
/// [`LoadProjectMcpChoicesError`] when the settings file cannot be read.
pub async fn load_project_mcp_choices_from_store(
    store: &Store,
    workspace_root: &Path,
) -> Result<ProjectMcpChoiceLoad, LoadProjectMcpChoicesError> {
    let paths = ConfigPaths::without_home(workspace_root).map_err(|_| LoadProjectMcpChoicesError::InvalidFormat)?;
    load_project_mcp_choices_with_key(store, paths.workspace_root()).await
}

/// Reads saved project MCP choices when the environment may name a home directory.
///
/// When `HOME` names no profile home, the answer is empty rather than an
/// error. When it does, `store` must be the profile store open on that home.
pub async fn load_project_mcp_choices(
    environment: &dyn Environment,
    store: &Store,
    workspace_root: &Path,
) -> Result<ProjectMcpChoiceLoad, LoadProjectMcpChoicesError> {
    if trogonai_harness_host::selected_profile(environment)
        .map_err(|_| LoadProjectMcpChoicesError::InvalidFormat)?
        .is_none()
    {
        return Ok(ProjectMcpChoiceLoad::default());
    }
    load_project_mcp_choices_from_store(store, workspace_root).await
}

async fn load_project_mcp_choices_with_key(
    store: &Store,
    workspace_key: &Path,
) -> Result<ProjectMcpChoiceLoad, LoadProjectMcpChoicesError> {
    let bytes = match store.load_primary().await? {
        PrimaryLoad::Absent => return Ok(ProjectMcpChoiceLoad::default()),
        PrimaryLoad::Invalid => return Err(LoadProjectMcpChoicesError::InvalidFormat),
        PrimaryLoad::Oversized => return Err(LoadProjectMcpChoicesError::TooLarge),
        PrimaryLoad::Valid(bytes) => bytes,
    };
    let root: Value = serde_json::from_slice(&bytes).map_err(|_| LoadProjectMcpChoicesError::InvalidFormat)?;
    let root = root.as_object().ok_or(LoadProjectMcpChoicesError::InvalidFormat)?;
    let workspaces = match root.get("workspaces") {
        None => return Ok(ProjectMcpChoiceLoad::default()),
        Some(value) => value.as_object().ok_or(LoadProjectMcpChoicesError::InvalidFormat)?,
    };
    let workspace_key = workspace_key
        .to_str()
        .ok_or(LoadProjectMcpChoicesError::InvalidFormat)?;
    let workspace = match workspaces.get(workspace_key) {
        None => return Ok(ProjectMcpChoiceLoad::default()),
        Some(value) => value,
    };

    let mut diagnostics = Vec::new();
    let choices =
        parse_choices(Some(workspace), &mut diagnostics).map_err(|_| LoadProjectMcpChoicesError::InvalidFormat)?;
    Ok(ProjectMcpChoiceLoad { choices, diagnostics })
}

#[cfg(test)]
mod tests;
