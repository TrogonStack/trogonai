use trogonai_harness_interaction::input_approval_runtime::request_active_surface_frame;
use trogonai_harness_output::{EntryId, Tone};
use trogonai_harness_render::interaction_state::ApprovalScreenCommit;
use trogonai_harness_render::paint_plan::{CellOwner, FrameInvalidationRange, FrameInvalidationReason};
use trogonai_harness_render::terminal_diff::FrameSinkWriteResult;

use trogonai_harness_types::{Layout, Metrics, ToolActivityKind};

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    Committed,
    Error,
    InputPending,
    PartialWrite,
    ShadowFeedFailed,
}

struct RecordingRenderer {
    fault: Fault,
    attempts: usize,
    injected_reason: Option<Reason>,
    inject_animation_reset: bool,
    animation_visible: bool,
    committed: usize,
    notification_flushes: usize,
    last_snapshot: Option<AttemptSnapshot>,
}

impl Default for RecordingRenderer {
    fn default() -> Self {
        Self {
            fault: Fault::Committed,
            attempts: 0,
            injected_reason: None,
            inject_animation_reset: false,
            animation_visible: false,
            committed: 0,
            notification_flushes: 0,
            last_snapshot: None,
        }
    }
}

impl FrameRenderer for RecordingRenderer {
    type Error = &'static str;

    fn render_frame(
        &mut self,
        snapshot: AttemptSnapshot,
        requests: &mut RenderRequestState,
    ) -> Result<FrameRenderOutcome, Self::Error> {
        self.attempts += 1;
        self.last_snapshot = Some(snapshot);
        if let Some(reason) = self.injected_reason {
            requests.request(reason);
        }
        if self.inject_animation_reset {
            requests.request_animation_reset();
        }
        match self.fault {
            Fault::Committed => Ok(FrameRenderOutcome::Attempted(FrameAttemptResult {
                shadow_state: ShadowCommitState::Committed,
                animation_visible: self.animation_visible,
                yolo_warning_visible: false,
            })),
            Fault::Error => Err("preparation failed"),
            Fault::InputPending => Ok(FrameRenderOutcome::InputPending),
            Fault::PartialWrite => Ok(FrameRenderOutcome::Attempted(FrameAttemptResult {
                shadow_state: ShadowCommitState::TerminalPartialWrite,
                animation_visible: self.animation_visible,
                yolo_warning_visible: false,
            })),
            Fault::ShadowFeedFailed => Ok(FrameRenderOutcome::Attempted(FrameAttemptResult {
                shadow_state: ShadowCommitState::ShadowFeedFailed,
                animation_visible: self.animation_visible,
                yolo_warning_visible: false,
            })),
        }
    }

    fn frame_committed(&mut self, _: AttemptSnapshot, _: FrameAttemptResult) {
        self.committed += 1;
    }

    fn flush_notifications(&mut self) {
        self.notification_flushes += 1;
    }
}

const GEOMETRY: FrameGeometry = FrameGeometry {
    dimensions_valid: true,
    rows: 24,
    cols: 80,
};

#[test]
fn absent_invalid_and_resize_blocked_work_is_preserved_without_rendering() {
    let mut requests = RenderRequestState::default();
    let mut renderer = RecordingRenderer::default();

    assert_eq!(
        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(GEOMETRY, 1_000, &mut renderer)
            .unwrap(),
        FrameFlush::Skipped
    );
    requests.request(Reason::Footer);
    let invalid = FrameGeometry {
        dimensions_valid: false,
        ..GEOMETRY
    };
    assert_eq!(
        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(invalid, 1_000, &mut renderer)
            .unwrap(),
        FrameFlush::Skipped
    );
    requests.observe_resize_signal(100, 80);
    assert_eq!(
        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(GEOMETRY, 1_000, &mut renderer)
            .unwrap(),
        FrameFlush::Skipped
    );

    assert_eq!(renderer.attempts, 0);
    assert!(requests.has_reason(Reason::Footer));
}

#[test]
fn one_flush_commits_one_coalesced_snapshot_and_later_work_survives() {
    let mut requests = RenderRequestState::default();
    requests.request(Reason::FirstFrame);
    requests.request(Reason::Footer);
    requests.request(Reason::Modal);
    let mut renderer = RecordingRenderer {
        injected_reason: Some(Reason::Transcript),
        ..RecordingRenderer::default()
    };

    assert_eq!(
        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(GEOMETRY, 1_000, &mut renderer)
            .unwrap(),
        FrameFlush::Committed
    );

    assert_eq!(renderer.attempts, 1);
    assert_eq!(renderer.last_snapshot.unwrap().reasons.count(), 3);
    assert_eq!(renderer.committed, 1);
    assert!(requests.has_reason(Reason::Transcript));
    assert!(!requests.has_reason(Reason::Footer));
}

#[test]
fn errors_input_interruptions_and_terminal_failures_restore_captured_work() {
    for fault in [
        Fault::Error,
        Fault::InputPending,
        Fault::PartialWrite,
        Fault::ShadowFeedFailed,
    ] {
        let mut requests = RenderRequestState::default();
        requests.request(Reason::Footer);
        requests.request_invalidation(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 3,
            bottom: 4,
        });
        let mut renderer = RecordingRenderer {
            fault,
            injected_reason: Some(Reason::Modal),
            ..RecordingRenderer::default()
        };

        let result = AppRenderRuntime::new(&mut requests).flush_requested_frame(GEOMETRY, 1_000, &mut renderer);
        if fault == Fault::Error {
            assert!(matches!(result, Err(FrameFlushError::Render(_))));
        } else {
            assert!(result.is_ok());
        }
        assert!(requests.has_reason(Reason::Footer));
        assert!(requests.has_reason(Reason::Modal));
        assert!(requests.has_reason(Reason::ExternalDamage));
        assert_eq!(requests.pending_invalidations().len, 1);
    }
}

#[test]
fn notifications_flush_only_after_their_snapshot_commits() {
    for fault in [Fault::PartialWrite, Fault::ShadowFeedFailed] {
        let mut requests = RenderRequestState::default();
        requests.request(Reason::Notification);
        let mut renderer = RecordingRenderer {
            fault,
            ..RecordingRenderer::default()
        };

        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(GEOMETRY, 1_000, &mut renderer)
            .unwrap();
        assert_eq!(renderer.notification_flushes, 0);
        assert!(requests.has_reason(Reason::Notification));

        renderer.fault = Fault::Committed;
        AppRenderRuntime::new(&mut requests)
            .flush_requested_frame(GEOMETRY, 1_050, &mut renderer)
            .unwrap();
        assert_eq!(renderer.notification_flushes, 1);
        assert!(!requests.has_reason(Reason::Notification));
    }
}

#[test]
fn failed_animation_attempt_retries_the_captured_candidate_before_newer_work() {
    let mut requests = RenderRequestState::default();
    requests.animation_visible = true;
    requests.animation_next_deadline_ms = 100;
    assert!(requests.request_animation_due(100));
    let mut renderer = RecordingRenderer {
        fault: Fault::PartialWrite,
        inject_animation_reset: true,
        animation_visible: true,
        ..RecordingRenderer::default()
    };

    AppRenderRuntime::new(&mut requests)
        .flush_requested_frame(GEOMETRY, 100, &mut renderer)
        .unwrap();
    let failed = renderer.last_snapshot.unwrap().animation_candidate.unwrap();
    assert_eq!(requests.visible_animation_phase(), -8);

    renderer.fault = Fault::Committed;
    renderer.inject_animation_reset = false;
    AppRenderRuntime::new(&mut requests)
        .flush_requested_frame(GEOMETRY, 150, &mut renderer)
        .unwrap();
    let retry = renderer.last_snapshot.unwrap().animation_candidate.unwrap();
    assert_eq!(retry, failed);
    assert!(requests.has_reason(Reason::Animation));

    AppRenderRuntime::new(&mut requests)
        .flush_requested_frame(GEOMETRY, 200, &mut renderer)
        .unwrap();
    let newer = renderer.last_snapshot.unwrap().animation_candidate.unwrap();
    assert!(newer.generation > retry.generation);
    assert!(!requests.has_pending());
}

#[test]
fn approval_requests_use_the_active_modal_queue() {
    let mut requests = RenderRequestState::default();
    let mut runtime = AppRenderRuntime::new(&mut requests);

    request_active_surface_frame(&mut runtime.approval_requests());
    runtime.request_active_surface_frame(Reason::Footer);

    assert!(requests.has_reason(Reason::Modal));
    assert!(requests.has_reason(Reason::Footer));
}

#[test]
fn assistant_tail_writability_changes_only_when_the_producer_fact_changes() {
    let mut runtime = TranscriptRuntime::default();

    assert!(!set_transcript_assistant_tail_writable(&mut runtime, true));
    assert!(set_transcript_assistant_tail_writable(&mut runtime, false));
    assert!(!runtime.transcript_release.assistant_tail_writable);
    assert!(!set_transcript_assistant_tail_writable(&mut runtime, false));
}

#[test]
fn selected_child_names_are_terminal_safe_and_unicode_preserving() {
    assert_eq!(
        encode_selected_child_display_name("line\nred\u{1b}[31m🦎"),
        "line\\x0ared\\x1b[31m🦎"
    );
}

#[test]
fn minimal_mode_owns_composer_chrome_and_queued_rows_saturate() {
    assert_eq!(
        composer_input_appearance(PresentationMode::Minimal, InputAppearance::Tint),
        InputAppearance::Lines
    );
    assert_eq!(
        composer_input_appearance(PresentationMode::Legacy, InputAppearance::Tint),
        InputAppearance::Tint
    );
    assert_eq!(
        composer_prefix_style(PresentationMode::Minimal),
        ComposerPrefixStyle::Rail
    );

    let projection = build_queued_card_projection([
        QueuedPromptCard {
            bytes: "first".to_owned(),
            row_count: u16::MAX,
            editing: false,
        },
        QueuedPromptCard {
            bytes: String::new(),
            row_count: 2,
            editing: true,
        },
    ]);
    assert_eq!(projection.row_count, u16::MAX);
    assert!(projection.editor_active);
    assert_eq!(projection.cards.len(), 2);
}

#[test]
fn surface_frame_shell_routes_retry_invalidation_to_the_presentation_owner() {
    let mut grid = Grid::new(10, 4).expect("valid grid");
    let mut written = Vec::new();
    let mut sink = |_: &mut Metrics, bytes: &[u8]| {
        written.extend_from_slice(bytes);
        FrameSinkWriteResult::Complete
    };
    let mut owner = TranscriptRuntime::default();
    let committed = CommittedLayoutSnapshot {
        layout_id: 42,
        ..CommittedLayoutSnapshot::default()
    };
    let mut shell = SurfaceFrameShell::new(Some(&mut grid), &mut sink, &mut owner, committed, true);

    assert!(shell.frame_parts().is_some());
    assert_eq!(shell.committed_frame_layout().layout_id, 42);
    assert!(shell.history_reset_uses_ris());
    shell
        .record_frame_invalidation(FrameInvalidationRange {
            reason: FrameInvalidationReason::PartialWrite,
            top: 1,
            bottom: 4,
        })
        .expect("invalidation capacity");
    assert_eq!(owner.render_requests.pending_invalidations().len, 1);
}

#[test]
fn approval_clear_and_reason_names_match_frame_identity() {
    let commit = ApprovalScreenCommit {
        request_id: 7,
        rows: 24,
        cols: 80,
        file_identity_visible: false,
        all_decision_controls_visible: false,
        changed_or_notice_visible: false,
        document_scrollable: false,
    };
    assert!(!approval_screen_needs_clear(true, 7, 24, 80, Some(commit)));
    assert!(approval_screen_needs_clear(true, 8, 24, 80, Some(commit)));

    let mut reasons = ReasonSet::empty();
    assert_eq!(render_reason_names(reasons), "none");
    reasons.insert(Reason::Transcript);
    reasons.insert(Reason::Modal);
    assert_eq!(render_reason_names(reasons), "Transcript,Modal");
}

#[test]
fn footer_and_activity_helpers_preserve_solver_inputs() {
    let rows = FooterRows {
        top: 20,
        top_divider: 20,
        banner: 20,
        banner_active: true,
        banner_rows: 2,
        input_base: 22,
        picker_divider: 23,
        picker_start: 24,
        bottom_divider: 26,
        hint: 27,
        total_rows: 8,
        composer_top_chrome_rows: 1,
    };
    let measurement = footer_measurement_from_rows(rows);
    assert_eq!(measurement.natural_rows, 8);
    assert_eq!(measurement.picker_rows, 2);
    assert_eq!(measurement.banner_rows, 2);

    assert_eq!(
        activity_state_from_placement(ActivityPlacement::TransientRow {
            row: 7,
            row_count: 2,
            gap_above_rows: 1,
            footer_clearance_rows: 1,
            tool_row: Some(5),
        }),
        ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            activity_rows: 2,
            footer_gap_after_activity: 1,
            tool_before_activity: true,
        })
    );

    let shell = TranscriptRuntime {
        layout: Layout::from_size(24, 80, 4).expect("valid layout"),
        ..TranscriptRuntime::default()
    };
    let measured = SurfaceFooterMeasurement {
        activity_projection: ActivityProjection::ToolSlot {
            entry: EntryId::new(9),
            fallback_label: "Running".to_owned(),
            active: true,
            kind: ToolActivityKind::Read,
            thinking_label: Some("Thinking".to_owned()),
        },
        ..SurfaceFooterMeasurement::default()
    };
    assert!(matches!(
        frame_activity_state_from_measurement(&shell, &measured),
        ActivityState::Thinking(Thinking {
            tool_before_activity: true,
            footer_gap_after_activity: 1,
            ..
        })
    ));
    let inactive = SurfaceFooterMeasurement {
        activity_projection: ActivityProjection::TurnThinking {
            label: "Waiting".to_owned(),
            tone: Tone::Neutral,
        },
        ..SurfaceFooterMeasurement::default()
    };
    assert!(matches!(
        frame_activity_state_from_measurement(&shell, &inactive),
        ActivityState::Thinking(_)
    ));
}

#[test]
fn pending_card_helpers_preserve_geometry_and_wire_bytes() {
    assert_eq!(pending_card_leading_advance_rows(4, 1, 10), 0);
    assert_eq!(pending_card_leading_advance_rows(4, 5, 10), 2);
    assert_eq!(pending_card_leading_advance_rows(10, 5, 10), 0);

    assert_eq!(
        pending_card_terminal_wire_bytes("line one\nline two\n"),
        "line one\r\nline two"
    );
    assert_eq!(pending_card_terminal_wire_bytes("already\r\n"), "already");

    let area = FrameRect { top: 2, bottom: 8 };
    assert_eq!(
        transcript_area_before_pending_tail(area, 0),
        FrameRect { top: 2, bottom: 8 }
    );
    assert_eq!(
        transcript_area_before_pending_tail(area, 3),
        FrameRect { top: 2, bottom: 5 }
    );
    assert!(transcript_area_before_pending_tail(area, 10).is_empty());

    let card = PendingCardProjection {
        bytes: "hello\r\nworld".to_owned(),
        row_count: 2,
        paint_row_count: 2,
        leading_advance_rows: 0,
    };
    let preview = TranscriptFlowPreview {
        natural_visual_rows: 4,
        cursor_row: 5,
        cursor_col: 3,
        replaceable_row: 5,
        replaceable_active: true,
        tail_kind: Some(TranscriptBlockKind::AssistantTurn),
        trailing_boundary_blank_rows: 1,
        footer_boundary_gap_rows: 1,
        ..TranscriptFlowPreview::default()
    };
    let updated = preview_with_pending_card(preview, Some(&card));
    assert_eq!(updated.natural_visual_rows, 6);
    assert_eq!(updated.cursor_row, 7);
    assert_eq!(updated.cursor_col, 1);
    assert_eq!(updated.replaceable_row, 7);
    assert_eq!(updated.tail_kind, Some(TranscriptBlockKind::UserTurn));
    assert!(!updated.replaceable_active);
    assert_eq!(updated.trailing_boundary_blank_rows, 0);
    assert_eq!(updated.footer_boundary_gap_rows, 0);

    assert!(!pending_prompt_activity_visible(None));
    assert!(!pending_prompt_activity_visible(Some(PendingPhase::AwaitingAuth)));
    assert!(pending_prompt_activity_visible(Some(PendingPhase::AwaitingFrame)));
}

#[test]
fn prompt_turn_reservation_defers_to_footer_and_stream_state() {
    let measurement = SurfaceFooterMeasurement {
        input_visible: true,
        show_picker: false,
        picker_rows: 0,
        banner_active: false,
        footer_gap_active: false,
        ..SurfaceFooterMeasurement::default()
    };
    let preview = TranscriptFlowPreview {
        natural_visual_rows: 3,
        ..TranscriptFlowPreview::default()
    };
    let card = PendingCardProjection {
        bytes: String::new(),
        row_count: 2,
        paint_row_count: 1,
        leading_advance_rows: 0,
    };
    let reservation = prompt_turn_reservation(
        preview,
        Some(&card),
        Some(&measurement),
        ActivityState::None,
        false,
        false,
        false,
        false,
    );
    assert_eq!(reservation.transcript_rows, 4);
    assert!(matches!(reservation.activity, ActivityState::Thinking(_)));

    assert_eq!(
        prompt_turn_reservation(
            preview,
            Some(&card),
            Some(&measurement),
            ActivityState::None,
            true,
            false,
            false,
            false,
        ),
        PromptTurnReservation::default()
    );
}

#[test]
fn pending_card_paint_context_clamps_to_the_transcript_band() {
    let card = PendingCardProjection {
        bytes: "one\r\ntwo\r\nthree".to_owned(),
        row_count: 3,
        paint_row_count: 3,
        leading_advance_rows: 1,
    };
    let context = PendingCardPaintContext::new(
        &card,
        FrameBand {
            top: 4,
            bottom: 6,
            owner: CellOwner::Transcript,
        },
        Some(3),
        true,
    )
    .expect("paint context");
    assert_eq!(context.row, 4);
    assert_eq!(context.max_rows, 2);
}

#[test]
fn primary_terminal_reset_is_surface_scoped() {
    assert!(!should_reset_physical_terminal(true, true));
    assert!(should_reset_physical_terminal(false, true));
    assert!(!should_reset_physical_terminal(false, false));
}
