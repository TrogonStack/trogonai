//! Rewrite-publication retention for committed transcript frames.
//!
//! The publication-preservation machinery lives beside the source it rewrites so that preparation and
//! rewriting do not depend on each other; it is re-exported here.

use std::collections::HashMap;

use crate::source_preparation::{RetentionIdentity, RetentionTextExtent};
pub use crate::source_preparation::{
    capture_publication_release_floor, preserve_publication_entries, publication_owner,
};
use crate::transcript_blocks::{self, LineProvenance, RawEntryClass, TranscriptEntry};

/// Restricts the receipt to the source prefix materialized by a held frame.
pub fn retain_prefix(identity: &mut RetentionIdentity, entries: &[TranscriptEntry], prefix: &[u8], cols: u16) -> u32 {
    let hard_lines = crate::viewport_selection::build_hard_line_starts(prefix);
    let line_count = identity.lines.len().min(hard_lines.len());
    let mut spans: HashMap<u32, (usize, usize, u32)> = HashMap::new();
    let mut visual_rows = 0_u32;
    let mut owner = None;
    for index in 0..hard_lines.len() {
        let line_ref = crate::viewport_selection::hard_line_ref_at(&hard_lines, prefix.len(), index);
        let line = line_ref.resolve(prefix);
        visual_rows = visual_rows.saturating_add(u32::from(transcript_blocks::visual_rows_for_line(line, cols)));
        if index >= line_count {
            continue;
        }
        owner = publication_owner(owner, identity.lines[index]);
        if let LineProvenance::Entry { entry_id, .. } = identity.lines[index] {
            let end = hard_lines.starts.get(index + 1).copied().unwrap_or(prefix.len());
            spans.entry(entry_id).and_modify(|span| span.1 = end).or_insert((
                hard_lines.starts[index],
                end,
                visual_rows,
            ));
        }
        if let Some(id) = owner
            && let Some(span) = spans.get_mut(&id)
        {
            span.2 = visual_rows;
        }
    }
    let mut text_extents = Vec::new();
    for entry in entries {
        let entry_id = entry.id();
        let Some((start, end, _)) = spans.get(&entry_id).copied() else {
            continue;
        };
        let mut bytes = match entry {
            TranscriptEntry::AssistantTurn { segments, .. } => segments.text.len(),
            TranscriptEntry::RawBytes { bytes, .. } => bytes.len(),
            _ => continue,
        };
        if end == prefix.len() {
            if let TranscriptEntry::AssistantTurn { segments, .. } = entry {
                let map = crate::assistant_wrap::retention_source_map(&segments.text, cols);
                bytes = bytes.min(map.source_at(end - start));
            } else if let TranscriptEntry::RawBytes { class, .. } = entry
                && *class != RawEntryClass::ToolStatus
            {
                bytes = bytes.min(end - start);
            }
        }
        text_extents.push(RetentionTextExtent { entry_id, bytes });
    }
    identity.lines.truncate(line_count);
    identity.text_extents = text_extents;
    identity.publication_release_floor = if identity.publication_entries.is_empty() {
        0
    } else {
        identity
            .publication_entries
            .iter()
            .map(|id| spans.get(id).map_or(0, |span| span.2))
            .min()
            .unwrap_or(u32::MAX)
    };
    visual_rows
}

#[cfg(test)]
mod tests;
