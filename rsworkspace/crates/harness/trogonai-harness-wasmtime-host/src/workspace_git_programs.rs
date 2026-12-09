//! What a workspace command would make git run, worked out where the command
//! would run.
//!
//! A guest cannot read the repository, so it cannot tell what the git config
//! there would run along with a command: hooks, an ssh command, an
//! `uploadpack`, and the rest. The host can, and answers the same way the
//! native runtime does for its own commands.

use std::path::Path;

use trogonai_harness_host::FileSystem;
use trogonai_harness_permissions::classification::{Action, CommandAction};
use trogonai_harness_permissions::command_effect::TargetOs;

use crate::core::trogonstack::trogonai::workspace::{RepositoryGitPrograms, WorkspaceError, WorkspaceInfo};

/// What `command` would make git run in the workspace `info` names, where the
/// host runs workspace commands.
pub(crate) async fn in_workspace(
    info: Result<Option<WorkspaceInfo>, WorkspaceError>,
    command: String,
) -> Result<RepositoryGitPrograms, WorkspaceError> {
    let info = info?.ok_or(WorkspaceError::Unavailable)?;
    Ok(repository_git_programs(
        &command,
        Path::new(&info.cwd),
        &trogonai_harness_host_native::NativeFileSystem,
    )
    .await)
}

/// What `command`, run in `cwd`, would make git run, read through `files`.
///
/// Each entry is masked for secrets before it leaves the host; the guest
/// escapes and bounds it before anyone is shown it.
pub(crate) async fn repository_git_programs(
    command: &str,
    cwd: &Path,
    files: &dyn FileSystem,
) -> RepositoryGitPrograms {
    let resolved_cwd = cwd.to_string_lossy();
    let action = Action::Command(CommandAction {
        command,
        resolved_cwd: &resolved_cwd,
        background: false,
        target_os: TargetOs::current(),
    });
    let bindings = trogonai_harness_tooling::proven_bindings_for_action(&action, files).await;
    RepositoryGitPrograms {
        programs: bindings
            .repository_git_programs
            .iter()
            .map(|program| trogonai_harness_text::mask_secrets(program).as_str().to_owned())
            .collect(),
        incomplete: bindings.repository_git_programs_incomplete,
    }
}

#[cfg(test)]
mod tests;
