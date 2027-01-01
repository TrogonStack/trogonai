//! What the model is told about the machine it is working on.
//!
//! Every value here has an explicit stand-in for "the host would not say".
//! Leaving a line out would read as an answer, since the model has no way to
//! tell an omitted line from a fact that happens not to apply.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use trogonai_harness_host::{Clock, Environment, Host};
use trogonai_harness_permissions::CommandShell;
use trogonai_harness_text::ModelScalar;
use trogonai_harness_workspace::{CivilDate, GitInfo, GitReader};

use crate::constants::{SHELL_VARIABLES, UNAVAILABLE, UNKNOWN};

/// The workspace an embedding host describes for itself.
///
/// An embedder that runs the runtime against something other than a local checkout knows these three
/// answers and the runtime cannot find them out, so it supplies them and the runtime stops looking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWorkspace {
    /// The root the session is rooted at.
    pub root: PathBuf,
    /// Where commands will run.
    pub cwd: PathBuf,
    /// The home directory paths are relative to.
    pub home: PathBuf,
}

/// The shell the environment names, if it names one.
#[must_use]
pub fn shell_path(environment: &dyn Environment) -> Option<String> {
    SHELL_VARIABLES.into_iter().find_map(|name| environment.var(name))
}

/// The shell the model is told commands run in.
///
/// A host that settled its command shell reports the program the executor
/// starts, so a conflicting or injected `SHELL` cannot describe a different
/// shell from the one commands run in. Without a settled shell, for example on
/// Windows, the environment is the only answer there is.
#[must_use]
pub fn reported_shell_path(command_shell: Option<&CommandShell>, environment: &dyn Environment) -> Option<String> {
    command_shell
        .and_then(CommandShell::executable)
        .map(|path| shown(&path))
        .or_else(|| shell_path(environment))
}

/// The home directory the environment names, if it names one.
#[must_use]
pub fn home_directory(environment: &dyn Environment) -> Option<String> {
    trogonai_harness_host::home_directory(environment)
}

/// Today's date in UTC.
///
/// UTC rather than local time because the model is told one date and asked to reason about
/// deadlines and changelogs with it, and a zone offset it was not told about is worse than a
/// zone it can convert from.
#[must_use]
pub fn today_utc(clock: &dyn Clock) -> CivilDate {
    let now = clock.now();
    let millis = match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |millis| -millis),
    };
    CivilDate::from_unix_millis(millis)
}

/// The block that opens a turn.
///
/// Reading the repository is the only part that can be slow, and it is bounded; everything else
/// is already known by the time this is called.
pub async fn turn_context_fragment(
    host: &Host,
    environment: &dyn Environment,
    command_shell: Option<&CommandShell>,
    workspace_root: &Path,
) -> String {
    let git = GitReader::new(host.file_system(), host.clock_source())
        .collect(workspace_root)
        .await;
    write_fragment(host, environment, command_shell, workspace_root, Some(&git))
}

/// The block that opens a turn, on a host that describes its own workspace.
///
/// An embedding host's workspace is not a git checkout on this machine, so the fragment says
/// `git_available: false` outright rather than reporting an unknown worktree that a model could
/// read as "there is a repository and the runtime did not look". The shell is named `just-bash` for the
/// same reason: the commands really do run there, and the local `SHELL` would describe a
/// machine the model is not on.
pub async fn turn_context_fragment_for_host(
    host: &Host,
    environment: &dyn Environment,
    command_shell: Option<&CommandShell>,
    workspace_root: &Path,
    host_workspace: Option<&HostWorkspace>,
) -> String {
    turn_context_fragment_for_host_with_git(host, environment, command_shell, workspace_root, host_workspace, true)
        .await
}

/// [`turn_context_fragment_for_host`], with optional git metadata collection
/// controlled by `include_git_metadata`.
///
/// When `include_git_metadata` is `false`, git reads are skipped and the block
/// explicitly states `git_available: false` and `git_worktree: unavailable`.
pub async fn turn_context_fragment_for_host_with_git(
    host: &Host,
    environment: &dyn Environment,
    command_shell: Option<&CommandShell>,
    workspace_root: &Path,
    host_workspace: Option<&HostWorkspace>,
    include_git_metadata: bool,
) -> String {
    let Some(workspace) = host_workspace else {
        if include_git_metadata {
            return turn_context_fragment(host, environment, command_shell, workspace_root).await;
        }
        return write_fragment(host, environment, command_shell, workspace_root, None);
    };

    let mut fragment = String::new();
    let _ = write!(
        fragment,
        concat!(
            "<trogonai-turn-context>\n",
            "workspace_root: {root}\n",
            "current_directory: {cwd}\n",
            "operating_system: {operating_system}\n",
            "shell_path: just-bash\n",
            "date_utc: {date}\n",
            "home_directory: {home}\n",
            "git_available: false\n",
            "git_worktree: unavailable\n",
            "</trogonai-turn-context>",
        ),
        root = scalar(&shown(&workspace.root)),
        cwd = scalar(&shown(&workspace.cwd)),
        operating_system = host.operating_system_text(),
        date = today_utc(host.clock()),
        home = scalar(&shown(&workspace.home)),
    );
    fragment
}

/// Renders the fragment from answers already gathered.
fn write_fragment(
    host: &Host,
    environment: &dyn Environment,
    command_shell: Option<&CommandShell>,
    workspace_root: &Path,
    git: Option<&GitInfo>,
) -> String {
    let root = shown(workspace_root);
    let cwd = host.working_directory().map(shown);
    let shell = reported_shell_path(command_shell, environment);
    let home = home_directory(environment);

    let mut fragment = String::new();
    let _ = write!(
        fragment,
        concat!(
            "<trogonai-turn-context>\n",
            "workspace_root: {root}\n",
            "current_directory: {cwd}\n",
            "operating_system: {operating_system}\n",
            "shell_path: {shell}\n",
            "date_utc: {date}\n",
            "home_directory: {home}\n",
        ),
        root = scalar(if root.is_empty() { UNAVAILABLE } else { &root }),
        cwd = scalar(cwd.as_deref().unwrap_or(UNAVAILABLE)),
        operating_system = host.operating_system_text(),
        shell = scalar(shell.as_deref().unwrap_or(UNKNOWN)),
        date = today_utc(host.clock()),
        home = scalar(home.as_deref().unwrap_or(UNKNOWN)),
    );

    let Some(git) = git else {
        fragment.push_str("git_available: false\ngit_worktree: unavailable\n</trogonai-turn-context>");
        return fragment;
    };
    if let Some(head) = &git.head {
        let _ = writeln!(fragment, "git_branch: {}", scalar(&head.to_string()));
    }
    let _ = writeln!(fragment, "git_worktree: {}", git.worktree.label());
    if let Some(remote) = &git.remote {
        let _ = writeln!(fragment, "github_repo: {}", scalar(&remote.repo()));
        let _ = writeln!(fragment, "repo_name: {}", scalar(remote.name()));
        let _ = writeln!(fragment, "github_host: {}", scalar(remote.host()));
    }
    fragment.push_str("</trogonai-turn-context>");
    fragment
}

/// Encodes a value so it cannot be read as markup by the model.
fn scalar(value: &str) -> ModelScalar<'_> {
    ModelScalar::encode(value)
}

/// A path as it will be shown.
///
/// A path is bytes on Unix and does not have to be text. Substituting the
/// replacement character is what any renderer must do with the rest, and it is
/// better than dropping the line: a model shown a path with one mangled
/// character can still see which directory it is in.
fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests;
