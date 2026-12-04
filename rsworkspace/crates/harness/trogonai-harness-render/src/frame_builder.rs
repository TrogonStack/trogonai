//! Assemble, paint, and commit one terminal frame.

use thiserror::Error;
use trogonai_harness_host::Tracer;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::Metrics;

use crate::frame_layout::CommittedLayoutSnapshot;
use crate::frame_retention::{FrameRetentionError, count_surface_changes, validate};
pub use crate::frame_retention::{RetainedTranscriptBody, TranscriptBodyDisposition};
use crate::frame_scroll_plan::{FrameDocumentAppend, FrameScrollPlan, FrameScrollPlanError};
use crate::frame_surface::{FrameSurface, FrameSurfaceError};
use crate::paint_plan::{
    CellOwner, FrameBand, FrameInvalidationError, FrameInvalidationRange, FrameInvalidationReason,
    FrameInvalidationSet, FrameRepaintWindow, FrameRepaintWindowOptions, PaintPlan, PaintPlanError,
    painted_band_change, painted_content_band,
};
use crate::terminal_diff::{
    FrameCommitInput, FrameCommitResult, FrameReset, FrameSink, FrameTerminalTransition, ShadowCommitState,
    TerminalDiffError, flush_frame, prepare_terminal_movement_for_frame,
};
use crate::transcript_blocks::RowProvenance;
use crate::ui_observer::{NormalFrameInput, ObservedActivity, UiObserver, UiObserverContext};

/// Content occupying the frame body.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameBody<'a> {
    /// The normal transcript.
    #[default]
    Transcript,
    /// A subagent panel containing the supplied presentation bytes.
    SubagentPanel(&'a [u8]),
    /// No body content.
    None,
}

/// Paints one component into an owned frame surface.
pub trait SurfacePainter {
    /// Paints into `surface`, respecting its plan and ownership checks.
    fn paint(&mut self, surface: &mut FrameSurface) -> Result<(), FrameSurfaceError>;
}

impl<F> SurfacePainter for F
where
    F: FnMut(&mut FrameSurface) -> Result<(), FrameSurfaceError>,
{
    fn paint(&mut self, surface: &mut FrameSurface) -> Result<(), FrameSurfaceError> {
        self(surface)
    }
}

/// Diagnostic counts for one or more frame builds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TraceCounters {
    /// Transcript body paint calls.
    pub body_paints: usize,
    /// Footer paint calls.
    pub footer_paints: usize,
    /// Activity paint calls.
    pub activity_paints: usize,
    /// Terminal commit attempts.
    pub frame_commits: usize,
    /// Cells changed unexpectedly while retaining transcript rows.
    pub retained_transcript_changed_cells: usize,
}

/// Whether trogonai-owned presentation is retained in the committed frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FramePresentation {
    /// Preserve styles and hyperlinks.
    #[default]
    Styled,
    /// Remove colors while preserving emphasis and hyperlinks.
    Monochrome,
    /// Remove styles and hyperlinks from trogonai-owned cells.
    Neutral,
}

/// Optional observation performed after a successful commit.
pub struct FrameObservation<'a> {
    /// Observer receiving the frame.
    pub observer: &'a mut UiObserver,
    /// Host capabilities used by the observer.
    pub context: &'a UiObserverContext<'a>,
    /// Transcript provenance attached to physical rows.
    pub row_provenance: &'a [RowProvenance],
    /// Visible activity metadata.
    pub activity: ObservedActivity<'a>,
    /// Whether assistant streaming is active.
    pub stream_active: bool,
    /// Whether the visible tail is a completed assistant presentation.
    pub completed_assistant_presentation_tail: bool,
}

/// Inputs for one frame build and commit.
pub struct BuildFrameOptions<'a> {
    /// Paint and ownership plan.
    pub plan: PaintPlan,
    /// Explicit committed geometry, when it differs from the shell snapshot.
    pub committed_layout: Option<CommittedLayoutSnapshot>,
    /// Body content kind.
    pub body: FrameBody<'a>,
    /// Whether transcript rows are painted or retained.
    pub transcript_body: TranscriptBodyDisposition,
    /// Whether this is a repaint captured for diagnostics.
    pub captured_repaint: bool,
    /// Canonical terminal scrolling plan.
    pub scroll_plan: FrameScrollPlan,
    /// Direct document append performed before painting.
    pub document_append: FrameDocumentAppend,
    /// Terminal mode transition performed before painting.
    pub terminal_transition: FrameTerminalTransition,
    /// Optional transcript body painter.
    pub body_painter: Option<&'a mut dyn SurfacePainter>,
    /// Optional footer painter.
    pub footer_painter: Option<&'a mut dyn SurfacePainter>,
    /// Optional activity painter.
    pub activity_painter: Option<&'a mut dyn SurfacePainter>,
    /// Presentation policy for trogonai-owned cells.
    pub presentation: FramePresentation,
    /// Optional diagnostic counters.
    pub trace_counters: Option<&'a mut TraceCounters>,
    /// Optional committed-frame observer.
    pub observation: Option<FrameObservation<'a>>,
    /// Optional diagnostic trace destination.
    pub tracer: Option<&'a Tracer>,
}

impl<'a> BuildFrameOptions<'a> {
    /// Starts a transcript frame with the supplied paint and scrolling plans.
    #[must_use]
    pub fn new(plan: PaintPlan, scroll_plan: FrameScrollPlan) -> Self {
        Self {
            plan,
            committed_layout: None,
            body: FrameBody::Transcript,
            transcript_body: TranscriptBodyDisposition::Paint,
            captured_repaint: false,
            scroll_plan,
            document_append: FrameDocumentAppend::default(),
            terminal_transition: FrameTerminalTransition::None,
            body_painter: None,
            footer_painter: None,
            activity_painter: None,
            presentation: FramePresentation::Styled,
            trace_counters: None,
            observation: None,
            tracer: None,
        }
    }
}

/// The simultaneously borrowed terminal state needed to commit a frame.
pub struct FrameShellParts<'a> {
    /// Authoritative terminal shadow.
    pub shadow: &'a mut Grid,
    /// Destination receiving terminal bytes.
    pub sink: &'a mut dyn FrameSink,
}

/// Shell state required by the frame builder.
pub trait FrameShell {
    /// Returns the authoritative shadow and terminal sink, or `None` when
    /// shadow tracking is disabled.
    fn frame_parts(&mut self) -> Option<FrameShellParts<'_>>;

    /// Returns the shell's last committed frame layout.
    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot;

    /// Returns whether history reset uses RIS.
    fn history_reset_uses_ris(&self) -> bool;

    /// Stores an invalidation that must be applied on the next frame.
    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError>;
}

/// A frame could not be built, painted, committed, or queued for retry.
#[derive(Debug, Error)]
pub enum FrameBuilderError {
    /// The shell has terminal shadowing disabled.
    #[error("terminal shadow is disabled")]
    ShadowVtDisabled,
    /// The paint plan is invalid.
    #[error(transparent)]
    PaintPlan(#[from] PaintPlanError),
    /// The scroll plan is invalid.
    #[error(transparent)]
    FrameScrollPlan(#[from] FrameScrollPlanError),
    /// The frame surface could not be painted or validated.
    #[error(transparent)]
    FrameSurface(#[from] FrameSurfaceError),
    /// Retained transcript rows conflict with the frame.
    #[error(transparent)]
    FrameRetention(#[from] FrameRetentionError),
    /// Terminal movement or commit failed.
    #[error(transparent)]
    TerminalDiff(#[from] TerminalDiffError),
    /// The shell could not store a retry invalidation.
    #[error(transparent)]
    FrameInvalidation(#[from] FrameInvalidationError),
}

/// Builds, paints, flushes, observes, and records retry state for one frame.
pub async fn build_and_flush_frame(
    shell: &mut dyn FrameShell,
    metrics: &mut Metrics,
    mut options: BuildFrameOptions<'_>,
) -> Result<FrameCommitResult, FrameBuilderError> {
    let committed_layout = options
        .committed_layout
        .unwrap_or_else(|| shell.committed_frame_layout());
    let history_reset_uses_ris = shell.history_reset_uses_ris();
    let mut plan = options.plan;

    let (result, surface) = {
        let parts = shell.frame_parts().ok_or(FrameBuilderError::ShadowVtDisabled)?;
        let terminal_scroll_rows = prepare_frame_plan(&mut plan, parts.shadow, committed_layout, &options)?;
        let repaint_window = frame_repaint_window(plan, options.transcript_body);
        log_frame_build_plan(plan, &options);
        let reset = FrameReset::from_plan(plan.reset_terminal, history_reset_uses_ris);
        if options.presentation == FramePresentation::Monochrome {
            options.document_append.bytes = crate::color_policy::without_sgr_colors(&options.document_append.bytes);
        }
        let movement = prepare_terminal_movement_for_frame(
            parts.shadow,
            &options.document_append,
            terminal_scroll_rows,
            options.scroll_plan.preserved_release_rows,
            plan.layout.cols(),
            plan.layout.rows(),
            alignment_clear_start_row(committed_layout, parts.shadow, plan.layout),
            options.terminal_transition,
            reset,
        )?;
        let mut surface = FrameSurface::from_shadow(plan, &movement.post_movement)?;
        paint_frame_surface(&mut surface, &movement, &mut options)?;
        match options.presentation {
            FramePresentation::Styled => {}
            FramePresentation::Monochrome => surface.remove_trogonai_owned_colors(),
            FramePresentation::Neutral => surface.neutralize_trogonai_owned_presentation(),
        }
        trace_retained_transcript_changes(&surface, &movement, &mut options);
        surface.validate()?;
        let result = flush_frame(FrameCommitInput {
            previous: parts.shadow,
            surface: &surface,
            repaint_window,
            synchronized_update: plan.synchronized_update,
            history_reset_uses_ris,
            scroll_plan: options.scroll_plan,
            document_append: &options.document_append,
            terminal_transition: options.terminal_transition,
            prepared_movement: Some(&movement),
            sink: parts.sink,
            metrics,
        })?;
        if let Some(counters) = options.trace_counters.as_deref_mut() {
            counters.frame_commits += 1;
        }
        log_frame_commit_result(plan, result, options.tracer);
        (result, surface)
    };

    observe_committed_frame(&surface, &plan, result, &mut options).await;
    record_retry_invalidation(shell, result)?;
    Ok(result)
}

fn alignment_clear_start_row(
    committed_layout: CommittedLayoutSnapshot,
    shadow: &Grid,
    target: trogonai_harness_types::Layout,
) -> u16 {
    if committed_layout.layout_id == 0
        || committed_layout.terminal_rows != shadow.rows()
        || committed_layout.terminal_cols != shadow.cols()
        || target.rows() != shadow.rows()
        || target.cols() != shadow.cols()
    {
        return 0;
    }
    if committed_layout.transcript_area.is_empty() {
        let owned_top = committed_layout.owned_band.top;
        return if owned_top > 0 && owned_top <= target.rows() {
            owned_top
        } else {
            0
        };
    }
    let transcript_bottom = committed_layout.transcript_area.bottom;
    if committed_layout.transcript_area.top > 0 && transcript_bottom < target.rows() {
        transcript_bottom + 1
    } else {
        0
    }
}

fn frame_repaint_window(plan: PaintPlan, transcript_body: TranscriptBodyDisposition) -> FrameRepaintWindow {
    match transcript_body {
        TranscriptBodyDisposition::Paint => FrameRepaintWindow::from_plan(
            plan,
            FrameRepaintWindowOptions {
                include_transcript: true,
                ..FrameRepaintWindowOptions::default()
            },
        ),
        TranscriptBodyDisposition::Retain(retained) => FrameRepaintWindow::from_plan(
            plan,
            FrameRepaintWindowOptions {
                include_transcript: false,
                retained_transcript_band: retained.source_area.to_band(CellOwner::Transcript),
            },
        ),
    }
}

fn prepare_frame_plan(
    plan: &mut PaintPlan,
    shadow: &Grid,
    committed_frame_layout: CommittedLayoutSnapshot,
    options: &BuildFrameOptions<'_>,
) -> Result<u16, FrameBuilderError> {
    plan.validate()?;
    if shadow.rows() != plan.layout.rows() || shadow.cols() != plan.layout.cols() {
        invalidate_current_owned_band(plan, FrameInvalidationReason::Resize, options.tracer);
    }
    options.scroll_plan.validate(plan.layout.rows())?;
    let terminal_scroll_rows = options.scroll_plan.terminal_scroll_rows;
    if terminal_scroll_rows > 0 {
        invalidate_current_owned_band(plan, FrameInvalidationReason::TerminalScroll, options.tracer);
    }
    if committed_frame_layout.layout_id != 0 {
        invalidate_owned_band_change(
            plan,
            committed_frame_layout.owned_band.to_band(CellOwner::Transcript),
            options.tracer,
        );
    }
    Ok(terminal_scroll_rows)
}

fn log_frame_build_plan(plan: PaintPlan, options: &BuildFrameOptions<'_>) {
    let Some(tracer) = options.tracer else {
        return;
    };
    tracer.log(
        "frame_plan",
        &format!(
            "build layout={}x{} transcript={}..{} footer={}..{} activity={}..{} invalidations={} body={} transcript_body={} captured={}",
            plan.layout.cols(),
            plan.layout.rows(),
            plan.transcript_band.top,
            plan.transcript_band.bottom,
            plan.footer_band.top,
            plan.footer_band.bottom,
            plan.activity_band.top,
            plan.activity_band.bottom,
            plan.invalidation.len,
            frame_body_name(options.body),
            transcript_body_name(options.transcript_body),
            options.captured_repaint,
        ),
    );
}

fn paint_frame_surface(
    surface: &mut FrameSurface,
    movement: &crate::terminal_diff::PreparedTerminalMovement,
    options: &mut BuildFrameOptions<'_>,
) -> Result<(), FrameBuilderError> {
    match options.transcript_body {
        TranscriptBodyDisposition::Paint => {
            if let Some(painter) = options.body_painter.as_deref_mut() {
                painter.paint(surface)?;
                if let Some(counters) = options.trace_counters.as_deref_mut() {
                    counters.body_paints += 1;
                }
            }
        }
        TranscriptBodyDisposition::Retain(retained) => {
            validate(
                surface.plan,
                matches!(options.body, FrameBody::Transcript),
                movement,
                retained,
            )?;
            surface.retain_transcript_band_from_grid(&movement.post_movement, retained.source_area)?;
        }
    }
    if let Some(painter) = options.footer_painter.as_deref_mut() {
        painter.paint(surface)?;
        if let Some(counters) = options.trace_counters.as_deref_mut() {
            counters.footer_paints += 1;
        }
    }
    if let Some(painter) = options.activity_painter.as_deref_mut() {
        painter.paint(surface)?;
        if let Some(counters) = options.trace_counters.as_deref_mut() {
            counters.activity_paints += 1;
        }
    }
    Ok(())
}

fn trace_retained_transcript_changes(
    surface: &FrameSurface,
    movement: &crate::terminal_diff::PreparedTerminalMovement,
    options: &mut BuildFrameOptions<'_>,
) {
    let TranscriptBodyDisposition::Retain(retained) = options.transcript_body else {
        return;
    };
    let changed = count_surface_changes(&movement.post_movement, surface, retained.source_area);
    if let Some(counters) = options.trace_counters.as_deref_mut() {
        counters.retained_transcript_changed_cells = changed;
    }
    if let Some(tracer) = options.tracer {
        tracer.log(
            "frame_diff",
            &format!(
                "retained_transcript source={}..{} occupied_last_row={} changed_cells={changed}",
                retained.source_area.top, retained.source_area.bottom, retained.occupied_last_row,
            ),
        );
    }
}

fn log_frame_commit_result(plan: PaintPlan, result: FrameCommitResult, tracer: Option<&Tracer>) {
    let Some(tracer) = tracer else {
        return;
    };
    tracer.log(
        "frame_diff",
        &format!(
            "result state={} bytes={} changed_cells={} full_repaint={} invalidation={} next_invalidations={}",
            shadow_commit_state_name(result.state()),
            result.bytes_written,
            result.changed_cells,
            result.full_repaint,
            first_invalidation_name(plan.invalidation),
            usize::from(result.retry_invalidation().is_some()),
        ),
    );
}

async fn observe_committed_frame(
    surface: &FrameSurface,
    plan: &PaintPlan,
    result: FrameCommitResult,
    options: &mut BuildFrameOptions<'_>,
) {
    if !result.is_committed() {
        return;
    }
    if let Some(observation) = options.observation.as_mut() {
        observation
            .observer
            .observe_normal_frame(
                observation.context,
                NormalFrameInput {
                    surface,
                    plan,
                    row_provenance: observation.row_provenance,
                    activity: observation.activity,
                    stream_active: observation.stream_active,
                    completed_assistant_presentation_tail: observation.completed_assistant_presentation_tail,
                },
            )
            .await;
    }
}

fn record_retry_invalidation(
    shell: &mut dyn FrameShell,
    result: FrameCommitResult,
) -> Result<(), FrameInvalidationError> {
    if let Some(range) = result.retry_invalidation() {
        shell.record_frame_invalidation(range)?;
    }
    Ok(())
}

fn first_invalidation_name(set: FrameInvalidationSet) -> &'static str {
    set.ranges()
        .first()
        .map_or("none", |range| invalidation_reason_name(range.reason))
}

fn invalidate_current_owned_band(plan: &mut PaintPlan, reason: FrameInvalidationReason, tracer: Option<&Tracer>) {
    invalidate_band(plan, reason, painted_content_band(*plan), tracer);
}

fn invalidate_owned_band_change(plan: &mut PaintPlan, previous: FrameBand, tracer: Option<&Tracer>) {
    if let Some(band) = painted_band_change(*plan, previous) {
        invalidate_band(plan, FrameInvalidationReason::OwnedBandChange, band, tracer);
    }
}

fn invalidate_band(plan: &mut PaintPlan, reason: FrameInvalidationReason, band: FrameBand, tracer: Option<&Tracer>) {
    if band.is_empty() {
        return;
    }
    append_frame_invalidation(
        plan,
        FrameInvalidationRange {
            reason,
            top: band.top,
            bottom: band.bottom,
        },
        tracer,
    );
    plan.footer_clean_allowed = false;
}

fn append_frame_invalidation(plan: &mut PaintPlan, range: FrameInvalidationRange, tracer: Option<&Tracer>) {
    let Some(collapsed) = plan.invalidation.append_or_collapse(range) else {
        return;
    };
    if let Some(tracer) = tracer {
        tracer.log(
            "frame_plan",
            &format!(
                "build_invalidation_collapse incoming_reason={} collapsed_reason={} top={} bottom={}",
                invalidation_reason_name(range.reason),
                invalidation_reason_name(collapsed.reason),
                collapsed.top,
                collapsed.bottom,
            ),
        );
    }
}

const fn frame_body_name(body: FrameBody<'_>) -> &'static str {
    match body {
        FrameBody::Transcript => "transcript",
        FrameBody::SubagentPanel(_) => "subagent_panel",
        FrameBody::None => "none",
    }
}

const fn transcript_body_name(body: TranscriptBodyDisposition) -> &'static str {
    match body {
        TranscriptBodyDisposition::Paint => "paint",
        TranscriptBodyDisposition::Retain(_) => "retain",
    }
}

const fn shadow_commit_state_name(state: ShadowCommitState) -> &'static str {
    match state {
        ShadowCommitState::Committed => "committed",
        ShadowCommitState::TerminalPartialWrite => "terminal_partial_write",
        ShadowCommitState::ShadowFeedFailed => "shadow_feed_failed",
    }
}

const fn invalidation_reason_name(reason: FrameInvalidationReason) -> &'static str {
    match reason {
        FrameInvalidationReason::Resize => "resize",
        FrameInvalidationReason::OwnedBandChange => "owned_band_change",
        FrameInvalidationReason::ViewportReanchor => "viewport_reanchor",
        FrameInvalidationReason::TerminalScroll => "terminal_scroll",
        FrameInvalidationReason::ExternalClear => "external_clear",
        FrameInvalidationReason::ToggleCommandOutput => "toggle_command_output",
        FrameInvalidationReason::PartialWrite => "partial_write",
        FrameInvalidationReason::ShadowFeedFailure => "shadow_feed_failure",
        FrameInvalidationReason::DiagnosticWipe => "diagnostic_wipe",
        FrameInvalidationReason::ReservedGapClear => "reserved_gap_clear",
    }
}

#[cfg(test)]
mod tests;
