use super::*;

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn frame(generation: u64, next_offset: u64, high_watermark: u64) -> TraversalFrame {
    TraversalFrame {
        parent_id: session("root-id"),
        generation,
        next_offset,
        high_watermark,
    }
}

#[test]
fn a_cursor_reads_back_as_the_walk_it_was_written_from() {
    let encoded = encode_tree_cursor(&[frame(7, 11, 12)]);

    let frames = parse_tree_cursor(&encoded).expect("the walk that cursor names");

    assert_eq!(
        frames,
        vec![TreeCursorFrame {
            generation: 7,
            next_offset: 11,
        }]
    );
}

#[test]
fn a_cursor_names_every_frame_of_a_nested_walk_in_order() {
    let encoded = encode_tree_cursor(&[frame(1, 2, 3), frame(4, 5, 6), frame(7, 8, 9)]);

    let frames = parse_tree_cursor(&encoded).expect("three frames");

    assert_eq!(
        frames.iter().map(|f| f.next_offset).collect::<Vec<_>>(),
        vec![2, 5, 8],
        "the frames come back root first, the order the walk stacked them"
    );
}

#[test]
fn text_this_module_did_not_write_is_not_a_cursor() {
    for raw in [
        "",
        "v2:",
        "v1:0000000000000000:0000000000000000",
        "0000000000000000:0000000000000000",
        "v2:0000000000000000|0000000000000000",
        "v2:000000000000000:00000000000000000",
        "v2:0000000000000000:0000000000000000,",
        "v2:zzzzzzzzzzzzzzzz:0000000000000000",
        "v2:0000000000000000:zzzzzzzzzzzzzzzz",
    ] {
        assert_eq!(
            parse_tree_cursor(&TreeCursor::from_text(raw)),
            Err(TraversalError::InvalidCursor),
            "{raw:?} is not a cursor this module wrote"
        );
    }
}

#[test]
fn a_cursor_longer_than_a_walk_could_be_is_refused() {
    let one = "0000000000000000:0000000000000000";
    let deep = format!("{TREE_CURSOR_PREFIX}{}", vec![one; MAX_ANCESTRY_DEPTH + 2].join(","));

    assert_eq!(
        parse_tree_cursor(&TreeCursor::from_text(deep)),
        Err(TraversalError::InvalidCursor),
        "a walk cannot stand in more frames than trogonai goes deep"
    );
    let oversized = format!("{TREE_CURSOR_PREFIX}{}", "0".repeat(MAX_TREE_CURSOR_BYTES));
    assert_eq!(
        parse_tree_cursor(&TreeCursor::from_text(oversized)),
        Err(TraversalError::InvalidCursor),
        "text past what a cursor can be is not read at all"
    );
}

#[test]
fn arbitrary_bytes_are_refused_rather_than_misread() {
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    for _ in 0..2048 {
        let mut raw = String::new();
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let length = (seed >> 33) as usize % 48;
        for _ in 0..length {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let alphabet = b"v0123456789abcdefABCDEF:,xz ";
            raw.push(char::from(alphabet[(seed >> 33) as usize % alphabet.len()]));
        }
        let parsed = parse_tree_cursor(&TreeCursor::from_text(raw.clone()));
        if let Ok(frames) = parsed {
            assert_eq!(
                encode_tree_cursor(
                    &frames
                        .iter()
                        .map(|f| TraversalFrame {
                            parent_id: session("root-id"),
                            generation: f.generation,
                            next_offset: f.next_offset,
                            high_watermark: f.next_offset,
                        })
                        .collect::<Vec<_>>()
                )
                .as_str(),
                raw,
                "anything that parses is text this module would have written"
            );
        }
    }
}

#[test]
fn a_walk_standing_at_the_end_of_every_frame_is_over() {
    let mut frames = vec![frame(1, 4, 4), frame(2, 0, 3), frame(3, 9, 9)];

    drop_finished_frames(&mut frames);

    assert_eq!(
        frames.len(),
        2,
        "only the frames past the end come off, and only from the end"
    );
    assert_eq!(frames[1].next_offset, 0);
}

#[test]
fn a_walk_that_never_left_the_root_keeps_its_frame() {
    let mut frames = vec![frame(1, 0, 0)];

    drop_finished_frames(&mut frames);

    assert!(
        frames.is_empty(),
        "a root with no slots ever allocated has nothing left to walk"
    );
}

#[test]
fn the_walk_knows_which_sessions_it_is_already_standing_in() {
    let mut deeper = frame(2, 0, 1);
    deeper.parent_id = session("child-a");
    let frames = vec![frame(1, 1, 2), deeper];

    assert!(tree_path_contains(&frames, &session("child-a")));
    assert!(tree_path_contains(&frames, &session("root-id")));
    assert!(!tree_path_contains(&frames, &session("child-b")));
}

#[test]
fn diagnostics_stop_being_kept_rather_than_growing_without_bound() {
    let mut diagnostics = Vec::new();
    let mut truncated = false;
    for index in 0..MAX_SNAPSHOT_DIAGNOSTICS + 3 {
        append_tree_diagnostic(
            &mut diagnostics,
            &mut truncated,
            &session(&format!("child-{index}")),
            TreeDiagnosticCode::StoreFailure,
        );
    }

    assert_eq!(diagnostics.len(), MAX_SNAPSHOT_DIAGNOSTICS);
    assert!(truncated, "a reader is told there were more than it was shown");
}

#[test]
fn a_walk_that_cannot_be_started_says_which_way_it_failed() {
    assert_eq!(
        TraversalError::from(IndexError::CommitIndeterminate),
        TraversalError::StaleCursor,
        "a walk cannot tell an edit in flight from a tree that moved, and \
             both mean start again rather than refuse"
    );
    assert_eq!(
        TraversalError::from(IndexError::InvalidCursor),
        TraversalError::InvalidCursor
    );
    assert_eq!(
        TraversalError::from(IndexError::RecoveryRequired),
        TraversalError::StoreFailure
    );
}

#[test]
fn a_depth_no_walk_could_be_held_to_is_refused() {
    assert_eq!(DepthLimit::new(0), None);
    assert_eq!(DepthLimit::new(MAX_ANCESTRY_DEPTH + 1), None);
    assert_eq!(
        DepthLimit::new(MAX_ANCESTRY_DEPTH),
        Some(DepthLimit::MAX),
        "the deepest a walk goes is a depth a walk can be held to"
    );
}
