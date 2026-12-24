//! Identity of one committed source for retention coordinate mapping.

use super::publication::capture_publication_release_floor;
use super::{TranscriptPreparationSource, TranscriptPreparationState};
use crate::transcript_blocks::{LineProvenance, TranscriptEntry};

/// Coordinates for one committed source, not another text history.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetentionIdentity {
    /// Line provenance captured with the committed source.
    pub lines: Vec<LineProvenance>,
    /// Retained byte extents keyed by entry id.
    pub text_extents: Vec<RetentionTextExtent>,
    /// Entry ids whose terminal projections remain owned by the committed flow.
    pub publication_entries: Vec<u32>,
    /// History visual offset below which publication entries may be released.
    pub publication_release_floor: u32,
}

/// Retained byte extent for one entry at commit time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetentionTextExtent {
    /// Entry whose bytes were captured.
    pub entry_id: u32,
    /// Retained byte length at capture time.
    pub bytes: usize,
}

impl RetentionIdentity {
    /// Captures line provenance and text extents from a prepared source.
    pub fn capture(state: &impl TranscriptPreparationState, source: &TranscriptPreparationSource) -> Self {
        let mut text_extents = Vec::new();
        for entry in state.entries() {
            let bytes = match entry {
                TranscriptEntry::AssistantTurn { segments, .. } => segments.text.len(),
                TranscriptEntry::RawBytes { bytes, .. } => bytes.len(),
                _ => continue,
            };
            text_extents.push(RetentionTextExtent {
                entry_id: entry.id(),
                bytes,
            });
        }
        Self {
            lines: source.line_provenance.clone(),
            text_extents,
            publication_entries: source.publication_entries.clone(),
            publication_release_floor: capture_publication_release_floor(source),
        }
    }
}
