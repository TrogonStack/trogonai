//! Which compaction a turn is running, and what the row should say about it.

use trogonai_harness_types::UnixMillis;

/// Process-local identity, distinct from a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperationId(u64);

impl OperationId {
    /// The raw counter value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// What triggered the compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Somebody asked for it.
    Manual,
    /// The runtime decided the context was too large.
    Automatic,
    /// The provider refused to continue without one.
    ProviderOverflow,
}

/// Which step of compaction is under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Before any work starts.
    Preparation,
    /// Summarising what will be kept.
    Summary,
    /// Checking the handoff.
    Validation,
    /// Writing the result back.
    Publication,
}

/// Whether the compacted context reached storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Publication {
    /// Nothing was written.
    #[default]
    NotPublished,
    /// Storage confirmed the write.
    Committed,
    /// Storage could not be confirmed.
    Uncertain,
}

/// How compaction ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The context was compacted.
    Succeeded,
    /// There was nothing to compact.
    NoOp,
    /// Something else was still running.
    Busy,
    /// Somebody stopped it.
    Cancelled,
    /// It did not finish cleanly.
    Failed,
}

/// An error compaction can report, kept for provenance rather than display text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionError {
    /// The run was cancelled cooperatively.
    Cancelled,
    /// The host aborted the work.
    Aborted,
    /// Storage could not confirm the write.
    SessionPersistenceUncertain,
    /// Authentication blocked the run.
    CompactionAuthenticationRejected,
    /// The context exceeds what the model can hold.
    ContextCapacityExceeded,
    /// The host ran out of memory.
    OutOfMemory,
    /// The handoff text was invalid.
    InvalidCompactionHandoff,
    /// The connection timed out.
    ConnectionTimedOut,
}

/// What a finished compaction reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feedback {
    /// How it ended.
    pub outcome: Outcome,
    /// Which step failed, when it failed.
    pub stage: Stage,
    /// Whether storage confirmed the result.
    pub publication: Publication,
    /// The error that escaped, when there was one.
    pub err: Option<CompactionError>,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            outcome: Outcome::Succeeded,
            stage: Stage::Preparation,
            publication: Publication::default(),
            err: None,
        }
    }
}

/// Builds terminal feedback from an error return.
#[must_use]
pub fn failure(err: CompactionError, stage: Stage, cancelled: bool) -> Feedback {
    let outcome = if matches!(err, CompactionError::Cancelled) || (cancelled && matches!(err, CompactionError::Aborted))
    {
        Outcome::Cancelled
    } else {
        Outcome::Failed
    };
    let publication = if matches!(err, CompactionError::SessionPersistenceUncertain) {
        Publication::Uncertain
    } else {
        Publication::NotPublished
    };
    Feedback {
        outcome,
        stage,
        publication,
        err: Some(err),
    }
}

/// Which error return belonged to which compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorProvenance {
    /// The compaction that failed.
    pub operation_id: OperationId,
    /// The turn it belonged to, if any.
    pub turn_id: Option<u64>,
    /// What escaped.
    pub err: CompactionError,
}

/// Where a compaction is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Waiting to start.
    Preparing,
    /// Work is under way.
    Running(Stage),
    /// Work is winding down.
    Stopping(Stage),
    /// It is over.
    Terminal(Feedback),
}

/// One compaction as the row sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    /// Which compaction this is.
    pub id: OperationId,
    /// The turn it belongs to, when one does.
    pub turn_id: Option<u64>,
    /// What triggered it.
    pub origin: Origin,
    /// Where it is in its lifecycle.
    pub phase: Phase,
    /// When the display clock started, in milliseconds.
    pub started_at_ms: i64,
    /// When transient feedback should stop showing.
    pub expires_at_ms: Option<i64>,
    /// Whether the person dismissed terminal feedback.
    pub dismissed: bool,
}

impl Operation {
    /// Whether the row should still mention this compaction.
    #[must_use]
    pub fn visible(&self, now: UnixMillis) -> bool {
        if self.dismissed {
            return false;
        }
        if let Some(expiry) = self.expires_at_ms
            && now.as_millis() >= expiry
        {
            return false;
        }
        match self.phase {
            Phase::Terminal(feedback) => feedback.outcome != Outcome::Succeeded,
            Phase::Preparing | Phase::Running(_) | Phase::Stopping(_) => true,
        }
    }

    /// Whether work is still under way.
    #[must_use]
    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Terminal(_))
    }

    /// Which step the compaction is on.
    #[must_use]
    pub fn stage(&self) -> Stage {
        match self.phase {
            Phase::Preparing => Stage::Preparation,
            Phase::Running(stage) | Phase::Stopping(stage) => stage,
            Phase::Terminal(feedback) => feedback.stage,
        }
    }
}

/// A fixed-size, allocation-free copy of the current compaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Bumps whenever the snapshot changes.
    pub revision: u64,
    /// The compaction being shown, if any.
    pub operation: Option<Operation>,
}

/// Owned compaction state for one worker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// What callers read.
    pub snapshot: Snapshot,
    next_id: u64,
}

impl State {
    /// Starts a new compaction.
    pub fn begin(&mut self, origin: Origin, turn_id: Option<u64>, now: UnixMillis) -> OperationId {
        let id = OperationId(self.next_id);
        self.next_id += 1;
        self.snapshot.operation = Some(Operation {
            id,
            turn_id,
            origin,
            phase: Phase::Preparing,
            started_at_ms: now.as_millis(),
            expires_at_ms: None,
            dismissed: false,
        });
        self.snapshot.revision += 1;
        id
    }

    /// Records that a manual compaction was admitted to a turn.
    pub fn queued(&mut self, id: OperationId, turn_id: u64, now: UnixMillis) {
        let Some(op) = self.match_operation(id) else {
            return;
        };
        if !op.active() {
            return;
        }
        op.turn_id = Some(turn_id);
        op.started_at_ms = now.as_millis();
        self.snapshot.revision += 1;
    }

    /// Moves a compaction into or through a running stage.
    pub fn running(&mut self, id: OperationId, stage: Stage) {
        let Some(op) = self.match_operation(id) else {
            return;
        };
        if !op.active() {
            return;
        }
        let next = match op.phase {
            Phase::Stopping(_) => Phase::Stopping(stage),
            _ => Phase::Running(stage),
        };
        if op.phase == next {
            return;
        }
        op.phase = next;
        self.snapshot.revision += 1;
    }

    /// Begins winding a compaction down.
    pub fn stopping(&mut self, id: OperationId) {
        let Some(op) = self.match_operation(id) else {
            return;
        };
        if !op.active() || matches!(op.phase, Phase::Stopping(_)) {
            return;
        }
        op.phase = Phase::Stopping(op.stage());
        self.snapshot.revision += 1;
    }

    /// Finishes a compaction with terminal feedback.
    pub fn settle(&mut self, id: OperationId, feedback: Feedback, now: UnixMillis) {
        let Some(op) = self.match_operation(id) else {
            return;
        };
        if !op.active() {
            return;
        }
        op.phase = Phase::Terminal(feedback);
        op.expires_at_ms = match feedback.outcome {
            Outcome::NoOp | Outcome::Busy => Some(now.as_millis().saturating_add(1_500)),
            Outcome::Succeeded | Outcome::Cancelled | Outcome::Failed => None,
        };
        self.snapshot.revision += 1;
    }

    /// Dismisses terminal feedback the caller already saw.
    pub fn dismiss(&mut self, id: OperationId, revision: u64) -> bool {
        if revision != self.snapshot.revision {
            return false;
        }
        let Some(op) = self.match_operation(id) else {
            return false;
        };
        if op.active() || op.dismissed {
            return false;
        }
        op.dismissed = true;
        self.snapshot.revision += 1;
        true
    }

    /// Dismisses transient feedback once its expiry passes.
    pub fn expire(&mut self, id: OperationId, revision: u64, now: UnixMillis) -> bool {
        let Some(op) = self.match_operation(id) else {
            return false;
        };
        let Some(expiry) = op.expires_at_ms else {
            return false;
        };
        if now.as_millis() < expiry {
            return false;
        }
        self.dismiss(id, revision)
    }

    fn match_operation(&mut self, id: OperationId) -> Option<&mut Operation> {
        let op = self.snapshot.operation.as_mut()?;
        (op.id == id).then_some(op)
    }
}

#[cfg(test)]
mod tests;
