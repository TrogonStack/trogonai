//! Surface footer frame measurement, reservation, and assembly.
//!
//! Frame composition delegates to [`footer_paint_plan`], including the
//! footer-owned rows and cursor installed by [`commit_surface_footer_frame`].

mod footer_paint_plan;
mod surface_invalidation;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use thiserror::Error;
use trogonai_harness_output::activity::activity_blink_visible;
use trogonai_harness_output::tool_activity::ActivityProjection;
use trogonai_harness_permissions::approval_prompt::Projection as ApprovalProjection;
use trogonai_harness_types::{Layout, Span};
use trogonai_harness_workspace::file_index::SearchResult;

use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::{self, FooterRows};
use crate::footer_presentation::PickerKind;
use crate::footer_render_input::{
    CompactCommandMenuProjection, RenderContext, active_compact_command_menu, activity_fallback_label,
    activity_projection_label, append_activity_tool_label, frame_owned_activity_projection,
};
use crate::footer_viewport::{ComposedFooterFrame, FooterViewport, Geometry};
use crate::frame_layout::FooterMeasurement as FrameLayoutFooterMeasurement;
use crate::input_presentation::capped_input_rows;
use crate::paint_plan::{FrameInvalidationRange, FrameInvalidationSet, PaintPlan, PaintPlanError};
use crate::picker_presentation::{
    PickerSpace, active_list_picker_reserved_rows, auth_picker_reserved_rows, file_picker_reserved_rows,
    inline_picker_row_budget_capped, picker_row_count, slash_menu_layout,
};
use crate::transcript_runtime::TranscriptRuntime;
use crate::viewport_runtime::footer_top_row_for_extra;
use crate::visual_layout::{self, Summary, VisibleWindow};

pub use footer_paint_plan::{
    FooterFramePlan, FooterPlannerInput, FooterTranscriptState, compose_footer_frame, composer_top_chrome_rows,
    current_viewport_selection, plan_footer_paint,
};
pub use surface_invalidation::{
    FooterExtraUpdate, GeometryError, append_measured_footer_extra_invalidation, apply_frame_footer_extra_update,
    apply_reservation_footer_extra_update, frame_footer_extra_invalidation, merge_attempt_invalidations,
    resolve_candidate_frame_invalidations,
};

/// Composer input state required by footer surface projection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SurfaceFooterComposerInput<'a> {
    /// Primary composer text.
    pub text: &'a str,
    /// Cursor offset in bytes.
    pub cursor: usize,
    /// Selected composer byte range.
    pub selection: Option<Span>,
    /// Slash completion selected index.
    pub slash_completion_index: usize,
    /// Slash completion window start.
    pub slash_completion_window_start: usize,
    /// Whether slash categories are shown.
    pub slash_menu_categories: bool,
}

/// Reservation returned before a footer frame is prepared.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SurfaceFooterReservation {
    /// Rows reserved below the transcript for mid-line activity.
    pub bottom_reserved_rows: u16,
    /// Whether transient mid-line placement is active.
    pub place_mid_line_active: bool,
    /// Whether reservation was computed ahead of frame preparation.
    pub precomputed: bool,
    /// Transcript snapshot used while resolving reservation.
    pub transcript_state: Option<FooterTranscriptState>,
}

/// One assembled surface footer frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceFooterFrame {
    /// Paint plan for the frame.
    pub paint: PaintPlan,
    /// Composed footer rows and cursor.
    pub composed: ComposedFooterFrame,
    /// Primary activity label bytes.
    pub activity_label: Vec<u8>,
    /// Optional tool activity label bytes.
    pub tool_activity_label: Vec<u8>,
    /// Shimmer phase copied from the render context.
    pub shimmer_pos: i16,
    /// Optional thinking-blink override.
    pub thinking_blink: Option<bool>,
    /// Whether this frame should emit footer layout trace.
    pub trace_paint_frame: bool,
}

impl SurfaceFooterFrame {
    /// Primary activity label.
    #[must_use]
    pub fn label(&self) -> &[u8] {
        &self.activity_label
    }

    /// Tool activity label when one was rendered.
    #[must_use]
    pub fn tool_label(&self) -> Option<&[u8]> {
        if self.tool_activity_label.is_empty() {
            None
        } else {
            Some(&self.tool_activity_label)
        }
    }
}

/// Footer-band trace retained between paints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FooterFramePaintTrace {
    /// Whether footer trace has been initialized.
    pub footer_initialized: bool,
    /// Last traced footer top row.
    pub footer_top: u16,
    /// Last traced footer input base row.
    pub footer_input_base: u16,
    /// Last traced footer hint row.
    pub footer_hint: u16,
    /// Last traced activity row.
    pub footer_activity_row: Option<u16>,
    /// Last traced activity reservation rows.
    pub footer_activity_reserved: u16,
    /// Encoded last activity kind (`0=none`, `1=transient`, `2=overlay`).
    pub footer_activity_kind: u8,
}

/// Shell state accessed while measuring or preparing surface footer frames.
pub struct SurfaceFooterShell<'a> {
    /// Transcript runtime.
    pub runtime: &'a mut TranscriptRuntime,
    /// Committed footer viewport.
    pub footer_viewport: &'a mut FooterViewport,
    /// Footer paint trace.
    pub footer_trace: &'a mut FooterFramePaintTrace,
}

impl SurfaceFooterShell<'_> {
    pub(crate) fn layout(&self) -> Layout {
        self.runtime.layout
    }

    fn cursor_row(&self) -> u16 {
        self.runtime.store.cursor_row
    }

    fn cursor_col(&self) -> u16 {
        self.runtime.store.cursor_col
    }

    pub(crate) fn extra_input_rows(&self) -> u16 {
        self.runtime.viewport.extra_input_rows
    }

    pub(crate) fn set_extra_input_rows(&mut self, rows: u16) {
        self.runtime.viewport.extra_input_rows = rows;
    }

    pub(crate) fn footer_reserved_base_rows(&self) -> u16 {
        self.runtime.viewport.footer_reserved_base_rows
    }

    pub(crate) fn set_footer_reserved_base_rows(&mut self, rows: u16) {
        self.runtime.viewport.footer_reserved_base_rows = rows;
    }

    fn last_paint_bottom_reserved_rows(&self) -> u16 {
        self.runtime.viewport.last_paint_bottom_reserved_rows
    }

    fn owned_top_row(&self) -> u16 {
        self.runtime.viewport.owned_top_row
    }

    fn pending_scroll_compact(&self) -> bool {
        self.runtime.viewport.pending_scroll_compact
    }

    fn terminal_reset_pending(&self) -> bool {
        self.runtime.terminal_reset_pending
    }

    pub(crate) fn footer_top_row_for_extra(&self, extra: u16) -> u16 {
        footer_top_row_for_extra(&self.runtime.viewport, extra)
    }

    pub(crate) fn record_frame_invalidation(
        &mut self,
        range: FrameInvalidationRange,
    ) -> Result<(), SurfaceFooterError> {
        self.runtime
            .record_frame_invalidation(range)
            .map_err(SurfaceFooterError::from)
    }
}

/// Measured footer requirements before paint planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceFooterMeasurement {
    /// Owned active label bytes.
    pub active_label: Vec<u8>,
    /// Whether an owned active label is present.
    pub active_label_present: bool,
    /// Activity projection after footer-gap suppression.
    pub activity_projection: ActivityProjection,
    /// Input display text.
    pub input_display: String,
    /// Input cursor offset.
    pub input_cursor: usize,
    /// Selected composer byte range.
    pub input_selection: Option<Span>,
    /// Input layout summary.
    pub input_summary: Summary,
    /// Visible input window.
    pub input_window: VisibleWindow,
    /// Extra input rows beyond the base composer row.
    pub input_extra: u16,
    /// Whether the composer is visible.
    pub input_visible: bool,
    /// Composer top chrome rows.
    pub composer_top_chrome_rows: u16,
    /// Picker block rows.
    pub picker_rows: u16,
    /// Top gap rows above the footer band.
    pub top_gap_rows: u16,
    /// Whether queued banner/footer gap is active.
    pub footer_gap_active: bool,
    /// Whether a banner is active.
    pub banner_active: bool,
    /// Banner row count.
    pub banner_rows: u16,
    /// Total extra rows contributing to footer reservation.
    pub footer_extra: u16,
    /// Total wrapped input lines.
    pub total_lines: u16,
    /// Whether a picker is shown.
    pub show_picker: bool,
    /// Active picker kind.
    pub picker_kind: PickerKind,
    /// Model picker items.
    pub picker_items: Vec<String>,
    /// File picker items.
    pub file_picker_items: Vec<SearchResult<'static>>,
    /// Selected picker index.
    pub picker_selection_index: usize,
    /// Picker window start index.
    pub picker_window_start: usize,
    /// Whether picker data is loading.
    pub picker_loading: bool,
    /// Whether picker data failed to load.
    pub picker_failed: bool,
    /// Slash completion count.
    pub slash_completion_count: usize,
    /// Slash menu layout when the vertical menu is active.
    pub slash_menu_layout: Option<crate::picker_presentation::SlashMenuLayout>,
    /// Picker anchor column.
    pub picker_start_col: u16,
    /// Whether file approval sizing is active.
    pub file_approval_active: bool,
    /// Whether question rows must fit inside the allocated footer band.
    pub question_active: bool,
}

impl Default for SurfaceFooterMeasurement {
    fn default() -> Self {
        Self {
            active_label: Vec::new(),
            active_label_present: false,
            activity_projection: ActivityProjection::None,
            input_display: String::new(),
            input_cursor: 0,
            input_selection: None,
            input_summary: Summary {
                total_rows: 1,
                cursor: visual_layout::CursorPoint {
                    raw_offset: 0,
                    row_index: 0,
                    content_column: 0,
                },
                anchor: None,
            },
            input_window: VisibleWindow {
                first_row: 0,
                row_count: 1,
            },
            input_extra: 0,
            input_visible: true,
            composer_top_chrome_rows: 1,
            picker_rows: 0,
            top_gap_rows: 0,
            footer_gap_active: false,
            banner_active: false,
            banner_rows: 0,
            footer_extra: 0,
            total_lines: 1,
            show_picker: false,
            picker_kind: PickerKind::ModelStage,
            picker_items: Vec::new(),
            file_picker_items: Vec::new(),
            picker_selection_index: 0,
            picker_window_start: 0,
            picker_loading: false,
            picker_failed: false,
            slash_completion_count: 0,
            slash_menu_layout: None,
            picker_start_col: 1,
            file_approval_active: false,
            question_active: false,
        }
    }
}

impl SurfaceFooterMeasurement {
    fn active_label(&self) -> Option<&str> {
        activity_projection_label(&self.activity_projection).or_else(|| {
            if self.active_label_present {
                std::str::from_utf8(&self.active_label).ok()
            } else {
                None
            }
        })
    }

    /// Whether measured footer reservation differs from committed shell state.
    #[must_use]
    pub fn changes_footer_reservation(&self, shell: &SurfaceFooterShell<'_>) -> bool {
        self.footer_extra != shell.extra_input_rows()
            || self.footer_reserved_base_rows() != shell.footer_reserved_base_rows()
    }

    /// Whether measured growth would replay displaced transcript history.
    #[must_use]
    pub fn replays_displaced_transcript_history(&self, shell: &SurfaceFooterShell<'_>) -> bool {
        let measured_rows = u32::from(self.footer_extra) + u32::from(self.footer_reserved_base_rows());
        let committed_rows = u32::from(shell.extra_input_rows()) + u32::from(shell.footer_reserved_base_rows());
        measured_rows > committed_rows
    }

    /// Invalidation payload derived from measured footer shape.
    #[must_use]
    pub fn frame_invalidation_update(&self) -> FooterExtraUpdate {
        FooterExtraUpdate {
            footer_extra: self.footer_extra,
            footer_reserved_base_rows: self.footer_reserved_base_rows(),
            input_extra: self.input_extra,
            banner_active: self.banner_active,
            picker_rows: self.picker_rows,
            show_picker: self.show_picker,
        }
    }

    /// Base footer rows before expanded input.
    #[must_use]
    pub fn footer_reserved_base_rows(&self) -> u16 {
        footer_layout::reserved_base_rows(self.input_visible, self.composer_top_chrome_rows)
    }

    /// Frame-layout measurement derived from this footer measurement.
    #[must_use]
    pub fn frame_layout_measurement(&self) -> FrameLayoutFooterMeasurement {
        let banner_rows = if self.banner_rows > 0 {
            self.banner_rows
        } else if self.banner_active {
            1
        } else {
            0
        };
        let picker_block_rows = if !self.input_visible {
            self.picker_rows
        } else if self.show_picker {
            self.picker_rows.saturating_add(1)
        } else {
            0
        };
        let input_rows = if self.input_visible {
            self.footer_reserved_base_rows()
                .saturating_add(1)
                .saturating_add(self.input_extra)
        } else {
            3
        };
        let natural_rows = input_rows.saturating_add(banner_rows).saturating_add(picker_block_rows);
        FrameLayoutFooterMeasurement {
            natural_rows,
            min_rows: 1,
            max_rows: natural_rows,
            top_gap_rows: self.top_gap_rows,
            input_rows: if self.input_visible { self.total_lines } else { 0 },
            picker_rows: self.picker_rows,
            banner_rows,
        }
    }

    /// Resolves footer rows for one terminal top anchor.
    #[must_use]
    pub fn frame_layout_rows(&self, terminal_rows: u16, top: u16) -> FooterRows {
        let banner_rows = if self.banner_rows > 0 {
            self.banner_rows
        } else if self.banner_active {
            1
        } else {
            0
        };
        let natural_rows = self.frame_layout_measurement().natural_rows;
        let available_rows = if top > 0 && top <= terminal_rows {
            terminal_rows - top + 1
        } else {
            1
        };
        footer_layout::resolve(footer_layout::Input {
            footer_top_for_extra: top,
            terminal_rows,
            activity_offset: 0,
            extra_input_rows: self.footer_extra,
            input_extra: self.input_extra,
            input_visible: self.input_visible,
            composer_top_chrome_rows: self.composer_top_chrome_rows,
            picker_rows: self.picker_rows,
            banner_active: self.banner_active,
            banner_rows,
            allocated_rows: if self.file_approval_active || self.question_active {
                Some(natural_rows.min(available_rows))
            } else {
                None
            },
        })
    }

    fn actual_planner_input<'a>(
        &'a self,
        ctx: &'a RenderContext<'a>,
        approval: Option<ApprovalProjection<'a, 'a>>,
        place_mid_line_active: bool,
        applied_bottom_reserved_rows: u16,
        transcript_state: Option<FooterTranscriptState>,
    ) -> FooterPlannerInput<'a> {
        let banner_rows = if self.banner_rows > 0 {
            self.banner_rows
        } else if self.banner_active {
            1
        } else {
            0
        };
        FooterPlannerInput {
            active_label: self.active_label().map(str::to_owned),
            activity_projection: self.activity_projection.clone(),
            ctx,
            place_mid_line_active,
            input_extra: self.input_extra,
            input_visible: self.input_visible,
            composer_top_chrome_rows: self.composer_top_chrome_rows,
            picker_rows: self.picker_rows,
            footer_gap_active: self.footer_gap_active,
            banner_active: self.banner_active,
            banner_rows,
            footer_extra_rows: Some(self.footer_extra),
            allocated_rows: if self.file_approval_active || self.question_active {
                Some(self.frame_layout_measurement().natural_rows)
            } else {
                None
            },
            applied_bottom_reserved_rows,
            approval,
            input_display: &self.input_display,
            input_cursor: self.input_cursor,
            input_selection: self.input_selection,
            input_summary: self.input_summary,
            input_window: self.input_window,
            total_lines: self.total_lines,
            show_picker: self.show_picker,
            picker_kind: self.picker_kind,
            picker_items: &[],
            file_picker_items: if self.show_picker && self.picker_kind == PickerKind::File {
                ctx.file_completions
            } else {
                &[]
            },
            picker_selection_index: self.picker_selection_index,
            picker_window_start: self.picker_window_start,
            picker_loading: self.picker_loading,
            picker_failed: self.picker_failed,
            slash_completion_count: self.slash_completion_count,
            slash_menu_layout: self.slash_menu_layout,
            picker_start_col: self.picker_start_col,
            transcript_state,
        }
    }
}

/// Errors surfaced while preparing surface footer frames.
#[derive(Debug, Error)]
pub enum SurfaceFooterError {
    /// Paint-plan validation failed.
    #[error(transparent)]
    PaintPlan(#[from] PaintPlanError),
    /// Frame invalidation could not be recorded.
    #[error(transparent)]
    Invalidation(#[from] crate::transcript_runtime::TranscriptRuntimeError),
    /// Footer invalidation geometry was invalid.
    #[error("invalid footer invalidation geometry")]
    InvalidFooterInvalidationGeometry,
}

impl From<surface_invalidation::GeometryError> for SurfaceFooterError {
    fn from(_: surface_invalidation::GeometryError) -> Self {
        Self::InvalidFooterInvalidationGeometry
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterSurfaceProjectionMode {
    Measurement,
    Reservation,
    Frame,
}

#[derive(Clone, Debug)]
struct FooterSurfaceActivity {
    projection: ActivityProjection,
    active_label: Option<String>,
}

#[derive(Debug)]
struct FooterSurfaceProjection<'a> {
    active_label: Option<String>,
    activity_projection: ActivityProjection,
    input_display: &'a str,
    input_cursor: usize,
    input_selection: Option<Span>,
    input_summary: Summary,
    input_window: VisibleWindow,
    input_extra: u16,
    input_visible: bool,
    composer_top_chrome_rows: u16,
    picker_rows: u16,
    top_gap_rows: u16,
    footer_gap_active: bool,
    banner_active: bool,
    banner_rows: u16,
    footer_extra: u16,
    total_lines: u16,
    show_picker: bool,
    picker_kind: PickerKind,
    picker_items: &'a [&'a str],
    file_picker_items: &'a [SearchResult<'a>],
    picker_selection_index: usize,
    picker_window_start: usize,
    picker_loading: bool,
    picker_failed: bool,
    slash_completion_count: usize,
    slash_menu_layout: Option<crate::picker_presentation::SlashMenuLayout>,
    picker_start_col: u16,
    file_approval_active: bool,
    question_active: bool,
    allocated_rows: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BottomReservationState {
    place_mid_line_active: bool,
    applied_bottom_reserved_rows: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BottomReservationTraceAnchor {
    cursor_row: u16,
    cursor_col: u16,
    last_visible_row: u16,
}

#[derive(Debug)]
struct RawInputGeometry {
    summary: Summary,
    window: VisibleWindow,
    total_lines: u16,
    input_extra: u16,
    slash_completion_count: usize,
    show_slash_query: bool,
    picker_start_col: u16,
}

#[derive(Clone, Copy, Debug)]
struct RawInputMode {
    input_visible: bool,
    modal_active: bool,
    show_model_query: bool,
    show_file_query: bool,
}

mod constants;
use constants::APPEARANCE_MENU_ROW_COUNT;

fn active_label_hash(active_label: Option<&str>) -> u64 {
    active_label.map_or(0, |label| {
        let mut hasher = DefaultHasher::new();
        label.hash(&mut hasher);
        hasher.finish()
    })
}

fn active_label_len(active_label: Option<&str>) -> usize {
    active_label.map_or(0, str::len)
}

fn bottom_reservation_trace_anchor_from_transcript(state: FooterTranscriptState) -> BottomReservationTraceAnchor {
    BottomReservationTraceAnchor {
        cursor_row: state.cursor_row,
        cursor_col: state.cursor_col,
        last_visible_row: state.selection.last_visible_row,
    }
}

fn bottom_reservation_trace_anchor_from_shell(shell: &SurfaceFooterShell<'_>) -> BottomReservationTraceAnchor {
    BottomReservationTraceAnchor {
        cursor_row: shell.cursor_row(),
        cursor_col: shell.cursor_col(),
        last_visible_row: shell.runtime.viewport.last_visible_transcript_last_row,
    }
}

fn steering_banner_rows_for_layout(
    ctx: &RenderContext<'_>,
    terminal_cols: u16,
    terminal_rows: u16,
    input_visible: bool,
    composer_top_chrome_rows: u16,
    input_extra: u16,
) -> u16 {
    let requested = crate::footer_render_input::steering_banner_rows(ctx, terminal_cols);
    clamp_steering_banner_rows(
        requested,
        terminal_rows,
        input_visible,
        composer_top_chrome_rows,
        input_extra,
    )
}

/// Caps steering-banner rows so the composer and picker still fit.
#[must_use]
pub fn clamp_steering_banner_rows(
    requested: u16,
    terminal_rows: u16,
    input_visible: bool,
    composer_top_chrome_rows: u16,
    input_extra: u16,
) -> u16 {
    if requested == 0 {
        return 0;
    }
    let non_banner_rows = if input_visible {
        footer_layout::reserved_base_rows(true, composer_top_chrome_rows)
            .saturating_add(1)
            .saturating_add(input_extra)
    } else {
        3
    };
    requested.min(terminal_rows.saturating_sub(non_banner_rows))
}

fn compact_command_menu_row_count(projection: &CompactCommandMenuProjection<'_>) -> u16 {
    match *projection {
        CompactCommandMenuProjection::Statusline(_) => 2 + 6,
        CompactCommandMenuProjection::Sandbox(_) => 2 + 1,
        CompactCommandMenuProjection::Usage(usage) => {
            u16::try_from(crate::footer_usage::desired_row_count(&usage)).unwrap_or(u16::MAX)
        }
        CompactCommandMenuProjection::Workspace(workspace) => {
            5 + workspace.entries.len().min(usize::from(u16::MAX)) as u16
        }
        CompactCommandMenuProjection::Model(model) => crate::footer_model_menu::menu_row_count(model, u16::MAX),
        CompactCommandMenuProjection::Mcp(mcp) => mcp.row_count(),
        CompactCommandMenuProjection::Panel(panel) => panel.row_count(),
        CompactCommandMenuProjection::Session(session) => {
            crate::footer_resume_menu::menu_row_count(session, u16::MAX, crate::footer_resume_menu::MAX_INLINE_ROWS)
        }
    }
}

fn measure_raw_input_geometry(
    ctx: &RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'_>,
    terminal_cols: u16,
    content_bottom: u16,
    mode: RawInputMode,
) -> RawInputGeometry {
    let display_input = if ctx.queued_editor_active() { "" } else { composer.text };
    let display_cursor = if ctx.queued_editor_active() { 0 } else { composer.cursor };
    let raw_anchor = if ctx.queued_editor_active() {
        None
    } else if mode.show_model_query {
        Some(ctx.model_completion_anchor)
    } else if mode.show_file_query {
        Some(ctx.file_completion_anchor)
    } else {
        None
    };
    let source = visual_layout::Source::new(display_input.as_bytes(), display_cursor, terminal_cols);
    let summary = visual_layout::summarize(source, raw_anchor);
    let capped = capped_input_rows(summary.total_rows, content_bottom, mode.input_visible);
    let window = visual_layout::visible_window(summary.cursor.row_index, summary.total_rows, capped.row_limit);
    let show_slash_query =
        !mode.modal_active && !mode.show_model_query && !mode.show_file_query && composer.text.starts_with('/');
    let slash_completion_count = if show_slash_query {
        composer.text.len().saturating_sub(1)
    } else {
        0
    };
    let picker_start_col = if mode.show_model_query || mode.show_file_query || show_slash_query {
        visual_layout::projected_anchor_column(summary, terminal_cols)
    } else {
        1
    };
    RawInputGeometry {
        summary,
        window,
        total_lines: capped.total_lines,
        input_extra: capped.input_extra,
        slash_completion_count,
        show_slash_query,
        picker_start_col,
    }
}

fn footer_surface_activity_resolve(
    buf: &mut [u8; 256],
    shell: &TranscriptRuntime,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
) -> FooterSurfaceActivity {
    let projection = frame_owned_activity_projection(buf, shell, ctx, approval.is_some());
    FooterSurfaceActivity {
        active_label: activity_projection_label(&projection).map(str::to_owned),
        projection,
    }
}

fn build_footer_surface_projection<'a>(
    shell: &TranscriptRuntime,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &'a RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'a>,
    activity: FooterSurfaceActivity,
    mode: FooterSurfaceProjectionMode,
) -> Result<FooterSurfaceProjection<'a>, SurfaceFooterError> {
    let viewer_active = ctx.transcript_depth.active();
    let activity_projection = if viewer_active {
        ActivityProjection::None
    } else {
        activity.projection.clone()
    };
    let active_label = if viewer_active {
        None
    } else {
        activity.active_label.clone()
    };
    let approval_active = approval.is_some();
    let question_projection = match mode {
        FooterSurfaceProjectionMode::Reservation => None,
        FooterSurfaceProjectionMode::Measurement | FooterSurfaceProjectionMode::Frame => {
            if !viewer_active && !approval_active {
                ctx.question
            } else {
                None
            }
        }
    };
    let appearance_active =
        !viewer_active && !approval_active && question_projection.is_none() && ctx.appearance_menu.active;
    let compact_command_menu =
        if !viewer_active && !approval_active && question_projection.is_none() && !appearance_active {
            active_compact_command_menu(ctx)
        } else {
            None
        };
    let compact_command_active = compact_command_menu.is_some();
    let modal_active = !viewer_active
        && match mode {
            FooterSurfaceProjectionMode::Reservation => approval_active || appearance_active || compact_command_active,
            FooterSurfaceProjectionMode::Measurement | FooterSurfaceProjectionMode::Frame => {
                approval_active || question_projection.is_some() || appearance_active || compact_command_active
            }
        };
    let input_visible = ctx.composer_visible && !modal_active && !viewer_active;
    let composer_top_chrome_rows = composer_top_chrome_rows(input_visible, ctx.input_appearance, ctx.maxxing_mode);
    let show_auth_picker = !viewer_active && !modal_active && !ctx.stream.active && ctx.auth_picker.active;
    let show_skills_query = !viewer_active && !show_auth_picker && !modal_active && ctx.skills_menu.active;
    let stream_suppresses_file_query = ctx.stream.active && !ctx.queued_editor_active();
    let show_model_query = !viewer_active
        && !show_auth_picker
        && !show_skills_query
        && !modal_active
        && !ctx.stream.active
        && ctx.model_query_active;
    let show_file_query = !viewer_active
        && !show_skills_query
        && !modal_active
        && !stream_suppresses_file_query
        && ctx.file_query_active
        && !show_model_query;
    let geometry = measure_raw_input_geometry(
        ctx,
        composer,
        shell.layout.cols(),
        shell.layout.content_bottom(),
        RawInputMode {
            input_visible,
            modal_active,
            show_model_query,
            show_file_query,
        },
    );
    let show_slash_query = !show_auth_picker && !show_skills_query && geometry.show_slash_query;
    let show_picker = show_auth_picker || show_skills_query || show_model_query || show_file_query || show_slash_query;
    let picker_items = if show_model_query { ctx.model_completions } else { &[] };
    let file_picker_items = if show_file_query { ctx.file_completions } else { &[] };
    let picker_selection_index = if show_slash_query {
        composer.slash_completion_index
    } else if show_auth_picker {
        ctx.auth_picker.selected_index()
    } else if show_skills_query {
        ctx.skills_menu.selected_index
    } else if show_model_query {
        ctx.model_completion_index
    } else if show_file_query {
        ctx.file_completion_index
    } else {
        0
    };
    let picker_window_start = if show_slash_query {
        composer.slash_completion_window_start
    } else if show_skills_query {
        ctx.skills_menu.window_start
    } else if show_model_query {
        ctx.model_completion_window_start
    } else if show_file_query {
        ctx.file_completion_window_start
    } else {
        0
    };
    let picker_loading = if show_model_query {
        ctx.model_completions_loading
    } else if show_file_query {
        ctx.file_completions_loading
    } else {
        false
    };
    let picker_failed = if show_model_query {
        ctx.model_completions_failed
    } else if show_file_query {
        ctx.file_completions_failed
    } else {
        false
    };
    let picker_kind = if show_slash_query {
        PickerKind::Slash
    } else if show_auth_picker {
        PickerKind::Auth
    } else if show_skills_query {
        PickerKind::Skills
    } else if show_model_query {
        PickerKind::ModelStage
    } else if show_file_query {
        PickerKind::File
    } else {
        PickerKind::ModelStage
    };
    let sizing_request = approval.map(|projection| projection.request());
    let file_request = sizing_request.and_then(|request| request.file());
    let banner_rows = if viewer_active {
        0
    } else {
        steering_banner_rows_for_layout(
            ctx,
            shell.layout.cols(),
            shell.layout.rows(),
            input_visible,
            composer_top_chrome_rows,
            geometry.input_extra,
        )
    };
    let banner_active = match mode {
        FooterSurfaceProjectionMode::Reservation => modal_active || banner_rows > 0,
        FooterSurfaceProjectionMode::Measurement | FooterSurfaceProjectionMode::Frame => banner_rows > 0,
    };
    let list_picker_rows = active_list_picker_reserved_rows(shell.layout.rows(), geometry.input_extra, banner_rows);
    let slash_menu_layout = if show_slash_query {
        slash_menu_layout(
            ctx.slash_registry,
            composer.text,
            ctx.skills_menu.items,
            picker_selection_index,
            picker_window_start,
            PickerSpace {
                terminal_rows: shell.layout.rows(),
                input_extra: geometry.input_extra,
                banner_rows,
            },
        )
    } else {
        None
    };
    let picker_rows = if let Some(request) = sizing_request {
        if let Some(file_request) = file_request {
            crate::footer_approval_ui::file_approval_picker_rows(file_request)
        } else {
            crate::footer_approval_ui::inline_approval_panel_rows_for_command(
                request.label(),
                crate::footer_approval_ui::approval_command_display(request).as_deref(),
                shell.layout.cols(),
                shell.layout.rows(),
            )
        }
    } else if let Some(question) = question_projection {
        crate::question_ui::question_panel_rows_for_layout(
            crate::question_ui::QuestionPanel {
                current: question.current_entry,
            },
            shell.layout.cols(),
        )
        .min(
            shell
                .layout
                .rows()
                .saturating_sub(banner_rows)
                .saturating_sub(footer_layout::reserved_base_rows(false, 1)),
        )
    } else if appearance_active {
        APPEARANCE_MENU_ROW_COUNT.min(shell.layout.rows().saturating_sub(3))
    } else if let Some(menu) = compact_command_menu {
        let rows = compact_command_menu_row_count(&menu);
        let effort_menu = matches!(menu, CompactCommandMenuProjection::Model(model) if model.options.is_some_and(|options| options.current.is_some()));
        let budgeted = if matches!(menu, CompactCommandMenuProjection::Panel(_)) || effort_menu {
            rows.min(inline_picker_row_budget_capped(
                shell.layout.rows(),
                geometry.input_extra,
                banner_rows,
                crate::footer_info_panel::MAX_PANEL_ROWS,
            ))
        } else {
            rows
        };
        budgeted.min(shell.layout.rows().saturating_sub(3))
    } else if show_auth_picker {
        auth_picker_reserved_rows(&ctx.auth_picker, shell.layout.rows(), geometry.input_extra, banner_rows)
    } else if let Some(layout) = slash_menu_layout {
        layout.row_count
    } else if show_slash_query && geometry.slash_completion_count == 0 {
        picker_row_count(0)
    } else if show_file_query {
        file_picker_reserved_rows(shell.layout.rows(), geometry.input_extra, banner_rows)
    } else if show_picker {
        list_picker_rows
    } else {
        0
    };
    let allocated_rows = match mode {
        FooterSurfaceProjectionMode::Measurement => None,
        FooterSurfaceProjectionMode::Reservation | FooterSurfaceProjectionMode::Frame => file_request
            .map(|file_request| {
                crate::footer_approval_ui::file_approval_desired_rows(file_request.preview())
                    .saturating_add(banner_rows)
            })
            .or_else(|| {
                question_projection.map(|_| {
                    picker_rows
                        .saturating_add(banner_rows)
                        .saturating_add(footer_layout::reserved_base_rows(false, 1))
                })
            }),
    };
    let picker_extra = if modal_active {
        picker_rows
    } else if show_picker {
        picker_rows.saturating_add(1)
    } else {
        0
    };
    Ok(FooterSurfaceProjection {
        active_label,
        activity_projection,
        input_display: if ctx.queued_editor_active() { "" } else { composer.text },
        input_cursor: if ctx.queued_editor_active() { 0 } else { composer.cursor },
        input_selection: if ctx.queued_editor_active() {
            None
        } else {
            composer.selection
        },
        input_summary: geometry.summary,
        input_window: geometry.window,
        input_extra: geometry.input_extra,
        input_visible,
        composer_top_chrome_rows,
        picker_rows,
        top_gap_rows: u16::from(viewer_active || modal_active),
        footer_gap_active: !viewer_active && (modal_active || !ctx.steering_messages.is_empty()),
        banner_active,
        banner_rows,
        footer_extra: geometry
            .input_extra
            .saturating_add(banner_rows)
            .saturating_add(picker_extra),
        total_lines: geometry.total_lines,
        show_picker,
        picker_kind,
        picker_items,
        file_picker_items,
        picker_selection_index,
        picker_window_start,
        picker_loading,
        picker_failed,
        slash_completion_count: geometry.slash_completion_count,
        slash_menu_layout,
        picker_start_col: geometry.picker_start_col,
        file_approval_active: file_request.is_some(),
        question_active: question_projection.is_some(),
        allocated_rows,
    })
}

fn append_activity_labels(
    primary: &mut Vec<u8>,
    tool: &mut Vec<u8>,
    projection: &ActivityProjection,
    ctx: &RenderContext<'_>,
    cols: u16,
) -> Result<(), SurfaceFooterError> {
    let mut primary_buf = [0_u8; 256];
    let label = activity_fallback_label(&mut primary_buf, projection, &ctx.stream);
    primary.extend_from_slice(label.as_bytes());
    append_activity_tool_label(tool, projection, cols);
    Ok(())
}

struct FooterFrameTraceInput {
    rows: FooterRows,
    activity: ActivityPlacement,
    footer_clean_allowed: bool,
    force_redraw: bool,
}

fn record_footer_frame_trace(
    shell: &mut SurfaceFooterShell<'_>,
    ctx: &RenderContext<'_>,
    input: FooterFrameTraceInput,
) -> bool {
    let activity_kind_id = match input.activity {
        ActivityPlacement::None => 0,
        ActivityPlacement::TransientRow { .. } => 1,
        ActivityPlacement::OverlayEntry(_) => 2,
    };
    let trace_external_invalid = !input.footer_clean_allowed && shell.runtime.paint_trace.transcript_log_frame;
    let footer_trace_frame = !shell.footer_trace.footer_initialized
        || shell.footer_trace.footer_top != input.rows.top
        || shell.footer_trace.footer_input_base != input.rows.input_base
        || shell.footer_trace.footer_hint != input.rows.hint
        || shell.footer_trace.footer_activity_row != input.activity.row()
        || shell.footer_trace.footer_activity_reserved != input.activity.reserved_footer_rows()
        || shell.footer_trace.footer_activity_kind != activity_kind_id
        || trace_external_invalid;
    shell.footer_trace.footer_initialized = true;
    shell.footer_trace.footer_top = input.rows.top;
    shell.footer_trace.footer_input_base = input.rows.input_base;
    shell.footer_trace.footer_hint = input.rows.hint;
    shell.footer_trace.footer_activity_row = input.activity.row();
    shell.footer_trace.footer_activity_reserved = input.activity.reserved_footer_rows();
    shell.footer_trace.footer_activity_kind = activity_kind_id;
    let _ = (shell, ctx, input.force_redraw, activity_kind_id);
    footer_trace_frame
}

struct SurfaceFooterFrameAssembly<'a> {
    paint: PaintPlan,
    planner_input: FooterPlannerInput<'a>,
    activity_projection: ActivityProjection,
    trace_paint_frame: bool,
}

fn assemble_surface_footer_frame(
    shell: &mut SurfaceFooterShell<'_>,
    assembly: SurfaceFooterFrameAssembly<'_>,
) -> Result<SurfaceFooterFrame, SurfaceFooterError> {
    let mut paint = assembly.paint;
    let ctx = assembly.planner_input.ctx;
    let composed = compose_footer_frame(shell, &assembly.planner_input, assembly.paint)?;
    if let Some(cursor) = paint.cursor_target {
        paint.cursor_target = Some(crate::paint_plan::FrameCursorTarget {
            row: composed.cursor.row,
            col: composed.cursor.col,
            visible: cursor.visible,
        });
    }
    paint.validate()?;
    let mut activity_label = Vec::new();
    let mut tool_activity_label = Vec::new();
    append_activity_labels(
        &mut activity_label,
        &mut tool_activity_label,
        &assembly.activity_projection,
        ctx,
        shell.layout().cols(),
    )?;
    Ok(SurfaceFooterFrame {
        paint,
        composed,
        activity_label,
        tool_activity_label,
        shimmer_pos: ctx.shimmer_pos,
        thinking_blink: activity_blink_visible(&ctx.stream, trogonai_harness_types::UnixMillis::new(ctx.now_ms)),
        trace_paint_frame: assembly.trace_paint_frame,
    })
}

/// Retargets composed footer rows after a paint-plan footer band moves.
pub fn retarget_surface_footer_frame(frame: &mut SurfaceFooterFrame, requested_plan: PaintPlan) {
    let mut plan = requested_plan;
    let old_footer = frame.paint.footer;
    for row in &mut frame.composed.rows {
        row.row = retarget_footer_row(row.row, old_footer, plan.footer);
    }
    frame.composed.cursor.row = retarget_footer_row(frame.composed.cursor.row, old_footer, plan.footer);
    if let Some(cursor) = plan.cursor_target {
        plan.cursor_target = Some(crate::paint_plan::FrameCursorTarget {
            row: frame.composed.cursor.row,
            col: frame.composed.cursor.col,
            visible: cursor.visible,
        });
    }
    frame.paint = plan;
}

fn retarget_footer_row(row: u16, old_footer: FooterRows, new_footer: FooterRows) -> u16 {
    if row < old_footer.top || row > old_footer.hint {
        row
    } else {
        new_footer.top.saturating_add(row - old_footer.top)
    }
}

/// Returns whether an inline command approval fits in the terminal.
#[must_use]
pub fn command_approval_fits_inline(label: &str, command: Option<&str>, layout: Layout, queued_rows: usize) -> bool {
    let picker_rows =
        crate::footer_approval_ui::inline_approval_panel_rows_for_command(label, command, layout.cols(), layout.rows());
    let banner_rows = u16::try_from(queued_rows.min(usize::from(u16::MAX))).unwrap_or(u16::MAX);
    let measurement = SurfaceFooterMeasurement {
        input_visible: false,
        picker_rows,
        banner_active: banner_rows > 0,
        banner_rows,
        ..SurfaceFooterMeasurement::default()
    };
    measurement.frame_layout_measurement().natural_rows <= layout.rows()
}

/// Measures footer requirements for the current render context.
pub fn measure_surface_footer(
    shell: &TranscriptRuntime,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'_>,
) -> Result<SurfaceFooterMeasurement, SurfaceFooterError> {
    let mut measurement = SurfaceFooterMeasurement::default();
    let mut active_buf = [0_u8; 256];
    let activity = footer_surface_activity_resolve(&mut active_buf, shell, approval, ctx);
    let projection = build_footer_surface_projection(
        shell,
        approval,
        ctx,
        composer,
        activity,
        FooterSurfaceProjectionMode::Measurement,
    )?;
    let activity_projection = projection.activity_projection.clone();
    match &activity_projection {
        ActivityProjection::None => {}
        ActivityProjection::ToolSlot { thinking_label, .. } => {
            if let Some(label) = thinking_label {
                measurement.active_label.extend_from_slice(label.as_bytes());
                measurement.active_label_present = true;
            }
            measurement.activity_projection = activity_projection;
        }
        ActivityProjection::TurnThinking { label, .. } => {
            measurement.active_label.extend_from_slice(label.as_bytes());
            measurement.active_label_present = true;
            measurement.activity_projection = activity_projection;
        }
    }
    measurement.input_display = projection.input_display.to_owned();
    measurement.input_cursor = projection.input_cursor;
    measurement.input_selection = projection.input_selection;
    measurement.input_summary = projection.input_summary;
    measurement.input_window = projection.input_window;
    measurement.total_lines = projection.total_lines;
    measurement.input_extra = projection.input_extra;
    measurement.composer_top_chrome_rows = projection.composer_top_chrome_rows;
    measurement.slash_completion_count = projection.slash_completion_count;
    measurement.slash_menu_layout = projection.slash_menu_layout;
    measurement.input_visible = projection.input_visible;
    measurement.show_picker = projection.show_picker;
    measurement.picker_items = projection.picker_items.iter().map(|s| (*s).to_owned()).collect();
    measurement.picker_selection_index = projection.picker_selection_index;
    measurement.picker_window_start = projection.picker_window_start;
    measurement.picker_loading = projection.picker_loading;
    measurement.picker_failed = projection.picker_failed;
    measurement.picker_kind = projection.picker_kind;
    measurement.picker_start_col = projection.picker_start_col;
    measurement.file_approval_active = projection.file_approval_active;
    measurement.question_active = projection.question_active;
    measurement.picker_rows = projection.picker_rows;
    measurement.top_gap_rows = projection.top_gap_rows;
    measurement.footer_gap_active = projection.footer_gap_active;
    measurement.banner_active = projection.banner_active;
    measurement.banner_rows = projection.banner_rows;
    if measurement.footer_gap_active
        && let ActivityProjection::ToolSlot { .. } = measurement.activity_projection
    {
        measurement.activity_projection = ActivityProjection::None;
    }
    measurement.footer_extra = projection.footer_extra;
    Ok(measurement)
}

/// Builds a surface footer frame from a measured footer and paint plan.
pub fn prepare_measured_surface_footer_frame_for_plan(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
    measurement: &SurfaceFooterMeasurement,
    plan: PaintPlan,
    attempt_invalidations: FrameInvalidationSet,
) -> Result<SurfaceFooterFrame, SurfaceFooterError> {
    let mut paint = plan;
    let footer_reservation_changed = measurement.changes_footer_reservation(shell);
    append_measured_footer_extra_invalidation(
        shell,
        &mut paint,
        force_redraw,
        measurement.frame_invalidation_update(),
    )?;
    merge_attempt_invalidations(attempt_invalidations, &mut paint);
    if footer_reservation_changed {
        paint.footer_clean_allowed = false;
    }
    paint.validate()?;
    let footer_trace_frame = record_footer_frame_trace(
        shell,
        ctx,
        FooterFrameTraceInput {
            rows: paint.footer,
            activity: paint.activity,
            footer_clean_allowed: paint.footer_clean_allowed,
            force_redraw: *force_redraw,
        },
    );
    assemble_surface_footer_frame(
        shell,
        SurfaceFooterFrameAssembly {
            paint,
            planner_input: measurement.actual_planner_input(ctx, approval, false, 0, None),
            activity_projection: measurement.activity_projection.clone(),
            trace_paint_frame: footer_trace_frame,
        },
    )
}

/// Commits a prepared surface footer frame into the shell viewport.
pub fn commit_surface_footer_frame(
    shell: &mut SurfaceFooterShell<'_>,
    frame: &mut SurfaceFooterFrame,
    measurement: Option<&SurfaceFooterMeasurement>,
) {
    let mut geometry = footer_geometry_for_rows(frame.paint.footer, frame.paint.activity);
    if let Some(measured) = measurement {
        shell.set_extra_input_rows(measured.footer_extra);
        shell.set_footer_reserved_base_rows(measured.footer_reserved_base_rows());
        let input_row_count = measured.input_window.row_count.min(usize::from(u16::MAX)) as u16;
        if measured.input_visible && input_row_count > 0 && geometry.input_base >= input_row_count {
            geometry.input_first = geometry.input_base - (input_row_count - 1);
            geometry.input_window_first = measured.input_window.first_row;
        }
    }
    shell
        .footer_viewport
        .install_composed_frame(geometry, &mut frame.composed);
    shell.footer_viewport.trace_paint_frame = frame.trace_paint_frame;
}

/// Returns the transcript snapshot used for footer reservation.
#[must_use]
pub fn current_surface_footer_transcript_state(shell: &TranscriptRuntime) -> FooterTranscriptState {
    FooterTranscriptState {
        selection: current_viewport_selection(shell),
        cursor_row: shell.store.cursor_row,
        cursor_col: shell.store.cursor_col,
        replaceable_row: shell.viewport.replaceable_row,
        bottom_reserved_rows: shell.viewport.last_paint_bottom_reserved_rows,
    }
}

/// Resolves bottom reservation rows before frame preparation.
pub fn resolve_surface_footer_reservation(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'_>,
    transcript_state: FooterTranscriptState,
) -> Result<SurfaceFooterReservation, SurfaceFooterError> {
    let mut active_buf = [0_u8; 256];
    let activity = footer_surface_activity_resolve(&mut active_buf, shell.runtime, approval, ctx);
    let activity_projection = activity.projection.clone();
    let active_label = activity.active_label.clone();
    let trace = bottom_reservation_trace_anchor_from_transcript(transcript_state);
    let mut bottom_reservation = BottomReservationState::default();
    let input_visible_for_transient = ctx.composer_visible && approval.is_none();
    let composer_top_chrome_rows_for_transient =
        composer_top_chrome_rows(input_visible_for_transient, ctx.input_appearance, ctx.maxxing_mode);
    let banner_rows_for_transient = steering_banner_rows_for_layout(
        ctx,
        shell.layout().cols(),
        shell.layout().rows(),
        input_visible_for_transient,
        composer_top_chrome_rows_for_transient,
        0,
    );
    let banner_active_for_transient = approval.is_some() || banner_rows_for_transient > 0;
    let transient_input = FooterPlannerInput {
        active_label: active_label.clone(),
        activity_projection: activity_projection.clone(),
        ctx,
        place_mid_line_active: bottom_reservation.place_mid_line_active,
        input_extra: 0,
        input_visible: input_visible_for_transient,
        composer_top_chrome_rows: composer_top_chrome_rows_for_transient,
        picker_rows: 0,
        banner_active: banner_active_for_transient,
        banner_rows: banner_rows_for_transient,
        transcript_state: Some(transcript_state),
        ..FooterPlannerInput::default(ctx)
    };
    let mut frame_plan = plan_footer_paint(shell, &transient_input);
    apply_prepared_transient_reservation(&mut bottom_reservation, &frame_plan, active_label.as_deref(), trace);
    let projection = build_footer_surface_projection(
        shell.runtime,
        approval,
        ctx,
        composer,
        activity,
        FooterSurfaceProjectionMode::Reservation,
    )?;
    if apply_reservation_footer_extra_update(
        shell,
        force_redraw,
        FooterExtraUpdate {
            footer_extra: projection.footer_extra,
            footer_reserved_base_rows: footer_layout::reserved_base_rows(
                projection.input_visible,
                projection.composer_top_chrome_rows,
            ),
            input_extra: projection.input_extra,
            banner_active: projection.banner_active,
            picker_rows: projection.picker_rows,
            show_picker: projection.show_picker,
        },
    )? {
        bottom_reservation.applied_bottom_reserved_rows = 0;
    }
    let reservation_input = FooterPlannerInput {
        active_label: active_label.clone(),
        activity_projection,
        ctx,
        place_mid_line_active: bottom_reservation.place_mid_line_active,
        input_extra: projection.input_extra,
        input_visible: projection.input_visible,
        composer_top_chrome_rows: projection.composer_top_chrome_rows,
        picker_rows: projection.picker_rows,
        slash_completion_count: projection.slash_completion_count,
        banner_active: projection.banner_active,
        banner_rows: projection.banner_rows,
        allocated_rows: projection.allocated_rows,
        applied_bottom_reserved_rows: bottom_reservation.applied_bottom_reserved_rows,
        transcript_state: Some(transcript_state),
        ..FooterPlannerInput::default(ctx)
    };
    frame_plan = plan_footer_paint(shell, &reservation_input);
    apply_resolved_bottom_reservation(
        shell,
        &mut frame_plan,
        &mut bottom_reservation,
        active_label.as_deref(),
        trace,
        force_redraw,
        &reservation_input,
    );
    let _ = frame_plan;
    Ok(SurfaceFooterReservation {
        bottom_reserved_rows: bottom_reservation.applied_bottom_reserved_rows,
        place_mid_line_active: bottom_reservation.place_mid_line_active,
        precomputed: true,
        transcript_state: None,
    })
}

/// Prepares a surface footer frame using a precomputed reservation.
pub fn prepare_surface_footer_frame_with_reservation(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'_>,
    reservation: SurfaceFooterReservation,
    attempt_invalidations: FrameInvalidationSet,
) -> Result<SurfaceFooterFrame, SurfaceFooterError> {
    prepare_surface_footer_frame_internal(
        shell,
        force_redraw,
        approval,
        ctx,
        composer,
        reservation,
        attempt_invalidations,
    )
}

fn prepare_surface_footer_frame_internal(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    approval: Option<ApprovalProjection<'_, '_>>,
    ctx: &RenderContext<'_>,
    composer: SurfaceFooterComposerInput<'_>,
    reservation: SurfaceFooterReservation,
    attempt_invalidations: FrameInvalidationSet,
) -> Result<SurfaceFooterFrame, SurfaceFooterError> {
    let mut active_buf = [0_u8; 256];
    let activity = footer_surface_activity_resolve(&mut active_buf, shell.runtime, approval, ctx);
    let activity_projection = activity.projection.clone();
    let active_label = activity.active_label.clone();
    let trace = bottom_reservation_trace_anchor_from_shell(shell);
    let mut bottom_reservation = BottomReservationState {
        place_mid_line_active: reservation.place_mid_line_active,
        applied_bottom_reserved_rows: reservation.bottom_reserved_rows,
    };
    if !reservation.precomputed {
        let input_visible_for_transient = ctx.composer_visible && approval.is_none();
        let composer_top_chrome_rows_for_transient =
            composer_top_chrome_rows(input_visible_for_transient, ctx.input_appearance, ctx.maxxing_mode);
        let banner_rows_for_transient = steering_banner_rows_for_layout(
            ctx,
            shell.layout().cols(),
            shell.layout().rows(),
            input_visible_for_transient,
            composer_top_chrome_rows_for_transient,
            0,
        );
        let banner_active_for_transient = approval.is_some() || banner_rows_for_transient > 0;
        let precomputed_input = FooterPlannerInput {
            active_label: active_label.clone(),
            activity_projection: activity_projection.clone(),
            ctx,
            place_mid_line_active: bottom_reservation.place_mid_line_active,
            input_extra: 0,
            input_visible: input_visible_for_transient,
            composer_top_chrome_rows: composer_top_chrome_rows_for_transient,
            picker_rows: 0,
            footer_gap_active: banner_active_for_transient,
            banner_active: banner_rows_for_transient > 0,
            banner_rows: banner_rows_for_transient,
            ..FooterPlannerInput::default(ctx)
        };
        let frame_plan = plan_footer_paint(shell, &precomputed_input);
        bottom_reservation.applied_bottom_reserved_rows = 0;
        apply_prepared_transient_reservation(&mut bottom_reservation, &frame_plan, active_label.as_deref(), trace);
    }
    let projection = build_footer_surface_projection(
        shell.runtime,
        approval,
        ctx,
        composer,
        activity,
        FooterSurfaceProjectionMode::Frame,
    )?;
    let footer_extra_update = FooterExtraUpdate {
        footer_extra: projection.footer_extra,
        footer_reserved_base_rows: footer_layout::reserved_base_rows(
            projection.input_visible,
            projection.composer_top_chrome_rows,
        ),
        input_extra: projection.input_extra,
        banner_active: projection.footer_gap_active,
        picker_rows: projection.picker_rows,
        show_picker: projection.show_picker,
    };
    let footer_extra_invalidation = frame_footer_extra_invalidation(shell, footer_extra_update)?;
    if apply_frame_footer_extra_update(shell, force_redraw, footer_extra_update) && !reservation.precomputed {
        bottom_reservation.applied_bottom_reserved_rows = 0;
    }
    let frame_input = FooterPlannerInput {
        active_label: active_label.clone(),
        activity_projection: projection.activity_projection.clone(),
        ctx,
        place_mid_line_active: bottom_reservation.place_mid_line_active,
        input_extra: projection.input_extra,
        input_visible: projection.input_visible,
        composer_top_chrome_rows: projection.composer_top_chrome_rows,
        picker_rows: projection.picker_rows,
        footer_gap_active: projection.footer_gap_active,
        banner_active: projection.banner_active,
        banner_rows: projection.banner_rows,
        footer_extra_rows: Some(projection.footer_extra),
        allocated_rows: projection.allocated_rows,
        applied_bottom_reserved_rows: bottom_reservation.applied_bottom_reserved_rows,
        approval,
        input_display: projection.input_display,
        input_cursor: projection.input_cursor,
        input_selection: projection.input_selection,
        input_summary: projection.input_summary,
        input_window: projection.input_window,
        total_lines: projection.total_lines,
        show_picker: projection.show_picker,
        picker_kind: projection.picker_kind,
        picker_items: projection.picker_items,
        file_picker_items: projection.file_picker_items,
        picker_selection_index: projection.picker_selection_index,
        picker_window_start: projection.picker_window_start,
        picker_loading: projection.picker_loading,
        picker_failed: projection.picker_failed,
        slash_completion_count: projection.slash_completion_count,
        slash_menu_layout: projection.slash_menu_layout,
        picker_start_col: projection.picker_start_col,
        transcript_state: reservation.transcript_state,
    };
    let mut frame_plan = plan_footer_paint(shell, &frame_input);
    if !reservation.precomputed {
        apply_resolved_bottom_reservation(
            shell,
            &mut frame_plan,
            &mut bottom_reservation,
            active_label.as_deref(),
            trace,
            force_redraw,
            &frame_input,
        );
    }
    if let Some(range) = footer_extra_invalidation {
        footer_paint_plan::append_footer_frame_invalidation(&mut frame_plan.paint.invalidation, range);
    }
    merge_attempt_invalidations(attempt_invalidations, &mut frame_plan.paint);
    let mut structural_plan = frame_plan.paint;
    structural_plan.cursor_target = None;
    structural_plan.validate()?;
    let footer_trace_frame = record_footer_frame_trace(
        shell,
        ctx,
        FooterFrameTraceInput {
            rows: frame_plan.paint.footer,
            activity: frame_plan.paint.activity,
            footer_clean_allowed: frame_plan.paint.footer_clean_allowed,
            force_redraw: *force_redraw,
        },
    );
    assemble_surface_footer_frame(
        shell,
        SurfaceFooterFrameAssembly {
            paint: frame_plan.paint,
            planner_input: FooterPlannerInput {
                active_label: projection.active_label,
                activity_projection: projection.activity_projection.clone(),
                ctx,
                place_mid_line_active: bottom_reservation.place_mid_line_active,
                applied_bottom_reserved_rows: bottom_reservation.applied_bottom_reserved_rows,
                input_display: projection.input_display,
                input_cursor: projection.input_cursor,
                input_selection: projection.input_selection,
                input_summary: projection.input_summary,
                input_window: projection.input_window,
                input_extra: projection.input_extra,
                input_visible: projection.input_visible,
                composer_top_chrome_rows: projection.composer_top_chrome_rows,
                picker_rows: projection.picker_rows,
                footer_gap_active: projection.footer_gap_active,
                banner_active: projection.banner_active,
                banner_rows: projection.banner_rows,
                footer_extra_rows: Some(projection.footer_extra),
                allocated_rows: projection.allocated_rows,
                approval,
                show_picker: projection.show_picker,
                picker_kind: projection.picker_kind,
                picker_items: projection.picker_items,
                file_picker_items: projection.file_picker_items,
                picker_selection_index: projection.picker_selection_index,
                picker_window_start: projection.picker_window_start,
                picker_loading: projection.picker_loading,
                picker_failed: projection.picker_failed,
                slash_completion_count: projection.slash_completion_count,
                slash_menu_layout: projection.slash_menu_layout,
                picker_start_col: projection.picker_start_col,
                total_lines: projection.total_lines,
                transcript_state: None,
            },
            activity_projection: projection.activity_projection,
            trace_paint_frame: footer_trace_frame,
        },
    )
}

fn footer_geometry_for_rows(rows: FooterRows, activity: ActivityPlacement) -> Geometry {
    Geometry {
        top: rows.top,
        top_divider: rows.top_divider,
        input_base: rows.input_base,
        bottom_divider: rows.bottom_divider,
        hint: rows.hint,
        activity_row: activity.row(),
        activity_reserved_rows: activity.reserved_footer_rows(),
        ..Geometry::default()
    }
}

fn apply_prepared_transient_reservation(
    bottom_reservation: &mut BottomReservationState,
    frame_plan: &FooterFramePlan,
    active_label: Option<&str>,
    trace: BottomReservationTraceAnchor,
) {
    if frame_plan.bottom_reservation_reason != footer_paint_plan::BottomReservationReason::TransientMidline {
        return;
    }
    let _ = (
        active_label,
        trace,
        active_label_hash(active_label),
        active_label_len(active_label),
    );
    bottom_reservation.place_mid_line_active = true;
    bottom_reservation.applied_bottom_reserved_rows = frame_plan.paint.bottom_reserved_rows;
}

fn replan_with_bottom_reservation(
    shell: &mut SurfaceFooterShell<'_>,
    frame_plan: &mut FooterFramePlan,
    bottom_reservation: BottomReservationState,
    base_input: &FooterPlannerInput<'_>,
) {
    let mut replanned_input = base_input.clone();
    replanned_input.place_mid_line_active = bottom_reservation.place_mid_line_active;
    replanned_input.applied_bottom_reserved_rows = bottom_reservation.applied_bottom_reserved_rows;
    *frame_plan = plan_footer_paint(shell, &replanned_input);
}

fn apply_resolved_bottom_reservation(
    shell: &mut SurfaceFooterShell<'_>,
    frame_plan: &mut FooterFramePlan,
    bottom_reservation: &mut BottomReservationState,
    active_label: Option<&str>,
    trace: BottomReservationTraceAnchor,
    force_redraw: &mut bool,
    base_input: &FooterPlannerInput<'_>,
) {
    if frame_plan.bottom_reservation_reason == footer_paint_plan::BottomReservationReason::TransientMidline {
        let _ = (
            active_label,
            trace,
            active_label_hash(active_label),
            active_label_len(active_label),
        );
        bottom_reservation.place_mid_line_active = true;
        bottom_reservation.applied_bottom_reserved_rows = frame_plan.paint.bottom_reserved_rows;
        replan_with_bottom_reservation(shell, frame_plan, *bottom_reservation, base_input);
        *force_redraw = true;
    }
    if frame_plan.bottom_reservation_reason != footer_paint_plan::BottomReservationReason::IdleFooterGap {
        return;
    }
    let _ = (active_label, trace);
    bottom_reservation.applied_bottom_reserved_rows = frame_plan.paint.bottom_reserved_rows;
    replan_with_bottom_reservation(shell, frame_plan, *bottom_reservation, base_input);
    *force_redraw = true;
}

#[cfg(test)]
mod tests;
