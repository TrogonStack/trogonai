//! What the reviewer is told about a call that runs a command in the workspace.
//!
//! The reviewer reads what the repository's git config would make a command
//! run from the evidence it is given. The terminal cannot read the
//! repository, and a host tool that runs a command reaches the reviewer as a
//! tool call, so that evidence would be empty. The host can say what it is,
//! and the terminal puts its answer in front of the reviewer, as it does in
//! front of a person.

use async_trait::async_trait;
use trogonai_harness_permissions::AutomaticReviewer;
use trogonai_harness_permissions::classification::{Action, ReviewRequest, Verdict};
use trogonai_harness_types::ToolName;

use crate::workspace_command::HostGitPrograms;

/// Where the reviewer's wrapper learns what a command would make git run.
#[async_trait]
pub(crate) trait GitProgramsSource: Send + Sync {
    /// What `command` would make git run in the workspace, or nothing when
    /// the host cannot say.
    async fn git_programs(&self, command: &str) -> Option<HostGitPrograms>;
}

/// Asks the host.
pub(crate) struct HostGitProgramsSource;

#[async_trait]
impl GitProgramsSource for HostGitProgramsSource {
    async fn git_programs(&self, command: &str) -> Option<HostGitPrograms> {
        crate::workspace_command::host_git_programs(command).await
    }
}

/// A reviewer shown what the host says a workspace command makes git run.
pub(crate) struct WorkspaceCommandReviewer<'r, S> {
    inner: &'r dyn AutomaticReviewer,
    /// The tools that run a command in the workspace.
    commands: Vec<ToolName>,
    source: S,
}

impl<'r, S: GitProgramsSource> WorkspaceCommandReviewer<'r, S> {
    pub(crate) fn new(inner: &'r dyn AutomaticReviewer, commands: Vec<ToolName>, source: S) -> Self {
        Self {
            inner,
            commands,
            source,
        }
    }

    /// The command line `request` would run in the workspace, when it is a
    /// call to one of the tools that runs one.
    fn command(&self, request: &ReviewRequest<'_>) -> Option<String> {
        let Action::Tool(tool) = &request.action else {
            return None;
        };
        if !self.commands.contains(tool.tool_name) {
            return None;
        }
        crate::workspace_command::command_argument(tool.arguments_json)
    }
}

#[async_trait]
impl<S: GitProgramsSource> AutomaticReviewer for WorkspaceCommandReviewer<'_, S> {
    async fn review<'a>(&self, request: &ReviewRequest<'a>) -> Option<Verdict> {
        let Some(command) = self.command(request) else {
            return self.inner.review(request).await;
        };
        let mut shown = request.clone();
        if let Some(found) = self.source.git_programs(&command).await {
            shown.proven_bindings.repository_git_programs = found.programs;
            shown.proven_bindings.repository_git_programs_incomplete = found.incomplete;
        }
        self.inner.review(&shown).await
    }
}

#[cfg(test)]
mod tests;
