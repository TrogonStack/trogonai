use super::*;

fn item_rows() -> [ItemRow; 3] {
    [
        ItemRow {
            entry: EntryId::new(10),
            row: 0,
        },
        ItemRow {
            entry: EntryId::new(20),
            row: 4,
        },
        ItemRow {
            entry: EntryId::new(30),
            row: 10,
        },
    ]
}

#[test]
fn every_viewer_transition_is_the_one_the_contract_makes() {
    let cases = [
        (Depth::Inline, Event::Toggle, Depth::Full),
        (Depth::Full, Event::Toggle, Depth::Inline),
        (Depth::Inline, Event::Left, Depth::Inline),
        (Depth::Full, Event::Left, Depth::Full),
        (Depth::Inline, Event::Right, Depth::Inline),
        (Depth::Full, Event::Right, Depth::Full),
    ];

    for (from, event, expected) in cases {
        assert_eq!(
            from.transition(event),
            expected,
            "{from:?} on {event:?} should reach {expected:?}"
        );
    }
}

#[test]
fn scrolling_past_either_end_stops_there() {
    let at_start = State {
        scroll_rows: 1,
        ..State::new()
    }
    .scroll(ScrollDirection::Up, 3);
    assert_eq!(at_start.scroll_rows, 0);
    assert!(
        !at_start.follow_tail,
        "a person who scrolled is a person who is no longer following"
    );

    let at_end = State {
        scroll_rows: u32::MAX - 1,
        ..State::new()
    }
    .scroll(ScrollDirection::Down, 3);
    assert_eq!(at_end.scroll_rows, u32::MAX);
}

#[test]
fn a_position_inside_an_entry_cannot_reach_past_it() {
    let rows = [
        ItemRow {
            entry: EntryId::new(10),
            row: 1,
        },
        ItemRow {
            entry: EntryId::new(30),
            row: 8,
        },
    ];

    let clamped = State {
        scroll_rows: 4,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(10)),
        bookmark_intra_row: 99,
        bookmark_pending: true,
        ..State::new()
    }
    .select_visual_offset(14, 4, &rows);

    assert_eq!(
        clamped.offset, 7,
        "entry 10 ends where entry 30 starts, so its last row is 7"
    );
}

#[test]
fn an_entry_that_is_gone_restores_to_the_one_next_to_it() {
    let rows = [
        ItemRow {
            entry: EntryId::new(10),
            row: 1,
        },
        ItemRow {
            entry: EntryId::new(30),
            row: 8,
        },
    ];

    let neighbour = State {
        scroll_rows: 4,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(20)),
        bookmark_pending: true,
        ..State::new()
    }
    .select_visual_offset(14, 4, &rows);
    assert_eq!(neighbour.offset, 1, "the entry before it is what is left");
    assert_eq!(neighbour.state.bookmark_entry, Some(EntryId::new(10)));

    let following = State {
        scroll_rows: 4,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(5)),
        bookmark_intra_row: 1,
        bookmark_pending: true,
        ..State::new()
    }
    .select_visual_offset(14, 4, &rows);
    assert_eq!(
        following.offset, 2,
        "nothing precedes entry 5, so the entry after it answers"
    );
    assert_eq!(following.state.bookmark_entry, Some(EntryId::new(10)));
}

#[test]
fn a_pending_position_with_no_rows_at_all_falls_back_to_the_offset() {
    let selection = State {
        scroll_rows: 3,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(20)),
        bookmark_pending: true,
        ..State::new()
    }
    .select_visual_offset(20, 5, &[]);

    assert_eq!(selection.offset, 3);
    assert_eq!(
        selection.state.bookmark_entry,
        Some(EntryId::new(20)),
        "with no rows to look at there is nothing to correct the memory with"
    );
}

#[test]
fn an_anchor_is_honoured_once_and_then_forgotten() {
    let anchored = State {
        depth: Depth::Full,
        follow_tail: false,
        ..State::new()
    }
    .capture_anchor(Some(EntryId::new(30)));
    assert!(anchored.anchor_pending);

    let shown = anchored.select_visual_offset(20, 5, &item_rows());
    assert_eq!(shown.offset, 10);
    assert!(!shown.state.anchor_pending);
    assert_eq!(shown.state.anchor_entry, Some(EntryId::new(30)));

    let again = shown.state.select_visual_offset(20, 5, &item_rows());
    assert_eq!(again.offset, 10, "an honoured anchor stops moving the window");
}

#[test]
fn an_anchor_nothing_answers_for_leaves_the_window_alone() {
    let anchored = State {
        depth: Depth::Full,
        scroll_rows: 2,
        follow_tail: false,
        ..State::new()
    }
    .capture_anchor(None);

    assert!(!anchored.anchor_pending);
    assert_eq!(anchored.select_visual_offset(20, 5, &item_rows()).offset, 2);
}

#[test]
fn retargeting_an_anchor_does_not_ask_for_it_again() {
    let retargeted = State::new()
        .capture_anchor(Some(EntryId::new(10)))
        .select_visual_offset(20, 5, &item_rows())
        .state
        .retarget_anchor(EntryId::new(30));

    assert_eq!(retargeted.anchor_entry, Some(EntryId::new(30)));
    assert!(
        !retargeted.anchor_pending,
        "retargeting says where the anchor is, not that the view owes it"
    );
}

#[test]
fn a_rewrap_at_a_new_width_owes_the_person_their_position_back() {
    let narrower = State {
        depth: Depth::Full,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(20)),
        bookmark_intra_row: 1,
        ..State::new()
    }
    .prepare_projection(80)
    .prepare_projection(40);

    assert!(narrower.bookmark_pending);
    assert_eq!(narrower.projection_cols, Some(40));

    let unchanged = State {
        depth: Depth::Full,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(20)),
        ..State::new()
    }
    .prepare_projection(80)
    .prepare_projection(80);
    assert!(!unchanged.bookmark_pending, "the same width wrapped the same rows");
}

#[test]
fn closing_the_view_forgets_everything_it_was_holding() {
    let closed = State {
        depth: Depth::Full,
        scroll_rows: 9,
        follow_tail: false,
        anchor_entry: Some(EntryId::new(10)),
        anchor_pending: true,
        bookmark_entry: Some(EntryId::new(20)),
        bookmark_intra_row: 3,
        bookmark_pending: true,
        projection_cols: Some(80),
        projection_total_rows: Some(40),
    }
    .with_depth(Depth::Inline);

    assert_eq!(closed, State::new());
}

#[test]
fn asking_for_the_depth_it_is_already_at_changes_nothing() {
    let held = State {
        depth: Depth::Full,
        scroll_rows: 9,
        follow_tail: false,
        bookmark_entry: Some(EntryId::new(20)),
        bookmark_intra_row: 3,
        ..State::new()
    };

    assert_eq!(held.with_depth(Depth::Full), held);
}

#[test]
fn opening_from_the_inline_transcript_starts_at_the_tail() {
    let opened = State {
        scroll_rows: 9,
        follow_tail: false,
        anchor_entry: Some(EntryId::new(10)),
        anchor_pending: true,
        ..State::new()
    }
    .with_depth(Depth::Full);

    assert_eq!(opened.depth, Depth::Full);
    assert_eq!(opened.scroll_rows, 0);
    assert!(opened.follow_tail);
    assert_eq!(
        opened.anchor_entry,
        Some(EntryId::new(10)),
        "the anchor stays available to retarget"
    );
    assert!(
        !opened.anchor_pending,
        "a normal open is not a request to jump somewhere"
    );
}

#[test]
fn the_entry_at_the_top_is_remembered_whatever_chose_the_offset() {
    let followed = State::new()
        .with_depth(Depth::Full)
        .select_visual_offset(20, 5, &item_rows());

    assert_eq!(followed.offset, 15);
    assert_eq!(
        followed.state.bookmark_entry,
        Some(EntryId::new(30)),
        "row 15 is inside entry 30, which starts at row 10"
    );
    assert_eq!(followed.state.bookmark_intra_row, 5);
}

#[test]
fn a_window_taller_than_the_transcript_starts_at_the_first_row() {
    let selection = State::new()
        .with_depth(Depth::Full)
        .select_visual_offset(3, 40, &item_rows());

    assert_eq!(selection.offset, 0);
    assert!(selection.state.follow_tail);
}
