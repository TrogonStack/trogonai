//! Running one managed child turn cooperatively.

use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Clock, Timer, trace::Tracer};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::recovery::ModelFailureDiagnostic;

use crate::admission::AdmissionSnapshot;
use crate::approval_registry::ApprovalWaiter;
use crate::child_state::{
    DelegatedQueuedMessage, RegistryError, StoreLoadError, StoreLockError, StoreSaveError, WorkOutcome,
};
use crate::communication::Invalidation;
use crate::execution::preferences::TurnPreferences;
use crate::execution::recovery::RunOutcome;
use crate::execution::services::ServiceError;

use super::owner::Observation;
use super::owner::Owner;
use super::slot::{OwnerSlots, SlotRouteWaiter};

/// Why loading the run snapshot failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunSnapshotError {
    /// The child is absent from the registry.
    #[error("child unavailable")]
    ChildUnavailable,
    /// The child has nothing active to run.
    #[error("no active work")]
    NoActiveWork,
    /// The registry could not be read or locked.
    #[error("state unavailable")]
    StateUnavailable,
}

/// What one cooperative `runOne` pass needs from durable state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSnapshot {
    /// The work underway right now.
    pub active: crate::child_state::ActiveWork,
    /// Persistent-child instructions layered onto the prompt.
    pub instructions: String,
}

/// What one managed turn settled on before durable publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneOutcome {
    /// Which unit of work this names.
    pub work_id: String,
    /// How the turn ended.
    pub outcome: WorkOutcome,
    /// Why it failed, when it did.
    pub failure: Option<ModelFailureDiagnostic>,
}

/// What a managed turn asks the service seam to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedCaptureRequest {
    /// The child whose turn this is.
    pub child_id: SessionId,
    /// The parent that owns the child.
    pub parent_id: SessionId,
    /// The session that queued the message.
    pub source_id: SessionId,
    /// What the turn runs with once preferences are resolved.
    pub preferences: TurnPreferences,
}

/// Context the service seam needs while a managed turn runs.
#[derive(Debug)]
pub struct ManagedTurnContext {
    /// The child running the turn.
    pub child_id: SessionId,
    /// The work id the turn answers.
    pub work_id: String,
    /// The route registered with the approval registry for this slot.
    pub route_waiter: Rc<dyn ApprovalWaiter>,
    /// Whether the run has been cancelled.
    pub cancel: CancelToken,
}

/// The seam one managed turn runs through.
#[async_trait(?Send)]
pub trait ManagedTurnServices: fmt::Debug {
    /// Captures admission for one managed turn.
    async fn capture(&self, request: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError>;

    /// Runs one admitted turn.
    async fn run(
        &self,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError>;

    /// The diagnostic a failed [`Self::run`] should record, when it has one.
    fn run_failure_diagnostic(&self, error: ServiceError) -> Option<ModelFailureDiagnostic> {
        let _ = error;
        None
    }
}

/// Loads the active work and instructions one managed turn should run.
///
/// # Errors
///
/// [`RunSnapshotError`] when the child or its active work is missing, or the
/// registry cannot be read.
pub async fn load_run_snapshot(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    child_id: &SessionId,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<RunSnapshot, RunSnapshotError> {
    let _lock = store
        .acquire_lock(clock, timer, cancel)
        .await
        .map_err(|_| RunSnapshotError::StateUnavailable)?;
    let registry = store.load().await.map_err(|_| RunSnapshotError::StateUnavailable)?;
    let child = registry
        .children
        .iter()
        .find(|child| child.id.as_str() == child_id.as_str())
        .ok_or(RunSnapshotError::ChildUnavailable)?;
    let active = child.active.clone().ok_or(RunSnapshotError::NoActiveWork)?;
    Ok(RunSnapshot {
        active,
        instructions: child.instructions().to_owned(),
    })
}

/// Runs one managed child turn for an already-started slot.
///
/// The caller must have created the slot and will call [`Owner::complete_slot`] once this
/// returns.
///
/// Driven in production by `trogonai_harness_agent::subagent_execution::tool_host_runtime`'s
/// managed driver, from `execute_managed`'s `ManagedAdmission::Ready` branch.
#[allow(clippy::too_many_arguments)]
pub async fn run_one<P, S>(
    owner: &Owner<P>,
    slots: &Arc<Mutex<OwnerSlots>>,
    child_id: &SessionId,
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    services: &S,
    preferences: TurnPreferences,
    tracer: &Tracer,
    timestamp_ms: trogonai_harness_types::UnixMillis,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> OneOutcome
where
    P: crate::approval_registry::ApprovalPersistence,
    S: ManagedTurnServices + ?Sized,
{
    let snapshot = match load_run_snapshot(store, child_id, clock, timer, cancel).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            trace_state_failure(
                tracer,
                "run_snapshot",
                match error {
                    RunSnapshotError::ChildUnavailable => "child_unavailable",
                    RunSnapshotError::NoActiveWork => "no_active_work",
                    RunSnapshotError::StateUnavailable => "state_unavailable",
                },
            );
            let work = owner.expected_work(child_id);
            let outcome = if cancel.is_cancelled() {
                let _ = owner.cancel(child_id);
                WorkOutcome::Cancelled
            } else {
                WorkOutcome::Failed
            };
            return fallback_outcome(
                work.as_ref().map_or("unknown", trogonai_harness_types::WorkId::as_str),
                outcome,
            );
        }
    };
    let work_id = snapshot.active.id.clone();
    let message = snapshot
        .active
        .queued_message(store.parent_id(), &snapshot.instructions);
    let route_waiter = attach_route_waiter(slots, child_id);
    {
        let mut guard = slots.lock().expect("nothing panics holding managed-owner slots");
        if let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == child_id) {
            slot.work_id = Some(work_id.clone());
            if slot.expected_work.is_none() {
                slot.expected_work = trogonai_harness_types::WorkId::new(work_id.clone()).ok();
            }
        }
    }
    let capture_request = ManagedCaptureRequest {
        child_id: child_id.clone(),
        parent_id: store.parent_id().clone(),
        source_id: store.parent_id().clone(),
        preferences,
    };
    let admission = match services.capture(capture_request).await {
        Err(ServiceError::Cancelled) => {
            detach_worker(&owner.approvals, tracer, slots, child_id, timestamp_ms).await;
            return OneOutcome {
                work_id,
                outcome: WorkOutcome::Cancelled,
                failure: None,
            };
        }
        Err(error) => {
            detach_worker(&owner.approvals, tracer, slots, child_id, timestamp_ms).await;
            return failed_outcome(work_id, "admission", error);
        }
        Ok(admission) => admission,
    };
    let child_cancel = {
        let guard = slots.lock().expect("managed owner slots");
        guard
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .map(|slot| slot.cancel.clone())
            .unwrap_or_default()
    };
    let mut ctx = ManagedTurnContext {
        child_id: child_id.clone(),
        work_id: work_id.clone(),
        route_waiter,
        cancel: child_cancel.clone(),
    };
    let shutdown_before_run = {
        let guard = slots.lock().expect("nothing panics holding managed-owner slots");
        guard
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .is_some_and(|slot| slot.shutdown)
    };
    let run_result = {
        let mut running = std::pin::pin!(services.run(&mut ctx, message, admission));
        let mut parent_cancelled = std::pin::pin!(cancel.cancelled());
        // The child may take several more polls to stop once it is told to,
        // and a finished cancellation future must not be polled again.
        let mut parent_seen = false;
        std::future::poll_fn(|cx| {
            if !parent_seen && parent_cancelled.as_mut().poll(cx).is_ready() {
                parent_seen = true;
                child_cancel.cancel();
            }
            running.as_mut().poll(cx)
        })
        .await
    };
    detach_worker(&owner.approvals, tracer, slots, child_id, timestamp_ms).await;
    if cancel.is_cancelled() {
        child_cancel.cancel();
    }
    let (shutdown, cancelled) = {
        let guard = slots.lock().expect("nothing panics holding managed-owner slots");
        guard
            .slots
            .iter()
            .find(|slot| &slot.child_id == child_id)
            .map(|slot| (slot.shutdown, slot.cancel.is_cancelled()))
            .unwrap_or((false, false))
    };
    if shutdown || shutdown_before_run {
        return OneOutcome {
            work_id,
            outcome: WorkOutcome::Interrupted,
            failure: None,
        };
    }
    if cancelled {
        return OneOutcome {
            work_id,
            outcome: WorkOutcome::Cancelled,
            failure: None,
        };
    }
    match run_result {
        Err(ServiceError::Cancelled) => OneOutcome {
            work_id,
            outcome: WorkOutcome::Cancelled,
            failure: None,
        },
        Err(error) => OneOutcome {
            work_id,
            outcome: WorkOutcome::Failed,
            failure: services.run_failure_diagnostic(error).or_else(|| {
                let detail = format!("agent_execution: {error}");
                Some(ModelFailureDiagnostic::new(&detail))
            }),
        },
        Ok(RunOutcome::Completed) => OneOutcome {
            work_id,
            outcome: WorkOutcome::Completed,
            failure: None,
        },
        Ok(RunOutcome::AwaitingApproval | RunOutcome::Paused) => OneOutcome {
            work_id,
            outcome: WorkOutcome::Interrupted,
            failure: None,
        },
    }
}

fn trace_state_failure(tracer: &Tracer, stage: &str, outcome: &str) {
    tracer.write_log(
        "subagent",
        format_args!("managed_state_failure stage={stage} outcome={outcome}"),
    );
}

pub(crate) fn trace_finish_failure(tracer: &Tracer, error: &FinishError) {
    let (stage, outcome) = match error {
        FinishError::Registry(_) => ("state_finish", "rejected"),
        FinishError::Lock(_) => ("state_lock", "unavailable"),
        FinishError::Load(_) => ("state_load", "unavailable"),
        FinishError::Save(_) => ("state_save", "unconfirmed"),
    };
    trace_state_failure(tracer, stage, outcome);
}

/// Builds an outcome when snapshot loading or setup failed early.
#[must_use]
pub fn fallback_outcome(work_id: &str, outcome: WorkOutcome) -> OneOutcome {
    OneOutcome {
        work_id: work_id.to_owned(),
        outcome,
        failure: None,
    }
}

/// Builds a failed outcome with a stage-labelled diagnostic.
#[must_use]
pub fn failed_outcome(work_id: String, stage: &str, error: impl fmt::Display) -> OneOutcome {
    OneOutcome {
        work_id,
        outcome: WorkOutcome::Failed,
        failure: {
            let detail = format!("{stage}: {error}");
            Some(ModelFailureDiagnostic::new(&detail))
        },
    }
}

/// Why [`finish`] could not file an outcome.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FinishError {
    /// The registry rejected the mutation.
    #[error(transparent)]
    Registry(#[from] RegistryError),
    /// The lock could not be taken.
    #[error(transparent)]
    Lock(#[from] StoreLockError),
    /// The registry could not be read.
    #[error(transparent)]
    Load(#[from] StoreLoadError),
    /// The registry could not be written.
    #[error(transparent)]
    Save(#[from] StoreSaveError),
}

/// Files one finished unit of work, returning what was observed when it landed.
#[allow(clippy::too_many_arguments)]
pub async fn finish(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    child_id: &SessionId,
    work_id: &str,
    outcome: WorkOutcome,
    failure: Option<ModelFailureDiagnostic>,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Option<Observation> {
    finish_result(store, child_id, work_id, outcome, failure, clock, timer, cancel)
        .await
        .ok()
}

#[allow(clippy::too_many_arguments)]
async fn finish_result(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    child_id: &SessionId,
    work_id: &str,
    outcome: WorkOutcome,
    failure: Option<ModelFailureDiagnostic>,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<Observation, FinishError> {
    let _lock = store.acquire_lock(clock, timer, cancel).await?;
    let mut registry = store.load().await?;
    registry.finish(child_id.as_str(), work_id, outcome, failure)?;
    store.save(&registry).await?;
    let child = registry
        .find_by_id(child_id.as_str())
        .ok_or(RegistryError::ChildNotFound)?;
    Ok(Observation {
        phase: child.phase,
        outcome: child.last_outcome,
        failure: child.last_failure.clone(),
        metrics: Default::default(),
    })
}

/// Clears a slot's worker after invalidating its approval routes.
pub(crate) async fn detach_worker<P: crate::approval_registry::ApprovalPersistence>(
    approvals: &crate::approval_registry::Registry<P>,
    tracer: &Tracer,
    slots: &Arc<Mutex<OwnerSlots>>,
    child_id: &SessionId,
    timestamp_ms: trogonai_harness_types::UnixMillis,
) {
    let _ = approvals
        .invalidate_child(tracer, child_id, Invalidation::Stale, timestamp_ms)
        .await;
    std::future::poll_fn(|context| {
        let mut guard = slots.lock().expect("nothing panics holding managed-owner slots");
        let Some(slot) = guard.slots.iter_mut().find(|slot| &slot.child_id == child_id) else {
            return std::task::Poll::Ready(());
        };
        if !slot.route.unpinned_or_watched(context.waker()) {
            return std::task::Poll::Pending;
        }
        slot.worker = None;
        slot.active_steering = None;
        slot.work_id = None;
        std::task::Poll::Ready(())
    })
    .await;
}

/// Wires a slot's route waiter before a turn runs.
pub(crate) fn attach_route_waiter(slots: &Arc<Mutex<OwnerSlots>>, child_id: &SessionId) -> Rc<dyn ApprovalWaiter> {
    SlotRouteWaiter::new(Arc::downgrade(slots), child_id.clone())
}
