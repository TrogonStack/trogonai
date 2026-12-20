use std::time::Duration;

/// How many changed paths a [`WorktreeChanges`] or a [`WorktreePlan`] names
/// before it stops and says it stopped.
///
/// A child that rewrote a generated tree would otherwise hand the parent a
/// report larger than anything it can read.
pub const MAX_REPORTED_PATHS: usize = 100;

/// How much of git's stderr a failure carries.
pub const MAX_GIT_STDERR_BYTES: usize = 2048;

/// How long one git read may take before it counts as failed.
pub(super) const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a checkout may take; a large repository's first checkout is the
/// one slow thing here.
pub(super) const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(600);

/// The longest child id a worktree is named after.
pub(super) const MAX_CHILD_ID_BYTES: usize = 128;

/// The longest repository name a [`ProjectKey`] keeps.
pub(super) const MAX_PROJECT_NAME_BYTES: usize = 48;

/// The prefix every child branch carries, so a person reading `git branch`
/// can tell which branches the runtime made.
pub const BRANCH_PREFIX: &str = "trogonai/agent-";

/// How many times [`provision`] tries `git worktree add` before it reports
/// the refusal.
///
/// Concurrent adds from one repository race inside git (one add can read a
/// sibling's half-written administrative directory and fail), and an add
/// that fails after making its branch leaves that branch behind, which every
/// later `add -b` refuses. A retry clears such a branch and tries again; a
/// refusal that survives every attempt is a real one. The retry is
/// immediate: this crate has no timer, and the race is over by the time git
/// has been spawned again.
pub(super) const ADD_ATTEMPTS: usize = 3;

/// Why a git older than 2.36 cannot list the worktree the runtime looks for.
pub(super) const OLD_GIT_NEWLINE_PATH: &str = "this git is older than 2.36 and has no `worktree list -z`, so it \
                                               cannot list a worktree whose path holds a newline; use git 2.36 or \
                                               later, or an agent home whose path has none";

/// Why the listing of a git older than 2.36 was not read.
pub(super) const OLD_GIT_UNREADABLE_LIST: &str = "this git is older than 2.36 and has no `worktree list -z`, and \
                                                  its newline-separated listing could not be read safely (a \
                                                  worktree path may hold a newline); use git 2.36 or later";
