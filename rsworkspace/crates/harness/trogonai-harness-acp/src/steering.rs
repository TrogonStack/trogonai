//! Idempotent steering queued against an ACP turn in flight.

use std::cell::RefCell;
use std::rc::Rc;

use trogonai_harness_agent::kernel_snapshot::KernelSteerReceipt;
use trogonai_harness_agent::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use trogonai_harness_agent::steering_guidance::{ModelCallInterrupt, SteeringBoundarySource};
use trogonai_harness_contracts::OperationId;
use trogonai_harness_types::{ContentHash, TurnId};

mod constants;
use constants::MAX_STEERS;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Steer {
    operation_id: OperationId,
    message_id: OperationId,
    fingerprint: ContentHash,
    text: String,
    accepted_after_model_call_index: u32,
    model_call_index: Option<u32>,
    consumed: bool,
}

#[derive(Debug, Default)]
enum ModelCall {
    #[default]
    Idle,
    Replying(ModelCallInterrupt),
    Interrupted,
    WorkingOnTools,
}

#[derive(Debug, Default)]
struct State {
    active_turn: Option<TurnId>,
    model_call_index: u32,
    steers: Vec<Steer>,
    restored_pending: bool,
    model_call: ModelCall,
}

impl State {
    fn interrupt_reply(&mut self) {
        if let ModelCall::Replying(interrupt) = &self.model_call {
            interrupt.claim();
            self.model_call = ModelCall::Interrupted;
        }
    }

    fn unplaced(&self) -> impl Iterator<Item = &Steer> {
        self.steers.iter().filter(|steer| !steer.consumed)
    }

    fn has_unplaced_steers(&self) -> bool {
        self.unplaced().next().is_some()
    }

    fn bind_unplaced(&mut self, model_call_index: u32) -> Vec<String> {
        self.steers
            .iter_mut()
            .filter(|steer| !steer.consumed)
            .map(|steer| {
                steer.model_call_index = Some(model_call_index);
                steer.consumed = true;
                steer.text.clone()
            })
            .collect()
    }
}

/// Shared steering state read by dispatch and the turn loop.
#[derive(Clone, Debug, Default)]
pub struct SessionSteering(Rc<RefCell<State>>);

/// Result of accepting an identified steer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerAdmission {
    /// Newly retained for a future model boundary.
    Queued {
        /// One-based FIFO receipt index.
        index: u32,
    },
    /// Existing receipt returned without queueing twice.
    Replayed {
        /// One-based FIFO receipt index.
        index: u32,
        /// Boundary that consumed it, when consumed.
        model_call_index: Option<u32>,
    },
    /// Message identity was reused for different input.
    Conflict,
    /// No running turn can accept guidance.
    NoActiveTurn,
    /// The bounded receipt queue is full.
    Capacity,
}

impl SessionSteering {
    /// Opens steering for `turn_id`.
    pub fn begin(&self, turn_id: TurnId) {
        let mut state = self.0.borrow_mut();
        if !state.restored_pending {
            state.steers.clear();
        }
        state.restored_pending = false;
        state.active_turn = Some(turn_id);
        state.model_call_index = state
            .steers
            .iter()
            .filter_map(|steer| steer.model_call_index)
            .max()
            .unwrap_or(0);
    }

    /// Closes steering if `turn_id` still owns it.
    pub fn finish(&self, turn_id: TurnId) {
        let mut state = self.0.borrow_mut();
        if state.active_turn == Some(turn_id) {
            state.active_turn = None;
            state.model_call = ModelCall::Idle;
        }
    }

    pub(crate) fn can_admit(&self, operation_id: &OperationId, message_id: &OperationId, text: &str) -> bool {
        let state = self.0.borrow();
        state.active_turn.is_some()
            && match state.steers.iter().find(|steer| steer.message_id == *message_id) {
                Some(steer) => {
                    steer.operation_id == *operation_id && steer.fingerprint == ContentHash::of(text.as_bytes())
                }
                None => state.steers.len() < MAX_STEERS,
            }
    }

    /// Whether [`Self::admit`] would newly queue a steer named `message_id`.
    pub(crate) fn would_queue(&self, message_id: &OperationId) -> bool {
        let state = self.0.borrow();
        state.active_turn.is_some()
            && state.steers.len() < MAX_STEERS
            && state.steers.iter().all(|steer| steer.message_id != *message_id)
    }

    /// Guidance accepted and not placed yet, in order.
    pub(crate) fn unplaced(&self) -> Vec<String> {
        self.0.borrow().unplaced().map(|steer| steer.text.clone()).collect()
    }

    /// Binds and returns what a stopped turn accepted and never placed.
    pub(crate) fn take_unplaced(&self) -> Vec<String> {
        let mut state = self.0.borrow_mut();
        let model_call_index = state.model_call_index.saturating_add(1);
        state.bind_unplaced(model_call_index)
    }

    /// Retains or replays one identified steer.
    pub fn admit(&self, operation_id: OperationId, message_id: OperationId, text: String) -> SteerAdmission {
        let fingerprint = ContentHash::of(text.as_bytes());
        let mut state = self.0.borrow_mut();
        if state.active_turn.is_none() {
            return SteerAdmission::NoActiveTurn;
        }
        if let Some((index, steer)) = state
            .steers
            .iter()
            .enumerate()
            .find(|(_, steer)| steer.message_id == message_id)
        {
            if steer.operation_id != operation_id || steer.fingerprint != fingerprint {
                return SteerAdmission::Conflict;
            }
            return SteerAdmission::Replayed {
                index: u32::try_from(index + 1).unwrap_or(u32::MAX),
                model_call_index: steer.model_call_index,
            };
        }
        if state.steers.len() == MAX_STEERS {
            return SteerAdmission::Capacity;
        }
        let accepted_after_model_call_index = state.model_call_index;
        state.steers.push(Steer {
            operation_id,
            message_id,
            fingerprint,
            text,
            accepted_after_model_call_index,
            model_call_index: None,
            consumed: false,
        });
        state.interrupt_reply();
        SteerAdmission::Queued {
            index: u32::try_from(state.steers.len()).unwrap_or(u32::MAX),
        }
    }

    #[must_use]
    /// Returns an adapter for the synchronous turn seam.
    pub fn boundary_source(&self) -> SessionSteeringBoundary {
        SessionSteeringBoundary(self.clone())
    }

    /// Copies durable receipt state into a replay-safe kernel snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Vec<KernelSteerReceipt> {
        self.0
            .borrow()
            .steers
            .iter()
            .map(|steer| KernelSteerReceipt {
                operation_id: steer.operation_id.as_str().to_owned(),
                message_id: steer.message_id.as_str().to_owned(),
                text: steer.text.clone(),
                accepted_after_model_call_index: steer.accepted_after_model_call_index,
                model_call_index: steer.model_call_index,
            })
            .collect()
    }

    /// Restores receipts carried by a fork boundary.
    pub fn restore(&self, receipts: &[KernelSteerReceipt]) {
        let mut state = self.0.borrow_mut();
        state.steers = receipts
            .iter()
            .filter_map(|receipt| {
                Some(Steer {
                    operation_id: OperationId::new(receipt.operation_id.clone()).ok()?,
                    message_id: OperationId::new(receipt.message_id.clone()).ok()?,
                    fingerprint: ContentHash::of(receipt.text.as_bytes()),
                    text: receipt.text.clone(),
                    accepted_after_model_call_index: receipt.accepted_after_model_call_index,
                    model_call_index: receipt.model_call_index,
                    consumed: receipt.model_call_index.is_some(),
                })
            })
            .collect();
        state.restored_pending = true;
    }
}

/// Turn-local adapter over shared steering state.
pub struct SessionSteeringBoundary(SessionSteering);

impl SteeringBoundarySource for SessionSteeringBoundary {
    fn take_steering_boundary(&mut self, turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        let mut state = self.0.0.borrow_mut();
        if state.active_turn != Some(TurnId::new(turn_id)) {
            return SteeringBoundaryResult::None;
        }
        let model_call_index = if kind == SteeringBoundaryKind::Cancelled {
            state.model_call_index.saturating_add(1)
        } else {
            state.model_call_index = state.model_call_index.saturating_add(1);
            state.model_call_index
        };
        let messages = state.bind_unplaced(model_call_index);
        if messages.is_empty() {
            SteeringBoundaryResult::None
        } else {
            SteeringBoundaryResult::ContinueTurn(messages)
        }
    }

    fn open_model_call(&mut self, turn_id: u64) -> Option<ModelCallInterrupt> {
        let mut state = self.0.0.borrow_mut();
        if state.active_turn != Some(TurnId::new(turn_id)) {
            return None;
        }
        let interrupt = ModelCallInterrupt::new();
        state.model_call = ModelCall::Replying(interrupt.clone());
        if state.has_unplaced_steers() {
            state.interrupt_reply();
        }
        Some(interrupt)
    }

    fn tool_call_announced(&mut self) {
        let mut state = self.0.0.borrow_mut();
        if matches!(state.model_call, ModelCall::Replying(_)) {
            state.model_call = ModelCall::WorkingOnTools;
        }
    }

    fn close_model_call(&mut self) {
        self.0.0.borrow_mut().model_call = ModelCall::Idle;
    }
}

#[cfg(test)]
mod tests;
