//! Running git in a repository without running the programs its config names.
//!
//! A cloned repository's own config can name an fsmonitor, a hooks directory,
//! a pager, an external diff, and clean, smudge or process filters, and git
//! runs every one of them while answering an ordinary read. The runtime runs git on its
//! own, without asking, so each of those is a program from repository content
//! running without approval.
//!
//! The fixed switches go in [`REPOSITORY_PROGRAMS_OFF`]. Filter drivers have no
//! global switch: each one the repository defines is switched off by name, so
//! the names are read first, as data, by a `git config` read that itself runs
//! nothing. A repository whose names cannot be read, or cannot be written back
//! as overrides, gets no git at all rather than plain git.

use std::fmt;
use std::path::Path;

use trogonai_harness_host::{Command, ExitStatus, ProcessError, ProcessSpawn};

use crate::discovery::{GitProgram, TRUSTED_GIT_PROGRAMS};

mod constants;
pub use constants::{CLONE_PROGRAMS_OFF, REPOSITORY_PROGRAMS_OFF};
use constants::{DRIVER_VARIABLES, FILTER_KEY_PREFIX, TRUSTED_SCOPES};

/// The git subcommands the runtime runs on its own, with the flags each needs
/// to run nothing the repository names.
///
/// Most are reads. The worktree and branch variants write, but only what an
/// isolated child's own checkout needs: a worktree outside the repository and
/// the branch it sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSubcommand {
    /// `git status`.
    Status,
    /// `git diff`.
    Diff,
    /// `git log`.
    Log,
    /// `git status` as NUL-separated porcelain v1, every untracked file named
    /// one by one and no rename pairs, so each record is exactly one path.
    StatusPorcelain,
    /// `git diff --name-only -z`: which paths changed, not how.
    DiffNameOnly,
    /// `git rev-parse`.
    RevParse,
    /// `git rev-list --count`.
    RevListCount,
    /// `git worktree add`.
    WorktreeAdd,
    /// `git worktree remove`, without `--force`, so git itself refuses a
    /// worktree that still holds changes.
    WorktreeRemove,
    /// `git worktree list` as NUL-separated porcelain.
    ///
    /// Git learned `-z` here in 2.36; an older git refuses the switch, and
    /// [`Self::WorktreeListLines`] is what it can answer instead.
    WorktreeList,
    /// `git worktree list` as newline-separated porcelain, for a git older
    /// than 2.36 that has no `-z` for it.
    ///
    /// Such a git prints each path raw, so a path holding a newline spills
    /// into lines of its own and its reader has to refuse what it cannot
    /// tell apart.
    WorktreeListLines,
    /// `git branch -D`.
    BranchDelete,
}

impl GitSubcommand {
    /// The subcommand and the flags that keep it from running a diff driver,
    /// a text conversion, or a submodule's own config.
    #[must_use]
    pub const fn hardened(self) -> &'static [&'static str] {
        match self {
            Self::Status => &["status", "--ignore-submodules=all"],
            Self::Diff => &["diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all"],
            Self::Log => &["log", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all"],
            Self::StatusPorcelain => &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                "--ignore-submodules=all",
            ],
            Self::DiffNameOnly => &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=all",
                "--no-renames",
                "--name-only",
                "-z",
            ],
            Self::RevParse => &["rev-parse"],
            Self::RevListCount => &["rev-list", "--count"],
            // A new checkout would run a smudge filter and a post-checkout
            // hook; both are already off for every command, so what is left
            // is keeping git quiet and its answer on stderr alone.
            Self::WorktreeAdd => &["worktree", "add", "--quiet"],
            Self::WorktreeRemove => &["worktree", "remove"],
            Self::WorktreeList => &["worktree", "list", "--porcelain", "-z"],
            Self::WorktreeListLines => &["worktree", "list", "--porcelain"],
            Self::BranchDelete => &["branch", "-D"],
        }
    }
}

/// Why the runtime did not run git.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SafeGitRefusalError {
    /// None of [`TRUSTED_GIT_PROGRAMS`] is on this machine.
    #[error("no trusted git was found")]
    NoTrustedGit,
    /// The repository's filter drivers could not be listed.
    #[error("the repository's git config could not be read")]
    ConfigUnreadable,
    /// The repository names a filter driver that cannot be overridden by name.
    #[error("the repository names a filter driver that cannot be switched off: {0:?}")]
    UnsupportedFilterName(String),
}

impl SafeGitRefusalError {
    /// What a caller that held a git command back tells whoever asked for it.
    #[must_use]
    pub fn hold_message(&self) -> String {
        format!(
            "trogonai-agent did not run this git command because it could not run git with this \
             repository's configured programs turned off ({self}). Inspect files with \
             read_file, glob_files or grep_files, or ask the user to run git themselves."
        )
    }
}

/// A filter driver name git can be told to switch off.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilterDriver(String);

impl FilterDriver {
    /// Keeps a driver name that can be written into a `-c` override.
    ///
    /// # Errors
    ///
    /// Returns [`SafeGitRefusalError::UnsupportedFilterName`] for an empty name or
    /// one holding `=`, which git would read as the end of the key.
    pub fn new(name: impl Into<String>) -> Result<Self, SafeGitRefusalError> {
        let name = name.into();
        if name.is_empty() || name.contains('=') {
            return Err(SafeGitRefusalError::UnsupportedFilterName(name));
        }
        Ok(Self(name))
    }

    /// The name as the repository wrote it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FilterDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The filter drivers a repository defines for itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryFilters(Vec<FilterDriver>);

impl RepositoryFilters {
    /// The arguments of the `git config` read that lists every filter key with
    /// the scope it came from.
    #[must_use]
    pub fn query_arguments() -> Vec<String> {
        REPOSITORY_PROGRAMS_OFF
            .iter()
            .chain(&["config", "--null", "--show-scope", "--get-regexp", "^filter\\."])
            .map(|argument| (*argument).to_owned())
            .collect()
    }

    /// Reads what [`Self::query_arguments`] printed.
    ///
    /// # Errors
    ///
    /// Returns [`SafeGitRefusalError::ConfigUnreadable`] when git did not answer the
    /// question, and [`SafeGitRefusalError::UnsupportedFilterName`] when a driver
    /// the repository defines cannot be switched off.
    pub fn from_listing(status: ExitStatus, stdout: &[u8]) -> Result<Self, SafeGitRefusalError> {
        match status {
            ExitStatus::Code(0) => {}
            ExitStatus::Code(1) => return Ok(Self::default()),
            _ => return Err(SafeGitRefusalError::ConfigUnreadable),
        }
        let listing = std::str::from_utf8(stdout).map_err(|_| SafeGitRefusalError::ConfigUnreadable)?;
        let Some(records) = listing.strip_suffix('\0') else {
            return if listing.is_empty() {
                Ok(Self::default())
            } else {
                Err(SafeGitRefusalError::ConfigUnreadable)
            };
        };
        let mut fields = records.split('\0');
        let mut drivers = Vec::new();
        while let Some(scope) = fields.next() {
            let entry = fields.next().ok_or(SafeGitRefusalError::ConfigUnreadable)?;
            if TRUSTED_SCOPES.contains(&scope) {
                continue;
            }
            let key = entry.split_once('\n').map_or(entry, |(key, _value)| key);
            let Some((name, _variable)) = key
                .strip_prefix(FILTER_KEY_PREFIX)
                .and_then(|rest| rest.rsplit_once('.'))
            else {
                continue;
            };
            let driver = FilterDriver::new(name)?;
            if !drivers.contains(&driver) {
                drivers.push(driver);
            }
        }
        Ok(Self(drivers))
    }

    /// The drivers, in the order the repository first named them.
    #[must_use]
    pub fn drivers(&self) -> &[FilterDriver] {
        &self.0
    }

    /// The `-c` overrides that switch every driver off and let git carry on
    /// without it.
    #[must_use]
    pub fn overrides(&self) -> Vec<String> {
        let mut overrides = Vec::with_capacity(self.0.len() * 8);
        for driver in &self.0 {
            for variable in DRIVER_VARIABLES {
                overrides.push("-c".to_owned());
                overrides.push(format!("{FILTER_KEY_PREFIX}{driver}.{variable}="));
            }
            overrides.push("-c".to_owned());
            overrides.push(format!("{FILTER_KEY_PREFIX}{driver}.required=false"));
        }
        overrides
    }
}

/// A trusted git, ready to run in one repository with its programs off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeGit {
    program: GitProgram,
    filters: RepositoryFilters,
}

impl SafeGit {
    /// A git whose repository filters are already known.
    #[must_use]
    pub fn new(program: GitProgram, filters: RepositoryFilters) -> Self {
        Self { program, filters }
    }

    /// Finds a trusted git and lists the filter drivers of the repository at
    /// `cwd`, or of the host's working directory when `cwd` is `None`.
    ///
    /// Each of [`TRUSTED_GIT_PROGRAMS`] is tried in turn, and only a program
    /// the host does not have moves on to the next one.
    ///
    /// # Errors
    ///
    /// Returns a [`SafeGitRefusalError`] when no trusted git ran or its answer
    /// leaves a filter driver that cannot be switched off.
    pub async fn prepare(process: &dyn ProcessSpawn, cwd: Option<&Path>) -> Result<Self, SafeGitRefusalError> {
        for candidate in TRUSTED_GIT_PROGRAMS {
            let Ok(program) = GitProgram::new(*candidate) else {
                continue;
            };
            let mut query = RepositoryFilters::query_arguments()
                .into_iter()
                .fold(Command::new(program.as_str()), Command::arg);
            query.cwd = cwd.map(Path::to_path_buf);
            match process.run(query).await {
                Err(ProcessError::NotFound(_)) => {}
                Err(_) => return Err(SafeGitRefusalError::ConfigUnreadable),
                Ok(output) => {
                    let filters = RepositoryFilters::from_listing(output.status, &output.stdout)?;
                    return Ok(Self::new(program, filters));
                }
            }
        }
        Err(SafeGitRefusalError::NoTrustedGit)
    }

    /// The git that will run.
    #[must_use]
    pub fn program(&self) -> &GitProgram {
        &self.program
    }

    /// A git command with every repository program off, then `arguments`.
    #[must_use]
    pub fn command<I, S>(&self, arguments: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let command = REPOSITORY_PROGRAMS_OFF
            .iter()
            .map(|argument| (*argument).to_owned())
            .chain(self.filters.overrides())
            .fold(Command::new(self.program.as_str()), Command::arg);
        arguments.into_iter().fold(command, Command::arg)
    }
}

/// A clone source [`CloneUrl::new`] would not hand to git.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not an https or git ssh url")]
pub struct UntrustedCloneSourceError(String);

/// A clone source git is trusted to run: `https://`, or the `user@host:path`
/// shorthand git itself reads as ssh.
///
/// Nothing else is accepted: not a bare local path, not a `file://` or
/// `git://` url, and not a transport helper such as `ext::`. A local
/// directory is installed by reading it directly rather than by cloning it,
/// so the one caller that builds this is never asked to clone one; this type
/// refuses it anyway; the clone it would have named is not one anybody chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneUrl(String);

impl CloneUrl {
    /// Accepts an `https://` or git ssh-shorthand source.
    ///
    /// # Errors
    ///
    /// Returns [`UntrustedCloneSourceError`] for anything else.
    pub fn new(url: impl Into<String>) -> Result<Self, UntrustedCloneSourceError> {
        let url = url.into();
        if url.starts_with("https://") || is_git_ssh_shorthand(&url) {
            return Ok(Self(url));
        }
        Err(UntrustedCloneSourceError(url))
    }

    /// The url as it will be handed to git.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `url` is git's own `user@host:path` shorthand for ssh.
///
/// Narrower than git's own rule, which also accepts a bare `host:path` with
/// no user. Every ssh source this is ever asked to accept names one, and a
/// rule that also accepted a bare `host:path` would accept a Windows drive
/// letter such as `C:\x` too.
fn is_git_ssh_shorthand(url: &str) -> bool {
    if url.contains("://") {
        return false;
    }
    let Some((user_host, path)) = url.split_once(':') else {
        return false;
    };
    user_host.contains('@') && !path.is_empty()
}

/// A hardened `git clone --depth 1`, with repository-defined programs
/// switched off, the transport restricted to what `url` names, and nothing
/// of the clone shared with a local repository or carried into a
/// submodule's own fetch.
#[must_use]
pub fn clone_command(program: &GitProgram, url: &CloneUrl, destination: &Path) -> Command {
    CLONE_PROGRAMS_OFF
        .iter()
        .map(|argument| (*argument).to_owned())
        .fold(Command::new(program.as_str()), Command::arg)
        .arg("clone")
        .arg("--no-local")
        .arg("--no-hardlinks")
        .arg("--no-recurse-submodules")
        .arg("--depth")
        .arg("1")
        .arg(url.as_str())
        .arg(destination.to_string_lossy())
}

#[cfg(test)]
mod tests;
