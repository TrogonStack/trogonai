//! Solve frame geometry and turn it into a paint plan.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use trogonai_harness_types::Layout;

use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::frame_types::FrameRect;
use crate::paint_plan::{
    CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationSet, PaintPlan, activity_band,
};
use crate::transcript_blocks::{TranscriptBlockKind, block_gap_rows_between, footer_boundary_gap_rows_for_tail};
use crate::viewport_selection::ViewportSelection;

/// Policy used to place a frame in the available terminal rows.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FramePlacementPolicy {
    /// Keep the frame compact until its content fills the available rows.
    CompactUntilFull,
}

/// Measured footer row requirements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FooterMeasurement {
    /// Natural footer height.
    pub natural_rows: u16,
    /// Minimum permitted footer height.
    pub min_rows: u16,
    /// Maximum permitted footer height, or zero for the natural height.
    pub max_rows: u16,
    /// Requested blank rows above an idle footer.
    pub top_gap_rows: u16,
    /// Input rows contributing to the measurement.
    pub input_rows: u16,
    /// Picker rows contributing to the measurement.
    pub picker_rows: u16,
    /// Banner rows contributing to the measurement.
    pub banner_rows: u16,
}

impl Default for FooterMeasurement {
    fn default() -> Self {
        Self {
            natural_rows: 0,
            min_rows: 0,
            max_rows: 0,
            top_gap_rows: 0,
            input_rows: 1,
            picker_rows: 0,
            banner_rows: 0,
        }
    }
}

/// Transcript geometry measured before final frame placement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptFlowPreview {
    /// Natural number of visual rows.
    pub natural_visual_rows: u16,
    /// Blank rows at the trailing block boundary.
    pub trailing_boundary_blank_rows: u16,
    /// Semantic gap requested before the footer.
    pub footer_boundary_gap_rows: u16,
    /// One-based cursor row.
    pub cursor_row: u16,
    /// One-based cursor column.
    pub cursor_col: u16,
    /// First replaceable row.
    pub replaceable_row: u16,
    /// Kind of the final transcript block.
    pub tail_kind: Option<TranscriptBlockKind>,
    /// Whether replacement is active.
    pub replaceable_active: bool,
    /// Whether a welcome block is split.
    pub welcome_split_active: bool,
    /// Number of split prefix lines.
    pub split_prefix_lines: usize,
    /// First split suffix line.
    pub split_suffix_start_line: usize,
}

impl Default for TranscriptFlowPreview {
    fn default() -> Self {
        Self {
            natural_visual_rows: 0,
            trailing_boundary_blank_rows: 0,
            footer_boundary_gap_rows: 0,
            cursor_row: 1,
            cursor_col: 1,
            replaceable_row: 1,
            tail_kind: None,
            replaceable_active: false,
            welcome_split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        }
    }
}

/// Activity requirements considered by the frame solver.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ActivityState {
    /// No activity is present.
    #[default]
    None,
    /// Thinking activity reserves transient rows.
    Thinking(Thinking),
    /// Activity overlays a transcript entry.
    OverlayEntry(u16),
}

/// Row requirements for thinking activity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Thinking {
    /// Blank rows above activity.
    pub gap_above_activity: u16,
    /// Primary activity rows.
    pub activity_rows: u16,
    /// Blank rows after activity.
    pub footer_gap_after_activity: u16,
    /// Whether a tool row precedes activity.
    pub tool_before_activity: bool,
}

impl Default for Thinking {
    fn default() -> Self {
        Self {
            gap_above_activity: 0,
            activity_rows: 1,
            footer_gap_after_activity: 0,
            tool_before_activity: false,
        }
    }
}

impl ActivityState {
    /// Thinking activity reserved immediately after a user turn.
    #[must_use]
    pub fn thinking_after_user_turn() -> Self {
        Self::Thinking(Thinking {
            gap_above_activity: block_gap_rows_between(
                TranscriptBlockKind::UserTurn,
                TranscriptBlockKind::AssistantTurn,
            ),
            footer_gap_after_activity: footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::TurnSummary)),
            ..Thinking::default()
        })
    }
}

/// Reserved transcript and activity rows for a pending prompt turn.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PromptTurnReservation {
    /// Transcript rows the pending turn will occupy.
    pub transcript_rows: u16,
    /// Activity rows reserved with the pending turn.
    pub activity: ActivityState,
}

impl PromptTurnReservation {
    /// Returns whether a prompt-turn reservation is active.
    #[must_use]
    pub const fn active(self) -> bool {
        self.transcript_rows > 0 && !matches!(self.activity, ActivityState::None)
    }
}

/// Content occupying the body area.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BodyMode {
    /// Normal transcript.
    #[default]
    Transcript,
    /// Subagent panel.
    SubagentPanel,
}

/// Geometry retained after a frame commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommittedLayoutSnapshot {
    /// Stable identifier for layout-affecting geometry.
    pub layout_id: u64,
    /// First frame-owned row.
    pub owned_top: u16,
    /// Complete owned band.
    pub owned_band: FrameRect,
    /// Body area.
    pub body_area: FrameRect,
    /// Transcript area.
    pub transcript_area: FrameRect,
    /// Footer area.
    pub footer_area: FrameRect,
    /// Primary activity row.
    pub activity_row: Option<u16>,
    /// Primary activity row count.
    pub activity_rows: u16,
    /// Tool activity row.
    pub tool_activity_row: Option<u16>,
    /// Solved frame height.
    pub solved_frame_height: u16,
    /// Terminal rows.
    pub terminal_rows: u16,
    /// Terminal columns.
    pub terminal_cols: u16,
}

impl Default for CommittedLayoutSnapshot {
    fn default() -> Self {
        Self {
            layout_id: 0,
            owned_top: 1,
            owned_band: FrameRect::empty(),
            body_area: FrameRect::empty(),
            transcript_area: FrameRect::empty(),
            footer_area: FrameRect::empty(),
            activity_row: None,
            activity_rows: 0,
            tool_activity_row: None,
            solved_frame_height: 0,
            terminal_rows: 0,
            terminal_cols: 0,
        }
    }
}

impl CommittedLayoutSnapshot {
    /// Captures a solved layout.
    #[must_use]
    pub const fn from_layout(layout: FrameLayout) -> Self {
        Self {
            layout_id: layout.layout_id,
            owned_top: layout.owned_top,
            owned_band: layout.owned_band,
            body_area: layout.body_area,
            transcript_area: layout.transcript_area,
            footer_area: layout.footer_area,
            activity_row: layout.activity_row,
            activity_rows: layout.activity_rows,
            tool_activity_row: layout.tool_activity_row,
            solved_frame_height: layout.solved_frame_height,
            terminal_rows: layout.terminal.rows(),
            terminal_cols: layout.terminal.cols(),
        }
    }

    /// Reconstructs committed geometry from a paint plan.
    #[must_use]
    pub fn from_paint_plan(plan: PaintPlan) -> Self {
        let owned_top = if !plan.preserved_band.is_empty() {
            plan.preserved_band.bottom.saturating_add(1)
        } else {
            first_owned_row(plan)
        };
        let owned_bottom = last_owned_row(plan);
        let owned_band = if owned_top > 0 && owned_bottom >= owned_top {
            FrameRect {
                top: owned_top,
                bottom: owned_bottom,
            }
        } else {
            FrameRect::empty()
        };
        let footer_area = rect_from_band(plan.footer_band);
        let body_bottom = if footer_area.is_empty() {
            owned_bottom
        } else {
            footer_area.top.saturating_sub(1)
        };
        let body_area = if !owned_band.is_empty() && body_bottom >= owned_top {
            FrameRect {
                top: owned_top,
                bottom: body_bottom,
            }
        } else {
            FrameRect::empty()
        };
        let mut layout = FrameLayout {
            layout_id: 0,
            terminal: plan.layout,
            owned_top,
            owned_band,
            body_area,
            transcript_area: rect_from_band(plan.transcript_band),
            footer_area,
            activity_row: plan.activity.row(),
            activity_rows: plan.activity.primary_row_count(),
            tool_activity_row: plan.activity.tool_row(),
            blank_area: rect_from_band(plan.blank_band),
            footer_gap_area: rect_from_band(plan.footer_gap_band),
            solved_frame_height: owned_band.height(),
            placement_policy: FramePlacementPolicy::CompactUntilFull,
        };
        layout.layout_id = layout_id(layout);
        Self::from_layout(layout)
    }
}

/// Inputs to the frame geometry solver.
#[derive(Clone, Copy, Debug)]
pub struct SolveInput {
    /// Terminal geometry.
    pub terminal: Layout,
    /// First currently owned row.
    pub owned_top: u16,
    /// Footer measurement.
    pub footer: FooterMeasurement,
    /// Transcript preview.
    pub transcript: TranscriptFlowPreview,
    /// Activity requirements.
    pub activity: ActivityState,
    /// Reserved rows for a pending prompt turn.
    pub prompt_turn: PromptTurnReservation,
    /// Body content mode.
    pub body_mode: BodyMode,
    /// Previously committed geometry.
    pub prior: CommittedLayoutSnapshot,
    /// Placement policy.
    pub placement_policy: FramePlacementPolicy,
}

/// Result of releasing preserved shell rows before solving.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreservedRowReleasePlan {
    /// Final solved layout.
    pub layout: FrameLayout,
    /// Number of released rows.
    pub released_rows: u16,
}

/// Solved geometry for one frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    /// Stable geometry identifier.
    pub layout_id: u64,
    /// Terminal geometry.
    pub terminal: Layout,
    /// First owned row.
    pub owned_top: u16,
    /// Complete owned band.
    pub owned_band: FrameRect,
    /// Body area.
    pub body_area: FrameRect,
    /// Transcript area.
    pub transcript_area: FrameRect,
    /// Footer area.
    pub footer_area: FrameRect,
    /// Primary activity row.
    pub activity_row: Option<u16>,
    /// Primary activity row count.
    pub activity_rows: u16,
    /// Tool activity row.
    pub tool_activity_row: Option<u16>,
    /// Blank boundary area.
    pub blank_area: FrameRect,
    /// Blank area between activity and footer.
    pub footer_gap_area: FrameRect,
    /// Total solved height.
    pub solved_frame_height: u16,
    /// Placement policy.
    pub placement_policy: FramePlacementPolicy,
}

/// Inputs needed to turn solved geometry into a paint plan.
#[derive(Clone, Copy, Debug)]
pub struct PaintPlanOptions {
    /// Footer row geometry.
    pub footer_rows: FooterRows,
    /// Transcript viewport.
    pub viewport: ViewportSelection,
    /// Activity placement.
    pub activity: ActivityPlacement,
    /// Explicit invalidations.
    pub invalidation: FrameInvalidationSet,
    /// Whether synchronized updates are used.
    pub synchronized_update: bool,
    /// Desired cursor.
    pub cursor_target: Option<FrameCursorTarget>,
    /// Whether scrollback is preserved.
    pub preserve_scrollback: bool,
    /// Whether the terminal is reset.
    pub reset_terminal: bool,
}

impl FrameLayout {
    /// Converts solved geometry into the commit-time paint plan.
    #[must_use]
    pub fn to_paint_plan(self, options: PaintPlanOptions) -> PaintPlan {
        let footer = shift_footer_rows(options.footer_rows, self.footer_area.top);
        let activity = shift_activity(
            options.activity,
            self.activity_row,
            self.activity_rows,
            self.tool_activity_row,
            self.transcript_area,
        );
        let preserved_band = if self.owned_top > 1 {
            FrameBand {
                top: 1,
                bottom: self.owned_top - 1,
                owner: CellOwner::PreservedShell,
            }
        } else {
            FrameBand::empty(CellOwner::PreservedShell)
        };
        let layout = Layout::from_geometry(
            self.terminal.rows(),
            self.terminal.cols(),
            if self.body_area.is_empty() {
                self.owned_top
            } else {
                self.body_area.bottom
            },
            footer.top_divider,
            footer.input_base,
            footer.bottom_divider,
            footer.hint,
        );
        PaintPlan {
            layout,
            viewport: options.viewport,
            footer,
            activity,
            preserved_band,
            transcript_band: self.transcript_area.to_band(CellOwner::Transcript),
            blank_band: self.blank_area.to_band(CellOwner::Gap),
            activity_band: activity_band(activity),
            footer_gap_band: self.footer_gap_area.to_band(CellOwner::Gap),
            footer_band: self.footer_area.to_band(CellOwner::Footer),
            invalidation: options.invalidation,
            footer_clean_allowed: options.invalidation.is_empty(),
            synchronized_update: options.synchronized_update,
            cursor_target: options.cursor_target,
            footer_reservation_source: FooterReservationSource::None,
            bottom_reserved_rows: 0,
            preserve_scrollback: options.preserve_scrollback,
            reset_terminal: options.reset_terminal,
        }
    }
}

/// Solves frame geometry without releasing preserved rows.
#[must_use]
pub fn solve(input: SolveInput) -> FrameLayout {
    let terminal_rows = input.terminal.rows();
    let owned_top = clamp_owned_top(input.owned_top, terminal_rows);
    let available_rows = rows_available_below(terminal_rows, owned_top);
    let footer_height = solve_footer_height(input.footer, available_rows);
    let reservation = solve_activity_reservation(input, footer_height, available_rows);
    let reserved_activity_rows = reservation
        .boundary_gap
        .saturating_add(reservation.activity_rows)
        .saturating_add(reservation.footer_gap);
    let body_capacity = available_rows
        .saturating_sub(footer_height)
        .saturating_sub(reserved_activity_rows);
    let natural_body_rows = match input.body_mode {
        BodyMode::Transcript | BodyMode::SubagentPanel => input.transcript.natural_visual_rows,
    };
    let transcript_height = natural_body_rows.min(body_capacity);
    let natural_content_rows = transcript_height
        .saturating_add(reserved_activity_rows)
        .saturating_add(footer_height);
    let transition_rows = solve_prompt_turn_reservation(input, footer_height, available_rows);
    let solved_frame_height = available_rows.min(natural_content_rows.max(transition_rows));
    let neutral_rows = solved_frame_height.saturating_sub(natural_content_rows);
    let owned_band = rect_from_top_height(owned_top, solved_frame_height);
    let transcript_area = rect_from_top_height(owned_top, transcript_height);
    let blank_top = if transcript_area.is_empty() {
        owned_top
    } else {
        transcript_area.bottom + 1
    };
    let blank_area = rect_from_top_height(blank_top, reservation.boundary_gap.saturating_add(neutral_rows));
    let activity_row = (reservation.activity_rows > 0)
        .then(|| blank_top + reservation.boundary_gap + if reservation.tool_before_activity { 2 } else { 0 });
    let tool_activity_row = reservation
        .tool_before_activity
        .then_some(blank_top + reservation.boundary_gap);
    let footer_gap_top = activity_row.map_or(blank_top + reservation.boundary_gap, |row| {
        row + reservation.primary_rows
    });
    let footer_gap_area = rect_from_top_height(footer_gap_top, reservation.footer_gap);
    let footer_top = if footer_height > 0 && !owned_band.is_empty() {
        owned_band.bottom - footer_height + 1
    } else {
        0
    };
    let footer_area = rect_from_top_height(footer_top, footer_height);
    let body_bottom = if footer_area.is_empty() {
        owned_band.bottom
    } else {
        footer_area.top.saturating_sub(1)
    };
    let body_area = if !owned_band.is_empty() && body_bottom >= owned_band.top {
        FrameRect {
            top: owned_band.top,
            bottom: body_bottom,
        }
    } else {
        FrameRect::empty()
    };
    let mut result = FrameLayout {
        layout_id: 0,
        terminal: input.terminal,
        owned_top,
        owned_band,
        body_area,
        transcript_area,
        footer_area,
        activity_row,
        activity_rows: if activity_row.is_some() {
            reservation.primary_rows
        } else {
            0
        },
        tool_activity_row,
        blank_area,
        footer_gap_area,
        solved_frame_height,
        placement_policy: input.placement_policy,
    };
    result.layout_id = layout_id(result);
    result
}

/// Solves geometry after releasing only the preserved rows needed for growth.
#[must_use]
pub fn solve_with_preserved_row_release(input: SolveInput, release_floor_rows: u16) -> PreservedRowReleasePlan {
    let initial = solve(input);
    if input.terminal.rows() == 0 || input.terminal.cols() == 0 {
        return PreservedRowReleasePlan {
            layout: initial,
            released_rows: 0,
        };
    }
    let mut maximum_input = input;
    maximum_input.owned_top = 1;
    if input.owned_top == 1 {
        maximum_input.prompt_turn = PromptTurnReservation::default();
    }
    let maximum = solve(maximum_input);
    let geometry_top = if maximum.solved_frame_height == 0 {
        initial.owned_top
    } else {
        initial
            .owned_top
            .min(input.terminal.rows() - maximum.solved_frame_height + 1)
    };
    let floor_top = 1.max(initial.owned_top.saturating_sub(release_floor_rows));
    let layout = solve(SolveInput {
        owned_top: geometry_top.min(floor_top),
        ..input
    });
    PreservedRowReleasePlan {
        released_rows: initial.owned_top.saturating_sub(layout.owned_top),
        layout,
    }
}

#[derive(Default)]
struct ActivityReservation {
    boundary_gap: u16,
    activity_rows: u16,
    primary_rows: u16,
    footer_gap: u16,
    tool_before_activity: bool,
}

fn solve_prompt_turn_reservation(input: SolveInput, footer_height: u16, available_rows: u16) -> u16 {
    if !matches!(input.activity, ActivityState::None) || !input.prompt_turn.active() {
        return 0;
    }
    let reservation = solve_activity_reservation(
        SolveInput {
            transcript: TranscriptFlowPreview {
                natural_visual_rows: input.prompt_turn.transcript_rows,
                ..input.transcript
            },
            activity: input.prompt_turn.activity,
            prompt_turn: PromptTurnReservation::default(),
            ..input
        },
        footer_height,
        available_rows,
    );
    input
        .prompt_turn
        .transcript_rows
        .saturating_add(reservation.boundary_gap)
        .saturating_add(reservation.activity_rows)
        .saturating_add(reservation.footer_gap)
        .saturating_add(footer_height)
}

fn solve_activity_reservation(input: SolveInput, footer_height: u16, available_rows: u16) -> ActivityReservation {
    let min_body_rows = u16::from(input.transcript.natural_visual_rows > 0);
    if let ActivityState::Thinking(Thinking {
        gap_above_activity,
        activity_rows,
        footer_gap_after_activity,
        tool_before_activity,
    }) = input.activity
    {
        let primary_rows = activity_rows.max(1);
        let full_rows = if tool_before_activity {
            primary_rows.saturating_add(2)
        } else {
            primary_rows
        };
        let fixed_rows = footer_height
            .saturating_add(min_body_rows)
            .saturating_add(gap_above_activity)
            .saturating_add(footer_gap_after_activity);
        if available_rows >= fixed_rows.saturating_add(full_rows) {
            return ActivityReservation {
                boundary_gap: gap_above_activity,
                activity_rows: full_rows,
                primary_rows,
                footer_gap: footer_gap_after_activity,
                tool_before_activity,
            };
        }
        if available_rows >= fixed_rows.saturating_add(1) {
            return ActivityReservation {
                boundary_gap: gap_above_activity,
                activity_rows: 1,
                primary_rows: 1,
                footer_gap: footer_gap_after_activity,
                tool_before_activity: false,
            };
        }
    }
    let transcript_gap = input
        .transcript
        .trailing_boundary_blank_rows
        .max(input.transcript.footer_boundary_gap_rows);
    let idle_gap = transcript_gap.max(input.footer.top_gap_rows);
    if idle_gap > 0
        && footer_height > 0
        && available_rows >= footer_height.saturating_add(min_body_rows).saturating_add(idle_gap)
    {
        return ActivityReservation {
            boundary_gap: idle_gap,
            primary_rows: 1,
            ..ActivityReservation::default()
        };
    }
    ActivityReservation {
        primary_rows: 1,
        ..ActivityReservation::default()
    }
}

const fn clamp_owned_top(owned_top: u16, terminal_rows: u16) -> u16 {
    if terminal_rows == 0 {
        0
    } else if owned_top == 0 {
        1
    } else if owned_top < terminal_rows {
        owned_top
    } else {
        terminal_rows
    }
}

const fn rows_available_below(terminal_rows: u16, owned_top: u16) -> u16 {
    if terminal_rows == 0 || owned_top == 0 || owned_top > terminal_rows {
        0
    } else {
        terminal_rows - owned_top + 1
    }
}

const fn rect_from_band(band: FrameBand) -> FrameRect {
    if band.is_empty() {
        FrameRect::empty()
    } else {
        FrameRect {
            top: band.top,
            bottom: band.bottom,
        }
    }
}

fn first_owned_row(plan: PaintPlan) -> u16 {
    [
        plan.transcript_band,
        plan.blank_band,
        plan.activity_band,
        plan.footer_gap_band,
        plan.footer_band,
    ]
    .into_iter()
    .filter(|band| !band.is_empty())
    .map(|band| band.top)
    .min()
    .unwrap_or(0)
}

fn last_owned_row(plan: PaintPlan) -> u16 {
    [
        plan.transcript_band,
        plan.blank_band,
        plan.activity_band,
        plan.footer_gap_band,
        plan.footer_band,
    ]
    .into_iter()
    .filter(|band| !band.is_empty())
    .map(|band| band.bottom)
    .max()
    .unwrap_or(0)
}

const fn solve_footer_height(measurement: FooterMeasurement, available_rows: u16) -> u16 {
    if available_rows == 0 {
        return 0;
    }
    let max_rows = if measurement.max_rows == 0 {
        measurement.natural_rows
    } else {
        measurement.max_rows
    };
    let min_rows = if measurement.min_rows < max_rows {
        measurement.min_rows
    } else {
        max_rows
    };
    let natural = if measurement.natural_rows < min_rows {
        min_rows
    } else if measurement.natural_rows > max_rows {
        max_rows
    } else {
        measurement.natural_rows
    };
    if natural < available_rows {
        natural
    } else {
        available_rows
    }
}

const fn rect_from_top_height(top: u16, height: u16) -> FrameRect {
    if top == 0 || height == 0 {
        FrameRect::empty()
    } else {
        FrameRect {
            top,
            bottom: top + height - 1,
        }
    }
}

fn layout_id(layout: FrameLayout) -> u64 {
    let mut hasher = DefaultHasher::new();
    layout.terminal.hash(&mut hasher);
    layout.owned_top.hash(&mut hasher);
    layout.owned_band.hash(&mut hasher);
    layout.body_area.hash(&mut hasher);
    layout.transcript_area.hash(&mut hasher);
    layout.footer_area.hash(&mut hasher);
    layout.activity_row.hash(&mut hasher);
    layout.activity_rows.hash(&mut hasher);
    layout.tool_activity_row.hash(&mut hasher);
    layout.blank_area.hash(&mut hasher);
    layout.footer_gap_area.hash(&mut hasher);
    layout.solved_frame_height.hash(&mut hasher);
    layout.placement_policy.hash(&mut hasher);
    let value = hasher.finish();
    if value == 0 { 1 } else { value }
}

fn shift_footer_rows(rows: FooterRows, top: u16) -> FooterRows {
    if top == 0 || rows.top == top {
        return rows;
    }
    FooterRows {
        top,
        top_divider: shift_row(rows.top_divider, rows.top, top),
        banner: shift_row(rows.banner, rows.top, top),
        input_base: shift_row(rows.input_base, rows.top, top),
        picker_divider: shift_row(rows.picker_divider, rows.top, top),
        picker_start: shift_row(rows.picker_start, rows.top, top),
        bottom_divider: shift_row(rows.bottom_divider, rows.top, top),
        hint: shift_row(rows.hint, rows.top, top),
        ..rows
    }
}

const fn shift_row(row: u16, old_top: u16, new_top: u16) -> u16 {
    if row <= old_top {
        new_top
    } else {
        new_top + (row - old_top)
    }
}

fn shift_activity(
    activity: ActivityPlacement,
    row: Option<u16>,
    row_count: u16,
    tool_row: Option<u16>,
    transcript_area: FrameRect,
) -> ActivityPlacement {
    match activity {
        ActivityPlacement::TransientRow {
            gap_above_rows,
            footer_clearance_rows,
            ..
        } => row.map_or(ActivityPlacement::None, |solved_row| ActivityPlacement::TransientRow {
            row: solved_row,
            row_count: row_count.max(1),
            gap_above_rows,
            footer_clearance_rows,
            tool_row,
        }),
        ActivityPlacement::OverlayEntry(overlay_row) if transcript_area.contains_row(overlay_row) => {
            ActivityPlacement::OverlayEntry(overlay_row)
        }
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => ActivityPlacement::None,
    }
}

#[cfg(test)]
mod tests;
