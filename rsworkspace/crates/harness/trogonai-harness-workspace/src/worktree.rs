//! A git worktree of its own for a child agent that asked to be isolated.
//!
//! The worktree lives outside the repository, under the agent home, so
//! nothing the child writes lands in the parent's checkout and no tool that
//! walks the parent's tree sees the child's files. It starts at the parent's
//! current `HEAD`: what the parent has not committed is not copied, only
//! reported, because a copy would be a second, silent version of work the
//! parent is still doing.
//!
//! Isolation is strict. Anything that keeps a worktree from being made is an
//! [`IsolationUnavailableError`] the caller turns into a refusal; nothing here ever
//! falls back to running the child in the parent's directory.
//!
//! Every git runs through [`SafeGit`], so a repository's own config names no
//! program that runs while the worktree is made, inspected or removed.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use trogonai_harness_host::{Command, ExitStatus, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_types::{hex, path::is_absolute, path::resolve_against};

use crate::safe_git::{GitSubcommand, SafeGit, SafeGitRefusalError};

mod constants;
use constants::{ADD_ATTEMPTS, CHECKOUT_TIMEOUT, GIT_TIMEOUT, MAX_CHILD_ID_BYTES, MAX_PROJECT_NAME_BYTES};
pub use constants::{BRANCH_PREFIX, MAX_GIT_STDERR_BYTES, MAX_REPORTED_PATHS};

/// A child id that cannot name a worktree directory and branch.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} cannot name a worktree: use letters, digits, '.', '_' or '-', at most 128 bytes")]
pub struct InvalidChildIdError(String);

/// The child a worktree belongs to, in a form that is safe both as one path
/// component and as one git ref component.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorktreeChildId(String);

impl WorktreeChildId {
    /// Keeps an id that can be a directory name and a ref component as is.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidChildIdError`] for an empty or over-long id, one holding
    /// anything but ASCII letters, digits, `.`, `_` or `-`, one starting with
    /// `.` or `-`, or one git would refuse in a ref (`..`, a `.lock` ending).
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidChildIdError> {
        let id = id.into();
        let allowed = id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        let valid = !id.is_empty()
            && id.len() <= MAX_CHILD_ID_BYTES
            && allowed
            && !id.starts_with(['.', '-'])
            && !id.ends_with('.')
            && !id.ends_with(".lock")
            && !id.contains("..");
        if valid {
            Ok(Self(id))
        } else {
            Err(InvalidChildIdError(id))
        }
    }

    /// The id as given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorktreeChildId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The branch a child's worktree sits on: `trogonai/agent-<child id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorktreeBranch(String);

impl WorktreeBranch {
    /// The branch for `child`.
    ///
    /// Infallible because [`WorktreeChildId`] already holds only what a ref
    /// component may.
    #[must_use]
    pub fn for_child(child: &WorktreeChildId) -> Self {
        Self(format!("{BRANCH_PREFIX}{child}"))
    }

    /// The short branch name, as `git branch` takes it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The full ref, as `git worktree list` prints it.
    #[must_use]
    pub fn full_ref(&self) -> String {
        format!("refs/heads/{}", self.0)
    }
}

impl fmt::Display for WorktreeBranch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Text that is not a full git object id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a full git object id")]
pub struct InvalidCommitIdError(String);

/// A full git object id: 40 lowercase hex digits, or 64 in a SHA-256
/// repository.
///
/// Full, so that it names the same commit however many objects are added
/// later, and hex only, so it can never be read as an option or a revision
/// expression.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitId(String);

impl CommitId {
    /// Keeps a full lowercase hex object id.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidCommitIdError`] for anything else.
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidCommitIdError> {
        let id = id.into();
        let hex = id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if hex && matches!(id.len(), 40 | 64) {
            Ok(Self(id))
        } else {
            Err(InvalidCommitIdError(id))
        }
    }

    /// The id as hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which repository a worktree belongs to, as one directory name.
///
/// Built from the repository's git common directory rather than from the
/// directory the parent runs in, so every worktree of one repository, and the
/// parent itself when it is one, agree on the key. The readable part is the
/// repository's directory name; the hash part keeps two clones that share a
/// name apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectKey(String);

impl ProjectKey {
    /// The key for the repository whose common directory is `common_dir`,
    /// an absolute path.
    #[must_use]
    pub fn from_common_dir(common_dir: &Path) -> Self {
        let named = if common_dir.file_name().is_some_and(|name| name == ".git") {
            common_dir.parent().and_then(Path::file_name)
        } else {
            common_dir.file_name()
        };
        let raw = named.map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let raw = raw.strip_suffix(".git").unwrap_or(&raw);
        let mut name: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                    c
                } else {
                    '-'
                }
            })
            .take(MAX_PROJECT_NAME_BYTES)
            .collect();
        // A leading dot would hide the directory and `..` would climb out of
        // the worktrees directory.
        while name.starts_with('.') {
            name.replace_range(..1, "-");
        }
        if name.is_empty() {
            name.push_str("repository");
        }
        let digest = Sha256::digest(common_dir.as_os_str().as_encoded_bytes());
        Self(format!("{name}-{}", hex::encode(&digest[..8])))
    }

    /// The key as a directory name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A path that is not absolute was offered as the agent home.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the agent home must be an absolute path: {0:?}")]
pub struct RelativeAgentHomeError(PathBuf);

/// The directory the agent keeps its own state in, where child worktrees go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHome(PathBuf);

impl AgentHome {
    /// Keeps an absolute agent home.
    ///
    /// # Errors
    ///
    /// Returns [`RelativeAgentHomeError`] for a relative path, which would put the
    /// worktree wherever git happened to run.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, RelativeAgentHomeError> {
        let path = path.into();
        if is_absolute(&path) {
            Ok(Self(path))
        } else {
            Err(RelativeAgentHomeError(path))
        }
    }

    /// The home itself.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// Where `child`'s worktree of the `project` repository goes:
    /// `<home>/worktrees/<project key>/<child id>`.
    #[must_use]
    pub fn worktree_path(&self, project: &ProjectKey, child: &WorktreeChildId) -> PathBuf {
        self.0.join("worktrees").join(project.as_str()).join(child.as_str())
    }
}

/// What git wrote to stderr, cut to [`MAX_GIT_STDERR_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitStderr(String);

impl GitStderr {
    /// Keeps at most [`MAX_GIT_STDERR_BYTES`] of `bytes`, trimmed, with any
    /// invalid UTF-8 replaced.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes);
        Self(prefix_by_bytes(text.trim(), MAX_GIT_STDERR_BYTES).to_owned())
    }

    /// The kept text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitStderr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which git step a failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitStep {
    /// Finding the repository's top level and common directory.
    LocateRepository,
    /// Reading the commit `HEAD` names.
    ReadHead,
    /// Listing uncommitted changes.
    ReadStatus,
    /// Listing the repository's worktrees.
    ListWorktrees,
    /// Making the worktree.
    AddWorktree,
    /// Counting the child's commits.
    CountCommits,
    /// Listing the paths the child's commits changed.
    DiffCommits,
    /// Removing the worktree.
    RemoveWorktree,
    /// Deleting the child's branch.
    DeleteBranch,
    /// Reading which commit the child's branch is on.
    ReadBranch,
}

impl fmt::Display for GitStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LocateRepository => "locate the repository",
            Self::ReadHead => "read HEAD",
            Self::ReadStatus => "read the status",
            Self::ListWorktrees => "list worktrees",
            Self::AddWorktree => "add the worktree",
            Self::CountCommits => "count commits",
            Self::DiffCommits => "diff commits",
            Self::RemoveWorktree => "remove the worktree",
            Self::DeleteBranch => "delete the branch",
            Self::ReadBranch => "read the branch",
        })
    }
}

/// Why a child that asked for a worktree cannot have one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IsolationUnavailableError {
    /// The host cannot run programs, so it cannot run git.
    #[error("this host cannot run programs, so it cannot make a git worktree")]
    NoProcess,
    /// The agent has no home directory to put the worktree in.
    #[error("there is no agent home directory to put the worktree in")]
    NoAgentHome,
    /// Git could not be run with the repository's programs switched off.
    #[error(transparent)]
    Git(#[from] SafeGitRefusalError),
    /// The parent's directory is not inside a git working tree.
    #[error("the parent's directory is not inside a git repository")]
    NotARepository,
    /// The repository has no commit for a worktree to start from.
    #[error("the repository has no commits yet")]
    NoCommits,
    /// The child id cannot name a worktree.
    #[error(transparent)]
    InvalidChildId(#[from] InvalidChildIdError),
    /// A git step failed or answered in a form that could not be read.
    ///
    /// A refused `git worktree add` is this with [`GitStep::AddWorktree`].
    #[error("git could not {step}: {stderr}")]
    GitFailed {
        /// The step that failed.
        step: GitStep,
        /// What git said, or why it could not be run.
        stderr: GitStderr,
    },
}

impl IsolationUnavailableError {
    /// A stable snake_case reason, for whoever reports the refusal.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoProcess => "no_process",
            Self::NoAgentHome => "no_agent_home",
            Self::Git(SafeGitRefusalError::NoTrustedGit) => "git_unavailable",
            Self::Git(_) => "git_refused",
            Self::NotARepository => "not_a_repository",
            Self::NoCommits => "no_commits",
            Self::InvalidChildId(_) => "invalid_child_id",
            Self::GitFailed {
                step: GitStep::AddWorktree,
                ..
            } => "add_failed",
            Self::GitFailed { .. } => "git_failed",
        }
    }

    /// One sentence that tells the model what it can do instead.
    #[must_use]
    pub fn guidance(&self) -> &'static str {
        match self {
            Self::NoProcess | Self::NoAgentHome | Self::Git(_) => {
                "Run the child without isolation; this host cannot make a git worktree."
            }
            Self::NotARepository | Self::NoCommits => {
                "Run without isolation, or initialize a git repository with at least one commit."
            }
            Self::InvalidChildId(_) => "Run the child again; its id cannot name a worktree, so a new one is needed.",
            Self::GitFailed { .. } => "Run without isolation, or ask the user to fix what git reported.",
        }
    }
}

/// Why a child's worktree could not be inspected or cleaned up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorktreeError {
    /// Git could not be run with the repository's programs switched off.
    #[error(transparent)]
    Git(#[from] SafeGitRefusalError),
    /// A git step failed or answered in a form that could not be read.
    #[error("git could not {step}: {stderr}")]
    GitFailed {
        /// The step that failed.
        step: GitStep,
        /// What git said, or why it could not be run.
        stderr: GitStderr,
    },
}

/// What the parent's repository looks like before a child is given a
/// worktree of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreePlan {
    /// The top level of the parent's working tree.
    pub parent_root: PathBuf,
    /// Where the parent works within `parent_root`, relative and empty when
    /// it works at the top.
    ///
    /// A child's worktree is a whole checkout, so a child of a parent rooted
    /// in `repo/svc` works in the `svc` of its worktree; relative paths in its
    /// task then mean what they meant to its parent.
    pub subdirectory: PathBuf,
    /// Which repository this is, as a directory name.
    pub project_key: ProjectKey,
    /// The commit the child starts from: the parent's `HEAD`.
    pub base_commit: CommitId,
    /// Paths the parent has changed and not committed, which the child does
    /// not see, at most [`MAX_REPORTED_PATHS`].
    pub parent_dirty: Vec<String>,
    /// Whether the parent had more uncommitted paths than are named.
    pub parent_dirty_truncated: bool,
    /// The git preflight prepared, which [`provision`] runs with in turn.
    ///
    /// Both steps belong to one spawn in one working tree, so reading the
    /// repository's filter drivers a second time would only repeat a git run.
    git: SafeGit,
}

impl WorktreePlan {
    /// The record of `child`'s worktree at `path`, on `branch`, made from
    /// this plan.
    fn provisioned(&self, path: PathBuf, branch: WorktreeBranch) -> ProvisionedWorktree {
        ProvisionedWorktree {
            path,
            branch,
            base_commit: self.base_commit.clone(),
            parent_root: self.parent_root.clone(),
        }
    }
}

/// A child's worktree that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedWorktree {
    /// Where the checkout is.
    pub path: PathBuf,
    /// The branch it is on.
    pub branch: WorktreeBranch,
    /// The commit it started from.
    pub base_commit: CommitId,
    /// The parent's working tree, which cleanup runs from: a worktree cannot
    /// remove itself.
    pub parent_root: PathBuf,
}

/// What a child did in its worktree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeChanges {
    /// Paths that differ from the base, committed or not, untracked included,
    /// at most [`MAX_REPORTED_PATHS`].
    pub changed_files: Vec<String>,
    /// Commits on the branch beyond the base.
    pub commits_ahead: u64,
    /// Whether more paths changed than are named.
    pub truncated: bool,
}

impl WorktreeChanges {
    /// Whether the child left nothing behind.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed_files.is_empty() && self.commits_ahead == 0
    }
}

/// What became of a finished child's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleanup {
    /// The child changed nothing, so its worktree and branch are gone.
    Removed,
    /// The child changed something, so its worktree and branch stay.
    Kept(WorktreeChanges),
    /// The worktree's directory was already gone, deleted by something other
    /// than the runtime, and its branch holds commits the child made, so the
    /// branch stays while git's record of the directory is cleared.
    ///
    /// Whatever the child had not committed went with the directory; the
    /// changes named are only what its commits hold.
    BranchKept(WorktreeChanges),
}

/// Reads the parent's repository: where it is, which commit a child would
/// start from, and what the parent has not committed.
///
/// # Errors
///
/// Returns an [`IsolationUnavailableError`] when `parent_root` is not in a git
/// working tree, the repository has no commit, or git cannot be run safely.
pub async fn preflight(
    process: &dyn ProcessSpawn,
    parent_root: &Path,
) -> Result<WorktreePlan, IsolationUnavailableError> {
    let git = SafeGit::prepare(process, Some(parent_root)).await?;

    let located = run(
        process,
        &git,
        GitSubcommand::RevParse,
        &[
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--show-prefix",
        ],
        parent_root,
        GIT_TIMEOUT,
    )
    .await
    .map_err(StepFailed::at(GitStep::LocateRepository))?;
    if !located.status.is_success() {
        let stderr = GitStderr::from_bytes(&located.stderr);
        return Err(if stderr.as_str().contains("not a git repository") {
            IsolationUnavailableError::NotARepository
        } else {
            IsolationUnavailableError::GitFailed {
                step: GitStep::LocateRepository,
                stderr,
            }
        });
    }
    let (toplevel, common_dir, subdirectory) =
        parse_locations(&located.stdout, parent_root).ok_or_else(|| IsolationUnavailableError::GitFailed {
            step: GitStep::LocateRepository,
            stderr: GitStderr::from_bytes(&located.stdout),
        })?;

    let head = run(
        process,
        &git,
        GitSubcommand::RevParse,
        &["--verify", "--quiet", "HEAD^{commit}"],
        &toplevel,
        GIT_TIMEOUT,
    )
    .await
    .map_err(StepFailed::at(GitStep::ReadHead))?;
    // `--verify --quiet` exits 1 and prints nothing for an unborn HEAD.
    if head.status == ExitStatus::Code(1) {
        return Err(IsolationUnavailableError::NoCommits);
    }
    let base_commit = parse_commit(&head).ok_or_else(|| IsolationUnavailableError::GitFailed {
        step: GitStep::ReadHead,
        stderr: GitStderr::from_bytes(&head.stderr),
    })?;

    let status = checked(
        process,
        &git,
        GitSubcommand::StatusPorcelain,
        &[],
        &toplevel,
        GitStep::ReadStatus,
    )
    .await?;
    let mut dirty = Vec::new();
    let mut truncated = false;
    for path in parse_porcelain_status(&status.stdout) {
        push_bounded(&mut dirty, &mut truncated, path);
    }

    Ok(WorktreePlan {
        parent_root: toplevel,
        subdirectory,
        project_key: ProjectKey::from_common_dir(&common_dir),
        base_commit,
        parent_dirty: dirty,
        parent_dirty_truncated: truncated,
        git,
    })
}

/// Makes `child`'s worktree at its base commit, on its own branch, under
/// `home`; or finds the one an earlier call already made.
///
/// # Errors
///
/// Returns [`IsolationUnavailableError::GitFailed`] at [`GitStep::AddWorktree`]
/// when git would not add the worktree, for instance because the branch
/// already exists without it, and another [`IsolationUnavailableError`] when git
/// cannot be run safely.
pub async fn provision(
    process: &dyn ProcessSpawn,
    plan: &WorktreePlan,
    home: &AgentHome,
    child: &WorktreeChildId,
) -> Result<ProvisionedWorktree, IsolationUnavailableError> {
    let git = &plan.git;
    let cwd = &plan.parent_root;
    let branch = WorktreeBranch::for_child(child);
    let path = home.worktree_path(&plan.project_key, child);

    let mut attempt = 0;
    loop {
        attempt += 1;
        if let Some(existing) = live_worktree(process, git, cwd, &branch, &path).await? {
            return Ok(plan.provisioned(existing, branch));
        }
        let added = add_on_new_branch(process, git, cwd, &branch, &path, &plan.base_commit).await?;
        let refused = match succeeded(added, GitStep::AddWorktree) {
            Ok(_) => return Ok(plan.provisioned(path, branch)),
            Err(failed) => IsolationUnavailableError::from(failed),
        };
        // A branch of this child's name that no worktree uses and that still
        // sits at the base holds no work: a failed add made it, or an earlier
        // attempt's did. One anywhere else may hold a child's commits, so the
        // refusal stands and nothing is deleted.
        match branch_tip(process, git, cwd, &branch).await? {
            Some(tip) if tip == plan.base_commit => {
                // Git refuses to delete a branch a worktree has checked out,
                // which is what a failed add that registered its worktree
                // after all leaves; the next attempt's listing finds that
                // worktree, so a refusal here is not the answer.
                let _cleared = checked(
                    process,
                    git,
                    GitSubcommand::BranchDelete,
                    &["--", branch.as_str()],
                    cwd,
                    GitStep::DeleteBranch,
                )
                .await;
            }
            Some(_) => return Err(refused),
            None => {}
        }
        if attempt >= ADD_ATTEMPTS {
            return Err(refused);
        }
    }
}

/// What the child changed in `worktree` since its base: uncommitted and
/// untracked paths, paths its commits changed, and how many commits it made.
///
/// # Errors
///
/// Returns a [`WorktreeError`] when git cannot be run safely in the worktree
/// or one of its reads fails.
pub async fn changes(
    process: &dyn ProcessSpawn,
    worktree: &ProvisionedWorktree,
) -> Result<WorktreeChanges, WorktreeError> {
    let git = SafeGit::prepare(process, Some(&worktree.path)).await?;
    let range = format!("{}..HEAD", worktree.base_commit);

    let counted = checked(
        process,
        &git,
        GitSubcommand::RevListCount,
        &[&range],
        &worktree.path,
        GitStep::CountCommits,
    )
    .await?;
    let commits_ahead = std::str::from_utf8(&counted.stdout)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .ok_or_else(|| WorktreeError::GitFailed {
            step: GitStep::CountCommits,
            stderr: GitStderr::from_bytes(&counted.stdout),
        })?;

    // Against the base rather than along the branch, so a child that moved
    // HEAD backwards, or elsewhere, still shows as having changed something.
    let committed = checked(
        process,
        &git,
        GitSubcommand::DiffNameOnly,
        &[worktree.base_commit.as_str(), "HEAD", "--"],
        &worktree.path,
        GitStep::DiffCommits,
    )
    .await?;
    let uncommitted = checked(
        process,
        &git,
        GitSubcommand::StatusPorcelain,
        &[],
        &worktree.path,
        GitStep::ReadStatus,
    )
    .await?;

    let mut changed_files = Vec::new();
    let mut truncated = false;
    for path in parse_nul_paths(&committed.stdout).chain(parse_porcelain_status(&uncommitted.stdout)) {
        if !changed_files.contains(&path) {
            push_bounded(&mut changed_files, &mut truncated, path);
        }
    }
    Ok(WorktreeChanges {
        changed_files,
        commits_ahead,
        truncated,
    })
}

/// Removes `worktree` and deletes its branch when the child changed nothing;
/// keeps both, and says what changed, otherwise.
///
/// Removal runs from the parent's working tree. `git worktree remove` runs
/// without `--force`, so git refuses on its own if anything appeared between
/// the check and the removal.
///
/// A worktree whose directory was deleted by hand is cleared from git's list
/// and its branch deleted when the branch is still at the base, or kept and
/// reported as [`Cleanup::BranchKept`] when it holds commits.
///
/// # Errors
///
/// Returns a [`WorktreeError`] when the changes cannot be read, or git would
/// not remove the worktree or delete the branch.
pub async fn remove_if_unchanged(
    process: &dyn ProcessSpawn,
    worktree: &ProvisionedWorktree,
) -> Result<Cleanup, WorktreeError> {
    let found = match changes(process, worktree).await {
        Ok(found) => found,
        Err(error) => {
            // Spawning git in a directory that no longer exists fails exactly
            // as a missing git does, so a failure here is checked against
            // git's own list, from the parent, before it is believed. Only
            // the failure path pays for the listing.
            let git = SafeGit::prepare(process, Some(&worktree.parent_root)).await?;
            let listed =
                listed_worktree(process, &git, &worktree.parent_root, &worktree.branch, &worktree.path).await?;
            return match listed {
                Some(listed) if !listed.prunable => Err(error),
                listed => settle_missing(process, &git, worktree, listed).await,
            };
        }
    };
    if !found.is_empty() {
        return Ok(Cleanup::Kept(found));
    }
    let git = SafeGit::prepare(process, Some(&worktree.parent_root)).await?;
    let path_argument = worktree.path.to_string_lossy().into_owned();
    checked(
        process,
        &git,
        GitSubcommand::WorktreeRemove,
        &["--", &path_argument],
        &worktree.parent_root,
        GitStep::RemoveWorktree,
    )
    .await?;
    checked(
        process,
        &git,
        GitSubcommand::BranchDelete,
        &["--", worktree.branch.as_str()],
        &worktree.parent_root,
        GitStep::DeleteBranch,
    )
    .await?;
    Ok(Cleanup::Removed)
}

/// Puts `worktree` back at its path and on its branch when a cleanup removed
/// it, so a child that is reopened works where its session says it does.
///
/// A worktree that still exists is left alone. One whose directory was
/// deleted by hand is cleared from git's list first, since git refuses to add
/// a worktree over a missing one it still lists. One whose branch outlived it is
/// checked out on that branch again; otherwise the branch is made afresh at
/// the base commit, which is all a removed worktree ever held.
///
/// # Errors
///
/// Returns [`IsolationUnavailableError::GitFailed`] at [`GitStep::AddWorktree`]
/// when git would not add the worktree back, and another
/// [`IsolationUnavailableError`] when git cannot be run safely.
pub async fn restore(
    process: &dyn ProcessSpawn,
    worktree: &ProvisionedWorktree,
) -> Result<(), IsolationUnavailableError> {
    let git = SafeGit::prepare(process, Some(&worktree.parent_root)).await?;
    let cwd = &worktree.parent_root;
    if live_worktree(process, &git, cwd, &worktree.branch, &worktree.path)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let fresh = add_on_new_branch(
        process,
        &git,
        cwd,
        &worktree.branch,
        &worktree.path,
        &worktree.base_commit,
    )
    .await?;
    if fresh.status.is_success() {
        return Ok(());
    }
    // `-b` refuses a branch that already exists, which is the branch this
    // worktree was on: check it out there again instead.
    let path_argument = worktree.path.to_string_lossy();
    checked_within(
        process,
        &git,
        GitSubcommand::WorktreeAdd,
        &["--", &path_argument, worktree.branch.as_str()],
        cwd,
        GitStep::AddWorktree,
        CHECKOUT_TIMEOUT,
    )
    .await?;
    Ok(())
}

/// Runs one hardened git subcommand in `cwd`, turning a failure to run at all
/// into what the caller reports.
async fn run(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    subcommand: GitSubcommand,
    arguments: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Result<ProcessOutput, GitStderr> {
    let mut command: Command = git
        .command(
            subcommand
                .hardened()
                .iter()
                .chain(arguments)
                .map(|argument| (*argument).to_owned()),
        )
        .current_dir(cwd)
        .timeout(timeout);
    // A prompt for credentials or an editor would wait for a keyboard no
    // one is at.
    command.env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    process
        .run(command)
        .await
        .map_err(|error: ProcessError| GitStderr::from_bytes(error.to_string().as_bytes()))
}

/// A git step that failed, before the caller says which error carries it.
///
/// Preflight and provisioning report an [`IsolationUnavailableError`], inspection
/// and cleanup a [`WorktreeError`]; the steps they share are written once.
struct StepFailed {
    step: GitStep,
    stderr: GitStderr,
}

impl StepFailed {
    /// Blames a git that could not be run at all on `step`.
    fn at(step: GitStep) -> impl FnOnce(GitStderr) -> Self {
        move |stderr| Self { step, stderr }
    }
}

impl From<StepFailed> for IsolationUnavailableError {
    fn from(failed: StepFailed) -> Self {
        Self::GitFailed {
            step: failed.step,
            stderr: failed.stderr,
        }
    }
}

impl From<StepFailed> for WorktreeError {
    fn from(failed: StepFailed) -> Self {
        Self::GitFailed {
            step: failed.step,
            stderr: failed.stderr,
        }
    }
}

/// `output`, when its git exited successfully; a failure of `step` otherwise.
fn succeeded(output: ProcessOutput, step: GitStep) -> Result<ProcessOutput, StepFailed> {
    if output.status.is_success() {
        Ok(output)
    } else {
        Err(StepFailed {
            step,
            stderr: GitStderr::from_bytes(&output.stderr),
        })
    }
}

/// [`run`] within [`GIT_TIMEOUT`], where any exit but success is a failure of
/// `step`.
async fn checked(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    subcommand: GitSubcommand,
    arguments: &[&str],
    cwd: &Path,
    step: GitStep,
) -> Result<ProcessOutput, StepFailed> {
    checked_within(process, git, subcommand, arguments, cwd, step, GIT_TIMEOUT).await
}

/// [`checked`] with a timeout of the caller's choosing.
async fn checked_within(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    subcommand: GitSubcommand,
    arguments: &[&str],
    cwd: &Path,
    step: GitStep,
    timeout: Duration,
) -> Result<ProcessOutput, StepFailed> {
    let output = run(process, git, subcommand, arguments, cwd, timeout)
        .await
        .map_err(StepFailed::at(step))?;
    succeeded(output, step)
}

/// A child's worktree as git lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    /// Where git says it is.
    path: PathBuf,
    /// Whether git marks it prunable: its directory is gone.
    ///
    /// Git 2.31 and later say so; an older git lists a deleted worktree like
    /// any other.
    prunable: bool,
}

/// The worktree of `path`'s project and child on `branch` git lists, if it
/// lists one.
async fn listed_worktree(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    cwd: &Path,
    branch: &WorktreeBranch,
    path: &Path,
) -> Result<Option<Listed>, StepFailed> {
    let tail = worktree_tail(path);
    let listed = run(process, git, GitSubcommand::WorktreeList, &[], cwd, GIT_TIMEOUT)
        .await
        .map_err(StepFailed::at(GitStep::ListWorktrees))?;
    if !refused_nul_switch(&listed) {
        let listed = succeeded(listed, GitStep::ListWorktrees)?;
        return Ok(find_worktree(&listed.stdout, branch, &tail));
    }
    // A git older than 2.36 has no `-z` for this listing, and prints each
    // path raw, one field per line. A path of ours holding a newline could
    // not be told apart from the fields after it, so it is refused rather
    // than looked for.
    if path.as_os_str().as_encoded_bytes().contains(&b'\n') {
        return Err(StepFailed {
            step: GitStep::ListWorktrees,
            stderr: GitStderr::from_bytes(OLD_GIT_NEWLINE_PATH.as_bytes()),
        });
    }
    let listed = checked(
        process,
        git,
        GitSubcommand::WorktreeListLines,
        &[],
        cwd,
        GitStep::ListWorktrees,
    )
    .await?;
    let records = worktree_lines_as_records(&listed.stdout).ok_or_else(|| StepFailed {
        step: GitStep::ListWorktrees,
        stderr: GitStderr::from_bytes(OLD_GIT_UNREADABLE_LIST.as_bytes()),
    })?;
    // A newline-separated listing can still be split into whole records by
    // a path crafted to hold them, so the one found must be exactly where the
    // runtime put it, not merely end in the same two components.
    match find_worktree(&records, branch, &tail) {
        Some(listed) if listed.path != path => Err(StepFailed {
            step: GitStep::ListWorktrees,
            stderr: GitStderr::from_bytes(OLD_GIT_UNREADABLE_LIST.as_bytes()),
        }),
        listed => Ok(listed),
    }
}

/// Why a git older than 2.36 cannot list the worktree the runtime looks for.
const OLD_GIT_NEWLINE_PATH: &str = "this git is older than 2.36 and has no `worktree list -z`, so it cannot list \
                                    a worktree whose path holds a newline; use git 2.36 or later, or an agent \
                                    home whose path has none";

/// Why the listing of a git older than 2.36 was not read.
const OLD_GIT_UNREADABLE_LIST: &str = "this git is older than 2.36 and has no `worktree list -z`, and its \
                                       newline-separated listing could not be read safely (a worktree path may \
                                       hold a newline, or the child's worktree is listed under a path other than \
                                       the one it was made at); use git 2.36 or later";

/// Whether git refused `worktree list -z` as a switch it does not know,
/// as every git before 2.36 does.
fn refused_nul_switch(output: &ProcessOutput) -> bool {
    // 129 is the exit of git's option parser on a usage error.
    output.status == ExitStatus::Code(129) && String::from_utf8_lossy(&output.stderr).contains("unknown switch `z'")
}

/// Where the child's worktree is, when git lists it and its directory is
/// still there.
///
/// One git lists whose directory is gone is cleared from the list instead,
/// so the caller can add it again: git refuses to add a worktree over one it
/// still lists, and an entry with no directory holds nothing to keep.
async fn live_worktree(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    cwd: &Path,
    branch: &WorktreeBranch,
    path: &Path,
) -> Result<Option<PathBuf>, StepFailed> {
    match listed_worktree(process, git, cwd, branch, path).await? {
        Some(listed) if listed.prunable => {
            forget_worktree(process, git, cwd, &listed.path).await?;
            Ok(None)
        }
        listed => Ok(listed.map(|listed| listed.path)),
    }
}

/// Clears a worktree whose directory is gone from git's list.
///
/// `git worktree remove` rather than `git worktree prune`: it touches this
/// one entry, where a prune would clear every stale entry in the user's
/// repository.
async fn forget_worktree(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    cwd: &Path,
    listed: &Path,
) -> Result<(), StepFailed> {
    let path_argument = listed.to_string_lossy();
    checked(
        process,
        git,
        GitSubcommand::WorktreeRemove,
        &["--", &path_argument],
        cwd,
        GitStep::RemoveWorktree,
    )
    .await?;
    Ok(())
}

/// The commit `branch` is on, or `None` when there is no such branch.
async fn branch_tip(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    cwd: &Path,
    branch: &WorktreeBranch,
) -> Result<Option<CommitId>, StepFailed> {
    let commit = format!("{}^{{commit}}", branch.full_ref());
    let read = run(
        process,
        git,
        GitSubcommand::RevParse,
        &["--verify", "--quiet", &commit],
        cwd,
        GIT_TIMEOUT,
    )
    .await
    .map_err(StepFailed::at(GitStep::ReadBranch))?;
    // `--verify --quiet` exits 1 and prints nothing for a missing ref.
    if read.status == ExitStatus::Code(1) {
        return Ok(None);
    }
    parse_commit(&read).map(Some).ok_or_else(|| StepFailed {
        step: GitStep::ReadBranch,
        stderr: GitStderr::from_bytes(&read.stderr),
    })
}

/// Settles a worktree whose directory is gone: clears `listed` from git's
/// list, then deletes the branch if it is still at the base, or keeps it and
/// says what its commits changed.
///
/// Only a branch exactly at the base is deleted. One anywhere else holds
/// commits the child made, or was moved by hand, and neither is the
/// runtime's to throw away.
async fn settle_missing(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    worktree: &ProvisionedWorktree,
    listed: Option<Listed>,
) -> Result<Cleanup, WorktreeError> {
    let cwd = &worktree.parent_root;
    if let Some(listed) = listed {
        forget_worktree(process, git, cwd, &listed.path).await?;
    }
    let Some(tip) = branch_tip(process, git, cwd, &worktree.branch).await? else {
        return Ok(Cleanup::Removed);
    };
    if tip == worktree.base_commit {
        checked(
            process,
            git,
            GitSubcommand::BranchDelete,
            &["--", worktree.branch.as_str()],
            cwd,
            GitStep::DeleteBranch,
        )
        .await?;
        return Ok(Cleanup::Removed);
    }
    let full_ref = worktree.branch.full_ref();
    let range = format!("{}..{full_ref}", worktree.base_commit);
    let counted = checked(
        process,
        git,
        GitSubcommand::RevListCount,
        &[&range],
        cwd,
        GitStep::CountCommits,
    )
    .await?;
    let commits_ahead = std::str::from_utf8(&counted.stdout)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .ok_or_else(|| WorktreeError::GitFailed {
            step: GitStep::CountCommits,
            stderr: GitStderr::from_bytes(&counted.stdout),
        })?;
    let committed = checked(
        process,
        git,
        GitSubcommand::DiffNameOnly,
        &[worktree.base_commit.as_str(), &full_ref, "--"],
        cwd,
        GitStep::DiffCommits,
    )
    .await?;
    let mut changed_files = Vec::new();
    let mut truncated = false;
    for path in parse_nul_paths(&committed.stdout) {
        push_bounded(&mut changed_files, &mut truncated, path);
    }
    Ok(Cleanup::BranchKept(WorktreeChanges {
        changed_files,
        commits_ahead,
        truncated,
    }))
}

/// Runs `git worktree add -b <branch> -- <path> <start>`.
///
/// Only a git that could not run is an error here: whether a refused add is
/// final is the caller's call, since a restore tries the existing branch next.
async fn add_on_new_branch(
    process: &dyn ProcessSpawn,
    git: &SafeGit,
    cwd: &Path,
    branch: &WorktreeBranch,
    path: &Path,
    start: &CommitId,
) -> Result<ProcessOutput, StepFailed> {
    let path_argument = path.to_string_lossy();
    run(
        process,
        git,
        GitSubcommand::WorktreeAdd,
        &[
            "-b",
            branch.as_str(),
            // Ends option parsing, so neither the path nor the commit can be
            // read as a flag whatever the agent home is called.
            "--",
            &path_argument,
            start.as_str(),
        ],
        cwd,
        CHECKOUT_TIMEOUT,
    )
    .await
    .map_err(StepFailed::at(GitStep::AddWorktree))
}

fn push_bounded(paths: &mut Vec<String>, truncated: &mut bool, path: String) {
    if paths.len() < MAX_REPORTED_PATHS {
        paths.push(path);
    } else {
        *truncated = true;
    }
}

/// Reads the top level, the common directory and the prefix `rev-parse`
/// printed.
///
/// A git older than 2.31 does not know `--path-format` and echoes it back as
/// its first line, then prints the common directory relative to `cwd`; that
/// answer is resolved here instead. At the top level the prefix is an empty
/// line, so a missing third line is the empty prefix. A prefix that is not a
/// plain relative path below the top level is refused: it would put the
/// child's root outside its worktree.
fn parse_locations(stdout: &[u8], cwd: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let text = std::str::from_utf8(stdout).ok()?;
    let mut lines = text.lines().filter(|line| !line.is_empty());
    let mut toplevel = lines.next()?;
    if toplevel == "--path-format=absolute" {
        toplevel = lines.next()?;
    }
    let common = lines.next()?;
    let subdirectory = PathBuf::from(lines.next().unwrap_or(""));
    if !subdirectory
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return None;
    }
    let toplevel = PathBuf::from(toplevel);
    if !is_absolute(&toplevel) {
        return None;
    }
    // Normalized so two spellings of one common directory give one
    // [`ProjectKey`]; an absolute answer replaces `cwd` entirely.
    Some((toplevel, resolve_against(cwd, Path::new(common)), subdirectory))
}

fn parse_commit(output: &ProcessOutput) -> Option<CommitId> {
    if !output.status.is_success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    CommitId::new(text.trim()).ok()
}

/// The paths of a `status --porcelain=v1 -z --no-renames` listing.
///
/// Each record is two status letters, a space and one path, so the path is
/// everything after the third byte.
fn parse_porcelain_status(stdout: &[u8]) -> impl Iterator<Item = String> + '_ {
    stdout
        .split(|byte| *byte == 0)
        .filter(|record| record.len() > 3)
        .map(|record| String::from_utf8_lossy(&record[3..]).into_owned())
}

/// The paths of a NUL-separated name listing.
fn parse_nul_paths(stdout: &[u8]) -> impl Iterator<Item = String> + '_ {
    stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
}

/// The path of the worktree a `worktree list --porcelain -z` listing shows
/// on `branch` at a path ending in `tail` (`<project key>/<child id>`).
///
/// The path is matched by its last two components, not in full: git prints
/// the path with symbolic links resolved, which the agent home may not be.
fn find_worktree(stdout: &[u8], branch: &WorktreeBranch, tail: &Path) -> Option<Listed> {
    let full_ref = branch.full_ref();
    let mut path: Option<PathBuf> = None;
    let mut on_branch = false;
    let mut prunable = false;
    for field in stdout.split(|byte| *byte == 0) {
        if field.is_empty() {
            if let Some(found) = path.take().filter(|_| on_branch)
                && found.ends_with(tail)
            {
                return Some(Listed { path: found, prunable });
            }
            on_branch = false;
            prunable = false;
            continue;
        }
        let field = String::from_utf8_lossy(field);
        if let Some(listed) = field.strip_prefix("worktree ") {
            path = Some(PathBuf::from(listed));
        } else if let Some(listed) = field.strip_prefix("branch ") {
            on_branch = listed == full_ref;
        } else if field == "prunable" || field.starts_with("prunable ") {
            prunable = true;
        }
    }
    path.filter(|found| on_branch && found.ends_with(tail))
        .map(|path| Listed { path, prunable })
}

/// The newline-separated `worktree list --porcelain` of a git older than
/// 2.36, rewritten as the NUL-separated records [`find_worktree`] reads, or
/// `None` when any record is not exactly what git writes for one worktree.
///
/// Such a git prints a path raw, so a newline in any worktree's path makes
/// its tail a line of its own, read as a field or as a record of its own.
/// Git writes each record's fields in one order: `worktree`, then `bare`, or
/// `HEAD` and then `branch` or `detached`; then `locked` and `prunable`, each
/// at most once. A record holding anything else, or these out of order or
/// twice, is refused whole instead of read: a spilled tail that happens to
/// look like a field would otherwise be taken for one.
fn worktree_lines_as_records(stdout: &[u8]) -> Option<Vec<u8>> {
    let body = stdout.strip_suffix(b"\n")?;
    let mut records = Vec::with_capacity(stdout.len());
    let lines: Vec<&[u8]> = body.split(|byte| *byte == b'\n').collect();
    // Every record ends with a blank line, the last one included.
    let (last, lines) = lines.split_last()?;
    if !last.is_empty() {
        return None;
    }
    if lines.is_empty() {
        return Some(records);
    }
    for record in lines.split(|line| line.is_empty()) {
        if !is_one_worktree_record(record) {
            return None;
        }
        for line in record {
            records.extend_from_slice(line);
            records.push(0);
        }
        records.push(0);
    }
    Some(records)
}

/// Whether `lines` are, in order, the fields git writes for one worktree.
fn is_one_worktree_record(lines: &[&[u8]]) -> bool {
    let mut lines = lines.iter().copied().peekable();
    let Some(path) = lines.next().and_then(|line| line.strip_prefix(b"worktree ")) else {
        return false;
    };
    if path.is_empty() {
        return false;
    }
    if lines.next_if(|line| *line == b"bare").is_none() {
        let has_head = lines
            .next()
            .and_then(|line| line.strip_prefix(b"HEAD "))
            .is_some_and(|head| !head.is_empty());
        let has_checkout = lines.next().is_some_and(|line| {
            line == b"detached" || line.strip_prefix(b"branch ").is_some_and(|name| !name.is_empty())
        });
        if !has_head || !has_checkout {
            return false;
        }
    }
    lines.next_if(|line| is_field(line, b"locked"));
    lines.next_if(|line| is_field(line, b"prunable"));
    lines.next().is_none()
}

/// Whether `line` is the field `name`, alone or with a reason after a space.
fn is_field(line: &[u8], name: &[u8]) -> bool {
    line.strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b" "))
}

/// The last two components of `path`, which name a worktree's project key
/// and child id.
fn worktree_tail(path: &Path) -> PathBuf {
    let mut parts: Vec<_> = path.components().rev().take(2).collect();
    parts.reverse();
    parts.into_iter().collect()
}

#[cfg(test)]
#[path = "worktree_tests.rs"]
mod tests;
