//! Where in the transcript a person is looking, and where they were looking
//! before the view changed under them.
//!
//! Every method takes a state and answers with one, and no method draws
//! anything. What a row contains, how wide it wrapped, and how many rows an
//! entry became are all the caller's answers, handed over as [`ItemRow`]s.

use crate::entry::EntryId;

/// What the person asked the transcript view to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Open the taller view, or close it.
    Toggle,
    /// Step back towards the inline transcript.
    Left,
    /// Step towards the fullest view.
    Right,
}

/// How much of the transcript is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Depth {
    /// The transcript as it scrolls past, with nothing overlaid.
    #[default]
    Inline,
    /// The whole screen.
    Full,
}

impl Depth {
    /// The depth this event asks for.
    #[must_use]
    pub const fn transition(self, event: Event) -> Self {
        match event {
            Event::Toggle => match self {
                Self::Inline => Self::Full,
                Self::Full => Self::Inline,
            },
            Event::Left | Event::Right => {
                if self.active() {
                    Self::Full
                } else {
                    Self::Inline
                }
            }
        }
    }

    /// Whether anything is overlaid on the inline transcript.
    #[must_use]
    pub const fn active(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Which way a scroll went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    /// Back towards the start.
    Up,
    /// On towards the tail.
    Down,
}

/// Where one transcript entry starts, in the rows as they are wrapped now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemRow {
    /// The entry.
    pub entry: EntryId,
    /// Its first row.
    pub row: u32,
}

/// A viewport offset, and the state that remembers having chosen it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetSelection {
    /// What to keep for next time.
    pub state: State,
    /// The row the window starts at.
    pub offset: u32,
}

/// What the transcript view remembers between frames.
///
/// A struct literal in Rust names every field too, so the state is its own snapshot and
/// restoring it is a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// How much of the transcript is on screen.
    pub depth: Depth,
    /// The row the window starts at.
    pub scroll_rows: u32,
    /// Whether the window follows new output.
    pub follow_tail: bool,
    /// The entry the view is anchored to, when something asked to be shown.
    pub anchor_entry: Option<EntryId>,
    /// Whether that anchor has yet to be honoured.
    pub anchor_pending: bool,
    /// The entry that was at the top of the window.
    pub bookmark_entry: Option<EntryId>,
    /// How far into that entry the window had reached.
    pub bookmark_intra_row: u32,
    /// Whether the view still owes the person that position back.
    pub bookmark_pending: bool,
    /// The width the rows handed over were wrapped at.
    pub projection_cols: Option<u16>,
    /// The row count the rows handed over were measured at.
    pub projection_total_rows: Option<u32>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    /// A closed view, following the tail, remembering nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            depth: Depth::Inline,
            scroll_rows: 0,
            follow_tail: true,
            anchor_entry: None,
            anchor_pending: false,
            bookmark_entry: None,
            bookmark_intra_row: 0,
            bookmark_pending: false,
            projection_cols: None,
            projection_total_rows: None,
        }
    }

    /// Answers a depth change, keeping the place the person was reading.
    #[must_use]
    pub fn with_depth(self, requested: Depth) -> Self {
        if self.depth == requested {
            return self;
        }

        match requested {
            Depth::Inline => self.closed(),
            Depth::Full => self.open_full(),
        }
    }

    /// The view closed, forgetting where it was.
    #[must_use]
    pub const fn closed(self) -> Self {
        let mut next = self.reset_viewport().clear_anchor();
        next.depth = Depth::Inline;
        next
    }

    /// Forgets every remembered position.
    #[must_use]
    pub const fn clear_anchor(mut self) -> Self {
        self.anchor_entry = None;
        self.anchor_pending = false;
        self.bookmark_entry = None;
        self.bookmark_intra_row = 0;
        self.bookmark_pending = false;
        self.projection_cols = None;
        self.projection_total_rows = None;
        self
    }

    /// Asks for an entry to be brought into view.
    #[must_use]
    pub const fn capture_anchor(mut self, entry: Option<EntryId>) -> Self {
        self.anchor_entry = entry;
        self.anchor_pending = entry.is_some();
        self
    }

    /// Points an existing anchor at another entry, without asking again.
    #[must_use]
    pub const fn retarget_anchor(mut self, entry: EntryId) -> Self {
        self.anchor_entry = Some(entry);
        self
    }

    /// Says what width the next batch of rows was wrapped at.
    ///
    /// A different width means every row moved, so the remembered position is
    /// queued to be restored.
    #[must_use]
    pub const fn prepare_projection(mut self, cols: u16) -> Self {
        if let Some(previous_cols) = self.projection_cols
            && previous_cols != cols
        {
            self = self.queue_bookmark();
        }
        self.projection_cols = Some(cols);
        self
    }

    /// Says how many rows the next batch of items was measured at.
    ///
    /// A different count means every entry moved, so the remembered position is
    /// queued to be restored.
    #[must_use]
    pub const fn prepare_measurement(mut self, total_rows: u32) -> Self {
        if let Some(previous_rows) = self.projection_total_rows
            && previous_rows != total_rows
        {
            self = self.queue_bookmark();
        }
        self.projection_total_rows = Some(total_rows);
        self
    }

    /// Moves the window, which is the person saying they will follow the tail
    /// themselves.
    #[must_use]
    pub const fn scroll(mut self, direction: ScrollDirection, rows: u32) -> Self {
        self.follow_tail = false;
        self.bookmark_pending = false;
        self.scroll_rows = match direction {
            ScrollDirection::Up => self.scroll_rows.saturating_sub(rows),
            ScrollDirection::Down => self.scroll_rows.saturating_add(rows),
        };
        self
    }

    /// Picks the row this frame's window starts at.
    ///
    /// A queued position outranks an anchor, which outranks following the tail.
    /// Whatever is chosen, the entry at the top is remembered before the answer
    /// goes back, so the next rewrap has something to aim at.
    #[must_use]
    pub fn select_visual_offset(self, total_rows: u32, visible_rows: u16, item_rows: &[ItemRow]) -> OffsetSelection {
        let mut next = self;
        let max_offset = total_rows.saturating_sub(u32::from(visible_rows));
        let anchor_rows = resolve_bookmark_row(item_rows, next.anchor_entry);
        let offset = if next.bookmark_pending {
            next.bookmark_pending = false;
            next.follow_tail = false;
            match resolve_bookmark_row(item_rows, next.bookmark_entry) {
                Some(item_row) => {
                    let item_end = next_bookmark_item_row(item_rows, item_row).unwrap_or(total_rows);
                    let max_intra_row = item_end.saturating_sub(item_row).saturating_sub(1);
                    item_row
                        .saturating_add(next.bookmark_intra_row.min(max_intra_row))
                        .min(max_offset)
                }
                None => next.scroll_rows.min(max_offset),
            }
        } else if let Some(rows) = anchor_rows.filter(|_| next.anchor_pending) {
            next.anchor_pending = false;
            next.follow_tail = false;
            rows.min(max_offset)
        } else if next.follow_tail {
            max_offset
        } else {
            next.scroll_rows.min(max_offset)
        };

        next.scroll_rows = offset;
        next.follow_tail = offset == max_offset;
        next = next.refresh_bookmark(item_rows, offset);
        OffsetSelection { state: next, offset }
    }

    const fn open_full(self) -> Self {
        let mut next = if self.bookmark_pending {
            self
        } else {
            self.reset_viewport()
        };
        next.depth = Depth::Full;
        // The identity stays available for retargeting, but a normal open starts
        // at the tail instead of consuming the old anchor.
        next.anchor_pending = false;
        next
    }

    const fn reset_viewport(mut self) -> Self {
        self.scroll_rows = 0;
        self.follow_tail = true;
        self
    }

    const fn queue_bookmark(mut self) -> Self {
        self.bookmark_pending = !self.follow_tail && self.bookmark_entry.is_some();
        self
    }

    fn refresh_bookmark(mut self, item_rows: &[ItemRow], offset: u32) -> Self {
        let mut selected = None;
        for item in item_rows {
            if item.row > offset {
                break;
            }
            selected = Some(*item);
        }
        let Some(item) = selected.or_else(|| item_rows.first().copied()) else {
            return self;
        };
        self.bookmark_entry = Some(item.entry);
        self.bookmark_intra_row = offset.saturating_sub(item.row);
        self
    }
}

fn resolve_bookmark_row(item_rows: &[ItemRow], entry: Option<EntryId>) -> Option<u32> {
    let target = entry?;
    let mut preceding: Option<ItemRow> = None;
    let mut following: Option<ItemRow> = None;
    for item in item_rows {
        if item.entry == target {
            return Some(item.row);
        }
        if item.entry < target {
            if preceding.is_none_or(|held| item.entry > held.entry) {
                preceding = Some(*item);
            }
        } else if following.is_none_or(|held| item.entry < held.entry) {
            following = Some(*item);
        }
    }
    preceding.or(following).map(|item| item.row)
}

fn next_bookmark_item_row(item_rows: &[ItemRow], current_row: u32) -> Option<u32> {
    item_rows
        .iter()
        .find(|item| item.row > current_row)
        .map(|item| item.row)
}

#[cfg(test)]
mod tests;
