use super::*;

fn test_layout(rows: u16, cols: u16) -> Layout {
    Layout::from_geometry(
        rows,
        cols,
        rows.saturating_sub(4).max(1),
        rows.saturating_sub(3).max(1),
        rows.saturating_sub(2).max(1),
        rows.saturating_sub(1).max(1),
        rows,
    )
}

fn input(rows: u16, owned_top: u16, footer_rows: u16, transcript_rows: u16) -> SolveInput {
    SolveInput {
        terminal: test_layout(rows, 80),
        owned_top,
        footer: FooterMeasurement {
            natural_rows: footer_rows,
            min_rows: footer_rows.min(1),
            max_rows: footer_rows,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: transcript_rows,
            ..TranscriptFlowPreview::default()
        },
        activity: ActivityState::None,
        prompt_turn: PromptTurnReservation::default(),
        body_mode: BodyMode::Transcript,
        prior: CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    }
}

fn prompt_turn_thinking() -> ActivityState {
    ActivityState::Thinking(Thinking {
        gap_above_activity: 1,
        footer_gap_after_activity: 1,
        ..Thinking::default()
    })
}

#[test]
fn short_transcript_keeps_compact_inline_layout() {
    let layout = solve(input(24, 4, 4, 2));
    assert_eq!(layout.solved_frame_height, 6);
    assert_eq!(layout.owned_band, FrameRect { top: 4, bottom: 9 });
    assert_eq!(layout.transcript_area, FrameRect { top: 4, bottom: 5 });
    assert_eq!(layout.footer_area, FrameRect { top: 6, bottom: 9 });
}

#[test]
fn overflow_fills_available_rows_without_moving_owned_top() {
    let layout = solve(input(10, 5, 2, 32));
    assert_eq!(layout.owned_top, 5);
    assert_eq!(layout.owned_band, FrameRect { top: 5, bottom: 10 });
    assert_eq!(layout.footer_area, FrameRect { top: 9, bottom: 10 });
}

#[test]
fn release_planner_releases_only_rows_needed_for_growth() {
    let moderate = solve_with_preserved_row_release(input(10, 5, 2, 5), 0);
    assert_eq!((moderate.released_rows, moderate.layout.owned_top), (1, 4));
    let long = solve_with_preserved_row_release(input(10, 5, 2, 64), 0);
    assert_eq!((long.released_rows, long.layout.owned_top), (4, 1));
}

#[test]
fn layout_id_ignores_cursor_column_changes() {
    let mut first = input(24, 4, 4, 3);
    first.transcript.cursor_col = 1;
    let mut second = first;
    second.transcript.cursor_col = 18;
    assert_eq!(solve(first).layout_id, solve(second).layout_id);
}

#[test]
fn thinking_reserves_gap_activity_and_footer_gap() {
    let mut value = input(24, 4, 4, 2);
    value.activity = ActivityState::Thinking(Thinking {
        gap_above_activity: 1,
        activity_rows: 1,
        footer_gap_after_activity: 1,
        tool_before_activity: false,
    });
    let layout = solve(value);
    assert_eq!(layout.blank_area, FrameRect { top: 6, bottom: 6 });
    assert_eq!(layout.activity_row, Some(7));
    assert_eq!(layout.footer_gap_area, FrameRect { top: 8, bottom: 8 });
    assert_eq!(layout.footer_area, FrameRect { top: 9, bottom: 12 });
}

#[test]
fn short_space_falls_back_to_one_activity_row() {
    let mut value = input(8, 1, 4, 1);
    value.activity = ActivityState::Thinking(Thinking {
        gap_above_activity: 1,
        activity_rows: 3,
        footer_gap_after_activity: 1,
        tool_before_activity: false,
    });
    let layout = solve(value);
    assert_eq!(layout.activity_row, Some(3));
    assert_eq!(layout.activity_rows, 1);
    assert_eq!(layout.footer_area, FrameRect { top: 5, bottom: 8 });
}

#[test]
fn prompt_turn_reservation_aligns_pending_frames_with_thinking() {
    let reservation = PromptTurnReservation {
        transcript_rows: 7,
        activity: prompt_turn_thinking(),
    };
    let idle = solve(SolveInput {
        terminal: test_layout(24, 80),
        owned_top: 1,
        footer: FooterMeasurement {
            natural_rows: 3,
            min_rows: 3,
            max_rows: 3,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 5,
            ..TranscriptFlowPreview::default()
        },
        prompt_turn: reservation,
        ..input(24, 1, 3, 5)
    });
    let pending = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 8,
            ..TranscriptFlowPreview::default()
        },
        prompt_turn: reservation,
        ..input(24, 1, 3, 5)
    });
    let adopted = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 7,
            ..TranscriptFlowPreview::default()
        },
        prompt_turn: reservation,
        ..input(24, 1, 3, 5)
    });
    let thinking = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 7,
            ..TranscriptFlowPreview::default()
        },
        activity: prompt_turn_thinking(),
        ..input(24, 1, 3, 5)
    });
    for layout in [idle, pending, adopted, thinking] {
        assert_eq!(layout.footer_area, FrameRect { top: 11, bottom: 13 });
        assert_eq!(layout.solved_frame_height, 13);
    }
    assert_eq!(idle.activity_row, None);
    assert_eq!(idle.blank_area.height(), 5);
    assert_eq!(pending.activity_row, None);
    assert_eq!(pending.blank_area.height(), 2);
    assert_eq!(adopted.activity_row, None);
    assert_eq!(adopted.blank_area.height(), 3);
    assert_eq!(thinking.activity_row, Some(9));
}

#[test]
fn real_activity_supersedes_prompt_turn_reservation() {
    let layout = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 7,
            ..TranscriptFlowPreview::default()
        },
        activity: prompt_turn_thinking(),
        prompt_turn: PromptTurnReservation {
            transcript_rows: 20,
            activity: prompt_turn_thinking(),
        },
        ..input(24, 1, 3, 5)
    });
    assert_eq!(layout.activity_row, Some(9));
    assert_eq!(layout.footer_area, FrameRect { top: 11, bottom: 13 });
    assert_eq!(layout.solved_frame_height, 13);
}

#[test]
fn prompt_turn_reservation_participates_in_preserved_row_release() {
    let plan = solve_with_preserved_row_release(
        SolveInput {
            terminal: test_layout(10, 80),
            owned_top: 5,
            footer: FooterMeasurement {
                natural_rows: 3,
                min_rows: 3,
                max_rows: 3,
                ..FooterMeasurement::default()
            },
            transcript: TranscriptFlowPreview {
                natural_visual_rows: 2,
                ..TranscriptFlowPreview::default()
            },
            prompt_turn: PromptTurnReservation {
                transcript_rows: 7,
                activity: prompt_turn_thinking(),
            },
            ..input(10, 5, 3, 2)
        },
        0,
    );
    assert_eq!(plan.layout.owned_top, 1);
    assert_eq!(plan.released_rows, 4);
    assert_eq!(plan.layout.footer_area, FrameRect { top: 8, bottom: 10 });
}

#[test]
fn prompt_turn_reservation_clamps_to_terminal_height() {
    let layout = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 6,
            ..TranscriptFlowPreview::default()
        },
        prompt_turn: PromptTurnReservation {
            transcript_rows: 7,
            activity: prompt_turn_thinking(),
        },
        ..input(8, 1, 3, 5)
    });
    assert_eq!(layout.solved_frame_height, 8);
    assert_eq!(layout.transcript_area.height(), 5);
    assert_eq!(layout.blank_area.height(), 0);
    assert_eq!(layout.footer_area, FrameRect { top: 6, bottom: 8 });
}

#[test]
fn tiny_terminal_suppresses_activity_and_clamps_footer() {
    let mut value = input(3, 1, 5, 4);
    value.activity = ActivityState::Thinking(Thinking {
        gap_above_activity: 1,
        activity_rows: 1,
        footer_gap_after_activity: 0,
        tool_before_activity: false,
    });
    let layout = solve(value);
    assert_eq!(layout.activity_row, None);
    assert!(layout.footer_area.bottom <= 3);
}
