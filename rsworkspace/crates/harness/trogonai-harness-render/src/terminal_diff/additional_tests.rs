use super::*;

fn partial(accepted_bytes: usize) -> FrameSinkWriteResult {
    FrameSinkWriteResult::Partial {
        accepted_bytes,
        error: "test frame write failure".to_owned(),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[test]
fn authoritative_shadow_clone_retains_the_normal_buffer_during_an_alternate_screen() {
    let mut previous = Grid::new(12, 3).expect("grid");
    previous.feed(b"normal\x1b[?1049halternate").expect("feed");
    let mut cloned = clone_authoritative_shadow(&previous, 12, 3).expect("clone");
    cloned.feed(b"\x1b[?1049l").expect("restore");
    let mut row = String::new();
    cloned.row_text_trimmed(1, &mut row);
    assert_eq!(row, "normal");
}

#[test]
fn recovery_byte_variants_match_the_terminal_contract() {
    assert_eq!(
        recovery_bytes(false, false),
        b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?7l\x1b[?25h"
    );
    assert_eq!(
        recovery_bytes(true, false),
        b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?2026l\x1b[?7l\x1b[?25h"
    );
    assert_eq!(recovery_bytes(false, true), b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?25h");
    assert_eq!(
        recovery_bytes(true, true),
        b"\x18\x1b]8;;\x1b\\\x1b[0m\x1b[?2026l\x1b[?25h"
    );
}

#[test]
fn recovery_clears_stranded_autowrap_and_parser_state() {
    let mut csi = Grid::new(8, 4).expect("grid");
    csi.set_defer_sync_updates(false);
    csi.feed(b"\x1b[?2026h\x1b[2;").expect("partial CSI");
    csi.feed(recovery_bytes(true, true)).expect("cleanup");
    assert!(authoritative_shadow_has_steady_state(&csi, true, true));

    let mut osc = Grid::new(8, 4).expect("grid");
    osc.set_defer_sync_updates(false);
    osc.feed(b"\x1b]8;;https://bad.example").expect("partial OSC");
    osc.feed(recovery_bytes(false, true)).expect("cleanup");
    osc.feed(b"plain").expect("plain");
    assert_eq!(osc.cell_at(1, 1).expect("cell").style.hyperlink_id, 0);
}

#[test]
fn checked_cleanup_closes_hyperlinks_and_resets_presentation() {
    let mut shadow = Grid::new(8, 4).expect("grid");
    shadow.set_defer_sync_updates(false);
    shadow
        .feed(b"\x1b]8;;https://example.com\x1b\\\x1b[31mlinked")
        .expect("linked");
    shadow.feed(recovery_bytes(false, true)).expect("cleanup");
    shadow.feed(b"\x1b[2;1Hplain").expect("plain");
    let plain = shadow.cell_at(2, 1).expect("cell");
    assert_eq!(plain.style.hyperlink_id, 0);
    assert_eq!(plain.style, trogonai_harness_terminal::engine::Style::default());
}

#[test]
fn accepted_scroll_counting_simulates_each_accepted_prefix() {
    let previous = Grid::new(8, 4).expect("grid");
    let wire = b"\x1b[4;1H\n\nbody";
    let movement_end = b"\x1b[4;1H".len();
    for (accepted, expected) in [(movement_end, 0), (movement_end + 1, 1), (wire.len(), 2)] {
        let attribution =
            attribute_accepted_terminal_scroll_rows(&previous, 8, 4, wire, accepted, FrameMovementSegments::default())
                .expect("attribution");
        assert_eq!(attribution.total_scroll_rows(), expected);
    }
}

#[test]
fn frame_scroll_attribution_rejects_repaint_tail_scroll_rows() {
    let previous = Grid::new(8, 4).expect("grid");
    assert!(matches!(
        validate_frame_scroll_attribution(
            &previous,
            8,
            4,
            b"\x1b[4;1H\n",
            FrameMovementSegments::default(),
            TerminalMovementRows {
                planned_scroll_rows: 0,
                materialized_scroll_rows: 0,
                alignment_scroll_rows: 0,
                expected_scroll_rows: 0,
            },
        ),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
}

#[test]
fn terminal_movement_materializes_document_rows_before_alignment_scroll() {
    let previous = Grid::new(8, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: b"new1\r\nnew2\r\nnew3\r\n".to_vec(),
        start_row: 3,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 3, 8, 4).expect("movement");
    let mut terminal = previous.clone();
    let mut stats = trogonai_harness_terminal::engine::FeedStats::default();
    terminal.feed_with_stats(&movement.bytes, &mut stats).expect("feed");
    assert_eq!(stats.scroll_rows, 3);
    assert_eq!(movement.scroll_rows.materialized_scroll_rows, 2);
    assert_eq!(movement.scroll_rows.alignment_scroll_rows, 1);
    assert!(find_bytes(&movement.bytes, &append.bytes).is_some());
}

#[test]
fn terminal_movement_records_document_range_relative_to_frame_prefix() {
    let previous = Grid::new(8, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: b"next\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
    let range = movement.document_append_wire_range(9);
    assert_eq!(range.start, 9 + movement.document_append_start);
    assert_eq!(range.end, 9 + movement.document_append_end);
    assert!(!range.committed(range.start));
    assert!(range.interrupted(range.start + 1));
    assert!(range.committed(range.end));
    assert!(!range.interrupted(range.end));
}

#[test]
fn terminal_movement_uses_display_width_for_decomposed_text() {
    let previous = Grid::new(4, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: "e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}".as_bytes().to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 1, 4, 4).expect("movement");
    assert_eq!(movement.scroll_rows.materialized_scroll_rows, 1);
    assert_eq!(movement.scroll_rows.alignment_scroll_rows, 0);
}

#[test]
fn terminal_movement_clears_stale_rows_and_preserves_an_occupied_exact_width_endpoint() {
    for (start_col, initial, expected) in [
        (7, b"\x1b[3;1Hprefix--\x1b[4;1Hfooter--".as_slice(), "prefix"),
        (8, b"\x1b[3;1H12345678\x1b[4;1Hfooter--".as_slice(), "12345678"),
    ] {
        let mut previous = Grid::new(8, 4).expect("grid");
        previous.feed(initial).expect("feed");
        let append = FrameDocumentAppend {
            bytes: b"\r\nnext\r\n".to_vec(),
            start_row: 3,
            start_col,
            ..FrameDocumentAppend::default()
        };
        let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
        let mut row = String::new();
        movement.post_movement.row_text_trimmed(2, &mut row);
        assert_eq!(row, expected);
        row.clear();
        movement.post_movement.row_text_trimmed(3, &mut row);
        assert_eq!(row, "next");
    }
}

#[test]
fn terminal_movement_rejects_rows_beyond_plan_and_target_geometry() {
    let previous = Grid::new(8, 4).expect("grid");
    let too_many = FrameDocumentAppend {
        bytes: b"one\r\ntwo\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    assert!(matches!(
        prepare_terminal_movement(&previous, &too_many, 1, 8, 4),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
    let outside = FrameDocumentAppend {
        bytes: b"row\r\n".to_vec(),
        start_row: 5,
        ..FrameDocumentAppend::default()
    };
    assert!(matches!(
        prepare_terminal_movement(&previous, &outside, 0, 8, 4),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
}

#[test]
fn prepared_movement_rejects_stale_metadata_and_wrong_complete_attribution() {
    let previous = Grid::new(8, 4).expect("grid");
    let movement = prepare_terminal_movement(&previous, &FrameDocumentAppend::default(), 0, 8, 4).expect("movement");
    assert!(matches!(
        movement.validate_for_commit(
            &previous,
            7,
            4,
            0,
            0,
            FrameTerminalTransition::None,
            FrameReset::None,
            false
        ),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
    let scrolled = prepare_terminal_movement(&previous, &FrameDocumentAppend::default(), 1, 8, 4).expect("movement");
    assert!(matches!(
        scrolled.validate_complete_write(10, 10, FrameScrollAttribution::default()),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
}

#[test]
fn reset_replay_permits_empty_append_and_starts_from_blank_rows() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[3;1HSTALE").expect("feed");
    let append = FrameDocumentAppend {
        reset_replay: true,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 0, 8, 4).expect("movement");
    assert_eq!(movement.scroll_rows.materialized_scroll_rows, 0);
    assert_eq!(movement.scroll_rows.alignment_scroll_rows, 0);
    for row_index in 1..=movement.post_movement.rows() {
        let mut row = String::new();
        movement.post_movement.row_text_trimmed(row_index, &mut row);
        assert!(!row.contains("STALE"));
    }
}

#[test]
fn accepted_frame_write_derives_scroll_and_append_state_from_prefix() {
    let previous = Grid::new(8, 4).expect("grid");
    let prefix = b"\x1b[?25l";
    let append_scroll = b"\x1b[4;1H\n";
    let mut wire = prefix.to_vec();
    wire.extend_from_slice(append_scroll);
    wire.extend_from_slice(b"append");
    let range = DocumentAppendWireRange {
        start: prefix.len(),
        end: wire.len(),
    };
    for (accepted, rows, committed, interrupted) in [
        (prefix.len(), 0, false, false),
        (prefix.len() + append_scroll.len(), 1, false, true),
        (wire.len(), 1, true, false),
    ] {
        let sink_result = if accepted == wire.len() {
            FrameSinkWriteResult::Complete
        } else {
            partial(accepted)
        };
        let result = accepted_frame_write(
            &previous,
            8,
            4,
            &wire,
            &sink_result,
            range,
            FrameMovementSegments::default(),
            None,
        )
        .expect("accepted write");
        assert_eq!(result.applied_scroll_rows, rows);
        assert_eq!(result.document_append_committed, committed);
        assert_eq!(result.document_append_interrupted, interrupted);
    }
}

#[test]
fn accepted_frame_write_attributes_partial_scroll_to_movement_segments() {
    let previous = Grid::new(8, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: b"doc\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 2, 8, 4).expect("movement");
    let prefix = b"\x1b[?25l";
    let mut wire = prefix.to_vec();
    wire.extend_from_slice(&movement.bytes);
    wire.extend_from_slice(b"\x1b[2;1H\x1b[2K");
    let segments = FrameMovementSegments::from_prepared_movement(prefix.len(), &movement);
    let range = movement.document_append_wire_range(prefix.len());
    let after_document = accepted_frame_write(
        &previous,
        8,
        4,
        &wire,
        &partial(prefix.len() + movement.segments.document_append.end),
        range,
        segments,
        None,
    )
    .expect("document prefix");
    assert_eq!(after_document.applied_scroll_rows, 1);
    assert_eq!(after_document.scroll_attribution.document_append_scroll_rows, 1);
    assert_eq!(after_document.scroll_attribution.alignment_scroll_rows, 0);
    let after_alignment = accepted_frame_write(
        &previous,
        8,
        4,
        &wire,
        &partial(prefix.len() + movement.bytes.len()),
        range,
        segments,
        None,
    )
    .expect("alignment prefix");
    assert_eq!(after_alignment.applied_scroll_rows, 2);
    assert_eq!(after_alignment.scroll_attribution.neutral_scroll_rows(), 0);
}

#[test]
fn repair_accepted_scroll_resizes_atomically_and_preserves_autowrap() {
    let mut shrink = Grid::new(8, 4).expect("grid");
    shrink.set_defer_sync_updates(false);
    shrink.feed(b"\x1b[?7l").expect("autowrap off");
    shrink.feed(b"\x1b[1;1Hone\x1b[2;1Htwo\x1b[3;1Hthree").expect("feed");
    repair_accepted_scroll(&mut shrink, 8, 3, 1).expect("repair");
    assert_eq!(shrink.rows(), 3);
    assert_eq!(shrink.cell_at(1, 1).expect("cell").codepoint, 't');
    assert!(!autowrap(&shrink));

    let mut grow = Grid::new(8, 3).expect("grid");
    grow.set_defer_sync_updates(false);
    grow.feed(b"\x1b[1;1Hone\x1b[2;1Htwo").expect("feed");
    repair_accepted_scroll(&mut grow, 8, 5, 1).expect("repair");
    assert_eq!(grow.rows(), 5);
    assert!(autowrap(&grow));
}
