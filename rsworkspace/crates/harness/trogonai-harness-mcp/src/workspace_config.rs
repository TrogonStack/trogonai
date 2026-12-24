//! Reading a workspace `.mcp.json` from disk.

use std::path::{Path, PathBuf};

use thiserror::Error;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::{FileSystem, FsError};

use crate::contract::ConfigScope;
use crate::project_config::{
    ProjectMcpChoices, WorkspaceDiagnostic, WorkspaceDiagnosticCause, WorkspaceParseResult,
    expand_approved_workspace_configs, parse_workspace_json,
};

mod constants;
use constants::MAX_CONFIG_BYTES;

/// Why a workspace configuration could not be loaded.
#[derive(Debug, Error)]
pub enum WorkspaceLoadError {
    /// The host could not read the file.
    #[error(transparent)]
    File(#[from] FsError),
}

/// Reads `.mcp.json` under `workspace_root` when it exists.
///
/// A missing workspace root, a missing file, or an empty directory answers as
/// no servers rather than a failure. A file that exists but cannot be read
/// cleanly produces one invalid-entry diagnostic instead of aborting the
/// caller.
///
/// # Errors
///
/// [`WorkspaceLoadError::File`] when the host reports an error other than
/// "not found".
pub async fn load(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    workspace_root: &Path,
    scope: ConfigScope,
    choices: ProjectMcpChoices,
) -> Result<WorkspaceParseResult, WorkspaceLoadError> {
    let path = workspace_config_path(workspace_root);
    let bytes = match files.read_prefix(&path, MAX_CONFIG_BYTES).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Ok(WorkspaceParseResult::default()),
        Err(error) => return Err(error.into()),
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return Ok(invalid_result()),
    };
    let mut result = parse_workspace_json(&text, scope, &choices);
    if !result
        .configs
        .iter()
        .any(|config| config.workspace_admission == Some(crate::contract::WorkspaceAdmission::Approved))
    {
        return Ok(result);
    }
    expand_approved_workspace_configs(&mut result, environment);
    Ok(result)
}

fn workspace_config_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".mcp.json")
}

fn invalid_result() -> WorkspaceParseResult {
    WorkspaceParseResult {
        diagnostics: vec![WorkspaceDiagnostic {
            server_name: None,
            environment_variable: None,
            environment_field: None,
            cause: WorkspaceDiagnosticCause::InvalidEntry,
        }],
        ..WorkspaceParseResult::default()
    }
}

#[cfg(test)]
mod tests;
