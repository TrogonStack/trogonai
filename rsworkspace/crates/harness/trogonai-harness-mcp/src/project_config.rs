//! Workspace MCP configuration helpers.

use serde_json::Value;
use trogonai_harness_host::env::Environment;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::McpServerId;

use crate::config_file::{ServerEntryPolicy, parse_server_entry_with_policy};
use crate::contract::{ConfigScope, ConfigSource, ServerConfig, WorkspaceAdmission};
use crate::endpoint::validate_static_headers;
use crate::server_runtime::catalog::McpServerConfig;
use crate::startup_admission::{Decision, Phase, decide};

mod constants;
pub use constants::{DISABLED_SERVERS_KEY, ENABLE_ALL_KEY, ENABLED_SERVERS_KEY};
use constants::{
    MAX_EXPANDED_WORKSPACE_TOTAL_BYTES, MAX_EXPANDED_WORKSPACE_VALUE_BYTES, MAX_RENDERED_ENVIRONMENT_NAME_BYTES,
    MAX_RENDERED_SERVER_NAME_BYTES,
};

/// Why saved project MCP choices could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidProjectMcpChoicesError {
    /// The workspace settings object was not shaped as expected.
    #[error("invalid project MCP choices")]
    InvalidShape,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type InvalidProjectMcpChoices = InvalidProjectMcpChoicesError;

/// One project-scoped trust change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectMcpAction {
    /// Approves one workspace server by name.
    Approve(String),
    /// Rejects one workspace server by name.
    Reject(String),
    /// Approves the workspace servers captured for this action.
    ApproveAll(ProjectMcpApprovalSnapshot),
    /// Clears saved project MCP choices.
    Reset,
}

/// Server identities present when a bulk approval was requested.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectMcpApprovalSnapshot {
    names: Vec<McpServerId>,
}

impl ProjectMcpApprovalSnapshot {
    /// Captures distinct identities without extending trust to future names.
    #[must_use]
    pub fn new(names: impl IntoIterator<Item = McpServerId>) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut captured = Vec::new();
        for name in names {
            if seen.insert(name.clone()) {
                captured.push(name);
            }
        }
        Self { names: captured }
    }

    /// The identities this action may approve.
    #[must_use]
    pub fn names(&self) -> &[McpServerId] {
        &self.names
    }
}

/// The choices after one trust action and whether live authority must shrink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMcpTransition {
    /// The updated choices.
    pub choices: ProjectMcpChoices,
    /// Whether a connected workspace server may no longer connect.
    pub authority_reduced: bool,
}

/// Which workspace servers a person has approved or rejected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectMcpChoices {
    /// Whether every workspace server is approved.
    pub enable_all: bool,
    /// Names the person approved explicitly.
    pub approved: Vec<String>,
    /// Names the person rejected explicitly.
    pub rejected: Vec<String>,
}

/// Saved workspace MCP choices and any diagnostics from reading them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectMcpChoiceLoad {
    /// The choices the settings file states.
    pub choices: ProjectMcpChoices,
    /// Problems that did not stop the rest of the file from being read.
    pub diagnostics: Vec<WorkspaceDiagnostic>,
}

/// What a workspace `.mcp.json` read produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceParseResult {
    /// Every server entry that parsed cleanly.
    pub configs: Vec<ServerConfig>,
    /// Problems that did not stop the rest of the file from being read.
    pub diagnostics: Vec<WorkspaceDiagnostic>,
}

/// Why a workspace server entry was skipped during parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkspaceDiagnosticCause {
    /// The file was not valid JSON.
    InvalidJson,
    /// The root value was not an object.
    RootMustBeObject,
    /// The servers field was not an object.
    ServersMustBeObject,
    /// One entry could not be read.
    InvalidEntry,
    /// A required environment variable was missing.
    MissingEnvironmentVariable,
    /// Environment expansion hit its limit.
    EnvironmentExpansionLimitExceeded,
    /// The same name was both approved and rejected.
    ApprovedRejectedOverlap,
}

/// Which field of a workspace entry referenced a missing variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkspaceEnvironmentField {
    /// The command to run.
    Command,
    /// One argument.
    Argument,
    /// One environment entry.
    Environment,
    /// One HTTP header.
    HttpHeader,
}

/// One parse problem for a workspace `.mcp.json` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceDiagnostic {
    /// The server the problem belongs to, when one was named.
    pub server_name: Option<String>,
    /// The variable that was missing, when that is the cause.
    pub environment_variable: Option<String>,
    /// Which field referenced the variable.
    pub environment_field: Option<WorkspaceEnvironmentField>,
    /// What went wrong.
    pub cause: WorkspaceDiagnosticCause,
}

/// Whether `current` would still connect under `next` for this startup phase.
///
/// A workspace server that connects in `phase` keeps its authority only if
/// `next` still admits it to connect in the same phase.
#[must_use]
pub fn config_retains_workspace_authority(current: &McpServerConfig, next: &[McpServerConfig], phase: Phase) -> bool {
    if current.source != ConfigSource::Workspace
        || decide(current.enabled, current.required, current.workspace_admission, phase) != Decision::Connect
    {
        return true;
    }
    for candidate in next {
        if candidate.source != ConfigSource::Workspace || candidate.name != current.name {
            continue;
        }
        if decide(
            candidate.enabled,
            candidate.required,
            candidate.workspace_admission,
            phase,
        ) == Decision::Connect
        {
            return true;
        }
    }
    false
}

/// Whether two configurations describe the same server for reuse during reload.
#[must_use]
pub fn same_server_config(left: &McpServerConfig, right: &McpServerConfig) -> bool {
    left == right
}

impl WorkspaceEnvironmentField {
    /// The name this field is written as in a diagnostic.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Argument => "argument",
            Self::Environment => "environment",
            Self::HttpHeader => "http_header",
        }
    }
}

impl WorkspaceDiagnosticCause {
    /// The name this cause is written as in a diagnostic.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidJson => "invalid_json",
            Self::RootMustBeObject => "root_must_be_object",
            Self::ServersMustBeObject => "servers_must_be_object",
            Self::InvalidEntry => "invalid_entry",
            Self::MissingEnvironmentVariable => "missing_environment_variable",
            Self::EnvironmentExpansionLimitExceeded => "environment_expansion_limit_exceeded",
            Self::ApprovedRejectedOverlap => "approved_rejected_overlap",
        }
    }
}

/// Renders one workspace parse problem for a health listing.
#[must_use]
pub fn render_workspace_diagnostic(diagnostic: &WorkspaceDiagnostic) -> String {
    let server = TerminalSafe::encode(
        diagnostic.server_name.as_deref().unwrap_or("unknown").as_bytes(),
        MAX_RENDERED_SERVER_NAME_BYTES,
    )
    .into_string();
    if diagnostic.cause == WorkspaceDiagnosticCause::MissingEnvironmentVariable {
        let variable = TerminalSafe::encode(
            diagnostic
                .environment_variable
                .as_deref()
                .unwrap_or("unknown")
                .as_bytes(),
            MAX_RENDERED_ENVIRONMENT_NAME_BYTES,
        )
        .into_string();
        let field = diagnostic
            .environment_field
            .map(WorkspaceEnvironmentField::label)
            .unwrap_or("value");
        return format!(
            ".mcp.json server '{server}' field {field} requires environment variable '{variable}'; set it or use ${{{variable}:-default}}."
        );
    }
    format!(".mcp.json server '{server}' was skipped: {}.", diagnostic.cause.label())
}

/// Reads a workspace document without expanding environment templates.
#[must_use]
pub fn parse_workspace_json(json_text: &str, scope: ConfigScope, choices: &ProjectMcpChoices) -> WorkspaceParseResult {
    parse_workspace_json_internal(json_text, scope, choices)
}

/// Reads a workspace document and expands approved entries from `environment`.
#[must_use]
pub fn parse_workspace_json_with_environment(
    json_text: &str,
    scope: ConfigScope,
    choices: &ProjectMcpChoices,
    environment: &dyn Environment,
) -> WorkspaceParseResult {
    let mut result = parse_workspace_json_internal(json_text, scope, choices);
    expand_approved_workspace_configs(&mut result, environment);
    result
}

/// Expands `${...}` templates on approved workspace entries.
pub fn expand_approved_workspace_configs(result: &mut WorkspaceParseResult, environment: &dyn Environment) {
    let mut expansion_budget = WorkspaceExpansionBudget::new();
    let mut index = 0;
    while index < result.configs.len() {
        let config = &result.configs[index];
        if config.workspace_admission != Some(WorkspaceAdmission::Approved) {
            index += 1;
            continue;
        }
        let mut config = result.configs.remove(index);
        match expand_workspace_config(&mut config, environment, &mut expansion_budget) {
            Ok(()) => {
                result.configs.insert(index, config);
                index += 1;
            }
            Err(failure) => {
                let server_name = config.name.clone();
                match failure {
                    WorkspaceExpansionFailure::Missing { field, variable_name } => {
                        result.diagnostics.push(WorkspaceDiagnostic {
                            server_name: Some(server_name),
                            environment_variable: Some(variable_name),
                            environment_field: Some(field),
                            cause: WorkspaceDiagnosticCause::MissingEnvironmentVariable,
                        })
                    }
                    WorkspaceExpansionFailure::Invalid => result.diagnostics.push(WorkspaceDiagnostic {
                        server_name: Some(server_name),
                        environment_variable: None,
                        environment_field: None,
                        cause: WorkspaceDiagnosticCause::InvalidEntry,
                    }),
                    WorkspaceExpansionFailure::LimitExceeded => {
                        result.diagnostics.push(WorkspaceDiagnostic {
                            server_name: Some(server_name),
                            environment_variable: None,
                            environment_field: None,
                            cause: WorkspaceDiagnosticCause::EnvironmentExpansionLimitExceeded,
                        });
                    }
                }
            }
        }
    }
}

/// Reads saved project MCP choices from the workspace settings object.
pub fn parse_choices(
    workspace_value: Option<&Value>,
    diagnostics: &mut Vec<WorkspaceDiagnostic>,
) -> Result<ProjectMcpChoices, InvalidProjectMcpChoicesError> {
    let Some(value) = workspace_value else {
        return Ok(ProjectMcpChoices::default());
    };
    let Value::Object(object) = value else {
        return Err(InvalidProjectMcpChoicesError::InvalidShape);
    };
    let approved = object
        .get(ENABLED_SERVERS_KEY)
        .map(parse_unique_string_array)
        .transpose()?
        .unwrap_or_default();
    let rejected = object
        .get(DISABLED_SERVERS_KEY)
        .map(parse_unique_string_array)
        .transpose()?
        .unwrap_or_default();
    let enable_all = match object.get(ENABLE_ALL_KEY) {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(InvalidProjectMcpChoicesError::InvalidShape),
    };

    let mut normalized_approved = Vec::with_capacity(approved.len());
    for name in approved {
        if contains_name(&rejected, &name) {
            diagnostics.push(WorkspaceDiagnostic {
                server_name: Some(name),
                environment_variable: None,
                environment_field: None,
                cause: WorkspaceDiagnosticCause::ApprovedRejectedOverlap,
            });
            continue;
        }
        normalized_approved.push(name);
    }
    Ok(ProjectMcpChoices {
        enable_all,
        approved: normalized_approved,
        rejected,
    })
}

/// Applies one project MCP trust action to `current`.
#[must_use]
pub fn apply_action(current: &ProjectMcpChoices, action: ProjectMcpAction) -> ProjectMcpTransition {
    let mut approved = Vec::new();
    let mut rejected = Vec::new();

    match &action {
        ProjectMcpAction::Approve(name) => {
            append_names_except(&mut approved, &current.approved, None);
            if !contains_name(&approved, name) {
                approved.push(name.clone());
            }
            append_names_except(&mut rejected, &current.rejected, Some(name.as_str()));
        }
        ProjectMcpAction::Reject(name) => {
            append_names_except(&mut approved, &current.approved, Some(name.as_str()));
            append_names_except(&mut rejected, &current.rejected, None);
            if !contains_name(&rejected, name) {
                rejected.push(name.clone());
            }
        }
        ProjectMcpAction::ApproveAll(snapshot) => {
            append_names_except(&mut approved, &current.approved, None);
            append_names_except(&mut rejected, &current.rejected, None);
            for name in snapshot.names() {
                if !contains_name(&approved, name.as_str()) && !contains_name(&rejected, name.as_str()) {
                    approved.push(name.as_str().to_owned());
                }
            }
        }
        ProjectMcpAction::Reset => {}
    }

    let authority_reduced = match &action {
        ProjectMcpAction::Approve(_) => false,
        ProjectMcpAction::ApproveAll(_) => current.enable_all,
        ProjectMcpAction::Reject(name) => current.enable_all || contains_name(&current.approved, name),
        ProjectMcpAction::Reset => current.enable_all || !current.approved.is_empty(),
    };
    let enable_all = match action {
        ProjectMcpAction::ApproveAll(_) | ProjectMcpAction::Reset => false,
        ProjectMcpAction::Approve(_) | ProjectMcpAction::Reject(_) => current.enable_all,
    };
    ProjectMcpTransition {
        choices: ProjectMcpChoices {
            enable_all,
            approved,
            rejected,
        },
        authority_reduced,
    }
}

/// Merges profile-primary servers with workspace servers, keeping the first name.
#[must_use]
pub fn merge_native(mut primary: Vec<ServerConfig>, mut workspace: Vec<ServerConfig>) -> Vec<ServerConfig> {
    let mut merged = Vec::with_capacity(primary.len() + workspace.len());
    merged.append(&mut primary);
    for candidate in workspace.drain(..) {
        if config_name_present(&merged, &candidate.name) {
            continue;
        }
        merged.push(candidate);
    }
    merged
}

/// Appends workspace servers after an ACP primary block without colliding on names.
pub fn append_workspace_after_acp_primary(output: &mut Vec<ServerConfig>, workspace: &mut Vec<ServerConfig>) {
    let primary_len = output.len();
    for candidate in workspace.drain(..) {
        if config_name_present(&output[..primary_len], &candidate.name) {
            continue;
        }
        output.push(candidate);
    }
}

/// Returns workspace server names that connect during `phase`.
#[must_use]
pub fn authority_names(configs: &[ServerConfig], phase: Phase) -> Vec<String> {
    let mut names = Vec::new();
    for config in configs {
        if config.source != ConfigSource::Workspace {
            continue;
        }
        if decide(config.enabled, config.required, config.workspace_admission, phase) != Decision::Connect {
            continue;
        }
        if !contains_name(&names, &config.name) {
            names.push(config.name.clone());
        }
    }
    names
}

/// Resolves workspace admission for one server name.
#[must_use]
pub fn resolve_admission(name: &str, choices: &ProjectMcpChoices) -> WorkspaceAdmission {
    if choices.rejected.iter().any(|entry| entry == name) {
        return WorkspaceAdmission::Rejected;
    }
    if choices.enable_all || choices.approved.iter().any(|entry| entry == name) {
        return WorkspaceAdmission::Approved;
    }
    WorkspaceAdmission::Pending
}

fn parse_unique_string_array(value: &Value) -> Result<Vec<String>, InvalidProjectMcpChoicesError> {
    let Value::Array(items) = value else {
        return Err(InvalidProjectMcpChoicesError::InvalidShape);
    };
    let mut unique = Vec::with_capacity(items.len());
    for item in items {
        let Value::String(name) = item else {
            return Err(InvalidProjectMcpChoicesError::InvalidShape);
        };
        if name.is_empty() {
            return Err(InvalidProjectMcpChoicesError::InvalidShape);
        }
        if !contains_name(&unique, name) {
            unique.push(name.clone());
        }
    }
    Ok(unique)
}

fn append_names_except(output: &mut Vec<String>, input: &[String], excluded: Option<&str>) {
    for name in input {
        if excluded.is_some_and(|value| value == name) {
            continue;
        }
        if !contains_name(output, name) {
            output.push(name.clone());
        }
    }
}

fn contains_name(values: &[String], name: &str) -> bool {
    values.iter().any(|value| value == name)
}

fn config_name_present(configs: &[ServerConfig], name: &str) -> bool {
    configs.iter().any(|config| config.name == name)
}

fn parse_workspace_json_internal(
    json_text: &str,
    scope: ConfigScope,
    choices: &ProjectMcpChoices,
) -> WorkspaceParseResult {
    let mut result = WorkspaceParseResult::default();
    let document: Value = match serde_json::from_str(json_text) {
        Ok(document) => document,
        Err(_) => {
            result.diagnostics.push(WorkspaceDiagnostic {
                server_name: None,
                environment_variable: None,
                environment_field: None,
                cause: WorkspaceDiagnosticCause::InvalidJson,
            });
            return result;
        }
    };
    let Value::Object(root) = document else {
        result.diagnostics.push(WorkspaceDiagnostic {
            server_name: None,
            environment_variable: None,
            environment_field: None,
            cause: WorkspaceDiagnosticCause::RootMustBeObject,
        });
        return result;
    };
    let Some(servers) = root.get("mcpServers") else {
        return result;
    };
    let Value::Object(servers) = servers else {
        result.diagnostics.push(WorkspaceDiagnostic {
            server_name: None,
            environment_variable: None,
            environment_field: None,
            cause: WorkspaceDiagnosticCause::ServersMustBeObject,
        });
        return result;
    };

    for (name, value) in servers {
        let admission = resolve_admission(name, choices);
        let policy = ServerEntryPolicy {
            source: ConfigSource::Workspace,
            scope,
            force_optional: true,
            allow_stored_credentials: false,
            allow_authorization_header: true,
            workspace_admission: Some(admission),
        };
        match parse_server_entry_with_policy(name, value, policy) {
            Ok(config) => result.configs.push(config),
            Err(_) => result.diagnostics.push(WorkspaceDiagnostic {
                server_name: Some(name.clone()),
                environment_variable: None,
                environment_field: None,
                cause: WorkspaceDiagnosticCause::InvalidEntry,
            }),
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkspaceExpansionBudget {
    remaining: usize,
}

impl WorkspaceExpansionBudget {
    const fn new() -> Self {
        Self {
            remaining: MAX_EXPANDED_WORKSPACE_TOTAL_BYTES,
        }
    }

    fn consume(&mut self, byte_count: usize) -> bool {
        if byte_count > self.remaining {
            self.remaining = 0;
            return false;
        }
        self.remaining -= byte_count;
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WorkspaceTemplateExpansion {
    Expanded(String),
    Missing(String),
    Invalid,
    LimitExceeded,
}

#[derive(Debug, PartialEq, Eq)]
enum WorkspaceExpansionFailure {
    Missing {
        field: WorkspaceEnvironmentField,
        variable_name: String,
    },
    Invalid,
    LimitExceeded,
}

fn expand_workspace_config(
    config: &mut ServerConfig,
    environment: &dyn Environment,
    budget: &mut WorkspaceExpansionBudget,
) -> Result<(), WorkspaceExpansionFailure> {
    if let Some(command) = config.command.as_mut() {
        expand_owned_string(command, environment, WorkspaceEnvironmentField::Command, budget)?;
    }
    for argument in &mut config.args {
        expand_owned_string(argument, environment, WorkspaceEnvironmentField::Argument, budget)?;
    }
    for entry in &mut config.env {
        expand_owned_string(
            &mut entry.value,
            environment,
            WorkspaceEnvironmentField::Environment,
            budget,
        )?;
    }
    for header in &mut config.headers {
        expand_owned_string(
            &mut header.value,
            environment,
            WorkspaceEnvironmentField::HttpHeader,
            budget,
        )?;
    }
    validate_static_headers(&config.headers).map_err(|_| WorkspaceExpansionFailure::Invalid)?;
    Ok(())
}

fn expand_owned_string(
    value: &mut String,
    environment: &dyn Environment,
    field: WorkspaceEnvironmentField,
    budget: &mut WorkspaceExpansionBudget,
) -> Result<(), WorkspaceExpansionFailure> {
    match expand_workspace_template(value, environment, budget) {
        WorkspaceTemplateExpansion::Expanded(expanded) => {
            *value = expanded;
            Ok(())
        }
        WorkspaceTemplateExpansion::Missing(variable_name) => {
            Err(WorkspaceExpansionFailure::Missing { field, variable_name })
        }
        WorkspaceTemplateExpansion::Invalid => Err(WorkspaceExpansionFailure::Invalid),
        WorkspaceTemplateExpansion::LimitExceeded => Err(WorkspaceExpansionFailure::LimitExceeded),
    }
}

fn expand_workspace_template(
    input: &str,
    environment: &dyn Environment,
    budget: &mut WorkspaceExpansionBudget,
) -> WorkspaceTemplateExpansion {
    let mut output = String::new();
    let mut cursor = 0;
    while cursor < input.len() {
        let Some(relative_start) = input[cursor..].find("${") else {
            if !append_expanded_bytes(&mut output, &input[cursor..], budget) {
                return WorkspaceTemplateExpansion::LimitExceeded;
            }
            return WorkspaceTemplateExpansion::Expanded(output);
        };
        let start = cursor + relative_start;
        if !append_expanded_bytes(&mut output, &input[cursor..start], budget) {
            return WorkspaceTemplateExpansion::LimitExceeded;
        }
        let expression_start = start + 2;
        let Some(relative_end) = input[expression_start..].find('}') else {
            return WorkspaceTemplateExpansion::Invalid;
        };
        let end = expression_start + relative_end;
        let expression = &input[expression_start..end];
        let default_marker = expression.find(":-");
        let variable_name = default_marker.map_or(expression, |index| &expression[..index]);
        let default_value = default_marker.map(|index| &expression[index + 2..]);
        if !crate::config_file::is_valid_env_name(variable_name) {
            return WorkspaceTemplateExpansion::Invalid;
        }
        let replacement = environment
            .var(variable_name)
            .or_else(|| default_value.map(str::to_owned));
        let Some(replacement) = replacement else {
            return WorkspaceTemplateExpansion::Missing(variable_name.to_owned());
        };
        if !append_expanded_bytes(&mut output, &replacement, budget) {
            return WorkspaceTemplateExpansion::LimitExceeded;
        }
        cursor = end + 1;
    }
    WorkspaceTemplateExpansion::Expanded(output)
}

fn append_expanded_bytes(output: &mut String, bytes: &str, budget: &mut WorkspaceExpansionBudget) -> bool {
    if output.len() > MAX_EXPANDED_WORKSPACE_VALUE_BYTES
        || bytes.len() > MAX_EXPANDED_WORKSPACE_VALUE_BYTES.saturating_sub(output.len())
    {
        return false;
    }
    if !budget.consume(bytes.len()) {
        return false;
    }
    output.push_str(bytes);
    true
}

#[cfg(test)]
mod tests;
