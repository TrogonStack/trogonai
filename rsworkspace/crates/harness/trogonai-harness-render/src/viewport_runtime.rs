//! Viewport anchoring and footer-gap coordination.

use trogonai_harness_types::{Layout, Metrics};

use crate::paint_plan::{FrameInvalidationError, FrameInvalidationRange, FrameInvalidationReason};
use crate::transcript_blocks::{
    DEFAULT_BLOCK_GAP_POLICY, Styles, TranscriptBlockKind, TranscriptEntry, block_kind_for_notice_tone,
    block_kind_for_raw_class, compact_tail_visible_block_kind, footer_boundary_gap_rows_for_tail,
    is_entry_visible_in_compact_presentation, rendered_entry_start_line, trim_block_tail,
};
use crate::viewport_selection::{RowForLineInput, ViewportSelection, row_for_line_index};

/// Mutable viewport state owned by a transcript runtime.
#[derive(Clone, Debug)]
pub struct ViewportRuntimeState {
    /// Active terminal layout.
    pub layout: Layout,
    /// Current cursor row.
    pub cursor_row: u16,
    /// Current cursor column.
    pub cursor_col: u16,
    /// First row available to the transcript viewport.
    pub viewport_top_row: u16,
    /// First row owned by the transcript runtime.
    pub owned_top_row: u16,
    /// Whether the next paint compacts a pending scroll.
    pub pending_scroll_compact: bool,
    /// Minimum rows reserved for the visible transcript body.
    pub min_visible_viewport_rows: u16,
    /// Rows retained to guard a clear during reflow.
    pub reflow_clear_guard_rows: u16,
    /// Whether the viewport must be cleared before repainting.
    pub viewport_clear_pending: bool,
    /// Last computed viewport selection.
    pub last_viewport_selection: Option<ViewportSelection>,
    /// First physical row in the last visible transcript selection.
    pub last_visible_transcript_top_row: u16,
    /// First source line in the last visible transcript.
    pub last_visible_transcript_start_line: usize,
    /// Visual rows skipped in the first visible source line.
    pub last_visible_transcript_partial_skip_rows: u16,
    /// Last row occupied by visible transcript content.
    pub last_visible_transcript_last_row: u16,
    /// Whether the last visible transcript row is blank.
    pub last_visible_transcript_last_row_blank: bool,
    /// Semantic kind of the last visible transcript block.
    pub last_visible_transcript_tail_kind: Option<TranscriptBlockKind>,
    /// Whether the last selection joined a welcome prefix to a tail suffix.
    pub last_visible_transcript_split_active: bool,
    /// Source lines retained from the welcome prefix.
    pub last_visible_transcript_split_prefix_lines: usize,
    /// First retained source line in the split suffix.
    pub last_visible_transcript_split_suffix_start_line: usize,
    /// Rows reserved below the transcript by the last paint.
    pub last_paint_bottom_reserved_rows: u16,
    /// First row whose transcript content may be replaced.
    pub replaceable_row: u16,
    /// Additional rows occupied by expanded input.
    pub extra_input_rows: u16,
    /// Footer rows committed before expanded input is added.
    pub footer_reserved_base_rows: u16,
}

impl ViewportRuntimeState {
    /// Creates viewport state for a solved layout.
    #[must_use]
    pub const fn new(layout: Layout) -> Self {
        Self {
            layout,
            cursor_row: 1,
            cursor_col: 1,
            viewport_top_row: 1,
            owned_top_row: 1,
            pending_scroll_compact: false,
            min_visible_viewport_rows: 0,
            reflow_clear_guard_rows: 0,
            viewport_clear_pending: false,
            last_viewport_selection: None,
            last_visible_transcript_top_row: 1,
            last_visible_transcript_start_line: 0,
            last_visible_transcript_partial_skip_rows: 0,
            last_visible_transcript_last_row: 0,
            last_visible_transcript_last_row_blank: false,
            last_visible_transcript_tail_kind: None,
            last_visible_transcript_split_active: false,
            last_visible_transcript_split_prefix_lines: 0,
            last_visible_transcript_split_suffix_start_line: 0,
            last_paint_bottom_reserved_rows: 0,
            replaceable_row: 0,
            extra_input_rows: 0,
            footer_reserved_base_rows: 0,
        }
    }
}

/// Behavior supplied by the transcript runtime around viewport state.
pub trait ViewportRuntimeHost {
    /// Returns immutable viewport state.
    fn viewport_runtime_state(&self) -> &ViewportRuntimeState;

    /// Returns mutable viewport state.
    fn viewport_runtime_state_mut(&mut self) -> &mut ViewportRuntimeState;

    /// Returns retained semantic transcript entries.
    fn transcript_entries(&self) -> &[TranscriptEntry];

    /// Returns the prepared compact transcript bytes.
    fn transcript_bytes(&self) -> &[u8];

    /// Returns styles used to prepare transcript entries.
    fn transcript_styles(&self) -> Styles<'_>;

    /// Invalidates any cached transcript anchor.
    fn invalidate_transcript_anchor(&mut self, reason: &'static str);

    /// Marks the transcript band for repainting.
    fn request_transcript_paint(&mut self);

    /// Records an explicit frame invalidation.
    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError>;
}

fn record_viewport_invalidation(
    host: &mut impl ViewportRuntimeHost,
    reason: FrameInvalidationReason,
    top: u16,
    bottom: u16,
) {
    if top == 0 || bottom == 0 || bottom < top {
        return;
    }
    let _ = host.record_frame_invalidation(FrameInvalidationRange { reason, top, bottom });
}

/// Initializes the viewport without reserving a minimum body height.
pub fn init_viewport(host: &mut impl ViewportRuntimeHost, requested_start_row: u16) {
    init_viewport_with_reserved_rows(host, requested_start_row, 0);
}

/// Initializes the viewport and reserves at least `min_body_rows` when possible.
pub fn init_viewport_with_reserved_rows(
    host: &mut impl ViewportRuntimeHost,
    requested_start_row: u16,
    min_body_rows: u16,
) {
    let (start_row, rows) = {
        let state = host.viewport_runtime_state_mut();
        state.min_visible_viewport_rows = min_body_rows;

        let mut start_row = requested_start_row.clamp(1, state.layout.rows());
        let reserve_rows = min_body_rows.min(state.layout.content_bottom());
        let max_start_row = if reserve_rows > 0 {
            state.layout.content_bottom() - reserve_rows + 1
        } else {
            state.layout.content_bottom()
        }
        .max(1);
        start_row = start_row.min(max_start_row);

        state.cursor_row = start_row;
        state.cursor_col = 1;
        state.viewport_top_row = start_row;
        state.owned_top_row = start_row;
        state.pending_scroll_compact = false;
        (start_row, state.layout.rows())
    };

    host.invalidate_transcript_anchor("init_viewport_frame_reanchor");
    host.request_transcript_paint();
    record_viewport_invalidation(host, FrameInvalidationReason::ViewportReanchor, start_row, rows);
}

/// Moves the viewport upward enough to expose the requested body rows.
pub fn reserve_visible_viewport_rows(host: &mut impl ViewportRuntimeHost, min_body_rows: u16) {
    let range = {
        let state = host.viewport_runtime_state_mut();
        if min_body_rows == 0 || state.layout.content_bottom() == 0 {
            return;
        }

        let reserve_rows = min_body_rows.min(state.layout.content_bottom());
        if reserve_rows == 0 {
            return;
        }

        let desired_top = state.layout.content_bottom() - reserve_rows + 1;
        let target_top = desired_top.max(state.owned_top_row);
        if state.viewport_top_row <= target_top {
            return;
        }

        state.reflow_clear_guard_rows = state.reflow_clear_guard_rows.max(1);
        state.viewport_clear_pending = true;
        state.viewport_top_row = target_top;
        FrameInvalidationRange {
            reason: FrameInvalidationReason::ViewportReanchor,
            top: target_top,
            bottom: state.layout.rows(),
        }
    };
    let _ = host.record_frame_invalidation(range);
}

/// Restores the viewport to its owned top row and counts a full redraw.
pub fn reanchor_top(host: &mut impl ViewportRuntimeHost, metrics: &mut Metrics) {
    metrics.add_full_redraw();
    let (owned_top, rows) = {
        let state = host.viewport_runtime_state_mut();
        state.cursor_row = state.owned_top_row;
        state.cursor_col = 1;
        state.viewport_top_row = state.owned_top_row;
        state.pending_scroll_compact = false;
        (state.owned_top_row, state.layout.rows())
    };
    host.invalidate_transcript_anchor("reanchor_top_frame");
    host.request_transcript_paint();
    record_viewport_invalidation(host, FrameInvalidationReason::ViewportReanchor, owned_top, rows);
}

/// Returns the physical row at which an entry starts in the last selection.
#[must_use]
pub fn row_for_entry_id(host: &impl ViewportRuntimeHost, entry_id: u32) -> Option<u16> {
    let state = host.viewport_runtime_state();
    let selection = state.last_viewport_selection.unwrap_or(ViewportSelection {
        top_row: state.last_visible_transcript_top_row,
        bottom_row: state.layout.content_bottom(),
        start_line: state.last_visible_transcript_start_line,
        partial_skip_rows: state.last_visible_transcript_partial_skip_rows,
        line_count: 0,
        last_visible_row: state.last_visible_transcript_last_row,
        last_visible_row_blank: state.last_visible_transcript_last_row_blank,
        tail_kind: state.last_visible_transcript_tail_kind,
        replaceable_start_row: state.replaceable_row,
        split_active: state.last_visible_transcript_split_active,
        split_prefix_lines: state.last_visible_transcript_split_prefix_lines,
        split_suffix_start_line: state.last_visible_transcript_split_suffix_start_line,
    });
    row_for_entry_id_in_selection(host, entry_id, selection)
}

/// Returns the physical row at which an entry starts in `selection`.
#[must_use]
pub fn row_for_entry_id_in_selection(
    host: &impl ViewportRuntimeHost,
    entry_id: u32,
    selection: ViewportSelection,
) -> Option<u16> {
    let state = host.viewport_runtime_state();
    let entry_line = rendered_entry_start_line(
        host.transcript_entries(),
        entry_id,
        state.layout.cols(),
        host.transcript_styles(),
    )?;
    row_for_line_index(RowForLineInput {
        selection,
        bytes: host.transcript_bytes(),
        line_index: entry_line,
        cols: state.layout.cols(),
        max_row: selection.bottom_row,
    })
}

/// Returns the transient gap before a streaming assistant turn.
#[must_use]
pub fn transient_assistant_gap_rows(entries: &[TranscriptEntry]) -> u16 {
    for entry in entries.iter().rev() {
        if !is_entry_visible_in_compact_presentation(entry) {
            continue;
        }
        match entry {
            TranscriptEntry::RawBytes { bytes, class, .. } => {
                if trim_block_tail(bytes).is_empty() {
                    continue;
                }
                let kind = block_kind_for_raw_class(*class);
                if kind == TranscriptBlockKind::ToolStatus {
                    return DEFAULT_BLOCK_GAP_POLICY.default_gap_rows;
                }
                return DEFAULT_BLOCK_GAP_POLICY.gap_between(kind, TranscriptBlockKind::AssistantTurn);
            }
            TranscriptEntry::UserTurn { .. } => {
                return DEFAULT_BLOCK_GAP_POLICY
                    .gap_between(TranscriptBlockKind::UserTurn, TranscriptBlockKind::AssistantTurn);
            }
            TranscriptEntry::AssistantTurn { segments, .. } => {
                if segments.text.is_empty() {
                    continue;
                }
                return DEFAULT_BLOCK_GAP_POLICY.default_gap_rows;
            }
            TranscriptEntry::AssistantTable { .. }
            | TranscriptEntry::AssistantCodeBlock { .. }
            | TranscriptEntry::AssistantThematicRule { .. } => {
                return DEFAULT_BLOCK_GAP_POLICY.default_gap_rows;
            }
            TranscriptEntry::SemanticNotice { tone, .. } => {
                return DEFAULT_BLOCK_GAP_POLICY
                    .gap_between(block_kind_for_notice_tone(*tone), TranscriptBlockKind::AssistantTurn);
            }
        }
    }
    0
}

fn idle_footer_gap_applies_to(kind: Option<TranscriptBlockKind>) -> bool {
    footer_boundary_gap_rows_for_tail(kind) > 0
}

/// Returns whether an idle footer needs a bottom reservation row.
#[must_use]
pub fn needs_idle_footer_bottom_reservation(state: &ViewportRuntimeState) -> bool {
    !state.pending_scroll_compact
        && state.last_paint_bottom_reserved_rows == 0
        && state.last_visible_transcript_last_row > 0
        && !state.last_visible_transcript_last_row_blank
        && idle_footer_gap_applies_to(state.last_visible_transcript_tail_kind)
        && state.last_visible_transcript_last_row >= state.layout.content_bottom()
}

/// Returns the idle footer offset needed to retain the transcript tail gap.
#[must_use]
pub fn idle_footer_gap_offset(state: &ViewportRuntimeState) -> u16 {
    if state.last_visible_transcript_last_row == 0
        || !idle_footer_gap_applies_to(state.last_visible_transcript_tail_kind)
    {
        return 0;
    }
    footer_gap_offset_for_visible_tail(state)
}

/// Returns the banner footer offset needed to retain the transcript tail gap.
#[must_use]
pub fn banner_footer_gap_offset(state: &ViewportRuntimeState) -> u16 {
    if state.last_visible_transcript_last_row == 0
        || (state.last_visible_transcript_tail_kind != Some(TranscriptBlockKind::ToolStatus)
            && !idle_footer_gap_applies_to(state.last_visible_transcript_tail_kind))
    {
        return 0;
    }
    footer_gap_offset_for_visible_tail(state)
}

fn footer_gap_offset_for_visible_tail(state: &ViewportRuntimeState) -> u16 {
    let base_top = footer_top_row_for_extra(state, state.extra_input_rows);
    if state.last_visible_transcript_last_row_blank {
        return u16::from(base_top <= state.last_visible_transcript_last_row);
    }
    let adjacent_top = u32::from(state.last_visible_transcript_last_row) + 1;
    u16::from(u32::from(base_top) <= adjacent_top)
}

/// Returns bottom reservation rows that remain valid after the last paint.
#[must_use]
pub fn preserved_bottom_reservation_rows(state: &ViewportRuntimeState, entries: &[TranscriptEntry]) -> u16 {
    if state.last_paint_bottom_reserved_rows == 0
        || state.pending_scroll_compact
        || !idle_footer_gap_applies_to(compact_tail_visible_block_kind(entries))
    {
        return 0;
    }
    state.last_paint_bottom_reserved_rows
}

/// Returns the highest footer row after adding expanded-input rows.
#[must_use]
pub fn footer_top_row_for_extra(state: &ViewportRuntimeState, extra: u16) -> u16 {
    let reserved = u32::from(state.footer_reserved_base_rows) + u32::from(extra);
    // Rows left above the reserve, or the top row when the reserve takes them all.
    let max_top = u16::try_from(reserved)
        .ok()
        .and_then(|reserved| state.layout.rows().checked_sub(reserved))
        .filter(|&rows| rows > 0)
        .unwrap_or(1);
    let after_content = if state.cursor_col > 1 {
        state.cursor_row.saturating_add(1).min(max_top)
    } else {
        state.cursor_row
    };
    after_content.min(max_top)
}

#[cfg(test)]
mod tests;
