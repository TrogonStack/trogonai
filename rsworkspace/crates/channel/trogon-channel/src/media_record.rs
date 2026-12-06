#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::event::MimeType;

/// How the fetch of one attachment ended, as the downloader records it in
/// `channel_media_{prefix}` (ADR#0044). Outcomes only: no record is written
/// when a handle is first seen, so absence is the unresolved state and never a
/// claim that work is under way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MediaRecord {
    /// The bytes are in the media object store under `object_ref`.
    Ready {
        object_ref: String,
        mime: MimeType,
        /// What was actually stored, which the platform's advertised size only
        /// approximated.
        size: u64,
    },
    /// The downloader gave up, and why, for the agent to be told rather than
    /// left waiting.
    Failed { error: String },
}

/// What a reader waiting on an attachment learned before its deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaOutcome {
    Recorded(MediaRecord),
    /// Nothing was recorded in time: the downloader is behind, down, or never
    /// ran. Reported to the agent as an unavailable attachment, never as a
    /// failed turn.
    Unavailable,
}
