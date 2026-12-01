//! Maps transcript viewport coordinates through structured retention trims.

use std::collections::HashMap;

use crate::assistant_wrap::RetentionSourceMap;
use crate::source_preparation::TranscriptPreparationSource;
pub use crate::source_preparation::{RetentionIdentity, RetentionTextExtent};
use crate::transcript_blocks::{self, LineProvenance, ProjectionPart};

/// Per-entry row mapping inputs for one retention trim.
#[derive(Debug)]
pub struct RetentionEntryRows<'a> {
    /// Entry whose prefix was trimmed.
    pub entry_id: u32,
    /// Bytes removed from the entry prefix.
    pub removed_bytes: usize,
    /// Hard-line starts before retention.
    pub before: &'a [usize],
    /// Hard-line starts after retention.
    pub retained: &'a [usize],
    /// Raw bytes before retention, when applicable.
    pub raw_before: Option<&'a [u8]>,
    /// Raw bytes after retention.
    pub raw_retained: &'a [u8],
    /// Assistant source map before retention.
    pub assistant_before: Option<RetentionSourceMap>,
    /// Assistant source map after retention.
    pub assistant_retained: Option<RetentionSourceMap>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct EntryIdentity {
    entry_id: u32,
    entry_class: transcript_blocks::TranscriptEntryClass,
    projection_part: ProjectionPart,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RetainedRange {
    start: usize,
    end: usize,
}

/// Maps boundaries through the producer's retained version of the same source.
pub struct RetentionRebase<'a> {
    before: &'a TranscriptPreparationSource,
    retained: &'a TranscriptPreparationSource,
    entry_rows: &'a [RetentionEntryRows<'a>],
    retained_ranges: HashMap<EntryIdentity, RetainedRange>,
}

impl<'a> RetentionRebase<'a> {
    /// Builds a rebase map from before/after prepared sources.
    #[must_use]
    pub fn new(
        before: &'a TranscriptPreparationSource,
        retained: &'a TranscriptPreparationSource,
        entry_rows: &'a [RetentionEntryRows<'a>],
    ) -> Self {
        let mut retained_ranges: HashMap<EntryIdentity, RetainedRange> = HashMap::new();
        for (index, identity) in retained.line_provenance.iter().enumerate() {
            if let LineProvenance::Entry {
                entry_id,
                entry_class,
                projection_part,
            } = identity
            {
                let key = EntryIdentity {
                    entry_id: *entry_id,
                    entry_class: *entry_class,
                    projection_part: *projection_part,
                };
                match retained_ranges.get_mut(&key) {
                    Some(range) => range.end = index + 1,
                    None => {
                        retained_ranges.insert(
                            key,
                            RetainedRange {
                                start: index,
                                end: index + 1,
                            },
                        );
                    }
                }
            }
        }
        Self {
            before,
            retained,
            entry_rows,
            retained_ranges,
        }
    }

    /// Maps one old hard-line index to the retained document.
    #[must_use]
    pub fn line(&self, old_line: usize) -> usize {
        if old_line >= self.before.line_provenance.len() {
            return self.retained.hard_line_starts.len();
        }
        let mut probe = old_line;
        while probe < self.before.line_provenance.len() {
            let LineProvenance::Entry {
                entry_id,
                entry_class,
                projection_part,
            } = self.before.line_provenance[probe]
            else {
                probe += 1;
                continue;
            };
            let key = EntryIdentity {
                entry_id,
                entry_class,
                projection_part,
            };
            let Some(range) = self.retained_ranges.get(&key) else {
                while probe + 1 < self.before.line_provenance.len()
                    && self.before.line_provenance[probe + 1] == self.before.line_provenance[probe]
                {
                    probe += 1;
                }
                probe += 1;
                continue;
            };
            let start = range.start;
            let new_end = range.end;
            if probe != old_line {
                let previous = self.before.line_provenance[old_line];
                if let (
                    LineProvenance::Entry {
                        projection_part: ProjectionPart::GroupHeader,
                        ..
                    },
                    ProjectionPart::GroupChild,
                ) = (previous, key.projection_part)
                {
                    return start.saturating_sub(1);
                }
                return if self.before.line_provenance[old_line] == LineProvenance::BlockSeparator {
                    start.saturating_sub(probe - old_line).min(start)
                } else {
                    start
                };
            }
            let mut old_start = probe;
            while old_start > 0 && self.before.line_provenance[old_start - 1] == self.before.line_provenance[probe] {
                old_start -= 1;
            }
            let ordinal = old_line - old_start;
            for rows in self.entry_rows {
                if rows.entry_id != entry_id {
                    continue;
                }
                if ordinal >= rows.before.len() || rows.retained.is_empty() {
                    return new_end;
                }
                let retained_byte = rows.before[ordinal].saturating_sub(rows.removed_bytes);
                let mut retained_row = 0;
                for (row, source_byte) in rows.retained.iter().enumerate() {
                    if *source_byte > retained_byte {
                        break;
                    }
                    retained_row = row;
                }
                return new_end.min(start + retained_row);
            }
            return new_end.min(start + ordinal);
        }
        self.retained.hard_line_starts.len()
    }

    /// Maps one old visual offset to the retained document.
    #[must_use]
    pub fn visual(&self, old_offset: u32) -> u32 {
        let offsets = &self.before.transcript_visual_row_offsets;
        if offsets.is_empty() {
            return 0;
        }
        let mut old_line = 0;
        while old_line + 1 < offsets.len() && offsets[old_line + 1] <= old_offset {
            old_line += 1;
        }
        let new_line = self.line(old_line);
        let new_offsets = &self.retained.transcript_visual_row_offsets;
        if new_offsets.is_empty() {
            return 0;
        }
        let base = new_offsets[new_line.min(new_offsets.len() - 1)];
        if old_line < self.before.line_provenance.len()
            && new_line < self.retained.line_provenance.len()
            && self.before.line_provenance[old_line] != self.retained.line_provenance[new_line]
        {
            return base;
        }
        let partial = old_offset.saturating_sub(offsets[old_line]);
        if old_line < self.before.line_provenance.len()
            && let LineProvenance::Entry { entry_id, .. } = self.before.line_provenance[old_line]
        {
            for rows in self.entry_rows {
                let Some(text) = rows.raw_before else {
                    continue;
                };
                if rows.entry_id != entry_id {
                    continue;
                }
                let mut old_start = old_line;
                while old_start > 0
                    && self.before.line_provenance[old_start - 1] == self.before.line_provenance[old_line]
                {
                    old_start -= 1;
                }
                let ordinal = old_line - old_start;
                if ordinal >= rows.before.len() {
                    return base;
                }
                let raw_start = rows.before[ordinal];
                let raw_end = rows.before.get(ordinal + 1).copied().unwrap_or(text.len());
                let point = raw_start
                    .saturating_add(crate::transcript_measure::skip_visual_rows_in_line(
                        &text[raw_start..raw_end],
                        self.before.columns,
                        partial as u16,
                    ))
                    .saturating_sub(rows.removed_bytes);
                let mut new_ordinal = 0;
                for (index, start) in rows.retained.iter().enumerate() {
                    if *start > point {
                        break;
                    }
                    new_ordinal = index;
                }
                if rows.retained.is_empty() || new_line >= self.retained.transcript_line_visual_rows.len() {
                    return base;
                }
                let start = rows.retained[new_ordinal];
                let end = rows
                    .retained
                    .get(new_ordinal + 1)
                    .copied()
                    .unwrap_or(rows.raw_retained.len());
                let mut lo = 0_u16;
                let mut hi = self.retained.transcript_line_visual_rows[new_line];
                while lo + 1 < hi {
                    let mid = lo + (hi - lo) / 2;
                    if crate::transcript_measure::skip_visual_rows_in_line(
                        &rows.raw_retained[start..end],
                        self.retained.columns,
                        mid,
                    ) <= point.saturating_sub(start)
                    {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                return base + u32::from(lo);
            }
        }
        base + if new_line < self.retained.transcript_line_visual_rows.len() {
            partial.min(u32::from(
                self.retained.transcript_line_visual_rows[new_line].saturating_sub(1),
            ))
        } else {
            0
        }
    }

    /// Maps one old byte offset to the retained document.
    #[must_use]
    pub fn byte(&self, old_offset: usize) -> usize {
        if old_offset >= self.before.bytes.len() {
            return self.retained.bytes.len();
        }
        let mut old_line = 0;
        for (index, start) in self.before.hard_line_starts.iter().enumerate() {
            if *start > old_offset {
                break;
            }
            old_line = index;
        }
        let new_line = self.line(old_line);
        if new_line >= self.retained.hard_line_starts.len() {
            return self.retained.bytes.len();
        }
        let start = self.retained.hard_line_starts[new_line];
        let end = self
            .retained
            .hard_line_starts
            .get(new_line + 1)
            .copied()
            .unwrap_or(self.retained.bytes.len());
        if let Some(LineProvenance::Entry { entry_id, .. }) = self.before.line_provenance.get(old_line).copied() {
            for rows in self.entry_rows {
                if rows.entry_id != entry_id {
                    continue;
                }
                let mut old_start = old_line;
                while old_start > 0
                    && self.before.line_provenance[old_start - 1] == self.before.line_provenance[old_line]
                {
                    old_start -= 1;
                }
                if let (Some(old_map), Some(new_map)) =
                    (rows.assistant_before.as_ref(), rows.assistant_retained.as_ref())
                {
                    let source_point = old_map
                        .source_at(old_offset.saturating_sub(self.before.hard_line_starts[old_start]))
                        .saturating_sub(rows.removed_bytes);
                    let new_entry_start = self.line(old_start);
                    return self
                        .retained
                        .bytes
                        .len()
                        .min(self.retained.hard_line_starts[new_entry_start] + new_map.rendered_at(source_point));
                }
                if rows.raw_before.is_none() {
                    continue;
                }
                let point = rows.before[old_line - old_start]
                    .saturating_add(old_offset.saturating_sub(self.before.hard_line_starts[old_line]))
                    .saturating_sub(rows.removed_bytes);
                let mut retained_start = 0;
                for source_byte in rows.retained {
                    if *source_byte > point {
                        break;
                    }
                    retained_start = *source_byte;
                }
                return start + (point - retained_start).min(end - start);
            }
        }
        if old_line < self.before.line_provenance.len()
            && new_line < self.retained.line_provenance.len()
            && self.before.line_provenance[old_line] != self.retained.line_provenance[new_line]
        {
            return start;
        }
        start
            + old_offset
                .saturating_sub(self.before.hard_line_starts[old_line])
                .min(end - start)
    }

    /// Returns the retained source used by this map.
    #[must_use]
    pub fn retained_source(&self) -> &TranscriptPreparationSource {
        self.retained
    }

    /// Returns the committed source being mapped.
    #[must_use]
    pub fn before_source(&self) -> &TranscriptPreparationSource {
        self.before
    }
}

#[cfg(test)]
mod tests;
