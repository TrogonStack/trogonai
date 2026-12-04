//! Whether a takeover claim's process owner is the one a record recorded,
//! what a host says of the process and takeover-owner process a record
//! names, and what evidence a record's saved screen amounts to.
//!
//! `optional_text_eql` is dropped: it is `Option<&str>::eq`, which
//! [`Option<String>`]'s derived `PartialEq` already gives for free.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_types::process_token::TokenMatch;

use crate::authority::ProcessOwner;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::recovery::{CheckpointEvidence, ProcessEvidence};

use super::record::Record;

/// Whether `owner` is the process `record` recorded as having taken it over.
#[must_use]
pub(crate) fn takeover_owner_matches(record: &Record, owner: &ProcessOwner) -> bool {
    let Some(pid) = record.takeover_owner_pid.as_deref() else {
        return false;
    };
    let Some(process_token) = record.takeover_owner_process_token.as_deref() else {
        return false;
    };
    pid == owner.pid().to_string() && process_token == owner.token()
}

/// What `processes` says of the process `record` names as its own.
#[must_use]
pub(crate) fn process_evidence_for(record: &Record, processes: &dyn BackgroundProcesses) -> ProcessEvidence {
    let Some(pid) = record.pid.as_deref() else {
        return ProcessEvidence::Missing;
    };
    let Some(token_text) = record.process_token.as_deref() else {
        return ProcessEvidence::Missing;
    };
    let Ok(token) = token_text.parse() else {
        return ProcessEvidence::Mismatched;
    };
    match processes.match_token(pid, &token) {
        TokenMatch::Matched => ProcessEvidence::Matched,
        TokenMatch::Missing => ProcessEvidence::Missing,
        TokenMatch::Mismatched => ProcessEvidence::Mismatched,
        TokenMatch::Unavailable => ProcessEvidence::Unavailable,
    }
}

/// What `processes` says of the process `record` names as its takeover owner.
#[must_use]
pub(crate) fn takeover_owner_evidence(record: &Record, processes: &dyn BackgroundProcesses) -> TokenMatch {
    let Some(pid) = record.takeover_owner_pid.as_deref() else {
        return TokenMatch::Mismatched;
    };
    let Some(token_text) = record.takeover_owner_process_token.as_deref() else {
        return TokenMatch::Mismatched;
    };
    let Ok(token) = token_text.parse() else {
        return TokenMatch::Mismatched;
    };
    processes.match_token(pid, &token)
}

/// What evidence `record`'s saved screen amounts to.
#[must_use]
pub(crate) const fn checkpoint_evidence_for(record: &Record) -> CheckpointEvidence {
    match record.screen_recovery {
        ScreenRecovery::Available(_) => CheckpointEvidence::ValidContiguous,
        ScreenRecovery::Unavailable(reason) => match reason {
            ScreenUnavailableReason::Missing => CheckpointEvidence::Missing,
            ScreenUnavailableReason::Corrupt => CheckpointEvidence::Corrupt,
            ScreenUnavailableReason::UnsupportedSchema => CheckpointEvidence::Unsupported,
            ScreenUnavailableReason::RetentionEvicted => CheckpointEvidence::RetentionEvicted,
            ScreenUnavailableReason::RawGap => CheckpointEvidence::Disconnected,
            ScreenUnavailableReason::ResizeUncheckpointed => CheckpointEvidence::ResizeUncheckpointed,
        },
    }
}

#[cfg(test)]
mod tests;
