//! Clearing a record's takeover claim once the process that made it is gone.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::time::UnixMillis;

use crate::attention::{AttentionState, WriteLease};

use super::record::Record;
use super::record_store::{SaveRecordError, save_record};
use super::recovery_evidence::takeover_owner_evidence;

/// Clears `record`'s takeover claim and saves it, if the process that made
/// the claim can no longer be shown to hold it.
///
/// Does nothing, and answers `false`, when nobody holds the write lease as a
/// takeover, or when the process the claim names still matches or cannot be
/// checked at all. Otherwise clears the claim, sets `record.updated_at_ms` to
/// `now`, saves the result, and answers `true`.
///
/// # Errors
///
/// Returns [`SaveRecordError`] when the cleared record could not be saved;
/// `record` is left exactly as it was passed in.
pub(crate) async fn reconcile_takeover_owner_record(
    capability: &mut SessionChildCapability,
    processes: &dyn BackgroundProcesses,
    record: &mut Record,
    now: UnixMillis,
) -> Result<bool, SaveRecordError> {
    if record.attention.write_lease() != WriteLease::Human {
        return Ok(false);
    }
    match takeover_owner_evidence(record, processes) {
        TokenMatch::Matched | TokenMatch::Unavailable => return Ok(false),
        TokenMatch::Missing | TokenMatch::Mismatched => {}
    }

    let mut candidate = record.clone();
    candidate.attention = AttentionState::idle();
    candidate.takeover_owner_pid = None;
    candidate.takeover_owner_process_token = None;
    candidate.updated_at_ms = now.as_millis();

    save_record(capability, &candidate).await?;
    *record = candidate;
    Ok(true)
}

#[cfg(test)]
mod tests;
