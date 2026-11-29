//! Application composition for transactional terminal-frame rendering.
//!
//! `trogonai-harness-render` owns frame request transactions and frame construction. This
//! module owns the observable application boundary around one attempt: geometry
//! admission, retry restoration, commit publication, notification settlement,
//! and routing approval input to the currently active render queue.

use thiserror::Error;
use trogonai_harness_interaction::input_submit_runtime::PendingPhase;
use trogonai_harness_output::ActivityProjection;
use trogonai_harness_render::activity_overlay::ActivityPlacement;
use trogonai_harness_render::footer_layout::FooterRows;
use trogonai_harness_render::footer_render_input::{
    QueuedPromptCard, activity_projection_rows, transient_activity_gap_rows,
};
use trogonai_harness_render::footer_surface_frame::SurfaceFooterMeasurement;
use trogonai_harness_render::frame_builder::{FrameShell, FrameShellParts};
use trogonai_harness_render::frame_layout::{
    ActivityState, CommittedLayoutSnapshot, FooterMeasurement, PromptTurnReservation, Thinking, TranscriptFlowPreview,
};
use trogonai_harness_render::frame_surface::{FrameSurface, FrameSurfaceError, OwnerWritePolicy};
use trogonai_harness_render::frame_types::FrameRect;
use trogonai_harness_render::input_presentation::ComposerPrefixStyle;
use trogonai_harness_render::paint_plan::{CellOwner, FrameBand, FrameInvalidationError, FrameInvalidationRange};
use trogonai_harness_render::render_request::{
    ANIMATION_INTERVAL_MS, AttemptSnapshot, BeginAttemptError, Reason, ReasonSet, RenderRequestState,
};
use trogonai_harness_render::retired_settings::{InputAppearance, PresentationMode};
use trogonai_harness_render::terminal_diff::{FrameSink, ShadowCommitState};
use trogonai_harness_render::transcript_blocks::{
    TranscriptBlockKind, block_separator_newline_count, footer_boundary_gap_rows_for_tail,
};
use trogonai_harness_render::transcript_runtime::{TranscriptRuntime, TranscriptRuntimeError};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::TerminalSafe;

use crate::approval_render_requests::ApprovalRenderRequests;

/// Encodes an untrusted child display name for terminal presentation.
#[must_use]
pub fn encode_selected_child_display_name(raw_name: &str) -> String {
    TerminalSafe::encode(raw_name.as_bytes(), usize::MAX).into_string()
}

/// Couples one physical frame sink with the presentation owning retry
/// invalidations.
pub struct SurfaceFrameShell<'a> {
    shadow: Option<&'a mut Grid>,
    sink: &'a mut dyn FrameSink,
    invalidation_owner: &'a mut TranscriptRuntime,
    committed_frame_layout: CommittedLayoutSnapshot,
    history_reset_uses_ris: bool,
}

impl<'a> SurfaceFrameShell<'a> {
    /// Creates a frame shell whose output and invalidation owner may differ.
    pub fn new(
        shadow: Option<&'a mut Grid>,
        sink: &'a mut dyn FrameSink,
        invalidation_owner: &'a mut TranscriptRuntime,
        committed_frame_layout: CommittedLayoutSnapshot,
        history_reset_uses_ris: bool,
    ) -> Self {
        Self {
            shadow,
            sink,
            invalidation_owner,
            committed_frame_layout,
            history_reset_uses_ris,
        }
    }
}

impl FrameShell for SurfaceFrameShell<'_> {
    fn frame_parts(&mut self) -> Option<FrameShellParts<'_>> {
        Some(FrameShellParts {
            shadow: self.shadow.as_deref_mut()?,
            sink: self.sink,
        })
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.committed_frame_layout
    }

    fn history_reset_uses_ris(&self) -> bool {
        self.history_reset_uses_ris
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.invalidation_owner
            .record_frame_invalidation(range)
            .map_err(|error| match error {
                TranscriptRuntimeError::Invalidation(error) => error,
                TranscriptRuntimeError::InvalidFrameInvalidationRange => {
                    FrameInvalidationError::TooManyFrameInvalidations
                }
                _ => FrameInvalidationError::TooManyFrameInvalidations,
            })
    }
}

/// A pending user prompt card prepared for one frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingCardProjection {
    /// Terminal wire bytes for the card body.
    pub bytes: String,
    /// Total rows the card occupies, including leading advance.
    pub row_count: u16,
    /// Rows painted for the card body.
    pub paint_row_count: u16,
    /// Blank rows inserted before the card when the cursor is mid-line.
    pub leading_advance_rows: u16,
}

/// Paint bounds for one pending card inside a transcript band.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingCardPaintContext {
    /// Wire bytes to paint.
    bytes_start: usize,
    /// Wire bytes to paint.
    bytes_end: usize,
    /// First row to paint.
    row: u16,
    /// Maximum rows that fit the band.
    max_rows: u16,
}

impl PendingCardPaintContext {
    /// Resolves paint bounds for one pending card inside a transcript band.
    #[must_use]
    pub fn new(
        card: &PendingCardProjection,
        band: FrameBand,
        canonical_cursor_row: Option<u16>,
        activity_visible: bool,
    ) -> Option<Self> {
        if band.is_empty() {
            return None;
        }
        let row = canonical_cursor_row.map_or(band.top, |base| {
            base.saturating_add(card.leading_advance_rows).max(band.top)
        });
        if row > band.bottom {
            return None;
        }
        let blank_rows = u16::from(activity_visible && band.bottom > row);
        let bottom = band.bottom - blank_rows;
        let max_rows = card.paint_row_count.min(bottom.saturating_sub(row).saturating_add(1));
        if max_rows == 0 {
            return None;
        }
        let skip_lines = card.paint_row_count.saturating_sub(max_rows);
        let bytes_start = skip_newlines(&card.bytes, skip_lines);
        Some(Self {
            bytes_start,
            bytes_end: card.bytes.len(),
            row,
            max_rows,
        })
    }

    /// Paints the pending card into the transcript band.
    pub fn paint(self, card: &PendingCardProjection, surface: &mut FrameSurface) -> Result<(), FrameSurfaceError> {
        surface.write_ansi_band_no_wrap(
            self.row,
            self.max_rows,
            &card.bytes.as_bytes()[self.bytes_start..self.bytes_end],
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )?;
        Ok(())
    }
}

fn skip_newlines(text: &str, count: u16) -> usize {
    if count == 0 {
        return 0;
    }
    let mut remaining = count;
    let mut index = 0;
    for (offset, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                index = offset + 1;
                break;
            }
        }
    }
    index
}

/// Leading blank rows inserted before a pending card when the cursor is mid-line.
#[must_use]
pub fn pending_card_leading_advance_rows(cursor_row: u16, cursor_col: u16, content_bottom: u16) -> u16 {
    if cursor_col == 1 || cursor_row >= content_bottom {
        return 0;
    }
    let canonical_rows = block_separator_newline_count(TranscriptBlockKind::UnknownRaw, TranscriptBlockKind::UserTurn);
    let remaining = content_bottom.saturating_sub(cursor_row);
    if canonical_rows <= remaining {
        canonical_rows
    } else {
        remaining
    }
}

/// Converts logical card bytes into terminal wire bytes with CRLF line endings.
#[must_use]
pub fn pending_card_terminal_wire_bytes(logical: &str) -> String {
    let mut logical_end = logical.len();
    while logical_end > 0 && matches!(logical.as_bytes()[logical_end - 1], b'\n' | b'\r') {
        logical_end -= 1;
    }
    let source = &logical.as_bytes()[..logical_end];
    let missing_carriage_returns = source
        .iter()
        .enumerate()
        .filter(|(index, byte)| **byte == b'\n' && (*index == 0 || source[index - 1] != b'\r'))
        .count();
    let wire_len = source.len() + missing_carriage_returns;
    let mut wire = Vec::with_capacity(wire_len);
    for (index, byte) in source.iter().copied().enumerate() {
        if byte == b'\n' && (index == 0 || source[index - 1] != b'\r') {
            wire.push(b'\r');
        }
        wire.push(byte);
    }
    debug_assert_eq!(wire.len(), wire_len);
    String::from_utf8(wire).expect("pending card wire bytes are ASCII")
}

/// Returns whether pending-card activity should remain visible.
#[must_use]
pub const fn pending_prompt_activity_visible(pending_phase: Option<PendingPhase>) -> bool {
    match pending_phase {
        Some(PendingPhase::AwaitingAuth) | None => false,
        Some(_) => true,
    }
}

/// Shrinks a transcript area to exclude rows reserved for a pending tail.
#[must_use]
pub const fn transcript_area_before_pending_tail(area: FrameRect, tail_rows: u16) -> FrameRect {
    if area.is_empty() || tail_rows == 0 {
        return area;
    }
    if tail_rows >= area.height() {
        return FrameRect::empty();
    }
    FrameRect {
        top: area.top,
        bottom: area.bottom - tail_rows,
    }
}

/// Applies one pending card to a transcript flow preview.
#[must_use]
pub fn preview_with_pending_card(
    preview: TranscriptFlowPreview,
    pending: Option<&PendingCardProjection>,
) -> TranscriptFlowPreview {
    let Some(card) = pending else {
        return preview;
    };
    let mut next = preview;
    next.natural_visual_rows = next.natural_visual_rows.saturating_add(card.row_count);
    next.cursor_row = next.cursor_row.saturating_add(card.row_count);
    next.cursor_col = 1;
    next.replaceable_row = next.cursor_row;
    next.tail_kind = Some(TranscriptBlockKind::UserTurn);
    next.replaceable_active = false;
    next.trailing_boundary_blank_rows = 0;
    next.footer_boundary_gap_rows = 0;
    next
}

/// Reserves transcript and activity rows for a pending prompt turn.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn prompt_turn_reservation(
    canonical_preview: TranscriptFlowPreview,
    pending_card: Option<&PendingCardProjection>,
    footer_measurement: Option<&SurfaceFooterMeasurement>,
    frame_activity: ActivityState,
    stream_active: bool,
    full_transcript_active: bool,
    skills_menu_visible: bool,
    pending_submission_active: bool,
) -> PromptTurnReservation {
    if !matches!(frame_activity, ActivityState::None) {
        return PromptTurnReservation::default();
    }
    let Some(measurement) = footer_measurement else {
        return PromptTurnReservation::default();
    };
    if !measurement.input_visible
        || measurement.show_picker
        || measurement.picker_rows > 0
        || measurement.banner_active
        || measurement.footer_gap_active
        || stream_active
        || full_transcript_active
        || skills_menu_visible
    {
        return PromptTurnReservation::default();
    }
    if pending_card.is_some() || pending_submission_active {
        let canonical_rows = pending_card.map_or(canonical_preview.natural_visual_rows, |card| {
            canonical_preview
                .natural_visual_rows
                .saturating_add(card.row_count.saturating_sub(1))
        });
        return PromptTurnReservation {
            transcript_rows: canonical_rows,
            activity: ActivityState::thinking_after_user_turn(),
        };
    }
    PromptTurnReservation::default()
}

/// Expanded queued prompt cards prepared for one frame.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QueuedCardProjection {
    /// Owned card projections.
    pub cards: Vec<QueuedPromptCard>,
    /// Saturating total of card rows.
    pub row_count: u16,
    /// Whether one card owns the live editor.
    pub editor_active: bool,
}

/// Selects the composer appearance for the current presentation mode.
#[must_use]
pub const fn composer_input_appearance(mode: PresentationMode, configured: InputAppearance) -> InputAppearance {
    if matches!(mode, PresentationMode::Minimal) {
        InputAppearance::Lines
    } else {
        configured
    }
}

/// Selects the composer prefix for the current presentation mode.
#[must_use]
pub const fn composer_prefix_style(mode: PresentationMode) -> ComposerPrefixStyle {
    if matches!(mode, PresentationMode::Minimal) {
        ComposerPrefixStyle::Rail
    } else {
        ComposerPrefixStyle::Arrow
    }
}

/// Builds a queued-card projection from already composed card content.
#[must_use]
pub fn build_queued_card_projection(cards: impl IntoIterator<Item = QueuedPromptCard>) -> QueuedCardProjection {
    let cards: Vec<_> = cards.into_iter().collect();
    let row_count = cards
        .iter()
        .fold(0_u16, |rows, card| rows.saturating_add(card.row_count));
    let editor_active = cards.iter().any(|card| card.editing);
    QueuedCardProjection {
        cards,
        row_count,
        editor_active,
    }
}

/// Returns whether a file approval screen requires a physical clear.
#[must_use]
pub const fn approval_screen_needs_clear(
    screen_active: bool,
    request_id: u64,
    rows: u16,
    cols: u16,
    prior: Option<trogonai_harness_render::interaction_state::ApprovalScreenCommit>,
) -> bool {
    if !screen_active {
        return true;
    }
    let Some(prior) = prior else {
        return true;
    };
    prior.request_id != request_id || prior.rows != rows || prior.cols != cols
}

/// Updates assistant-tail finality only when the producer fact changes.
pub fn set_transcript_assistant_tail_writable(runtime: &mut TranscriptRuntime, writable: bool) -> bool {
    if runtime.transcript_release.assistant_tail_writable == writable {
        return false;
    }
    runtime.transcript_release = runtime.transcript_release.with_assistant_tail_writable(writable);
    true
}

/// Writes the names of captured frame reasons in declaration order.
#[must_use]
pub fn render_reason_names(reasons: ReasonSet) -> String {
    const REASONS: [(Reason, &str); 9] = [
        (Reason::FirstFrame, "FirstFrame"),
        (Reason::Transcript, "Transcript"),
        (Reason::Footer, "Footer"),
        (Reason::Modal, "Modal"),
        (Reason::SubagentPanel, "SubagentPanel"),
        (Reason::Animation, "Animation"),
        (Reason::Notification, "Notification"),
        (Reason::Resize, "Resize"),
        (Reason::ExternalDamage, "ExternalDamage"),
    ];
    let names: Vec<_> = REASONS
        .iter()
        .filter_map(|(reason, name)| reasons.contains(*reason).then_some(*name))
        .collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(",")
    }
}

/// Converts resolved footer rows back into a neutral frame measurement.
#[must_use]
pub const fn footer_measurement_from_rows(rows: FooterRows) -> FooterMeasurement {
    FooterMeasurement {
        natural_rows: rows.total_rows,
        min_rows: 1,
        max_rows: rows.total_rows,
        top_gap_rows: 0,
        input_rows: 1,
        picker_rows: if rows.picker_start <= rows.bottom_divider && rows.bottom_divider > rows.picker_divider {
            rows.bottom_divider - rows.picker_divider - 1
        } else {
            0
        },
        banner_rows: rows.banner_rows,
    }
}

/// Converts a resolved activity placement into solver state.
#[must_use]
pub const fn activity_state_from_placement(activity: ActivityPlacement) -> ActivityState {
    match activity {
        ActivityPlacement::TransientRow {
            row_count,
            gap_above_rows,
            footer_clearance_rows,
            tool_row,
            ..
        } => ActivityState::Thinking(Thinking {
            gap_above_activity: gap_above_rows,
            activity_rows: row_count,
            footer_gap_after_activity: footer_clearance_rows,
            tool_before_activity: tool_row.is_some(),
        }),
        ActivityPlacement::OverlayEntry(row) => ActivityState::OverlayEntry(row),
        ActivityPlacement::None => ActivityState::None,
    }
}

/// Converts a measured footer activity into solver state.
#[must_use]
pub fn frame_activity_state_from_measurement(
    shell: &TranscriptRuntime,
    measurement: &SurfaceFooterMeasurement,
) -> ActivityState {
    match &measurement.activity_projection {
        ActivityProjection::None => ActivityState::None,
        ActivityProjection::ToolSlot {
            active, thinking_label, ..
        } if *active => transient_activity_state(shell, &measurement.activity_projection, thinking_label.is_some()),
        ActivityProjection::TurnThinking { .. } => {
            transient_activity_state(shell, &measurement.activity_projection, false)
        }
        ActivityProjection::ToolSlot { .. } => ActivityState::None,
    }
}

fn transient_activity_state(
    shell: &TranscriptRuntime,
    projection: &ActivityProjection,
    tool_before_activity: bool,
) -> ActivityState {
    ActivityState::Thinking(Thinking {
        gap_above_activity: transient_activity_gap_rows(shell, tool_before_activity),
        activity_rows: activity_projection_rows(projection, shell.layout.cols()),
        footer_gap_after_activity: footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::TurnSummary)),
        tool_before_activity,
    })
}

/// Returns whether this surface may reset the physical primary terminal.
#[must_use]
pub const fn should_reset_physical_terminal(child_view_active: bool, main_reset_pending: bool) -> bool {
    !child_view_active && main_reset_pending
}

/// Terminal geometry relevant to frame admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameGeometry {
    /// Whether the terminal dimensions are known to be valid.
    pub dimensions_valid: bool,
    /// Terminal rows.
    pub rows: u16,
    /// Terminal columns.
    pub cols: u16,
}

impl FrameGeometry {
    const fn permits_frame(self) -> bool {
        self.dimensions_valid && self.rows > 0 && self.cols > 0
    }
}

/// Observable result produced by a frame renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameAttemptResult {
    /// Whether terminal output and the authoritative shadow committed.
    pub shadow_state: ShadowCommitState,
    /// Whether the committed frame contains animated presentation.
    pub animation_visible: bool,
    /// Whether the committed frame contains the elevated-permission warning.
    pub yolo_warning_visible: bool,
}

impl FrameAttemptResult {
    /// Returns whether the attempt may acknowledge its captured work.
    #[must_use]
    pub const fn is_committed(self) -> bool {
        self.shadow_state.is_committed()
    }
}

/// Result of preparing and rendering one captured snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameRenderOutcome {
    /// Input arrived at an interruptible preparation checkpoint.
    InputPending,
    /// Rendering reached a terminal commit outcome.
    Attempted(FrameAttemptResult),
}

/// Application effects used by the frame coordinator.
pub trait FrameRenderer {
    /// Rendering failure that should escape the event loop.
    type Error;

    /// Renders one captured snapshot.
    ///
    /// Requests raised through `requests` belong to a later attempt and are
    /// preserved whether this attempt commits or retries.
    fn render_frame(
        &mut self,
        snapshot: AttemptSnapshot,
        requests: &mut RenderRequestState,
    ) -> Result<FrameRenderOutcome, Self::Error>;

    /// Publishes application state that depends on a committed frame.
    fn frame_committed(&mut self, _snapshot: AttemptSnapshot, _result: FrameAttemptResult) {}

    /// Flushes notifications whose render reason was just committed.
    fn flush_notifications(&mut self) {}
}

/// Result of asking the coordinator to flush pending work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameFlush {
    /// Geometry, resize state, or an empty request queue admitted no attempt.
    Skipped,
    /// Input interrupted preparation and the snapshot was restored.
    InputPending,
    /// Terminal recovery is required and the snapshot was restored.
    Retry(ShadowCommitState),
    /// The snapshot committed and was acknowledged.
    Committed,
}

/// Failure to coordinate a frame attempt.
#[derive(Debug, Error)]
pub enum FrameFlushError<E> {
    /// Another attempt already owns a snapshot.
    #[error(transparent)]
    Attempt(#[from] BeginAttemptError),
    /// Frame preparation or rendering failed.
    #[error("frame rendering failed")]
    Render(E),
}

/// Composition boundary over the render queue for the active surface.
pub struct AppRenderRuntime<'requests> {
    requests: &'requests mut RenderRequestState,
}

impl<'requests> AppRenderRuntime<'requests> {
    /// Binds the coordinator to the currently active surface's request queue.
    #[must_use]
    pub const fn new(requests: &'requests mut RenderRequestState) -> Self {
        Self { requests }
    }

    /// Requests a frame on the active surface.
    pub fn request_active_surface_frame(&mut self, reason: Reason) {
        self.requests.request(reason);
    }

    /// Maps approval input to the active surface's modal frame reason.
    pub fn approval_requests(&mut self) -> ApprovalRenderRequests<'_> {
        ApprovalRenderRequests::new(self.requests)
    }

    /// Captures and flushes at most one coalesced frame snapshot.
    ///
    /// Captured work is acknowledged only after a committed terminal result.
    /// Errors, input interruption, partial writes, and shadow-feed failures
    /// restore it ahead of work raised while the attempt was in flight.
    pub fn flush_requested_frame<R: FrameRenderer>(
        &mut self,
        geometry: FrameGeometry,
        committed_at_ms: i64,
        renderer: &mut R,
    ) -> Result<FrameFlush, FrameFlushError<R::Error>> {
        if !geometry.permits_frame() {
            return Ok(FrameFlush::Skipped);
        }

        let Some(mut attempt) = self.requests.begin_attempt()? else {
            return Ok(FrameFlush::Skipped);
        };
        let snapshot = attempt.snapshot;
        let outcome = renderer
            .render_frame(snapshot, attempt.state_mut())
            .map_err(FrameFlushError::Render)?;

        match outcome {
            FrameRenderOutcome::InputPending => {
                attempt.state_mut().note_input_pending_abort();
                attempt.restore();
                Ok(FrameFlush::InputPending)
            }
            FrameRenderOutcome::Attempted(result) if !result.is_committed() => {
                attempt.state_mut().reset_input_pending_abort_streak();
                attempt.restore();
                Ok(FrameFlush::Retry(result.shadow_state))
            }
            FrameRenderOutcome::Attempted(result) => {
                attempt.commit(committed_at_ms, ANIMATION_INTERVAL_MS, result.animation_visible);
                renderer.frame_committed(snapshot, result);
                if snapshot.reasons.contains(Reason::Notification) {
                    renderer.flush_notifications();
                }
                Ok(FrameFlush::Committed)
            }
        }
    }
}

#[cfg(test)]
#[path = "app_render_runtime_tests.rs"]
mod tests;
