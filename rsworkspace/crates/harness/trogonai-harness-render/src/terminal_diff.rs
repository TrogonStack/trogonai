//! Transactional terminal-frame composition and shadow reconciliation.

use std::fmt::Write as _;

use thiserror::Error;
use trogonai_harness_terminal::RenderCursor;
use trogonai_harness_terminal::engine::snapshot::InvalidRenderCellError;
use trogonai_harness_terminal::engine::{FeedError, Grid, InvalidGridSize};
use trogonai_harness_types::Metrics;

use crate::frame_cell_match::grid_cells_equal;
use crate::frame_scroll_plan::{
    FrameDocumentAppend, FrameDocumentAppendClear, FrameScrollCommit, FrameScrollPlan, FrameScrollPlanError,
    TerminalMovementRows,
};
use crate::frame_surface::{FrameSurface, FrameSurfaceError};
use crate::paint_plan::{
    FrameCursorTarget, FrameInvalidationReason, FrameInvalidationSet, FrameRepaintWindow, PaintPlan, PaintPlanError,
    painted_content_band,
};
#[cfg(test)]
use crate::terminal::ALTERNATE_SCREEN_LEAVE_SEQUENCE;
use crate::terminal::{
    INTERACTIVE_MODE_ENABLE_SEQUENCE, alternate_screen_frame_restore_sequence, move_cursor_sequence,
};

/// Whether the authoritative terminal shadow accepted a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShadowCommitState {
    /// The complete frame was written and reconciled.
    Committed,
    /// The sink accepted only a prefix of the frame.
    TerminalPartialWrite,
    /// The sink accepted the frame but the shadow could not reproduce it.
    ShadowFeedFailed,
}

impl ShadowCommitState {
    /// Returns whether the frame and shadow were committed.
    #[must_use]
    pub const fn is_committed(self) -> bool {
        matches!(self, Self::Committed)
    }
}

#[cfg(test)]
mod additional_tests;

/// How much of one frame write a terminal sink accepted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FrameSinkWriteResult {
    /// Every byte was accepted.
    Complete,
    /// Only a prefix was accepted.
    Partial {
        /// Number of bytes accepted from the supplied frame.
        accepted_bytes: usize,
        /// Sink-specific failure text.
        error: String,
    },
}

/// A destination capable of accepting a complete terminal frame.
pub trait FrameSink {
    /// Writes one frame atomically when the destination permits it.
    fn write_frame(&mut self, metrics: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult;
}

impl<F> FrameSink for F
where
    F: FnMut(&mut Metrics, &[u8]) -> FrameSinkWriteResult,
{
    fn write_frame(&mut self, metrics: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult {
        self(metrics, bytes)
    }
}

/// A terminal mode transition prepended to frame movement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameTerminalTransition {
    /// No transition.
    #[default]
    None,
    /// Leave the alternate screen before repainting the normal screen.
    RestoreNormalScreen {
        /// Whether mouse tracking also needs to be disabled.
        mouse_tracking_active: bool,
    },
}

impl FrameTerminalTransition {
    fn sequence(self) -> &'static [u8] {
        match self {
            Self::None => b"",
            Self::RestoreNormalScreen { mouse_tracking_active } => {
                alternate_screen_frame_restore_sequence(mouse_tracking_active).as_bytes()
            }
        }
    }
}

/// How a frame clears the terminal before movement bytes are emitted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameReset {
    /// No terminal reset is emitted in movement bytes.
    #[default]
    None,
    /// Clear the screen and home the cursor.
    Clear,
    /// Reset the terminal with RIS before clearing.
    Ris,
}

impl FrameReset {
    /// Derives the reset mode from the frame plan and history policy.
    #[must_use]
    pub const fn from_plan(reset_terminal: bool, history_reset_uses_ris: bool) -> Self {
        if !reset_terminal {
            Self::None
        } else if history_reset_uses_ris {
            Self::Ris
        } else {
            Self::Clear
        }
    }
}

/// All state required to commit one prepared frame.
pub struct FrameCommitInput<'a> {
    /// Authoritative terminal shadow, replaced only after reconciliation.
    pub previous: &'a mut Grid,
    /// Fully painted target frame.
    pub surface: &'a FrameSurface,
    /// Rows to compare and repaint.
    pub repaint_window: FrameRepaintWindow,
    /// Whether to bracket output in a synchronized-update block.
    pub synchronized_update: bool,
    /// Whether a history reset uses RIS before restoring interactive modes.
    pub history_reset_uses_ris: bool,
    /// Canonical terminal-scroll plan.
    pub scroll_plan: FrameScrollPlan,
    /// Direct document bytes included before the diff.
    pub document_append: &'a FrameDocumentAppend,
    /// Terminal mode transition included before movement.
    pub terminal_transition: FrameTerminalTransition,
    /// Previously prepared movement, when the caller already needs its shadow.
    pub prepared_movement: Option<&'a PreparedTerminalMovement>,
    /// Terminal destination.
    pub sink: &'a mut dyn FrameSink,
    /// Rendering metrics updated by the destination.
    pub metrics: &'a mut Metrics,
}

/// One byte range within prepared terminal movement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TerminalMovementSegment {
    /// Inclusive byte offset.
    pub start: usize,
    /// Exclusive byte offset.
    pub end: usize,
    /// Scroll rows produced by feeding this segment.
    pub scroll_rows: u16,
}

impl TerminalMovementSegment {
    /// Returns whether this segment carries bytes.
    #[must_use]
    pub const fn has_bytes(self) -> bool {
        self.end > self.start
    }

    fn absolute(self, base: usize) -> Self {
        Self {
            start: base + self.start,
            end: base + self.end,
            scroll_rows: self.scroll_rows,
        }
    }
}

/// Byte ranges for each kind of prepared terminal movement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TerminalMovementSegments {
    /// Alternate-to-normal screen transition.
    pub terminal_transition: TerminalMovementSegment,
    /// Direct document append.
    pub document_append: TerminalMovementSegment,
    /// Newlines emitted solely to align planned movement.
    pub alignment_scroll: TerminalMovementSegment,
}

/// Scroll rows attributed to each section of accepted frame bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameScrollAttribution {
    /// Rows produced before movement begins.
    pub control_prefix_scroll_rows: u16,
    /// Rows produced by document bytes.
    pub document_append_scroll_rows: u16,
    /// Rows produced by alignment newlines.
    pub alignment_scroll_rows: u16,
    /// Rows produced by other movement bytes.
    pub movement_gap_scroll_rows: u16,
    /// Rows unexpectedly produced by repaint bytes.
    pub paint_tail_scroll_rows: u16,
}

impl FrameScrollAttribution {
    /// Rows produced by intentional movement.
    #[must_use]
    pub const fn movement_scroll_rows(self) -> u16 {
        self.document_append_scroll_rows
            .saturating_add(self.alignment_scroll_rows)
    }

    /// Rows produced outside intentional movement.
    #[must_use]
    pub const fn neutral_scroll_rows(self) -> u16 {
        self.control_prefix_scroll_rows
            .saturating_add(self.movement_gap_scroll_rows)
            .saturating_add(self.paint_tail_scroll_rows)
    }

    /// All rows produced by accepted bytes.
    #[must_use]
    pub const fn total_scroll_rows(self) -> u16 {
        self.movement_scroll_rows().saturating_add(self.neutral_scroll_rows())
    }
}

/// Terminal movement bytes and the shadow they produce.
#[derive(Clone, Debug)]
pub struct PreparedTerminalMovement {
    /// Complete movement byte stream.
    pub bytes: Vec<u8>,
    /// Authoritative shadow after feeding `bytes`.
    pub post_movement: Grid,
    /// Start of the document append within `bytes`.
    pub document_append_start: usize,
    /// End of the document append within `bytes`.
    pub document_append_end: usize,
    /// Classified movement ranges.
    pub segments: TerminalMovementSegments,
    /// Planned and observed movement rows.
    pub scroll_rows: TerminalMovementRows,
    /// Transition represented by the bytes.
    pub terminal_transition: FrameTerminalTransition,
    /// Reset bytes emitted before the synchronized prefix.
    pub reset: FrameReset,
    /// End of the unsynchronized reset prefix within `bytes`.
    pub sync_prefix_offset: usize,
    /// Whether movement starts from a blank reset screen.
    pub reset_replay: bool,
    /// Source terminal rows.
    pub source_rows: u16,
    /// Source terminal columns.
    pub source_cols: u16,
    /// Target terminal rows.
    pub target_rows: u16,
    /// Target terminal columns.
    pub target_cols: u16,
}

impl PreparedTerminalMovement {
    /// Returns whether this movement includes a document append.
    #[must_use]
    pub const fn has_document_append(&self) -> bool {
        self.segments.document_append.has_bytes()
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_for_commit(
        &self,
        source: &Grid,
        target_cols: u16,
        target_rows: u16,
        planned_scroll_rows: u16,
        non_deferable_scroll_rows: u16,
        terminal_transition: FrameTerminalTransition,
        reset: FrameReset,
        reset_replay: bool,
    ) -> Result<(), TerminalDiffError> {
        let expected = resolve_terminal_movement_rows(
            planned_scroll_rows,
            self.scroll_rows.materialized_scroll_rows,
            non_deferable_scroll_rows,
            reset_replay,
            source.cols(),
            source.rows(),
            target_cols,
            target_rows,
        )?;
        if self.source_rows != source.rows()
            || self.source_cols != source.cols()
            || self.target_rows != target_rows
            || self.target_cols != target_cols
            || self.scroll_rows != expected
            || self.terminal_transition != terminal_transition
            || self.reset != reset
            || (self.reset == FrameReset::Ris) != (self.sync_prefix_offset > 0)
            || self.sync_prefix_offset > self.bytes.len()
            || (self.has_document_append() && self.sync_prefix_offset > self.document_append_start)
            || self.reset_replay != reset_replay
            || self.segments.terminal_transition.scroll_rows != 0
            || self.segments.document_append.scroll_rows != self.scroll_rows.materialized_scroll_rows
            || self.segments.alignment_scroll.scroll_rows != self.scroll_rows.alignment_scroll_rows
        {
            return Err(TerminalDiffError::InvalidFrameScrollPlan);
        }
        Ok(())
    }

    fn validate_complete_write(
        &self,
        accepted_bytes: usize,
        frame_bytes: usize,
        attribution: FrameScrollAttribution,
    ) -> Result<(), TerminalDiffError> {
        if accepted_bytes != frame_bytes {
            return Ok(());
        }
        if attribution.neutral_scroll_rows() != 0
            || attribution.document_append_scroll_rows != self.scroll_rows.materialized_scroll_rows
            || attribution.alignment_scroll_rows != self.scroll_rows.alignment_scroll_rows
            || attribution.total_scroll_rows() != self.scroll_rows.emitted_scroll_rows()
        {
            return Err(TerminalDiffError::InvalidFrameScrollPlan);
        }
        Ok(())
    }

    fn document_append_wire_range(&self, prefix_len: usize) -> DocumentAppendWireRange {
        if self.has_document_append() {
            DocumentAppendWireRange {
                start: prefix_len + self.document_append_start,
                end: prefix_len + self.document_append_end,
            }
        } else {
            DocumentAppendWireRange::default()
        }
    }
}

/// Receipt for one attempted terminal frame commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameCommitResult {
    /// Bytes accepted, including successful recovery bytes.
    pub bytes_written: usize,
    /// Target cells differing in the repaint window.
    pub changed_cells: usize,
    /// Whether repainting first clears each affected row.
    pub full_repaint: bool,
    /// Physical terminal rows committed.
    pub terminal_scroll_rows_committed: u16,
    /// Canonical scroll receipt.
    pub scroll_commit_receipt: Option<FrameScrollCommit>,
    /// Attribution of accepted scrolling.
    pub scroll_attribution: FrameScrollAttribution,
    /// Whether the complete document append was accepted.
    pub document_append_committed: bool,
    /// Committed cursor row, or zero for an uncommitted frame.
    pub committed_cursor_row: u16,
    /// Committed cursor column, or zero for an uncommitted frame.
    pub committed_cursor_col: u16,
    /// Committed cursor visibility.
    pub committed_cursor_visible: bool,
    /// Shadow commit outcome.
    pub shadow_state: ShadowCommitState,
    /// Invalidation to apply on retry.
    pub next_invalidation: FrameInvalidationSet,
}

impl FrameCommitResult {
    /// Returns the shadow outcome.
    #[must_use]
    pub const fn state(self) -> ShadowCommitState {
        self.shadow_state
    }

    /// Returns whether the frame committed.
    #[must_use]
    pub const fn is_committed(self) -> bool {
        self.state().is_committed()
    }

    /// Returns physical scroll rows applied.
    #[must_use]
    pub const fn terminal_scroll_rows_applied(self) -> u16 {
        self.terminal_scroll_rows_committed
    }

    /// Returns whether document append bytes committed.
    #[must_use]
    pub const fn document_append_applied(self) -> bool {
        self.document_append_committed
    }

    /// Returns the committed cursor, if the frame committed.
    #[must_use]
    pub const fn committed_cursor(self) -> Option<FrameCursorTarget> {
        if self.is_committed() {
            Some(FrameCursorTarget {
                row: self.committed_cursor_row,
                col: self.committed_cursor_col,
                visible: self.committed_cursor_visible,
            })
        } else {
            None
        }
    }

    /// Returns the single retry invalidation for an uncommitted frame.
    #[must_use]
    pub fn retry_invalidation(self) -> Option<crate::paint_plan::FrameInvalidationRange> {
        if self.is_committed() {
            return None;
        }
        debug_assert!(self.next_invalidation.len <= 1);
        self.next_invalidation.ranges().first().copied()
    }

    /// Returns the canonical scroll receipt.
    #[must_use]
    pub fn scroll_commit(self, scroll_plan: FrameScrollPlan) -> FrameScrollCommit {
        if let Some(receipt) = self.scroll_commit_receipt {
            debug_assert!(receipt.matches_plan(scroll_plan));
            receipt
        } else {
            scroll_plan.commit(self.terminal_scroll_rows_committed)
        }
    }
}

/// A terminal-diff composition or reconciliation failure.
#[derive(Debug, Error)]
pub enum TerminalDiffError {
    /// The paint plan is invalid.
    #[error(transparent)]
    PaintPlan(#[from] PaintPlanError),
    /// The frame surface is invalid.
    #[error(transparent)]
    FrameSurface(#[from] FrameSurfaceError),
    /// The scroll plan or prepared movement is inconsistent.
    #[error("invalid frame scroll plan")]
    InvalidFrameScrollPlan,
    /// The terminal grid could not be allocated or resized.
    #[error("invalid terminal grid size")]
    InvalidGridSize,
    /// The terminal emulator rejected frame bytes.
    #[error("terminal shadow feed failed")]
    ShadowFeedFailed,
    /// A partial write interrupted the direct document append.
    #[error("document append was interrupted")]
    DocumentAppendInterrupted,
    /// Recovery bytes were not completely accepted.
    #[error("terminal synchronization recovery failed")]
    TerminalSyncRecoveryFailed,
    /// A sink claimed to accept more bytes than supplied.
    #[error("invalid frame sink progress")]
    InvalidFrameSinkProgress,
}

impl From<FrameScrollPlanError> for TerminalDiffError {
    fn from(_: FrameScrollPlanError) -> Self {
        Self::InvalidFrameScrollPlan
    }
}

impl From<InvalidGridSize> for TerminalDiffError {
    fn from(_: InvalidGridSize) -> Self {
        Self::InvalidGridSize
    }
}

impl From<FeedError> for TerminalDiffError {
    fn from(_: FeedError) -> Self {
        Self::ShadowFeedFailed
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct DocumentAppendWireRange {
    start: usize,
    end: usize,
}

impl DocumentAppendWireRange {
    const fn is_empty(self) -> bool {
        self.end == 0
    }

    const fn committed(self, accepted_bytes: usize) -> bool {
        !self.is_empty() && accepted_bytes >= self.end
    }

    const fn interrupted(self, accepted_bytes: usize) -> bool {
        !self.is_empty() && accepted_bytes > self.start && !self.committed(accepted_bytes)
    }
}

#[derive(Clone, Copy, Debug)]
struct AcceptedFrameWrite {
    accepted_bytes: usize,
    applied_scroll_rows: u16,
    scroll_attribution: FrameScrollAttribution,
    document_append_committed: bool,
    document_append_interrupted: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameMovementSegments {
    movement_start: usize,
    movement_end: usize,
    document_append: TerminalMovementSegment,
    alignment_scroll: TerminalMovementSegment,
}

impl FrameMovementSegments {
    fn from_prepared_movement(prefix_len: usize, movement: &PreparedTerminalMovement) -> Self {
        Self {
            movement_start: prefix_len,
            movement_end: prefix_len + movement.bytes.len(),
            document_append: movement.segments.document_append.absolute(prefix_len),
            alignment_scroll: movement.segments.alignment_scroll.absolute(prefix_len),
        }
    }
}

#[derive(Clone, Copy)]
enum ScrollAttributionBucket {
    ControlPrefix,
    DocumentAppend,
    AlignmentScroll,
    MovementGap,
    PaintTail,
}

/// Composes, writes, and reconciles one terminal frame.
pub fn flush_frame(input: FrameCommitInput<'_>) -> Result<FrameCommitResult, TerminalDiffError> {
    input.surface.plan.validate()?;
    input.surface.validate()?;
    let target = input.surface.copy_to_target_grid()?;
    let target_cursor = target_cursor(&target)?;
    input.scroll_plan.validate(target.rows())?;
    input.repaint_window.validate(input.surface.plan)?;
    if input.document_append.reset_replay && !input.surface.plan.reset_terminal {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    let reset = FrameReset::from_plan(input.surface.plan.reset_terminal, input.history_reset_uses_ris);

    let local_movement;
    let movement = if let Some(prepared) = input.prepared_movement {
        prepared
    } else {
        local_movement = prepare_terminal_movement_for_frame(
            input.previous,
            input.document_append,
            input.scroll_plan.terminal_scroll_rows,
            input.scroll_plan.preserved_release_rows,
            target.cols(),
            target.rows(),
            0,
            input.terminal_transition,
            reset,
        )?;
        &local_movement
    };
    movement.validate_for_commit(
        input.previous,
        target.cols(),
        target.rows(),
        input.scroll_plan.terminal_scroll_rows,
        input.scroll_plan.preserved_release_rows,
        input.terminal_transition,
        reset,
        input.document_append.reset_replay,
    )?;

    let previous_for_diff = &movement.post_movement;
    let changed_cells = count_changed_cells(previous_for_diff, &target, &input.repaint_window);
    let dimensions_changed = input.previous.rows() != target.rows() || input.previous.cols() != target.cols();
    let full_repaint = input.surface.plan.reset_terminal
        || dimensions_changed
        || input.scroll_plan.terminal_scroll_rows > 0
        || invalidation_requires_full_repaint(input.surface.plan.invalidation);
    if movement.bytes.is_empty()
        && input.scroll_plan.terminal_scroll_rows == 0
        && !full_repaint
        && changed_cells == 0
        && cursor_matches(previous_for_diff, &target)
    {
        return Ok(committed_result(
            0,
            0,
            false,
            input.scroll_plan.commit(0),
            FrameScrollAttribution::default(),
            false,
            target_cursor,
        ));
    }

    let (wire_frame, prefix_len) = compose_wire_frame(&input, previous_for_diff, &target, full_repaint, movement)?;
    let document_append_range = movement.document_append_wire_range(prefix_len);
    let movement_segments = FrameMovementSegments::from_prepared_movement(prefix_len, movement);
    let complete_attribution = validate_frame_scroll_attribution(
        input.previous,
        target.cols(),
        target.rows(),
        &wire_frame,
        movement_segments,
        movement.scroll_rows,
    )?;
    let sink_result = input.sink.write_frame(input.metrics, &wire_frame);
    let accepted = accepted_frame_write(
        input.previous,
        target.cols(),
        target.rows(),
        &wire_frame,
        &sink_result,
        document_append_range,
        movement_segments,
        Some(complete_attribution),
    )?;
    movement.validate_complete_write(accepted.accepted_bytes, wire_frame.len(), accepted.scroll_attribution)?;
    let scroll_commit = input
        .scroll_plan
        .commit_with_expected_rows(accepted.applied_scroll_rows, movement.scroll_rows.expected_scroll_rows);

    if matches!(sink_result, FrameSinkWriteResult::Partial { .. }) {
        return recover_partial_frame(input, changed_cells, full_repaint, accepted, scroll_commit);
    }

    let mut fed_shadow = clone_authoritative_shadow(input.previous, target.cols(), target.rows())?;
    if fed_shadow.feed(&wire_frame).is_err()
        || !authoritative_shadow_has_steady_state(&fed_shadow, autowrap(previous_for_diff), cursor_visible(&target))
        || !target_matches(&fed_shadow, &target, &input.repaint_window)
    {
        repair_accepted_scroll(
            input.previous,
            target.cols(),
            target.rows(),
            scroll_commit.physical_terminal_scroll_rows,
        )?;
        return Ok(retry_result(
            ShadowCommitState::ShadowFeedFailed,
            input.surface.plan,
            scroll_commit,
            &input.repaint_window,
            FrameInvalidationReason::ShadowFeedFailure,
            changed_cells,
            full_repaint,
            accepted.accepted_bytes,
            accepted.scroll_attribution,
            accepted.document_append_committed,
        ));
    }
    *input.previous = fed_shadow;
    Ok(committed_result(
        accepted.accepted_bytes,
        changed_cells,
        full_repaint,
        scroll_commit,
        accepted.scroll_attribution,
        accepted.document_append_committed,
        target_cursor,
    ))
}

fn committed_result(
    bytes_written: usize,
    changed_cells: usize,
    full_repaint: bool,
    scroll_commit: FrameScrollCommit,
    scroll_attribution: FrameScrollAttribution,
    document_append_committed: bool,
    cursor: RenderCursor,
) -> FrameCommitResult {
    FrameCommitResult {
        bytes_written,
        changed_cells,
        full_repaint,
        terminal_scroll_rows_committed: scroll_commit.physical_terminal_scroll_rows,
        scroll_commit_receipt: Some(scroll_commit),
        scroll_attribution,
        document_append_committed,
        committed_cursor_row: cursor.row + 1,
        committed_cursor_col: cursor.column + 1,
        committed_cursor_visible: cursor.visible,
        shadow_state: ShadowCommitState::Committed,
        next_invalidation: FrameInvalidationSet::empty(),
    }
}

fn compose_wire_frame(
    input: &FrameCommitInput<'_>,
    previous: &Grid,
    target: &Grid,
    full_repaint: bool,
    movement: &PreparedTerminalMovement,
) -> Result<(Vec<u8>, usize), TerminalDiffError> {
    let mut out = Vec::new();
    out.extend_from_slice(&movement.bytes[..movement.sync_prefix_offset]);
    let prefix_start = out.len();
    if input.synchronized_update {
        out.extend_from_slice(b"\x1b[?2026h");
    }
    out.extend_from_slice(b"\x1b[?25l");
    let prefix_len = out.len() - prefix_start;
    out.extend_from_slice(&movement.bytes[movement.sync_prefix_offset..]);
    if !input.repaint_window.is_empty() {
        if full_repaint {
            let mut baseline = clone_authoritative_shadow(previous, target.cols(), target.rows())?;
            for range in input.repaint_window.ranges() {
                let mut clears = String::new();
                write_band_clears(&mut clears, range.top, range.bottom);
                baseline.feed(clears.as_bytes())?;
                out.extend_from_slice(clears.as_bytes());
                let mut diff = String::new();
                baseline.diff_band(target, range.top, range.bottom, &mut diff);
                out.extend_from_slice(diff.as_bytes());
            }
        } else {
            for range in input.repaint_window.ranges() {
                let mut diff = String::new();
                previous.diff_band(target, range.top, range.bottom, &mut diff);
                out.extend_from_slice(diff.as_bytes());
            }
        }
    }
    out.extend_from_slice(move_cursor_sequence(target.cursor_row(), cursor_col(target)).as_bytes());
    if input.synchronized_update {
        out.extend_from_slice(b"\x1b[?2026l");
    }
    if cursor_visible(target) {
        out.extend_from_slice(b"\x1b[?25h");
    }
    Ok((out, prefix_len))
}

fn recover_partial_frame(
    input: FrameCommitInput<'_>,
    changed_cells: usize,
    full_repaint: bool,
    accepted: AcceptedFrameWrite,
    scroll_commit: FrameScrollCommit,
) -> Result<FrameCommitResult, TerminalDiffError> {
    let cleanup = recovery_bytes(input.synchronized_update, autowrap(input.previous));
    let cleanup_result = input.sink.write_frame(input.metrics, cleanup);
    let cleanup_accepted = accepted_bytes_for_sink_result(cleanup, &cleanup_result)?;
    if cleanup_accepted != cleanup.len() {
        return Err(TerminalDiffError::TerminalSyncRecoveryFailed);
    }
    repair_accepted_scroll(
        input.previous,
        input.surface.plan.layout.cols(),
        input.surface.plan.layout.rows(),
        scroll_commit.physical_terminal_scroll_rows,
    )?;
    if accepted.document_append_interrupted {
        return Err(TerminalDiffError::DocumentAppendInterrupted);
    }
    Ok(retry_result(
        ShadowCommitState::TerminalPartialWrite,
        input.surface.plan,
        scroll_commit,
        &input.repaint_window,
        FrameInvalidationReason::PartialWrite,
        changed_cells,
        full_repaint,
        accepted.accepted_bytes + cleanup.len(),
        accepted.scroll_attribution,
        accepted.document_append_committed,
    ))
}

#[allow(clippy::too_many_arguments)]
fn retry_result(
    state: ShadowCommitState,
    plan: PaintPlan,
    scroll_commit: FrameScrollCommit,
    repaint_window: &FrameRepaintWindow,
    reason: FrameInvalidationReason,
    changed_cells: usize,
    full_repaint: bool,
    bytes_written: usize,
    scroll_attribution: FrameScrollAttribution,
    document_append_committed: bool,
) -> FrameCommitResult {
    debug_assert!(!state.is_committed());
    let mut next_invalidation = repaint_window.retry_invalidations(reason);
    if next_invalidation.is_empty() {
        let band = painted_content_band(plan);
        debug_assert!(!band.is_empty());
        next_invalidation.replace_with(crate::paint_plan::FrameInvalidationRange {
            reason,
            top: band.top,
            bottom: band.bottom,
        });
    }
    FrameCommitResult {
        bytes_written,
        changed_cells,
        full_repaint,
        terminal_scroll_rows_committed: scroll_commit.physical_terminal_scroll_rows,
        scroll_commit_receipt: Some(scroll_commit),
        scroll_attribution,
        document_append_committed,
        committed_cursor_row: 0,
        committed_cursor_col: 0,
        committed_cursor_visible: true,
        shadow_state: state,
        next_invalidation,
    }
}

fn recovery_bytes(synchronized_update: bool, expected_autowrap: bool) -> &'static [u8] {
    match (synchronized_update, expected_autowrap) {
        (true, true) => b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?2026l\x1b[?25h",
        (true, false) => b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?2026l\x1b[?7l\x1b[?25h",
        (false, true) => b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?25h",
        (false, false) => b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?7l\x1b[?25h",
    }
}

fn accepted_bytes_for_sink_result(bytes: &[u8], result: &FrameSinkWriteResult) -> Result<usize, TerminalDiffError> {
    match result {
        FrameSinkWriteResult::Complete => Ok(bytes.len()),
        FrameSinkWriteResult::Partial { accepted_bytes, .. } if *accepted_bytes <= bytes.len() => Ok(*accepted_bytes),
        FrameSinkWriteResult::Partial { .. } => Err(TerminalDiffError::InvalidFrameSinkProgress),
    }
}

#[allow(clippy::too_many_arguments)]
fn accepted_frame_write(
    authoritative: &Grid,
    target_cols: u16,
    target_rows: u16,
    wire_frame: &[u8],
    sink_result: &FrameSinkWriteResult,
    document_append_range: DocumentAppendWireRange,
    movement_segments: FrameMovementSegments,
    complete_attribution: Option<FrameScrollAttribution>,
) -> Result<AcceptedFrameWrite, TerminalDiffError> {
    let accepted_bytes = accepted_bytes_for_sink_result(wire_frame, sink_result)?;
    let attribution = match complete_attribution {
        Some(attribution) if accepted_bytes == wire_frame.len() => attribution,
        Some(_) | None => attribute_accepted_terminal_scroll_rows(
            authoritative,
            target_cols,
            target_rows,
            wire_frame,
            accepted_bytes,
            movement_segments,
        )?,
    };
    Ok(AcceptedFrameWrite {
        accepted_bytes,
        applied_scroll_rows: attribution.total_scroll_rows(),
        scroll_attribution: attribution,
        document_append_committed: document_append_range.committed(accepted_bytes),
        document_append_interrupted: document_append_range.interrupted(accepted_bytes),
    })
}

fn validate_frame_scroll_attribution(
    authoritative: &Grid,
    target_cols: u16,
    target_rows: u16,
    wire_frame: &[u8],
    segments: FrameMovementSegments,
    movement_rows: TerminalMovementRows,
) -> Result<FrameScrollAttribution, TerminalDiffError> {
    let attribution = attribute_accepted_terminal_scroll_rows(
        authoritative,
        target_cols,
        target_rows,
        wire_frame,
        wire_frame.len(),
        segments,
    )?;
    if attribution.neutral_scroll_rows() != 0
        || attribution.document_append_scroll_rows != movement_rows.materialized_scroll_rows
        || attribution.alignment_scroll_rows != movement_rows.alignment_scroll_rows
        || attribution.total_scroll_rows() != movement_rows.emitted_scroll_rows()
    {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    Ok(attribution)
}

fn attribute_accepted_terminal_scroll_rows(
    authoritative: &Grid,
    target_cols: u16,
    target_rows: u16,
    wire_frame: &[u8],
    accepted_bytes: usize,
    segments: FrameMovementSegments,
) -> Result<FrameScrollAttribution, TerminalDiffError> {
    let accepted_len = accepted_bytes.min(wire_frame.len());
    let mut simulated = clone_authoritative_shadow(authoritative, target_cols, target_rows)?;
    let mut attribution = FrameScrollAttribution::default();
    let mut cursor = 0;
    for (segment, bucket) in [
        (segments.document_append, ScrollAttributionBucket::DocumentAppend),
        (segments.alignment_scroll, ScrollAttributionBucket::AlignmentScroll),
    ] {
        if !segment.has_bytes() {
            continue;
        }
        let segment_start = segment.start.min(accepted_len);
        feed_neutral_attribution_range(
            &mut simulated,
            wire_frame,
            cursor,
            segment_start,
            segments,
            &mut attribution,
        )?;
        cursor = segment_start;
        let segment_end = segment.end.min(accepted_len);
        feed_attribution_range(
            &mut simulated,
            wire_frame,
            cursor,
            segment_end,
            bucket,
            &mut attribution,
        )?;
        cursor = segment_end;
    }
    feed_neutral_attribution_range(
        &mut simulated,
        wire_frame,
        cursor,
        accepted_len,
        segments,
        &mut attribution,
    )?;
    Ok(attribution)
}

fn feed_neutral_attribution_range(
    simulated: &mut Grid,
    bytes: &[u8],
    start: usize,
    end: usize,
    segments: FrameMovementSegments,
    attribution: &mut FrameScrollAttribution,
) -> Result<(), TerminalDiffError> {
    let mut cursor = start;
    if cursor < end.min(segments.movement_start) {
        let control_end = end.min(segments.movement_start);
        feed_attribution_range(
            simulated,
            bytes,
            cursor,
            control_end,
            ScrollAttributionBucket::ControlPrefix,
            attribution,
        )?;
        cursor = control_end;
    }
    if cursor < end.min(segments.movement_end) {
        let gap_end = end.min(segments.movement_end);
        feed_attribution_range(
            simulated,
            bytes,
            cursor,
            gap_end,
            ScrollAttributionBucket::MovementGap,
            attribution,
        )?;
        cursor = gap_end;
    }
    if cursor < end {
        feed_attribution_range(
            simulated,
            bytes,
            cursor,
            end,
            ScrollAttributionBucket::PaintTail,
            attribution,
        )?;
    }
    Ok(())
}

fn feed_attribution_range(
    simulated: &mut Grid,
    bytes: &[u8],
    start: usize,
    end: usize,
    bucket: ScrollAttributionBucket,
    attribution: &mut FrameScrollAttribution,
) -> Result<(), TerminalDiffError> {
    if end <= start {
        return Ok(());
    }
    let mut stats = trogonai_harness_terminal::engine::FeedStats::default();
    simulated.feed_with_stats(&bytes[start..end], &mut stats)?;
    let target = match bucket {
        ScrollAttributionBucket::ControlPrefix => &mut attribution.control_prefix_scroll_rows,
        ScrollAttributionBucket::DocumentAppend => &mut attribution.document_append_scroll_rows,
        ScrollAttributionBucket::AlignmentScroll => &mut attribution.alignment_scroll_rows,
        ScrollAttributionBucket::MovementGap => &mut attribution.movement_gap_scroll_rows,
        ScrollAttributionBucket::PaintTail => &mut attribution.paint_tail_scroll_rows,
    };
    *target = target.saturating_add(stats.scroll_rows);
    Ok(())
}

fn clone_authoritative_shadow(
    authoritative: &Grid,
    target_cols: u16,
    target_rows: u16,
) -> Result<Grid, TerminalDiffError> {
    let mut next = authoritative.clone();
    next.resize(target_cols, target_rows)?;
    next.set_defer_sync_updates(false);
    Ok(next)
}

fn authoritative_shadow_has_steady_state(
    shadow: &Grid,
    expected_autowrap: bool,
    expected_cursor_visible: bool,
) -> bool {
    let mut presentation_probe = shadow.clone();
    if presentation_probe.feed(b"\x1b[1;1HX").is_err() {
        return false;
    }
    let presentation_is_plain = presentation_probe
        .cell_at(1, 1)
        .is_some_and(|cell| cell.style == trogonai_harness_terminal::engine::Style::default());
    let Ok(shadow_snapshot) = shadow.render_snapshot() else {
        return false;
    };
    !shadow_snapshot.modes().synchronized_updates
        && shadow_snapshot.modes().autowrap == expected_autowrap
        && shadow_snapshot.cursor().visible == expected_cursor_visible
        && presentation_is_plain
}

fn repair_accepted_scroll(
    authoritative: &mut Grid,
    target_cols: u16,
    target_rows: u16,
    accepted_scroll_rows: u16,
) -> Result<(), TerminalDiffError> {
    if accepted_scroll_rows == 0 {
        return Ok(());
    }
    let mut repaired = clone_authoritative_shadow(authoritative, target_cols, target_rows)?;
    repaired.feed(b"\x1b[?25h\x1b[?2026l")?;
    let mut scroll = String::new();
    write_terminal_scroll(&mut scroll, accepted_scroll_rows, target_rows);
    repaired.feed(scroll.as_bytes())?;
    *authoritative = repaired;
    Ok(())
}

fn invalidation_requires_full_repaint(set: FrameInvalidationSet) -> bool {
    set.ranges().iter().any(|range| match range.reason {
        FrameInvalidationReason::ReservedGapClear | FrameInvalidationReason::OwnedBandChange => false,
        FrameInvalidationReason::Resize
        | FrameInvalidationReason::ViewportReanchor
        | FrameInvalidationReason::TerminalScroll
        | FrameInvalidationReason::ExternalClear
        | FrameInvalidationReason::ToggleCommandOutput
        | FrameInvalidationReason::PartialWrite
        | FrameInvalidationReason::ShadowFeedFailure
        | FrameInvalidationReason::DiagnosticWipe => true,
    })
}

fn write_band_clears(out: &mut String, top: u16, bottom: u16) {
    out.push_str("\x1b[0m");
    for row in top..=bottom {
        let _ = write!(out, "\x1b[{row};1H\x1b[2K");
    }
}

fn write_terminal_scroll(out: &mut String, scroll_rows: u16, bottom_row: u16) {
    if scroll_rows == 0 || bottom_row == 0 {
        return;
    }
    let _ = write!(out, "\x1b[{bottom_row};1H");
    out.extend(std::iter::repeat_n('\n', usize::from(scroll_rows)));
}

fn write_document_append_clear(out: &mut Vec<u8>, start_row: u16, start_col: u16, target_cols: u16, target_rows: u16) {
    out.extend_from_slice(b"\x1b[0m");
    if start_col < target_cols {
        out.extend_from_slice(b"\x1b[0J");
    } else if start_row != target_rows {
        out.extend_from_slice(format!("\x1b[{};1H\x1b[0J\x1b[{start_row};{start_col}H", start_row + 1).as_bytes());
    }
}

/// Prepares document movement and terminal scrolling.
pub fn prepare_terminal_movement(
    authoritative: &Grid,
    document_append: &FrameDocumentAppend,
    planned_scroll_rows: u16,
    target_cols: u16,
    target_rows: u16,
) -> Result<PreparedTerminalMovement, TerminalDiffError> {
    let reset = if document_append.reset_replay {
        FrameReset::Clear
    } else {
        FrameReset::None
    };
    prepare_terminal_movement_for_frame(
        authoritative,
        document_append,
        planned_scroll_rows,
        planned_scroll_rows,
        target_cols,
        target_rows,
        0,
        FrameTerminalTransition::None,
        reset,
    )
}

/// Prepares terminal movement with non-deferable rows and a mode transition.
#[allow(clippy::too_many_arguments)]
pub fn prepare_terminal_movement_for_frame(
    authoritative: &Grid,
    document_append: &FrameDocumentAppend,
    planned_scroll_rows: u16,
    non_deferable_scroll_rows: u16,
    target_cols: u16,
    target_rows: u16,
    alignment_clear_start_row: u16,
    terminal_transition: FrameTerminalTransition,
    reset: FrameReset,
) -> Result<PreparedTerminalMovement, TerminalDiffError> {
    if document_append.reset_replay && (planned_scroll_rows != 0 || reset == FrameReset::None) {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    let mut post_movement = clone_authoritative_shadow(authoritative, target_cols, target_rows)?;
    let mut bytes = Vec::new();
    let transition = append_terminal_transition(&mut bytes, &mut post_movement, terminal_transition)?;
    let sync_prefix_offset = append_frame_reset(&mut bytes, &mut post_movement, reset)?;
    let document = append_document_movement(
        &mut bytes,
        &mut post_movement,
        document_append,
        target_cols,
        target_rows,
    )?;
    let movement_rows = resolve_terminal_movement_rows(
        planned_scroll_rows,
        document.scroll_rows,
        non_deferable_scroll_rows,
        document_append.reset_replay,
        authoritative.cols(),
        authoritative.rows(),
        target_cols,
        target_rows,
    )?;
    let requested_alignment = planned_scroll_rows.saturating_sub(document.scroll_rows);
    let alignment = append_alignment_scroll(
        &mut bytes,
        &mut post_movement,
        movement_rows.alignment_scroll_rows.min(requested_alignment),
        target_rows,
        if document.has_bytes() {
            0
        } else {
            alignment_clear_start_row
        },
    )?;
    Ok(PreparedTerminalMovement {
        document_append_start: document.start,
        document_append_end: document.end,
        segments: TerminalMovementSegments {
            terminal_transition: transition,
            document_append: document,
            alignment_scroll: alignment,
        },
        bytes,
        post_movement,
        scroll_rows: movement_rows,
        terminal_transition,
        reset,
        sync_prefix_offset,
        reset_replay: document_append.reset_replay,
        source_rows: authoritative.rows(),
        source_cols: authoritative.cols(),
        target_rows,
        target_cols,
    })
}

fn append_terminal_transition(
    bytes: &mut Vec<u8>,
    shadow: &mut Grid,
    transition: FrameTerminalTransition,
) -> Result<TerminalMovementSegment, TerminalDiffError> {
    let start = bytes.len();
    bytes.extend_from_slice(transition.sequence());
    let segment = feed_movement_segment(bytes, shadow, start)?;
    if segment.scroll_rows != 0 {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    Ok(segment)
}

fn append_frame_reset(
    bytes: &mut Vec<u8>,
    post_movement: &mut Grid,
    reset: FrameReset,
) -> Result<usize, TerminalDiffError> {
    if reset == FrameReset::None {
        return Ok(0);
    }
    let start = bytes.len();
    let sync_prefix_offset = if reset == FrameReset::Ris {
        bytes.extend_from_slice(b"\x1bc");
        bytes.extend_from_slice(INTERACTIVE_MODE_ENABLE_SEQUENCE.as_bytes());
        bytes.len()
    } else {
        0
    };
    bytes.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[3J\x1b[H");
    let segment = feed_movement_segment(bytes, post_movement, start)?;
    if segment.scroll_rows != 0 {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    Ok(sync_prefix_offset)
}

#[allow(clippy::too_many_arguments)]
fn resolve_terminal_movement_rows(
    planned_scroll_rows: u16,
    materialized_scroll_rows: u16,
    non_deferable_scroll_rows: u16,
    reset_replay: bool,
    source_cols: u16,
    source_rows: u16,
    target_cols: u16,
    target_rows: u16,
) -> Result<TerminalMovementRows, TerminalDiffError> {
    if non_deferable_scroll_rows > planned_scroll_rows {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    let mut rows = TerminalMovementRows::resolve(planned_scroll_rows, materialized_scroll_rows, reset_replay)?;
    if !reset_replay && (source_cols != target_cols || source_rows != target_rows) {
        rows.alignment_scroll_rows = non_deferable_scroll_rows.saturating_sub(materialized_scroll_rows);
    }
    Ok(rows)
}

fn append_document_movement(
    bytes: &mut Vec<u8>,
    shadow: &mut Grid,
    append: &FrameDocumentAppend,
    target_cols: u16,
    target_rows: u16,
) -> Result<TerminalMovementSegment, TerminalDiffError> {
    if append.is_empty() {
        return Ok(TerminalMovementSegment::default());
    }
    if append
        .bytes
        .iter()
        .enumerate()
        .any(|(index, byte)| *byte == b'\n' && (index == 0 || append.bytes[index - 1] != b'\r'))
    {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    let start = bytes.len();
    let start_col = append.validated_start_col(target_cols, target_rows)?;
    if append.start_pending_wrap
        && (start_col != target_cols || append.clear != FrameDocumentAppendClear::Remainder || append.reset_replay)
    {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    bytes.extend_from_slice(format!("\x1b[{};{start_col}H", append.start_row).as_bytes());
    match append.clear {
        FrameDocumentAppendClear::Remainder => {
            write_document_append_clear(bytes, append.start_row, start_col, target_cols, target_rows)
        }
        FrameDocumentAppendClear::Rows(_) => {
            let bottom = append
                .validated_clear_bottom(target_rows)?
                .ok_or(TerminalDiffError::InvalidFrameScrollPlan)?;
            let mut clear = String::new();
            write_band_clears(&mut clear, append.start_row, bottom);
            bytes.extend_from_slice(clear.as_bytes());
            bytes.extend_from_slice(format!("\x1b[{};{start_col}H", append.start_row).as_bytes());
        }
    }
    let restore_autowrap = !autowrap(shadow);
    if restore_autowrap {
        bytes.extend_from_slice(b"\x1b[?7h");
    }
    if append.start_pending_wrap {
        let mut restore = String::new();
        shadow
            .write_pending_wrap_restore(append.start_row, &mut restore)
            .map_err(|_| TerminalDiffError::InvalidFrameScrollPlan)?;
        bytes.extend_from_slice(restore.as_bytes());
    }
    bytes.extend_from_slice(&append.bytes);
    if restore_autowrap {
        bytes.extend_from_slice(b"\x1b[?7l");
    }
    feed_movement_segment(bytes, shadow, start)
}

fn append_alignment_scroll(
    bytes: &mut Vec<u8>,
    shadow: &mut Grid,
    alignment_rows: u16,
    target_rows: u16,
    clear_start_row: u16,
) -> Result<TerminalMovementSegment, TerminalDiffError> {
    let start = bytes.len();
    if alignment_rows > 0 && clear_start_row > 0 {
        if clear_start_row > target_rows {
            return Err(TerminalDiffError::InvalidFrameScrollPlan);
        }
        let mut clear = String::new();
        write_band_clears(&mut clear, clear_start_row, target_rows);
        bytes.extend_from_slice(clear.as_bytes());
    }
    let mut scroll = String::new();
    write_terminal_scroll(&mut scroll, alignment_rows, target_rows);
    bytes.extend_from_slice(scroll.as_bytes());
    let segment = feed_movement_segment(bytes, shadow, start)?;
    if segment.has_bytes() && segment.scroll_rows != alignment_rows {
        return Err(TerminalDiffError::InvalidFrameScrollPlan);
    }
    Ok(segment)
}

fn feed_movement_segment(
    bytes: &[u8],
    shadow: &mut Grid,
    start: usize,
) -> Result<TerminalMovementSegment, TerminalDiffError> {
    let end = bytes.len();
    let mut stats = trogonai_harness_terminal::engine::FeedStats::default();
    if end > start {
        shadow.feed_with_stats(&bytes[start..end], &mut stats)?;
    }
    Ok(TerminalMovementSegment {
        start,
        end,
        scroll_rows: stats.scroll_rows,
    })
}

fn count_changed_cells(previous: &Grid, target: &Grid, window: &FrameRepaintWindow) -> usize {
    window
        .ranges()
        .iter()
        .flat_map(|range| range.top..=range.bottom)
        .flat_map(|row| (1..=target.cols()).map(move |col| (row, col)))
        .filter(|&(row, col)| {
            previous
                .cell_at(row, col)
                .zip(target.cell_at(row, col))
                .is_some_and(|(left, right)| !grid_cells_equal(previous, left, target, right))
        })
        .count()
}

fn target_matches(previous: &Grid, target: &Grid, window: &FrameRepaintWindow) -> bool {
    previous.rows() == target.rows()
        && previous.cols() == target.cols()
        && cursor_matches(previous, target)
        && window.ranges().iter().all(|range| {
            (range.top..=range.bottom).all(|row| {
                (1..=target.cols()).all(|col| {
                    previous
                        .cell_at(row, col)
                        .zip(target.cell_at(row, col))
                        .is_some_and(|(left, right)| grid_cells_equal(previous, left, target, right))
                })
            })
        })
}

/// Reads where the frame leaves the cursor, refusing a frame the terminal could not show.
fn target_cursor(target: &Grid) -> Result<RenderCursor, FrameSurfaceError> {
    target
        .render_snapshot()
        .map(|snapshot| snapshot.cursor())
        .map_err(|error| match error {
            InvalidRenderCellError::UnknownCombiningSuffix => FrameSurfaceError::MissingCombiningSuffixResource,
            InvalidRenderCellError::Snapshot(_) => FrameSurfaceError::InvalidGridSize,
        })
}

fn cursor_matches(previous: &Grid, target: &Grid) -> bool {
    let Ok(previous) = previous.render_snapshot() else {
        return false;
    };
    let Ok(target) = target.render_snapshot() else {
        return false;
    };
    previous.cursor() == target.cursor()
}

fn cursor_col(grid: &Grid) -> u16 {
    grid.render_snapshot()
        .map(|snapshot| snapshot.cursor().column + 1)
        .unwrap_or(1)
}

fn cursor_visible(grid: &Grid) -> bool {
    grid.render_snapshot()
        .map(|snapshot| snapshot.cursor().visible)
        .unwrap_or(true)
}

fn autowrap(grid: &Grid) -> bool {
    grid.render_snapshot()
        .map(|snapshot| snapshot.modes().autowrap)
        .unwrap_or(true)
}

#[cfg(test)]
mod tests;
