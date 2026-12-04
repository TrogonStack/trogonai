//! The owner that runs managed children for one parent session.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the owner starts runs and a run reports back through the owner's own result types, so the two name each other by design"
    )
)]

mod feedback;
mod owner;
mod run;
mod slot;

pub use feedback::{ActiveSteering, FeedbackResult, FeedbackUpdate, MAX_FEEDBACK_ITEMS, SteeringReceipt};
pub use owner::{CancelError, CancelOutcome, Observation, Owner, StartError, StartResult, WaitError};
#[cfg(test)]
use run::detach_worker;
pub use run::{
    FinishError, ManagedCaptureRequest, ManagedTurnContext, ManagedTurnServices, OneOutcome, RunSnapshot,
    RunSnapshotError, failed_outcome, fallback_outcome, finish, load_run_snapshot, run_one,
};
pub use slot::{OwnerSlots, SlotCompletion, SlotRouteWaiter, SlotState};

#[cfg(test)]
use crate::child_state::Store;
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::SessionId;

use crate::child_state::{Phase, RegistryError, StoreLoadError, StoreLockError, StoreSaveError};

/// Why interruption recovery could not finish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecoverInterruptedError {
    /// The registry could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreLoadError),
    /// The lock could not be taken.
    #[error(transparent)]
    Lock(#[from] StoreLockError),
    /// The updated registry could not be filed.
    #[error(transparent)]
    Save(#[from] StoreSaveError),
}

/// Marks every running managed child interrupted after a restart.
///
/// When the on-disk registry still lists running work, this takes the children lock, interrupts
/// active work in memory, and saves only when the generation changed.
///
/// # Errors
///
/// Returns [`RecoverInterruptedError`] when the registry cannot be read, locked,
/// or written back.
pub async fn recover_interrupted(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<(), RecoverInterruptedError> {
    let observed = store.load().await?;
    if observed.children.is_empty() {
        return Ok(());
    }
    let generation = observed.generation;
    let _lock = store.acquire_lock(clock, timer, cancel).await?;
    let mut registry = store.load().await?;
    registry.interrupt_active();
    if registry.generation != generation {
        store.save(&registry).await?;
    }
    Ok(())
}

/// Reads one child's phase and last outcome from durable state.
///
/// # Errors
///
/// Returns [`WaitError::StateUnavailable`] when the registry cannot be read or
/// locked, and [`WaitError::ChildUnavailable`] when the child is absent.
pub async fn observe(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    child_id: &SessionId,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<Observation, WaitError> {
    let _lock = store
        .acquire_lock(clock, timer, cancel)
        .await
        .map_err(|_| WaitError::StateUnavailable)?;
    let registry = store.load().await.map_err(|_| WaitError::StateUnavailable)?;
    let child = registry
        .children
        .iter()
        .find(|child| child.id.as_str() == child_id.as_str())
        .ok_or(WaitError::ChildUnavailable)?;
    Ok(Observation {
        phase: child.phase,
        outcome: child.last_outcome,
        failure: child.last_failure.clone(),
        metrics: Default::default(),
    })
}

/// Writes one child's phase while work is still active.
///
/// # Errors
///
/// Returns [`RegistryError::ChildNotFound`] when the child is absent,
/// [`RegistryError::StaleWork`] when the work id no longer matches, and store
/// errors when the registry cannot be locked or filed.
pub async fn phase_transition(
    store: &mut dyn crate::scheduler_persistence::ManagedRecords,
    child_id: &SessionId,
    work_id: &str,
    phase: Phase,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<(), PhaseTransitionError> {
    let _lock = store.acquire_lock(clock, timer, cancel).await?;
    let mut registry = store.load().await?;
    let child = registry
        .find_by_id(child_id.as_str())
        .ok_or(RegistryError::ChildNotFound)?;
    let active = child.active.as_ref().ok_or(RegistryError::StaleWork)?;
    if active.id != work_id {
        return Err(RegistryError::StaleWork.into());
    }
    child.phase = phase;
    registry.generation = registry.generation.saturating_add(1);
    store.save(&registry).await?;
    Ok(())
}

/// Why a phase transition could not be filed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PhaseTransitionError {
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

#[cfg(test)]
mod tests;
