//! The git worktrees a runtime gives the children that ask to be isolated.
//!
//! Isolation is strict. A child that asked for a worktree and cannot have one
//! is refused before anything about it is saved; it is never started in its
//! parent's checkout instead. Cleanup is the opposite: it is best effort,
//! because by then the child's work is done, and a worktree that could not be
//! inspected or removed is left where it is and reported rather than failing
//! the parent's turn.

use std::path::PathBuf;

use trogonai_harness_host::{Host, ProcessSpawn};
use trogonai_harness_session::WorkspaceRoot;
use trogonai_harness_subagent::ChildIsolation;
use trogonai_harness_subagent::child_worktree::{ChildWorktree, WorktreeReport};
use trogonai_harness_subagent::control_store::Record;
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_types::SessionId;
use trogonai_harness_workspace::worktree::{
    self, AgentHome, Cleanup, IsolationUnavailableError, WorktreeChildId, WorktreePlan,
};

use super::runtime::Runtime;
use trogonai_harness_subagent::limits::MAX_PAGE_LIMIT;
use trogonai_harness_subagent::manager::tree::{TreeCursor, TreeQuery};
use trogonai_harness_subagent::paging::PageLimit;

/// What a runtime needs to give a child a worktree of its own: a way to run
/// git, a home to put the worktree in, and the checkout it is made from.
///
/// Any of the three may be missing, and then every request for isolation is
/// refused with the reason; nothing else about the runtime changes.
pub struct ChildWorktrees<'call> {
    process: Option<&'call dyn ProcessSpawn>,
    home: Option<AgentHome>,
    parent_root: Option<PathBuf>,
}

impl<'call> ChildWorktrees<'call> {
    /// A runtime that cannot isolate anything, rooted at `parent_root`.
    #[must_use]
    pub fn unavailable(parent_root: Option<PathBuf>) -> Self {
        Self {
            process: None,
            home: None,
            parent_root,
        }
    }

    /// The same, able to run git through `process` and to put worktrees in
    /// `home`.
    ///
    /// A home that is not valid UTF-8 is treated as no home at all: the
    /// worktree path becomes the child session's recorded workspace root,
    /// which is text.
    #[must_use]
    pub fn with(mut self, process: Option<&'call dyn ProcessSpawn>, home: Option<AgentHome>) -> Self {
        self.process = process;
        self.home = home.filter(|home| home.as_path().to_str().is_some());
        self
    }

    fn parts(&self) -> Result<(&'call dyn ProcessSpawn, &AgentHome), IsolationUnavailableError> {
        let process = self.process.ok_or(IsolationUnavailableError::NoProcess)?;
        let home = self.home.as_ref().ok_or(IsolationUnavailableError::NoAgentHome)?;
        Ok((process, home))
    }

    /// Reads the parent's repository for a child about to be isolated.
    ///
    /// # Errors
    ///
    /// [`IsolationUnavailableError`] naming why no worktree can be made.
    pub async fn preflight(&self) -> Result<WorktreePlan, IsolationUnavailableError> {
        let (process, _) = self.parts()?;
        let parent_root = self
            .parent_root
            .as_deref()
            .ok_or(IsolationUnavailableError::NotARepository)?;
        worktree::preflight(process, parent_root).await
    }

    /// The plan for a child asking for `isolation`: `None` for a shared
    /// child, which needs no worktree and reads nothing.
    ///
    /// # Errors
    ///
    /// [`IsolationUnavailableError`] naming why an isolated child cannot have one.
    pub async fn plan_for(&self, isolation: ChildIsolation) -> Result<Option<WorktreePlan>, IsolationUnavailableError> {
        if isolation.is_shared() {
            return Ok(None);
        }
        self.preflight().await.map(Some)
    }

    /// Whether anything could ever have been isolated here.
    ///
    /// Without a process no worktree was made, removed or put back, so a run
    /// that never offered isolation skips reading records for one.
    fn configured(&self) -> bool {
        self.process.is_some()
    }

    /// Makes `child`'s worktree from `plan`, or finds the one an earlier
    /// attempt made, and the workspace root its session starts in.
    ///
    /// # Errors
    ///
    /// [`IsolationUnavailableError`] when git would not make it, or the child id
    /// or the path it lands at cannot name one.
    pub async fn provision(
        &self,
        plan: &WorktreePlan,
        child: &SessionId,
    ) -> Result<(ChildWorktree, WorkspaceRoot), IsolationUnavailableError> {
        let (process, home) = self.parts()?;
        let child_id = WorktreeChildId::new(child.as_str())?;
        let made = ChildWorktree::provisioned(plan, worktree::provision(process, plan, home, &child_id).await?);
        let root = made.workspace_root().ok_or(IsolationUnavailableError::NoAgentHome)?;
        Ok((made, root))
    }

    /// Removes `recorded`'s worktree if the child left nothing in it, and
    /// says what became of it.
    pub async fn finish(&self, recorded: &ChildWorktree) -> WorktreeReport {
        if recorded.removed {
            return WorktreeReport::recorded(recorded);
        }
        let Some(process) = self.process else {
            return WorktreeReport::with_error(recorded, &IsolationUnavailableError::NoProcess);
        };
        match worktree::remove_if_unchanged(process, &recorded.as_provisioned()).await {
            Ok(Cleanup::Removed) => WorktreeReport::recorded(&ChildWorktree {
                removed: true,
                ..recorded.clone()
            }),
            Ok(Cleanup::Kept(changes)) => WorktreeReport::with_changes(recorded, changes),
            // Its directory was deleted by hand; the branch with the child's
            // commits is all that is left, so no path is reported.
            Ok(Cleanup::BranchKept(changes)) => WorktreeReport {
                path: None,
                ..WorktreeReport::with_changes(recorded, changes)
            },
            Err(error) => WorktreeReport::with_error(recorded, &error),
        }
    }

    /// Puts a removed worktree back so a reopened child works where its
    /// session says it does.
    ///
    /// # Errors
    ///
    /// [`IsolationUnavailableError`] when git would not add it back.
    pub async fn restore(&self, recorded: &ChildWorktree) -> Result<(), IsolationUnavailableError> {
        let (process, _) = self.parts()?;
        worktree::restore(process, &recorded.as_provisioned()).await
    }
}

/// What a host keeps so the runtimes it builds can isolate children: the
/// host whose process runs git and the home worktrees go under.
///
/// Built once per host and lent to each runtime through
/// [`Runtime::with_worktree_support`].
#[derive(Clone, Default)]
pub struct WorktreeSupport {
    host: Option<Host>,
    home: Option<AgentHome>,
}

impl WorktreeSupport {
    /// Support running git through `host`, when the run allows isolation at
    /// all, with worktrees under `profile`'s worktrees directory.
    #[must_use]
    pub fn new(host: Option<Host>, profile: Option<&trogonai_harness_types::Profile>) -> Self {
        Self {
            host,
            home: profile.and_then(agent_home_for),
        }
    }
}

/// The agent home a host built on `profile` makes child worktrees under, so
/// they land in [`Profile::worktrees_dir`](trogonai_harness_types::Profile::worktrees_dir).
///
/// The profile root rather than its worktrees directory, because the agent
/// home adds that directory itself; the test below holds the two together.
fn agent_home_for(profile: &trogonai_harness_types::Profile) -> Option<AgentHome> {
    AgentHome::new(profile.root()).ok()
}

/// Puts `worktree`'s briefing in front of `content` when `opening_history`
/// shows the child has not had a turn yet.
///
/// Told once, at the top of the child's first turn, and kept in its history
/// from then on like anything else it was asked.
pub(crate) fn brief_first_turn<Turn>(worktree: Option<&ChildWorktree>, opening_history: &[Turn], content: &mut String) {
    if let Some(worktree) = worktree
        && opening_history.is_empty()
    {
        *content = worktree.brief(content);
    }
}

/// Whether a child in `record` has finished for good, so its worktree can go.
///
/// A one-off child that completed, failed or was cancelled never runs again,
/// and neither does a closed child until it is reopened, which restores it.
fn finished(record: &Record) -> bool {
    match record.state {
        State::Archived => true,
        State::Completed | State::Failed | State::Cancelled => record.mode == Mode::OneOff,
        _ => false,
    }
}

impl<'call> Runtime<'call> {
    /// Lets this runtime isolate children through `support`.
    #[must_use]
    pub fn with_worktree_support(self, support: &'call WorktreeSupport) -> Self {
        self.with_worktrees(support.host.as_ref().and_then(Host::process), support.home.clone())
    }

    /// The worktree `child`'s control record names, if it names one.
    ///
    /// Not read at all by a runtime that cannot isolate, so shared-only runs
    /// pay nothing for the feature.
    async fn recorded_worktree(&self, child: &SessionId) -> Option<(Record, ChildWorktree)> {
        if !self.worktrees.configured() {
            return None;
        }
        let record = self.scheduler.read_control(child).await.ok()??;
        let worktree = record.worktree.clone()?;
        Some((record, worktree))
    }

    /// Writes down whether `child`'s worktree is gone, so a later cleanup or
    /// reopen knows without asking git.
    async fn mark_worktree_removed(&self, child: &SessionId, removed: bool) {
        let written = async {
            let mut transaction = self.scheduler.lock(self.host, child).await.ok()?;
            let mut record = transaction.control().load().await.ok()?;
            let worktree = record.worktree.as_mut()?;
            if worktree.removed == removed {
                return Some(());
            }
            worktree.removed = removed;
            transaction.control().save(&record).await.ok()
        }
        .await;
        if written.is_none() {
            self.host.tracer.write_log(
                "subagent",
                format_args!(
                    "worktree state not recorded child_id={} removed={removed}",
                    child.as_str()
                ),
            );
        }
    }

    /// Cleans up `child`'s worktree if the child has finished for good, and
    /// says what to tell the parent.
    ///
    /// A child still able to run is reported as it stands, unread: its
    /// changes are not final, and reading them is not free.
    pub(super) async fn settle_worktree(&self, child: &SessionId) -> Option<WorktreeReport> {
        self.settle_worktree_when(child, finished).await
    }

    /// [`Self::settle_worktree`] for a managed run that has just ended.
    ///
    /// Its control record does not follow the run to a terminal state, the
    /// managed registry does; the caller knows the run is over, and a run is
    /// one-off, so it never runs again.
    pub(super) async fn settle_finished_run_worktree(&self, child: &SessionId) -> Option<WorktreeReport> {
        self.settle_worktree_when(child, |_| true).await
    }

    async fn settle_worktree_when(
        &self,
        child: &SessionId,
        is_finished: impl Fn(&Record) -> bool,
    ) -> Option<WorktreeReport> {
        let (record, worktree) = self.recorded_worktree(child).await?;
        let report = if is_finished(&record) {
            let report = self.worktrees.finish(&worktree).await;
            if report.removed && !worktree.removed {
                self.mark_worktree_removed(child, true).await;
            }
            if let Some(error) = &report.cleanup_error {
                self.host.tracer.write_log(
                    "subagent",
                    format_args!("worktree cleanup failed child_id={} outcome={error}", child.as_str()),
                );
            }
            report
        } else {
            WorktreeReport::recorded(&worktree)
        };
        Some(report)
    }

    /// Cleans up the worktree of every child in this root's tree that has
    /// finished for good but whose worktree was never settled.
    ///
    /// Run after a restart's recovery pass. A one-off child whose answer was
    /// committed before the restart is promoted to completed by that pass,
    /// with nobody left to settle it the way a live finish does; and a host
    /// that stopped between a child's finish and its cleanup left the same
    /// thing behind. A worktree already removed is passed over by its record;
    /// one that was kept for its changes is read again and kept again.
    ///
    /// Best effort, like every cleanup: a page that will not be read ends the
    /// sweep, and the next host's recovery pass tries again.
    pub(super) async fn settle_recovered_worktrees(&self) {
        if !self.worktrees.configured() {
            return;
        }
        let Ok(limit) = PageLimit::new(MAX_PAGE_LIMIT) else {
            return;
        };
        let mut cursor: Option<TreeCursor> = None;
        let mut restarts = 0usize;
        loop {
            let query = TreeQuery {
                root_id: self.root_id.clone(),
                cursor,
                anchor_id: None,
                limit,
            };
            let Ok(snapshot) = self.manager.snapshot(self.host, &query).await else {
                return;
            };
            if snapshot.restart_required {
                restarts += 1;
                if restarts > crate::subagent_execution::owner::MAX_RECOVERY_SNAPSHOT_RESTARTS {
                    return;
                }
                cursor = None;
                continue;
            }
            // A child still able to run is left as it is, and one whose
            // worktree is already gone is passed over without asking git.
            for node in &snapshot.nodes {
                self.settle_worktree(&node.child_id).await;
            }
            cursor = snapshot.next_cursor;
            if cursor.is_none() {
                return;
            }
        }
    }

    /// Puts back the worktree of a reopened child whose worktree a cleanup
    /// removed.
    ///
    /// A failure is logged rather than returned: the reopen itself committed,
    /// and the child's own tools will say the directory is missing.
    pub(super) async fn restore_worktree(&self, child: &SessionId) {
        let Some((_, worktree)) = self.recorded_worktree(child).await else {
            return;
        };
        if !worktree.removed {
            return;
        }
        match self.worktrees.restore(&worktree).await {
            Ok(()) => self.mark_worktree_removed(child, false).await,
            Err(error) => self.host.tracer.write_log(
                "subagent",
                format_args!("worktree restore failed child_id={} outcome={error}", child.as_str()),
            ),
        }
    }
}

#[cfg(test)]
mod tests;
