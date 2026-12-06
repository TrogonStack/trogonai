//! What `feed` hands back besides the mutated grid.

/// Where the bytes handed to `feed` came from.
///
/// A live terminal is answered with query replies (cursor position, window
/// size); a tmux control-mode pane and a replayed journal are not, because
/// nothing is listening for the answer or it would be answered twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedMode {
    /// A real, currently connected terminal. Queries get answered.
    NativeLive,
    /// A pane multiplexed through tmux control mode. Queries are swallowed.
    TmuxLive,
    /// Output replayed from a journal rather than a live session. Queries are
    /// swallowed: nothing was there to see the answer the first time either.
    JournalReplay,
}

/// One protocol reply a query provoked, in the order it was produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolReply {
    /// The bytes to write back to the process that asked.
    pub bytes: String,
}

/// What one call to `feed` touched.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedStats {
    /// The highest logical row a write landed on.
    pub max_row_touched: u16,
    /// Whether the feed scrolled the grid at all.
    pub scrolled: bool,
    /// How many rows the feed scrolled by, summed across every scroll.
    pub scroll_rows: u16,
}

impl FeedStats {
    pub(super) fn touch_row(&mut self, row: u16) {
        self.max_row_touched = self.max_row_touched.max(row);
    }
}

/// The replies and bookkeeping produced by one `feed_mode` call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedResult {
    /// What the feed touched.
    pub stats: FeedStats,
    /// Replies to write back, in emission order.
    pub replies: Vec<ProtocolReply>,
}

/// Where one feed's observations land while it runs.
pub(super) struct FeedSink<'a> {
    pub(super) stats: &'a mut FeedStats,
    /// Replies, when something is listening. `None` for a tmux pane or a
    /// replayed journal, where an answer would go nowhere or arrive twice.
    pub(super) replies: Option<&'a mut Vec<ProtocolReply>>,
}

impl FeedSink<'_> {
    /// Records that a write landed on this row.
    pub(super) fn mark_touched_row(&mut self, row: u16) {
        self.stats.touch_row(row);
    }

    /// Records that a write landed somewhere in this band of rows.
    ///
    /// Only the bottom is recorded, because the statistic is how far down the
    /// screen the feed reached.
    pub(super) fn mark_touched_rows(&mut self, top: u16, bottom: u16) {
        if top == 0 || bottom == 0 || bottom < top {
            return;
        }
        self.stats.touch_row(bottom);
    }
}

impl<'a> FeedSink<'a> {
    /// The sink one [`FeedResult`] collects into, under the mode the bytes
    /// arrived in.
    pub(super) fn of(result: &'a mut FeedResult, mode: FeedMode) -> Self {
        Self {
            stats: &mut result.stats,
            replies: match mode {
                FeedMode::NativeLive => Some(&mut result.replies),
                FeedMode::TmuxLive | FeedMode::JournalReplay => None,
            },
        }
    }
}
