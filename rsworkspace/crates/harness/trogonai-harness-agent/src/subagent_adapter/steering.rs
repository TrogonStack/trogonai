//! Steering for a delegated child's running turn.
//!
//! A managed child's turn is driven directly rather than taken off its
//! worker's queue, so the worker is told it is processing and steering joins
//! the turn at the next boundary the turn loop checks.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use crate::prompt_queue::{
    PermissionSnapshot, PromptRoute, QueuedPrompt, SteeringBoundaryKind, SteeringBoundaryResult,
};
use crate::steering_guidance::SteeringBoundarySource;
use crate::worker_runtime::WorkerRuntime;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_subagent::managed_owner::{ActiveSteering, SteeringReceipt};
use trogonai_harness_types::lifecycle_id::TurnId;
use trogonai_harness_types::{ModelId, ProviderAuthorization, ProviderId};

/// Feedback for the active turn of one delegated child.
pub struct ChildSteering {
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
    model: ModelId,
    mode: PermissionMode,
}

impl ChildSteering {
    /// Steering that queues onto `worker` for the turn it is processing.
    #[must_use]
    pub const fn new(
        worker: Rc<RefCell<WorkerRuntime>>,
        tracer: Arc<Tracer>,
        model: ModelId,
        mode: PermissionMode,
    ) -> Self {
        Self {
            worker,
            tracer,
            model,
            mode,
        }
    }
}

impl fmt::Debug for ChildSteering {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ChildSteering").finish_non_exhaustive()
    }
}

impl ActiveSteering for ChildSteering {
    fn admit_active_steering(&self, text: &str, receipt: SteeringReceipt) -> bool {
        let mut prompt = QueuedPrompt::new(
            text,
            PromptRoute {
                model: self.model.clone(),
                authorization: ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            PermissionSnapshot { mode: self.mode },
        );
        prompt.provider = ProviderId::Gateway;
        prompt.steering_receipt = Some(receipt);
        self.worker
            .borrow_mut()
            .admit_active_steering(prompt, &self.tracer)
            .unwrap_or(false)
    }
}

/// Where a child's turn loop reads the steering queued against its worker.
pub struct ChildSteeringBoundary {
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
}

impl ChildSteeringBoundary {
    /// A boundary source over the worker the turn runs on.
    #[must_use]
    pub const fn new(worker: Rc<RefCell<WorkerRuntime>>, tracer: Arc<Tracer>) -> Self {
        Self { worker, tracer }
    }
}

impl SteeringBoundarySource for ChildSteeringBoundary {
    fn take_steering_boundary(&mut self, turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        self.worker
            .borrow_mut()
            .take_steering_boundary(TurnId::new(turn_id), kind, &self.tracer)
    }
}

#[cfg(test)]
mod tests;
