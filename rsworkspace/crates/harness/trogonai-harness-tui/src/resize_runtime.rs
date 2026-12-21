//! Terminal resize observation, debouncing, and geometry application.
//!
//! Terminal polling lives in [`trogonai_harness_host::terminal_input`]; this module owns the cooperative resize lifecycle that reads those facts and decides when geometry may commit.

use core::sync::atomic::{AtomicU8, Ordering};
use core::time::Duration;

use thiserror::Error;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::paint_plan::{FrameInvalidationError, FrameInvalidationRange, FrameInvalidationReason};
use trogonai_harness_render::render_request::{Reason, RenderRequestState};
use trogonai_harness_render::terminal::LayoutError;
use trogonai_harness_render::transcript_runtime::{ResizeObservation, ResizeObservationPhase, ResizeObservationResult};
use trogonai_harness_types::{Layout, Metrics};

use crate::constants::{
    AFFIRMATIVE_CLAIMED_BIT, CLEAR_AFFIRMATIVE_CLAIMED_MASK, CLEAR_RESIZE_PENDING_MASK, RESIZE_PENDING_BIT,
};
use crate::cursor_probe::{self, Parser, Protocol};

/// One-based terminal cursor position used to reconcile resize observations.
pub type CursorPosition = cursor_probe::Position;

/// Resize lifecycle admission for committing the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameCommit {
    /// No resize-specific commit is pending.
    None,
    /// A light resize frame may commit.
    Light,
    /// A settled reset frame may commit.
    Reset,
}

/// Geometry and transcript work required by a resize redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RedrawMode {
    /// Apply live geometry without a full replay.
    ResizeLight,
    /// Replay the visible viewport at settled width.
    ReplayViewport,
    /// Re-anchor the owned top row before painting.
    ReanchorTop,
}

/// Whether the platform reports terminal size changes through a resize signal.
#[must_use]
pub const fn supports_resize_signal() -> bool {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "haiku",
    ))]
    {
        true
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "haiku",
    )))]
    {
        false
    }
}

/// Prevents affirmative approval input from racing an unprocessed resize signal.
#[derive(Debug, Default)]
pub struct ResizeApprovalInterlock {
    state: AtomicU8,
}

impl ResizeApprovalInterlock {
    /// Records a pending signal without blocking the signal handler.
    pub fn note_resize_signal(&self) {
        self.state.fetch_or(RESIZE_PENDING_BIT, Ordering::Relaxed);
    }

    /// Consumes one pending resize notification while retaining any approval claim.
    #[must_use]
    pub fn take_resize_pending(&self) -> bool {
        let previous = self.state.fetch_and(CLEAR_RESIZE_PENDING_MASK, Ordering::AcqRel);
        previous & RESIZE_PENDING_BIT != 0
    }

    /// Claims affirmative input only while no resize or earlier claim is pending.
    #[must_use]
    pub fn claim_affirmative(&self) -> bool {
        self.state
            .compare_exchange(0, AFFIRMATIVE_CLAIMED_BIT, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Releases a previously acquired affirmative-input claim.
    pub fn release_affirmative(&self) {
        let previous = self.state.fetch_and(CLEAR_AFFIRMATIVE_CLAIMED_MASK, Ordering::Release);
        debug_assert!(previous & AFFIRMATIVE_CLAIMED_BIT != 0);
    }

    /// Whether a resize notification is waiting to be consumed.
    #[must_use]
    pub fn resize_pending(&self) -> bool {
        self.state.load(Ordering::Acquire) & RESIZE_PENDING_BIT != 0
    }

    #[cfg(test)]
    fn affirmative_claimed(&self) -> bool {
        self.state.load(Ordering::Acquire) & AFFIRMATIVE_CLAIMED_BIT != 0
    }
}

/// Failure while applying resize runtime work.
#[derive(Debug, Error)]
pub enum ResizeRuntimeError {
    /// A frame invalidation could not be recorded.
    #[error(transparent)]
    Invalidation(#[from] FrameInvalidationError),
    /// The terminal did not provide usable resize geometry.
    #[error(transparent)]
    Layout(#[from] LayoutError),
    /// A cursor measurement could not begin because another probe still owns input.
    #[error(transparent)]
    CursorProbe(#[from] cursor_probe::BeginError),
    /// Terminal reset after resize was refused.
    #[error("terminal reset after resize failed")]
    TerminalReset,
}

/// Terminal surface used while collecting resize facts.
pub trait ResizeTerminal {
    /// Reads terminal geometry with the requested footer reservation.
    fn query_layout(&self, footer_rows: u16) -> Result<Layout, LayoutError>;

    /// Requests a cursor position report using the selected protocol.
    fn request_resize_cursor_position(&self, protocol: Protocol) -> Result<(), LayoutError>;
}

/// Breadcrumb kinds resize recording shares with `/trace` render metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeRenderKind {
    /// A redraw was requested.
    Redraw,
    /// Terminal geometry was applied.
    Resize,
}

/// Shell state mutated by the resize lifecycle.
pub trait ResizeShell {
    /// Current terminal geometry used to plan the owned viewport and footer.
    fn layout(&self) -> Layout;
    /// Replaces the geometry after a terminal resize has been accepted.
    fn set_layout(&mut self, layout: Layout);
    /// First terminal row owned by the application frame.
    fn owned_top_row(&self) -> u16;
    /// Moves the start of the application-owned frame to `row`.
    fn set_owned_top_row(&mut self, row: u16);
    /// First terminal row currently represented by the transcript viewport.
    fn viewport_top_row(&self) -> u16;
    /// Reanchors the transcript viewport at `row`.
    fn set_viewport_top_row(&mut self, row: u16);
    /// One-based terminal row where the runtime expects the cursor.
    fn cursor_row(&self) -> u16;
    /// Updates the runtime's expected one-based cursor row.
    fn set_cursor_row(&mut self, row: u16);
    /// One-based terminal column where the runtime expects the cursor.
    fn cursor_col(&self) -> u16;
    /// Updates the runtime's expected one-based cursor column.
    fn set_cursor_col(&mut self, col: u16);
    /// Whether the next frame must compact scrollback before repainting.
    fn pending_scroll_compact(&self) -> bool;
    /// Marks whether scrollback compaction is required by the next frame.
    fn set_pending_scroll_compact(&mut self, pending: bool);
    /// Discards the cached transcript anchor because resize changed its geometry.
    fn invalidate_transcript_anchor(&mut self, reason: &'static str);
    /// Adds a damaged terminal row range to the next frame's repaint plan.
    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError>;
    /// Whether at least one complete frame exists to recover from invalid geometry.
    fn has_committed_frame(&self) -> bool;
    /// Whether the latest terminal-size query produced unusable dimensions.
    fn terminal_dimensions_invalid(&self) -> bool;
    /// Records whether terminal geometry is currently unusable.
    fn set_terminal_dimensions_invalid(&mut self, invalid: bool);
    /// Whether a settled resize must reset terminal state on the next frame.
    fn terminal_reset_pending(&self) -> bool;
    /// Marks whether the next frame must reset terminal state after resize.
    fn set_terminal_reset_pending(&mut self, pending: bool);
    /// Measured history displacement caused by terminal reflow, in rows.
    fn resize_history_row_delta(&self) -> Option<i32>;
    /// Retains the measured history displacement until the reset frame commits.
    fn set_resize_history_row_delta(&mut self, delta: Option<i32>);
    /// Resize geometry and cursor measurement awaiting lifecycle completion.
    fn pending_resize_observation(&self) -> Option<ResizeObservation>;
    /// Replaces the resize observation carried between live and settled frames.
    fn set_pending_resize_observation(&mut self, observation: Option<ResizeObservation>);
    /// Provides mutable access to the in-flight resize observation.
    fn pending_resize_observation_mut(&mut self) -> Option<&mut ResizeObservation>;
    /// Pending frame reasons and resize-debounce state.
    fn render_requests(&self) -> &RenderRequestState;
    /// Provides mutable access to pending frame reasons and resize-debounce state.
    fn render_requests_mut(&mut self) -> &mut RenderRequestState;
    /// Footer viewport cache invalidated when resize clears terminal cells externally.
    fn footer_viewport(&mut self) -> &mut FooterViewport;
    /// Whether the next frame must clear the application viewport before painting.
    fn viewport_clear_pending(&self) -> bool;
    /// Marks whether the next frame must clear the application viewport.
    fn set_viewport_clear_pending(&mut self, pending: bool);
    /// Minimum transcript height preserved when settled width is replayed.
    fn min_visible_viewport_rows(&self) -> u16;

    /// Estimated cursor row after reflow to the target column count, when known.
    fn estimated_reflowed_cursor_row(&self, _target_cols: u16) -> Option<u32> {
        None
    }

    /// Invalidates the transcript's cached presentation.
    fn mark_transcript_dirty(&mut self) {}

    /// Records terminal dimensions in the session's resize history.
    fn record_resize(&mut self, cols: u16, rows: u16);

    /// Requests a terminal reset using the measured history displacement.
    fn request_terminal_reset_after_resize(&mut self, history_row_delta: Option<i32>)
    -> Result<(), ResizeRuntimeError>;

    /// Forwards resize diagnostics to the session-owned render trace.
    fn record_resize_render_event(&mut self, kind: ResizeRenderKind, detail: &str) {
        let _ = (kind, detail);
    }
}

/// Stable dependencies and scheduling facts for one resize collection pass.
pub struct ResizeFactsInput<'a> {
    /// Interlock that transfers resize signals from the signal handler.
    pub resize_interlock: &'a ResizeApprovalInterlock,
    /// Number of terminal rows reserved for the footer.
    pub footer_rows: u16,
    /// Quiet period required before committing settled-width geometry.
    pub debounce_ms: i64,
    /// Whether this pass may begin or resume a cursor-position probe.
    pub cursor_probe_allowed: bool,
    /// Process environment used to choose a terminal-safe probe protocol.
    pub environment: &'a dyn Environment,
    /// Monotonic timestamp for this collection pass, in milliseconds.
    pub now_ms: i64,
    /// Trace destination for resize lifecycle diagnostics.
    pub tracer: &'a Tracer,
}

struct ResizeObservationContext<'a, T: ResizeTerminal> {
    terminal: &'a T,
    probe: &'a mut Parser,
    footer_rows: u16,
    environment: &'a dyn Environment,
    tracer: &'a Tracer,
}

/// Whether a layout failure means terminal geometry is temporarily unavailable.
#[must_use]
pub const fn is_invalid_layout_error(error: LayoutError) -> bool {
    matches!(
        error,
        LayoutError::UnableToReadTerminalSize | LayoutError::TerminalTooSmallError
    )
}

/// Computes a saturating history-row correction from the expected and observed cursor.
#[must_use]
pub fn measured_cursor_row_delta(expected_row: u32, actual_row: u16) -> i32 {
    let expected = i64::from(expected_row);
    let actual = i64::from(actual_row);
    i32::try_from((expected - actual).clamp(i64::from(i32::MIN), i64::from(i32::MAX)))
        .unwrap_or(if expected >= actual { i32::MAX } else { i32::MIN })
}

/// Defers full viewport replay until geometry settles after the resize burst.
#[must_use]
pub fn resize_mode_for_signal_pass(
    old_layout: Layout,
    new_layout: Layout,
    pending_replay: bool,
    settled: bool,
) -> Option<RedrawMode> {
    let size_changed = new_layout.rows() != old_layout.rows() || new_layout.cols() != old_layout.cols();
    if !settled {
        return size_changed.then_some(RedrawMode::ResizeLight);
    }
    let should_replay = pending_replay || size_changed;
    should_replay.then_some(RedrawMode::ReplayViewport)
}

/// Queues geometry-appropriate redraw work and records its invalidation boundary.
pub fn request_redraw(
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    mode: RedrawMode,
    tracer: &Tracer,
) -> Result<(), ResizeRuntimeError> {
    let detail = format!(
        "mode={mode:?} terminal={}x{} owned_top={} viewport_top={} content_bottom={} cursor={},{}",
        shell.layout().cols(),
        shell.layout().rows(),
        shell.owned_top_row(),
        shell.viewport_top_row(),
        shell.layout().content_bottom(),
        shell.cursor_row(),
        shell.cursor_col(),
    );
    shell.record_resize_render_event(ResizeRenderKind::Redraw, &detail);
    trace_log!(
        tracer,
        "resize",
        "request_redraw mode={mode:?} layout={}x{} viewport_top={} content_bottom={} cursor={},{}",
        shell.layout().cols(),
        shell.layout().rows(),
        shell.viewport_top_row(),
        shell.layout().content_bottom(),
        shell.cursor_row(),
        shell.cursor_col(),
    );
    match mode {
        RedrawMode::ResizeLight | RedrawMode::ReplayViewport => {
            if shell.cursor_row() > shell.layout().content_bottom() {
                shell.set_cursor_row(shell.layout().content_bottom());
            }
            shell.set_viewport_clear_pending(true);
            shell.mark_transcript_dirty();
            if mode == RedrawMode::ReplayViewport {
                reserve_visible_viewport_rows(shell, shell.min_visible_viewport_rows());
            }
            shell.footer_viewport().invalidate_after_external_clear();
            record_owned_band_invalidation(shell, FrameInvalidationReason::Resize)?;
        }
        RedrawMode::ReanchorTop => reanchor_top_for_frame(shell, metrics, tracer)?,
    }
    shell.render_requests_mut().request(Reason::Footer);
    Ok(())
}

fn reanchor_top_for_frame(
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    tracer: &Tracer,
) -> Result<(), ResizeRuntimeError> {
    metrics.add_full_redraw();
    shell.set_cursor_row(shell.owned_top_row());
    shell.set_cursor_col(1);
    shell.set_viewport_top_row(shell.owned_top_row());
    shell.set_pending_scroll_compact(false);
    shell.invalidate_transcript_anchor("reanchor_top_frame");
    shell.mark_transcript_dirty();
    shell.footer_viewport().invalidate_after_external_clear();
    record_owned_band_invalidation(shell, FrameInvalidationReason::ViewportReanchor)?;
    trace_log!(
        tracer,
        "frame_plan",
        "reanchor_top_frame_deferred owned_top={} rows={}",
        shell.owned_top_row(),
        shell.layout().rows(),
    );
    Ok(())
}

/// Advances resize observation and commits geometry only after its admission checks.
pub fn collect_resize_facts(
    terminal: &impl ResizeTerminal,
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    probe: &mut Parser,
    input: ResizeFactsInput<'_>,
) -> Result<(), ResizeRuntimeError> {
    let ResizeFactsInput {
        resize_interlock,
        footer_rows,
        debounce_ms,
        cursor_probe_allowed,
        environment,
        now_ms,
        tracer,
    } = input;
    let mut observation_context = ResizeObservationContext {
        terminal,
        probe,
        footer_rows,
        environment,
        tracer,
    };
    if supports_resize_signal() {
        if cursor_probe_allowed {
            resume_resize_cursor_probe_after_paste(observation_context.probe, now_ms, tracer);
        }
        match observation_context.probe.poll(millis_to_duration(now_ms)) {
            cursor_probe::PollResult::Nothing => {}
            cursor_probe::PollResult::ProbeTimedOut => {
                trace_log!(tracer, "resize", "cursor_measure_failed err=Timeout");
                finish_pending_resize_probe(shell, None, tracer);
            }
            cursor_probe::PollResult::LateWindowExpired => {
                trace_log!(tracer, "resize", "cursor_measure_late_window_expired");
            }
        }

        let _ = admit_resize_signal(shell, resize_interlock, now_ms, debounce_ms, "facts", tracer);

        if resize_observation_awaiting(shell.pending_resize_observation()) {
            return Ok(());
        }

        if shell.render_requests().resize_dirty {
            if queued_observation_matches_deadline(shell) {
                if now_ms < shell.render_requests().resize_apply_after_ms {
                    return Ok(());
                }
                settle_pending_resize(
                    &mut observation_context,
                    shell,
                    metrics,
                    debounce_ms,
                    cursor_probe_allowed,
                    now_ms,
                )?;
                return Ok(());
            }
            if !cursor_probe_allowed || !observation_context.probe.can_begin() {
                return Ok(());
            }
            observe_dirty_resize(&mut observation_context, shell, metrics, now_ms)?;
            return Ok(());
        }
        if !shell.render_requests().pending_settled_width_reflow
            || now_ms < shell.render_requests().resize_apply_after_ms
        {
            return Ok(());
        }
        settle_pending_resize(
            &mut observation_context,
            shell,
            metrics,
            debounce_ms,
            cursor_probe_allowed,
            now_ms,
        )?;
        return Ok(());
    }

    let next_layout = match terminal.query_layout(footer_rows) {
        Ok(layout) => layout,
        Err(error) => {
            handle_invalid_resize(shell, error, tracer)?;
            return Ok(());
        }
    };
    if next_layout.rows() == shell.layout().rows()
        && next_layout.cols() == shell.layout().cols()
        && !shell.terminal_dimensions_invalid()
    {
        return Ok(());
    }

    shell.set_layout(next_layout);
    shell.set_terminal_dimensions_invalid(false);
    record_owned_band_invalidation(shell, FrameInvalidationReason::Resize)?;
    metrics.add_debounced_resize();
    request_redraw(shell, metrics, RedrawMode::ReplayViewport, tracer)
}

/// Transfers a pending platform signal into the debounced render lifecycle.
#[must_use]
pub fn admit_resize_signal(
    shell: &mut impl ResizeShell,
    resize_interlock: &ResizeApprovalInterlock,
    now_ms: i64,
    debounce_ms: i64,
    source: &str,
    tracer: &Tracer,
) -> bool {
    if !supports_resize_signal() || !resize_interlock.take_resize_pending() {
        return false;
    }
    shell.render_requests_mut().observe_resize_signal(now_ms, debounce_ms);
    trace_log!(
        tracer,
        "frame_schedule",
        "resize_block begin source={source} apply_after_ms={} pending_reason_count={}",
        shell.render_requests().resize_apply_after_ms,
        shell.render_requests().pending_reason_count(),
    );
    true
}

/// Whether unfinished resize work currently owns the frame-commit boundary.
#[must_use]
pub fn blocks_frame_commit(shell: &impl ResizeShell) -> bool {
    shell.render_requests().blocks_frame_commit()
        || resize_observation_awaiting(shell.pending_resize_observation())
        || resize_light_committed(shell.pending_resize_observation())
}

fn resize_light_ready(shell: &impl ResizeShell) -> bool {
    let Some(observation) = shell.pending_resize_observation() else {
        return false;
    };
    observation.phase == ResizeObservationPhase::Live
        && !resize_observation_awaiting(Some(observation))
        && shell.render_requests().pending_settled_width_reflow
        && !shell.terminal_reset_pending()
}

fn resize_reset_queued(shell: &impl ResizeShell) -> bool {
    let Some(observation) = shell.pending_resize_observation() else {
        return false;
    };
    observation.phase == ResizeObservationPhase::ResetQueued && shell.terminal_reset_pending()
}

/// Classifies the resize frame that may commit without bypassing pending observation.
#[must_use]
pub fn pending_frame_commit(shell: &impl ResizeShell, resize_reason: bool) -> FrameCommit {
    if resize_reset_queued(shell) {
        return FrameCommit::Reset;
    }
    if resize_reason && resize_light_ready(shell) {
        return FrameCommit::Light;
    }
    FrameCommit::None
}

/// Advances resize lifecycle state after the admitted frame has committed.
pub fn acknowledge_frame_commit(shell: &mut impl ResizeShell, commit: FrameCommit, tracer: &Tracer) {
    match commit {
        FrameCommit::None => {}
        FrameCommit::Light => {
            let Some(observation) = shell.pending_resize_observation_mut() else {
                return;
            };
            if observation.phase != ResizeObservationPhase::Live {
                return;
            }
            observation.phase = ResizeObservationPhase::SettlePending;
        }
        FrameCommit::Reset => {
            let Some(observation) = shell.pending_resize_observation() else {
                return;
            };
            if observation.phase != ResizeObservationPhase::ResetQueued {
                return;
            }
            shell.set_pending_resize_observation(None);
            shell.set_resize_history_row_delta(None);
            shell.render_requests_mut().acknowledge_settled_resize_commit();
            trace_log!(tracer, "resize", "settled_reset_committed");
        }
    }
}

fn resize_observation_awaiting(observation: Option<ResizeObservation>) -> bool {
    let Some(pending) = observation else {
        return false;
    };
    matches!(pending.result, ResizeObservationResult::Awaiting)
}

fn resize_light_committed(observation: Option<ResizeObservation>) -> bool {
    let Some(pending) = observation else {
        return false;
    };
    pending.phase == ResizeObservationPhase::SettlePending
}

fn queued_observation_matches_deadline(shell: &impl ResizeShell) -> bool {
    let Some(observation) = shell.pending_resize_observation() else {
        return false;
    };
    observation.phase == ResizeObservationPhase::ResetQueued
        && observation.apply_after_ms == shell.render_requests().resize_apply_after_ms
}

fn observe_dirty_resize<T: ResizeTerminal>(
    context: &mut ResizeObservationContext<'_, T>,
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    now_ms: i64,
) -> Result<(), ResizeRuntimeError> {
    let next_layout = match context.terminal.query_layout(context.footer_rows) {
        Ok(layout) => layout,
        Err(error) => {
            handle_invalid_resize(shell, error, context.tracer)?;
            if !shell.render_requests().pending_settled_width_reflow {
                shell.set_pending_resize_observation(None);
            } else {
                let apply_after_ms = shell.render_requests().resize_apply_after_ms;
                if let Some(observation) = shell.pending_resize_observation_mut() {
                    observation.result = ResizeObservationResult::Unavailable;
                    observation.apply_after_ms = apply_after_ms;
                }
            }
            shell.render_requests_mut().complete_resize_geometry(false);
            log_resize_block_end(shell, context.tracer);
            return Ok(());
        }
    };

    let recovering_invalid_dimensions = shell.terminal_dimensions_invalid();
    let size_changed = next_layout.rows() != shell.layout().rows() || next_layout.cols() != shell.layout().cols();
    let queued_reset = shell
        .pending_resize_observation()
        .is_some_and(|observation| observation.phase == ResizeObservationPhase::ResetQueued)
        || (shell.terminal_reset_pending() && shell.render_requests().pending_settled_width_reflow);

    if !size_changed {
        if recovering_invalid_dimensions {
            apply_resize_with_layout_resolved(shell, metrics, next_layout, true, None, context.tracer)?;
        }
        if shell.render_requests().pending_settled_width_reflow {
            let phase = if queued_reset {
                ResizeObservationPhase::ResetQueued
            } else if resize_light_committed(shell.pending_resize_observation()) {
                ResizeObservationPhase::SettlePending
            } else {
                ResizeObservationPhase::Live
            };
            shell.set_pending_resize_observation(Some(ResizeObservation {
                layout: next_layout,
                apply_after_ms: shell.render_requests().resize_apply_after_ms,
                expected_row: None,
                result: ResizeObservationResult::Unavailable,
                phase,
            }));
            if queued_reset {
                return Ok(());
            }
        } else {
            shell.set_pending_resize_observation(None);
        }
        shell.render_requests_mut().complete_resize_geometry(false);
        log_resize_block_end(shell, context.tracer);
        return Ok(());
    }

    let phase = if queued_reset {
        ResizeObservationPhase::ResetQueued
    } else {
        ResizeObservationPhase::Live
    };
    prepare_resize_observation(context, shell, next_layout, phase, now_ms)?;
    if phase == ResizeObservationPhase::ResetQueued {
        return Ok(());
    }

    apply_resize_with_layout_resolved(shell, metrics, next_layout, false, None, context.tracer)?;
    log_resize_block_end(shell, context.tracer);
    Ok(())
}

fn prepare_resize_observation<T: ResizeTerminal>(
    context: &mut ResizeObservationContext<'_, T>,
    shell: &mut impl ResizeShell,
    next_layout: Layout,
    phase: ResizeObservationPhase,
    now_ms: i64,
) -> Result<(), ResizeRuntimeError> {
    if phase == ResizeObservationPhase::Live {
        shell.set_resize_history_row_delta(None);
    }
    let expected_row = expected_resize_cursor_row(shell, next_layout);
    let mut result = ResizeObservationResult::Unavailable;
    if expected_row.is_some()
        && next_layout.cols() >= cursor_probe::CONFIRMATION_TAG_COLUMN
        && context.probe.can_begin()
    {
        let protocol = resize_cursor_probe_protocol(context.environment);
        let deadline_ms = add_millis(
            now_ms,
            i64::try_from(cursor_probe::RESPONSE_IDLE_TIMEOUT.as_millis()).unwrap_or(i64::MAX),
        );
        context.probe.begin(protocol, millis_to_duration(deadline_ms))?;
        match context.terminal.request_resize_cursor_position(protocol) {
            Ok(()) => {
                result = ResizeObservationResult::Awaiting;
                trace_log!(
                    context.tracer,
                    "resize",
                    "cursor_measure_requested protocol={protocol:?} expected_reflow_row={} apply_after_ms={} deadline_ms={deadline_ms} phase={phase:?}",
                    expected_row.unwrap_or(0),
                    shell.render_requests().resize_apply_after_ms,
                );
            }
            Err(error) => {
                context.probe.cancel();
                trace_log!(context.tracer, "resize", "cursor_measure_failed err={error}",);
            }
        }
    } else if expected_row.is_some() && next_layout.cols() < cursor_probe::CONFIRMATION_TAG_COLUMN {
        trace_log!(
            context.tracer,
            "resize",
            "cursor_measure_skipped reason=terminal_too_narrow cols={}",
            next_layout.cols(),
        );
    }
    shell.set_pending_resize_observation(Some(ResizeObservation {
        layout: next_layout,
        apply_after_ms: shell.render_requests().resize_apply_after_ms,
        expected_row,
        result,
        phase,
    }));
    Ok(())
}

fn settle_pending_resize<T: ResizeTerminal>(
    context: &mut ResizeObservationContext<'_, T>,
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    debounce_ms: i64,
    cursor_probe_allowed: bool,
    now_ms: i64,
) -> Result<(), ResizeRuntimeError> {
    let observation = shell.pending_resize_observation().unwrap_or(ResizeObservation {
        layout: shell.layout(),
        apply_after_ms: shell.render_requests().resize_apply_after_ms,
        expected_row: None,
        result: ResizeObservationResult::Unavailable,
        phase: ResizeObservationPhase::Live,
    });
    if resize_observation_awaiting(Some(observation)) {
        return Ok(());
    }

    let next_layout = match context.terminal.query_layout(context.footer_rows) {
        Ok(layout) => layout,
        Err(error) => {
            handle_invalid_resize(shell, error, context.tracer)?;
            shell.render_requests_mut().complete_resize_geometry(false);
            log_resize_block_end(shell, context.tracer);
            return Ok(());
        }
    };
    if next_layout.rows() != observation.layout.rows() || next_layout.cols() != observation.layout.cols() {
        shell.render_requests_mut().observe_resize_signal(now_ms, debounce_ms);
        let phase = if observation.phase == ResizeObservationPhase::ResetQueued {
            ResizeObservationPhase::ResetQueued
        } else {
            ResizeObservationPhase::Live
        };
        if !cursor_probe_allowed {
            return Ok(());
        }
        prepare_resize_observation(context, shell, next_layout, phase, now_ms)?;
        if phase == ResizeObservationPhase::ResetQueued {
            return Ok(());
        }
        apply_resize_with_layout_resolved(shell, metrics, next_layout, false, None, context.tracer)?;
        log_resize_block_end(shell, context.tracer);
        return Ok(());
    }

    let history_row_delta = match observation.result {
        ResizeObservationResult::Measured(delta) => Some(delta),
        ResizeObservationResult::Awaiting | ResizeObservationResult::Unavailable => None,
    };
    shell.set_pending_resize_observation(Some(observation));
    if let Some(observation) = shell.pending_resize_observation_mut() {
        observation.phase = ResizeObservationPhase::ResetQueued;
    }
    apply_resize_with_layout_resolved(shell, metrics, next_layout, true, history_row_delta, context.tracer)?;
    shell.render_requests_mut().complete_resize_geometry(false);
    log_resize_block_end(shell, context.tracer);
    Ok(())
}

/// Applies an observed cursor position only to the matching pending resize observation.
pub fn complete_resize_cursor_probe(shell: &mut impl ResizeShell, position: CursorPosition, tracer: &Tracer) {
    finish_pending_resize_probe(shell, Some(position), tracer);
}

/// Pauses cursor-response parsing while pasted bytes own the input stream.
pub fn suspend_resize_cursor_probe_for_paste(probe: &mut Parser, tracer: &Tracer) {
    if !probe.suspend_for_paste() {
        return;
    }
    trace_log!(tracer, "resize", "cursor_measure_paused reason=paste_start");
}

/// Resumes a paused cursor probe with a fresh idle deadline after paste input ends.
pub fn resume_resize_cursor_probe_after_paste(probe: &mut Parser, now_ms: i64, tracer: &Tracer) {
    if !probe.resume_after_paste(millis_to_duration(now_ms)) {
        return;
    }
    trace_log!(tracer, "resize", "cursor_measure_resumed reason=paste_end");
}

fn finish_pending_resize_probe(shell: &mut impl ResizeShell, position: Option<CursorPosition>, tracer: &Tracer) {
    let Some(observation) = shell.pending_resize_observation() else {
        trace_log!(tracer, "resize", "cursor_measure_orphan_response");
        return;
    };
    if !resize_observation_awaiting(Some(observation)) {
        trace_log!(tracer, "resize", "cursor_measure_orphan_response");
        return;
    }

    if shell.render_requests().resize_apply_after_ms != observation.apply_after_ms {
        let apply_after_ms = shell.render_requests().resize_apply_after_ms;
        if let Some(observation) = shell.pending_resize_observation_mut() {
            observation.result = ResizeObservationResult::Unavailable;
            observation.apply_after_ms = apply_after_ms;
        }
        trace_log!(
            tracer,
            "resize",
            "cursor_measure_stale probe_apply_after_ms={} current_apply_after_ms={}",
            observation.apply_after_ms,
            shell.render_requests().resize_apply_after_ms,
        );
        return;
    }

    let row_delta = position.and_then(|actual| {
        observation
            .expected_row
            .map(|expected_row| measured_cursor_row_delta(expected_row, actual.row()))
    });
    if let Some(observation) = shell.pending_resize_observation_mut() {
        observation.result = row_delta
            .map(ResizeObservationResult::Measured)
            .unwrap_or(ResizeObservationResult::Unavailable);
    }
    shell.set_resize_history_row_delta(row_delta);
    trace_log!(
        tracer,
        "resize",
        "cursor_measure expected_reflow_row={} actual_row={} actual_col={} history_row_delta={} valid={}",
        observation.expected_row.unwrap_or(0),
        position.map_or(0, CursorPosition::row),
        position.map_or(0, CursorPosition::col),
        row_delta.unwrap_or(0),
        row_delta.is_some(),
    );
}

fn log_resize_block_end(shell: &impl ResizeShell, tracer: &Tracer) {
    trace_log!(
        tracer,
        "frame_schedule",
        "resize_block end pending_reason_count={} invalidations={}",
        shell.render_requests().pending_reason_count(),
        shell.render_requests().pending_invalidations().ranges().len(),
    );
}

fn add_millis(now_ms: i64, duration_ms: i64) -> i64 {
    now_ms.saturating_add(duration_ms)
}

fn millis_to_duration(now_ms: i64) -> Duration {
    Duration::from_millis(now_ms.clamp(0, i64::MAX) as u64)
}

fn resize_cursor_probe_protocol(environment: &dyn Environment) -> Protocol {
    if environment.var("TMUX").is_some() {
        Protocol::AnsiTagged
    } else {
        Protocol::Private
    }
}

/// Marks unusable geometry and schedules a clean redraw when measurements recover.
pub fn handle_invalid_resize(
    shell: &mut impl ResizeShell,
    error: LayoutError,
    tracer: &Tracer,
) -> Result<(), ResizeRuntimeError> {
    if !is_invalid_layout_error(error) {
        return Err(error.into());
    }
    if !shell.has_committed_frame() {
        return Err(error.into());
    }
    shell.set_terminal_dimensions_invalid(true);
    record_owned_band_invalidation(shell, FrameInvalidationReason::Resize)?;
    shell.footer_viewport().invalidate_after_external_clear();
    trace_log!(
        tracer,
        "resize",
        "invalid_dimensions err={error} prior_layout={}x{} owned_top={} pending_invalidations={}",
        shell.layout().cols(),
        shell.layout().rows(),
        shell.owned_top_row(),
        shell.render_requests().pending_invalidations().ranges().len(),
    );
    Ok(())
}

fn record_owned_band_invalidation(
    shell: &mut impl ResizeShell,
    reason: FrameInvalidationReason,
) -> Result<(), ResizeRuntimeError> {
    if shell.layout().rows() == 0 {
        return Ok(());
    }
    let mut top = shell.owned_top_row();
    if top == 0 || top > shell.layout().rows() {
        top = 1;
    }
    shell.record_frame_invalidation(FrameInvalidationRange {
        reason,
        top,
        bottom: shell.layout().rows(),
    })?;
    Ok(())
}

/// Applies admitted terminal geometry and its required viewport reconciliation.
pub fn apply_resize_with_layout(
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    new_layout: Layout,
    settled: bool,
    tracer: &Tracer,
) -> Result<(), ResizeRuntimeError> {
    apply_resize_with_layout_resolved(shell, metrics, new_layout, settled, None, tracer)
}

fn apply_resize_with_layout_resolved(
    shell: &mut impl ResizeShell,
    metrics: &mut Metrics,
    new_layout: Layout,
    settled: bool,
    history_row_delta: Option<i32>,
    tracer: &Tracer,
) -> Result<(), ResizeRuntimeError> {
    let size_changed = new_layout.rows() != shell.layout().rows() || new_layout.cols() != shell.layout().cols();
    let recovering_invalid_dimensions = shell.terminal_dimensions_invalid();
    if size_changed {
        shell.record_resize(new_layout.cols(), new_layout.rows());
    }
    let picked_mode = resize_mode_for_signal_pass(
        shell.layout(),
        new_layout,
        shell.render_requests().pending_settled_width_reflow || recovering_invalid_dimensions,
        settled,
    );

    trace_log!(
        tracer,
        "resize",
        "apply old={}x{} new={}x{} size_changed={} settled={} pending_width_reflow={} mode={:?}",
        shell.layout().cols(),
        shell.layout().rows(),
        new_layout.cols(),
        new_layout.rows(),
        size_changed,
        settled,
        shell.render_requests().pending_settled_width_reflow,
        picked_mode,
    );

    let Some(mode) = picked_mode else {
        return Ok(());
    };
    let detail = format!(
        "old={}x{} new={}x{} settled={settled} mode={mode:?} history_delta={history_row_delta:?} pending_reflow={} invalid_dimensions={recovering_invalid_dimensions}",
        shell.layout().cols(),
        shell.layout().rows(),
        new_layout.cols(),
        new_layout.rows(),
        shell.render_requests().pending_settled_width_reflow,
    );
    shell.record_resize_render_event(ResizeRenderKind::Resize, &detail);
    let needs_owned_band_invalidation = size_changed || recovering_invalid_dimensions;

    if !settled {
        debug_assert!(size_changed);
        shell.set_layout(new_layout);
        shell.set_terminal_dimensions_invalid(false);
        record_owned_band_invalidation(shell, FrameInvalidationReason::Resize)?;
        metrics.add_debounced_resize();
        shell.render_requests_mut().complete_resize_geometry(true);
        request_redraw(shell, metrics, mode, tracer)?;
        return Ok(());
    }

    if needs_owned_band_invalidation {
        shell.set_layout(new_layout);
        shell.set_terminal_dimensions_invalid(false);
        record_owned_band_invalidation(shell, FrameInvalidationReason::Resize)?;
    }
    metrics.add_debounced_resize();

    if shell.render_requests().pending_settled_width_reflow {
        if let Some(observation) = shell.pending_resize_observation_mut() {
            observation.phase = ResizeObservationPhase::ResetQueued;
        } else {
            shell.set_pending_resize_observation(Some(ResizeObservation {
                layout: new_layout,
                apply_after_ms: shell.render_requests().resize_apply_after_ms,
                expected_row: None,
                result: history_row_delta
                    .map(ResizeObservationResult::Measured)
                    .unwrap_or(ResizeObservationResult::Unavailable),
                phase: ResizeObservationPhase::ResetQueued,
            }));
        }
    }
    if shell.render_requests().pending_settled_width_reflow || size_changed {
        shell.request_terminal_reset_after_resize(history_row_delta)?;
    }
    request_redraw(shell, metrics, mode, tracer)
}

fn reserve_visible_viewport_rows(shell: &mut impl ResizeShell, min_body_rows: u16) {
    let layout = shell.layout();
    if min_body_rows == 0 || layout.content_bottom() == 0 {
        return;
    }
    let reserve_rows = min_body_rows.min(layout.content_bottom());
    if reserve_rows == 0 {
        return;
    }
    let desired_top = layout.content_bottom() - reserve_rows + 1;
    let target_top = desired_top.max(shell.owned_top_row());
    if shell.viewport_top_row() <= target_top {
        return;
    }
    shell.set_viewport_clear_pending(true);
    shell.set_viewport_top_row(target_top);
    let _ = shell.record_frame_invalidation(FrameInvalidationRange {
        reason: FrameInvalidationReason::ViewportReanchor,
        top: target_top,
        bottom: layout.rows(),
    });
}

fn expected_resize_cursor_row(shell: &impl ResizeShell, new_layout: Layout) -> Option<u32> {
    if shell.owned_top_row() != 1
        || (new_layout.cols() == shell.layout().cols() && new_layout.rows() == shell.layout().rows())
    {
        return None;
    }
    shell.estimated_reflowed_cursor_row(new_layout.cols())
}

#[cfg(test)]
#[path = "resize_runtime_tests.rs"]
mod tests;
