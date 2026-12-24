//! MCP command failure and success writers the top-level dispatch shares.

use std::io;

use trogonai_harness_config::ProjectMcpAction;
use trogonai_harness_mcp::contract::{ProfileConfigDiagnostic, ProfileConfigWarning};
use trogonai_harness_text::TerminalSafe;

use super::parse::{Config, RunDeps};
use super::run::{write_stderr, write_stdout};
use trogonai_harness_mcp::contract::ProfileConfigWarningCause;

/// `trogonai-agent mcp trust` arguments that do not name an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid project MCP trust arguments")]
pub(crate) struct InvalidProjectMcpTrustArgsError;

/// Parses `trogonai-agent mcp trust …` action words.
pub(crate) fn parse_top_level_project_mcp_action(
    args: &[String],
) -> Result<ProjectMcpAction, InvalidProjectMcpTrustArgsError> {
    if args.len() == 1 && args[0] == "approve-all" {
        return Ok(ProjectMcpAction::ApproveAll);
    }
    if args.len() == 1 && args[0] == "reset" {
        return Ok(ProjectMcpAction::Reset);
    }
    if args.len() != 2 || args[1].is_empty() {
        return Err(InvalidProjectMcpTrustArgsError);
    }
    if args[0] == "approve" {
        return Ok(ProjectMcpAction::Approve(args[1].clone()));
    }
    if args[0] == "reject" {
        return Ok(ProjectMcpAction::Reject(args[1].clone()));
    }
    Err(InvalidProjectMcpTrustArgsError)
}

/// Writes the `trogonai-agent mcp add` usage line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_mcp_add_usage(deps: &RunDeps) -> io::Result<()> {
    write_stderr(
        deps,
        "usage: trogonai-agent mcp add [--global|--profile] [--no-login] NAME COMMAND [ARGS...] | trogonai-agent mcp add --transport http NAME URL | trogonai-agent mcp add --preset slack --client-id APP_ID --client-secret-env ENV [--callback-port PORT]\n",
    )
}

/// Writes one `trogonai-agent mcp <operation> failed: …` line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_mcp_operation_failure(deps: &RunDeps, operation: &str, error_name: &str) -> io::Result<()> {
    write_stderr(deps, &format!("trogonai-agent mcp {operation} failed: {error_name}.\n"))
}

/// Writes one profile-config warning line when inspection found one.
///
/// # Errors
///
/// Returns whatever the underlying write or inspection failed with.
pub(crate) fn write_mcp_profile_warning_if_present<Transport>(
    cfg: &Config<'_, Transport>,
    deps: &RunDeps,
) -> io::Result<()> {
    let home = deps.profile_home();
    let diagnostic = futures_executor::block_on(
        cfg.inspect_mcp_profile_config
            .inspect(home.as_ref().map(trogonai_harness_host::HomeDirectory::as_str)),
    );
    if let ProfileConfigDiagnostic::Warning(warning) = diagnostic {
        write_mcp_profile_warning(deps, warning)?;
    }
    Ok(())
}

/// Writes one `~/.trogonai-agent/mcp.json` warning line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_mcp_profile_warning(deps: &RunDeps, warning: ProfileConfigWarning) -> io::Result<()> {
    let mut line = format!(
        "trogonai-agent: ~/.trogonai-agent/mcp.json warning: {}",
        warning_cause_name(warning.cause)
    );
    if let Some(key) = warning.key() {
        let encoded = TerminalSafe::encode(key.as_bytes(), 128).into_string();
        line.push_str(&format!(" key={encoded}"));
    }
    line.push_str(&format!(" additional_matches={}", warning.additional_matches));
    trogonai_harness_mcp::command::append_profile_entry_warnings(&mut line, &warning);
    line.push('\n');
    write_stderr(deps, &line)
}

/// Writes one profile mutation success line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_mcp_profile_mutation_success(
    deps: &RunDeps,
    action: &str,
    preposition: &str,
    name: &str,
    path: &str,
) -> io::Result<()> {
    let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
    let encoded_path = TerminalSafe::encode(path.as_bytes(), 512).into_string();
    write_stdout(
        deps,
        &format!("{action} MCP server '{encoded_name}' {preposition} {encoded_path}.\n"),
    )
}

/// Writes one project MCP trust mutation success line.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_mcp_trust_success(
    deps: &RunDeps,
    workspace_root: &str,
    action: ProjectMcpAction,
) -> io::Result<()> {
    let encoded_root = TerminalSafe::encode(workspace_root.as_bytes(), 512).into_string();
    let message = match action {
        ProjectMcpAction::Approve(name) => {
            let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
            format!("Approved project MCP server '{encoded_name}' for {encoded_root}.\n")
        }
        ProjectMcpAction::Reject(name) => {
            let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
            format!("Rejected project MCP server '{encoded_name}' for {encoded_root}.\n")
        }
        ProjectMcpAction::ApproveAll => {
            format!("Approved all project MCP servers for {encoded_root}.\n")
        }
        ProjectMcpAction::Reset => format!("Reset project MCP trust for {encoded_root}.\n"),
    };
    write_stdout(deps, &message)
}

const fn warning_cause_name(cause: trogonai_harness_mcp::contract::ProfileConfigWarningCause) -> &'static str {
    match cause {
        ProfileConfigWarningCause::IgnoredMcpServersAlias => "IgnoredMcpServersAlias",
        ProfileConfigWarningCause::SuspiciousServerKey => "SuspiciousServerKey",
        ProfileConfigWarningCause::SuspiciousKeyScanIndeterminate => "SuspiciousKeyScanIndeterminate",
        ProfileConfigWarningCause::SkippedInvalidEntries => "SkippedInvalidEntries",
    }
}

#[cfg(test)]
mod tests;
