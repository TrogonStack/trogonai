//! Canonical accounting for terminal scrolling and appended document movement.

use thiserror::Error;

/// A request to clear the terminal after a document append.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameDocumentAppendClear {
    /// Clear every row from the append start through the bottom of the terminal.
    #[default]
    Remainder,
    /// Clear this many rows, including the append start row.
    Rows(u16),
}

/// Bytes that are appended directly to the terminal as part of a frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameDocumentAppend {
    /// Terminal-wire bytes. Every line feed must be preceded by a carriage return.
    pub bytes: Vec<u8>,
    /// One-based terminal row where the append begins.
    pub start_row: u16,
    /// One-based terminal column where the append begins.
    pub start_col: u16,
    /// Whether this continuation starts after an occupied right margin.
    pub start_pending_wrap: bool,
    /// The rows cleared after the append.
    pub clear: FrameDocumentAppendClear,
    /// Whether this append replays a reset terminal.
    pub reset_replay: bool,
}

impl Default for FrameDocumentAppend {
    fn default() -> Self {
        Self {
            bytes: Vec::new(),
            start_row: 1,
            start_col: 1,
            start_pending_wrap: false,
            clear: FrameDocumentAppendClear::Remainder,
            reset_replay: false,
        }
    }
}

impl FrameDocumentAppend {
    /// Returns whether the append contains no terminal bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Validates the target geometry and clamps the one-based start column.
    pub fn validated_start_col(&self, target_cols: u16, target_rows: u16) -> Result<u16, FrameScrollPlanError> {
        if target_cols == 0 || target_rows == 0 || self.start_row == 0 || self.start_row > target_rows {
            return Err(FrameScrollPlanError::InvalidFrameScrollPlan);
        }

        Ok(self.start_col.clamp(1, target_cols))
    }

    /// Validates the clear request and returns its inclusive bottom row.
    pub fn validated_clear_bottom(&self, target_rows: u16) -> Result<Option<u16>, FrameScrollPlanError> {
        if target_rows == 0 || self.start_row == 0 || self.start_row > target_rows {
            return Err(FrameScrollPlanError::InvalidFrameScrollPlan);
        }

        match self.clear {
            FrameDocumentAppendClear::Remainder => Ok(None),
            FrameDocumentAppendClear::Rows(0) => Err(FrameScrollPlanError::InvalidFrameScrollPlan),
            FrameDocumentAppendClear::Rows(rows) => {
                let clamped_rows = rows.min(target_rows - self.start_row + 1);
                Ok(Some(self.start_row + (clamped_rows - 1)))
            }
        }
    }
}

/// The parts of accepted terminal movement that advance the scroll ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcceptedScrollRows {
    /// Accepted rows that release the preserved terminal prefix.
    pub preserved_release_rows: u16,
    /// Accepted rows that advance transcript history.
    pub inline_advance_rows: u32,
}

/// The outcome of reconciling physical terminal movement with a scroll plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameScrollCommit {
    /// Scroll rows emitted by the terminal.
    pub physical_terminal_scroll_rows: u16,
    /// Scroll rows requested by the plan.
    pub planned_terminal_scroll_rows: u16,
    /// Scroll rows expected after adding any non-plan movement.
    pub expected_terminal_scroll_rows: u16,
    /// Planned scroll rows accepted from physical movement.
    pub accepted_terminal_scroll_rows: u16,
    /// Physical rows beyond the expected movement.
    pub unplanned_terminal_scroll_rows: u16,
    /// Ledger rows accepted by this commit.
    pub accepted_rows: AcceptedScrollRows,
}

impl FrameScrollCommit {
    /// Returns whether all expected physical movement occurred without extra rows.
    #[must_use]
    pub fn complete(self) -> bool {
        self.physical_terminal_scroll_rows >= self.expected_terminal_scroll_rows
            && self.unplanned_terminal_scroll_rows == 0
    }

    /// Returns whether this receipt is the canonical receipt for `plan`.
    #[must_use]
    pub fn matches_plan(self, plan: FrameScrollPlan) -> bool {
        self == plan.commit_with_expected_rows(self.physical_terminal_scroll_rows, self.expected_terminal_scroll_rows)
    }
}

/// Planned, materialized, and alignment rows for one terminal movement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalMovementRows {
    /// Scroll rows requested by the plan.
    pub planned_scroll_rows: u16,
    /// Scroll rows produced by the document append.
    pub materialized_scroll_rows: u16,
    /// Additional rows emitted to align physical and planned movement.
    pub alignment_scroll_rows: u16,
    /// Total scroll rows expected from this terminal movement.
    pub expected_scroll_rows: u16,
}

impl TerminalMovementRows {
    /// Returns the total terminal scroll rows emitted by this movement.
    #[must_use]
    pub fn emitted_scroll_rows(self) -> u16 {
        self.materialized_scroll_rows + self.alignment_scroll_rows
    }

    /// Resolves append materialization and terminal alignment rows.
    pub fn resolve(
        planned_scroll_rows: u16,
        materialized_scroll_rows: u16,
        reset_replay: bool,
    ) -> Result<Self, FrameScrollPlanError> {
        if reset_replay {
            return Ok(Self {
                planned_scroll_rows,
                materialized_scroll_rows,
                alignment_scroll_rows: 0,
                expected_scroll_rows: materialized_scroll_rows,
            });
        }
        if materialized_scroll_rows > planned_scroll_rows {
            return Err(FrameScrollPlanError::InvalidFrameScrollPlan);
        }

        Ok(Self {
            planned_scroll_rows,
            materialized_scroll_rows,
            alignment_scroll_rows: planned_scroll_rows - materialized_scroll_rows,
            expected_scroll_rows: planned_scroll_rows,
        })
    }
}

/// A canonical plan for preserving terminal ownership while advancing content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameScrollPlan {
    /// Normalized one-based first row owned before scrolling.
    pub prior_owned_top: u16,
    /// Requested preserved-prefix release after capacity clamping.
    pub requested_release_rows: u16,
    /// Requested transcript-history advancement.
    pub requested_inline_advance_rows: u32,
    /// Preserved-prefix rows included in the current terminal movement.
    pub preserved_release_rows: u16,
    /// Planned terminal movement, capped at the `u16` wire limit.
    pub terminal_scroll_rows: u16,
    /// Transcript-history advancement deferred beyond this movement.
    pub remaining_inline_advance_rows: u32,
    /// One-based first row owned after accepted preserved-prefix movement.
    pub post_scroll_owned_top: u16,
}

impl FrameScrollPlan {
    /// Builds the canonical no-op plan for the current terminal ownership.
    #[must_use]
    pub fn none(terminal_rows: u16, current_owned_top: u16) -> Self {
        merge(terminal_rows, current_owned_top, 0, 0)
    }

    /// Rejects plans that are not the canonical merge result for their inputs.
    pub fn validate(self, terminal_rows: u16) -> Result<(), FrameScrollPlanError> {
        let expected = merge(
            terminal_rows,
            self.prior_owned_top,
            self.requested_release_rows,
            self.requested_inline_advance_rows,
        );
        if self != expected {
            return Err(FrameScrollPlanError::InvalidFrameScrollPlan);
        }
        Ok(())
    }

    /// Returns accepted transcript-history rows for physical terminal movement.
    #[must_use]
    pub fn accepted_inline_rows(self, committed_terminal_scroll_rows: u16) -> u32 {
        self.accepted_rows(committed_terminal_scroll_rows).inline_advance_rows
    }

    /// Splits accepted physical movement between preserved and inline rows.
    #[must_use]
    pub fn accepted_rows(self, committed_terminal_scroll_rows: u16) -> AcceptedScrollRows {
        self.commit(committed_terminal_scroll_rows).accepted_rows
    }

    /// Reconciles physical terminal movement with the planned movement.
    #[must_use]
    pub fn commit(self, committed_terminal_scroll_rows: u16) -> FrameScrollCommit {
        self.commit_with_expected_rows(committed_terminal_scroll_rows, self.terminal_scroll_rows)
    }

    /// Reconciles physical movement with a plan plus expected non-plan movement.
    #[must_use]
    pub fn commit_with_expected_rows(
        self,
        committed_terminal_scroll_rows: u16,
        expected_terminal_scroll_rows: u16,
    ) -> FrameScrollCommit {
        assert!(expected_terminal_scroll_rows >= self.terminal_scroll_rows);
        let accepted_terminal_scroll_rows = committed_terminal_scroll_rows.min(self.terminal_scroll_rows);
        let accepted_rows = split_terminal_scroll_rows(
            self.preserved_release_rows,
            self.requested_inline_advance_rows,
            accepted_terminal_scroll_rows,
        );

        FrameScrollCommit {
            physical_terminal_scroll_rows: committed_terminal_scroll_rows,
            planned_terminal_scroll_rows: self.terminal_scroll_rows,
            expected_terminal_scroll_rows,
            accepted_terminal_scroll_rows,
            unplanned_terminal_scroll_rows: committed_terminal_scroll_rows
                .saturating_sub(expected_terminal_scroll_rows),
            accepted_rows,
        }
    }
}

/// Reports an invalid frame-scroll plan or terminal-movement request.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum FrameScrollPlanError {
    /// The request or plan violates the canonical scroll accounting rules.
    #[error("invalid frame scroll plan")]
    InvalidFrameScrollPlan,
}

/// Merges terminal ownership, prefix release, and transcript advancement.
///
/// Saturating pre-clamp row arithmetic lets a valid maximum inline request
/// produce the wire-limit movement while retaining the remaining debt.
#[must_use]
pub fn merge(
    terminal_rows: u16,
    current_owned_top: u16,
    requested_release_rows: u16,
    inline_advance_rows: u32,
) -> FrameScrollPlan {
    let prior_owned_top = normalize_owned_top(current_owned_top, terminal_rows);
    let preserved_release_capacity = preserved_release_capacity(prior_owned_top);
    let release_floor_rows = requested_release_rows.min(preserved_release_capacity);
    let terminal_scroll_rows = planned_terminal_scroll_rows(terminal_rows, release_floor_rows, inline_advance_rows);
    let row_split = split_terminal_scroll_rows(preserved_release_capacity, inline_advance_rows, terminal_scroll_rows);

    FrameScrollPlan {
        prior_owned_top,
        requested_release_rows: release_floor_rows,
        requested_inline_advance_rows: inline_advance_rows,
        preserved_release_rows: row_split.preserved_release_rows,
        terminal_scroll_rows,
        remaining_inline_advance_rows: inline_advance_rows.saturating_sub(row_split.inline_advance_rows),
        post_scroll_owned_top: prior_owned_top.saturating_sub(row_split.preserved_release_rows),
    }
}

/// Normalizes a one-based owned-top row to the terminal's available rows.
#[must_use]
pub fn normalize_owned_top(owned_top: u16, terminal_rows: u16) -> u16 {
    if terminal_rows == 0 {
        return 0;
    }
    if owned_top == 0 {
        return 1;
    }
    owned_top.min(terminal_rows)
}

fn preserved_release_capacity(prior_owned_top: u16) -> u16 {
    prior_owned_top.saturating_sub(1)
}

fn planned_terminal_scroll_rows(terminal_rows: u16, release_floor_rows: u16, inline_advance_rows: u32) -> u16 {
    if terminal_rows == 0 {
        return 0;
    }
    u32::from(release_floor_rows)
        .saturating_add(inline_advance_rows)
        .min(u32::from(u16::MAX)) as u16
}

fn split_terminal_scroll_rows(
    preserved_release_capacity: u16,
    requested_inline_advance_rows: u32,
    terminal_scroll_rows: u16,
) -> AcceptedScrollRows {
    let preserved_release_rows = preserved_release_capacity.min(terminal_scroll_rows);
    let inline_advance_rows =
        requested_inline_advance_rows.min(u32::from(terminal_scroll_rows.saturating_sub(preserved_release_rows)));

    AcceptedScrollRows {
        preserved_release_rows,
        inline_advance_rows,
    }
}

#[cfg(test)]
mod tests;
