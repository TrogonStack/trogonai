use trogonai_harness_types::TurnId;

use super::*;

fn candidates() -> Candidates {
    Candidates {
        mutation_pin_start: Some(32),
        assistant_tail_start: Some(16),
        tool_turn_floors: vec![
            ToolTurnFloor {
                turn: TurnId::new(4),
                start_byte: 48,
            },
            ToolTurnFloor {
                turn: TurnId::new(6),
                start_byte: 24,
            },
        ],
    }
}

#[test]
fn the_earliest_boundary_is_the_one_that_holds() {
    assert_eq!(
        State::new().finality_floor(&candidates(), TurnId::new(4), Some(40)),
        Some(16),
        "every later boundary is inside the part the earliest one already holds"
    );
}

#[test]
fn a_turn_that_has_finished_no_longer_holds_its_output_back() {
    let candidates = Candidates {
        mutation_pin_start: None,
        assistant_tail_start: None,
        tool_turn_floors: vec![ToolTurnFloor {
            turn: TurnId::new(4),
            start_byte: 8,
        }],
    };

    assert_eq!(State::new().finality_floor(&candidates, TurnId::new(4), None), None);
    assert_eq!(
        State::new().finality_floor(&candidates, TurnId::new(3), None),
        Some(8),
        "a turn one short of the watermark has not finished"
    );
}

#[test]
fn a_tail_nobody_will_rewrite_is_not_a_boundary() {
    let candidates = Candidates {
        mutation_pin_start: None,
        assistant_tail_start: Some(12),
        tool_turn_floors: vec![ToolTurnFloor {
            turn: TurnId::new(4),
            start_byte: 8,
        }],
    };

    assert_eq!(
        State::new()
            .with_assistant_tail_writable(false)
            .finality_floor(&candidates, TurnId::new(4), None),
        None
    );
}

#[test]
fn a_surface_that_never_rewrites_releases_everything() {
    let candidates = Candidates {
        mutation_pin_start: Some(1),
        assistant_tail_start: Some(2),
        tool_turn_floors: vec![ToolTurnFloor {
            turn: TurnId::new(9),
            start_byte: 3,
        }],
    };
    let state = State {
        policy: Policy::AppendOnly,
        assistant_tail_writable: true,
    };

    assert_eq!(
        state.finality_floor(&candidates, TurnId::new(0), Some(3)),
        None,
        "output nothing can rewrite has no boundary to find"
    );
}

#[test]
fn a_replaceable_region_holds_its_own_bytes_back() {
    assert_eq!(
        State::new().finality_floor(&Candidates::default(), TurnId::new(0), Some(7)),
        Some(7)
    );
}

#[test]
fn changing_the_tail_answer_leaves_the_old_state_alone() {
    let open = State::new();
    let closed = open.with_assistant_tail_writable(false);

    assert!(open.assistant_tail_writable);
    assert!(!closed.assistant_tail_writable);
    assert!(closed.with_assistant_tail_writable(true).assistant_tail_writable);
}
