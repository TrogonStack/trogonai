//! Full-transcript paging request and source-range selection.
//!
//! Shared by `full_transcript_worker` and `transcript_runtime` page-load orchestration.

mod constants;
pub use constants::MAX_SOURCE_ENTRIES;

/// Which transcript entry anchors a full-transcript page request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// Anchor at the newest entries.
    Tail,
    /// Anchor at a specific entry index.
    EntryIndex(usize),
}

/// Surface identity for a full-transcript page load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// Monotonic content revision for cache invalidation.
    pub content_revision: u64,
    /// Terminal width in columns.
    pub cols: u16,
    /// Which entry range to center on.
    pub anchor: Anchor,
}

/// Half-open entry index range `[start, end)` into the transcript source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRange {
    /// First included entry index.
    pub start: usize,
    /// One past the last included entry index.
    pub end: usize,
}

impl SourceRange {
    /// Number of entries in the range.
    #[must_use]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    /// Whether the range contains no entries.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }
}

/// Selects the bounded source entry range for a full-transcript page request.
#[must_use]
pub fn source_range(request: Request, total_entries: usize) -> SourceRange {
    if total_entries <= MAX_SOURCE_ENTRIES {
        return SourceRange {
            start: 0,
            end: total_entries,
        };
    }

    let latest_start = total_entries - MAX_SOURCE_ENTRIES;
    let start = match request.anchor {
        Anchor::Tail => latest_start,
        Anchor::EntryIndex(requested_index) => {
            let anchor_index = requested_index.min(total_entries - 1);
            anchor_index.saturating_sub(MAX_SOURCE_ENTRIES / 2).min(latest_start)
        }
    };
    SourceRange {
        start,
        end: start + MAX_SOURCE_ENTRIES,
    }
}

/// Whether two requests describe the same page load, including revision.
#[must_use]
pub fn same_request(lhs: Request, rhs: Request) -> bool {
    lhs.content_revision == rhs.content_revision && lhs.cols == rhs.cols && lhs.anchor == rhs.anchor
}

/// Whether two requests describe the same surface geometry, ignoring revision.
#[must_use]
pub fn same_surface(lhs: Request, rhs: Request) -> bool {
    lhs.cols == rhs.cols && lhs.anchor == rhs.anchor
}

/// Previous anchor before `range`, if any.
#[must_use]
pub fn previous_anchor(range: SourceRange) -> Option<Anchor> {
    if range.start == 0 {
        None
    } else {
        Some(Anchor::EntryIndex(range.start - 1))
    }
}

/// Next anchor after `range`, if any.
#[must_use]
pub fn next_anchor(range: SourceRange, total_entries: usize) -> Option<Anchor> {
    if range.end >= total_entries {
        None
    } else {
        Some(Anchor::EntryIndex(range.end))
    }
}

#[cfg(test)]
mod tests;
