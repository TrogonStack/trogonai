//! Structurally shared snapshots for live libtrogonai forks.

use std::sync::Arc;

use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_types::ProviderUsage;
use trogonai_harness_types::history::HistoryTurn;

/// Durable delivery identity for one steer at a snapshot boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelSteerReceipt {
    /// Caller operation that owns the turn.
    pub operation_id: String,
    /// Idempotency key for this steering message.
    pub message_id: String,
    /// Exact accepted text.
    pub text: String,
    /// Last model call completed when it was accepted.
    pub accepted_after_model_call_index: u32,
    /// Model call that consumed it, when consumed.
    pub model_call_index: Option<u32>,
}

/// Latest replay-safe boundary published by a running kernel session.
#[derive(Clone, Debug)]
pub struct KernelSnapshot {
    /// Stable ancestry shared by branches.
    pub lineage: Arc<str>,
    /// Monotonic boundary revision.
    pub revision: u64,
    /// Structurally shared committed turns.
    pub committed: Arc<Vec<HistoryTurn>>,
    /// First committed turn visible to the model.
    pub context_history_start: usize,
    /// Replay-safe interrupted turn, when one was published.
    pub in_flight: Option<RecoveryCheckpoint>,
    /// Steering receipts retained beside the in-flight checkpoint.
    pub steering: Vec<KernelSteerReceipt>,
    /// Usage observed at this boundary.
    pub turn_usage: ProviderUsage,
}

impl KernelSnapshot {
    /// Builds a snapshot with no in-flight overlay.
    #[must_use]
    pub fn committed(
        lineage: impl Into<Arc<str>>,
        revision: u64,
        committed: Arc<Vec<HistoryTurn>>,
        context_history_start: usize,
        turn_usage: ProviderUsage,
    ) -> Self {
        Self {
            lineage: lineage.into(),
            revision,
            committed,
            context_history_start,
            in_flight: None,
            steering: Vec::new(),
            turn_usage,
        }
    }
}
