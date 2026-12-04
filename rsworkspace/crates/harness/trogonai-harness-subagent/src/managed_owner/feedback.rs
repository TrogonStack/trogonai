//! Steering feedback queued against a running managed child.

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use trogonai_harness_tooling::subagent_label::SteeringDelivery;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::hash::ContentHash;

mod constants;

pub use constants::MAX_FEEDBACK_ITEMS;

/// Delivery state a worker updates when feedback is consumed.
#[derive(Debug, Clone)]
pub struct SteeringReceipt {
    state: Arc<AtomicU8>,
}

impl Default for SteeringReceipt {
    fn default() -> Self {
        Self::new()
    }
}

impl SteeringReceipt {
    /// A receipt that starts in the queued state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(delivery_to_u8(SteeringDelivery::Queued))),
        }
    }

    /// The delivery state the worker last wrote.
    #[must_use]
    pub fn load(&self) -> SteeringDelivery {
        u8_to_delivery(self.state.load(Ordering::SeqCst))
    }

    /// Records one delivery state from the worker.
    pub fn store(&self, delivery: SteeringDelivery) {
        self.state.store(delivery_to_u8(delivery), Ordering::SeqCst);
    }
}

fn delivery_to_u8(delivery: SteeringDelivery) -> u8 {
    match delivery {
        SteeringDelivery::Queued => 0,
        SteeringDelivery::Applied => 1,
        SteeringDelivery::NotApplied => 2,
    }
}

fn u8_to_delivery(value: u8) -> SteeringDelivery {
    match value {
        0 => SteeringDelivery::Queued,
        1 => SteeringDelivery::Applied,
        _ => SteeringDelivery::NotApplied,
    }
}

/// Whether feedback was queued, or why it could not be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackResult {
    /// The receipt now reads as this delivery state.
    Receipt(SteeringDelivery),
    /// The child is not ready to accept feedback yet.
    Waiting,
    /// The owner or child is unavailable.
    Unavailable,
    /// The child was cancelled before feedback landed.
    Cancelled,
    /// The same operation id was reused with a different fingerprint.
    Conflict,
    /// The feedback queue is full.
    Capacity,
}

/// One delivery change a caller has not yet acknowledged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackUpdate {
    /// Which child the receipt belongs to.
    pub child_id: SessionId,
    /// Which operation the receipt names.
    pub operation_id: String,
    /// The delivery state that changed.
    pub delivery: SteeringDelivery,
}

/// A worker that can accept feedback while a turn is active.
pub trait ActiveSteering: Debug {
    /// Queues `text` for the active turn and ties it to `receipt`.
    ///
    /// Returns `false` when the worker is not processing or cannot accept more.
    fn admit_active_steering(&self, text: &str, receipt: SteeringReceipt) -> bool;
}

/// One queued feedback operation tracked by the owner.
#[derive(Debug)]
pub(crate) struct FeedbackEntry {
    pub child_id: SessionId,
    pub operation_id: String,
    pub fingerprint: ContentHash,
    pub receipt: SteeringReceipt,
    pub reported: SteeringDelivery,
}

impl FeedbackEntry {
    pub fn new(child_id: SessionId, operation_id: String, fingerprint: ContentHash) -> Self {
        Self {
            child_id,
            operation_id,
            fingerprint,
            receipt: SteeringReceipt::new(),
            reported: SteeringDelivery::Queued,
        }
    }
}
