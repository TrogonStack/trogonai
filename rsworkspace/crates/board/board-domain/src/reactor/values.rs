/// The command a reactor issues for one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepCommand {
    DeliverOccurrence,
    RevokeOccurrence,
    CancelOccurrence,
    DeliverEvent,
    DeadLetterEvent,
    ImportAttachment,
    RetryAttachment,
    AwaitAttachment,
}

impl StepCommand {
    /// True when `next` may replace this command for the same step. A delivery gives way to
    /// the command that ends it, never the other way around.
    pub fn yields_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::DeliverOccurrence, Self::RevokeOccurrence | Self::CancelOccurrence)
                | (Self::DeliverEvent, Self::DeadLetterEvent)
        )
    }
}

/// How a lane finished one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Delivered,
    Skipped,
    Revoked,
    Canceled,
    DeadLettered,
}

/// A command a lane issued and has not settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub step: String,
    pub command: StepCommand,
    /// The idempotency key the command carries.
    pub command_id: String,
    /// Delivery attempts that failed before the command was issued.
    pub failures: u32,
    /// The worker attempt that holds the command. Only the holder settles or fails it.
    pub attempt: String,
    /// Until when, in Unix milliseconds, no other worker may take the command over.
    pub lease_until_ms: u64,
    /// The retry floor an attachment step sends to Files, when it sends one.
    pub retry_floor: Option<u32>,
}

/// A failed step and when the lane may try it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    pub step: String,
    pub failures: u32,
    pub next_at_ms: u64,
}

/// Where one lane stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lane {
    /// The last step the lane settled, or the step it first observed.
    pub after: Option<String>,
    /// How `after` settled. Absent when the lane only observed it.
    pub outcome: Option<StepOutcome>,
    pub pending: Option<Pending>,
    pub retry: Option<Retry>,
}

impl Lane {
    /// True before the lane recorded anything.
    pub fn is_new(&self) -> bool {
        self == &Self::default()
    }

    /// The failures recorded for `step`, zero when the lane last failed another step.
    pub fn failures(&self, step: &str) -> u32 {
        self.retry
            .as_ref()
            .filter(|retry| retry.step == step)
            .map_or(0, |retry| retry.failures)
    }
}
