//! Footer paint planning used by surface footer frames.

use crate::retired_settings::InputAppearance;
use trogonai_harness_output::tool_activity::ActivityProjection;
use trogonai_harness_permissions::approval_prompt::Projection as ApprovalProjection;
use trogonai_harness_types::{Layout, Span};
use trogonai_harness_workspace::file_index::SearchResult;

use super::SurfaceFooterShell;
use crate::activity_overlay::{self, ActivityPlacement};
use crate::facade::RenderTheme;
use crate::footer_appearance_menu::compose_appearance_menu_row;
use crate::footer_compact_command_menu::compose_compact_command_menu_row;
use crate::footer_layout::{self, FooterRows};
use crate::footer_presentation::PickerKind;
use crate::footer_render_input::{
    CompactCommandMenuProjection, ComposerEntities, MAX_STEERING_MESSAGE_ROWS, MaxxingMode,
    active_compact_command_menu, activity_overlay_input, activity_projection_label, queued_card_content_rows,
    queued_card_spacer_rows, steering_message_layout,
};
use crate::footer_viewport::{ComposedFooterFrame, ComposedFooterRow, Cursor};
use crate::input_presentation::{
    ComposerPrefixStyle, QuestionInteraction, compose_appearance_menu_hint_row, compose_compact_command_menu_hint_row,
    compose_hint_row, compose_models_menu_hint_row, compose_queue_review_hint_row, compose_queued_summary_row,
    compose_slash_menu_hint_row, compose_steering_message_rows, compose_visible_input_rows, danger_status_text,
    slash_input_prefix,
};
use crate::paint_plan::{
    self, CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationRange,
    FrameInvalidationSet, PaintPlan, activity_band, transcript_bottom_limit,
};
use crate::picker_presentation::{
    CompletionRowLayout, SlashMenuLayout, SlashMenuRowLayout, auth_picker_query_cursor_column, compose_auth_picker_row,
    compose_file_picker_option_row, compose_mixed_slash_completion_option_row, compose_picker_option_row,
    compose_picker_status_row, compose_slash_menu_header_row, compose_slash_menu_option_row,
    edge_scroll_picker_window_from_start, mixed_slash_completion_command_column_width, mixed_slash_completion_count,
    mixed_slash_menu_column_widths, update_edge_scroll_picker_window_start,
};
use crate::question_ui::{QuestionPanel, compose_question_panel_text, next_panel_line};
use crate::row_text::{append_single_line_ellipsized, compose_divider_row};
use crate::transcript_blocks::{TranscriptBlockKind, footer_boundary_gap_rows_for_tail};
use crate::transcript_runtime::TranscriptRuntime;
use crate::viewport_runtime::needs_idle_footer_bottom_reservation;
use crate::viewport_selection::ViewportSelection;
use crate::visual_layout::{self, Source, Summary, VisibleWindow};

use super::SurfaceFooterError;

/// Transcript facts carried into footer reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FooterTranscriptState {
    /// Viewport selection at reservation time.
    pub selection: ViewportSelection,
    /// Cursor row.
    pub cursor_row: u16,
    /// Cursor column.
    pub cursor_col: u16,
    /// First replaceable row.
    pub replaceable_row: u16,
    /// Bottom rows reserved by the previous paint.
    pub bottom_reserved_rows: u16,
}

/// Inputs used to plan footer paint.
#[derive(Clone, Debug)]
pub struct FooterPlannerInput<'a> {
    /// Active activity label.
    pub active_label: Option<String>,
    /// Activity projection.
    pub activity_projection: ActivityProjection,
    /// Render context.
    pub ctx: &'a crate::footer_render_input::RenderContext<'a>,
    /// Whether mid-line placement is active.
    pub place_mid_line_active: bool,
    /// Extra input rows in the current measurement.
    pub input_extra: u16,
    /// Whether the composer is visible.
    pub input_visible: bool,
    /// Composer top chrome rows.
    pub composer_top_chrome_rows: u16,
    /// Picker rows.
    pub picker_rows: u16,
    /// Whether footer gap treatment is active.
    pub footer_gap_active: bool,
    /// Whether a banner is active.
    pub banner_active: bool,
    /// Banner rows.
    pub banner_rows: u16,
    /// Explicit footer extra rows.
    pub footer_extra_rows: Option<u16>,
    /// Allocated footer rows.
    pub allocated_rows: Option<u16>,
    /// Applied bottom reservation rows.
    pub applied_bottom_reserved_rows: u16,
    /// Active approval projection.
    pub approval: Option<ApprovalProjection<'a, 'a>>,
    /// Input display text.
    pub input_display: &'a str,
    /// Input cursor offset.
    pub input_cursor: usize,
    /// Selected composer byte range.
    pub input_selection: Option<Span>,
    /// Input summary.
    pub input_summary: Summary,
    /// Input window.
    pub input_window: VisibleWindow,
    /// Total input lines.
    pub total_lines: u16,
    /// Whether a picker is shown.
    pub show_picker: bool,
    /// Picker kind.
    pub picker_kind: PickerKind,
    /// Model picker items.
    pub picker_items: &'a [&'a str],
    /// File picker items.
    pub file_picker_items: &'a [SearchResult<'a>],
    /// Selected picker index.
    pub picker_selection_index: usize,
    /// Picker window start.
    pub picker_window_start: usize,
    /// Whether picker data is loading.
    pub picker_loading: bool,
    /// Whether picker loading failed.
    pub picker_failed: bool,
    /// Slash completion count.
    pub slash_completion_count: usize,
    /// Slash menu layout.
    pub slash_menu_layout: Option<SlashMenuLayout>,
    /// Picker start column.
    pub picker_start_col: u16,
    /// Optional transcript snapshot.
    pub transcript_state: Option<FooterTranscriptState>,
}

impl<'a> FooterPlannerInput<'a> {
    /// Builds a planner input with footer defaults.
    #[must_use]
    pub fn default(ctx: &'a crate::footer_render_input::RenderContext<'a>) -> Self {
        Self {
            active_label: None,
            activity_projection: ActivityProjection::None,
            ctx,
            place_mid_line_active: false,
            input_extra: 0,
            input_visible: true,
            composer_top_chrome_rows: 1,
            picker_rows: 0,
            footer_gap_active: false,
            banner_active: false,
            banner_rows: 0,
            footer_extra_rows: None,
            allocated_rows: None,
            applied_bottom_reserved_rows: 0,
            approval: None,
            input_display: "",
            input_cursor: 0,
            input_selection: None,
            input_summary: Summary {
                total_rows: 1,
                cursor: crate::visual_layout::CursorPoint {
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
            total_lines: 1,
            show_picker: false,
            picker_kind: PickerKind::ModelStage,
            picker_items: &[],
            file_picker_items: &[],
            picker_selection_index: 0,
            picker_window_start: 0,
            picker_loading: false,
            picker_failed: false,
            slash_completion_count: 0,
            slash_menu_layout: None,
            picker_start_col: 1,
            transcript_state: None,
        }
    }
}

/// Why bottom rows were reserved below the transcript.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BottomReservationReason {
    /// No reservation.
    #[default]
    None,
    /// Transient activity sits on a mid line.
    TransientMidline,
    /// Idle footer gap reservation.
    IdleFooterGap,
}

/// Planned footer paint including reservation metadata.
#[derive(Clone, Debug)]
pub struct FooterFramePlan {
    /// Resulting paint plan.
    pub paint: PaintPlan,
    /// Resolved activity before banner suppression.
    pub resolved_activity: ActivityPlacement,
    /// Activity after banner suppression.
    pub banner_activity: ActivityPlacement,
    /// Why bottom rows were reserved.
    pub bottom_reservation_reason: BottomReservationReason,
    /// Whether overlay activity was suppressed.
    pub overlay_suppressed: bool,
}

/// Returns composer top chrome rows for one appearance mode.
#[must_use]
pub fn composer_top_chrome_rows(input_visible: bool, appearance: InputAppearance, maxxing_mode: MaxxingMode) -> u16 {
    if maxxing_mode == MaxxingMode::Minimal {
        0
    } else if input_visible && appearance == InputAppearance::Lines {
        1
    } else {
        0
    }
}

fn clamp_viewport_selection_to_layout(mut selection: ViewportSelection, layout: Layout) -> ViewportSelection {
    if layout.rows() == 0 || layout.content_bottom() == 0 {
        return selection;
    }
    let max_row = layout.content_bottom().min(layout.rows());
    if selection.top_row == 0 {
        selection.top_row = 1;
    }
    if selection.top_row > max_row {
        selection.top_row = max_row;
    }
    if selection.bottom_row < selection.top_row {
        selection.bottom_row = selection.top_row;
    }
    if selection.bottom_row > max_row {
        selection.bottom_row = max_row;
    }
    if selection.last_visible_row > max_row {
        selection.last_visible_row = max_row;
    }
    if selection.last_visible_row != 0 && selection.last_visible_row < selection.top_row {
        selection.last_visible_row = selection.top_row;
    }
    if selection.replaceable_start_row > max_row {
        selection.replaceable_start_row = max_row;
    }
    selection
}

/// Returns the viewport selection used for footer planning.
#[must_use]
pub fn current_viewport_selection(shell: &TranscriptRuntime) -> ViewportSelection {
    if let Some(selection) = shell.viewport.last_viewport_selection {
        return clamp_viewport_selection_to_layout(selection, shell.layout);
    }
    let top_row = shell.viewport.viewport_top_row.max(1).max(shell.viewport.owned_top_row);
    clamp_viewport_selection_to_layout(
        ViewportSelection {
            top_row,
            bottom_row: shell.layout.content_bottom(),
            start_line: shell.viewport.last_visible_transcript_start_line,
            partial_skip_rows: shell.viewport.last_visible_transcript_partial_skip_rows,
            line_count: 0,
            last_visible_row: shell.viewport.last_visible_transcript_last_row,
            last_visible_row_blank: shell.viewport.last_visible_transcript_last_row_blank,
            tail_kind: shell.viewport.last_visible_transcript_tail_kind,
            replaceable_start_row: shell.viewport.replaceable_row,
            split_active: shell.viewport.last_visible_transcript_split_active,
            split_prefix_lines: shell.viewport.last_visible_transcript_split_prefix_lines,
            split_suffix_start_line: shell.viewport.last_visible_transcript_split_suffix_start_line,
        },
        shell.layout,
    )
}

pub(crate) fn append_footer_frame_invalidation(invalidation: &mut FrameInvalidationSet, range: FrameInvalidationRange) {
    let _ = invalidation.append_or_collapse(range);
}

struct FooterReservationPlan {
    bottom_reserved_rows: u16,
    reason: BottomReservationReason,
    transient_rows: u16,
    activity_offset: u16,
}

impl FooterReservationPlan {
    fn reserve_for_suppressed_transient(
        &mut self,
        shell: &SurfaceFooterShell<'_>,
        input: &FooterPlannerInput<'_>,
        suppressed: bool,
    ) {
        if !suppressed || self.reason != BottomReservationReason::None {
            return;
        }
        if input.applied_bottom_reserved_rows != 0 || input.active_label.is_none() {
            return;
        }
        if shell.layout().content_bottom() <= self.transient_rows {
            return;
        }
        self.bottom_reserved_rows = self.transient_rows;
        self.reason = BottomReservationReason::TransientMidline;
    }

    fn reserve_for_activity(&mut self, activity_reserved_rows: u16) {
        if activity_reserved_rows <= self.bottom_reserved_rows {
            return;
        }
        self.bottom_reserved_rows = activity_reserved_rows;
        if self.reason == BottomReservationReason::None {
            self.reason = BottomReservationReason::TransientMidline;
        }
    }
}

fn idle_footer_gap_applies_to(kind: Option<TranscriptBlockKind>) -> bool {
    footer_boundary_gap_rows_for_tail(kind) > 0
}

fn banner_footer_gap_applies_to(kind: Option<TranscriptBlockKind>) -> bool {
    kind == Some(TranscriptBlockKind::ToolStatus) || idle_footer_gap_applies_to(kind)
}

fn planner_cursor_row(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>) -> u16 {
    input
        .transcript_state
        .map_or(shell.cursor_row(), |state| state.cursor_row)
}

fn planner_cursor_col(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>) -> u16 {
    input
        .transcript_state
        .map_or(shell.cursor_col(), |state| state.cursor_col)
}

fn planner_footer_reserved_base_rows(input: &FooterPlannerInput<'_>) -> u16 {
    footer_layout::reserved_base_rows(input.input_visible, input.composer_top_chrome_rows)
}

fn max_footer_top_for_extra(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>, extra: u16) -> u16 {
    let reserved = u32::from(planner_footer_reserved_base_rows(input)) + u32::from(extra);
    (if u32::from(shell.layout().rows()) > reserved {
        u32::from(shell.layout().rows()) - reserved
    } else {
        1
    }) as u16
}

fn footer_top_row_for_cursor(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    extra: u16,
    cursor_row: u16,
    cursor_col: u16,
) -> u16 {
    let max_top = max_footer_top_for_extra(shell, input, extra);
    let after_content = if cursor_col > 1 {
        cursor_row.saturating_add(1).min(max_top)
    } else {
        cursor_row
    };
    after_content.min(max_top)
}

fn planner_footer_top_for_extra(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>, extra: u16) -> u16 {
    let cursor_top = footer_top_row_for_cursor(
        shell,
        input,
        extra,
        planner_cursor_row(shell, input),
        planner_cursor_col(shell, input),
    );
    let Some(state) = input.transcript_state else {
        return cursor_top;
    };
    if state.selection.last_visible_row == 0 {
        return cursor_top;
    }
    let max_top = max_footer_top_for_extra(shell, input, extra);
    let transcript_clearance = state
        .selection
        .last_visible_row
        .saturating_add(state.bottom_reserved_rows)
        .saturating_add(1);
    cursor_top.max(transcript_clearance.min(max_top))
}

fn planner_footer_extra_rows(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>) -> u16 {
    input
        .footer_extra_rows
        .unwrap_or(shell.runtime.viewport.extra_input_rows)
}

fn planner_last_reserved_rows(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>) -> u16 {
    input
        .transcript_state
        .map_or(shell.last_paint_bottom_reserved_rows(), |state| {
            state.bottom_reserved_rows
        })
}

fn planner_gap_offset(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    extra: u16,
    include_banner_tail: bool,
) -> u16 {
    if let Some(state) = input.transcript_state {
        if state.selection.last_visible_row == 0 {
            return 0;
        }
        if include_banner_tail {
            if !banner_footer_gap_applies_to(state.selection.tail_kind) {
                return 0;
            }
        } else if !idle_footer_gap_applies_to(state.selection.tail_kind) {
            return 0;
        }
        let base_top = planner_footer_top_for_extra(shell, input, extra);
        if state.selection.last_visible_row_blank {
            return u16::from(u32::from(base_top) <= u32::from(state.selection.last_visible_row));
        }
        let adjacent_top = u32::from(state.selection.last_visible_row) + 1;
        return u16::from(u32::from(base_top) <= adjacent_top);
    }
    if shell.runtime.viewport.last_visible_transcript_last_row == 0 {
        return 0;
    }
    if include_banner_tail {
        if !banner_footer_gap_applies_to(shell.runtime.viewport.last_visible_transcript_tail_kind) {
            return 0;
        }
    } else if !idle_footer_gap_applies_to(shell.runtime.viewport.last_visible_transcript_tail_kind) {
        return 0;
    }
    let base_top = planner_footer_top_for_extra(shell, input, extra);
    if shell.runtime.viewport.last_visible_transcript_last_row_blank {
        return u16::from(u32::from(base_top) <= u32::from(shell.runtime.viewport.last_visible_transcript_last_row));
    }
    let adjacent_top = u32::from(shell.runtime.viewport.last_visible_transcript_last_row) + 1;
    u16::from(u32::from(base_top) <= adjacent_top)
}

fn planner_needs_idle_footer_bottom_reservation(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
) -> bool {
    if let Some(state) = input.transcript_state {
        if shell.pending_scroll_compact() {
            return false;
        }
        if state.bottom_reserved_rows > 0 {
            return false;
        }
        if state.selection.last_visible_row == 0 || state.selection.last_visible_row_blank {
            return false;
        }
        if !idle_footer_gap_applies_to(state.selection.tail_kind) {
            return false;
        }
        return state.selection.last_visible_row >= shell.layout().content_bottom();
    }
    needs_idle_footer_bottom_reservation(&shell.runtime.viewport)
}

fn resolve_planner_footer_rows(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    footer_top_for_extra: u16,
    footer_extra_rows: u16,
    activity_offset: u16,
) -> FooterRows {
    footer_layout::resolve(footer_layout::Input {
        footer_top_for_extra,
        terminal_rows: shell.layout().rows(),
        activity_offset,
        extra_input_rows: footer_extra_rows,
        input_extra: input.input_extra,
        input_visible: input.input_visible,
        composer_top_chrome_rows: input.composer_top_chrome_rows,
        picker_rows: input.picker_rows,
        banner_active: input.banner_active,
        banner_rows: input.banner_rows,
        allocated_rows: input.allocated_rows,
    })
}

fn activity_footer_offset(activity: ActivityPlacement, footer_top_for_extra: u16) -> u16 {
    let required_top = activity.required_footer_top().unwrap_or(0);
    required_top.saturating_sub(footer_top_for_extra)
}

fn initial_footer_reservation(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    resolved_activity: ActivityPlacement,
    banner_activity: ActivityPlacement,
    footer_top_for_extra: u16,
    footer_extra_rows: u16,
    cursor_col: u16,
) -> FooterReservationPlan {
    let transient_rows = shell.runtime.transient_assistant_gap_rows().saturating_add(1);
    let needs_transient_reservation = input.applied_bottom_reserved_rows == 0
        && activity_projection_label(&input.activity_projection).is_some()
        && cursor_col != 1
        && transient_rows > 0
        && shell.layout().content_bottom() > transient_rows
        && matches!(resolved_activity, ActivityPlacement::None);
    let idle_activity = matches!(
        banner_activity,
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_)
    );
    let idle_reservation_rows = match banner_activity {
        ActivityPlacement::OverlayEntry(_) => {
            if input.footer_gap_active {
                2
            } else {
                1
            }
        }
        ActivityPlacement::None => {
            if input.footer_gap_active {
                2
            } else {
                1
            }
        }
        ActivityPlacement::TransientRow { .. } => 0,
    };
    let banner_idle_gap_offset = match banner_activity {
        ActivityPlacement::None if input.footer_gap_active => planner_gap_offset(shell, input, footer_extra_rows, true),
        _ => 0,
    };
    let banner_idle_needs_reservation = input.applied_bottom_reserved_rows == 0
        && match banner_activity {
            ActivityPlacement::None => {
                input.footer_gap_active
                    && planner_last_reserved_rows(shell, input) == 0
                    && banner_idle_gap_offset > 0
                    && resolve_planner_footer_rows(
                        shell,
                        input,
                        footer_top_for_extra,
                        footer_extra_rows,
                        banner_idle_gap_offset,
                    )
                    .top == footer_top_for_extra
            }
            _ => false,
        };
    let idle_bottom_needs_reservation = input.applied_bottom_reserved_rows == 0
        && match banner_activity {
            ActivityPlacement::None => planner_needs_idle_footer_bottom_reservation(shell, input),
            _ => false,
        };
    let overlay_banner_needs_reservation = input.applied_bottom_reserved_rows == 0
        && match banner_activity {
            ActivityPlacement::OverlayEntry(row) => {
                input.footer_gap_active && u32::from(footer_top_for_extra) <= u32::from(row) + 1
            }
            _ => false,
        };
    let mut bottom_reserved_rows = input.applied_bottom_reserved_rows;
    let mut reason = BottomReservationReason::None;
    if needs_transient_reservation {
        bottom_reserved_rows = transient_rows;
        reason = BottomReservationReason::TransientMidline;
    } else if idle_activity
        && (idle_bottom_needs_reservation || banner_idle_needs_reservation || overlay_banner_needs_reservation)
        && shell.layout().content_bottom() > idle_reservation_rows
    {
        bottom_reserved_rows = idle_reservation_rows;
        reason = BottomReservationReason::IdleFooterGap;
    }
    let idle_gap_offset = match banner_activity {
        ActivityPlacement::None if input.footer_gap_active => banner_idle_gap_offset,
        ActivityPlacement::None => planner_gap_offset(shell, input, footer_extra_rows, false),
        ActivityPlacement::OverlayEntry(_) => planner_gap_offset(shell, input, footer_extra_rows, false),
        ActivityPlacement::TransientRow { .. } => 0,
    };
    let overlay_banner_gap = match banner_activity {
        ActivityPlacement::OverlayEntry(row) if input.footer_gap_active => {
            u16::from(u32::from(footer_top_for_extra) <= u32::from(row) + 1)
        }
        _ => 0,
    };
    FooterReservationPlan {
        bottom_reserved_rows,
        reason,
        transient_rows,
        activity_offset: activity_footer_offset(banner_activity, footer_top_for_extra)
            .saturating_add(idle_gap_offset)
            .saturating_add(overlay_banner_gap),
    }
}

fn transient_activity_overlaps_footer(activity: ActivityPlacement, rows: FooterRows) -> bool {
    match activity {
        ActivityPlacement::TransientRow { row, .. } => row >= rows.top,
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => false,
    }
}

fn suppress_overlay_outside_transcript(activity: &mut ActivityPlacement, transcript_band: FrameBand) {
    if let ActivityPlacement::OverlayEntry(row) = *activity
        && !transcript_band.contains_row(row)
    {
        *activity = ActivityPlacement::None;
    }
}

struct ReservedGapBands {
    before_activity: FrameBand,
    after_activity: FrameBand,
}

fn reserved_gap_bands(
    owned_top: u16,
    transcript_band: FrameBand,
    activity_band: FrameBand,
    footer_band: FrameBand,
) -> ReservedGapBands {
    if footer_band.is_empty() {
        return ReservedGapBands {
            before_activity: FrameBand::empty(CellOwner::Gap),
            after_activity: FrameBand::empty(CellOwner::Gap),
        };
    }
    let top = if transcript_band.is_empty() {
        owned_top
    } else {
        transcript_band.bottom.saturating_add(1)
    };
    let bottom = footer_band.top.saturating_sub(1);
    if top == 0 || bottom < top {
        return ReservedGapBands {
            before_activity: FrameBand::empty(CellOwner::Gap),
            after_activity: FrameBand::empty(CellOwner::Gap),
        };
    }
    if activity_band.is_empty() || activity_band.bottom < top || activity_band.top > bottom {
        return ReservedGapBands {
            before_activity: FrameBand {
                top,
                bottom,
                owner: CellOwner::Gap,
            },
            after_activity: FrameBand::empty(CellOwner::Gap),
        };
    }
    ReservedGapBands {
        before_activity: if top < activity_band.top {
            FrameBand {
                top,
                bottom: activity_band.top - 1,
                owner: CellOwner::Gap,
            }
        } else {
            FrameBand::empty(CellOwner::Gap)
        },
        after_activity: if activity_band.bottom < bottom {
            FrameBand {
                top: activity_band.bottom + 1,
                bottom,
                owner: CellOwner::Gap,
            }
        } else {
            FrameBand::empty(CellOwner::Gap)
        },
    }
}

/// Plans footer paint for one shell/input pair.
#[must_use]
pub fn plan_footer_paint(shell: &SurfaceFooterShell<'_>, input: &FooterPlannerInput<'_>) -> FooterFramePlan {
    let cursor_row = planner_cursor_row(shell, input);
    let cursor_col = planner_cursor_col(shell, input);
    let footer_extra_rows = planner_footer_extra_rows(shell, input);
    let footer_top_for_extra = planner_footer_top_for_extra(shell, input, footer_extra_rows);
    let resolved_activity = activity_overlay::resolve(activity_overlay_input(
        shell.runtime,
        &input.activity_projection,
        input.place_mid_line_active,
        cursor_row,
        cursor_col,
        footer_top_for_extra,
    ));
    let mut banner_activity = resolved_activity;
    activity_overlay::suppress_entry_overlay_for_banner(&mut banner_activity, input.footer_gap_active);
    let mut reservation = initial_footer_reservation(
        shell,
        input,
        resolved_activity,
        banner_activity,
        footer_top_for_extra,
        footer_extra_rows,
        cursor_col,
    );
    let rows = resolve_planner_footer_rows(
        shell,
        input,
        footer_top_for_extra,
        footer_extra_rows,
        reservation.activity_offset,
    );
    let transient_suppressed = transient_activity_overlaps_footer(banner_activity, rows);
    reservation.reserve_for_suppressed_transient(shell, input, transient_suppressed);
    let overlay_suppressed = matches!(banner_activity, ActivityPlacement::OverlayEntry(row) if row >= rows.top);
    let mut activity = if overlay_suppressed || transient_suppressed {
        ActivityPlacement::None
    } else {
        banner_activity
    };
    reservation.reserve_for_activity(activity.transcript_reservation_rows());
    let viewport = input
        .transcript_state
        .map(|state| state.selection)
        .unwrap_or_else(|| current_viewport_selection(shell.runtime));
    let preserved_band = if shell.owned_top_row() > 1 {
        FrameBand {
            top: 1,
            bottom: shell.owned_top_row() - 1,
            owner: CellOwner::PreservedShell,
        }
    } else {
        FrameBand::empty(CellOwner::PreservedShell)
    };
    let transcript_bottom_limit = transcript_bottom_limit(rows.top, activity, reservation.bottom_reserved_rows);
    let transcript_bottom = if transcript_bottom_limit > 0 {
        viewport.bottom_row.min(transcript_bottom_limit)
    } else {
        0
    };
    let transcript_band = if transcript_bottom >= viewport.top_row {
        FrameBand {
            top: viewport.top_row,
            bottom: transcript_bottom,
            owner: CellOwner::Transcript,
        }
    } else {
        FrameBand::empty(CellOwner::Transcript)
    };
    suppress_overlay_outside_transcript(&mut activity, transcript_band);
    let activity_band = activity_band(activity);
    let footer_band = FrameBand {
        top: rows.top,
        bottom: rows.hint.min(shell.layout().rows()),
        owner: CellOwner::Footer,
    };
    let gap_bands = reserved_gap_bands(shell.owned_top_row(), transcript_band, activity_band, footer_band);
    let mut invalidation = FrameInvalidationSet::default();
    if shell.footer_viewport.externally_invalidated {
        append_footer_frame_invalidation(
            &mut invalidation,
            FrameInvalidationRange {
                reason: paint_plan::FrameInvalidationReason::ExternalClear,
                top: rows.top,
                bottom: rows.hint.min(shell.layout().rows()),
            },
        );
    }
    let footer_reservation_source = match reservation.reason {
        BottomReservationReason::None => FooterReservationSource::FooterLayout,
        BottomReservationReason::TransientMidline => FooterReservationSource::TransientActivity,
        BottomReservationReason::IdleFooterGap => FooterReservationSource::IdleFooterGap,
    };
    FooterFramePlan {
        paint: PaintPlan {
            layout: shell.layout(),
            viewport,
            footer: rows,
            activity,
            preserved_band,
            transcript_band,
            blank_band: gap_bands.before_activity,
            activity_band,
            footer_gap_band: gap_bands.after_activity,
            footer_band,
            invalidation,
            footer_clean_allowed: invalidation.is_empty(),
            synchronized_update: true,
            cursor_target: Some(FrameCursorTarget {
                row: cursor_row,
                col: cursor_col,
                visible: input.input_visible,
            }),
            footer_reservation_source,
            bottom_reserved_rows: reservation.bottom_reserved_rows,
            preserve_scrollback: !shell.pending_scroll_compact(),
            reset_terminal: shell.terminal_reset_pending(),
        },
        resolved_activity,
        banner_activity,
        bottom_reservation_reason: reservation.reason,
        overlay_suppressed,
    }
}

#[derive(Clone, Copy)]
struct InputCursorPlacement {
    row: u16,
    col: u16,
}

fn push_footer_band_row(frame: &mut ComposedFooterFrame, plan: PaintPlan, row: u16, text: String) {
    if !plan.footer_band.is_empty() && !plan.footer_band.contains_row(row) {
        return;
    }
    frame.rows.push(ComposedFooterRow {
        row,
        text: text.into_bytes(),
    });
}

fn composer_source<'a>(
    input: &'a str,
    cursor: usize,
    terminal_cols: u16,
    images: &'a [trogonai_harness_types::ImageAttachment],
    entities: ComposerEntities<'a>,
) -> Source<'a> {
    Source {
        input: input.as_bytes(),
        cursor,
        terminal_cols,
        images,
        pasted_blocks: entities.pasted_blocks,
        image_tokens: entities.image_tokens,
        skill_tokens: entities.skill_tokens,
        selection: entities.selection,
    }
}

fn compose_and_push_visible_input_rows(
    frame: &mut ComposedFooterFrame,
    plan: PaintPlan,
    base_row: u16,
    input: &FooterPlannerInput<'_>,
    theme: &RenderTheme,
) -> InputCursorPlacement {
    let visible_count = u16::try_from(input.input_window.row_count).unwrap_or(u16::MAX);
    let mut placement = InputCursorPlacement {
        row: base_row,
        col: visual_layout::terminal_column(input.input_summary.cursor, plan.layout.cols()),
    };
    let cursor_index = input
        .input_summary
        .cursor
        .row_index
        .checked_sub(input.input_window.first_row)
        .filter(|index| *index < input.input_window.row_count);
    if let Some(cursor_index) = cursor_index {
        let cursor_index = u16::try_from(cursor_index).unwrap_or(u16::MAX);
        placement.row = base_row.saturating_sub(visible_count.saturating_sub(1).saturating_sub(cursor_index));
    }

    let mut source = if input.ctx.queued_editor_active() {
        Source::new(&[], 0, plan.layout.cols())
    } else {
        composer_source(
            input.input_display,
            input.input_cursor,
            plan.layout.cols(),
            input.ctx.pending_images,
            input.ctx.input_entities,
        )
    };
    if !input.ctx.queued_editor_active() {
        source.selection = input.input_selection.or(source.selection);
    }
    let appearance = if input.ctx.maxxing_mode == MaxxingMode::Minimal {
        InputAppearance::Lines
    } else {
        input.ctx.input_appearance
    };
    let prefix = if input.ctx.maxxing_mode == MaxxingMode::Minimal {
        ComposerPrefixStyle::Rail
    } else {
        ComposerPrefixStyle::Arrow
    };
    let mut rows = compose_visible_input_rows(theme, source, input.input_window, appearance, prefix);
    if let Some(cursor_index) = cursor_index
        && let Some(row) = rows.rows.get_mut(cursor_index)
    {
        crate::input_presentation::append_inline_completion_suffix(
            row,
            plan.layout.cols(),
            input.ctx.inline_completion_suffix,
            appearance,
            theme,
        );
    }
    for (index, row) in rows.rows.into_iter().enumerate() {
        let index = u16::try_from(index).unwrap_or(u16::MAX);
        let target = base_row.saturating_sub(visible_count.saturating_sub(1).saturating_sub(index));
        push_footer_band_row(frame, plan, target, row);
    }
    placement
}

fn push_steering_rows(
    frame: &mut ComposedFooterFrame,
    plan: PaintPlan,
    ctx: &crate::footer_render_input::RenderContext<'_>,
    width: u16,
    theme: &RenderTheme,
) {
    if ctx.steering_messages.is_empty() || !plan.footer.banner_active || plan.footer.banner_rows == 0 {
        return;
    }

    let gap_rows = u16::from(plan.footer.banner_rows > 1);
    let steering_row_budget = plan.footer.banner_rows.saturating_sub(gap_rows);
    let mut visible_start = ctx.steering_messages.len();
    let mut remaining_rows = steering_row_budget;
    let mut oldest_row_limit = 0_u16;
    while visible_start > 0 && remaining_rows > 0 {
        let candidate = visible_start - 1;
        let candidate_rows = steering_message_layout(
            ctx.steering_messages[candidate],
            width,
            ctx.steering_waits_for_boundary || ctx.steering_waits_for_tool,
            MAX_STEERING_MESSAGE_ROWS,
        )
        .row_count;
        visible_start = candidate;
        oldest_row_limit = candidate_rows.min(remaining_rows);
        if candidate_rows >= remaining_rows {
            break;
        }
        remaining_rows -= candidate_rows;
    }

    let mut painted = 0_u16;
    for (offset, message) in ctx.steering_messages[visible_start..].iter().enumerate() {
        if painted >= steering_row_budget {
            break;
        }
        let message_index = visible_start + offset;
        let row_limit = if message_index == visible_start {
            oldest_row_limit
        } else {
            MAX_STEERING_MESSAGE_ROWS
        };
        let rows = compose_steering_message_rows(
            theme,
            message,
            width,
            row_limit,
            ctx.steering_waits_for_boundary || ctx.steering_waits_for_tool,
        );
        for row in rows.rows {
            if painted >= steering_row_budget {
                break;
            }
            push_footer_band_row(frame, plan, plan.footer.banner.saturating_add(painted), row);
            painted += 1;
        }
    }

    if painted < plan.footer.banner_rows {
        push_footer_band_row(frame, plan, plan.footer.banner.saturating_add(painted), String::new());
    }
}

fn push_queued_prompt_banner_rows(
    frame: &mut ComposedFooterFrame,
    plan: PaintPlan,
    input: &FooterPlannerInput<'_>,
    theme: &RenderTheme,
) -> Option<InputCursorPlacement> {
    let ctx = input.ctx;
    if ctx.queued_count == 0 || !plan.footer.banner_active || plan.footer.banner_rows == 0 {
        return None;
    }
    if ctx.queued_prompt_cards.is_empty() {
        let mut painted = 0_u16;
        push_footer_band_row(
            frame,
            plan,
            plan.footer.banner,
            compose_queued_summary_row(theme, ctx.queued_count, ctx.queued_paused, plan.layout.cols()),
        );
        painted += 1;
        if ctx.queued_paused && painted < plan.footer.banner_rows {
            push_footer_band_row(
                frame,
                plan,
                plan.footer.banner.saturating_add(painted),
                compose_queue_review_hint_row(theme, plan.layout.cols(), false, ctx.queued_cancel_all_available),
            );
            painted += 1;
        }
        if painted < plan.footer.banner_rows {
            push_footer_band_row(frame, plan, plan.footer.banner.saturating_add(painted), String::new());
        }
        return None;
    }

    let hint_rows = u16::from(ctx.queued_paused);
    let wanted_spacer_rows = queued_card_spacer_rows(ctx);
    let spacer_rows = if plan.footer.banner_rows
        >= queued_card_content_rows(ctx)
            .saturating_add(hint_rows)
            .saturating_add(wanted_spacer_rows)
    {
        wanted_spacer_rows
    } else {
        0
    };
    let card_budget = plan
        .footer
        .banner_rows
        .saturating_sub(hint_rows)
        .saturating_sub(spacer_rows);
    let mut painted = 0_u16;
    let mut cursor = None;
    for (card_index, card) in ctx.queued_prompt_cards.iter().enumerate() {
        if card_index > 0 && painted < card_budget {
            push_footer_band_row(frame, plan, plan.footer.banner.saturating_add(painted), String::new());
            painted += 1;
        }
        if painted >= card_budget {
            break;
        }
        if card.editing {
            let source = ctx.queued_editor.map_or_else(
                || Source::new(card.bytes.as_bytes(), card.bytes.len(), plan.layout.cols()),
                |editor| {
                    composer_source(
                        editor.bytes,
                        editor.cursor,
                        plan.layout.cols(),
                        ctx.pending_images,
                        editor.entities,
                    )
                },
            );
            let summary = visual_layout::summarize(source, None);
            let remaining = usize::from(card_budget - painted);
            let window = visual_layout::visible_window(summary.cursor.row_index, summary.total_rows, remaining);
            let rows = compose_visible_input_rows(
                theme,
                source,
                window,
                InputAppearance::Lines,
                ComposerPrefixStyle::Arrow,
            );
            for (row_index, row) in rows.rows.into_iter().enumerate() {
                if painted >= card_budget {
                    break;
                }
                let target = plan.footer.banner.saturating_add(painted);
                if window.first_row + row_index == summary.cursor.row_index {
                    cursor = Some(InputCursorPlacement {
                        row: target,
                        col: visual_layout::terminal_column(summary.cursor, plan.layout.cols()),
                    });
                }
                push_footer_band_row(frame, plan, target, row);
                painted += 1;
            }
        } else {
            for line in card.bytes.split('\n').filter(|line| !line.is_empty()) {
                if painted >= card_budget {
                    break;
                }
                let mut row = String::new();
                crate::row_text::append_clipped(&mut row, line, plan.layout.cols());
                push_footer_band_row(frame, plan, plan.footer.banner.saturating_add(painted), row);
                painted += 1;
            }
        }
    }
    let band_last_row = plan
        .footer
        .banner
        .saturating_add(plan.footer.banner_rows.saturating_sub(1));
    let closing_rows = u16::from(spacer_rows > 0);
    if closing_rows > 0 {
        push_footer_band_row(frame, plan, band_last_row, String::new());
    }
    if ctx.queued_paused {
        let hint_row = band_last_row.saturating_sub(closing_rows);
        if spacer_rows > closing_rows && hint_row > plan.footer.banner {
            push_footer_band_row(frame, plan, hint_row.saturating_sub(1), String::new());
        }
        push_footer_band_row(
            frame,
            plan,
            hint_row,
            compose_queue_review_hint_row(
                theme,
                plan.layout.cols(),
                ctx.queued_editor
                    .is_some_and(|editor| editor.bytes.is_empty() && ctx.pending_images.is_empty()),
                ctx.queued_cancel_all_available,
            ),
        );
    }
    cursor
}

fn compose_transcript_viewer_footer_frame(
    input: &FooterPlannerInput<'_>,
    plan: PaintPlan,
    theme: &RenderTheme,
) -> ComposedFooterFrame {
    let navigation = match input.ctx.transcript_depth {
        trogonai_harness_output::Depth::Full => crate::full_transcript_view::FULL_TRANSCRIPT_NAVIGATION_HINT,
        trogonai_harness_output::Depth::Inline => "",
    };
    let mut frame = ComposedFooterFrame::default();
    let width = plan.layout.cols();
    let mut navigation_row = String::from_utf8_lossy(theme.user_message_card().prompt_marker_style()).into_owned();
    crate::row_text::append_clipped(&mut navigation_row, "┃", width);
    navigation_row.push_str(crate::facade::RESET_STYLE);
    if width > 1 {
        navigation_row.push(' ');
        navigation_row.push_str(&theme.statusline_style);
        append_single_line_ellipsized(&mut navigation_row, navigation, usize::from(width.saturating_sub(2)));
        navigation_row.push_str(crate::facade::RESET_STYLE);
    }
    push_footer_band_row(&mut frame, plan, plan.footer.top_divider, navigation_row);
    push_footer_band_row(&mut frame, plan, plan.footer.bottom_divider, String::new());
    push_footer_band_row(
        &mut frame,
        plan,
        plan.footer.hint,
        compose_hint_row(
            theme,
            false,
            None,
            input.ctx,
            question_interaction(input.ctx.question),
            plan.layout.cols(),
        ),
    );
    frame.cursor = Cursor {
        row: plan.footer.hint,
        col: 1,
    };
    frame.cursor_visible = false;
    frame
}

fn compose_file_approval_footer_frame(
    input: &FooterPlannerInput<'_>,
    plan: PaintPlan,
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    request: &trogonai_harness_permissions::FileApprovalRequest,
) -> ComposedFooterFrame {
    let mut frame = ComposedFooterFrame::default();
    push_steering_rows(&mut frame, plan, input.ctx, plan.layout.cols(), theme);
    let _ = push_queued_prompt_banner_rows(&mut frame, plan, input, theme);
    let profile_top = plan.footer.top_divider;
    let allocated_rows = plan.footer.hint.saturating_sub(profile_top).saturating_add(1);
    let projection = crate::footer_approval_ui::project_file_approval_with_answers(
        request,
        approval.decision().button(),
        plan.layout.cols(),
        allocated_rows,
        approval.decision().offered(),
    );
    for (index, kind) in projection.rows().iter().copied().enumerate() {
        let row = crate::footer_approval_ui::compose_file_approval_row(
            theme,
            request,
            &projection,
            approval.decision().button(),
            input.approval,
            plan.layout.cols(),
            kind,
        );
        push_footer_band_row(
            &mut frame,
            plan,
            profile_top.saturating_add(u16::try_from(index).unwrap_or(u16::MAX)),
            row,
        );
    }
    frame.cursor = Cursor {
        row: plan.footer.hint,
        col: 1,
    };
    frame.cursor_visible = false;
    frame
}

fn push_question_panel_rows(
    frame: &mut ComposedFooterFrame,
    plan: PaintPlan,
    start_row: u16,
    row_count: u16,
    projection: crate::footer_render_input::QuestionProjection<'_>,
    width: u16,
    theme: &RenderTheme,
) {
    let text = compose_question_panel_text(
        QuestionPanel {
            current: projection.current_entry,
        },
        width,
        theme,
    );
    let mut line_start = 0;
    let row_count = row_count.min(plan.footer.bottom_divider.saturating_sub(start_row));
    for row_index in 0..row_count {
        let line = next_panel_line(&text, &mut line_start);
        let mut row = String::new();
        crate::row_text::append_clipped(&mut row, line, width);
        row.push_str(crate::facade::RESET_STYLE);
        push_footer_band_row(frame, plan, start_row.saturating_add(row_index), row);
    }
}

fn question_interaction(
    projection: Option<crate::footer_render_input::QuestionProjection<'_>>,
) -> Option<QuestionInteraction> {
    projection.map(|projection| QuestionInteraction {
        option_count: projection.current_entry.map_or(0, |entry| entry.options.len()),
        freeform_selected: projection.is_freeform_selected(),
        current_index: projection.current_index,
        entry_count: projection.entry_count,
    })
}

/// Composes the footer-owned rows and cursor from a paint plan.
pub fn compose_footer_frame(
    shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    plan: PaintPlan,
) -> Result<ComposedFooterFrame, SurfaceFooterError> {
    let theme = RenderTheme::default();
    compose_footer_frame_with_theme(shell, input, plan, &theme)
}

/// Composes footer-owned rows using the caller's live render theme.
pub fn compose_footer_frame_with_theme(
    _shell: &SurfaceFooterShell<'_>,
    input: &FooterPlannerInput<'_>,
    plan: PaintPlan,
    theme: &RenderTheme,
) -> Result<ComposedFooterFrame, SurfaceFooterError> {
    let ctx = input.ctx;
    let approval_active = input.approval.is_some();
    let question_active = !approval_active && ctx.question.is_some();
    let appearance_active = !approval_active && !question_active && ctx.appearance_menu.active;
    let compact_menu = if !approval_active && !question_active && !appearance_active {
        active_compact_command_menu(ctx)
    } else {
        None
    };

    if let Some(approval) = input.approval
        && let Some(request) = approval.request().file()
    {
        return Ok(compose_file_approval_footer_frame(
            input, plan, theme, approval, request,
        ));
    }
    if ctx.transcript_depth.active() {
        return Ok(compose_transcript_viewer_footer_frame(input, plan, theme));
    }

    let mut frame = ComposedFooterFrame::default();
    push_steering_rows(&mut frame, plan, ctx, plan.layout.cols(), theme);
    let queued_cursor = push_queued_prompt_banner_rows(&mut frame, plan, input, theme);
    if !input.input_visible || input.composer_top_chrome_rows > 0 {
        push_footer_band_row(
            &mut frame,
            plan,
            plan.footer.top_divider,
            compose_divider_row(theme, plan.layout.cols()),
        );
    }

    let mut cursor = InputCursorPlacement {
        row: plan.footer.input_base,
        col: 1,
    };
    if input.input_visible {
        cursor = compose_and_push_visible_input_rows(&mut frame, plan, plan.footer.input_base, input, theme);
    }
    if let Some(queued_cursor) = queued_cursor {
        cursor = queued_cursor;
    }

    if approval_active || question_active || appearance_active || compact_menu.is_some() || input.show_picker {
        if input.input_visible {
            push_footer_band_row(
                &mut frame,
                plan,
                plan.footer.picker_divider,
                compose_divider_row(theme, plan.layout.cols()),
            );
        }
        if let Some(approval) = input.approval {
            for index in 0..input.picker_rows {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer.picker_start.saturating_add(index),
                    crate::footer_approval_ui::compose_inline_approval_panel_row(
                        theme,
                        approval,
                        plan.layout.cols(),
                        plan.layout.rows(),
                        index,
                    ),
                );
            }
        } else if let Some(question) = ctx.question {
            push_question_panel_rows(
                &mut frame,
                plan,
                plan.footer.picker_start,
                input.picker_rows,
                question,
                plan.layout.cols(),
                theme,
            );
        } else if appearance_active {
            for index in 0..input.picker_rows {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer.picker_start.saturating_add(index),
                    compose_appearance_menu_row(
                        theme,
                        &ctx.appearance_menu,
                        index,
                        input.picker_rows,
                        plan.layout.cols(),
                    ),
                );
            }
        } else if let Some(menu) = compact_menu.as_ref() {
            for index in 0..input.picker_rows {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer.picker_start.saturating_add(index),
                    compose_compact_command_menu_row(theme, menu, index, input.picker_rows, plan.layout.cols()),
                );
            }
        } else if input.picker_kind == PickerKind::Auth && ctx.auth_picker.active {
            for index in 0..input.picker_rows {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer.picker_start.saturating_add(index),
                    compose_auth_picker_row(theme, &ctx.auth_picker, index, input.picker_rows, plan.layout.cols()),
                );
            }
            if let Some(column) = auth_picker_query_cursor_column(&ctx.auth_picker, plan.layout.cols()) {
                cursor = InputCursorPlacement {
                    row: plan.footer.picker_start,
                    col: column,
                };
            }
        } else if input.picker_kind == PickerKind::Skills && ctx.skills_menu.active {
            if let Ok(prepared) = crate::footer_skills_menu::prepare_skills_menu(ctx.skills_menu, input.picker_rows) {
                for index in 0..prepared.row_count() {
                    push_footer_band_row(
                        &mut frame,
                        plan,
                        plan.footer.picker_start.saturating_add(index),
                        crate::footer_skills_menu::compose_skills_menu_row(theme, &prepared, index, plan.layout.cols()),
                    );
                }
            }
        } else if input.picker_kind == PickerKind::Slash {
            let prefix = slash_input_prefix(ctx.slash_registry, input.input_display);
            let count = mixed_slash_completion_count(ctx.slash_registry, prefix, ctx.skills_menu.items);
            if count == 0 {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer.picker_start,
                    compose_picker_status_row(
                        theme,
                        PickerKind::Slash,
                        ctx.model_picker_stage,
                        false,
                        false,
                        input.picker_start_col,
                        plan.layout.cols(),
                    ),
                );
            } else if let Some(layout) = input.slash_menu_layout {
                let mut row = plan.footer.picker_start;
                if layout.show_header {
                    push_footer_band_row(
                        &mut frame,
                        plan,
                        row,
                        compose_slash_menu_header_row(theme, prefix, layout, plan.layout.cols()),
                    );
                    row = row.saturating_add(1);
                    push_footer_band_row(&mut frame, plan, row, String::new());
                    row = row.saturating_add(1);
                }
                let widths = mixed_slash_menu_column_widths(
                    ctx.slash_registry,
                    prefix,
                    ctx.skills_menu.items,
                    layout.window,
                    ctx.slash_menu_categories,
                );
                for index in layout.window.rows() {
                    push_footer_band_row(
                        &mut frame,
                        plan,
                        row,
                        compose_slash_menu_option_row(
                            theme,
                            ctx.slash_registry,
                            prefix,
                            ctx.skills_menu.items,
                            index,
                            SlashMenuRowLayout {
                                selected: index == layout.selected,
                                column_widths: widths,
                                width: plan.layout.cols(),
                                include_metadata: ctx.slash_menu_categories,
                            },
                        ),
                    );
                    row = row.saturating_add(1);
                }
            } else {
                let selected = input.picker_selection_index % count;
                let start = update_edge_scroll_picker_window_start(
                    input.picker_window_start,
                    count,
                    selected,
                    input.picker_rows,
                );
                let window = edge_scroll_picker_window_from_start(count, start, input.picker_rows);
                let command_width = mixed_slash_completion_command_column_width(
                    ctx.slash_registry,
                    prefix,
                    ctx.skills_menu.items,
                    window,
                );
                for (row_offset, index) in window.rows().enumerate() {
                    push_footer_band_row(
                        &mut frame,
                        plan,
                        plan.footer
                            .picker_start
                            .saturating_add(u16::try_from(row_offset).unwrap_or(u16::MAX)),
                        compose_mixed_slash_completion_option_row(
                            theme,
                            ctx.slash_registry,
                            prefix,
                            ctx.skills_menu.items,
                            index,
                            index == selected,
                            CompletionRowLayout {
                                start_col: input.picker_start_col,
                                command_width,
                                width: plan.layout.cols(),
                            },
                        ),
                    );
                }
            }
        } else if input.picker_kind == PickerKind::File && !input.file_picker_items.is_empty() {
            let monochrome_theme = ctx.no_color.then(|| {
                let mut selected_theme = theme.clone();
                selected_theme.theme.approval_button_inactive_style =
                    format!("{}\x1b[7m", theme.approval_button_inactive_style.as_ref()).into();
                selected_theme
            });
            let picker_theme = monochrome_theme.as_ref().unwrap_or(theme);
            let selected = input.picker_selection_index % input.file_picker_items.len();
            let start = update_edge_scroll_picker_window_start(
                input.picker_window_start,
                input.file_picker_items.len(),
                selected,
                input.picker_rows,
            );
            let window = edge_scroll_picker_window_from_start(input.file_picker_items.len(), start, input.picker_rows);
            for (row_offset, index) in window.rows().enumerate() {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer
                        .picker_start
                        .saturating_add(u16::try_from(row_offset).unwrap_or(u16::MAX)),
                    compose_file_picker_option_row(
                        picker_theme,
                        input.picker_start_col,
                        &input.file_picker_items[index],
                        index == selected,
                        plan.layout.cols(),
                    ),
                );
            }
        } else if !input.picker_items.is_empty() {
            let selected = input.picker_selection_index % input.picker_items.len();
            let start = update_edge_scroll_picker_window_start(
                input.picker_window_start,
                input.picker_items.len(),
                selected,
                input.picker_rows,
            );
            let window = edge_scroll_picker_window_from_start(input.picker_items.len(), start, input.picker_rows);
            for (row_offset, index) in window.rows().enumerate() {
                push_footer_band_row(
                    &mut frame,
                    plan,
                    plan.footer
                        .picker_start
                        .saturating_add(u16::try_from(row_offset).unwrap_or(u16::MAX)),
                    compose_picker_option_row(
                        theme,
                        input.picker_kind,
                        input.picker_start_col,
                        input.picker_items[index],
                        index == selected,
                        plan.layout.cols(),
                    ),
                );
            }
        } else {
            push_footer_band_row(
                &mut frame,
                plan,
                plan.footer.picker_start,
                compose_picker_status_row(
                    theme,
                    input.picker_kind,
                    ctx.model_picker_stage,
                    input.picker_loading,
                    input.picker_failed,
                    input.picker_start_col,
                    plan.layout.cols(),
                ),
            );
        }
    }

    let needs_bottom_divider = input.ctx.maxxing_mode == MaxxingMode::Legacy
        || !input.input_visible
        || approval_active
        || question_active
        || appearance_active
        || compact_menu.is_some()
        || input.show_picker;
    push_footer_band_row(
        &mut frame,
        plan,
        plan.footer.bottom_divider,
        if needs_bottom_divider {
            compose_divider_row(theme, plan.layout.cols())
        } else {
            String::new()
        },
    );
    let hint = if let Some(approval) = input.approval {
        crate::footer_approval_ui::compose_inline_approval_hint_row(theme, approval, plan.layout.cols())
    } else if appearance_active {
        compose_appearance_menu_hint_row(theme, plan.layout.cols())
    } else if let Some(menu) = compact_menu.as_ref() {
        match menu {
            CompactCommandMenuProjection::Statusline(_) => compose_hint_row(
                theme,
                false,
                input.active_label.as_deref(),
                ctx,
                None,
                plan.layout.cols(),
            ),
            CompactCommandMenuProjection::Sandbox(_)
            | CompactCommandMenuProjection::Usage(_)
            | CompactCommandMenuProjection::Workspace(_)
            | CompactCommandMenuProjection::Mcp(_)
            | CompactCommandMenuProjection::Panel(_)
            | CompactCommandMenuProjection::Session(_) => {
                compose_compact_command_menu_hint_row(theme, plan.layout.cols(), menu)
            }
            CompactCommandMenuProjection::Model(_) => {
                compose_models_menu_hint_row(theme, plan.layout.cols(), ctx.ctrl_c_pending)
            }
        }
    } else if input.show_picker && input.picker_kind == PickerKind::Slash && input.slash_menu_layout.is_some() {
        compose_slash_menu_hint_row(theme, plan.layout.cols())
    } else {
        compose_hint_row(
            theme,
            approval_active,
            input.active_label.as_deref(),
            ctx,
            question_interaction(ctx.question),
            plan.layout.cols(),
        )
    };
    frame.danger_status_visible = !danger_status_text(approval_active, ctx, plan.layout.cols()).is_empty();
    push_footer_band_row(&mut frame, plan, plan.footer.hint, hint);
    frame.cursor = Cursor {
        row: cursor.row,
        col: cursor.col,
    };
    frame.cursor_visible = input.input_visible;
    Ok(frame)
}

#[cfg(test)]
mod tests;
