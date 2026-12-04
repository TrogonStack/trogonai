//! The durable half of an owner's lifecycle: stopping a child's queued work,
//! closing a child into the archive, and detaching it from its parent.

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::command::{Command, LifecycleCommand, RelationshipAction, RelationshipCommand};
use trogonai_harness_subagent::communication::Invalidation;
use trogonai_harness_subagent::communication_manager;
use trogonai_harness_subagent::execution::recovery::JoinError;
use trogonai_harness_subagent::execution::services::{
    ControlError, map_control_load_error, map_control_lock_error, map_control_save_error,
};
use trogonai_harness_subagent::execution::work::cancel_work;
use trogonai_harness_subagent::lifecycle::LifecycleAction;
use trogonai_harness_subagent::manager::{Context, Execution, Failure};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::Owner;
use super::recovery::{ResumeAccess, map_open_control_error};

/// What the durable lifecycle needs in order to retire a child's approvals.
///
/// Both arms are here because both are reachable, and which one runs is a property of how the
/// owner was built rather than of the child.
///
/// This is not an `Owner` field, for the reason [`super::recovery::ResumeAccess`]
/// gives: borrowed collaborators are handed in fresh on each call.
pub struct ControlAccess<'a, 'r: 'a> {
    /// Who retires the child's approvals, when the owner was built with one.
    pub approvals: Option<&'a Registry<DurableRegistry<'r>>>,
}

impl<'a, 'r: 'a> ControlAccess<'a, 'r> {
    /// An access that retires approvals through the owner's registry.
    ///
    /// Passing [`ControlAccess::without_registry`] there instead compiles, runs, and silently
    /// skips retiring the cancelled child's approvals.
    ///
    /// `'r` is kept separate from the borrow `'a` because a production
    /// caller reaches its registry through a `&self` method on something
    /// that outlives any one call, `Runtime::execute_authorized_command`
    /// among them: the borrow of that field is only as long as the call, but
    /// the `DurableRegistry` it names lives as long as the runtime itself. A
    /// single shared lifetime here would make every such reborrow refuse to
    /// compile, which is what folding the two apart fixes.
    #[must_use]
    pub fn with_registry(approvals: &'a Registry<DurableRegistry<'r>>) -> Self {
        Self {
            approvals: Some(approvals),
        }
    }

    /// An access with no registry, which retires approvals against the record.
    ///
    /// Only for a caller whose owner genuinely has no registry.
    #[must_use]
    pub const fn without_registry() -> Self {
        Self { approvals: None }
    }
}

impl Owner<'_> {
    /// Stops every unfinished turn a child has queued, then stops the run that
    /// may be executing one.
    ///
    /// Answers how many queued turns were actually cancelled, which is zero for
    /// a child whose queue holds nothing that can still be stopped.
    ///
    /// The durable half runs first and the live half second. That order is the
    /// contract: a caller that sees this return knows the record was written
    /// before the worker was signalled, so a cancellation cannot be committed
    /// and then lost with a worker still running.
    ///
    /// # Errors
    ///
    /// [`ControlError`] naming what refused: the child's record being absent,
    /// its lock being held elsewhere, or the store failing to read or write.
    pub async fn cancel(
        &mut self,
        access: &mut ControlAccess<'_, '_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        reason: &str,
        timestamp_ms: UnixMillis,
    ) -> Result<usize, ControlError> {
        let count = self
            .cancel_durable(access, host, child_id, reason, timestamp_ms)
            .await?;
        self.complete_committed_cancellation(access, host, child_id, timestamp_ms)
            .await?;
        Ok(count)
    }

    /// Writes the cancellation into the child's control record, and retires the
    /// approvals it leaves unanswered.
    ///
    /// Answers how many queued turns moved to cancelled.
    ///
    /// Approvals are retired here only when the owner holds no approval
    /// registry. With a registry, [`Owner::complete_committed_cancellation`]
    /// retires them instead, and doing both would invalidate twice.
    ///
    /// Terminal deliveries are reconciled against the record on every call, including the calls
    /// that cancelled nothing and the calls that leave the approvals to a registry. Gating it
    /// on the cancel count would strand the deliveries of work that some earlier interrupted
    /// write had already moved to a terminal state.
    ///
    /// Neither the communication store failing to open nor either reconciliation
    /// refusing is allowed to fail a cancellation that already committed: the
    /// reference traces and returns the count, and so does this. The queued
    /// turns are cancelled either way, and a stranded approval or delivery is
    /// repaired by the next reconciliation rather than by refusing a
    /// cancellation that already happened.
    ///
    /// # Errors
    ///
    /// [`ControlError`] naming what refused before the record was written.
    pub async fn cancel_durable(
        &mut self,
        access: &ControlAccess<'_, '_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        reason: &str,
        timestamp_ms: UnixMillis,
    ) -> Result<usize, ControlError> {
        let sessions = std::rc::Rc::clone(&self.persistence);
        let mut store = sessions
            .open_subagent_control_writable(child_id)
            .await
            .map_err(|error| map_open_control_error(&error))?;
        let _lock = store
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(map_control_lock_error)?;
        let mut record = store.load().await.map_err(map_control_load_error)?;

        let count = cancel_work(&mut record, reason, timestamp_ms).map_err(|_| ControlError::ControlStoreFailed)?;
        if count != 0 {
            store.save(&record).await.map_err(map_control_save_error)?;
        }

        let Ok(mut communication_capability) = sessions.open_communication(child_id).await else {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "terminal reconciliation deferred child_id={} outcome=open_refused",
                    child_id.as_str()
                ),
            );
            return Ok(count);
        };
        let communication = communication_capability.as_mut();

        if count != 0
            && access.approvals.is_none()
            && communication_manager::invalidate_approvals_locked(
                communication,
                child_id,
                Invalidation::Cancelled,
                timestamp_ms,
            )
            .await
            .is_err()
        {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "approval invalidation deferred child_id={} outcome=refused",
                    child_id.as_str()
                ),
            );
        }

        if communication_manager::reconcile_terminals_locked(communication, &record, host.tracer)
            .await
            .is_err()
        {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "terminal reconciliation deferred child_id={} outcome=refused",
                    child_id.as_str()
                ),
            );
        }

        Ok(count)
    }

    /// Completes the live side of a cancellation the record already carries.
    ///
    /// The slot and the waiters are signalled before the fallible approval
    /// cleanup, so a durable cancellation can never leave the child running:
    /// if retiring approvals refuses, the run has already been told to stop.
    ///
    /// The two are not redundant: the flag is what the slot's own future reads at its next
    /// await, while `requestCancel` interrupts a worker already in a provider call. Until the
    /// worker lands, a cancelled child stops at its next await rather than immediately.
    ///
    /// # Errors
    ///
    /// [`ControlError::ControlStoreFailed`] when the registry could not retire
    /// the child's approvals.
    pub async fn complete_committed_cancellation(
        &mut self,
        access: &mut ControlAccess<'_, '_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<(), ControlError> {
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.child_id == *child_id) {
            slot.cancel = true;
        }
        self.signal_child_waiters(Some(child_id));
        self.wake_notification_schedules(child_id, timestamp_ms);

        if let Some(registry) = access.approvals {
            registry
                .invalidate_child(host.tracer, child_id, Invalidation::Cancelled, timestamp_ms)
                .await
                .map_err(|_| ControlError::ControlStoreFailed)?;
        }
        Ok(())
    }

    /// Detaches a child from its parent, and stops its reports once the
    /// detachment is committed.
    ///
    /// The reports are stopped only on a receipt. A refused detachment leaves
    /// the child attached, and a child that is still attached is still one its
    /// parent should hear about.
    ///
    /// # Errors
    ///
    /// [`Failure`] as the manager reported it, unchanged.
    pub async fn detach(
        &mut self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        context: &Context,
    ) -> Result<Execution, Failure> {
        let command = Command::Relationship(RelationshipCommand {
            action: RelationshipAction::Detach,
            id: child_id.clone(),
            parent_id: None,
        });
        let execution = self.manager.execute(host, &command, context).await?;
        if matches!(execution, Execution::Receipt(_)) {
            self.stop_notification_policies(host, child_id, context.timestamp_ms)
                .await;
        }
        Ok(execution)
    }

    /// Commits the approved archive transition, then cancels and joins
    /// whatever the child was still doing.
    ///
    /// # Errors
    ///
    /// [`CloseError::Refused`] when the manager refused the command outright.
    /// [`CloseError::Control`] when it committed but finishing the close
    /// afterward failed; see `Owner::complete_committed_close`.
    pub async fn close(
        &mut self,
        access: &mut ControlAccess<'_, '_>,
        resume_access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        context: &Context,
    ) -> Result<Execution, CloseError> {
        let command = Command::Lifecycle(LifecycleCommand {
            id: child_id.clone(),
            action: LifecycleAction::Close,
        });
        let execution = self
            .manager
            .execute(host, &command, context)
            .await
            .map_err(CloseError::Refused)?;
        if matches!(execution, Execution::Receipt(_)) {
            self.complete_committed_close(access, resume_access, host, child_id, context.timestamp_ms)
                .await?;
        }
        Ok(execution)
    }

    /// Finishes a close the manager already committed: cancels the run the
    /// same way [`Owner::complete_committed_cancellation`] does, holds the
    /// slot down so it cannot restart, drives it to a stop, and stops its
    /// reports.
    ///
    /// Setting `shutdown` first is what keeps `join`'s settle from restarting the slot even if
    /// a wake was requested underneath the close - the same guarantee
    /// `a_slot_asked_to_stop_for_good_is_taken_down_even_though_a_rerun_was_asked` pins for
    /// `settle_join` on its own.
    ///
    /// # Errors
    ///
    /// [`ControlError::ControlStoreFailed`] when [`Owner::join`] finds another
    /// caller already joining this child, or when retiring its approvals
    /// through the registry failed.
    async fn complete_committed_close(
        &mut self,
        access: &mut ControlAccess<'_, '_>,
        resume_access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<(), ControlError> {
        self.complete_committed_cancellation(access, host, child_id, timestamp_ms)
            .await?;
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.child_id == *child_id) {
            slot.shutdown = true;
        }
        match self.join(child_id, resume_access, host).await {
            Ok(_) | Err(JoinError::ChildNotActive) => {}
            Err(JoinError::JoinInProgress) => return Err(ControlError::ControlStoreFailed),
        }
        self.stop_notification_policies(host, child_id, timestamp_ms).await;
        Ok(())
    }
}

/// Why closing a child did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CloseError {
    /// The manager refused the command before anything was committed.
    #[error("the manager refused to close this child: {0:?}")]
    Refused(Failure),
    /// The command committed, but finishing what a committed close does
    /// afterward failed.
    #[error(transparent)]
    Control(#[from] ControlError),
}

#[cfg(test)]
mod tests;
