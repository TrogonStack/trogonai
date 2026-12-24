//! Transcript viewport preparation, projection, and frame-surface painting.

use std::convert::Infallible;

use crate::retired_settings::PresentationMode;
use thiserror::Error;
use trogonai_harness_output::Candidates;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_types::Layout;

use crate::command_output_runtime::{CommandOutputBlock, CommandOutputRenderPolicy, FoldedCommandBlock};
use crate::frame_layout::CommittedLayoutSnapshot;
use crate::frame_surface::{FrameSurface, FrameSurfaceError, OwnerWritePolicy};
use crate::frame_types::FrameRect;
use crate::paint_plan::{
    CellOwner, FrameCursorTarget, FrameInvalidationError, FrameInvalidationRange, FrameInvalidationReason,
    TranscriptPaintResult,
};
use crate::source_preparation::{
    TranscriptPreparationSource, TranscriptPreparationState, folded_block_at_transcript_line,
    prepare_transcript_source, visible_transcript_line_count_from_source,
};
use crate::tool_group_projection::SummaryStyle;
use crate::transcript_blocks::{
    CommandOutputStream, LeadingWelcomeBoundary, LineProvenance, RowProvenance, ToolDetailRecord, TranscriptBlockKind,
    TranscriptEntry, is_visually_blank_line, strip_trailing_newline,
};
use crate::transcript_measure::{next_cursor_col_for_line, skip_visual_rows_in_line, visual_rows_for_line};
use crate::viewport_selection::{
    BuildInput, HardLineStarts, LineRef, TailOffsetRequest, TailOffsetResolution, TailViewportPolicy, TranscriptBuffer,
    TranscriptRef, ViewportSelection, VisibleTranscriptBatch, VisibleTranscriptLine, build_hard_line_starts,
    build_viewport_selection, hard_line_ref_at, resolve_tail_offset, selected_source_line_index,
    visible_from_transcript,
};

mod constants;
use constants::BLANK_TRANSCRIPT_ROW_BYTES;

/// A failure to prepare or paint a transcript transition.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum TranscriptPainterError {
    /// Source geometry or a requested projection is inconsistent.
    #[error("invalid transcript transition")]
    InvalidTranscriptTransition,
    /// A prepared row could not be written to its assigned frame band.
    #[error(transparent)]
    Surface(#[from] FrameSurfaceError),
}

/// The endpoint of a viewport movement measured against source-width hard rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredHistoryEndpoint {
    /// First source byte covered by this measurement.
    pub span_start_flow_offset: usize,
    /// Current source byte endpoint.
    pub flow_offset: usize,
    /// Width used to divide the source into hard-row groups.
    pub hard_row_cols: u16,
}

/// Stable viewport origin retained across terminal-width changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredHistoryOrigin {
    /// Width at which the origin was measured.
    pub source_cols: u16,
    /// Visual offset at `source_cols`.
    pub source_visual_offset: u32,
    /// Exact byte endpoint when one could be measured.
    pub endpoint: Option<MeasuredHistoryEndpoint>,
}

/// A measured origin and the width of its current projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredHistoryOriginProjection {
    /// Retained measured origin.
    pub origin: MeasuredHistoryOrigin,
    /// Width at which the origin is currently displayed.
    pub current_cols: u16,
}

/// Provenance of the resize target selected for a prepared viewport.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MeasuredResizeTargetProvenance {
    /// No measured resize target was applied.
    #[default]
    None,
    /// The target came from a stable committed projection.
    Stable,
    /// The target came from recovery state.
    Recovering,
}

/// Whether prepare applies a measured resize-history offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResizeHistoryPolicy {
    /// Apply a measured or signed history offset when one is available.
    Apply,
    /// Keep the natural viewport selection.
    Skip,
}

/// A committed transcript projection used during resize and rebase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StableTranscriptProjection {
    /// Viewport selection committed with the current flow.
    pub selection: ViewportSelection,
    /// Visual offset of the committed selection.
    pub visual_offset: u32,
    /// History-floor visual offset retained across appends.
    pub history_visual_offset: u32,
    /// Last occupied physical row.
    pub occupied_last_row: u16,
    /// Whether the source bytes are unchanged since the commit.
    pub flow_unchanged: bool,
    /// Measured origin retained with the commit.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
}

/// Resize projection recovered from a previous width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MeasuredResizeProjection {
    /// The current flow still matches a committed projection.
    Stable,
    /// A recovered visual offset should be rebased onto the new width.
    Recovering {
        /// Accepted visual offset at `source_cols`.
        accepted_visual_offset: u32,
        /// Width at which the offset was accepted.
        source_cols: u16,
    },
}

/// Paint-selection trace retained between frames.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TranscriptPaintTrace {
    /// Row occupied by the last shimmer paint.
    pub shimmer_row: Option<u16>,
    /// Whether the last shimmer paint overlapped the footer.
    pub shimmer_over_footer: bool,
    /// Stable hash of the last shimmer label.
    pub shimmer_label_hash: u64,
    /// Whether a transcript selection has been traced.
    pub transcript_initialized: bool,
    /// First row of the last traced selection.
    pub transcript_top: u16,
    /// Last row of the last traced selection.
    pub transcript_bottom: u16,
    /// First source line of the last traced selection.
    pub transcript_start_line: usize,
    /// Source line count of the last traced selection.
    pub transcript_total_lines: usize,
    /// Visible row budget of the last traced selection.
    pub transcript_visible_rows: u16,
    /// Partial skip of the last traced selection.
    pub transcript_partial_skip_rows: u16,
    /// Entry count of the last traced selection.
    pub transcript_entries: usize,
    /// Whether the latest selection should be logged.
    pub transcript_log_frame: bool,
}

/// Runtime fields the painter reads and optionally commits.
pub trait TranscriptPaintHost: TranscriptPreparationState {
    /// Active terminal layout.
    fn layout(&self) -> Layout;

    /// Current viewport top row.
    fn viewport_top_row(&self) -> u16 {
        1
    }

    /// Sets the viewport top row.
    fn set_viewport_top_row(&mut self, row: u16) {
        let _ = row;
    }

    /// First owned terminal row.
    fn owned_top_row(&self) -> u16 {
        1
    }

    /// Sets the first owned terminal row.
    fn set_owned_top_row(&mut self, row: u16) {
        let _ = row;
    }

    /// Whether a collapsed resize still needs compacting.
    fn pending_scroll_compact(&self) -> bool {
        false
    }

    /// Records whether compact is still pending.
    fn set_pending_scroll_compact(&mut self, pending: bool) {
        let _ = pending;
    }

    /// Sets the one-based cursor row.
    fn set_cursor_row(&mut self, row: u16) {
        let _ = row;
    }

    /// Sets the one-based cursor column.
    fn set_cursor_col(&mut self, col: u16) {
        let _ = col;
    }

    /// Sets the first replaceable row.
    fn set_replaceable_row(&mut self, row: u16) {
        let _ = row;
    }

    /// Records reserved footer rows from the last paint.
    fn set_last_paint_bottom_reserved_rows(&mut self, rows: u16) {
        let _ = rows;
    }

    /// Clears last-visible transcript facts for an empty source.
    fn clear_last_visible_transcript(&mut self) {}

    /// Commits the prepared viewport onto retained runtime state.
    fn commit_prepared_viewport(&mut self, prepared: &PreparedTranscriptSurfacePaint) {
        let _ = prepared;
    }

    /// Records an explicit frame invalidation.
    ///
    /// # Errors
    ///
    /// Returns [`FrameInvalidationError`] when the host cannot retain the range.
    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        let _ = range;
        Ok(())
    }

    /// Ensures the paint cache has backing storage.
    fn ensure_paint_reservation(&mut self) {}

    /// Starts a paint observation window and returns the entry count.
    fn begin_paint(&mut self) -> usize {
        0
    }

    /// Ends a paint observation window.
    fn end_paint(&mut self, entry_len: usize) {
        let _ = entry_len;
    }

    /// Clears cursor tracking before a new selection.
    fn reset_cursor_tracking(&mut self) {}

    /// Signed history-row delta requested by a resize.
    fn resize_history_row_delta(&self) -> Option<i32> {
        None
    }

    /// Geometry committed with the previous frame.
    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        CommittedLayoutSnapshot::default()
    }

    /// Measured origin associated with `flow`.
    fn measured_history_origin_for_flow(&self, flow: &[u8]) -> Option<MeasuredHistoryOriginProjection> {
        let _ = flow;
        None
    }

    /// Resize recovery associated with `flow`.
    fn measured_resize_projection_for_flow(&self, flow: &[u8]) -> Option<MeasuredResizeProjection> {
        let _ = flow;
        None
    }

    /// Stable projection associated with `flow`.
    fn stable_transcript_projection_for_flow(&self, flow: &[u8]) -> Option<StableTranscriptProjection> {
        let _ = flow;
        None
    }

    /// Optional tail-anchored viewport request.
    fn tail_viewport_request(&self) -> Option<TailViewportPolicy> {
        None
    }

    /// Records a resolved tail-viewport offset.
    fn set_tail_viewport_resolution(&mut self, resolution: TailOffsetResolution) {
        let _ = resolution;
    }

    /// Whether a resize is holding the bottom transcript row.
    fn resize_bottom_anchor_pending(&self) -> bool {
        false
    }

    /// Whether the current render attempt has invalidations.
    fn attempt_has_invalidations(&self) -> bool {
        false
    }

    /// Mutable paint-selection trace, when the host retains one.
    fn paint_trace_mut(&mut self) -> Option<&mut TranscriptPaintTrace> {
        None
    }
}

struct StatePaintHost<'a, S> {
    state: &'a S,
    layout: Layout,
}

impl<S: TranscriptPreparationState> TranscriptPreparationState for StatePaintHost<'_, S> {
    fn entries(&self) -> &[TranscriptEntry] {
        self.state.entries()
    }

    fn tool_details(&self) -> &[ToolDetailRecord] {
        self.state.tool_details()
    }

    fn command_output_blocks(&self) -> &[CommandOutputBlock] {
        self.state.command_output_blocks()
    }

    fn folded_command_blocks(&self) -> &[FoldedCommandBlock] {
        self.state.folded_command_blocks()
    }

    fn transcript_bytes(&self) -> &[u8] {
        self.state.transcript_bytes()
    }

    fn columns(&self) -> u16 {
        self.state.columns()
    }

    fn command_output_render_policy(&self) -> CommandOutputRenderPolicy<'_> {
        self.state.command_output_render_policy()
    }

    fn presentation_mode(&self) -> PresentationMode {
        self.state.presentation_mode()
    }

    fn collapse_tool_calls(&self) -> bool {
        self.state.collapse_tool_calls()
    }

    fn cursor_row(&self) -> u16 {
        self.state.cursor_row()
    }

    fn cursor_col(&self) -> u16 {
        self.state.cursor_col()
    }

    fn replaceable_row(&self) -> u16 {
        self.state.replaceable_row()
    }

    fn replaceable_last_line(&self) -> bool {
        self.state.replaceable_last_line()
    }

    fn replaceable_start(&self) -> usize {
        self.state.replaceable_start()
    }

    fn max_transcript_bytes(&self) -> usize {
        self.state.max_transcript_bytes()
    }

    fn transcript_cache_origin_untrimmed(&self) -> bool {
        self.state.transcript_cache_origin_untrimmed()
    }

    fn full_transcript_active(&self) -> bool {
        self.state.full_transcript_active()
    }

    fn has_committed_frame(&self) -> bool {
        self.state.has_committed_frame()
    }

    fn observation_enabled(&self) -> bool {
        self.state.observation_enabled()
    }

    fn minimal_summary_style(&self) -> SummaryStyle<'_> {
        self.state.minimal_summary_style()
    }
}

impl<S: TranscriptPreparationState> TranscriptPaintHost for StatePaintHost<'_, S> {
    fn layout(&self) -> Layout {
        self.layout
    }
}

/// Cursor state calculated from rendered transcript rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ViewportCursor {
    /// One-based cursor row.
    pub row: u16,
    /// One-based cursor column.
    pub col: u16,
    /// First row occupied by replaceable content.
    pub replaceable_row: u16,
}

#[derive(Clone, Debug)]
struct RenderedTranscriptRow {
    row: u16,
    line_index: usize,
    bytes: Vec<u8>,
    rows_painted: u16,
    partial_skip_rows: u16,
}

/// One visible transcript line retained by a prepared paint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreparedVisibleLine {
    /// A line backed by prepared transcript bytes.
    Transcript {
        /// Reference into the prepared transcript buffer.
        line_ref: TranscriptRef,
    },
    /// A folded command-output line with owned bytes.
    Folded {
        /// Folded line bytes.
        text: Vec<u8>,
        /// Command-output stream that produced the line.
        stream: CommandOutputStream,
    },
}

impl PreparedVisibleLine {
    fn from_visible(line: VisibleTranscriptLine<'_>) -> Self {
        match line {
            VisibleTranscriptLine::Transcript { line_ref } => Self::Transcript { line_ref },
            VisibleTranscriptLine::FoldedLine { text, stream } => Self::Folded {
                text: text.to_vec(),
                stream,
            },
        }
    }

    fn borrow(&self) -> VisibleTranscriptLine<'_> {
        match self {
            Self::Transcript { line_ref } => VisibleTranscriptLine::Transcript { line_ref: *line_ref },
            Self::Folded { text, stream } => VisibleTranscriptLine::FoldedLine { text, stream: *stream },
        }
    }
}

#[derive(Clone, Debug, Default)]
struct RenderedTranscriptRows {
    rows: Vec<RenderedTranscriptRow>,
    last_visible_line: Vec<u8>,
    last_visible_row: u16,
    last_visible_row_blank: bool,
    last_line_is_folded: bool,
    replaceable_start_row: u16,
    replaceable_line_index: usize,
    painted_rows: u16,
}

/// Explicit state used while rendering prepared transcript rows.
#[derive(Clone, Copy, Debug)]
pub struct TranscriptPaintContext {
    /// Active terminal layout.
    pub layout: Layout,
    /// Whether the final source line may be replaced.
    pub replaceable_last_line: bool,
    /// Byte offset at which replacement starts.
    pub replaceable_start: usize,
    /// Existing replaceable row.
    pub replaceable_row: u16,
}

/// An owned transcript snapshot prepared for frame painting.
#[derive(Clone, Debug)]
pub struct PreparedTranscriptSurfacePaint {
    /// Authoritative transcript bytes.
    pub bytes: Vec<u8>,
    /// Source line descriptors.
    pub visible_lines: Vec<PreparedVisibleLine>,
    /// Visual rows occupied by each source line.
    pub line_visual_rows: Vec<u16>,
    /// Source provenance for each logical line.
    pub line_provenance: Vec<LineProvenance>,
    /// Prefix sum of source visual rows.
    pub source_visual_row_offsets: Vec<u32>,
    /// Selected line descriptors when a split viewport is active.
    pub selected_visible_lines: Vec<PreparedVisibleLine>,
    /// Visual rows for the selected split viewport.
    pub selected_line_visual_rows: Vec<u16>,
    /// Provenance for the selected split viewport.
    pub selected_line_provenance: Vec<LineProvenance>,
    /// Whether painting uses the selected split arrays.
    pub use_selected: bool,
    /// Active viewport selection.
    pub selection: ViewportSelection,
    /// Solved projection area.
    pub projection_area: FrameRect,
    /// Optional row limit for a staged projection.
    pub projection_visual_rows: Option<u16>,
    /// Optional staged end-of-line state.
    pub projection_ends_with_newline: Option<bool>,
    /// Cursor override for a staged partial projection.
    pub projection_cursor: Option<ViewportCursor>,
    /// ANSI state needed to resume at the projection start.
    pub projection_resume_bytes: Vec<u8>,
    /// Byte offset associated with the cached resume state.
    pub projection_resume_flow_offset: Option<usize>,
    /// Cursor column associated with the cached resume state.
    pub projection_resume_cursor_col: u16,
    /// Pending-wrap state associated with the cached resume state.
    pub projection_resume_pending_wrap: bool,
    /// Exact source offset at which rendering begins.
    pub projection_start_flow_offset: Option<usize>,
    /// Number of visible source lines.
    pub total_lines: usize,
    /// Whether source bytes end in a newline.
    pub transcript_ends_with_newline: bool,
    /// Footer rows reserved below the transcript.
    pub bottom_reserved_rows: u16,
    /// Entry tracked during source preparation.
    pub tracked_entry_id: Option<u32>,
    /// Physical row of the tracked entry when visible.
    pub tracked_entry_row: Option<u16>,
    /// Whether the final line is replaceable.
    pub replaceable_last_line: bool,
    /// Byte offset of replaceable content.
    pub replaceable_start: usize,
    /// First row occupied by replaceable content.
    pub replaceable_row: u16,
    /// Whether this selection should be logged.
    pub trace_transcript_frame: bool,
    /// Visible row budget attached to the last selection trace.
    pub trace_visible_rows: u16,
    /// Measured history retained for resize projection.
    pub measured_history_origin: Option<MeasuredHistoryOrigin>,
    /// Whether retained measured history was consumed.
    pub measured_history_origin_consumed: bool,
    /// Source of the selected resize target.
    pub measured_resize_target_provenance: MeasuredResizeTargetProvenance,
    /// Boundaries that prevent premature terminal-history release.
    pub finality_candidates: Candidates,
    /// Provenance attached to physical rows.
    pub row_provenance: Vec<RowProvenance>,
    /// Calculated cursor.
    pub cursor: ViewportCursor,
}

impl PreparedTranscriptSurfacePaint {
    /// Returns the source visible lines.
    #[must_use]
    pub fn source_visible_lines(&self) -> Vec<VisibleTranscriptLine<'_>> {
        self.visible_lines.iter().map(PreparedVisibleLine::borrow).collect()
    }

    /// Returns visual rows for the current paint selection.
    #[must_use]
    pub fn visual_rows(&self) -> &[u16] {
        if self.use_selected {
            &self.selected_line_visual_rows
        } else {
            self.source_visual_rows()
        }
    }

    /// Returns source visual rows.
    #[must_use]
    pub fn source_visual_rows(&self) -> &[u16] {
        &self.line_visual_rows
    }

    /// Returns the total number of visual rows in the source.
    #[must_use]
    pub fn source_total_visual_rows(&self) -> u32 {
        self.source_visual_row_offsets
            .last()
            .copied()
            .unwrap_or_else(|| total_visual_rows(&self.line_visual_rows))
    }

    /// Returns the current source-relative visual offset.
    #[must_use]
    pub fn source_visual_offset(&self) -> u32 {
        self.source_visual_offset_for(self.selection)
    }

    /// Returns the source-relative visual offset of `selection`.
    #[must_use]
    pub fn source_visual_offset_for(&self, selection: ViewportSelection) -> u32 {
        if !selection.split_active
            && self.source_visual_row_offsets.len() == self.source_visual_rows().len() + 1
            && selection.start_line < self.source_visual_row_offsets.len()
        {
            return self.source_visual_row_offsets[selection.start_line]
                .saturating_add(u32::from(selection.partial_skip_rows));
        }
        visual_offset_for_selection(self.source_visual_rows(), selection)
    }

    /// Returns provenance for the current paint selection.
    #[must_use]
    pub fn line_provenance(&self) -> &[LineProvenance] {
        if self.use_selected {
            &self.selected_line_provenance
        } else {
            &self.line_provenance
        }
    }

    /// Returns provenance for a physical row.
    #[must_use]
    pub fn row_provenance(&self, row: u16) -> Option<LineProvenance> {
        self.row_provenance
            .iter()
            .find(|item| item.row == row)
            .map(|item| item.source)
    }

    /// Returns the solved projection area.
    #[must_use]
    pub fn projection_area(&self) -> FrameRect {
        if !self.projection_area.is_empty() {
            return self.projection_area;
        }
        if self.selection.top_row == 0 || self.selection.bottom_row < self.selection.top_row {
            FrameRect::empty()
        } else {
            FrameRect {
                top: self.selection.top_row,
                bottom: self.selection.bottom_row,
            }
        }
    }

    fn current_visible_lines(&self) -> Vec<VisibleTranscriptLine<'_>> {
        let source = if self.use_selected {
            &self.selected_visible_lines
        } else {
            &self.visible_lines
        };
        source.iter().map(PreparedVisibleLine::borrow).collect()
    }

    fn source_batch(&self) -> (TranscriptBuffer<'_>, Vec<VisibleTranscriptLine<'_>>) {
        (
            TranscriptBuffer { bytes: &self.bytes },
            self.visible_lines.iter().map(PreparedVisibleLine::borrow).collect(),
        )
    }
}

/// Previews transcript flow using the detached source preparation pass.
#[must_use]
pub fn preview_transcript_flow(state: &impl TranscriptPreparationState) -> crate::frame_layout::TranscriptFlowPreview {
    prepare_transcript_source(state, None).preview
}

/// Prepares the ordinary transcript for an explicit frame area.
#[must_use]
pub fn prepare_transcript_surface_paint_for_area(
    state: &impl TranscriptPreparationState,
    area: FrameRect,
) -> PreparedTranscriptSurfacePaint {
    let layout = layout_for_area(state.columns(), area);
    let mut host = StatePaintHost { state, layout };
    prepare_transcript_surface_paint_with_owned_source(&mut host, 0, Some(area), None)
}

/// Prepares the ordinary transcript for an explicit frame area while tracking an entry.
#[must_use]
pub fn prepare_transcript_surface_paint_for_area_tracking_entry(
    host: &mut impl TranscriptPaintHost,
    area: FrameRect,
    entry_id: Option<u32>,
) -> PreparedTranscriptSurfacePaint {
    prepare_transcript_surface_paint_with_owned_source(host, 0, Some(area), entry_id)
}

fn prepare_transcript_surface_paint_with_owned_source(
    host: &mut impl TranscriptPaintHost,
    bottom_reserved_rows: u16,
    solved_area: Option<FrameRect>,
    tracked_entry_id: Option<u32>,
) -> PreparedTranscriptSurfacePaint {
    let source = prepare_transcript_source(host, tracked_entry_id);
    settled(prepare_transcript_surface_paint_internal(
        host,
        bottom_reserved_rows,
        solved_area,
        &source,
        true,
        false,
        ResizeHistoryPolicy::Apply,
        TailProjection,
    ))
}

/// Prepares a detached transcript source for an explicit frame area.
#[must_use]
pub fn prepare_transcript_surface_paint_from_source_for_area(
    state: &impl TranscriptPreparationState,
    source: &TranscriptPreparationSource,
    area: FrameRect,
) -> PreparedTranscriptSurfacePaint {
    let layout = layout_for_area(state.columns(), area);
    let mut host = StatePaintHost { state, layout };
    settled(prepare_transcript_surface_paint_internal(
        &mut host,
        0,
        Some(area),
        source,
        false,
        false,
        ResizeHistoryPolicy::Apply,
        TailProjection,
    ))
}

/// Prepares a detached transcript source without applying resize-history offsets.
#[must_use]
pub fn prepare_preselected_transcript_surface_paint_from_source_for_area(
    host: &mut impl TranscriptPaintHost,
    source: &TranscriptPreparationSource,
    area: FrameRect,
) -> PreparedTranscriptSurfacePaint {
    settled(prepare_transcript_surface_paint_internal(
        host,
        0,
        Some(area),
        source,
        false,
        false,
        ResizeHistoryPolicy::Skip,
        TailProjection,
    ))
}

/// Prepares the full transcript pinned to `visual_offset` for an explicit area.
pub fn prepare_indexed_full_transcript_surface_paint_for_area(
    host: &mut impl TranscriptPaintHost,
    source: &TranscriptPreparationSource,
    area: FrameRect,
    visual_offset: u32,
) -> Result<PreparedTranscriptSurfacePaint, TranscriptPainterError> {
    prepare_transcript_surface_paint_internal(
        host,
        0,
        Some(area),
        source,
        false,
        false,
        ResizeHistoryPolicy::Skip,
        IndexedProjection(visual_offset),
    )
}

/// Prepares a detached transcript source for a frame, optionally rebasing history.
#[must_use]
pub fn prepare_transcript_surface_paint_from_source_for_frame(
    host: &mut impl TranscriptPaintHost,
    source: &TranscriptPreparationSource,
    area: FrameRect,
    allow_projection_rebase: bool,
) -> PreparedTranscriptSurfacePaint {
    settled(prepare_transcript_surface_paint_internal(
        host,
        0,
        Some(area),
        source,
        false,
        allow_projection_rebase,
        ResizeHistoryPolicy::Apply,
        TailProjection,
    ))
}

fn layout_for_area(cols: u16, area: FrameRect) -> Layout {
    let rows = area.bottom.max(1);
    Layout::from_geometry(rows, cols, rows, rows, rows, rows, rows)
}

fn empty_viewport_selection(top: u16, bottom: u16, replaceable_row: u16) -> ViewportSelection {
    ViewportSelection {
        top_row: top,
        bottom_row: if bottom >= top { bottom } else { top },
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 0,
        last_visible_row: 0,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: replaceable_row,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    }
}

fn command_output_stream(stream: Stream) -> CommandOutputStream {
    match stream {
        Stream::Stdout => CommandOutputStream::Stdout,
        Stream::Stderr => CommandOutputStream::Stderr,
    }
}

fn record_pre_frame_transcript_invalidation(
    host: &mut impl TranscriptPaintHost,
    reason: FrameInvalidationReason,
    top: u16,
    bottom: u16,
) {
    if top == 0 || bottom == 0 || bottom < top {
        return;
    }
    let _ = host.record_frame_invalidation(FrameInvalidationRange { reason, top, bottom });
}

fn compact_after_collapsed_resize(host: &mut impl TranscriptPaintHost) {
    if !host.pending_scroll_compact() {
        return;
    }
    host.set_pending_scroll_compact(false);
    if host.owned_top_row() <= 1 {
        return;
    }
    host.set_owned_top_row(1);
    host.set_viewport_top_row(1);
    host.set_cursor_row(1);
    host.set_cursor_col(1);
    record_pre_frame_transcript_invalidation(host, FrameInvalidationReason::ViewportReanchor, 1, host.layout().rows());
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct MeasuredEndpointMapping {
    visual_offset: Option<u32>,
    start_flow_offset: Option<usize>,
}

fn map_measured_endpoint_target(
    prepared: &mut PreparedTranscriptSurfacePaint,
    cols: u16,
    endpoint: MeasuredHistoryEndpoint,
) -> MeasuredEndpointMapping {
    if let Some(origin) = &mut prepared.measured_history_origin {
        origin.endpoint = Some(endpoint);
    }
    let (transcript, lines) = prepared.source_batch();
    let Some(projection) = visual_projection_for_flow_offset(
        VisibleTranscriptBatch {
            transcript,
            lines: &lines,
        },
        prepared.source_visual_rows(),
        cols,
        endpoint.flow_offset,
    ) else {
        return MeasuredEndpointMapping::default();
    };
    MeasuredEndpointMapping {
        visual_offset: Some(projection.visual_offset),
        start_flow_offset: (!projection.exact).then_some(endpoint.flow_offset),
    }
}

fn resolve_resize_history_target(
    host: &mut impl TranscriptPaintHost,
    prepared: &mut PreparedTranscriptSurfacePaint,
    transcript_bytes: &[u8],
    source: &TranscriptPreparationSource,
    start_flow_offset: &mut Option<usize>,
) -> Option<u32> {
    let row_delta = host.resize_history_row_delta()?;
    let committed_layout = host.committed_frame_layout();
    let mut committed_offset = 0_u32;
    let mut exact_measured_target = None;
    let origin_projection = host.measured_history_origin_for_flow(transcript_bytes);
    let recovery = match host.measured_resize_projection_for_flow(transcript_bytes) {
        Some(MeasuredResizeProjection::Recovering {
            accepted_visual_offset,
            source_cols,
        }) => Some((accepted_visual_offset, source_cols)),
        Some(MeasuredResizeProjection::Stable) | None => None,
    };

    if let Some(stable) = host.stable_transcript_projection_for_flow(transcript_bytes) {
        prepared.measured_resize_target_provenance = MeasuredResizeTargetProvenance::Stable;
        if !stable.selection.split_active {
            committed_offset = prepared.source_visual_offset_for(stable.selection);
        }
        if row_delta > 0 && committed_layout.terminal_cols > 0 {
            prepared.measured_history_origin = Some(MeasuredHistoryOrigin {
                source_cols: committed_layout.terminal_cols,
                source_visual_offset: stable.visual_offset,
                endpoint: None,
            });
            if !stable.selection.split_active {
                let (transcript, lines) = prepared.source_batch();
                if let Some(endpoint) = advance_measured_history_endpoint(
                    VisibleTranscriptBatch {
                        transcript,
                        lines: &lines,
                    },
                    stable.selection,
                    committed_layout.terminal_cols,
                    host.layout().cols(),
                    row_delta as u32,
                ) {
                    let mapping = map_measured_endpoint_target(prepared, host.layout().cols(), endpoint);
                    exact_measured_target = mapping.visual_offset;
                    if mapping.start_flow_offset.is_some() {
                        *start_flow_offset = mapping.start_flow_offset;
                    }
                }
            }
        } else if row_delta < 0 {
            prepared.measured_history_origin_consumed = true;
            if let Some(origin) = stable.measured_history_origin
                && !stable.selection.split_active
                && let Some(endpoint) = origin.endpoint
            {
                let (transcript, lines) = prepared.source_batch();
                if let Some(flow_offset) = rewind_measured_history_endpoint(
                    VisibleTranscriptBatch {
                        transcript,
                        lines: &lines,
                    },
                    endpoint,
                    host.layout().cols(),
                    row_delta.unsigned_abs(),
                ) {
                    exact_measured_target = visual_offset_for_exact_flow_offset(
                        VisibleTranscriptBatch {
                            transcript,
                            lines: &lines,
                        },
                        prepared.source_visual_rows(),
                        host.layout().cols(),
                        flow_offset,
                    );
                }
            }
        }
    }

    if let Some((accepted_visual_offset, recovery_source_cols)) = recovery {
        if row_delta > 0 {
            prepared.measured_history_origin = Some(MeasuredHistoryOrigin {
                source_cols: recovery_source_cols,
                source_visual_offset: accepted_visual_offset,
                endpoint: None,
            });
            let (transcript, lines) = prepared.source_batch();
            if let Some(endpoint) = advance_measured_history_visual_offset(
                VisibleTranscriptBatch {
                    transcript,
                    lines: &lines,
                },
                recovery_source_cols,
                host.layout().cols(),
                accepted_visual_offset,
                row_delta as u32,
            ) {
                let mapping = map_measured_endpoint_target(prepared, host.layout().cols(), endpoint);
                exact_measured_target = mapping.visual_offset;
                if mapping.start_flow_offset.is_some() {
                    *start_flow_offset = mapping.start_flow_offset;
                }
            }
        }

        if exact_measured_target.is_none() {
            let (transcript, lines) = prepared.source_batch();
            let batch = VisibleTranscriptBatch {
                transcript,
                lines: &lines,
            };
            if let Some(flow_offset) =
                measured_history_flow_offset_for_visual_offset(batch, recovery_source_cols, accepted_visual_offset)
                && let Some(mapped_offset) = visual_offset_for_exact_flow_offset(
                    batch,
                    prepared.source_visual_rows(),
                    host.layout().cols(),
                    flow_offset,
                )
            {
                committed_offset = mapped_offset;
            }
        }
        if exact_measured_target.is_some() || committed_offset != 0 || accepted_visual_offset == 0 {
            prepared.measured_resize_target_provenance = MeasuredResizeTargetProvenance::Recovering;
        }
    }

    if row_delta == 0
        && let Some(projection) = origin_projection
        && host.layout().cols() == projection.origin.source_cols
        && host.layout().cols() > projection.current_cols
    {
        prepared.measured_history_origin_consumed = true;
        return (projection.origin.source_visual_offset <= prepared.source_total_visual_rows())
            .then_some(projection.origin.source_visual_offset);
    }
    if recovery.is_some() && prepared.measured_resize_target_provenance != MeasuredResizeTargetProvenance::Recovering {
        return None;
    }
    let measured_target = exact_measured_target.unwrap_or_else(|| offset_by_signed_rows(committed_offset, row_delta));
    Some(preserve_welcome_replay_boundary(
        measured_target,
        row_delta,
        source.welcome_boundary,
        prepared.source_visual_rows(),
    ))
}

/// The viewport a prepared paint settles on.
///
/// A window per caller keeps the refusal on the only path that can raise it: [`TailProjection`] cannot fail, and its [`ProjectionWindow::Refusal`] is uninhabited to say so.
trait ProjectionWindow {
    /// Why this window could not be met.
    type Refusal;

    /// Projects `prepared` onto this window, reporting what the viewport owes it.
    fn project(
        self,
        prepared: &mut PreparedTranscriptSurfacePaint,
        cols: u16,
        visible_rows: u16,
    ) -> Result<Option<ForcedProjection>, Self::Refusal>;
}

/// The viewport the transcript's own scroll state selects.
struct TailProjection;

/// A viewport pinned to an explicit visual offset into the full transcript.
struct IndexedProjection(u32);

/// What a forced window leaves for the viewport selection to adopt.
struct ForcedProjection {
    start: VisualRowPosition,
    line_count: usize,
}

impl ProjectionWindow for TailProjection {
    type Refusal = Infallible;

    fn project(
        self,
        _prepared: &mut PreparedTranscriptSurfacePaint,
        _cols: u16,
        _visible_rows: u16,
    ) -> Result<Option<ForcedProjection>, Self::Refusal> {
        Ok(None)
    }
}

impl ProjectionWindow for IndexedProjection {
    type Refusal = TranscriptPainterError;

    fn project(
        self,
        prepared: &mut PreparedTranscriptSurfacePaint,
        cols: u16,
        visible_rows: u16,
    ) -> Result<Option<ForcedProjection>, Self::Refusal> {
        let Self(visual_offset) = self;
        let remaining = projection_remaining_visual_rows(prepared, visual_offset)
            .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
        let rows = u16::try_from(remaining).unwrap_or(u16::MAX).min(visible_rows);
        if rows == 0 {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        let start = source_start_position(prepared, visual_offset)
            .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
        let boundary = prepared_projection_boundary(prepared, cols, visual_offset + u32::from(rows))
            .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
        replace_prepared_projection_resume_bytes(prepared, cols, visual_offset)?;
        prepared.projection_visual_rows = Some(rows);
        prepared.projection_ends_with_newline = Some(boundary.line_terminated);
        Ok(Some(ForcedProjection {
            start,
            line_count: prepared.visible_lines.len(),
        }))
    }
}

/// Unwraps an outcome whose error cannot be constructed.
fn settled<T>(outcome: Result<T, Infallible>) -> T {
    match outcome {
        Ok(value) => value,
        Err(refusal) => match refusal {},
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_transcript_surface_paint_internal<W: ProjectionWindow>(
    host: &mut impl TranscriptPaintHost,
    bottom_reserved_rows: u16,
    solved_area: Option<FrameRect>,
    source: &TranscriptPreparationSource,
    commit_runtime_state: bool,
    allow_projection_rebase: bool,
    resize_history_policy: ResizeHistoryPolicy,
    window: W,
) -> Result<PreparedTranscriptSurfacePaint, W::Refusal> {
    if commit_runtime_state {
        host.ensure_paint_reservation();
    }

    let tracked_entry_id = source.tracked_entry_id;
    let tracked_entry_start_line = source.tracked_entry_start_line;
    let transcript_bytes = source.bytes.as_slice();
    let effective_replaceable_last_line = source.replaceable_last_line;
    let effective_replaceable_start = source.replaceable_start;
    let effective_replaceable_row = source.replaceable_row;

    let initial_top = solved_area.map_or_else(
        || host.viewport_top_row().max(1).max(host.owned_top_row()),
        |area| area.top,
    );
    let max_reserved = host.layout().content_bottom().saturating_sub(1);
    let reserved_bottom_rows = if solved_area.is_some() {
        0
    } else {
        bottom_reserved_rows.min(max_reserved)
    };
    let reserved_bottom = solved_area.map_or_else(
        || host.layout().content_bottom().saturating_sub(reserved_bottom_rows),
        |area| area.bottom.min(host.layout().rows()),
    );
    let mut top_row = initial_top;
    let bottom_row = reserved_bottom;
    let empty_selection = empty_viewport_selection(initial_top, bottom_row, effective_replaceable_row);
    let empty_cursor = ViewportCursor {
        row: empty_selection.top_row,
        col: 1,
        replaceable_row: effective_replaceable_row,
    };

    if transcript_bytes.is_empty() {
        if commit_runtime_state {
            host.set_last_paint_bottom_reserved_rows(0);
            if solved_area.is_none() {
                host.clear_last_visible_transcript();
            }
        }
        return Ok(PreparedTranscriptSurfacePaint {
            bytes: Vec::new(),
            visible_lines: Vec::new(),
            line_visual_rows: Vec::new(),
            line_provenance: Vec::new(),
            source_visual_row_offsets: Vec::new(),
            selected_visible_lines: Vec::new(),
            selected_line_visual_rows: Vec::new(),
            selected_line_provenance: Vec::new(),
            use_selected: false,
            selection: empty_selection,
            projection_area: if bottom_row >= initial_top {
                FrameRect {
                    top: initial_top,
                    bottom: bottom_row,
                }
            } else {
                FrameRect::empty()
            },
            projection_visual_rows: None,
            projection_ends_with_newline: None,
            projection_cursor: None,
            projection_resume_bytes: Vec::new(),
            projection_resume_flow_offset: None,
            projection_resume_cursor_col: 1,
            projection_resume_pending_wrap: false,
            projection_start_flow_offset: None,
            total_lines: 0,
            transcript_ends_with_newline: false,
            bottom_reserved_rows: reserved_bottom_rows,
            tracked_entry_id,
            tracked_entry_row: None,
            replaceable_last_line: effective_replaceable_last_line,
            replaceable_start: effective_replaceable_start,
            replaceable_row: effective_replaceable_row,
            trace_transcript_frame: false,
            trace_visible_rows: 0,
            measured_history_origin: None,
            measured_history_origin_consumed: false,
            measured_resize_target_provenance: MeasuredResizeTargetProvenance::None,
            finality_candidates: source.finality.clone(),
            row_provenance: Vec::new(),
            cursor: empty_cursor,
        });
    }

    let paint_entry_len = if commit_runtime_state { host.begin_paint() } else { 0 };

    let mut prepared = PreparedTranscriptSurfacePaint {
        bytes: source.bytes.clone(),
        visible_lines: Vec::new(),
        line_visual_rows: Vec::new(),
        line_provenance: Vec::new(),
        source_visual_row_offsets: Vec::new(),
        selected_visible_lines: Vec::new(),
        selected_line_visual_rows: Vec::new(),
        selected_line_provenance: Vec::new(),
        use_selected: false,
        selection: empty_selection,
        projection_area: FrameRect::empty(),
        projection_visual_rows: None,
        projection_ends_with_newline: None,
        projection_cursor: None,
        projection_resume_bytes: Vec::new(),
        projection_resume_flow_offset: None,
        projection_resume_cursor_col: 1,
        projection_resume_pending_wrap: false,
        projection_start_flow_offset: None,
        total_lines: 0,
        transcript_ends_with_newline: false,
        bottom_reserved_rows: reserved_bottom_rows,
        tracked_entry_id,
        tracked_entry_row: None,
        replaceable_last_line: effective_replaceable_last_line,
        replaceable_start: effective_replaceable_start,
        replaceable_row: effective_replaceable_row,
        trace_transcript_frame: false,
        trace_visible_rows: 0,
        measured_history_origin: None,
        measured_history_origin_consumed: false,
        measured_resize_target_provenance: MeasuredResizeTargetProvenance::None,
        finality_candidates: source.finality.clone(),
        row_provenance: Vec::new(),
        cursor: empty_cursor,
    };

    let hard_lines = if source.hard_line_starts.is_empty() {
        build_hard_line_starts(&prepared.bytes)
    } else {
        HardLineStarts {
            starts: source.hard_line_starts.clone(),
            ends_with_newline: source.hard_lines_end_with_newline,
        }
    };

    if solved_area.is_none() && commit_runtime_state {
        host.set_last_paint_bottom_reserved_rows(reserved_bottom_rows);
    }
    if bottom_row < top_row {
        if commit_runtime_state {
            host.set_pending_scroll_compact(true);
        }
        if solved_area.is_none() {
            compact_after_collapsed_resize(host);
            top_row = host.viewport_top_row().max(1).max(host.owned_top_row());
        }
        if bottom_row < top_row {
            if commit_runtime_state {
                host.end_paint(paint_entry_len);
            }
            return Ok(prepared);
        }
    }
    if solved_area.is_none() {
        compact_after_collapsed_resize(host);
        top_row = host.viewport_top_row().max(1).max(host.owned_top_row());
    }
    prepared.projection_area = FrameRect {
        top: top_row,
        bottom: bottom_row,
    };

    let transcript_line_count = hard_lines.len();
    let expand_folded_summaries = !commit_runtime_state || source.recorded_entries_authoritative;
    let total_lines = if expand_folded_summaries {
        visible_transcript_line_count_from_source(host, transcript_line_count, &source.folded_summary_indices)
    } else {
        transcript_line_count
    };
    let mut visible_rows = bottom_row.saturating_sub(top_row).saturating_add(1);
    let capture_line_provenance = !source.line_provenance.is_empty();
    let mut repl_line_idx = total_lines;
    let mut tracked_visible_line = None;
    let precomputed_plain_lines = !effective_replaceable_last_line
        && tracked_entry_start_line.is_none()
        && total_lines == transcript_line_count
        && source.transcript_visible_lines.len() == transcript_line_count
        && source.transcript_line_visual_rows.len() == transcript_line_count
        && (!capture_line_provenance || source.line_provenance.len() == transcript_line_count);
    if precomputed_plain_lines {
        prepared.visible_lines = source
            .transcript_visible_lines
            .iter()
            .copied()
            .map(PreparedVisibleLine::from_visible)
            .collect();
        prepared.line_visual_rows = source.transcript_line_visual_rows.clone();
        prepared.line_provenance = source.line_provenance.clone();
        prepared.source_visual_row_offsets = source.transcript_visual_row_offsets.clone();
    } else {
        prepared.visible_lines.reserve(total_lines);
        prepared.line_visual_rows.reserve(total_lines);
        if capture_line_provenance {
            prepared.line_provenance.reserve(total_lines);
        }
        for transcript_index in 0..transcript_line_count {
            if tracked_entry_start_line == Some(transcript_index) {
                tracked_visible_line = Some(prepared.visible_lines.len());
            }
            let matched_block = if expand_folded_summaries {
                folded_block_at_transcript_line(host, &source.folded_summary_indices, transcript_index)
            } else {
                None
            };
            if let Some(block) = matched_block {
                let effective_cols = if host.layout().cols() > 2 {
                    host.layout().cols() - 2
                } else {
                    host.layout().cols()
                };
                for line in &block.lines {
                    let trimmed = strip_trailing_newline(&line.text);
                    prepared.visible_lines.push(PreparedVisibleLine::Folded {
                        text: line.text.clone(),
                        stream: command_output_stream(line.stream),
                    });
                    prepared
                        .line_visual_rows
                        .push(visual_rows_for_line(trimmed, effective_cols));
                    if capture_line_provenance {
                        prepared.line_provenance.push(LineProvenance::FoldedCommandOutput {
                            entry_id: block.summary_entry_id,
                            stream: command_output_stream(line.stream),
                        });
                    }
                }
                continue;
            }

            let line_ref = hard_line_ref_at(&hard_lines, prepared.bytes.len(), transcript_index);
            let text = line_ref.resolve(&prepared.bytes);
            let visual_rows = if source.transcript_line_visual_rows.len() == transcript_line_count {
                source.transcript_line_visual_rows[transcript_index]
            } else {
                visual_rows_for_line(text, host.layout().cols())
            };
            let visible_index = prepared.visible_lines.len();
            prepared
                .visible_lines
                .push(PreparedVisibleLine::from_visible(visible_from_transcript(line_ref)));
            prepared.line_visual_rows.push(visual_rows);
            if capture_line_provenance {
                prepared.line_provenance.push(
                    source
                        .line_provenance
                        .get(transcript_index)
                        .copied()
                        .unwrap_or(LineProvenance::Unattributed),
                );
            }
            if effective_replaceable_last_line && hard_lines.starts[transcript_index] <= effective_replaceable_start {
                repl_line_idx = visible_index;
            }
        }
    }

    let selection_result = build_viewport_selection(BuildInput {
        top_row,
        bottom_row,
        line_visual_rows: prepared.source_visual_rows(),
        visible_rows,
        welcome_cut_line: source.welcome_cut_line,
        replaceable_line_index: repl_line_idx,
        tail_kind: source.tail_kind,
    });
    let mut viewport_selection_snapshot = selection_result.selection;
    let mut rows_budget = selection_result.rows_budget_unused;
    let mut measured_start_flow_offset = None;
    let resize_history_target = match resize_history_policy {
        ResizeHistoryPolicy::Apply => resolve_resize_history_target(
            host,
            &mut prepared,
            transcript_bytes,
            source,
            &mut measured_start_flow_offset,
        ),
        ResizeHistoryPolicy::Skip => None,
    };
    if let Some(target_offset) = resize_history_target
        && apply_resize_history_offset(
            &mut viewport_selection_snapshot,
            prepared.source_visual_rows(),
            target_offset,
        )
    {
        rows_budget =
            unused_rows_for_selection(prepared.source_visual_rows(), viewport_selection_snapshot, visible_rows);
    }
    if let Some(flow_offset) = measured_start_flow_offset {
        prepared.projection_start_flow_offset = Some(flow_offset);
        let _ = replace_prepared_projection_resume_bytes_for_flow_offset(
            &mut prepared,
            host.layout().cols(),
            Some(flow_offset),
        );
    }
    if !viewport_selection_snapshot.split_active
        && host.resize_history_row_delta().is_none()
        && host.committed_frame_layout().terminal_cols == host.layout().cols()
        && let Some(stable) = host.stable_transcript_projection_for_flow(transcript_bytes)
    {
        let exact_history_reflow = stable.flow_unchanged
            && stable.measured_history_origin.is_some()
            && stable.visual_offset == stable.history_visual_offset;
        let settled_history_reflow = stable.flow_unchanged
            && stable.visual_offset == stable.history_visual_offset
            && source.tail_kind != Some(TranscriptBlockKind::AssistantTurn);
        let resize_anchored_cancel_growth = !stable.flow_unchanged
            && host.resize_bottom_anchor_pending()
            && source.tail_kind == Some(TranscriptBlockKind::CancelNotice);
        let repaint_required = host.attempt_has_invalidations();
        let invalidation_allows_preservation = !repaint_required || settled_history_reflow;
        let next_offset = prepared.source_visual_offset_for(viewport_selection_snapshot);
        if allow_projection_rebase
            && !stable.flow_unchanged
            && host.committed_frame_layout().terminal_rows == host.layout().rows()
            && invalidation_allows_preservation
            && next_offset < stable.history_visual_offset
        {
            set_selection_visual_offset(
                &mut viewport_selection_snapshot,
                prepared.source_visual_rows(),
                stable.history_visual_offset,
            );
            rows_budget =
                unused_rows_for_selection(prepared.source_visual_rows(), viewport_selection_snapshot, visible_rows);
        }
        if resize_anchored_cancel_growth && rows_budget > 0 && rows_budget < visible_rows {
            top_row += rows_budget;
            visible_rows -= rows_budget;
            prepared.projection_area.top = top_row;
            viewport_selection_snapshot.top_row = top_row;
        }
        if invalidation_allows_preservation
            && (!allow_projection_rebase || exact_history_reflow || settled_history_reflow)
        {
            let committed = stable.selection;
            if !committed.split_active
                && committed.start_line < viewport_selection_snapshot.line_count
                && next_offset < stable.visual_offset
            {
                viewport_selection_snapshot.start_line = committed.start_line;
                viewport_selection_snapshot.partial_skip_rows = committed.partial_skip_rows;
                let stable_occupied_rows = stable
                    .occupied_last_row
                    .saturating_sub(stable.selection.top_row)
                    .saturating_add(1);
                let align_stable_cancel_to_bottom = (repaint_required || stable.occupied_last_row == bottom_row)
                    && settled_history_reflow
                    && source.tail_kind == Some(TranscriptBlockKind::CancelNotice)
                    && stable_occupied_rows > 0
                    && stable_occupied_rows < visible_rows;
                if align_stable_cancel_to_bottom {
                    top_row = bottom_row - stable_occupied_rows + 1;
                    visible_rows = stable_occupied_rows;
                    prepared.projection_area.top = top_row;
                    viewport_selection_snapshot.top_row = top_row;
                }
            }
        }
    }
    if let Some(request) = host.tail_viewport_request() {
        let resolution = resolve_tail_offset(TailOffsetRequest {
            total_rows: prepared.source_total_visual_rows(),
            visible_rows,
            policy: request,
        });
        set_selection_visual_offset(
            &mut viewport_selection_snapshot,
            prepared.source_visual_rows(),
            resolution.start_visual_row,
        );
        host.set_tail_viewport_resolution(resolution);
    }
    if let Some(forced) = window.project(&mut prepared, host.layout().cols(), visible_rows)? {
        viewport_selection_snapshot.start_line = forced.start.line;
        viewport_selection_snapshot.partial_skip_rows = forced.start.intra_line_rows;
        viewport_selection_snapshot.line_count = forced.line_count;
        viewport_selection_snapshot.last_visible_row = 0;
        viewport_selection_snapshot.last_visible_row_blank = false;
        viewport_selection_snapshot.replaceable_start_row = top_row;
    }
    let start_line = viewport_selection_snapshot.start_line;
    let partial_skip_rows = viewport_selection_snapshot.partial_skip_rows;
    let render_total_lines = viewport_selection_snapshot.line_count;

    if viewport_selection_snapshot.split_active {
        prepared.selected_visible_lines.reserve(render_total_lines);
        prepared.selected_line_visual_rows.reserve(render_total_lines);
        if capture_line_provenance {
            prepared.selected_line_provenance.reserve(render_total_lines);
        }
        for selected_index in 0..render_total_lines {
            let Some(source_index) = selected_source_line_index(viewport_selection_snapshot, selected_index) else {
                break;
            };
            prepared
                .selected_visible_lines
                .push(prepared.visible_lines[source_index].clone());
            prepared
                .selected_line_visual_rows
                .push(prepared.source_visual_rows()[source_index]);
            if capture_line_provenance {
                prepared
                    .selected_line_provenance
                    .push(prepared.line_provenance()[source_index]);
            }
        }
        prepared.use_selected = true;
    }

    let mut log_frame = false;
    let transcript_entries = host.entries().len();
    if let Some(trace) = host.paint_trace_mut() {
        log_frame = !trace.transcript_initialized
            || trace.transcript_top != top_row
            || trace.transcript_bottom != bottom_row
            || trace.transcript_start_line != start_line
            || trace.transcript_total_lines != render_total_lines
            || trace.transcript_visible_rows != visible_rows
            || trace.transcript_partial_skip_rows != partial_skip_rows
            || trace.transcript_entries != transcript_entries;
        if commit_runtime_state {
            trace.transcript_initialized = true;
            trace.transcript_top = top_row;
            trace.transcript_bottom = bottom_row;
            trace.transcript_start_line = start_line;
            trace.transcript_total_lines = render_total_lines;
            trace.transcript_visible_rows = visible_rows;
            trace.transcript_partial_skip_rows = partial_skip_rows;
            trace.transcript_entries = transcript_entries;
            trace.transcript_log_frame = log_frame;
        }
    }
    prepared.trace_transcript_frame = log_frame;
    prepared.trace_visible_rows = visible_rows;

    if commit_runtime_state && solved_area.is_none() {
        host.reset_cursor_tracking();
        host.set_cursor_row(top_row);
    }

    prepared.selection = viewport_selection_snapshot;
    prepared.total_lines = render_total_lines;
    prepared.transcript_ends_with_newline = hard_lines.ends_with_newline;
    refresh_prepared_transcript_state(host.layout().cols(), &mut prepared);
    if commit_runtime_state {
        host.commit_prepared_viewport(&prepared);
    }
    if let Some(line_index) = tracked_visible_line {
        prepared.tracked_entry_row = row_for_visible_line_index(
            prepared.selection,
            prepared.source_visual_rows(),
            line_index,
            prepared.selection.bottom_row,
        );
    }
    if commit_runtime_state {
        host.end_paint(paint_entry_len);
    }
    Ok(prepared)
}

fn refresh_prepared_transcript_state(cols: u16, prepared: &mut PreparedTranscriptSurfacePaint) {
    if prepared.total_lines == 0 {
        return;
    }
    let lines = prepared.current_visible_lines();
    let context = TranscriptPaintContext {
        layout: Layout::from_geometry(
            prepared.projection_area.bottom.max(1),
            cols,
            prepared.projection_area.bottom.max(1),
            prepared.projection_area.bottom.max(1),
            prepared.projection_area.bottom.max(1),
            prepared.projection_area.bottom.max(1),
            prepared.projection_area.bottom.max(1),
        ),
        replaceable_last_line: prepared.replaceable_last_line,
        replaceable_start: prepared.replaceable_start,
        replaceable_row: prepared.replaceable_row,
    };
    let visual_rows = prepared.visual_rows().to_vec();
    let rendered = render_transcript_rows(
        context,
        VisibleTranscriptBatch {
            transcript: TranscriptBuffer { bytes: &prepared.bytes },
            lines: &lines,
        },
        &visual_rows,
        prepared.total_lines,
        prepared.selection.start_line,
        prepared.selection.partial_skip_rows,
        prepared.selection.top_row,
        prepared.selection.bottom_row,
        prepared.projection_visual_rows,
        &prepared.projection_resume_bytes,
        prepared.projection_start_flow_offset,
    );
    apply_rendered_rows_to_selection(&mut prepared.selection, &rendered);
    prepared.row_provenance = rendered
        .rows
        .iter()
        .flat_map(|row| {
            let source = prepared
                .line_provenance()
                .get(row.line_index)
                .copied()
                .unwrap_or(LineProvenance::Unattributed);
            (0..row.rows_painted).map(move |offset| RowProvenance {
                row: row.row + offset,
                source,
            })
        })
        .collect();
    prepared.cursor = calculate_viewport_cursor(
        context,
        prepared.total_lines,
        prepared.selection.start_line,
        &rendered,
        prepared
            .projection_ends_with_newline
            .unwrap_or(prepared.transcript_ends_with_newline),
    );
}

/// Reprojects a prepared transcript at a visual offset that fits in `area`.
pub fn reproject_prepared_transcript_for_visual_offset(
    layout: Layout,
    prepared: &mut PreparedTranscriptSurfacePaint,
    area: FrameRect,
    visual_offset: u32,
) -> Result<(), TranscriptPainterError> {
    validate_projection_area(layout, area)?;
    if projection_remaining_visual_rows(prepared, visual_offset).is_none_or(|rows| rows > u32::from(area.height())) {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    replace_prepared_projection_resume_bytes(prepared, layout.cols(), visual_offset)?;
    let start =
        source_start_position(prepared, visual_offset).ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
    prepared.projection_area = area;
    prepared.projection_visual_rows = None;
    prepared.projection_ends_with_newline = None;
    prepared.projection_cursor = None;
    prepared.selection.top_row = area.top;
    prepared.selection.bottom_row = area.bottom;
    prepared.selection.start_line = start.line;
    prepared.selection.partial_skip_rows = start.intra_line_rows;
    refresh_prepared_transcript_state(layout.cols(), prepared);
    Ok(())
}

/// Result of staging one bounded transcript projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreparedTranscriptProjection {
    /// Exact source byte at the projection end, when available.
    pub flow_end: Option<usize>,
}

/// Returns whether a staged projection can identify its exact source endpoint.
#[must_use]
pub fn prepared_transcript_staged_flow_end_exactness(
    prepared: &PreparedTranscriptSurfacePaint,
    cols: u16,
    area: FrameRect,
    visual_offset: u32,
) -> Option<bool> {
    if area.is_empty() || area.top == 0 {
        return None;
    }
    let rows = projection_remaining_visual_rows(prepared, visual_offset)?;
    let projection_rows = rows.min(u32::from(area.height()));
    if projection_rows == 0 {
        return None;
    }
    prepared_projection_boundary(prepared, cols, visual_offset + projection_rows)
        .map(|boundary| boundary.flow_end.is_some())
}

/// Maps a source visual offset to an exact transcript byte offset.
#[must_use]
pub fn prepared_transcript_flow_offset_for_visual_offset(
    prepared: &PreparedTranscriptSurfacePaint,
    cols: u16,
    visual_offset: u32,
) -> Option<usize> {
    prepared_projection_boundary(prepared, cols, visual_offset)?.flow_end
}

/// Stages at most one area's rows beginning at `visual_offset`.
pub fn stage_prepared_transcript_for_visual_offset(
    layout: Layout,
    prepared: &mut PreparedTranscriptSurfacePaint,
    area: FrameRect,
    visual_offset: u32,
) -> Result<PreparedTranscriptProjection, TranscriptPainterError> {
    validate_projection_area(layout, area)?;
    let remaining = projection_remaining_visual_rows(prepared, visual_offset)
        .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
    let projection_rows = remaining.min(u32::from(area.height()));
    if projection_rows == 0 {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    let start = source_start_position(prepared, visual_offset)
        .filter(|position| position.line < prepared.line_visual_rows.len())
        .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
    let boundary = prepared_projection_boundary(prepared, layout.cols(), visual_offset + projection_rows)
        .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?;
    replace_prepared_projection_resume_bytes(prepared, layout.cols(), visual_offset)?;
    prepared.projection_area = area;
    prepared.projection_visual_rows =
        Some(u16::try_from(projection_rows).map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?);
    prepared.projection_ends_with_newline = Some(boundary.line_terminated);
    prepared.selection.top_row = area.top;
    prepared.selection.bottom_row = area.bottom;
    prepared.selection.start_line = start.line;
    prepared.selection.partial_skip_rows = start.intra_line_rows;
    prepared.selection.line_count = prepared.visible_lines.len();
    refresh_prepared_transcript_state(layout.cols(), prepared);
    if remaining > projection_rows && prepared.selection.last_visible_row < layout.rows() {
        let cursor = ViewportCursor {
            row: prepared.selection.last_visible_row + 1,
            col: 1,
            replaceable_row: prepared.cursor.replaceable_row,
        };
        prepared.cursor = cursor;
        prepared.projection_cursor = Some(cursor);
    }
    Ok(PreparedTranscriptProjection {
        flow_end: boundary.flow_end,
    })
}

/// Returns whether the remaining projection is taller than `area`.
#[must_use]
pub fn prepared_transcript_projection_exceeds_area(
    prepared: &PreparedTranscriptSurfacePaint,
    area: FrameRect,
    visual_offset: u32,
) -> bool {
    !area.is_empty()
        && projection_remaining_visual_rows(prepared, visual_offset).is_some_and(|rows| rows > u32::from(area.height()))
}

/// Paints a prepared transcript into its frame-surface band.
pub fn paint_prepared_transcript_into_surface(
    layout: Layout,
    surface: &mut FrameSurface,
    prepared: &PreparedTranscriptSurfacePaint,
) -> Result<TranscriptPaintResult, TranscriptPainterError> {
    let context = TranscriptPaintContext {
        layout,
        replaceable_last_line: prepared.replaceable_last_line,
        replaceable_start: prepared.replaceable_start,
        replaceable_row: prepared.replaceable_row,
    };
    let lines = prepared.current_visible_lines();
    let result = paint_transcript_into_surface_with_limit(
        context,
        surface,
        VisibleTranscriptBatch {
            transcript: TranscriptBuffer { bytes: &prepared.bytes },
            lines: &lines,
        },
        prepared.visual_rows(),
        prepared.total_lines,
        prepared
            .projection_ends_with_newline
            .unwrap_or(prepared.transcript_ends_with_newline),
        prepared.projection_visual_rows,
        &prepared.projection_resume_bytes,
        prepared.projection_start_flow_offset,
    )?;
    if let Some(cursor) = prepared.projection_cursor {
        surface.set_cursor_target(FrameCursorTarget {
            row: cursor.row,
            col: cursor.col,
            visible: true,
        });
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn paint_transcript_into_surface_with_limit(
    context: TranscriptPaintContext,
    surface: &mut FrameSurface,
    batch: VisibleTranscriptBatch<'_>,
    line_visual_rows: &[u16],
    total_lines: usize,
    transcript_ends_with_newline: bool,
    max_visual_rows: Option<u16>,
    projection_resume_bytes: &[u8],
    projection_start_flow_offset: Option<usize>,
) -> Result<TranscriptPaintResult, TranscriptPainterError> {
    let viewport = surface.plan.viewport;
    if total_lines == 0 {
        return Ok(TranscriptPaintResult {
            painted_rows: 0,
            first_row: 0,
            last_row: 0,
            replaceable_start_row: viewport.top_row,
        });
    }
    let rendered = render_transcript_rows(
        context,
        batch,
        line_visual_rows,
        total_lines,
        viewport.start_line,
        viewport.partial_skip_rows,
        viewport.top_row,
        viewport.bottom_row,
        max_visual_rows,
        projection_resume_bytes,
        projection_start_flow_offset,
    );
    for row in &rendered.rows {
        let last_row = row.row + row.rows_painted - 1;
        if !surface.plan.transcript_band.contains_row(row.row) || !surface.plan.transcript_band.contains_row(last_row) {
            return Err(FrameSurfaceError::WriteOutsideBand.into());
        }
        let result = surface.write_ansi_band(
            row.row,
            row.rows_painted,
            &row.bytes,
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )?;
        if result.rows_touched != row.rows_painted || result.first_row != row.row || result.last_row != last_row {
            return Err(FrameSurfaceError::AnsiBandOverflow.into());
        }
    }
    let cursor = calculate_viewport_cursor(
        context,
        total_lines,
        viewport.start_line,
        &rendered,
        transcript_ends_with_newline,
    );
    surface.set_cursor_target(FrameCursorTarget {
        row: cursor.row,
        col: cursor.col,
        visible: true,
    });
    Ok(TranscriptPaintResult {
        painted_rows: rendered.painted_rows,
        first_row: rendered.rows.first().map_or(0, |row| row.row),
        last_row: rendered.last_visible_row,
        replaceable_start_row: rendered.replaceable_start_row,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_transcript_rows(
    context: TranscriptPaintContext,
    batch: VisibleTranscriptBatch<'_>,
    line_visual_rows: &[u16],
    total_lines: usize,
    start_line: usize,
    partial_skip_rows: u16,
    top_row: u16,
    bottom_row: u16,
    max_visual_rows: Option<u16>,
    projection_resume_bytes: &[u8],
    projection_start_flow_offset: Option<usize>,
) -> RenderedTranscriptRows {
    let mut rendered = RenderedTranscriptRows {
        replaceable_start_row: top_row,
        replaceable_line_index: total_lines,
        ..RenderedTranscriptRows::default()
    };
    let mut current_row = u32::from(top_row);
    let mut remaining = max_visual_rows.or_else(|| projection_start_flow_offset.map(|_| bottom_row - top_row + 1));
    for (line_index, &line_rows) in line_visual_rows.iter().enumerate().take(total_lines).skip(start_line) {
        if current_row > u32::from(bottom_row) || remaining == Some(0) {
            break;
        }
        let Some(visible) = batch.lines.get(line_index).copied() else {
            break;
        };
        let partial = line_index == start_line && partial_skip_rows > 0;
        let exact_tail = match visible {
            VisibleTranscriptLine::Transcript { line_ref } if line_index == start_line => {
                projection_tail_from_flow_offset(batch, line_ref.line_ref, projection_start_flow_offset)
            }
            VisibleTranscriptLine::Transcript { .. } | VisibleTranscriptLine::FoldedLine { .. } => None,
        };
        let available_rows = exact_tail.map_or_else(
            || {
                if partial {
                    line_rows - partial_skip_rows
                } else {
                    line_rows
                }
            },
            |tail| visual_rows_for_line(tail, context.layout.cols()),
        );
        let rows_painted = remaining.map_or(available_rows, |rows| rows.min(available_rows));
        if rows_painted == 0 {
            break;
        }
        let truncates = rows_painted < available_rows;
        let paint_row = current_row as u16;
        let (mut bytes, cursor_line, folded, blank) = match visible {
            VisibleTranscriptLine::Transcript { line_ref } => {
                let text = line_ref.resolve(batch.transcript);
                let tail = exact_tail
                    .unwrap_or_else(|| transcript_row_bytes(text, context.layout.cols(), partial, partial_skip_rows));
                let visible_bytes = if truncates {
                    &tail[..skip_visual_rows_in_line(tail, context.layout.cols(), rows_painted)]
                } else {
                    tail
                };
                let mut paint = visible_bytes.to_vec();
                if paint.is_empty() || is_visually_blank_line(visible_bytes) {
                    paint.extend_from_slice(BLANK_TRANSCRIPT_ROW_BYTES);
                }
                if line_index == start_line && !projection_resume_bytes.is_empty() {
                    let mut resumed = projection_resume_bytes.to_vec();
                    resumed.extend_from_slice(&paint);
                    paint = resumed;
                }
                if context.replaceable_last_line
                    && usize::try_from(line_ref.line_ref.start).unwrap_or(usize::MAX) <= context.replaceable_start
                {
                    rendered.replaceable_line_index = line_index;
                }
                let cursor = if truncates || exact_tail.is_some() {
                    visible_bytes.to_vec()
                } else {
                    text.to_vec()
                };
                (paint, cursor, false, is_visually_blank_line(text))
            }
            VisibleTranscriptLine::FoldedLine { text, stream } => {
                let mut paint = folded_line_bytes(text, stream);
                let rows_touched = visual_rows_for_line(&paint, context.layout.cols());
                if rows_touched < rows_painted {
                    paint.extend_from_slice(format!("\x1b[{}B\x1b[2K", rows_painted - rows_touched).as_bytes());
                }
                let tail = if partial {
                    let offset = skip_visual_rows_in_line(&paint, context.layout.cols(), partial_skip_rows);
                    &paint[offset..]
                } else {
                    &paint
                };
                let visible = if truncates {
                    &tail[..skip_visual_rows_in_line(tail, context.layout.cols(), rows_painted)]
                } else {
                    tail
                };
                (
                    if visible.is_empty() {
                        BLANK_TRANSCRIPT_ROW_BYTES.to_vec()
                    } else {
                        visible.to_vec()
                    },
                    if truncates { visible.to_vec() } else { Vec::new() },
                    !truncates,
                    false,
                )
            }
        };
        if line_index == rendered.replaceable_line_index {
            rendered.replaceable_start_row = paint_row;
        }
        rendered.last_visible_line = cursor_line;
        rendered.last_visible_row = (current_row + u32::from(rows_painted) - 1) as u16;
        rendered.last_visible_row_blank = blank;
        rendered.last_line_is_folded = folded;
        rendered.painted_rows = rendered.painted_rows.saturating_add(rows_painted);
        rendered.rows.push(RenderedTranscriptRow {
            row: paint_row,
            line_index,
            bytes: std::mem::take(&mut bytes),
            rows_painted,
            partial_skip_rows: if partial { partial_skip_rows } else { 0 },
        });
        current_row += u32::from(rows_painted);
        if let Some(rows) = &mut remaining {
            *rows -= rows_painted;
        }
    }
    rendered
}

fn folded_line_bytes(text: &[u8], stream: CommandOutputStream) -> Vec<u8> {
    let style = match stream {
        CommandOutputStream::Stdout => b"\x1b[38;5;245m".as_slice(),
        CommandOutputStream::Stderr => b"\x1b[38;5;252m".as_slice(),
    };
    let text = strip_trailing_newline(text);
    let mut bytes = Vec::with_capacity(style.len() + 4 + text.len() + 4);
    bytes.extend_from_slice(style);
    bytes.extend_from_slice("│ ".as_bytes());
    bytes.extend_from_slice(text);
    bytes.extend_from_slice(b"\x1b[0m");
    bytes
}

fn transcript_row_bytes(text: &[u8], cols: u16, partial: bool, partial_skip_rows: u16) -> &[u8] {
    if !partial || text.is_empty() {
        return text;
    }
    &text[skip_visual_rows_in_line(text, cols, partial_skip_rows)..]
}

fn projection_tail_from_flow_offset<'a>(
    batch: VisibleTranscriptBatch<'a>,
    line: LineRef,
    flow_offset: Option<usize>,
) -> Option<&'a [u8]> {
    let offset = flow_offset?;
    let start = line.start as usize;
    let end = start + line.len as usize;
    (offset >= start && offset <= end).then(|| &batch.transcript.bytes[offset..end])
}

fn apply_rendered_rows_to_selection(selection: &mut ViewportSelection, rendered: &RenderedTranscriptRows) {
    selection.last_visible_row = rendered.last_visible_row;
    selection.last_visible_row_blank = rendered.last_visible_row_blank;
    selection.replaceable_start_row = rendered.replaceable_start_row;
    if rendered.last_visible_row > 0 {
        selection.bottom_row = rendered.last_visible_row;
    }
}

fn calculate_viewport_cursor(
    context: TranscriptPaintContext,
    total_lines: usize,
    start_line: usize,
    rendered: &RenderedTranscriptRows,
    transcript_ends_with_newline: bool,
) -> ViewportCursor {
    let top_row = rendered.rows.first().map_or(1, |row| row.row);
    if total_lines == 0 {
        return ViewportCursor {
            row: top_row,
            col: 1,
            replaceable_row: context.replaceable_row,
        };
    }
    let terminated = rendered.last_line_is_folded || transcript_ends_with_newline;
    let (row, col) = if terminated && rendered.last_visible_row < context.layout.content_bottom() {
        (rendered.last_visible_row + 1, 1)
    } else {
        (
            rendered.last_visible_row.max(1),
            next_cursor_col_for_line(&rendered.last_visible_line, context.layout.cols()).max(1),
        )
    };
    let replaceable_row = if context.replaceable_last_line
        && rendered.replaceable_line_index >= start_line
        && rendered.replaceable_line_index < total_lines
    {
        rendered.replaceable_start_row
    } else {
        context.replaceable_row
    };
    ViewportCursor {
        row,
        col,
        replaceable_row,
    }
}

fn row_for_visible_line_index(
    selection: ViewportSelection,
    rows: &[u16],
    target_line: usize,
    max_row: u16,
) -> Option<u16> {
    if target_line >= rows.len() {
        return None;
    }
    if selection.split_active {
        let target = if target_line < selection.split_prefix_lines {
            target_line
        } else if target_line >= selection.split_suffix_start_line {
            selection.split_prefix_lines + target_line - selection.split_suffix_start_line
        } else {
            return None;
        };
        let mut row = selection.top_row;
        for selected in 0..target {
            row = row.saturating_add(rows[selected_source_line_index(selection, selected)?]);
        }
        return (row <= max_row).then_some(row);
    }
    if target_line < selection.start_line {
        return None;
    }
    let mut row = selection.top_row;
    let mut skip = selection.partial_skip_rows;
    for value in &rows[selection.start_line..target_line] {
        if skip >= *value {
            skip -= *value;
        } else {
            row = row.saturating_add(*value - skip);
            skip = 0;
        }
    }
    (row <= max_row).then_some(row)
}

#[derive(Clone, Copy, Debug)]
struct VisualRowPosition {
    line: usize,
    intra_line_rows: u16,
}

fn source_start_position(prepared: &PreparedTranscriptSurfacePaint, visual_offset: u32) -> Option<VisualRowPosition> {
    if visual_offset > prepared.source_total_visual_rows() {
        return None;
    }
    let mut remaining = visual_offset;
    for (line, rows) in prepared.line_visual_rows.iter().copied().enumerate() {
        if remaining < u32::from(rows) {
            return Some(VisualRowPosition {
                line,
                intra_line_rows: remaining as u16,
            });
        }
        remaining -= u32::from(rows);
    }
    (remaining == 0).then_some(VisualRowPosition {
        line: prepared.line_visual_rows.len(),
        intra_line_rows: 0,
    })
}

fn source_end_position(prepared: &PreparedTranscriptSurfacePaint, visual_end: u32) -> Option<VisualRowPosition> {
    if visual_end == 0 {
        return Some(VisualRowPosition {
            line: 0,
            intra_line_rows: 0,
        });
    }
    let mut remaining = visual_end;
    for (line, rows) in prepared.line_visual_rows.iter().copied().enumerate() {
        if remaining <= u32::from(rows) {
            return Some(VisualRowPosition {
                line,
                intra_line_rows: remaining as u16,
            });
        }
        remaining -= u32::from(rows);
    }
    None
}

#[derive(Clone, Copy, Debug)]
struct PreparedProjectionBoundary {
    flow_end: Option<usize>,
    line_terminated: bool,
}

fn prepared_projection_boundary(
    prepared: &PreparedTranscriptSurfacePaint,
    cols: u16,
    visual_end: u32,
) -> Option<PreparedProjectionBoundary> {
    if prepared.line_visual_rows.len() != prepared.visible_lines.len() {
        return None;
    }
    if visual_end == 0 {
        return Some(PreparedProjectionBoundary {
            flow_end: Some(0),
            line_terminated: false,
        });
    }
    let position = source_end_position(prepared, visual_end)?;
    let visible = prepared.visible_lines.get(position.line)?;
    match visible {
        PreparedVisibleLine::Transcript { line_ref } => {
            let text = line_ref.resolve(TranscriptBuffer { bytes: &prepared.bytes });
            let start = line_ref.line_ref.start as usize;
            if position.intra_line_rows < prepared.line_visual_rows[position.line] {
                return Some(PreparedProjectionBoundary {
                    flow_end: Some(start + skip_visual_rows_in_line(text, cols, position.intra_line_rows)),
                    line_terminated: false,
                });
            }
            let mut end = start + line_ref.line_ref.len as usize;
            if prepared.bytes.get(end) == Some(&b'\n') {
                end += 1;
            }
            Some(PreparedProjectionBoundary {
                flow_end: Some(end),
                line_terminated: prepared.bytes.get(end.wrapping_sub(1)) == Some(&b'\n'),
            })
        }
        PreparedVisibleLine::Folded { .. } => Some(PreparedProjectionBoundary {
            flow_end: None,
            line_terminated: position.intra_line_rows == prepared.line_visual_rows[position.line],
        }),
    }
}

fn projection_remaining_visual_rows(prepared: &PreparedTranscriptSurfacePaint, visual_offset: u32) -> Option<u32> {
    prepared.source_total_visual_rows().checked_sub(visual_offset)
}

fn validate_projection_area(layout: Layout, area: FrameRect) -> Result<(), TranscriptPainterError> {
    if area.is_empty() || area.top == 0 || area.bottom > layout.content_bottom() {
        Err(TranscriptPainterError::InvalidTranscriptTransition)
    } else {
        Ok(())
    }
}

fn visual_offset_for_selection(rows: &[u16], selection: ViewportSelection) -> u32 {
    rows[..selection.start_line.min(rows.len())]
        .iter()
        .map(|rows| u32::from(*rows))
        .sum::<u32>()
        .saturating_add(u32::from(selection.partial_skip_rows))
}

fn total_visual_rows(rows: &[u16]) -> u32 {
    rows.iter().map(|rows| u32::from(*rows)).sum()
}

fn advance_measured_history_endpoint_from_flow_offset(
    batch: VisibleTranscriptBatch<'_>,
    source_cols: u16,
    target_cols: u16,
    span_start: usize,
    span_end: usize,
    rows: u32,
) -> Option<MeasuredHistoryEndpoint> {
    let groups = collect_measured_source_rows(batch, source_cols, span_start, span_end)?;
    Some(MeasuredHistoryEndpoint {
        span_start_flow_offset: span_start,
        flow_offset: flow_offset_after_measured_rows(batch, &groups, target_cols, span_start, rows)?,
        hard_row_cols: source_cols,
    })
}

fn measured_history_source_span_end(batch: VisibleTranscriptBatch<'_>) -> usize {
    if batch.transcript.bytes.last() == Some(&b'\n') {
        batch.transcript.bytes.len() - 1
    } else {
        batch.transcript.bytes.len()
    }
}

fn measured_history_flow_offset_for_visual_offset(
    batch: VisibleTranscriptBatch<'_>,
    source_cols: u16,
    visual_offset: u32,
) -> Option<usize> {
    let span_end = measured_history_source_span_end(batch);
    let groups = collect_measured_source_rows(batch, source_cols, 0, span_end)?;
    let index = usize::try_from(visual_offset).ok()?;
    if index > groups.len() {
        None
    } else if index == groups.len() {
        Some(span_end)
    } else {
        Some(groups[index].start)
    }
}

fn advance_measured_history_visual_offset(
    batch: VisibleTranscriptBatch<'_>,
    source_cols: u16,
    target_cols: u16,
    visual_offset: u32,
    rows: u32,
) -> Option<MeasuredHistoryEndpoint> {
    let span_start = measured_history_flow_offset_for_visual_offset(batch, source_cols, visual_offset)?;
    advance_measured_history_endpoint_from_flow_offset(
        batch,
        source_cols,
        target_cols,
        span_start,
        measured_history_source_span_end(batch),
        rows,
    )
}

fn rewind_measured_history_endpoint(
    batch: VisibleTranscriptBatch<'_>,
    endpoint: MeasuredHistoryEndpoint,
    target_cols: u16,
    rows: u32,
) -> Option<usize> {
    let groups = collect_measured_source_rows(
        batch,
        endpoint.hard_row_cols,
        endpoint.span_start_flow_offset,
        endpoint.flow_offset,
    )?;
    let total = groups.iter().fold(0_u32, |total, group| {
        total.saturating_add(u32::from(visual_rows_for_line(
            &batch.transcript.bytes[group.start..group.end],
            target_cols,
        )))
    });
    if rows > total {
        return None;
    }
    flow_offset_after_measured_rows(
        batch,
        &groups,
        target_cols,
        endpoint.span_start_flow_offset,
        total - rows,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FlowOffsetProjection {
    visual_offset: u32,
    exact: bool,
}

fn visual_projection_for_flow_offset(
    batch: VisibleTranscriptBatch<'_>,
    line_visual_rows: &[u16],
    cols: u16,
    flow_offset: usize,
) -> Option<FlowOffsetProjection> {
    if line_visual_rows.len() != batch.lines.len() {
        return None;
    }
    let mut visual_offset = 0_u32;
    for (visible, &line_rows) in batch.lines.iter().zip(line_visual_rows) {
        let VisibleTranscriptLine::Transcript { line_ref } = *visible else {
            return None;
        };
        let text = line_ref.resolve(batch.transcript);
        let line_start = line_ref.line_ref.start as usize;
        let line_end = line_start + text.len();
        if text.is_empty() && flow_offset == line_start {
            return Some(FlowOffsetProjection {
                visual_offset,
                exact: true,
            });
        }
        if flow_offset >= line_start && flow_offset < line_end {
            for row in 0..line_rows {
                let row_start = line_start + skip_visual_rows_in_line(text, cols, row);
                let row_end = line_start + skip_visual_rows_in_line(text, cols, row + 1);
                if flow_offset < row_start {
                    return None;
                }
                if flow_offset < row_end {
                    return Some(FlowOffsetProjection {
                        visual_offset: visual_offset.saturating_add(u32::from(row)),
                        exact: flow_offset == row_start,
                    });
                }
            }
            return None;
        }
        if flow_offset == line_end && line_end == batch.transcript.bytes.len() {
            return Some(FlowOffsetProjection {
                visual_offset: visual_offset.saturating_add(u32::from(line_rows)),
                exact: true,
            });
        }
        visual_offset = visual_offset.saturating_add(u32::from(line_rows));
    }
    (flow_offset == batch.transcript.bytes.len()).then_some(FlowOffsetProjection {
        visual_offset,
        exact: true,
    })
}

fn visual_offset_for_exact_flow_offset(
    batch: VisibleTranscriptBatch<'_>,
    line_visual_rows: &[u16],
    cols: u16,
    flow_offset: usize,
) -> Option<u32> {
    let projection = visual_projection_for_flow_offset(batch, line_visual_rows, cols, flow_offset)?;
    projection.exact.then_some(projection.visual_offset)
}

fn normalize_split_selection(selection: &mut ViewportSelection, line_visual_rows: &[u16]) {
    if selection.split_active {
        selection.start_line = selection.split_suffix_start_line;
        selection.partial_skip_rows = 0;
        selection.split_active = false;
        selection.split_prefix_lines = 0;
        selection.split_suffix_start_line = 0;
    }
    selection.line_count = line_visual_rows.len();
}

fn set_selection_visual_offset(selection: &mut ViewportSelection, line_visual_rows: &[u16], target_offset: u32) {
    normalize_split_selection(selection, line_visual_rows);
    let mut remaining = target_offset.min(total_visual_rows(line_visual_rows));
    let mut line_index = 0;
    while line_index < line_visual_rows.len() && remaining >= u32::from(line_visual_rows[line_index]) {
        remaining -= u32::from(line_visual_rows[line_index]);
        line_index += 1;
    }
    selection.start_line = line_index;
    selection.partial_skip_rows = line_visual_rows.get(line_index).map_or(0, |_| remaining as u16);
}

fn apply_resize_history_offset(
    selection: &mut ViewportSelection,
    line_visual_rows: &[u16],
    target_offset: u32,
) -> bool {
    if target_offset == 0 || line_visual_rows.is_empty() {
        return false;
    }
    normalize_split_selection(selection, line_visual_rows);
    let current_offset = visual_offset_for_selection(line_visual_rows, *selection);
    let applied_offset = current_offset.max(target_offset);
    if applied_offset == current_offset {
        return false;
    }
    set_selection_visual_offset(selection, line_visual_rows, applied_offset);
    true
}

fn offset_by_signed_rows(base: u32, delta: i32) -> u32 {
    if delta >= 0 {
        base.saturating_add(delta as u32)
    } else {
        base.saturating_sub(delta.unsigned_abs())
    }
}

fn preserve_welcome_replay_boundary(
    target_offset: u32,
    row_delta: i32,
    welcome_boundary: Option<LeadingWelcomeBoundary>,
    line_visual_rows: &[u16],
) -> u32 {
    if target_offset == 0 || row_delta == 0 {
        return target_offset;
    }
    let Some(boundary) = welcome_boundary else {
        return target_offset;
    };
    let welcome_offset = total_visual_rows(&line_visual_rows[..boundary.full_cut_line.min(line_visual_rows.len())]);
    if target_offset >= welcome_offset {
        return target_offset;
    }
    if row_delta > 0 {
        return welcome_offset;
    }
    total_visual_rows(&line_visual_rows[..boundary.tail_replay_line.min(line_visual_rows.len())])
}

fn unused_rows_for_selection(line_visual_rows: &[u16], selection: ViewportSelection, visible_rows: u16) -> u16 {
    if selection.start_line >= line_visual_rows.len() {
        return visible_rows;
    }
    let mut remaining = visible_rows;
    let mut skip_rows = selection.partial_skip_rows;
    for &line_rows in &line_visual_rows[selection.start_line..] {
        let rows = line_rows.saturating_sub(skip_rows);
        skip_rows = 0;
        if rows > remaining {
            return 0;
        }
        remaining -= rows;
    }
    remaining
}

fn replace_prepared_projection_resume_bytes(
    prepared: &mut PreparedTranscriptSurfacePaint,
    cols: u16,
    visual_offset: u32,
) -> Result<(), TranscriptPainterError> {
    let flow_offset = prepared_projection_boundary(prepared, cols, visual_offset)
        .ok_or(TranscriptPainterError::InvalidTranscriptTransition)?
        .flow_end;
    replace_prepared_projection_resume_bytes_for_flow_offset(prepared, cols, flow_offset)
}

fn replace_prepared_projection_resume_bytes_for_flow_offset(
    prepared: &mut PreparedTranscriptSurfacePaint,
    cols: u16,
    flow_offset: Option<usize>,
) -> Result<(), TranscriptPainterError> {
    let Some(offset) = flow_offset else {
        prepared.projection_resume_bytes.clear();
        prepared.projection_resume_flow_offset = None;
        prepared.projection_resume_cursor_col = 1;
        prepared.projection_resume_pending_wrap = false;
        return Ok(());
    };
    let boundary = prepare_control_boundary(&prepared.bytes, cols, offset)?;
    prepared.projection_resume_bytes = boundary.resume_bytes;
    prepared.projection_resume_flow_offset = Some(offset);
    prepared.projection_resume_cursor_col = boundary.cursor_col;
    prepared.projection_resume_pending_wrap = boundary.pending_wrap;
    Ok(())
}

#[derive(Clone, Debug, Default)]
struct PreparedControlBoundary {
    resume_bytes: Vec<u8>,
    steady_bytes: Vec<u8>,
    cursor_col: u16,
    pending_wrap: bool,
}

fn prepare_control_boundary(
    bytes: &[u8],
    cols: u16,
    raw_offset: usize,
) -> Result<PreparedControlBoundary, TranscriptPainterError> {
    if raw_offset > bytes.len() || cols == 0 {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    let mut state = Grid::new(cols, 1).map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    state.set_defer_sync_updates(false);
    state
        .feed(&bytes[..raw_offset])
        .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    if !state.at_control_sequence_boundary() {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    capture_control_boundary(&state)
}

fn capture_control_boundary(state: &Grid) -> Result<PreparedControlBoundary, TranscriptPainterError> {
    let mut resume = String::new();
    state.write_presentation_resume(&mut resume);
    let mut steady = String::new();
    state.write_presentation_steady(&mut steady);
    let snapshot = state
        .render_snapshot()
        .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    Ok(PreparedControlBoundary {
        resume_bytes: resume.into_bytes(),
        steady_bytes: steady.as_bytes().to_vec(),
        cursor_col: snapshot.cursor().column + 1,
        pending_wrap: steady.ends_with('\r'),
    })
}

/// Presentation state needed to continue rendering a transcript slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationBoundary<'a> {
    /// ANSI bytes that restore active style and hyperlink state.
    pub resume_bytes: &'a [u8],
    /// One-based cursor column.
    pub cursor_col: u16,
    /// Whether the prior byte left a pending terminal wrap.
    pub pending_wrap: bool,
}

impl Default for PresentationBoundary<'_> {
    fn default() -> Self {
        Self {
            resume_bytes: &[],
            cursor_col: 1,
            pending_wrap: false,
        }
    }
}

/// Result of preparing a resumable document append.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreparedResumeDocumentAppend {
    /// Materialized terminal-wire bytes, when requested and needed.
    pub bytes: Vec<u8>,
    /// Whether the append starts from a pending terminal wrap.
    pub start_pending_wrap: bool,
    /// Presentation bytes needed to resume at the append endpoint.
    pub endpoint_resume_bytes: Vec<u8>,
    /// Pending-wrap state at the endpoint.
    pub endpoint_pending_wrap: bool,
    /// One-based cursor column at the endpoint.
    pub endpoint_cursor_col: u16,
}

/// Prepares a transcript slice from a previously captured presentation boundary.
pub fn prepare_resume_document_append(
    bytes: &[u8],
    cols: u16,
    raw_start: usize,
    raw_end: usize,
    close_endpoint: bool,
    start: PresentationBoundary<'_>,
    materialize_bytes: bool,
) -> Result<PreparedResumeDocumentAppend, TranscriptPainterError> {
    if raw_start > raw_end || raw_end > bytes.len() || cols == 0 {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    let mut state = Grid::new(cols, 1).map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    state.set_defer_sync_updates(false);
    state
        .restore_presentation_boundary(start.resume_bytes, start.cursor_col, start.pending_wrap)
        .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    state
        .feed(&bytes[raw_start..raw_end])
        .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    if !state.at_control_sequence_boundary() {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    let end = capture_control_boundary(&state)?;
    let steady = if close_endpoint {
        end.steady_bytes.as_slice()
    } else {
        &[]
    };
    let raw = &bytes[raw_start..raw_end];
    let should_materialize =
        materialize_bytes && (!start.resume_bytes.is_empty() || !steady.is_empty() || raw.contains(&b'\n'));
    let materialized = if should_materialize {
        assemble_transcript_document_append_bytes(start.resume_bytes, raw, steady)
    } else {
        Vec::new()
    };
    Ok(PreparedResumeDocumentAppend {
        bytes: materialized,
        start_pending_wrap: start.pending_wrap,
        endpoint_resume_bytes: end.resume_bytes,
        endpoint_pending_wrap: end.pending_wrap,
        endpoint_cursor_col: end.cursor_col,
    })
}

/// Returns terminal-wire bytes when boundary state or an LF requires them.
pub fn prepare_transcript_document_append(
    bytes: &[u8],
    cols: u16,
    raw_start: usize,
    raw_end: usize,
    close_endpoint: bool,
) -> Result<PreparedResumeDocumentAppend, TranscriptPainterError> {
    let start = prepare_control_boundary(bytes, cols, raw_start)?;
    prepare_resume_document_append(
        bytes,
        cols,
        raw_start,
        raw_end,
        close_endpoint,
        PresentationBoundary {
            resume_bytes: &start.resume_bytes,
            cursor_col: start.cursor_col,
            pending_wrap: start.pending_wrap,
        },
        true,
    )
}

/// Returns terminal-wire bytes when boundary state or an LF requires them.
pub fn prepare_transcript_document_append_bytes(
    bytes: &[u8],
    cols: u16,
    raw_start: usize,
    raw_end: usize,
    close_endpoint: bool,
) -> Result<Vec<u8>, TranscriptPainterError> {
    prepare_transcript_document_append(bytes, cols, raw_start, raw_end, close_endpoint).map(|append| append.bytes)
}

/// Materializes the complete transcript as a terminal replay document.
pub fn prepare_reset_replay_document(
    context: TranscriptPaintContext,
    transcript_bytes: &[u8],
    visible_lines: &[VisibleTranscriptLine<'_>],
    line_visual_rows: &[u16],
    transcript_ends_with_newline: bool,
    padding_rows: u16,
) -> Result<Vec<u8>, TranscriptPainterError> {
    if visible_lines.len() != line_visual_rows.len() {
        return Err(TranscriptPainterError::InvalidTranscriptTransition);
    }
    let visual_rows = total_visual_rows(line_visual_rows);
    if visual_rows == 0 {
        return Ok(Vec::new());
    }

    let batch = VisibleTranscriptBatch {
        transcript: TranscriptBuffer {
            bytes: transcript_bytes,
        },
        lines: visible_lines,
    };
    let mut output = Vec::new();
    let mut presentation =
        Grid::new(context.layout.cols(), 1).map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    presentation.set_defer_sync_updates(false);
    let mut remaining_visual_rows = visual_rows;
    let mut start_line = 0;
    let mut partial_skip_rows = 0;
    while remaining_visual_rows > 0 {
        let render_limit = u16::try_from(remaining_visual_rows.min(u32::from(u16::MAX)))
            .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
        let rendered = render_transcript_rows(
            context,
            batch,
            line_visual_rows,
            visible_lines.len(),
            start_line,
            partial_skip_rows,
            1,
            render_limit,
            Some(render_limit),
            &[],
            None,
        );
        if rendered.painted_rows == 0 || u32::from(rendered.painted_rows) > remaining_visual_rows {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        let final_render = u32::from(rendered.painted_rows) == remaining_visual_rows;
        for (row_index, row) in rendered.rows.iter().enumerate() {
            output.extend_from_slice(&row.bytes);
            presentation
                .feed(&row.bytes)
                .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
            let line_rows = line_visual_rows[row.line_index];
            let line_complete = row.partial_skip_rows.saturating_add(row.rows_painted) == line_rows;
            let final_source_line =
                final_render && row_index + 1 == rendered.rows.len() && row.line_index + 1 == visible_lines.len();
            let terminate_line = line_complete
                && (!final_source_line
                    || transcript_ends_with_newline
                    || matches!(visible_lines[row.line_index], VisibleTranscriptLine::FoldedLine { .. }));
            if terminate_line {
                output.extend_from_slice(b"\r\n");
                presentation
                    .feed(b"\r\n")
                    .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
            }
        }
        advance_reset_replay_document_cursor(
            line_visual_rows,
            &mut start_line,
            &mut partial_skip_rows,
            rendered.painted_rows,
        )?;
        remaining_visual_rows -= u32::from(rendered.painted_rows);
    }
    for _ in 0..padding_rows {
        output.extend_from_slice(b"\r\n");
        presentation
            .feed(b"\r\n")
            .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
    }
    let mut steady = String::new();
    presentation.write_presentation_steady(&mut steady);
    output.extend_from_slice(steady.as_bytes());
    Ok(output)
}

fn advance_reset_replay_document_cursor(
    line_visual_rows: &[u16],
    start_line: &mut usize,
    partial_skip_rows: &mut u16,
    rows: u16,
) -> Result<(), TranscriptPainterError> {
    let mut remaining = rows;
    while remaining > 0 {
        let Some(&line_rows) = line_visual_rows.get(*start_line) else {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        };
        if line_rows == 0 || *partial_skip_rows >= line_rows {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        let available_rows = line_rows - *partial_skip_rows;
        if remaining < available_rows {
            *partial_skip_rows += remaining;
            return Ok(());
        }
        remaining -= available_rows;
        *start_line += 1;
        *partial_skip_rows = 0;
    }
    Ok(())
}

fn assemble_transcript_document_append_bytes(resume: &[u8], raw: &[u8], steady: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(resume.len() + raw.len() + steady.len());
    let mut previous_was_carriage_return = false;
    for part in [resume, raw, steady] {
        for byte in part {
            if *byte == b'\n' && !previous_was_carriage_return {
                result.push(b'\r');
            }
            result.push(*byte);
            previous_was_carriage_return = *byte == b'\r';
        }
    }
    result
}

/// Incremental control-state cursor for ordered transcript document slices.
pub struct TranscriptDocumentControlCursor<'a> {
    state: Grid,
    bytes: &'a [u8],
    raw_offset: usize,
}

impl<'a> TranscriptDocumentControlCursor<'a> {
    /// Creates an incremental cursor over `bytes`.
    pub fn new(bytes: &'a [u8], cols: u16) -> Result<Self, TranscriptPainterError> {
        let mut state = Grid::new(cols, 1).map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
        state.set_defer_sync_updates(false);
        Ok(Self {
            state,
            bytes,
            raw_offset: 0,
        })
    }

    /// Prepares the next ordered transcript slice.
    pub fn prepare_append_bytes(
        &mut self,
        raw_start: usize,
        raw_end: usize,
        close_endpoint: bool,
    ) -> Result<Vec<u8>, TranscriptPainterError> {
        if raw_start < self.raw_offset || raw_start > raw_end || raw_end > self.bytes.len() {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        self.state
            .feed(&self.bytes[self.raw_offset..raw_start])
            .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
        if !self.state.at_control_sequence_boundary() {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        let start = capture_control_boundary(&self.state)?;
        self.state
            .feed(&self.bytes[raw_start..raw_end])
            .map_err(|_| TranscriptPainterError::InvalidTranscriptTransition)?;
        self.raw_offset = raw_end;
        if !self.state.at_control_sequence_boundary() {
            return Err(TranscriptPainterError::InvalidTranscriptTransition);
        }
        let end = if close_endpoint {
            capture_control_boundary(&self.state)?
        } else {
            PreparedControlBoundary::default()
        };
        Ok(assemble_transcript_document_append_bytes(
            &start.resume_bytes,
            &self.bytes[raw_start..raw_end],
            &end.steady_bytes,
        ))
    }
}

/// Installs an externally retained presentation boundary on a prepared source.
pub fn seed_prepared_presentation_boundary(
    prepared: &mut PreparedTranscriptSurfacePaint,
    flow_offset: usize,
    boundary: PresentationBoundary<'_>,
) {
    prepared.projection_resume_bytes = boundary.resume_bytes.to_vec();
    prepared.projection_resume_flow_offset = Some(flow_offset);
    prepared.projection_resume_cursor_col = boundary.cursor_col;
    prepared.projection_resume_pending_wrap = boundary.pending_wrap;
}

#[derive(Clone, Copy, Debug)]
struct MeasuredSourceRow {
    start: usize,
    end: usize,
    next: usize,
}

fn selection_flow_offset(batch: VisibleTranscriptBatch<'_>, selection: ViewportSelection, cols: u16) -> Option<usize> {
    if selection.split_active || selection.start_line > batch.lines.len() {
        return None;
    }
    if selection.start_line == batch.lines.len() {
        return Some(batch.transcript.bytes.len());
    }
    let VisibleTranscriptLine::Transcript { line_ref } = batch.lines[selection.start_line] else {
        return None;
    };
    let text = line_ref.resolve(batch.transcript);
    Some(line_ref.line_ref.start as usize + skip_visual_rows_in_line(text, cols, selection.partial_skip_rows))
}

fn collect_measured_source_rows(
    batch: VisibleTranscriptBatch<'_>,
    hard_row_cols: u16,
    span_start: usize,
    span_end: usize,
) -> Option<Vec<MeasuredSourceRow>> {
    if hard_row_cols == 0 || span_start > span_end || span_end > batch.transcript.bytes.len() {
        return None;
    }
    let mut groups = Vec::new();
    for (line_index, visible) in batch.lines.iter().copied().enumerate() {
        let VisibleTranscriptLine::Transcript { line_ref } = visible else {
            return None;
        };
        let text = line_ref.resolve(batch.transcript);
        let line_start = line_ref.line_ref.start as usize;
        let rows = visual_rows_for_line(text, hard_row_cols);
        for row in 0..rows {
            let start = line_start + skip_visual_rows_in_line(text, hard_row_cols, row);
            let end = line_start + skip_visual_rows_in_line(text, hard_row_cols, row + 1);
            let next = if row + 1 == rows {
                match batch.lines.get(line_index + 1) {
                    Some(VisibleTranscriptLine::Transcript { line_ref }) => line_ref.line_ref.start as usize,
                    Some(VisibleTranscriptLine::FoldedLine { .. }) => return None,
                    None => end,
                }
            } else {
                end
            };
            if next <= span_start {
                continue;
            }
            if start >= span_end {
                break;
            }
            groups.push(MeasuredSourceRow {
                start: start.max(span_start),
                end: end.min(span_end),
                next: next.min(span_end),
            });
            if next.min(span_end) == span_end {
                return Some(groups);
            }
        }
    }
    (span_start == span_end).then_some(groups)
}

fn flow_offset_after_measured_rows(
    batch: VisibleTranscriptBatch<'_>,
    groups: &[MeasuredSourceRow],
    target_cols: u16,
    span_start: usize,
    rows: u32,
) -> Option<usize> {
    let mut remaining = rows;
    let mut offset = span_start;
    for group in groups {
        let bytes = &batch.transcript.bytes[group.start..group.end];
        let group_rows = u32::from(visual_rows_for_line(bytes, target_cols));
        if remaining < group_rows {
            return Some(group.start + skip_visual_rows_in_line(bytes, target_cols, remaining as u16));
        }
        remaining -= group_rows;
        offset = group.next;
        if remaining == 0 {
            break;
        }
    }
    (remaining == 0).then_some(offset)
}

/// Measures the source byte endpoint reached after advancing visual rows.
///
/// Returns `None` when the selection includes folded output or cannot be
/// represented as exact source-width hard-row groups.
#[must_use]
pub fn advance_measured_history_endpoint(
    batch: VisibleTranscriptBatch<'_>,
    selection: ViewportSelection,
    source_cols: u16,
    target_cols: u16,
    rows: u32,
) -> Option<MeasuredHistoryEndpoint> {
    let start = selection_flow_offset(batch, selection, source_cols)?;
    let groups = collect_measured_source_rows(batch, source_cols, start, batch.transcript.bytes.len())?;
    Some(MeasuredHistoryEndpoint {
        span_start_flow_offset: start,
        flow_offset: flow_offset_after_measured_rows(batch, &groups, target_cols, start, rows)?,
        hard_row_cols: source_cols,
    })
}

fn advance_flow_offset(flow: &[u8], endpoint: MeasuredHistoryEndpoint, cols: u16, rows: u16) -> Option<usize> {
    if cols == 0
        || endpoint.hard_row_cols == 0
        || endpoint.span_start_flow_offset > endpoint.flow_offset
        || endpoint.flow_offset > flow.len()
    {
        return None;
    }
    let mut offset = endpoint.flow_offset;
    let mut remaining = u32::from(rows);
    let mut line_start = 0;
    while line_start < flow.len() && remaining > 0 {
        let line_end = flow[line_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(flow.len(), |index| line_start + index);
        let line = &flow[line_start..line_end];
        let source_rows = visual_rows_for_line(line, endpoint.hard_row_cols);
        for source_row in 0..source_rows {
            if remaining == 0 {
                break;
            }
            let local_start = skip_visual_rows_in_line(line, endpoint.hard_row_cols, source_row);
            let local_end = skip_visual_rows_in_line(line, endpoint.hard_row_cols, source_row + 1);
            let group_start = line_start + local_start;
            let group_end = line_start + local_end;
            let group_next = if source_row + 1 == source_rows && line_end < flow.len() {
                line_end + 1
            } else {
                group_end
            };
            if group_next <= endpoint.span_start_flow_offset || group_next <= offset {
                continue;
            }
            let clipped_start = group_start.max(endpoint.span_start_flow_offset);
            if group_start == group_end {
                if offset <= clipped_start {
                    remaining -= 1;
                    offset = group_next;
                }
                continue;
            }
            let segment_start = clipped_start.max(offset);
            if segment_start >= group_end {
                offset = offset.max(group_next);
                continue;
            }
            let segment = &flow[segment_start..group_end];
            let segment_rows = u32::from(visual_rows_for_line(segment, cols));
            if remaining < segment_rows {
                offset = segment_start + skip_visual_rows_in_line(segment, cols, remaining as u16);
                remaining = 0;
                break;
            }
            remaining -= segment_rows;
            offset = group_next;
        }
        if line_end == flow.len() {
            break;
        }
        line_start = line_end + 1;
    }
    (remaining == 0).then_some(offset)
}

/// Advances a retained measured origin after rows are committed.
#[must_use]
pub fn advance_measured_history_origin_for_committed_rows(
    flow: &[u8],
    origin: Option<MeasuredHistoryOrigin>,
    target_cols: u16,
    rows: u16,
) -> Option<MeasuredHistoryOrigin> {
    let mut advanced = origin?;
    if rows == 0 {
        return Some(advanced);
    }
    if let Some(endpoint) = advanced.endpoint {
        advanced.endpoint =
            advance_flow_offset(flow, endpoint, target_cols, rows).map(|flow_offset| MeasuredHistoryEndpoint {
                span_start_flow_offset: endpoint.span_start_flow_offset,
                flow_offset,
                hard_row_cols: endpoint.hard_row_cols,
            });
    }
    Some(advanced)
}

#[cfg(test)]
mod tests;
