//! What the owner does about children a restart left behind.
//!
//! A restart leaves children whose control records still say they are running,
//! because nothing was there to write down that they stopped. Recovery walks
//! those records and settles each one: work that was really in flight is marked
//! interrupted, work that had in fact finished is promoted to completed, and a
//! child something outside this process is holding is left alone and counted.
//!
//! The shapes recovery reports through, [`RecoveryReport`] and
//! [`RecoveryError`], belong to `trogonai_harness_subagent::execution::recovery`. The methods
//! here drive them; they do not restate them.

use std::collections::BTreeSet;

use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::{SessionLockError, SessionOpenError};
use trogonai_harness_session::resume::{LegacyImageRepair, WritableResumeError};
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::{SessionHost, SessionResumeError};
use trogonai_harness_subagent::communication::Delivery;
use trogonai_harness_subagent::communication_manager;
use trogonai_harness_subagent::execution::recovery::{RecoveryError, RecoveryReport};
use trogonai_harness_subagent::execution::services::{
    ControlError, map_control_load_error, map_control_lock_error, map_control_save_error,
};
use trogonai_harness_subagent::execution::work::{RestartRecovery, recover_after_restart};
use trogonai_harness_subagent::limits::MAX_PAGE_LIMIT;
use trogonai_harness_subagent::manager::tree::{TreeCursor, TreeQuery};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::paging::PageLimit;
use trogonai_harness_subagent::queue::{QueueStatus, QueuedMessage};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, WorkId};

use super::Owner;
use crate::subagent_execution::turn_context::permission::reconcile_tool_activity_locked;

pub use crate::subagent_execution::owner::constants::MAX_RECOVERY_SNAPSHOT_RESTARTS;

/// The children recovery found in somebody else's hands.
///
/// A [`BTreeSet`] keeps the same meaning and gives recovery's reports a stable order to walk
/// in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalBusySet {
    children: BTreeSet<SessionId>,
}

impl ExternalBusySet {
    /// A set with nothing in it.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            children: BTreeSet::new(),
        }
    }

    /// Records that something outside this owner holds a child, and says
    /// whether that was news.
    pub fn mark(&mut self, child_id: SessionId) -> bool {
        self.children.insert(child_id)
    }

    /// Forgets that a child was held, and says whether it had been.
    pub fn clear(&mut self, child_id: &SessionId) -> bool {
        self.children.remove(child_id)
    }

    /// Whether a child is one recovery found held.
    #[must_use]
    pub fn contains(&self, child_id: &SessionId) -> bool {
        self.children.contains(child_id)
    }

    /// How many children are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.children.len()
    }

    /// Whether no child is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// The children held, in a stable order.
    pub fn iter(&self) -> impl Iterator<Item = &SessionId> {
        self.children.iter()
    }
}

impl<'a> IntoIterator for &'a ExternalBusySet {
    type Item = &'a SessionId;
    type IntoIter = std::collections::btree_set::Iter<'a, SessionId>;

    fn into_iter(self) -> Self::IntoIter {
        self.children.iter()
    }
}

/// Whether a queue still holds a turn nobody has got to.
#[must_use]
pub fn has_pending(queue: &[QueuedMessage]) -> bool {
    queue.iter().any(|message| message.status == QueueStatus::Pending)
}

/// The work a restart may report as completed, given what the session last
/// worked on and what its history records.
///
/// A restart must not promote work to completed on the strength of the work id
/// alone. The id says what the session was last doing, not how it went, and it
/// outlives the turn: a session stopped mid-turn still carries it. The history
/// is what settles it, and only its last turn matters, because that is the turn
/// the id names. An interrupted last turn is a committed record that the work
/// did not finish, so it yields nothing; an empty history has no record at all,
/// so it yields nothing either.
///
/// What the session records is a [`WorkId`], which forbids only a NUL byte; what the control
/// record's queue is keyed by is an [`OperationId`], which is written into a path and so
/// forbids whitespace and control bytes as well.
#[must_use]
pub fn completed_work_id_for_recovery(last_work_id: Option<&WorkId>, history: &[HistoryTurn]) -> Option<OperationId> {
    let work_id = last_work_id?;
    match history.last() {
        None | Some(HistoryTurn::Interrupted(_)) => None,
        Some(_) => OperationId::new(work_id.as_str()).ok(),
    }
}

/// The delivery with this name, out of the ones the record holds.
///
/// This borrows out of the slice instead, which is the same answer without the copy, and a
/// caller who needs one of their own can clone it.
#[must_use]
pub fn find_delivery_by_id<'a>(deliveries: &'a [Delivery], id: &OperationId) -> Option<&'a Delivery> {
    deliveries.iter().find(|delivery| delivery.id == *id)
}

/// What recovery needs in order to take a child's session up for writing.
///
/// They are useless apart, and every method below hands all three to the same one call, so they
/// travel as one borrow rather than as three parameters threaded four deep.
///
/// This is not an `Owner` field, for the reason its own documentation gives:
/// borrowed collaborators are handed in fresh on each call.
pub struct ResumeAccess<'a> {
    /// What a resume of a child's session is allowed to do.
    pub resume: &'a ResumeOptions,
    /// Who repairs an image a session written by an older runtime still points at.
    pub images: &'a dyn LegacyImageRepair,
    /// What a wait for the store's latest pointer is spent on.
    pub wait: &'a HeldCommitWait,
}

/// Translates a refusal to reach a child's control record into the seam's own
/// error.
pub(super) fn map_open_control_error(error: &SubagentControlError) -> ControlError {
    match error {
        SubagentControlError::Open(SessionOpenError::NotFound) => ControlError::ChildNotFound,
        _ => ControlError::ControlStoreFailed,
    }
}

impl Owner<'_> {
    /// Records that something outside this owner holds a child's session.
    pub(super) fn mark_recovery_external_busy(&mut self, host: &SessionHost<'_>, child_id: &SessionId) {
        if self.recovery_external_busy.mark(child_id.clone()) {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "external child ownership observed child_id={} source=recovery",
                    child_id.as_str()
                ),
            );
        }
    }

    /// Forgets that a child's session was held elsewhere, saying why.
    ///
    /// Traced only when something was actually forgotten, so a child that was
    /// never held produces no line.
    pub(super) fn clear_recovery_external_busy(&mut self, host: &SessionHost<'_>, child_id: &SessionId, reason: &str) {
        if self.recovery_external_busy.clear(child_id) {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "external child ownership cleared child_id={} reason={reason}",
                    child_id.as_str()
                ),
            );
        }
    }

    /// Settles every child a restart left saying it was running.
    ///
    /// No child is started: this only reconciles what is already on disk.
    ///
    /// [`Owner::recover_tree`] keeps its error, because a tree that will not hold still is a
    /// real failure with nothing to count.
    pub async fn recover(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        timestamp_ms: UnixMillis,
    ) -> RecoveryReport {
        let sessions = std::rc::Rc::clone(&self.persistence);
        let summaries = sessions.list(host).await;
        let mut report = RecoveryReport::default();
        for summary in &summaries {
            self.recover_candidate(access, host, &mut report, &summary.id, timestamp_ms)
                .await;
        }
        report
    }

    /// Settles only the canonical descendants of one root.
    ///
    /// The relationship index decides what is in the tree, so an ordinary chat
    /// that merely shares the session namespace is never opened or replayed. A
    /// tree that changes underneath the walk restarts it from the first page
    /// rather than paging over a shape that no longer exists, which is safe to
    /// repeat because settling a child twice settles it once.
    ///
    /// A root with no control record beside it has no tree, so it settles to an
    /// empty report rather than a failure.
    ///
    /// # Errors
    ///
    /// [`RecoveryError::SessionStoreUnavailable`] when the root's record could
    /// not be reached, when a page of the tree would not be read, or when the
    /// tree kept moving for more than [`MAX_RECOVERY_SNAPSHOT_RESTARTS`]
    /// restarts.
    pub async fn recover_tree(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        // Its `validateId` arm is gone: `SessionId` is the proof that arm was asking for.
        match self.persistence.open_subagent_control_read_only(root_id).await {
            Ok(_) => {}
            Err(SubagentControlError::Open(SessionOpenError::NotFound)) => {
                return Ok(RecoveryReport::default());
            }
            Err(_) => return Err(RecoveryError::SessionStoreUnavailable),
        }

        let manager = self.manager;
        let limit = PageLimit::new(MAX_PAGE_LIMIT).expect("the largest page trogonai pages by is a page");
        let mut report = RecoveryReport::default();
        let mut cursor: Option<TreeCursor> = None;
        let mut restarts = 0usize;
        loop {
            let query = TreeQuery {
                root_id: root_id.clone(),
                cursor,
                anchor_id: None,
                limit,
            };
            let snapshot = manager
                .snapshot(host, &query)
                .await
                .map_err(|_| RecoveryError::SessionStoreUnavailable)?;
            if snapshot.restart_required {
                restarts += 1;
                if restarts > MAX_RECOVERY_SNAPSHOT_RESTARTS {
                    return Err(RecoveryError::SessionStoreUnavailable);
                }
                cursor = None;
                continue;
            }
            for node in &snapshot.nodes {
                self.recover_candidate(access, host, &mut report, &node.child_id, timestamp_ms)
                    .await;
            }
            cursor = snapshot.next_cursor;
            if cursor.is_none() {
                return Ok(report);
            }
        }
    }

    /// Settles one child and folds what happened into the running report.
    ///
    /// Every way settling a child can fail is counted rather than raised: one
    /// child that will not settle must not stop the pass over the rest.
    async fn recover_candidate(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        report: &mut RecoveryReport,
        child_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) {
        let changed = match self.recover_child(access, host, child_id, timestamp_ms).await {
            Ok(changed) => changed,
            Err(ControlError::ExternalBusy) => {
                // A child this owner is itself running is not one somebody else is holding, so
                // only a child with no slot here counts as external.
                if !self.has_local_execution(child_id) {
                    self.mark_recovery_external_busy(host, child_id);
                }
                // Counted every time, marked only sometimes. The count answers
                // how many children this pass could not take up, which is true
                // of one this owner is running too; the marker is the durable
                // claim that somebody else holds it, which here would be false.
                report.sessions_external_busy += 1;
                return;
            }
            Err(_) => {
                report.sessions_failed += 1;
                return;
            }
        };
        self.clear_recovery_external_busy(host, child_id, "recovery_writer_acquired");
        if changed.interrupted == 0 && changed.completed == 0 {
            return;
        }
        report.sessions_changed += 1;
        report.work_interrupted += changed.interrupted;
        report.work_completed += changed.completed;
    }

    /// Settles one child's control record against the restart that stranded it.
    ///
    /// Ordinary chats share the session namespace, so this proves the session
    /// carries subagent control state before it takes the session up for
    /// writing. A session with none is not this owner's to touch and settles to
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`ControlError::ExternalBusy`] when another writer holds the session,
    /// and the rest of [`ControlError`] as the control store reports them.
    async fn recover_child(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<RestartRecovery, ControlError> {
        let sessions = std::rc::Rc::clone(&self.persistence);
        {
            let mut read_store = sessions
                .open_subagent_control_read_only(child_id)
                .await
                .map_err(|error| map_open_control_error(&error))?;
            if read_store
                .load_optional()
                .await
                .map_err(map_control_load_error)?
                .is_none()
            {
                return Ok(RestartRecovery::default());
            }
        }

        let loaded = sessions
            .resume(child_id, access, host)
            .await
            .map_err(|error| match error {
                WritableResumeError::Resume(SessionResumeError::Lock(SessionLockError::Busy)) => {
                    ControlError::ExternalBusy
                }
                _ => ControlError::ControlStoreFailed,
            })?;

        let mut store = sessions
            .open_subagent_control_writable(child_id)
            .await
            .map_err(|error| map_open_control_error(&error))?;
        let _lock = store
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(map_control_lock_error)?;
        let mut record = store.load().await.map_err(map_control_load_error)?;

        let mut communication_capability = sessions
            .open_communication(child_id)
            .await
            .map_err(|error| map_open_control_error(&error))?;
        let communication = communication_capability.as_mut();

        let last_work_id = loaded.state().last_subagent_work_id.as_ref();
        let history = loaded.state().history.turns();
        // The same narrowing `completed_work_id_for_recovery` documents: a work
        // id the queue's stricter naming rule rejects can name no recorded call
        // either, so it repairs nothing rather than being forced through.
        let activity_work_id = last_work_id.and_then(|id| OperationId::new(id.as_str()).ok());
        // A tool-activity record that will not be repaired is not a reason to
        // leave the queue stranded, so this is traced and passed over.
        if let Err(error) =
            reconcile_tool_activity_locked(communication, child_id, activity_work_id.as_ref(), history).await
        {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "tool activity reconciliation deferred child_id={} outcome={error}",
                    child_id.as_str()
                ),
            );
        }

        let committed = completed_work_id_for_recovery(last_work_id, history);
        let changed = recover_after_restart(&mut record, committed.as_ref(), timestamp_ms)
            .map_err(|_| ControlError::ControlStoreFailed)?;
        if changed.interrupted != 0 || changed.completed != 0 {
            store.save(&record).await.map_err(map_control_save_error)?;
        }
        communication_manager::reconcile_approvals_locked(communication, &record, timestamp_ms)
            .await
            .map_err(|_| ControlError::ControlStoreFailed)?;
        communication_manager::reconcile_terminals_locked(communication, &record, host.tracer)
            .await
            .map_err(|_| ControlError::ControlStoreFailed)?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests;
