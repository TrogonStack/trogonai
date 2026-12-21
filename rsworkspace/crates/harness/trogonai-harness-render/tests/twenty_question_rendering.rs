//! Large question batches retain readable progress and answer alignment.

#![allow(clippy::expect_used)]

use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_render_input::{QuestionProjection, RenderContext};
use trogonai_harness_render::footer_surface_frame::{
    FooterFramePaintTrace, SurfaceFooterComposerInput, SurfaceFooterReservation, SurfaceFooterShell,
    commit_surface_footer_frame, measure_surface_footer, prepare_measured_surface_footer_frame_for_plan,
    prepare_surface_footer_frame_with_reservation,
};
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::paint_plan::FrameInvalidationSet;
use trogonai_harness_render::question_ui::{
    QuestionPanelEntry, QuestionPanelOption, compose_question_resolutions, compose_resolved_question_answers,
};
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::{Layout, question::QuestionAnswer};

fn screen_row(grid: &Grid, row: u16, cols: u16) -> String {
    (1..=cols)
        .map(|col| grid.cell_at(row, col).expect("screen cell").codepoint)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn question_context() -> RenderContext<'static> {
    const OPTIONS: [QuestionPanelOption<'static>; 2] = [
        QuestionPanelOption {
            label: "Run the complete verification suite before publishing this release",
            description: None,
            is_freeform: false,
        },
        QuestionPanelOption {
            label: "Review first",
            description: None,
            is_freeform: false,
        },
    ];
    RenderContext {
        question: Some(QuestionProjection {
            current_entry: Some(QuestionPanelEntry {
                question: "Which verification steps should run before publishing this release?",
                options: &OPTIONS,
                choice_index: 0,
                freeform_buffer: "",
                freeform_cursor: 0,
            }),
            current_index: 11,
            entry_count: 20,
        }),
        ..RenderContext::default()
    }
}

#[test]
fn question_twelve_of_twenty_survives_narrow_wrapping_and_restores_its_counter() {
    let ctx = question_context();
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    for cols in [120, 48, 120] {
        runtime.layout = Layout::from_size(30, cols, 4).expect("terminal layout");
        let mut shell = SurfaceFooterShell {
            runtime: &mut runtime,
            footer_viewport: &mut viewport,
            footer_trace: &mut trace,
        };
        let frame = prepare_surface_footer_frame_with_reservation(
            &mut shell,
            &mut false,
            None,
            &ctx,
            SurfaceFooterComposerInput::default(),
            SurfaceFooterReservation {
                precomputed: true,
                ..SurfaceFooterReservation::default()
            },
            FrameInvalidationSet::empty(),
        )
        .expect("compose question footer");
        let mut grid = Grid::new(cols, 30).expect("terminal grid");
        for row in &frame.composed.rows {
            grid.feed(format!("\x1b[{};1H", row.row).as_bytes())
                .expect("position footer row");
            grid.feed(&row.text).expect("paint footer row");
        }
        let rows: Vec<_> = (1..=30).map(|row| screen_row(&grid, row, cols)).collect();
        assert!(rows.iter().any(|row| row == "    2) Review first"), "{rows:#?}");
        let hint = screen_row(&grid, frame.paint.footer.hint, cols);
        assert!(hint.contains("enter answer"), "{hint:?}");
        if cols == 120 {
            assert!(hint.ends_with("Question 12 of 20"), "{hint:?}");
            assert_eq!(trogonai_harness_text::width::visible_width(&hint), usize::from(cols));
        } else {
            assert!(
                rows.windows(2).any(|pair| pair
                    == [
                        "  Which verification steps should run before",
                        "  publishing this release?",
                    ]),
                "{rows:#?}"
            );
            assert!(
                rows.windows(2).any(|pair| pair
                    == [
                        "    1) Run the complete verification suite",
                        "       before publishing this release",
                    ]),
                "{rows:#?}"
            );
        }
    }
}

#[test]
fn an_eight_row_question_footer_keeps_its_hint_when_narrowed_and_widened() {
    let ctx = question_context();
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    for cols in [120, 48, 120] {
        runtime.layout = Layout::from_size(8, cols, 4).expect("short terminal layout");
        let mut shell = SurfaceFooterShell {
            runtime: &mut runtime,
            footer_viewport: &mut viewport,
            footer_trace: &mut trace,
        };
        let mut frame = prepare_surface_footer_frame_with_reservation(
            &mut shell,
            &mut false,
            None,
            &ctx,
            SurfaceFooterComposerInput::default(),
            SurfaceFooterReservation {
                precomputed: true,
                ..SurfaceFooterReservation::default()
            },
            FrameInvalidationSet::empty(),
        )
        .expect("prepare short question footer");
        assert_eq!(frame.paint.footer.bottom_divider, 7, "width {cols}");
        assert_eq!(frame.paint.footer.hint, 8, "width {cols}");
        assert!(frame.composed.rows.iter().all(|row| (1..=8).contains(&row.row)));
        let mut grid = Grid::new(cols, 8).expect("short terminal grid");
        for row in &frame.composed.rows {
            grid.feed(format!("\x1b[{};1H", row.row).as_bytes())
                .expect("position short footer row");
            grid.feed(&row.text).expect("paint short footer row");
        }
        assert_eq!(screen_row(&grid, 7, cols), "─".repeat(usize::from(cols)));
        let hint = screen_row(&grid, 8, cols);
        assert!(hint.contains("enter answer"), "width {cols}: {hint:?}");
        if cols == 120 {
            assert!(hint.ends_with("Question 12 of 20"), "{hint:?}");
            assert_eq!(screen_row(&grid, 5, cols), "    2) Review first");
        } else {
            assert_eq!(screen_row(&grid, 5, cols), "    1) Run the complete verification suite");
            assert_eq!(screen_row(&grid, 6, cols), "       before publishing this release");
        }
        commit_surface_footer_frame(&mut shell, &mut frame, None);
    }
}

#[test]
fn measured_questions_preserve_the_hint_inside_a_smaller_footer_allocation() {
    let ctx = question_context();
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    for cols in [120, 48, 120] {
        runtime.layout = Layout::from_size(8, cols, 4).expect("short terminal layout");
        let measurement = measure_surface_footer(&runtime, None, &ctx, SurfaceFooterComposerInput::default())
            .expect("measure short question footer");
        assert_eq!(measurement.picker_rows, 5, "width {cols}");
        let rows = measurement.frame_layout_rows(8, 5);
        assert_eq!(rows.top, 5);
        assert_eq!(rows.bottom_divider, 7, "width {cols}");
        assert_eq!(rows.hint, 8, "width {cols}");
        let mut shell = SurfaceFooterShell {
            runtime: &mut runtime,
            footer_viewport: &mut viewport,
            footer_trace: &mut trace,
        };
        let direct = prepare_surface_footer_frame_with_reservation(
            &mut shell,
            &mut false,
            None,
            &ctx,
            SurfaceFooterComposerInput::default(),
            SurfaceFooterReservation {
                precomputed: true,
                ..SurfaceFooterReservation::default()
            },
            FrameInvalidationSet::empty(),
        )
        .expect("prepare initial footer plan");
        let mut plan = direct.paint;
        plan.footer = rows;
        plan.footer_band.top = 5;
        let frame = prepare_measured_surface_footer_frame_for_plan(
            &mut shell,
            &mut false,
            None,
            &ctx,
            &measurement,
            plan,
            FrameInvalidationSet::empty(),
        )
        .expect("prepare allocated question footer");
        assert!(frame.composed.rows.iter().all(|row| (5..=8).contains(&row.row)));
        assert_eq!(frame.composed.rows.iter().filter(|row| row.row == 7).count(), 1);
        assert_eq!(frame.composed.rows.iter().filter(|row| row.row == 8).count(), 1);
        let hint = frame
            .composed
            .rows
            .iter()
            .find(|row| row.row == 8)
            .expect("allocated hint");
        assert!(String::from_utf8_lossy(&hint.text).contains("enter answer"));
    }
}

#[test]
fn twenty_resolved_questions_keep_two_digit_hanging_indents_live_and_on_replay() {
    let answers = vec![QuestionAnswer::new("Choose a path\nfor deployment", "Check everything\nthen publish"); 20];
    let theme = RenderTheme::default();
    for cols in [80, 24] {
        let live = compose_question_resolutions(&answers, false, cols, &theme);
        assert_eq!(live, compose_resolved_question_answers(&answers, cols, &theme));
        let mut grid = Grid::new(cols, 81).expect("transcript grid");
        grid.feed(live.replace('\n', "\r\n").as_bytes())
            .expect("paint resolved answers");
        for (row, expected) in [
            (33, "  9) Choose a path"),
            (34, "     for deployment"),
            (35, "     Check everything"),
            (36, "     then publish"),
            (37, "  10) Choose a path"),
            (38, "      for deployment"),
            (39, "      Check everything"),
            (40, "      then publish"),
            (45, "  12) Choose a path"),
            (46, "      for deployment"),
            (47, "      Check everything"),
            (48, "      then publish"),
            (77, "  20) Choose a path"),
            (80, "      then publish"),
        ] {
            assert_eq!(screen_row(&grid, row, cols), expected, "width {cols}, row {row}");
        }
    }
}
