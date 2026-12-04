//! Loading a configured MCP runtime from profile and workspace sources.

use std::path::Path;

use thiserror::Error;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_text::TerminalSafe;

use crate::config_file::{ProfileParseResult, profile_config_failure_name};
use crate::config_store::{StoreError, load_profile_document_from_path};
use crate::contract::{ConfigScope, ProfileConfigDiagnostic, ProfileConfigError, ServerConfig};
use crate::elicitation::Capabilities;
use crate::health::{ConfigurationIssue, ConfiguredServerSnapshot, LocalConfigInspection, LocalConfigSnapshot};
use crate::project_config::{
    ProjectMcpChoiceLoad, WorkspaceDiagnostic, authority_names, merge_native, render_workspace_diagnostic,
};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::roster::servers_from_configs;
use crate::server_runtime::runtime::{AddRuntimeServerError, McpRuntime};
use crate::startup_admission::Phase;
use crate::workspace_config::{WorkspaceLoadError, load as load_workspace};

mod constants;
use constants::CONFIGURED_NAME_ECHO_LIMIT;

/// Why a configured runtime could not be loaded.
#[derive(Debug, Error)]
pub enum LoadRuntimeError {
    /// The profile document could not be read.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The workspace configuration could not be read.
    #[error(transparent)]
    Workspace(#[from] WorkspaceLoadError),
    /// A configured server could not join the runtime roster.
    #[error(transparent)]
    Runtime(#[from] AddRuntimeServerError),
}

/// Whether saved project MCP choices were supplied by the caller.
#[derive(Debug, Clone)]
pub enum ChoiceLoadInput {
    /// Choices read from the settings store.
    Loaded(ProjectMcpChoiceLoad),
    /// The settings store could not answer; profile-only loading continues.
    Unavailable,
}

/// Captures workspace identities without starting servers or expanding templates.
///
/// # Errors
///
/// Returns a configuration load error when the host cannot read either source.
pub async fn capture_workspace_approval(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    profile_path: &Path,
    workspace_root: &Path,
) -> Result<crate::project_config::ProjectMcpApprovalSnapshot, LoadRuntimeError> {
    let primary = load_profile_document_from_path(files, profile_path).await?;
    let workspace = load_workspace(
        files,
        environment,
        workspace_root,
        ConfigScope::Workspace,
        crate::project_config::ProjectMcpChoices::default(),
    )
    .await?;
    let names = workspace.configs.into_iter().filter_map(|config| {
        if primary.configs.iter().any(|server| server.name == config.name) {
            None
        } else {
            trogonai_harness_types::McpServerId::new(config.name).ok()
        }
    });
    Ok(crate::project_config::ProjectMcpApprovalSnapshot::new(names))
}

/// Turns configured servers into the runtime a surface holds.
///
/// A profile that names no servers has nothing to run.
///
/// # Errors
///
/// [`AddRuntimeServerError`] when a configuration is inconsistent.
pub fn runtime_from_configs(
    configs: Vec<McpServerConfig>,
    elicitation: Capabilities,
) -> Result<Option<McpRuntime>, AddRuntimeServerError> {
    let Some(servers) = servers_from_configs(configs).map_err(AddRuntimeServerError::Config)? else {
        return Ok(None);
    };
    let mut runtime = McpRuntime::new(elicitation);
    runtime.servers = servers;
    Ok(Some(runtime))
}

/// Loads profile and workspace configuration into one runtime.
///
/// When `profile_path` is absent, no profile servers are read.
///
/// # Errors
///
/// [`LoadRuntimeError`] when profile or workspace configuration cannot be read,
/// or when a server could not join the roster.
/// Loads native transport state without installing a surface-local notification sink.
///
/// # Errors
/// Returns the same configuration errors as [`load_runtime`].
pub async fn load_transport_runtime(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    profile_path: Option<&Path>,
    workspace_root: &Path,
    choice_load: ChoiceLoadInput,
    elicitation: Capabilities,
) -> Result<Option<crate::server_runtime::runtime::McpTransportRuntime>, LoadRuntimeError> {
    load_runtime(
        files,
        environment,
        profile_path,
        workspace_root,
        choice_load,
        elicitation,
    )
    .await
    .map(|runtime| runtime.map(McpRuntime::into_transport))
}

/// Loads a surface-local runtime, retaining the legacy completion sink API.
///
/// # Errors
/// Returns configuration and server-roster errors.
pub async fn load_runtime(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    profile_path: Option<&Path>,
    workspace_root: &Path,
    choice_load: ChoiceLoadInput,
    elicitation: Capabilities,
) -> Result<Option<McpRuntime>, LoadRuntimeError> {
    let profile = match profile_path {
        Some(path) => load_profile_document_from_path(files, path).await?.configs,
        None => Vec::new(),
    };

    let ChoiceLoadInput::Loaded(choice_load) = choice_load else {
        return Ok(runtime_from_configs(profile, elicitation)?);
    };

    let workspace = load_workspace(
        files,
        environment,
        workspace_root,
        ConfigScope::Workspace,
        choice_load.choices,
    )
    .await?;
    let configs = merge_native(profile, workspace.configs);
    let mut runtime = match runtime_from_configs(configs, elicitation)? {
        Some(runtime) => runtime,
        None if workspace.diagnostics.is_empty() => return Ok(None),
        None => McpRuntime::new(elicitation),
    };
    let mut diagnostics = workspace.diagnostics;
    runtime.take_workspace_diagnostics(&mut diagnostics);
    Ok(Some(runtime))
}

/// Returns workspace server names that would connect with saved choices applied.
///
/// When choices are unavailable, the answer is empty rather than an error.
///
/// # Errors
///
/// [`WorkspaceLoadError`] when the workspace file cannot be read.
pub async fn preview_native_workspace_authority(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    workspace_root: &Path,
    choice_load: ChoiceLoadInput,
) -> Result<Vec<String>, WorkspaceLoadError> {
    let ChoiceLoadInput::Loaded(choice_load) = choice_load else {
        return Ok(Vec::new());
    };
    let workspace = load_workspace(
        files,
        environment,
        workspace_root,
        ConfigScope::Workspace,
        choice_load.choices,
    )
    .await?;
    Ok(authority_names(&workspace.configs, Phase::All))
}

/// Reads every configured server under a workspace root without connecting.
pub async fn inspect_local_config(
    files: &dyn FileSystem,
    environment: &dyn Environment,
    profile_path: Option<&Path>,
    workspace_root: &Path,
    choice_load: ChoiceLoadInput,
) -> LocalConfigInspection {
    let (profile, profile_diagnostic) = match profile_path {
        Some(path) => match load_profile_document_from_path(files, path).await {
            Ok(document) => {
                let diagnostic = profile_diagnostic_from_document(&document);
                (document.configs, diagnostic)
            }
            Err(error) => {
                let (diagnostic, inspection_error) = profile_failure_from_store_error(error);
                return empty_local_inspection(diagnostic, inspection_error);
            }
        },
        None => (Vec::new(), ProfileConfigDiagnostic::Clear),
    };

    let ChoiceLoadInput::Loaded(choice_load) = choice_load else {
        return local_inspection_from_configs(profile, Vec::new(), profile_diagnostic, None);
    };

    let workspace = match load_workspace(
        files,
        environment,
        workspace_root,
        ConfigScope::Workspace,
        choice_load.choices,
    )
    .await
    {
        Ok(workspace) => workspace,
        Err(error) => {
            return empty_local_inspection(profile_diagnostic, Some(error.to_string()));
        }
    };
    let configs = merge_native(profile, workspace.configs);
    local_inspection_from_configs(configs, workspace.diagnostics, profile_diagnostic, None)
}

/// Builds a local inspection from merged configuration and parse diagnostics.
#[must_use]
pub fn local_inspection_from_configs(
    configs: Vec<ServerConfig>,
    diagnostics: Vec<WorkspaceDiagnostic>,
    profile_diagnostic: ProfileConfigDiagnostic,
    inspection_error: Option<String>,
) -> LocalConfigInspection {
    LocalConfigInspection {
        profile_diagnostic,
        snapshot: LocalConfigSnapshot {
            servers: configs
                .into_iter()
                .map(|config| ConfiguredServerSnapshot {
                    configured_name: TerminalSafe::encode(config.name.as_bytes(), CONFIGURED_NAME_ECHO_LIMIT)
                        .into_string(),
                    source: config.source,
                    scope: config.scope,
                    workspace_admission: config.workspace_admission,
                    required: config.required,
                    transport: config.transport,
                })
                .collect(),
            configuration_issues: diagnostics
                .into_iter()
                .map(|diagnostic| ConfigurationIssue {
                    message: render_workspace_diagnostic(&diagnostic),
                })
                .collect(),
        },
        inspection_error,
    }
}

/// Returns an empty inspection when workspace configuration cannot be read.
#[must_use]
pub fn empty_local_inspection(
    profile_diagnostic: ProfileConfigDiagnostic,
    inspection_error: Option<String>,
) -> LocalConfigInspection {
    local_inspection_from_configs(Vec::new(), Vec::new(), profile_diagnostic, inspection_error)
}

fn profile_diagnostic_from_document(document: &ProfileParseResult) -> ProfileConfigDiagnostic {
    match &document.diagnostic {
        Some(warning) => ProfileConfigDiagnostic::Warning(warning.clone()),
        None => ProfileConfigDiagnostic::Clear,
    }
}

fn profile_failure_from_store_error(error: StoreError) -> (ProfileConfigDiagnostic, Option<String>) {
    match error {
        StoreError::Config(config_error) => {
            let name = profile_config_failure_name(config_error);
            (
                ProfileConfigDiagnostic::Failed(ProfileConfigError::new(name)),
                Some(name.to_owned()),
            )
        }
        other => {
            let message = other.to_string();
            (
                ProfileConfigDiagnostic::Failed(ProfileConfigError::new(&message)),
                Some(message),
            )
        }
    }
}

#[cfg(test)]
mod tests;
