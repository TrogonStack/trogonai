//! Publication preservation across rewritten transcript sources.

use std::collections::HashMap;

use super::{TranscriptPreparationSource, prepare_indexed_full_transcript_window_source_interruptible};
use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::transcript_blocks::LineProvenance;

/// Entry projections own their following separators and boundary blanks;
/// other provenance ends publication ownership.
#[must_use]
pub fn publication_owner(previous: Option<u32>, line: LineProvenance) -> Option<u32> {
    match line {
        LineProvenance::Entry { entry_id, .. } => Some(entry_id),
        LineProvenance::BlockSeparator | LineProvenance::BoundaryBlank => previous,
        LineProvenance::Unattributed
        | LineProvenance::CappedContinuation
        | LineProvenance::FoldedCommandOutput { .. }
        | LineProvenance::EmptyTranscript => None,
    }
}

fn publication_release_floor(source: &TranscriptPreparationSource) -> u32 {
    if source.publication_entries.is_empty() || source.transcript_visual_row_offsets.is_empty() {
        return 0;
    }
    let mut ends: HashMap<u32, u32> = source.publication_entries.iter().map(|id| (*id, 0)).collect();
    let mut owner = None;
    for (index, line) in source.line_provenance.iter().enumerate() {
        owner = publication_owner(owner, *line);
        if let Some(id) = owner
            && let Some(end) = ends.get_mut(&id)
        {
            *end = source.transcript_visual_row_offsets[index + 1];
        }
    }
    ends.values().copied().min().unwrap_or(u32::MAX)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PublicationRange {
    start: usize,
    end: usize,
}

fn publication_gap_start(source: &TranscriptPreparationSource, at: usize) -> usize {
    let mut start = at;
    while start > 0 {
        match source.line_provenance.get(start - 1) {
            Some(LineProvenance::BlockSeparator | LineProvenance::BoundaryBlank) => start -= 1,
            _ => break,
        }
    }
    start
}

fn publication_ranges(source: &TranscriptPreparationSource) -> HashMap<u32, PublicationRange> {
    let mut ranges = HashMap::new();
    for (index, line) in source.line_provenance.iter().enumerate() {
        let LineProvenance::Entry { entry_id, .. } = line else {
            continue;
        };
        ranges
            .entry(*entry_id)
            .and_modify(|range: &mut PublicationRange| range.end = index + 1)
            .or_insert(PublicationRange {
                start: index,
                end: index + 1,
            });
    }
    for range in ranges.values_mut() {
        while range.end < source.line_provenance.len()
            && matches!(
                source.line_provenance[range.end],
                LineProvenance::BlockSeparator | LineProvenance::BoundaryBlank
            )
        {
            range.end += 1;
        }
    }
    ranges
}

fn source_line_byte(source: &TranscriptPreparationSource, line: usize) -> usize {
    source.hard_line_starts.get(line).copied().unwrap_or(source.bytes.len())
}

fn remap_publication_byte(source: &TranscriptPreparationSource, positions: &[usize], byte: usize) -> usize {
    if byte >= source.bytes.len() {
        #[expect(
            clippy::expect_used,
            reason = "positions holds one entry per line plus one for the end of the text"
        )]
        let end = *positions.last().expect("positions non-empty");
        return end;
    }
    let mut line = 0;
    for (index, start) in source.hard_line_starts.iter().enumerate() {
        if *start > byte {
            break;
        }
        line = index;
    }
    positions[line] + byte - source.hard_line_starts[line]
}

fn publication_line_at(source: &TranscriptPreparationSource, byte: usize) -> usize {
    if byte >= source.bytes.len() {
        return source.hard_line_starts.len();
    }
    let mut line = 0;
    for (index, start) in source.hard_line_starts.iter().enumerate() {
        if *start > byte {
            break;
        }
        line = index;
    }
    line
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PublicationEdit {
    at: usize,
    end: usize,
    old: PublicationRange,
    old_end_byte: usize,
    following_new_entry: bool,
}

/// Keeps only projections already owned by the committed flow.
pub fn preserve_publication_entries<F>(
    before: &TranscriptPreparationSource,
    next: &mut TranscriptPreparationSource,
    entry_ids: &[u32],
    publication_limit: Option<usize>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    build_checkpoint::poll(checkpoint.as_deref_mut())?;
    if entry_ids.is_empty() {
        return Ok(());
    }
    next.ensure_line_index_interruptible(checkpoint.as_deref_mut())?;
    // Provenance capture is gated on `observation_enabled`, so a source can skip it entirely while every read below indexes one entry per hard line. Resize rather than replace so real provenance already captured survives; only the missing tail is filled in.
    if next.line_provenance.len() != next.hard_line_starts.len() {
        next.line_provenance
            .resize(next.hard_line_starts.len(), LineProvenance::Unattributed);
    }
    let old_ranges = publication_ranges(before);
    let next_ranges = publication_ranges(next);
    let mut first_new = next.hard_line_starts.len();
    for (index, line) in next.line_provenance.iter().enumerate() {
        if let LineProvenance::Entry { entry_id, .. } = line
            && !old_ranges.contains_key(entry_id)
        {
            first_new = index;
            break;
        }
    }
    let mut following_positions = vec![0; before.line_provenance.len() + 1];
    following_positions[before.line_provenance.len()] = first_new;
    for reverse in (0..before.line_provenance.len()).rev() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        let mut at = following_positions[reverse + 1];
        if let LineProvenance::Entry { entry_id, .. } = before.line_provenance[reverse]
            && let Some(range) = next_ranges.get(&entry_id)
        {
            at = at.min(range.start);
        }
        following_positions[reverse] = at;
    }
    let mut edits = Vec::new();
    for &id in entry_ids {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        let Some(mut old) = old_ranges.get(&id).copied() else {
            continue;
        };
        let mut old_end_byte = source_line_byte(before, old.end);
        if let Some(limit) = publication_limit
            && !before.publication_entries.contains(&id)
            && old_end_byte > limit
        {
            if source_line_byte(before, old.start) >= limit {
                continue;
            }
            old_end_byte = limit;
            let end_line = publication_line_at(before, limit);
            old.end = end_line + usize::from(source_line_byte(before, end_line) < limit);
        }
        old.start = publication_gap_start(before, old.start);
        if let Some(range) = next_ranges.get(&id) {
            edits.push(PublicationEdit {
                at: publication_gap_start(next, range.start),
                end: range.end,
                old,
                old_end_byte,
                following_new_entry: false,
            });
            continue;
        }
        let at = following_positions[old.end];
        edits.push(PublicationEdit {
            at: publication_gap_start(next, at),
            end: at,
            old,
            old_end_byte,
            following_new_entry: at == first_new && at < next.hard_line_starts.len(),
        });
    }
    if edits.is_empty() {
        return Ok(());
    }
    edits.sort_by(|left, right| {
        left.at
            .cmp(&right.at)
            .then_with(|| left.old.start.cmp(&right.old.start))
    });
    let mut bytes = Vec::new();
    let mut provenance = Vec::new();
    let mut positions = vec![0; next.hard_line_starts.len() + 1];
    let mut cursor = 0;
    let mut old_through = 0;
    let mut publication_owned_end = 0;
    for edit in edits {
        while cursor < edit.at {
            let start = source_line_byte(next, cursor);
            let end = source_line_byte(next, cursor + 1);
            positions[cursor] = bytes.len();
            bytes.extend_from_slice(&next.bytes[start..end]);
            provenance.push(next.line_provenance[cursor]);
            cursor += 1;
        }
        let start = bytes.len();
        let old_start = old_through.max(edit.old.start);
        if start > 0 && bytes[start - 1] != b'\n' {
            bytes.push(b'\n');
        }
        let old_byte_start = source_line_byte(before, old_start);
        build_checkpoint::consume(
            checkpoint.as_deref_mut(),
            edit.old_end_byte.saturating_sub(old_byte_start),
        )?;
        bytes.extend_from_slice(&before.bytes[old_byte_start..edit.old_end_byte]);
        provenance.extend_from_slice(&before.line_provenance[old_start..edit.old.end]);
        old_through = edit.old.end;
        publication_owned_end = bytes.len();
        if edit.end < next.hard_line_starts.len() && bytes.last().copied() != Some(b'\n') {
            bytes.push(b'\n');
        }
        let last_old = before.line_provenance[edit.old.end - 1];
        if edit.following_new_entry
            && !matches!(last_old, LineProvenance::BlockSeparator | LineProvenance::BoundaryBlank)
        {
            let start_byte = source_line_byte(next, edit.at);
            let end_byte = source_line_byte(next, edit.end);
            bytes.extend_from_slice(&next.bytes[start_byte..end_byte]);
            provenance.extend_from_slice(&next.line_provenance[edit.at..edit.end]);
        }
        while cursor < edit.end {
            positions[cursor] = start;
            cursor += 1;
        }
    }
    while cursor < next.hard_line_starts.len() {
        let start = source_line_byte(next, cursor);
        let end = source_line_byte(next, cursor + 1);
        positions[cursor] = bytes.len();
        bytes.extend_from_slice(&next.bytes[start..end]);
        provenance.push(next.line_provenance[cursor]);
        cursor += 1;
    }
    positions[cursor] = bytes.len();
    let mut replacement = prepare_indexed_full_transcript_window_source_interruptible(bytes, next.columns, checkpoint)?;
    let natural_rows = replacement.preview.natural_visual_rows;
    replacement.preview = if next.bytes.is_empty() {
        before.preview
    } else {
        next.preview
    };
    replacement.preview.natural_visual_rows = natural_rows;
    replacement.line_provenance = provenance;
    replacement.publication_entries = entry_ids.to_vec();
    replacement.publication_owned_end = publication_owned_end;
    replacement.folded_summary_indices = next
        .folded_summary_indices
        .iter()
        .map(|line| {
            publication_line_at(
                &replacement,
                remap_publication_byte(next, &positions, source_line_byte(next, *line)),
            )
        })
        .collect();
    replacement.tail_kind = if next.bytes.is_empty() {
        before.tail_kind
    } else {
        next.tail_kind
    };
    replacement.tracked_entry_id = next.tracked_entry_id;
    replacement.tracked_entry_start_line = next.tracked_entry_start_line.map(|line| {
        publication_line_at(
            &replacement,
            remap_publication_byte(next, &positions, source_line_byte(next, line)),
        )
    });
    replacement.replaceable_last_line = next.replaceable_last_line;
    replacement.replaceable_start = remap_publication_byte(next, &positions, next.replaceable_start);
    replacement.replaceable_row = next.replaceable_row;
    replacement.welcome_cut_line = next.welcome_cut_line.map(|line| {
        publication_line_at(
            &replacement,
            remap_publication_byte(next, &positions, source_line_byte(next, line)),
        )
    });
    replacement.welcome_boundary = next.welcome_boundary;
    replacement.recorded_entries_authoritative = true;
    replacement.cache_origin_untrimmed = false;
    replacement.finality = next.finality.clone();
    if let Some(byte) = replacement.finality.mutation_pin_start {
        replacement.finality.mutation_pin_start = Some(remap_publication_byte(next, &positions, byte));
    }
    if let Some(byte) = replacement.finality.assistant_tail_start {
        replacement.finality.assistant_tail_start = Some(remap_publication_byte(next, &positions, byte));
    }
    for floor in &mut replacement.finality.tool_turn_floors {
        floor.start_byte = remap_publication_byte(next, &positions, floor.start_byte);
    }
    *next = replacement;
    Ok(())
}

/// Captures publication release floor from a prepared source.
#[must_use]
pub fn capture_publication_release_floor(source: &TranscriptPreparationSource) -> u32 {
    publication_release_floor(source)
}
