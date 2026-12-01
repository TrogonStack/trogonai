//! Driving one child's turns forward.
//!
//! The owner borrows live authority through its services, so the same
//! resolver captures admission and refreshes each tool action. Approval
//! registration still uses the runtime-owned registry.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::log::{Options, SessionLockError};
use trogonai_harness_session::resume::WritableResumeError;
use trogonai_harness_session::writable::{SessionHost, SessionResumeError};
use trogonai_harness_subagent::communication_manager;
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::preferences::resolve_turn_preferences;
use trogonai_harness_subagent::execution::recovery::{ChildResult, RunOutcome};
use trogonai_harness_subagent::execution::services::{ServiceError, service_failure_reason};
use trogonai_harness_subagent::execution::work::{
    CompletionDecision, WorkOutcome, admit_work, fail_admission, finish_work_with_failure_reason, next_runnable_index,
};
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::Owner;
use super::completion::OneResult;
use super::recovery::{ResumeAccess, has_pending};
use crate::subagent_execution::turn_context::SessionWrite;
use crate::subagent_execution::turn_context::permission::reconcile_tool_activity_locked;
use crate::worker_runtime::WorkerRuntime;

use crate::subagent_execution::owner::constants::MAX_HISTORY_TURNS;

struct ProcessingGuard {
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
}

impl Drop for ProcessingGuard {
    fn drop(&mut self) {
        self.worker.borrow_mut().finish_processing(&self.tracer);
    }
}

impl Owner<'_> {
    /// Runs one child to a terminal result, restarting it for as long as it
    /// keeps asking to go again.
    pub(super) async fn slot_main(&mut self, child_id: &SessionId, access: &ResumeAccess<'_>, host: &SessionHost<'_>) {
        let mut prior_result: Option<ChildResult> = None;
        loop {
            let result = self.run_child(child_id, access, host).await;
            let restart = {
                let Some(slot) = self.slots.iter().find(|slot| &slot.child_id == child_id) else {
                    return;
                };
                slot.wake_requested
                    && !slot.shutdown
                    && !self.closed
                    && !matches!(
                        result,
                        ChildResult::AwaitingApproval | ChildResult::Paused | ChildResult::OwnerStopped
                    )
            };
            if restart {
                prior_result = Some(result);
                if let Some(slot) = self.slots.iter_mut().find(|slot| &slot.child_id == child_id) {
                    slot.wake_requested = false;
                    slot.cancel = false;
                }
                continue;
            }
            let settled = if matches!(result, ChildResult::NoWork) {
                prior_result.unwrap_or(result)
            } else {
                result
            };
            if let Some(slot) = self.slots.iter_mut().find(|slot| &slot.child_id == child_id) {
                slot.result = settled;
                slot.mark_finished();
            }
            self.signal_child_waiters(Some(child_id));
            return;
        }
    }

    /// Runs one child's turns until it stops asking for more.
    pub(super) async fn run_child(
        &mut self,
        child_id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> ChildResult {
        loop {
            match self.run_one(child_id, access, host).await {
                OneResult::MoreWork => continue,
                OneResult::Child(result) => return result,
            }
        }
    }

    /// Runs the next queued turn on one child, once.
    pub(super) async fn run_one(
        &mut self,
        child_id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> OneResult {
        match self.run_one_inner(child_id, access, host).await {
            Ok(result) => result,
            Err(child_result) => OneResult::Child(child_result),
        }
    }

    async fn run_one_inner(
        &mut self,
        child_id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> Result<OneResult, ChildResult> {
        let sessions = std::rc::Rc::clone(&self.persistence);

        let mut loaded = match sessions.resume(child_id, access, host).await {
            Ok(loaded) => loaded,
            Err(WritableResumeError::Resume(SessionResumeError::Lock(SessionLockError::Busy))) => {
                return Err(ChildResult::ExternalBusy);
            }
            Err(_) => return Err(ChildResult::SessionFailed),
        };
        self.clear_recovery_external_busy(host, child_id, "local_writer_acquired");

        let activity_work_id = loaded
            .state()
            .last_subagent_work_id
            .as_ref()
            .and_then(|id| OperationId::new(id.as_str()).ok());
        let opening_history = loaded.state().history.turns().to_vec();
        let persisted_preferences = loaded.state().preferences.clone();

        let options = Options::default();
        let session_write = SessionWrite {
            options: &options,
            host,
        };

        let tracer: Arc<Tracer> = Arc::clone(host.tracer);

        let mut turn = loaded
            .turn(MAX_HISTORY_TURNS, session_write, Arc::clone(&tracer))
            .map_err(|_| ChildResult::SessionFailed)?;
        turn = turn.for_child(child_id.clone());
        if let Some(resolver) = self.services.live_authority() {
            turn = turn.with_live_authority(resolver);
        }

        let worker = Rc::clone(turn.worker_runtime());
        worker.borrow_mut().begin_processing(&tracer);
        let _processing_guard = ProcessingGuard {
            worker: Rc::clone(&worker),
            tracer: Arc::clone(&tracer),
        };

        let mut store = sessions
            .open_subagent_control_writable(child_id)
            .await
            .map_err(|_| ChildResult::ControlFailed)?;
        let _lock = store
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(|_| ChildResult::ControlFailed)?;
        let mut record = store.load().await.map_err(|_| ChildResult::ControlFailed)?;

        let mut communication_capability = sessions
            .open_communication(child_id)
            .await
            .map_err(|_| ChildResult::ControlFailed)?;
        let communication = communication_capability.as_mut();

        {
            if let Err(error) =
                reconcile_tool_activity_locked(communication, child_id, activity_work_id.as_ref(), &opening_history)
                    .await
            {
                host.tracer.write_log(
                    "subagent",
                    format_args!(
                        "tool activity reconciliation deferred child_id={} outcome={error}",
                        child_id.as_str()
                    ),
                );
            }
        }
        communication_manager::reconcile_terminals_locked(communication, &record, host.tracer)
            .await
            .map_err(|_| ChildResult::ControlFailed)?;

        let retry_interrupted = self
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .map(|slot| slot.retry_interrupted)
            .unwrap_or(false);

        let Some(index) = next_runnable_index(&record.queue, retry_interrupted) else {
            return if matches!(record.mode, Mode::OneOff) && matches!(record.state, State::Completed) {
                Ok(OneResult::Child(ChildResult::Completed))
            } else {
                Ok(OneResult::Child(ChildResult::NoWork))
            };
        };

        let preferences = resolve_turn_preferences(&record.configuration, &persisted_preferences);
        let Some(parent_id) = record.parent_id.clone() else {
            return Ok(OneResult::Child(ChildResult::AdmissionFailed));
        };

        let capture_request = CaptureRequest {
            child_id: record.child_id.clone(),
            parent_id: parent_id.clone(),
            source_id: record.queue[index].source_id.clone(),
            configuration: record.configuration.clone(),
            preferences: preferences.clone(),
        };
        let admission = match self.services.capture(capture_request).await {
            Ok(admission) => admission,
            Err(_) => {
                let now = UnixMillis::from_system_time(host.clock.now()).ok_or(ChildResult::ControlFailed)?;
                fail_admission(&mut record, index, now).map_err(|_| ChildResult::ControlFailed)?;
                store.save(&record).await.map_err(|_| ChildResult::ControlFailed)?;
                return Ok(OneResult::Child(ChildResult::AdmissionFailed));
            }
        };
        let mismatched = admission.permission_mode != record.configuration.permission_mode
            || admission.parent_id != parent_id
            || admission.source_id != record.queue[index].source_id
            || admission.model != preferences.model
            || admission.effort != preferences.effort;
        if mismatched {
            let now = UnixMillis::from_system_time(host.clock.now()).ok_or(ChildResult::ControlFailed)?;
            fail_admission(&mut record, index, now).map_err(|_| ChildResult::ControlFailed)?;
            store.save(&record).await.map_err(|_| ChildResult::ControlFailed)?;
            return Ok(OneResult::Child(ChildResult::AdmissionFailed));
        }

        let admitted_at_ms: UnixMillis =
            UnixMillis::from_system_time(host.clock.now()).ok_or(ChildResult::ControlFailed)?;
        let next_notification_check_ms = communication_manager::capture_work_policy_locked(
            communication,
            &record.child_id,
            &record.queue[index].id,
            record.configuration.notifications.clone(),
            admitted_at_ms,
        )
        .await
        .map_err(|_| ChildResult::ControlFailed)?;
        self.register_notification_schedule(&record.child_id, &record.queue[index].id, next_notification_check_ms);

        admit_work(&mut record, index, admitted_at_ms).map_err(|_| ChildResult::ControlFailed)?;
        let operation_id = record.queue[index].id.clone();
        let work_id =
            trogonai_harness_types::WorkId::new(operation_id.as_str()).map_err(|_| ChildResult::ControlFailed)?;
        turn = turn.running_work(work_id.clone());
        let mut run_message = record.queue[index].clone();
        crate::subagent_execution::tool_host_runtime::worktrees::brief_first_turn(
            record.worktree.as_ref(),
            &opening_history,
            &mut run_message.content,
        );
        store.save(&record).await.map_err(|_| ChildResult::ControlFailed)?;
        drop(_lock);

        {
            let slot = self
                .slots
                .iter()
                .find(|slot| &slot.child_id == child_id)
                .ok_or(ChildResult::ControlFailed)?;
            slot.begin_live(&work_id);
            turn = turn.with_live_presentation(slot);
        }

        // Snapshot slot.cancel once: nothing can mutate it concurrently while
        // run_one_inner holds &mut self across this await, since only one
        // &mut Owner call can be on the stack at a time under this slice's
        // cooperative, non-concurrent driving. Real concurrent cancellation
        // during a run is out of scope until the future multi-slot driver.
        let cancel_token = CancelToken::new();
        let slot_cancel = self
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .map(|slot| slot.cancel)
            .unwrap_or(false);
        if slot_cancel {
            cancel_token.cancel();
        }

        let mut communication_slot = Some(communication_capability);
        let mut run_error: Option<ServiceError> = None;
        let run_outcome = match self
            .services
            .run(
                &mut turn,
                run_message,
                admission,
                &cancel_token,
                &mut communication_slot,
            )
            .await
        {
            Ok(outcome) => Some(outcome),
            Err(error) => {
                run_error = Some(error);
                None
            }
        };
        let mut communication_capability = communication_slot.take().ok_or(ChildResult::ControlFailed)?;
        let communication = communication_capability.as_mut();

        let clear_live = || {
            if let Some(slot) = self.slots.iter().find(|slot| &slot.child_id == child_id) {
                slot.clear_live();
            }
        };

        let shutdown_now = self
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .map(|slot| slot.shutdown)
            .unwrap_or(false);
        if shutdown_now {
            clear_live();
            return Ok(OneResult::Child(ChildResult::OwnerStopped));
        }

        let outcome = match run_outcome {
            Some(RunOutcome::Completed) => {
                if turn.committed() {
                    WorkOutcome::Completed
                } else {
                    WorkOutcome::Failed
                }
            }
            Some(RunOutcome::AwaitingApproval) => WorkOutcome::AwaitingApproval,
            Some(RunOutcome::Paused) => WorkOutcome::Paused,
            None => WorkOutcome::Failed,
        };
        let failure_reason: Option<String> = if matches!(outcome, WorkOutcome::Failed) {
            turn.failure_diagnostic()
                .map(|reason| reason.as_str().to_string())
                .or_else(|| run_error.map(service_failure_reason).map(str::to_string))
                .or_else(|| Some("turn_not_committed".to_string()))
        } else {
            None
        };

        drop(turn);
        let _completion_lock = store
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(|_| ChildResult::ControlFailed)?;
        let mut current = store.load().await.map_err(|_| ChildResult::ControlFailed)?;
        let completed_at_ms: UnixMillis =
            UnixMillis::from_system_time(host.clock.now()).ok_or(ChildResult::ControlFailed)?;
        match finish_work_with_failure_reason(
            &mut current,
            &operation_id,
            outcome,
            failure_reason.as_deref(),
            completed_at_ms,
        )
        .map_err(|_| ChildResult::ControlFailed)?
        {
            CompletionDecision::CancellationWon => {
                return Ok(OneResult::Child(ChildResult::Cancelled));
            }
            CompletionDecision::StaleWork => {
                return Ok(OneResult::Child(ChildResult::ControlFailed));
            }
            CompletionDecision::Committed => {}
        }
        store.save(&current).await.map_err(|_| ChildResult::ControlFailed)?;

        if matches!(outcome, WorkOutcome::AwaitingApproval) {
            return Ok(OneResult::Child(ChildResult::AwaitingApproval));
        }
        if matches!(outcome, WorkOutcome::Paused) {
            return Ok(OneResult::Child(ChildResult::Paused));
        }

        if let Err(error) = reconcile_tool_activity_locked(
            communication,
            child_id,
            Some(&operation_id),
            loaded.state().history.turns(),
        )
        .await
        {
            host.tracer.write_log(
                "subagent",
                format_args!(
                    "tool activity reconciliation deferred child_id={} outcome={error}",
                    child_id.as_str()
                ),
            );
        }
        if communication_manager::reconcile_terminals_locked(communication, &current, host.tracer)
            .await
            .is_err()
        {
            self.notification_schedules.wake(child_id, completed_at_ms);
            return Ok(OneResult::Child(ChildResult::ControlFailed));
        }
        self.notification_schedules.wake(child_id, completed_at_ms);

        clear_live();

        if matches!(outcome, WorkOutcome::Failed) {
            return Ok(OneResult::Child(ChildResult::Failed));
        }
        if matches!(current.mode, Mode::OneOff) {
            return Ok(OneResult::Child(ChildResult::Completed));
        }
        if has_pending(&current.queue) || (retry_interrupted && next_runnable_index(&current.queue, true).is_some()) {
            return Ok(OneResult::MoreWork);
        }
        Ok(OneResult::Child(ChildResult::Idle))
    }
}

#[cfg(test)]
mod tests;
