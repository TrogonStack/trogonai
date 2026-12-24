use trogonai_harness_output::ActivityProjection;
use trogonai_harness_types::{Layout, ToolActivityKind};

use super::resolve;
use crate::activity_overlay::ActivityPlacement;
use crate::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FooterMeasurement, FramePlacementPolicy, PromptTurnReservation,
    SolveInput, Thinking, TranscriptFlowPreview, solve,
};

fn test_layout() -> crate::frame_layout::FrameLayout {
    solve(SolveInput {
        terminal: Layout::from_geometry(12, 80, 8, 9, 10, 11, 12),
        owned_top: 1,
        footer: FooterMeasurement {
            natural_rows: 4,
            min_rows: 1,
            max_rows: 4,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 5,
            ..TranscriptFlowPreview::default()
        },
        activity: ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            ..Thinking::default()
        }),
        prompt_turn: PromptTurnReservation::default(),
        body_mode: BodyMode::Transcript,
        prior: CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    })
}

#[test]
fn activity_placement_maps_projection_only_through_solved_layout() {
    let layout = test_layout();

    assert_eq!(
        resolve(&ActivityProjection::None, ActivityState::None, layout),
        ActivityPlacement::None
    );
    let placement = resolve(
        &ActivityProjection::thinking("thinking"),
        ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            footer_gap_after_activity: 1,
            ..Thinking::default()
        }),
        layout,
    );
    match placement {
        ActivityPlacement::TransientRow {
            row,
            gap_above_rows,
            footer_clearance_rows,
            ..
        } => {
            assert_eq!(row, layout.activity_row.expect("an activity row"));
            assert_eq!(gap_above_rows, 1);
            assert_eq!(footer_clearance_rows, 1);
        }
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => {
            panic!("expected transient activity")
        }
    }

    assert_eq!(
        resolve(
            &ActivityProjection::thinking("thinking"),
            ActivityState::OverlayEntry(99),
            layout,
        ),
        ActivityPlacement::None
    );
}

#[test]
fn active_tool_slot_stays_transient_when_its_entry_is_visible() {
    let layout = solve(SolveInput {
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 8,
            ..TranscriptFlowPreview::default()
        },
        ..test_solve_input()
    });
    let active = ActivityProjection::ToolSlot {
        entry: trogonai_harness_output::EntryId::new(9),
        fallback_label: "Running".to_owned(),
        active: true,
        kind: ToolActivityKind::Command,
        thinking_label: None,
    };

    let placement = resolve(
        &active,
        ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            footer_gap_after_activity: 1,
            ..Thinking::default()
        }),
        layout,
    );
    match placement {
        ActivityPlacement::TransientRow {
            row,
            gap_above_rows,
            footer_clearance_rows,
            ..
        } => {
            assert_eq!(row, layout.activity_row.expect("an activity row"));
            assert_eq!(gap_above_rows, 1);
            assert_eq!(footer_clearance_rows, 1);
        }
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => {
            panic!("expected transient activity")
        }
    }

    let mut inactive = active;
    if let ActivityProjection::ToolSlot { active, .. } = &mut inactive {
        *active = false;
    }
    assert_eq!(
        resolve(
            &inactive,
            ActivityState::Thinking(Thinking {
                gap_above_activity: 1,
                ..Thinking::default()
            }),
            layout,
        ),
        ActivityPlacement::None
    );
}

#[test]
fn a_tool_thinking_label_attaches_the_solved_tool_row() {
    let layout = solve(SolveInput {
        activity: ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            tool_before_activity: true,
            ..Thinking::default()
        }),
        ..test_solve_input()
    });
    let projection = ActivityProjection::ToolSlot {
        entry: trogonai_harness_output::EntryId::new(9),
        fallback_label: "Running".to_owned(),
        active: true,
        kind: ToolActivityKind::Command,
        thinking_label: Some("Thinking".to_owned()),
    };

    assert_eq!(
        resolve(&projection, test_solve_input().activity, layout).tool_row(),
        layout.tool_activity_row
    );
}

fn test_solve_input() -> SolveInput {
    SolveInput {
        terminal: Layout::from_geometry(12, 80, 8, 9, 10, 11, 12),
        owned_top: 1,
        footer: FooterMeasurement {
            natural_rows: 4,
            min_rows: 1,
            max_rows: 4,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 5,
            ..TranscriptFlowPreview::default()
        },
        activity: ActivityState::Thinking(Thinking {
            gap_above_activity: 1,
            ..Thinking::default()
        }),
        prompt_turn: PromptTurnReservation::default(),
        body_mode: BodyMode::Transcript,
        prior: CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    }
}
