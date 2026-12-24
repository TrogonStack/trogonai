use core::cell::Cell;

use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_render::paint_plan::FrameInvalidationSet;
use trogonai_harness_render::terminal::LayoutError;
use trogonai_harness_types::Layout;

use super::*;

struct TestShell<'a> {
    layout: Layout,
    layout_apply_order: Option<&'a Cell<u8>>,
    owned_top_row: u16,
    cursor_row: u16,
    cursor_col: u16,
    viewport_top_row: u16,
    pending_scroll_compact: bool,
    viewport_clear_pending: bool,
    min_visible_viewport_rows: u16,
    has_committed_frame: bool,
    terminal_dimensions_invalid: bool,
    terminal_reset_pending: bool,
    resize_history_row_delta: Option<i32>,
    pending_resize_observation: Option<ResizeObservation>,
    render_requests: RenderRequestState,
    footer_viewport: FooterViewport,
    estimated_reflow_row: Option<u32>,
    invalidations: FrameInvalidationSet,
    recorded_resizes: Vec<(u16, u16)>,
}

impl Default for TestShell<'_> {
    fn default() -> Self {
        Self {
            layout: launch_test_layout(),
            layout_apply_order: None,
            owned_top_row: 1,
            cursor_row: 1,
            cursor_col: 1,
            viewport_top_row: 1,
            pending_scroll_compact: false,
            viewport_clear_pending: false,
            min_visible_viewport_rows: 0,
            has_committed_frame: false,
            terminal_dimensions_invalid: false,
            terminal_reset_pending: false,
            resize_history_row_delta: None,
            pending_resize_observation: None,
            render_requests: RenderRequestState::default(),
            footer_viewport: FooterViewport::default(),
            estimated_reflow_row: None,
            invalidations: FrameInvalidationSet::empty(),
            recorded_resizes: Vec::new(),
        }
    }
}

impl ResizeShell for TestShell<'_> {
    fn layout(&self) -> Layout {
        self.layout
    }

    fn set_layout(&mut self, layout: Layout) {
        if let Some(order) = self.layout_apply_order {
            order.set(if order.get() == 1 { 2 } else { u8::MAX });
        }
        self.layout = layout;
    }

    fn owned_top_row(&self) -> u16 {
        self.owned_top_row
    }

    fn set_owned_top_row(&mut self, row: u16) {
        self.owned_top_row = row;
    }

    fn viewport_top_row(&self) -> u16 {
        self.viewport_top_row
    }

    fn set_viewport_top_row(&mut self, row: u16) {
        self.viewport_top_row = row;
    }

    fn cursor_row(&self) -> u16 {
        self.cursor_row
    }

    fn set_cursor_row(&mut self, row: u16) {
        self.cursor_row = row;
    }

    fn cursor_col(&self) -> u16 {
        self.cursor_col
    }

    fn set_cursor_col(&mut self, col: u16) {
        self.cursor_col = col;
    }

    fn pending_scroll_compact(&self) -> bool {
        self.pending_scroll_compact
    }

    fn set_pending_scroll_compact(&mut self, pending: bool) {
        self.pending_scroll_compact = pending;
    }

    fn invalidate_transcript_anchor(&mut self, _reason: &'static str) {}

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.invalidations.append_or_collapse(range);
        Ok(())
    }

    fn has_committed_frame(&self) -> bool {
        self.has_committed_frame
    }

    fn terminal_dimensions_invalid(&self) -> bool {
        self.terminal_dimensions_invalid
    }

    fn set_terminal_dimensions_invalid(&mut self, invalid: bool) {
        self.terminal_dimensions_invalid = invalid;
    }

    fn terminal_reset_pending(&self) -> bool {
        self.terminal_reset_pending
    }

    fn set_terminal_reset_pending(&mut self, pending: bool) {
        self.terminal_reset_pending = pending;
    }

    fn resize_history_row_delta(&self) -> Option<i32> {
        self.resize_history_row_delta
    }

    fn set_resize_history_row_delta(&mut self, delta: Option<i32>) {
        self.resize_history_row_delta = delta;
    }

    fn pending_resize_observation(&self) -> Option<ResizeObservation> {
        self.pending_resize_observation
    }

    fn set_pending_resize_observation(&mut self, observation: Option<ResizeObservation>) {
        self.pending_resize_observation = observation;
    }

    fn pending_resize_observation_mut(&mut self) -> Option<&mut ResizeObservation> {
        self.pending_resize_observation.as_mut()
    }

    fn render_requests(&self) -> &RenderRequestState {
        &self.render_requests
    }

    fn render_requests_mut(&mut self) -> &mut RenderRequestState {
        &mut self.render_requests
    }

    fn footer_viewport(&mut self) -> &mut FooterViewport {
        &mut self.footer_viewport
    }

    fn viewport_clear_pending(&self) -> bool {
        self.viewport_clear_pending
    }

    fn set_viewport_clear_pending(&mut self, pending: bool) {
        self.viewport_clear_pending = pending;
    }

    fn min_visible_viewport_rows(&self) -> u16 {
        self.min_visible_viewport_rows
    }

    fn estimated_reflowed_cursor_row(&self, _target_cols: u16) -> Option<u32> {
        self.estimated_reflow_row
    }

    fn record_resize(&mut self, cols: u16, rows: u16) {
        self.recorded_resizes.push((cols, rows));
    }

    fn request_terminal_reset_after_resize(
        &mut self,
        history_row_delta: Option<i32>,
    ) -> Result<(), ResizeRuntimeError> {
        self.terminal_reset_pending = true;
        self.resize_history_row_delta = history_row_delta;
        Ok(())
    }
}

struct LiveResizeTerminal {
    layout: Layout,
}

impl ResizeTerminal for LiveResizeTerminal {
    fn query_layout(&self, _footer_rows: u16) -> Result<Layout, LayoutError> {
        Ok(self.layout)
    }

    fn request_resize_cursor_position(&self, _protocol: Protocol) -> Result<(), LayoutError> {
        Err(LayoutError::UnableToReadTerminalSize)
    }
}

struct InvalidLayoutTerminal;

impl ResizeTerminal for InvalidLayoutTerminal {
    fn query_layout(&self, _footer_rows: u16) -> Result<Layout, LayoutError> {
        Err(LayoutError::UnableToReadTerminalSize)
    }

    fn request_resize_cursor_position(&self, _protocol: Protocol) -> Result<(), LayoutError> {
        Err(LayoutError::UnableToReadTerminalSize)
    }
}

struct ProbeOrderingTerminal<'a> {
    layout: Layout,
    layout_cols_before_request: u16,
    resize_order: &'a Cell<u8>,
    requested: &'a Cell<bool>,
    layout_cols_at_request: &'a Cell<u16>,
}

impl ResizeTerminal for ProbeOrderingTerminal<'_> {
    fn query_layout(&self, _footer_rows: u16) -> Result<Layout, LayoutError> {
        Ok(self.layout)
    }

    fn request_resize_cursor_position(&self, _protocol: Protocol) -> Result<(), LayoutError> {
        self.resize_order
            .set(if self.resize_order.get() == 0 { 1 } else { u8::MAX });
        self.requested.set(true);
        self.layout_cols_at_request.set(self.layout_cols_before_request);
        Ok(())
    }
}

fn launch_test_layout() -> Layout {
    Layout::from_size(24, 120, 4).expect("test layout fits")
}

fn tracer() -> Tracer {
    Tracer::disabled()
}

fn environment() -> MapEnvironment {
    MapEnvironment::new()
}

#[test]
fn resize_pending_wins_before_an_affirmative_claim() {
    let interlock = ResizeApprovalInterlock::default();
    interlock.note_resize_signal();
    assert!(!interlock.claim_affirmative());
    assert!(interlock.resize_pending());
    assert!(interlock.take_resize_pending());
    assert!(!interlock.resize_pending());
}

#[test]
fn affirmative_claim_preserves_a_later_resize_through_release() {
    let interlock = ResizeApprovalInterlock::default();
    assert!(interlock.claim_affirmative());
    assert!(interlock.affirmative_claimed());
    interlock.note_resize_signal();
    interlock.release_affirmative();
    assert!(!interlock.affirmative_claimed());
    assert!(interlock.resize_pending());
    assert!(interlock.take_resize_pending());
}

#[test]
fn changed_live_resize_requests_cursor_position_before_applying_geometry() {
    let next_layout = Layout::from_size(40, 100, 4).expect("next layout fits");
    let resize_order = Cell::new(0);
    let mut shell = TestShell {
        layout: launch_test_layout(),
        layout_apply_order: Some(&resize_order),
        owned_top_row: 1,
        has_committed_frame: true,
        estimated_reflow_row: Some(16),
        ..TestShell::default()
    };
    let requested = Cell::new(false);
    let layout_cols_at_request = Cell::new(0);
    let terminal = ProbeOrderingTerminal {
        layout: next_layout,
        layout_cols_before_request: shell.layout.cols(),
        resize_order: &resize_order,
        requested: &requested,
        layout_cols_at_request: &layout_cols_at_request,
    };
    let mut metrics = Metrics::default();
    let mut probe = Parser::default();
    let resize_interlock = ResizeApprovalInterlock::default();
    resize_interlock.note_resize_signal();

    collect_resize_facts(
        &terminal,
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 80,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 0,
            tracer: &tracer(),
        },
    )
    .expect("collect resize facts");

    assert!(requested.get());
    assert_eq!(layout_cols_at_request.get(), 120);
    assert_eq!(resize_order.get(), 2);
    assert_eq!(shell.layout, next_layout);
    assert!(probe.intercepts_input());
    assert!(blocks_frame_commit(&shell));
}

#[test]
fn signal_fact_pass_applies_changed_geometry_before_the_settle_deadline() {
    let next_layout = Layout::from_size(40, 120, 4).expect("next layout fits");
    let mut shell = TestShell {
        layout: launch_test_layout(),
        owned_top_row: 2,
        has_committed_frame: true,
        ..TestShell::default()
    };
    let mut metrics = Metrics::default();
    let mut probe = Parser::default();
    let resize_interlock = ResizeApprovalInterlock::default();
    resize_interlock.note_resize_signal();

    collect_resize_facts(
        &LiveResizeTerminal { layout: next_layout },
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 80,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 0,
            tracer: &tracer(),
        },
    )
    .expect("collect resize facts");

    assert_eq!(shell.layout, next_layout);
    assert!(!shell.render_requests.resize_dirty);
    assert!(shell.render_requests.pending_settled_width_reflow);
    assert!(shell.render_requests.has_reason(Reason::Resize));
}

#[test]
fn committed_light_phase_blocks_intervening_frames_until_reset_is_queued() {
    let mut shell = TestShell::default();
    shell.render_requests.complete_resize_geometry(true);
    shell.pending_resize_observation = Some(ResizeObservation {
        layout: launch_test_layout(),
        apply_after_ms: 100,
        expected_row: Some(13),
        result: ResizeObservationResult::Measured(3),
        phase: ResizeObservationPhase::Live,
    });

    assert_eq!(pending_frame_commit(&shell, true), FrameCommit::Light);
    assert!(!blocks_frame_commit(&shell));

    acknowledge_frame_commit(&mut shell, FrameCommit::Light, &tracer());

    assert_eq!(
        shell.pending_resize_observation.unwrap().phase,
        ResizeObservationPhase::SettlePending
    );
    assert!(blocks_frame_commit(&shell));

    shell.pending_resize_observation.as_mut().unwrap().phase = ResizeObservationPhase::ResetQueued;
    shell.terminal_reset_pending = true;
    assert!(!blocks_frame_commit(&shell));
}

#[test]
fn pre_paint_cursor_delta_survives_live_apply_until_reset_commit() {
    let next_layout = Layout::from_size(40, 100, 4).expect("next layout fits");
    let resize_order = Cell::new(0);
    let mut shell = TestShell {
        layout: launch_test_layout(),
        layout_apply_order: Some(&resize_order),
        owned_top_row: 1,
        has_committed_frame: true,
        estimated_reflow_row: Some(16),
        ..TestShell::default()
    };
    let requested = Cell::new(false);
    let layout_cols_at_request = Cell::new(0);
    let mut metrics = Metrics::default();
    let mut probe = Parser::default();
    let resize_interlock = ResizeApprovalInterlock::default();
    resize_interlock.note_resize_signal();

    collect_resize_facts(
        &ProbeOrderingTerminal {
            layout: next_layout,
            layout_cols_before_request: shell.layout.cols(),
            resize_order: &resize_order,
            requested: &requested,
            layout_cols_at_request: &layout_cols_at_request,
        },
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 0,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 0,
            tracer: &tracer(),
        },
    )
    .expect("first collect");

    let expected_row = shell.pending_resize_observation.unwrap().expected_row.unwrap();
    assert!(expected_row > 3);
    let actual_row = u16::try_from(expected_row - 3).expect("actual row fits");
    probe.cancel();
    complete_resize_cursor_probe(
        &mut shell,
        CursorPosition::new(actual_row, 1).expect("valid cursor"),
        &tracer(),
    );
    assert!(!blocks_frame_commit(&shell));
    assert_eq!(
        shell.pending_resize_observation.unwrap().result,
        ResizeObservationResult::Measured(3)
    );
    assert_eq!(shell.resize_history_row_delta, Some(3));

    collect_resize_facts(
        &ProbeOrderingTerminal {
            layout: next_layout,
            layout_cols_before_request: shell.layout.cols(),
            resize_order: &resize_order,
            requested: &requested,
            layout_cols_at_request: &layout_cols_at_request,
        },
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 0,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 1,
            tracer: &tracer(),
        },
    )
    .expect("second collect");

    assert!(shell.terminal_reset_pending);
    assert_eq!(
        shell.pending_resize_observation.unwrap().phase,
        ResizeObservationPhase::ResetQueued
    );
    assert_eq!(shell.resize_history_row_delta, Some(3));
    assert!(shell.render_requests.pending_settled_width_reflow);
    assert_eq!(pending_frame_commit(&shell, true), FrameCommit::Reset);
    acknowledge_frame_commit(&mut shell, FrameCommit::Reset, &tracer());
    assert!(shell.pending_resize_observation.is_none());
    assert!(shell.resize_history_row_delta.is_none());
    assert!(!shell.render_requests.resize_lifecycle_pending());
}

#[test]
fn new_signal_rebases_a_queued_reset_without_committing_an_intermediate_light_frame() {
    let old_layout = launch_test_layout();
    let next_layout = Layout::from_size(40, 100, 4).expect("next layout fits");
    let resize_order = Cell::new(0);
    let mut shell = TestShell {
        layout: old_layout,
        layout_apply_order: Some(&resize_order),
        owned_top_row: 1,
        has_committed_frame: true,
        terminal_reset_pending: true,
        resize_history_row_delta: Some(7),
        estimated_reflow_row: Some(16),
        ..TestShell::default()
    };
    shell.render_requests.complete_resize_geometry(true);
    shell.render_requests.resize_apply_after_ms = 1;
    shell.pending_resize_observation = Some(ResizeObservation {
        layout: old_layout,
        apply_after_ms: 1,
        expected_row: Some(20),
        result: ResizeObservationResult::Measured(7),
        phase: ResizeObservationPhase::ResetQueued,
    });
    let requested = Cell::new(false);
    let layout_cols_at_request = Cell::new(0);
    let mut metrics = Metrics::default();
    let mut probe = Parser::default();
    let resize_interlock = ResizeApprovalInterlock::default();
    resize_interlock.note_resize_signal();

    collect_resize_facts(
        &ProbeOrderingTerminal {
            layout: next_layout,
            layout_cols_before_request: shell.layout.cols(),
            resize_order: &resize_order,
            requested: &requested,
            layout_cols_at_request: &layout_cols_at_request,
        },
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 0,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 0,
            tracer: &tracer(),
        },
    )
    .expect("first collect");

    assert!(requested.get());
    assert_eq!(shell.layout, old_layout);
    assert_eq!(shell.resize_history_row_delta, Some(7));
    assert_eq!(metrics.debounced_resizes(), 0);
    assert_eq!(resize_order.get(), 1);
    assert!(shell.render_requests.blocks_frame_commit());
    assert_eq!(shell.pending_resize_observation.unwrap().layout, next_layout);
    assert_eq!(
        shell.pending_resize_observation.unwrap().phase,
        ResizeObservationPhase::ResetQueued
    );

    let expected_row = shell.pending_resize_observation.unwrap().expected_row.unwrap();
    assert!(expected_row > 3);
    probe.cancel();
    complete_resize_cursor_probe(
        &mut shell,
        CursorPosition::new(u16::try_from(expected_row - 3).unwrap(), 1).unwrap(),
        &tracer(),
    );
    collect_resize_facts(
        &ProbeOrderingTerminal {
            layout: next_layout,
            layout_cols_before_request: shell.layout.cols(),
            resize_order: &resize_order,
            requested: &requested,
            layout_cols_at_request: &layout_cols_at_request,
        },
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 0,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 1,
            tracer: &tracer(),
        },
    )
    .expect("second collect");

    assert_eq!(shell.layout, next_layout);
    assert_eq!(shell.resize_history_row_delta, Some(3));
    assert_eq!(metrics.debounced_resizes(), 1);
    assert_eq!(resize_order.get(), 2);
    assert!(shell.terminal_reset_pending);
    assert!(!shell.render_requests.blocks_frame_commit());
    assert!(shell.render_requests.pending_settled_width_reflow);
}

#[test]
fn matching_resize_cursor_probe_retains_pre_paint_delta_after_live_apply() {
    let next_layout = Layout::from_size(20, 80, 4).expect("next layout fits");
    let mut shell = TestShell {
        layout: next_layout,
        ..TestShell::default()
    };
    shell.render_requests.resize_apply_after_ms = 100;
    shell.render_requests.complete_resize_geometry(true);
    shell.pending_resize_observation = Some(ResizeObservation {
        layout: next_layout,
        apply_after_ms: 100,
        expected_row: Some(13),
        result: ResizeObservationResult::Awaiting,
        phase: ResizeObservationPhase::Live,
    });

    complete_resize_cursor_probe(&mut shell, CursorPosition::new(10, 1).unwrap(), &tracer());

    assert_eq!(shell.layout, next_layout);
    assert!(!shell.render_requests.blocks_frame_commit());
    assert_eq!(
        shell.pending_resize_observation.unwrap().result,
        ResizeObservationResult::Measured(3)
    );
    assert_eq!(shell.resize_history_row_delta, Some(3));
    assert!(shell.render_requests.pending_settled_width_reflow);
}

#[test]
fn paste_pauses_an_active_resize_cursor_probe_with_its_layout_pending() {
    let next_layout = Layout::from_size(20, 80, 4).expect("next layout fits");
    let mut shell = TestShell {
        layout: launch_test_layout(),
        ..TestShell::default()
    };
    shell.render_requests.observe_resize_signal(100, 0);
    shell.pending_resize_observation = Some(ResizeObservation {
        layout: next_layout,
        apply_after_ms: 100,
        expected_row: Some(13),
        result: ResizeObservationResult::Awaiting,
        phase: ResizeObservationPhase::Live,
    });

    let mut probe = Parser::default();
    probe
        .begin(Protocol::AnsiTagged, Duration::from_millis(200))
        .expect("probe begins");
    suspend_resize_cursor_probe_for_paste(&mut probe, &tracer());

    assert_eq!(shell.layout.cols(), 120);
    assert!(shell.render_requests.blocks_frame_commit());
    assert_eq!(shell.pending_resize_observation.unwrap().layout, next_layout);
    assert!(probe.intercepts_input());
}

#[test]
fn stale_resize_cursor_probe_does_not_apply_an_obsolete_layout() {
    let original_layout = launch_test_layout();
    let mut shell = TestShell {
        layout: original_layout,
        ..TestShell::default()
    };
    shell.render_requests.observe_resize_signal(100, 0);
    shell.pending_resize_observation = Some(ResizeObservation {
        layout: Layout::from_size(20, 80, 4).expect("stale layout fits"),
        apply_after_ms: 100,
        expected_row: Some(13),
        result: ResizeObservationResult::Awaiting,
        phase: ResizeObservationPhase::Live,
    });
    shell.render_requests.observe_resize_signal(150, 0);

    complete_resize_cursor_probe(&mut shell, CursorPosition::new(10, 1).unwrap(), &tracer());

    assert_eq!(shell.layout, original_layout);
    assert!(shell.render_requests.blocks_frame_commit());
    assert_eq!(
        shell.pending_resize_observation.unwrap().result,
        ResizeObservationResult::Unavailable
    );
}

#[test]
fn measured_cursor_displacement_reports_rows_entering_and_leaving_history() {
    assert_eq!(measured_cursor_row_delta(28, 20), 8);
    assert_eq!(measured_cursor_row_delta(20, 28), -8);
}

#[test]
fn request_owner_triggers_deferred_resize_after_debounce() {
    let mut shell = TestShell::default();
    shell.render_requests.observe_resize_signal(100, 80);

    assert!(shell.render_requests.blocks_frame_commit());
    assert!(!shell.render_requests.should_apply_deferred_resize(179));
    assert!(shell.render_requests.should_apply_deferred_resize(180));
    shell.render_requests.complete_resize_geometry(false);
    assert!(!shell.render_requests.blocks_frame_commit());
}

#[test]
fn signal_resize_mode_stays_light_during_live_resize() {
    let old_layout = launch_test_layout();
    let new_layout = Layout::from_size(24, 100, 4).expect("new layout fits");
    assert_eq!(
        resize_mode_for_signal_pass(old_layout, new_layout, false, false),
        Some(RedrawMode::ResizeLight)
    );
}

#[test]
fn signal_resize_mode_replays_on_settled_width_repair() {
    let layout = launch_test_layout();
    assert_eq!(
        resize_mode_for_signal_pass(layout, layout, true, true),
        Some(RedrawMode::ReplayViewport)
    );
}

#[test]
fn invalid_resize_query_after_committed_frame_records_state_without_painting() {
    let mut shell = TestShell {
        layout: launch_test_layout(),
        owned_top_row: 5,
        has_committed_frame: true,
        ..TestShell::default()
    };
    shell.footer_viewport.has_frame = true;
    let mut metrics = Metrics::default();
    let mut probe = Parser::default();
    let resize_interlock = ResizeApprovalInterlock::default();
    resize_interlock.note_resize_signal();

    collect_resize_facts(
        &InvalidLayoutTerminal,
        &mut shell,
        &mut metrics,
        &mut probe,
        ResizeFactsInput {
            resize_interlock: &resize_interlock,
            footer_rows: 4,
            debounce_ms: 80,
            cursor_probe_allowed: true,
            environment: &environment(),
            now_ms: 0,
            tracer: &tracer(),
        },
    )
    .expect("collect resize facts");

    assert!(shell.terminal_dimensions_invalid);
    assert!(shell.footer_viewport.externally_invalidated);
    assert!(shell.render_requests.has_reason(Reason::Resize));
}

#[test]
fn terminal_too_small_after_committed_frame_records_resize_invalidation_and_recovers_same_layout() {
    let mut shell = TestShell {
        layout: launch_test_layout(),
        owned_top_row: 5,
        has_committed_frame: true,
        ..TestShell::default()
    };
    shell.footer_viewport.has_frame = true;

    handle_invalid_resize(&mut shell, LayoutError::TerminalTooSmallError, &tracer()).expect("invalid resize handled");

    assert!(shell.terminal_dimensions_invalid);
    assert!(shell.has_committed_frame);
    assert!(shell.footer_viewport.externally_invalidated);
    let pending = shell.invalidations;
    assert_eq!(pending.ranges().len(), 1);
    assert_eq!(pending.ranges()[0].reason, FrameInvalidationReason::Resize);
    assert_eq!(pending.ranges()[0].top, 5);
    assert_eq!(pending.ranges()[0].bottom, 24);

    let recovered_layout = launch_test_layout();
    let mut metrics = Metrics::default();
    apply_resize_with_layout(&mut shell, &mut metrics, recovered_layout, true, &tracer()).expect("recover layout");

    assert!(!shell.terminal_dimensions_invalid);
    assert!(shell.has_committed_frame);
    assert_eq!(shell.layout.cols(), 120);
    assert!(shell.render_requests.has_reason(Reason::Footer));
    assert!(!shell.terminal_reset_pending);
}

#[test]
fn invalid_resize_before_committed_frame_preserves_startup_error_path() {
    let mut shell = TestShell {
        layout: launch_test_layout(),
        owned_top_row: 5,
        ..TestShell::default()
    };

    let error = handle_invalid_resize(&mut shell, LayoutError::UnableToReadTerminalSize, &tracer())
        .expect_err("startup error preserved");
    assert!(matches!(
        error,
        ResizeRuntimeError::Layout(LayoutError::UnableToReadTerminalSize)
    ));
    assert!(!shell.terminal_dimensions_invalid);
    assert!(shell.invalidations.is_empty());
}
