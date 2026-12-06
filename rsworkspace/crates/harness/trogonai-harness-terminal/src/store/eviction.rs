//! Which session's stored bytes a profile gives up first when it is full.

use trogonai_harness_types::SessionId;

use super::Record;
use crate::checkpoint::ScreenRecovery;
use crate::lifecycle::Lifecycle;

/// One session's stored bytes, as weighed for eviction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PayloadCandidate {
    /// The session this one's takeover chain currently answers to.
    pub owner_session_id: SessionId,
    /// The session this candidate's bytes belong to.
    pub session_id: SessionId,
    /// Its lifecycle at the time of the scan.
    pub lifecycle: Lifecycle,
    /// When it was created, in milliseconds.
    pub created_at_ms: i64,
    /// How many bytes its raw output journal holds.
    pub journal_bytes: u64,
    /// How many bytes its saved screen holds.
    pub checkpoint_bytes: u64,
    /// How many of its journal bytes a checkpoint already covers, for a
    /// still-live session.
    pub covered_live_bytes: u64,
}

/// Every candidate a profile's catalog scan found, and their combined size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CandidateList {
    /// The candidates found.
    pub items: Vec<PayloadCandidate>,
    /// The combined size of everything they hold.
    pub total_bytes: u64,
}

/// Which shape of bytes an eviction gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvictionClass {
    /// A finished session's raw output journal.
    CompletedOutput,
    /// A finished session's saved screen.
    CompletedCheckpoint,
    /// A live session's journal bytes a checkpoint already covers.
    LiveCoveredJournal,
}

/// The candidate an eviction pass chose, and what kind of bytes it gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EvictionSelection {
    /// Its position in the scanned candidate list.
    pub index: usize,
    /// What kind of bytes this selection gives up.
    pub class: EvictionClass,
}

/// The oldest eligible candidate to evict, tried in order of the least
/// disruptive class first: a finished session's journal, then its
/// checkpoint, then a live session's already-checkpointed journal bytes.
/// `active_session_id`'s own candidate, if it appears, is never chosen.
pub(crate) fn choose_eviction(items: &[PayloadCandidate], active_session_id: &SessionId) -> Option<EvictionSelection> {
    const CLASSES: [EvictionClass; 3] = [
        EvictionClass::CompletedOutput,
        EvictionClass::CompletedCheckpoint,
        EvictionClass::LiveCoveredJournal,
    ];
    for class in CLASSES {
        let mut selected: Option<usize> = None;
        for (index, item) in items.iter().enumerate() {
            if item.session_id == *active_session_id {
                continue;
            }
            let eligible = match class {
                EvictionClass::CompletedOutput => is_completed(item.lifecycle) && item.journal_bytes != 0,
                EvictionClass::CompletedCheckpoint => is_completed(item.lifecycle) && item.checkpoint_bytes != 0,
                EvictionClass::LiveCoveredJournal => is_live(item.lifecycle) && item.covered_live_bytes != 0,
            };
            if !eligible {
                continue;
            }
            let older = match selected {
                None => true,
                Some(current) => item.created_at_ms < items[current].created_at_ms,
            };
            if older {
                selected = Some(index);
            }
        }
        if let Some(index) = selected {
            return Some(EvictionSelection { index, class });
        }
    }
    None
}

/// Whether a session in this lifecycle is done running, so its stored bytes
/// are eviction candidates outright.
pub(crate) const fn is_completed(lifecycle: Lifecycle) -> bool {
    matches!(lifecycle, Lifecycle::Exited | Lifecycle::Lost | Lifecycle::Closed)
}

/// Whether a session in this lifecycle is still running, so only the part of
/// its journal a checkpoint already covers is an eviction candidate.
pub(crate) const fn is_live(lifecycle: Lifecycle) -> bool {
    matches!(lifecycle, Lifecycle::Starting | Lifecycle::Running)
}

/// The live journal-bytes total overflowed a `u64` while being summed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("live journal bytes overflowed a u64 total")]
pub(crate) struct CapacityExceededError;

/// How many bytes of `record`'s raw output journal a checkpoint already
/// covers, for a still-live session; zero for a finished session or one with
/// no saved screen.
pub(crate) fn covered_live_bytes(record: &Record) -> Result<u64, CapacityExceededError> {
    let checkpoint = match &record.screen_recovery {
        ScreenRecovery::Unavailable(_) => return Ok(0),
        ScreenRecovery::Available(envelope) => envelope,
    };
    if !is_live(record.lifecycle) {
        return Ok(0);
    }
    let mut total: u64 = 0;
    for file in &record.journal_files {
        if file.range.end() > checkpoint.applied_cursor() {
            break;
        }
        total = total.checked_add(file.payload_bytes).ok_or(CapacityExceededError)?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests;
