//! What to do with a session record found on disk after a restart.

use crate::checkpoint::ScreenUnavailableReason;
use crate::lifecycle::Lifecycle;

/// What the durable record itself turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordEvidence {
    /// A record this build can read.
    Valid,
    /// No record where one was expected.
    Missing,
    /// A record that stops partway.
    Partial,
    /// A record that is not what it says it is.
    Corrupt,
    /// A record from a build that wrote it differently.
    Unsupported,
}

/// What was found of the host that held the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostEvidence {
    /// The host that wrote the record is the host that is here.
    PresentSame,
    /// A host is here, and it is not that one.
    PresentForeign,
    /// No host at all.
    Absent,
}

/// What was found of the process the session was running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessEvidence {
    /// The process the record names is the process that is there.
    Matched,
    /// Nothing is there.
    Missing,
    /// Something is there and it is something else.
    Mismatched,
    /// Whether anything is there cannot be asked on this machine.
    Unavailable,
}

/// What was found of the screen saved for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckpointEvidence {
    /// A screen, and the output since it, with nothing missing between.
    ValidContiguous,
    /// No screen was saved.
    Missing,
    /// A screen that is not what it says it is.
    Corrupt,
    /// A screen from a build that wrote it differently.
    Unsupported,
    /// A screen, and a hole in the output since it.
    Disconnected,
    /// A screen that was thrown away to make room.
    RetentionEvicted,
    /// A screen from before a resize, which nothing has redrawn since.
    ResizeUncheckpointed,
}

/// Everything recovery knows about one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecoveryFacts {
    /// What the record turned out to be.
    pub record: RecordEvidence,
    /// What the record says the session was doing.
    pub lifecycle: Lifecycle,
    /// Whether the record says the child ended.
    pub termination_present: bool,
    /// What was found of the host.
    pub host: HostEvidence,
    /// What was found of the process.
    pub process: ProcessEvidence,
    /// What was found of the saved screen.
    pub checkpoint: CheckpointEvidence,
}

/// What becomes of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Disposition {
    /// The session is still running and is kept as it is.
    RetainLive,
    /// The session is over and the record of it is kept.
    RetainFinal,
    /// The session ended while nobody was watching, and is written down as
    /// ended.
    FinalizeExited,
    /// Nothing here can say what became of the session.
    MarkLost,
    /// The record cannot be trusted, so it is set aside rather than read.
    IsolateCorrupt,
    /// This machine cannot say, so nothing is decided yet.
    Unavailable,
}

/// What recovery decided about one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decision {
    /// What becomes of the record.
    pub disposition: Disposition,
    /// What the session is now said to be doing.
    pub lifecycle: Lifecycle,
    /// Why the screen cannot be shown, when it cannot.
    pub screen_unavailable: Option<ScreenUnavailableReason>,
}

/// What becomes of the record these facts are about.
///
/// Nothing is restarted. A record that cannot be read is set aside; a session
/// already over is left over; a child that ended is written down as ended; and
/// a session is only kept live when this host is the host that had it and the
/// process it names is the process that is there.
#[must_use]
pub fn reconcile(facts: RecoveryFacts) -> Decision {
    if facts.record != RecordEvidence::Valid {
        return Decision {
            disposition: Disposition::IsolateCorrupt,
            lifecycle: Lifecycle::Lost,
            screen_unavailable: Some(record_screen_reason(facts.record)),
        };
    }

    let screen_unavailable = checkpoint_reason(facts.checkpoint);
    let disposition = match (facts.lifecycle, facts.termination_present) {
        (Lifecycle::Exited | Lifecycle::Lost | Lifecycle::Closed, _) => {
            return Decision {
                disposition: Disposition::RetainFinal,
                lifecycle: facts.lifecycle,
                screen_unavailable,
            };
        }
        (_, true) => {
            return Decision {
                disposition: Disposition::FinalizeExited,
                lifecycle: Lifecycle::Exited,
                screen_unavailable,
            };
        }
        _ => match (facts.host, facts.process) {
            (HostEvidence::PresentSame, ProcessEvidence::Matched) => Disposition::RetainLive,
            (HostEvidence::PresentSame, ProcessEvidence::Unavailable) => Disposition::Unavailable,
            _ => Disposition::MarkLost,
        },
    };
    Decision {
        disposition,
        lifecycle: match disposition {
            Disposition::MarkLost => Lifecycle::Lost,
            _ => facts.lifecycle,
        },
        screen_unavailable,
    }
}

/// Why a screen cannot be shown for a record that could not be read.
const fn record_screen_reason(evidence: RecordEvidence) -> ScreenUnavailableReason {
    match evidence {
        RecordEvidence::Valid | RecordEvidence::Missing => ScreenUnavailableReason::Missing,
        RecordEvidence::Partial | RecordEvidence::Corrupt => ScreenUnavailableReason::Corrupt,
        RecordEvidence::Unsupported => ScreenUnavailableReason::UnsupportedSchema,
    }
}

/// Why a screen cannot be shown, given what was found of the saved one.
const fn checkpoint_reason(evidence: CheckpointEvidence) -> Option<ScreenUnavailableReason> {
    match evidence {
        CheckpointEvidence::ValidContiguous => None,
        CheckpointEvidence::Missing => Some(ScreenUnavailableReason::Missing),
        CheckpointEvidence::Corrupt => Some(ScreenUnavailableReason::Corrupt),
        CheckpointEvidence::Unsupported => Some(ScreenUnavailableReason::UnsupportedSchema),
        CheckpointEvidence::Disconnected => Some(ScreenUnavailableReason::RawGap),
        CheckpointEvidence::RetentionEvicted => Some(ScreenUnavailableReason::RetentionEvicted),
        CheckpointEvidence::ResizeUncheckpointed => Some(ScreenUnavailableReason::ResizeUncheckpointed),
    }
}

#[cfg(test)]
mod tests;
