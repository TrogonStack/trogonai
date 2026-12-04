use std::sync::Arc;

use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::Layout;

use super::*;
use crate::footer_layout::FooterRows;
use crate::paint_plan::{FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationSet, PaintPlan};
use crate::viewport_selection::ViewportSelection;

fn input(label: &str, shimmer_pos: i16) -> ActivityPaintInput<'_> {
    ActivityPaintInput::thinking(label, shimmer_pos)
}

fn test_plan(activity: ActivityPlacement, activity_band: FrameBand) -> PaintPlan {
    PaintPlan {
        layout: Layout::from_geometry(6, 32, 4, 5, 5, 5, 6),
        viewport: ViewportSelection {
            top_row: 2,
            bottom_row: 4,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 1,
            last_visible_row: 3,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        footer: FooterRows {
            top: 5,
            top_divider: 5,
            banner: 5,
            banner_active: false,
            banner_rows: 0,
            input_base: 5,
            picker_divider: 5,
            picker_start: 6,
            bottom_divider: 5,
            hint: 6,
            total_rows: 2,
            composer_top_chrome_rows: 1,
        },
        activity,
        preserved_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::PreservedShell,
        },
        transcript_band: FrameBand {
            top: 2,
            bottom: 4,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band,
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 5,
            bottom: 6,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: 5,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn transient(row: u16, row_count: u16, tool_row: Option<u16>) -> ActivityPlacement {
    ActivityPlacement::TransientRow {
        row,
        row_count,
        gap_above_rows: 0,
        footer_clearance_rows: 0,
        tool_row,
    }
}

fn activity_band(top: u16, bottom: u16) -> FrameBand {
    FrameBand {
        top,
        bottom,
        owner: CellOwner::Activity,
    }
}

fn test_surface(plan: PaintPlan) -> (Grid, FrameSurface) {
    let mut shadow = Grid::new(plan.layout.cols(), plan.layout.rows()).expect("valid grid");
    shadow.feed(b"\x1b[1;1Hshell").expect("valid ANSI");
    let surface = FrameSurface::from_shadow(plan, &shadow).expect("surface");
    (shadow, surface)
}

fn paint(surface: &mut FrameSurface, input: ActivityPaintInput<'_>) -> Result<ActivityPaintResult, ActivityPaintError> {
    paint_activity_into_surface(surface, input, &RenderTheme::default(), None)
}

#[test]
fn thinking_blink_keeps_counter_bright_and_dims_only_token_suffix() {
    let theme = RenderTheme::default();
    let result = write_thinking_blink_text("\u{2022} Thinking (5s) (\u{2191}10 \u{2193}20)", true, &theme);
    let label = result.find("Thinking (5s)").expect("label");
    let dim = result.find(theme.dim_style.as_ref()).expect("dim style");
    let tokens = result.find("(\u{2191}10 \u{2193}20)").expect("token suffix");
    assert!(label < dim);
    assert!(dim < tokens);
    assert!(!write_thinking_blink_text("\u{2022} Thinking (5s)", true, &theme).contains(theme.dim_style.as_ref()));
}

#[test]
fn marker_blink_is_on_and_off_for_equal_halves_of_cycle() {
    assert_eq!((-8_i16..=31).filter(|pos| marker_blink_visible(*pos)).count(), 20);
    assert!(!marker_blink_visible(31));
    assert!(marker_blink_visible(-8));
}

#[test]
fn activity_status_styles_paint_static_colored_text() {
    let theme = RenderTheme::default();
    assert_eq!(
        write_static_styled_text("\u{26a0} API error", &theme.warning_style),
        format!("{}\u{26a0} API error{RESET_STYLE}", theme.warning_style)
    );
}

#[test]
fn tool_marker_shimmer_accepts_minimal_final_connector() {
    let theme = RenderTheme::default();
    let result = write_tool_marker_blink_text("\u{2514} Running zig build", 0, &theme);
    assert!(result.contains("Running zig build"));
    assert_ne!(result, "\u{2514} Running zig build");
    assert_eq!(
        write_tool_marker_blink_text("\u{251c} Read runtime.zig", 0, &theme),
        "\u{251c} Read runtime.zig"
    );
}

#[test]
fn transient_activity_paints_only_planned_row() {
    let (_, mut surface) = test_surface(test_plan(transient(4, 1, None), activity_band(4, 4)));
    let result = paint(&mut surface, input("thinking", 0)).expect("paint");
    assert!(result.painted);
    assert!(!result.overlay);
    assert_eq!(result.row, 4);
    assert_eq!(surface.cell_at(4, 1).expect("cell").codepoint, 't');
    assert_eq!(surface.cell_at(4, 1).expect("cell").owner, CellOwner::Activity);
    assert_eq!(surface.cell_at(3, 1).expect("cell").codepoint, ' ');
    assert_eq!(surface.cell_at(3, 1).expect("cell").owner, CellOwner::Transcript);
    assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Footer);
}

#[test]
fn long_transient_label_is_clamped_to_one_row() {
    let mut plan = test_plan(transient(4, 1, None), activity_band(4, 4));
    plan.layout = Layout::from_geometry(6, 8, 4, 5, 5, 5, 6);
    let (_, mut surface) = test_surface(plan);
    let result = paint(&mut surface, input("abcdefghijklmnopqrstuvwxyz", -8)).expect("paint");
    assert_eq!(result.row, 4);
    assert_eq!(surface.cell_at(4, 1).expect("cell").codepoint, 'a');
    for col in 6..=8 {
        assert_eq!(surface.cell_at(4, col).expect("cell").codepoint, '.');
    }
    assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Footer);
}

#[test]
fn static_status_labels_wrap_under_marker() {
    let mut plan = test_plan(transient(3, 3, None), activity_band(3, 5));
    plan.layout = Layout::from_geometry(7, 42, 4, 6, 6, 6, 7);
    plan.footer = FooterRows {
        top: 6,
        top_divider: 6,
        banner: 6,
        banner_active: false,
        banner_rows: 0,
        input_base: 6,
        picker_divider: 6,
        picker_start: 7,
        bottom_divider: 6,
        hint: 7,
        total_rows: 2,
        composer_top_chrome_rows: 1,
    };
    plan.footer_band = FrameBand {
        top: 6,
        bottom: 7,
        owner: CellOwner::Footer,
    };
    let (_, mut surface) = test_surface(plan);
    let mut status = input(
        "\u{26a0} API access denied · HTTP 403 · Provider: wafer · Your team has restricted access to this provider. Contact the owner of the account.",
        -8,
    );
    status.style = ActivityPaintStyle::Danger;
    paint(&mut surface, status).expect("paint");
    assert_eq!(surface.cell_at(3, 1).expect("cell").codepoint, '\u{26a0}');
    assert_eq!(surface.cell_at(4, 1).expect("cell").codepoint, ' ');
    assert_ne!(surface.cell_at(4, 3).expect("cell").codepoint, ' ');
    assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Activity);
    assert_eq!(surface.cell_at(6, 1).expect("cell").owner, CellOwner::Footer);
    surface.validate().expect("valid surface");
}

#[test]
fn error_status_truncation_preserves_recovery_action_and_attempt_suffix() {
    let preview = wrapped_static_activity_label(
        "\u{26a0} Provider unavailable · no_available_providers: No providers are currently available · retrying request in 4s · attempt 4/10",
        32,
        3,
        true,
    );
    assert!(preview.starts_with("\u{26a0} Provider unavailable ·"));
    assert!(preview.contains("no_available_providers:"));
    assert!(preview.contains("..."));
    assert!(preview.ends_with("attempt 4/10"));
    let lines: Vec<_> = preview.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|line| visible_width_ignoring_ansi(line) <= 32));
}

#[test]
fn non_error_status_truncation_preserves_leading_context() {
    let preview = wrapped_static_activity_label(
        "\u{2713} Recovered · resumed after provider retry · later details are omitted",
        24,
        2,
        false,
    );
    assert!(preview.starts_with("\u{2713} Recovered · resumed"));
    assert!(preview.ends_with("..."));
    assert!(!preview.contains("later details"));
}

#[test]
fn static_status_rows_break_at_word_boundaries() {
    let mut plan = test_plan(transient(3, 2, None), activity_band(3, 4));
    plan.layout = Layout::from_geometry(6, 12, 4, 5, 5, 5, 6);
    let (_, mut surface) = test_surface(plan);
    let mut status = input("\u{26a0} aaaaaa bbbb", -8);
    status.style = ActivityPaintStyle::Danger;
    paint(&mut surface, status).expect("paint");
    assert_eq!(surface.cell_at(3, 1).expect("cell").codepoint, '\u{26a0}');
    assert_eq!(surface.cell_at(3, 8).expect("cell").codepoint, 'a');
    assert_eq!(surface.cell_at(3, 10).expect("cell").codepoint, ' ');
    assert_eq!(surface.cell_at(4, 2).expect("cell").codepoint, ' ');
    assert_eq!(surface.cell_at(4, 3).expect("cell").codepoint, 'b');
    assert_eq!(surface.cell_at(4, 6).expect("cell").codepoint, 'b');
    surface.validate().expect("valid surface");
}

#[test]
fn tool_label_is_fallback_when_stack_cannot_fit() {
    let (_, mut surface) = test_surface(test_plan(transient(4, 1, None), activity_band(4, 4)));
    let mut activity = input("\u{2022} Thinking", 0);
    activity.tool_label = Some("\u{25cf} Running read_file");
    paint(&mut surface, activity).expect("paint");
    let grid = surface.copy_to_target_grid().expect("grid");
    let mut row = String::new();
    grid.row_text(4, &mut row);
    assert!(row.contains("Running read_file"));
    assert!(!row.contains("Thinking"));
}

#[test]
fn omission_markers_fit_one_two_and_three_columns() {
    for (cols, marker) in [(1, "."), (2, ".."), (3, "...")] {
        let mut plan = test_plan(transient(4, 1, None), activity_band(4, 4));
        plan.layout = Layout::from_geometry(6, cols, 4, 5, 5, 5, 6);
        let (_, mut surface) = test_surface(plan);
        paint(&mut surface, input("\x1b[1mabcdefg\x1b[0m", -8)).expect("paint");
        for (index, byte) in marker.bytes().enumerate() {
            assert_eq!(
                surface
                    .cell_at(4, u16::try_from(index + 1).expect("column"))
                    .expect("cell")
                    .codepoint,
                char::from(byte)
            );
        }
        assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Footer);
        surface.validate().expect("valid surface");
    }
}

#[test]
fn multiline_transient_label_is_treated_as_one_row() {
    let mut plan = test_plan(transient(4, 1, None), activity_band(4, 4));
    plan.layout = Layout::from_geometry(6, 12, 4, 5, 5, 5, 6);
    let (_, mut surface) = test_surface(plan);
    paint(
        &mut surface,
        input("cat > ~/Desktop/hello-world.html <<'EOF'\n<html>\nEOF", -8),
    )
    .expect("paint");
    assert_eq!(surface.cell_at(4, 1).expect("cell").codepoint, 'c');
    assert_eq!(surface.cell_at(4, 12).expect("cell").codepoint, '.');
    assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Footer);
}

#[test]
fn planned_transcript_row_can_be_overlaid() {
    let (_, mut surface) = test_surface(test_plan(
        ActivityPlacement::OverlayEntry(3),
        FrameBand::empty(CellOwner::Activity),
    ));
    surface
        .write_ansi_band(3, 1, b"body", CellOwner::Transcript, OwnerWritePolicy::SameOwner)
        .expect("transcript");
    let result = paint(&mut surface, input("go", 0)).expect("paint");
    assert!(result.overlay);
    assert_eq!(result.row, 3);
    assert_eq!(surface.cell_at(3, 1).expect("cell").codepoint, 'g');
    assert_eq!(surface.cell_at(3, 1).expect("cell").owner, CellOwner::Activity);
    surface.validate().expect("valid surface");
}

#[test]
fn tool_animation_is_limited_to_marker() {
    let plan = test_plan(transient(4, 1, None), activity_band(4, 4));
    let (_, mut first) = test_surface(plan);
    let (_, mut second) = test_surface(plan);
    let mut first_input = input("\u{25cf} Running command\x1b[0m", -8);
    first_input.style = ActivityPaintStyle::ToolMarker;
    let mut second_input = first_input;
    second_input.shimmer_pos = 4;
    paint(&mut first, first_input).expect("first paint");
    paint(&mut second, second_input).expect("second paint");
    assert_eq!(first.cell_at(4, 1).expect("marker").codepoint, '\u{25cf}');
    assert_eq!(second.cell_at(4, 1).expect("marker").codepoint, ' ');
    assert_eq!(
        first.cell_at(4, 3).expect("text").style,
        second.cell_at(4, 3).expect("text").style
    );
    assert!(!first.cell_at(4, 3).expect("text").style.flags.bold);
}

#[test]
fn thinking_blink_override_is_honored() {
    let plan = test_plan(transient(4, 1, None), activity_band(4, 4));
    let (_, mut hidden) = test_surface(plan);
    let (_, mut visible) = test_surface(plan);
    let mut hidden_input = input("\u{2022} Thinking (1s)", -ANIMATION_PADDING);
    hidden_input.thinking_blink = Some(false);
    let mut visible_input = input("\u{2022} Thinking (1s)", 4);
    visible_input.thinking_blink = Some(true);
    paint(&mut hidden, hidden_input).expect("hidden paint");
    paint(&mut visible, visible_input).expect("visible paint");
    assert_eq!(hidden.cell_at(4, 1).expect("cell").codepoint, ' ');
    assert_eq!(visible.cell_at(4, 1).expect("cell").codepoint, '\u{2022}');
}

#[test]
fn activity_over_footer_is_rejected() {
    let (_, mut surface) = test_surface(test_plan(
        ActivityPlacement::OverlayEntry(5),
        FrameBand::empty(CellOwner::Activity),
    ));
    assert_eq!(
        paint(&mut surface, input("go", 0)),
        Err(ActivityPaintError::Surface(FrameSurfaceError::WriteOutsideBand))
    );
}

#[test]
fn none_placement_skips_without_writing_cells() {
    let (_, mut surface) = test_surface(test_plan(
        ActivityPlacement::None,
        FrameBand::empty(CellOwner::Activity),
    ));
    let result = paint(&mut surface, input("hidden", 0)).expect("paint");
    assert!(!result.painted);
    assert!(!result.overlay);
    assert_eq!(result.row, 0);
    assert_eq!(surface.cell_at(2, 1).expect("cell").codepoint, ' ');
    assert_eq!(surface.cell_at(2, 1).expect("cell").owner, CellOwner::Transcript);
}

#[test]
fn activity_paint_trace_omits_label_payload() {
    let label = "secret prompt text";
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let (_, mut surface) = test_surface(test_plan(transient(4, 1, None), activity_band(4, 4)));
    paint_activity_into_surface(&mut surface, input(label, 0), &RenderTheme::default(), Some(&tracer)).expect("paint");
    let lines = sink.lines();
    let line = lines.first().expect("trace line");
    assert!(!line.contains("label=\""));
    assert!(!line.contains(label));
    assert!(line.contains("label_bytes=18"));
    assert!(line.contains("label_hash="));
}
