use super::*;
use crate::render::{CellStyle, Dimensions, RenderCursor, TerminalModes};

fn blank() -> RenderCell {
    RenderCell::default()
}

fn character(text: &str) -> RenderCell {
    RenderCell {
        kind: CellKind::Single,
        text: text.to_owned(),
        style: CellStyle::default(),
    }
}

#[test]
fn screen_projection_collapses_blank_repaint_rows() {
    let cells = vec![
        blank(),
        blank(),
        blank(),
        blank(),
        character("A"),
        blank(),
        character("B"),
        blank(),
        blank(),
        blank(),
        blank(),
        blank(),
    ];
    let snapshot = RenderSnapshot::new(
        Dimensions::new(3, 4).expect("a small screen"),
        RenderCursor::at(1, 3),
        TerminalModes::default(),
        cells,
    )
    .expect("a screen");
    assert_eq!("\nA B", render_screen_text(&snapshot));
}

mod ended_owner_tests;

#[test]
fn observed_status_refines_only_an_unknown_completed_state() {
    assert_eq!(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        reconcile_observed_state(
            SnapshotState::Completed(CommandStatus::Finished),
            SnapshotState::Completed(CommandStatus::ExitCode(0)),
        )
    );
    assert_eq!(
        SnapshotState::Completed(CommandStatus::ExitCode(1)),
        reconcile_observed_state(
            SnapshotState::Completed(CommandStatus::ExitCode(1)),
            SnapshotState::Completed(CommandStatus::ExitCode(0)),
        )
    );
    assert_eq!(
        SnapshotState::Completed(CommandStatus::Finished),
        reconcile_observed_state(
            SnapshotState::Completed(CommandStatus::Finished),
            SnapshotState::Running,
        )
    );
    assert_eq!(
        SnapshotState::Stopped(None),
        reconcile_observed_state(
            SnapshotState::Stopped(None),
            SnapshotState::Completed(CommandStatus::ExitCode(0)),
        )
    );
}
