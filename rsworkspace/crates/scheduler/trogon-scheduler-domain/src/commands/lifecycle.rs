// Keep the production transition rules independent of wire types so they can be extracted into Lean.
pub enum Lifecycle {
    Missing,
    Enabled,
    Disabled,
    Deleted,
}

pub enum Change {
    CreatedEnabled,
    CreatedPaused,
    Removed,
    Paused,
    Resumed,
    OccurrenceRecorded,
    OccurrenceScheduled,
    Completed,
}

pub enum ResumeDecision {
    NotFound,
    Deleted,
    AlreadyActive,
    AlreadyCompleted,
    EmitResumed,
}

pub fn evolve(current: Lifecycle, change: Change) -> Lifecycle {
    match (current, change) {
        (Lifecycle::Deleted, _) | (_, Change::Removed) => Lifecycle::Deleted,
        (_, Change::CreatedEnabled | Change::Resumed) => Lifecycle::Enabled,
        (_, Change::CreatedPaused | Change::Paused) => Lifecycle::Disabled,
        (status, Change::OccurrenceRecorded | Change::OccurrenceScheduled | Change::Completed) => status,
    }
}

pub fn resume(current: Lifecycle, completed: Option<bool>) -> ResumeDecision {
    match current {
        Lifecycle::Missing => ResumeDecision::NotFound,
        Lifecycle::Deleted => ResumeDecision::Deleted,
        Lifecycle::Enabled => ResumeDecision::AlreadyActive,
        Lifecycle::Disabled => match completed {
            Some(true) => ResumeDecision::AlreadyCompleted,
            Some(false) | None => ResumeDecision::EmitResumed,
        },
    }
}
