use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_render_input::McpMenuRows;
use crate::footer_viewport::Cursor;
use crate::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FramePlacementPolicy, PaintPlanOptions, PromptTurnReservation,
    SolveInput, TranscriptFlowPreview, solve,
};
use crate::paint_plan::{
    CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationReason, FrameInvalidationSet,
    PaintPlan,
};
use crate::viewport_selection::ViewportSelection;
use trogonai_harness_auth::{Choice, PickerStage, PickerView, SourceSet};
use trogonai_harness_contracts::{FileApprovalIntent, FileApprovalScope, MutationOperation};
use trogonai_harness_host::Tracer;
use trogonai_harness_output::tool_activity::Tone;
use trogonai_harness_permissions::{ApprovalPrompt, FileApprovalRequest, PermissionRequest};
use trogonai_harness_subagent::lifecycle::State as SubagentStatus;
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::{CredentialSource, Layout};

fn surface_test_runtime(rows: u16, cols: u16) -> TranscriptRuntime {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(rows, cols, rows - 4, rows - 3, rows - 2, rows - 1, rows),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 1;
    runtime.viewport.viewport_top_row = 1;
    runtime.store.cursor_row = 10;
    runtime.store.cursor_col = 1;
    runtime
}

fn retarget_test_paint_plan(footer: FooterRows) -> PaintPlan {
    let layout = Layout::from_geometry(30, 80, 3, 4, 5, 5, 6);
    PaintPlan {
        layout,
        viewport: ViewportSelection {
            top_row: 1,
            bottom_row: layout.content_bottom(),
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 0,
            last_visible_row: layout.content_bottom(),
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        footer,
        activity: ActivityPlacement::None,
        preserved_band: FrameBand::empty(CellOwner::PreservedShell),
        transcript_band: FrameBand {
            top: 1,
            bottom: layout.content_bottom(),
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: footer.top,
            bottom: footer.hint,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: None,
        footer_reservation_source: FooterReservationSource::None,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn measured_surface_test_plan(runtime: &TranscriptRuntime, measurement: &SurfaceFooterMeasurement) -> PaintPlan {
    let solved = solve(SolveInput {
        terminal: runtime.layout,
        owned_top: runtime.viewport.owned_top_row,
        footer: measurement.frame_layout_measurement(),
        transcript: TranscriptFlowPreview::default(),
        activity: ActivityState::None,
        prompt_turn: PromptTurnReservation::default(),
        body_mode: BodyMode::Transcript,
        prior: CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    });
    let footer_rows = measurement.frame_layout_rows(runtime.layout.rows(), solved.footer_area.top);
    solved.to_paint_plan(PaintPlanOptions {
        footer_rows,
        viewport: current_surface_footer_transcript_state(runtime).selection,
        activity: ActivityPlacement::None,
        invalidation: FrameInvalidationSet::empty(),
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: footer_rows.input_base,
            col: 1,
            visible: true,
        }),
        preserve_scrollback: true,
        reset_terminal: false,
    })
}

fn surface_has_invalidation(set: FrameInvalidationSet, reason: FrameInvalidationReason, top: u16, bottom: u16) -> bool {
    set.ranges()
        .iter()
        .any(|range| range.reason == reason && range.top == top && range.bottom == bottom)
}

fn surface_test_file_request() -> FileApprovalRequest {
    let preview = FileChangePreview::new(
        PreviewPath::new("src/profile.txt".to_owned(), 4, false).expect("preview path"),
        vec![
            PreviewRow::Deletion {
                old_line: Some(1),
                text: "old one".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(1),
                text: "new one".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(2),
                text: "old two".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "new two".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(3),
                text: "old three".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(3),
                text: "new three".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 3,
            deletions: 3,
            truncated: false,
        },
    )
    .expect("file preview");
    FileApprovalRequest::new(
        MutationOperation::Edit,
        FileApprovalIntent::Mutation,
        preview,
        FileApprovalScope::WorkspaceFiles,
    )
}

#[test]
fn surface_footer_measurement_preserves_route_recovery_status_tone() {
    let shell = TranscriptRuntime::default();
    let ctx = RenderContext {
        activity: ActivityProjection::TurnThinking {
            label: "⚠ blocked · content filter".into(),
            tone: Tone::Danger,
        },
        ..RenderContext::default()
    };
    let measurement =
        measure_surface_footer(&shell, None, &ctx, SurfaceFooterComposerInput::default()).expect("measure footer");
    assert!(measurement.active_label_present);
    match measurement.activity_projection {
        ActivityProjection::TurnThinking { label, tone } => {
            assert_eq!(tone, Tone::Danger);
            assert_eq!(label, "⚠ blocked · content filter");
        }
        ActivityProjection::None | ActivityProjection::ToolSlot { .. } => {
            panic!("unexpected activity projection");
        }
    }
}

#[test]
fn retarget_surface_footer_frame_moves_rows_with_the_footer_band() {
    let old_footer = FooterRows {
        top: 21,
        top_divider: 21,
        banner: 21,
        banner_active: false,
        banner_rows: 0,
        input_base: 22,
        picker_divider: 23,
        picker_start: 24,
        bottom_divider: 23,
        hint: 24,
        total_rows: 4,
        composer_top_chrome_rows: 1,
    };
    let mut frame = SurfaceFooterFrame {
        paint: retarget_test_paint_plan(old_footer),
        composed: ComposedFooterFrame {
            rows: vec![crate::footer_viewport::ComposedFooterRow {
                row: 22,
                text: vec![b'x'],
            }],
            cursor: Cursor { row: 22, col: 3 },
            ..ComposedFooterFrame::default()
        },
        activity_label: Vec::new(),
        tool_activity_label: Vec::new(),
        shimmer_pos: 0,
        thinking_blink: None,
        trace_paint_frame: false,
    };
    let mut plan = frame.paint;
    plan.footer.top = 19;
    plan.footer.input_base = 20;
    plan.footer.hint = 22;
    retarget_surface_footer_frame(&mut frame, plan);
    assert_eq!(frame.composed.rows[0].row, 20);
    assert_eq!(frame.composed.cursor.row, 20);
}

#[test]
fn mcp_menu_rows_own_the_footer_in_place_of_the_composer() {
    let rows = ["MCP 1  [Servers]".to_owned(), String::new(), "> docs  ready".to_owned()];
    let mut runtime = surface_test_runtime(30, 80);
    let ctx = RenderContext {
        mcp_menu: McpMenuRows { rows: &rows },
        ..RenderContext::default()
    };
    let measurement =
        measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default()).expect("measure mcp menu");
    assert_eq!(measurement.picker_rows, 3);
    assert!(!measurement.input_visible);

    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        SurfaceFooterReservation {
            precomputed: true,
            ..SurfaceFooterReservation::default()
        },
        FrameInvalidationSet::empty(),
    )
    .expect("prepare mcp menu");
    let composed = frame
        .composed
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();
    assert!(composed.contains("[Servers]"));
    assert!(composed.contains("> docs  ready"));
    assert!(composed.contains("esc close"));
}

fn panel_lines(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("fact {index}")).collect()
}

fn panel_footer_text(rows: u16, cols: u16, lines: &[String]) -> (u16, String) {
    let mut runtime = surface_test_runtime(rows, cols);
    let ctx = RenderContext {
        info_panel: crate::footer_info_panel::InfoPanelRows { lines, scroll: 0 },
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
        .expect("measure info panel");
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        SurfaceFooterReservation {
            precomputed: true,
            ..SurfaceFooterReservation::default()
        },
        FrameInvalidationSet::empty(),
    )
    .expect("prepare info panel");
    let composed = frame
        .composed
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();
    (measurement.picker_rows, composed)
}

#[test]
fn an_info_panel_owns_the_footer_and_closes_with_esc() {
    let lines = panel_lines(3);
    let (rows, composed) = panel_footer_text(30, 80, &lines);
    assert_eq!(rows, 3);
    assert!(composed.contains("fact 0") && composed.contains("fact 2"));
    assert!(composed.contains("esc close"));
    assert!(!composed.contains("more below"));
}

#[test]
fn a_long_info_panel_is_budgeted_so_the_transcript_stays_in_view() {
    let lines = panel_lines(40);
    let (rows, composed) = panel_footer_text(12, 60, &lines);
    assert_eq!(rows, inline_picker_row_budget_capped(12, 0, 0, 12));
    assert!(rows < 12 - 3);
    assert!(composed.contains("more below"));
    assert!(!composed.contains("fact 39"));

    let (tall_rows, _) = panel_footer_text(60, 80, &lines);
    assert_eq!(tall_rows, crate::footer_info_panel::MAX_PANEL_ROWS);
}

#[test]
fn command_approval_fit_includes_the_queued_prompt_banner() {
    let layout = Layout::from_geometry(11, 20, 7, 8, 9, 10, 11);
    let label = "shell.run 12345678901234567";

    assert!(command_approval_fits_inline(label, None, layout, 0));
    assert!(!command_approval_fits_inline(label, None, layout, 1));
}

#[test]
fn command_approval_surface_uses_the_complete_command_through_composition() {
    const COMMAND: &str = concat!(
        "printf 'SURFACE_COMMAND_START_",
        "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        "_SURFACE_COMMAND_END'"
    );
    let mut prompt = ApprovalPrompt::new();
    assert!(
        prompt.sync_request(
            &Tracer::disabled(),
            Some(
                PermissionRequest::new(1, "shell.run printf 'SURFACE_COMMAND_START...")
                    .expect("approval request")
                    .about_a_command(COMMAND),
            ),
        )
    );
    let mut runtime = surface_test_runtime(30, 80);
    let ctx = RenderContext::default();
    let measurement = measure_surface_footer(
        &runtime,
        prompt.projection(),
        &ctx,
        SurfaceFooterComposerInput::default(),
    )
    .expect("measure command approval");
    let expected_rows = crate::footer_approval_ui::inline_approval_panel_rows_for_command(
        prompt.request().expect("request").label(),
        Some(COMMAND),
        runtime.layout.cols(),
        runtime.layout.rows(),
    );
    let label_only_rows = crate::footer_approval_ui::inline_approval_panel_rows(
        prompt.request().expect("request").label(),
        runtime.layout.cols(),
        runtime.layout.rows(),
    );
    assert!(expected_rows > label_only_rows);
    assert_eq!(measurement.picker_rows, expected_rows);
    assert!(!measurement.input_visible);

    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        prompt.projection(),
        &ctx,
        SurfaceFooterComposerInput::default(),
        SurfaceFooterReservation {
            precomputed: true,
            ..SurfaceFooterReservation::default()
        },
        FrameInvalidationSet::empty(),
    )
    .expect("prepare command approval");
    let composed = frame
        .composed
        .rows
        .iter()
        .map(|row| String::from_utf8_lossy(&row.text))
        .collect::<String>();
    assert!(composed.contains("SURFACE_COMMAND_END"));
    assert!(!frame.composed.cursor_visible);
}

#[test]
fn commit_surface_footer_frame_can_install_without_measurement() {
    let footer = FooterRows {
        top: 20,
        top_divider: 20,
        banner: 20,
        banner_active: false,
        banner_rows: 0,
        input_base: 21,
        picker_divider: 22,
        picker_start: 23,
        bottom_divider: 22,
        hint: 23,
        total_rows: 4,
        composer_top_chrome_rows: 1,
    };
    let mut frame = SurfaceFooterFrame {
        paint: retarget_test_paint_plan(footer),
        composed: ComposedFooterFrame {
            rows: vec![crate::footer_viewport::ComposedFooterRow {
                row: 21,
                text: b"input".to_vec(),
            }],
            cursor: Cursor { row: 21, col: 6 },
            cursor_visible: false,
            ..ComposedFooterFrame::default()
        },
        activity_label: Vec::new(),
        tool_activity_label: Vec::new(),
        shimmer_pos: 0,
        thinking_blink: None,
        trace_paint_frame: false,
    };
    let mut runtime = surface_test_runtime(30, 80);
    runtime.viewport.extra_input_rows = 7;
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };

    commit_surface_footer_frame(&mut shell, &mut frame, None);

    assert_eq!(shell.extra_input_rows(), 7);
    assert!(shell.footer_viewport.has_frame);
    assert_eq!(shell.footer_viewport.cursor, Cursor { row: 21, col: 6 });
    assert!(!shell.footer_viewport.cursor_visible);
}

#[test]
fn current_footer_transcript_state_clamps_stale_selection_after_shrink() {
    let mut runtime = surface_test_runtime(8, 80);
    runtime.viewport.last_viewport_selection = Some(ViewportSelection {
        top_row: 1,
        bottom_row: 21,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 3,
        last_visible_row: 21,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    });

    let state = current_surface_footer_transcript_state(&runtime);

    assert_eq!(state.selection.top_row, 1);
    assert_eq!(state.selection.bottom_row, 4);
    assert_eq!(state.selection.last_visible_row, 4);
}

fn file_picker_results(count: usize) -> Vec<SearchResult<'static>> {
    (0..count)
        .map(|index| SearchResult {
            path: Box::leak(format!("src/pick_{index:02}.txt").into_boxed_str()),
            kind: trogonai_harness_workspace::CandidateKind::File,
            matched_spans: Vec::new(),
        })
        .collect()
}

fn file_picker_measured_rows(terminal_rows: u16, results: &[SearchResult<'static>]) -> u16 {
    let runtime = surface_test_runtime(terminal_rows, 80);
    let ctx = RenderContext {
        file_query_active: true,
        file_completions: results,
        ..RenderContext::default()
    };
    measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
        .expect("measure file picker")
        .picker_rows
}

#[test]
fn the_file_picker_reserves_ten_rows_when_the_terminal_leaves_room() {
    let results = file_picker_results(15);
    assert_eq!(file_picker_measured_rows(40, &results), 10);
    assert_eq!(file_picker_measured_rows(18, &results), 8);
    assert_eq!(file_picker_measured_rows(16, &results), 6);
}

#[test]
fn other_pickers_keep_six_rows_on_a_tall_terminal() {
    let runtime = surface_test_runtime(40, 80);
    let ctx = RenderContext {
        model_query_active: true,
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
        .expect("measure model picker");
    assert_eq!(measurement.picker_rows, 6);
}

#[test]
fn surface_footer_keeps_team_query_and_cursor_visible_at_minimum_height() {
    let mut runtime = surface_test_runtime(5, 80);
    let ctx = RenderContext {
        auth_picker: PickerView {
            active: true,
            active_source: Some(CredentialSource::TrogonaiLogin),
            stage: PickerStage::ChangeTeam,
            trogonai_login_session_available: true,
            team_query: "play",
            ..PickerView::default()
        },
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
        .expect("measure auth picker");
    assert_eq!(measurement.picker_rows, 1);

    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let transcript_state = current_surface_footer_transcript_state(shell.runtime);
    let reservation = resolve_surface_footer_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        transcript_state,
    )
    .expect("reserve auth picker");
    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        reservation,
        FrameInvalidationSet::empty(),
    )
    .expect("prepare auth picker");

    let query_visible = frame.composed.rows.iter().any(|row| {
        row.row == frame.paint.footer.picker_start && String::from_utf8_lossy(&row.text).contains("Search: play")
    });
    assert!(query_visible);
    assert_eq!(frame.composed.cursor.row, frame.paint.footer.picker_start);
    assert_eq!(frame.composed.cursor.col, 39);
    assert!(frame.composed.cursor_visible);
}

#[test]
fn surface_footer_keeps_selected_auth_source_visible_at_minimum_height() {
    let mut runtime = surface_test_runtime(5, 80);
    runtime.store.cursor_row = 1;
    let ctx = RenderContext {
        auth_picker: PickerView {
            active: true,
            available_sources: SourceSet::empty()
                .with(CredentialSource::AiGatewayApiKey)
                .with(CredentialSource::TrogonaiLogin),
            selected_choice: Some(Choice::Source(CredentialSource::TrogonaiLogin)),
            active_source: Some(CredentialSource::AiGatewayApiKey),
            ..PickerView::default()
        },
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
        .expect("measure auth picker");
    assert_eq!(measurement.picker_rows, 1);

    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let transcript_state = current_surface_footer_transcript_state(shell.runtime);
    let reservation = resolve_surface_footer_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        transcript_state,
    )
    .expect("reserve auth picker");
    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        reservation,
        FrameInvalidationSet::empty(),
    )
    .expect("prepare auth picker");

    assert!(
        frame
            .composed
            .rows
            .iter()
            .any(|row| String::from_utf8_lossy(&row.text).contains("trogonai-agent login"))
    );
}

#[test]
fn footer_reservation_skips_stale_offscreen_external_clear() {
    let mut runtime = surface_test_runtime(6, 8);
    runtime.viewport.extra_input_rows = 1;
    runtime.viewport.footer_reserved_base_rows = 3;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 9;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let ctx = RenderContext::default();
    let transcript_state = current_surface_footer_transcript_state(shell.runtime);

    resolve_surface_footer_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        transcript_state,
    )
    .expect("reserve footer");

    assert_eq!(shell.extra_input_rows(), 0);
    assert!(shell.footer_viewport.externally_invalidated);
    assert!(shell.runtime.render_requests.pending_invalidations().is_empty());
    assert!(force_redraw);
}

#[test]
fn measured_footer_preparation_skips_stale_offscreen_invalidation_and_stays_dirty() {
    let mut runtime = surface_test_runtime(6, 8);
    runtime.viewport.extra_input_rows = 1;
    runtime.viewport.footer_reserved_base_rows = 3;
    let ctx = RenderContext {
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(
        &runtime,
        None,
        &ctx,
        SurfaceFooterComposerInput {
            text: "a\nb",
            cursor: 3,
            ..SurfaceFooterComposerInput::default()
        },
    )
    .expect("measure footer");
    assert_eq!(measurement.footer_extra, 0);
    assert_eq!(measurement.footer_reserved_base_rows(), 2);
    let plan = measured_surface_test_plan(&runtime, &measurement);
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 9;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;

    let frame = prepare_measured_surface_footer_frame_for_plan(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        &measurement,
        plan,
        FrameInvalidationSet::empty(),
    )
    .expect("prepare measured footer");

    assert!(frame.paint.invalidation.is_empty());
    assert!(!frame.paint.footer_clean_allowed);
    assert_eq!(shell.footer_reserved_base_rows(), 3);
    assert!(force_redraw);
}

#[test]
fn footer_surface_rejects_zero_invalidation_geometry_before_mutation() {
    let ctx = RenderContext {
        ..RenderContext::default()
    };
    let composer = SurfaceFooterComposerInput {
        text: "a\nb",
        cursor: 3,
        ..SurfaceFooterComposerInput::default()
    };

    let mut measured_runtime = surface_test_runtime(6, 8);
    measured_runtime.viewport.extra_input_rows = 1;
    measured_runtime.viewport.footer_reserved_base_rows = 3;
    let measurement = measure_surface_footer(&measured_runtime, None, &ctx, composer).expect("measure footer");
    let plan = measured_surface_test_plan(&measured_runtime, &measurement);
    let mut measured_viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    measured_viewport.geometry.top = 0;
    let mut measured_trace = FooterFramePaintTrace::default();
    let mut measured_shell = SurfaceFooterShell {
        runtime: &mut measured_runtime,
        footer_viewport: &mut measured_viewport,
        footer_trace: &mut measured_trace,
    };
    let mut measured_redraw = false;
    assert!(matches!(
        prepare_measured_surface_footer_frame_for_plan(
            &mut measured_shell,
            &mut measured_redraw,
            None,
            &ctx,
            &measurement,
            plan,
            FrameInvalidationSet::empty(),
        ),
        Err(SurfaceFooterError::InvalidFooterInvalidationGeometry)
    ));
    assert_eq!(measured_shell.extra_input_rows(), 1);
    assert_eq!(measured_shell.footer_reserved_base_rows(), 3);
    assert!(!measured_shell.footer_viewport.externally_invalidated);
    assert!(!measured_redraw);

    let mut reserved_runtime = surface_test_runtime(6, 8);
    reserved_runtime.viewport.extra_input_rows = 1;
    reserved_runtime.viewport.footer_reserved_base_rows = 3;
    let mut reserved_viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    reserved_viewport.geometry.top = 0;
    let mut reserved_trace = FooterFramePaintTrace::default();
    let mut reserved_shell = SurfaceFooterShell {
        runtime: &mut reserved_runtime,
        footer_viewport: &mut reserved_viewport,
        footer_trace: &mut reserved_trace,
    };
    let mut reserved_redraw = false;
    let transcript_state = current_surface_footer_transcript_state(reserved_shell.runtime);
    assert!(matches!(
        resolve_surface_footer_reservation(
            &mut reserved_shell,
            &mut reserved_redraw,
            None,
            &ctx,
            composer,
            transcript_state,
        ),
        Err(SurfaceFooterError::InvalidFooterInvalidationGeometry)
    ));
    assert_eq!(reserved_shell.extra_input_rows(), 1);
    assert_eq!(reserved_shell.footer_reserved_base_rows(), 3);
    assert!(!reserved_shell.footer_viewport.externally_invalidated);
    assert!(!reserved_redraw);

    let mut prepared_runtime = surface_test_runtime(6, 8);
    prepared_runtime.viewport.extra_input_rows = 1;
    prepared_runtime.viewport.footer_reserved_base_rows = 3;
    let mut prepared_viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    prepared_viewport.geometry.top = 0;
    let mut prepared_trace = FooterFramePaintTrace::default();
    let mut prepared_shell = SurfaceFooterShell {
        runtime: &mut prepared_runtime,
        footer_viewport: &mut prepared_viewport,
        footer_trace: &mut prepared_trace,
    };
    let mut prepared_redraw = false;
    assert!(matches!(
        prepare_surface_footer_frame_with_reservation(
            &mut prepared_shell,
            &mut prepared_redraw,
            None,
            &ctx,
            composer,
            SurfaceFooterReservation {
                precomputed: true,
                ..SurfaceFooterReservation::default()
            },
            FrameInvalidationSet::empty(),
        ),
        Err(SurfaceFooterError::InvalidFooterInvalidationGeometry)
    ));
    assert_eq!(prepared_shell.extra_input_rows(), 1);
    assert_eq!(prepared_shell.footer_reserved_base_rows(), 3);
    assert!(!prepared_shell.footer_viewport.externally_invalidated);
    assert!(!prepared_redraw);
}

#[test]
fn surface_footer_preparation_retains_stale_and_current_footer_invalidations() {
    let mut runtime = surface_test_runtime(24, 80);
    runtime.store.cursor_row = 1;
    runtime.viewport.extra_input_rows = 1;
    runtime.viewport.footer_reserved_base_rows = 3;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 3;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let ctx = RenderContext {
        maxxing_mode: crate::footer_render_input::MaxxingMode::Legacy,
        ..RenderContext::default()
    };

    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        None,
        &ctx,
        SurfaceFooterComposerInput::default(),
        SurfaceFooterReservation {
            precomputed: true,
            ..SurfaceFooterReservation::default()
        },
        FrameInvalidationSet::empty(),
    )
    .expect("prepare footer");

    frame.paint.validate().expect("valid paint plan");
    assert!(surface_has_invalidation(
        frame.paint.invalidation,
        FrameInvalidationReason::ExternalClear,
        1,
        3,
    ));
    assert!(surface_has_invalidation(
        frame.paint.invalidation,
        FrameInvalidationReason::ExternalClear,
        3,
        24,
    ));
    assert_eq!(shell.extra_input_rows(), 0);
    assert!(shell.footer_viewport.externally_invalidated);
    assert!(force_redraw);
}

#[test]
fn file_approval_reservation_sizing_matches_measurement_over_subagent_view() {
    let mut prompt = ApprovalPrompt::new();
    assert!(
        prompt.sync_request(
            &Tracer::disabled(),
            Some(
                PermissionRequest::new(7, "ignored")
                    .expect("permission request")
                    .about_a_file(surface_test_file_request())
                    .expect("file request"),
            ),
        )
    );
    let mut runtime = surface_test_runtime(24, 96);
    let ctx = RenderContext {
        subagent_count: 1,
        subagent_view_active: true,
        selected_subagent_id: Some(7),
        selected_subagent_label: Some("reviewer"),
        selected_subagent_status: Some(SubagentStatus::Running),
        ..RenderContext::default()
    };
    let measurement = measure_surface_footer(
        &runtime,
        prompt.projection(),
        &ctx,
        SurfaceFooterComposerInput::default(),
    )
    .expect("measure file approval");
    let expected_rows = crate::footer_approval_ui::file_approval_picker_rows(
        prompt
            .request()
            .and_then(PermissionRequest::file)
            .expect("file request"),
    );
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;
    let transcript_state = current_surface_footer_transcript_state(shell.runtime);
    resolve_surface_footer_reservation(
        &mut shell,
        &mut force_redraw,
        prompt.projection(),
        &ctx,
        SurfaceFooterComposerInput::default(),
        transcript_state,
    )
    .expect("reserve file approval");

    assert_eq!(measurement.footer_extra, shell.extra_input_rows());
    assert_eq!(measurement.picker_rows, expected_rows);
}

#[test]
fn file_approval_over_subagent_view_keeps_valid_footer_invalidation() {
    let mut prompt = ApprovalPrompt::new();
    assert!(
        prompt.sync_request(
            &Tracer::disabled(),
            Some(
                PermissionRequest::new(7, "ignored")
                    .expect("permission request")
                    .about_a_file(surface_test_file_request())
                    .expect("file request"),
            ),
        )
    );
    let mut runtime = surface_test_runtime(40, 120);
    runtime.store.cursor_row = 41;
    runtime.store.cursor_col = 121;
    let ctx = RenderContext {
        subagent_count: 1,
        subagent_view_active: true,
        selected_subagent_id: Some(7),
        selected_subagent_label: Some("reviewer"),
        selected_subagent_status: Some(SubagentStatus::Completed),
        ..RenderContext::default()
    };
    let expected_rows = crate::footer_approval_ui::file_approval_picker_rows(
        prompt
            .request()
            .and_then(PermissionRequest::file)
            .expect("file request"),
    );
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry = Geometry {
        top: 37,
        top_divider: 37,
        input_base: 38,
        bottom_divider: 39,
        hint: 40,
        ..Geometry::default()
    };
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut force_redraw = false;

    let frame = prepare_surface_footer_frame_with_reservation(
        &mut shell,
        &mut force_redraw,
        prompt.projection(),
        &ctx,
        SurfaceFooterComposerInput::default(),
        SurfaceFooterReservation {
            precomputed: true,
            ..SurfaceFooterReservation::default()
        },
        FrameInvalidationSet::empty(),
    )
    .expect("prepare file approval");

    frame.paint.validate().expect("valid paint plan");
    assert!(surface_has_invalidation(
        frame.paint.invalidation,
        FrameInvalidationReason::ReservedGapClear,
        37,
        40,
    ));
    assert_eq!(shell.extra_input_rows(), expected_rows);
}
