use super::*;

fn fed_grid(cols: u16, rows: u16, bytes: &[u8]) -> Grid {
    let mut grid = Grid::new(cols, rows).expect("a valid grid size");
    grid.feed(bytes).expect("well-formed test bytes");
    grid
}

#[test]
fn integrated_harness_commits_transcript_bytes_through_the_frame_sink() {
    let mut harness = Harness::init(40, 12, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness.shell.append_raw_transcript_entry(b"integrated resize marker\n");

    harness.render_transcript_frame().expect("frame");
    harness.flush().expect("flush");

    assert!(!harness.frame_redraw);
    expect_grid_contains(&harness.vt, "integrated resize marker");
    assert_eq!(harness.last_frame.shadow_state, ShadowCommitState::Committed);
    assert_eq!(harness.last_frame.body_disposition, TestBodyDisposition::Paint);
    assert_eq!(harness.last_frame.body_paints, 1);
    assert!(harness.last_frame.changed_cells > 0);
    assert!(harness.last_frame.transcript_history_floor_respected);
}

#[test]
fn live_resize_preserves_scrollback_and_settled_resize_resets_it() {
    let mut harness = Harness::init(80, 24, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness.shell.append_raw_transcript_entry(b"hello world\n");
    harness.render_transcript_frame().expect("initial frame");
    harness.flush().expect("initial flush");

    let live_start = harness.output_len();
    harness.drive_resize(40, 24, 4, false).expect("live resize");
    assert!(
        !harness
            .emitted_since(live_start)
            .windows(4)
            .any(|bytes| bytes == b"\x1b[3J")
    );
    assert!(harness.shell.render_requests.pending_settled_width_reflow);

    let settled_start = harness.output_len();
    harness.drive_resize(40, 30, 4, true).expect("settled resize");
    assert!(
        harness
            .emitted_since(settled_start)
            .windows(4)
            .any(|bytes| bytes == b"\x1b[3J")
    );
    assert_eq!(harness.shell.viewport.owned_top_row, 1);
    assert_eq!(harness.shell.viewport.viewport_top_row, 1);
    expect_grid_contains(&harness.vt, "hello world");
}

#[test]
fn resize_reflows_retained_entries_instead_of_reusing_cached_rows() {
    let mut harness = Harness::init(80, 24, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness.shell.append_raw_transcript_entry(
        b"this retained line is long enough to wrap only after the terminal becomes narrow\n",
    );
    harness.render_transcript_frame().expect("wide frame");
    harness.flush().expect("wide flush");
    let wide_rows = first_non_empty_rows(&harness.vt).len();

    harness.drive_resize(24, 24, 4, true).expect("narrow frame");
    let narrow_rows = first_non_empty_rows(&harness.vt).len();

    assert!(narrow_rows > wide_rows);
    expect_grid_contains(&harness.vt, "this retained line");
}

#[test]
fn startup_reservation_and_bottom_reservation_bound_the_transcript_area() {
    let mut harness = Harness::init(48, 16, 4).expect("harness");
    harness.init_startup_viewport(14, 5);
    assert!(harness.shell.viewport.viewport_top_row <= 8);
    harness.shell.append_raw_transcript_entry(b"reserved body\n");
    harness
        .render_transcript_frame_with_bottom_reservation(2)
        .expect("reserved frame");
    harness.flush().expect("flush");
    assert!(find_row_containing(&harness.vt, "reserved body") <= 10);
    assert_eq!(harness.last_frame.planned_scroll_rows, 0);
}

#[test]
fn omitted_entry_and_full_projection_use_retained_semantic_entries() {
    let mut harness = Harness::init(48, 16, 4).expect("harness");
    harness.shell.init_viewport(1);
    let keep = harness.shell.append_raw_transcript_entry(b"keep marker\n");
    let omit = harness.shell.append_raw_transcript_entry(b"omit marker\n");
    assert!(keep < omit);
    assert!(harness.prepare_full_transcript_source().is_ok());

    harness
        .render_transcript_frame_omitting_entry(omit)
        .expect("omitted frame");
    harness.flush().expect("flush");
    expect_grid_contains(&harness.vt, "keep marker");
    expect_grid_not_contains(&harness.vt, "omit marker");

    harness.shell.mark_transcript_dirty();
    harness.render_transcript_frame_if_dirty().expect("dirty frame");
    harness.render_footer_frame().expect("footer frame alias");
}

#[test]
fn reconstructive_full_transcript_replay_is_ordered_and_unique() {
    test_reconstructive_full_transcript_replay().expect("reconstructive replay");
}

#[test]
fn layout_for_matches_the_requested_geometry_and_reserves_the_footer() {
    let layout = layout_for(80, 24, 4);
    assert_eq!(layout.cols(), 80);
    assert_eq!(layout.rows(), 24);
    assert_eq!(layout.content_bottom(), 20);
}

#[test]
#[should_panic(expected = "rows must exceed the reserved footer rows")]
fn layout_for_refuses_a_footer_at_least_as_tall_as_the_terminal() {
    layout_for(80, 4, 4);
}

#[test]
fn footer_rows_for_layout_places_the_footer_below_the_content_area() {
    let layout = layout_for(80, 24, 4);
    let footer = footer_rows_for_layout(layout);
    assert_eq!(footer.top, layout.divider_top_row());
    assert_eq!(footer.hint, layout.hint_row());
    assert!(!footer.banner_active);
    assert_eq!(footer.total_rows, layout.rows() - layout.divider_top_row() + 1);
}

#[test]
fn expect_row_prefix_accepts_a_true_prefix_and_rejects_a_false_one() {
    let grid = fed_grid(20, 3, b"hello world");
    expect_row_prefix(&grid, 1, "hello");
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        expect_row_prefix(&grid, 1, "world");
    }));
    assert!(failed.is_err());
}

#[test]
fn expect_grid_contains_and_not_contains_agree_with_the_fed_bytes() {
    let grid = fed_grid(20, 3, b"needle-in-a-row");
    expect_grid_contains(&grid, "needle");
    expect_grid_not_contains(&grid, "absent");
}

#[test]
fn count_grid_occurrences_counts_every_match_not_just_the_first() {
    let grid = fed_grid(20, 3, b"aa\r\naa\r\naa");
    assert_eq!(count_grid_occurrences(&grid, "aa"), 3);
}

#[test]
fn expect_row_empty_and_row_trimmed_equals_see_trailing_blanks_as_empty() {
    let grid = fed_grid(10, 2, b"hi");
    expect_row_trimmed_equals(&grid, 1, "hi");
    expect_row_empty(&grid, 2);
}

#[test]
fn find_row_containing_returns_the_first_matching_row() {
    let grid = fed_grid(20, 3, b"first\r\nsecond\r\nfirst");
    assert_eq!(find_row_containing(&grid, "first"), 1);
}

#[test]
fn grid_contains_matches_trimmed_row_text() {
    let grid = fed_grid(20, 2, b"trimmed-target");
    assert!(grid_contains(&grid, "trimmed-target"));
    assert!(!grid_contains(&grid, "missing"));
}

#[test]
fn expect_marker_background_requires_the_marker_to_carry_the_expected_color() {
    let grid = fed_grid(10, 2, b"\x1b[41mX\x1b[0m plain");
    expect_marker_background(&grid, 'X', Color::Indexed(1));
}

#[test]
#[should_panic(expected = "did not appear on the grid")]
fn expect_marker_background_panics_when_the_marker_never_appears() {
    let grid = fed_grid(10, 2, b"plain text");
    expect_marker_background(&grid, 'X', Color::Default);
}

#[test]
fn find_first_divider_row_after_skips_rows_at_or_before_the_bound() {
    let grid = fed_grid(
        10,
        3,
        "\u{2500}\u{2500}\u{2500}\r\nplain\r\n\u{2500}\u{2500}\u{2500}".as_bytes(),
    );
    assert_eq!(find_first_divider_row_after(&grid, 1), 3);
}

#[test]
fn first_non_empty_rows_skips_blank_rows() {
    let grid = fed_grid(10, 3, b"one\r\n\r\nthree");
    assert_eq!(first_non_empty_rows(&grid), vec![1, 3]);
}

#[test]
fn capture_trimmed_grid_joins_every_row_with_a_newline() {
    let grid = fed_grid(6, 2, b"ab");
    assert_eq!(capture_trimmed_grid(&grid), "ab\n\n");
}

#[test]
fn expect_exactly_one_blank_row_between_requires_exactly_one_gap_row() {
    let grid = fed_grid(10, 4, b"content\r\n\r\nfooter");
    expect_exactly_one_blank_row_between(&grid, 1, 3);
}

#[test]
#[should_panic]
fn expect_exactly_one_blank_row_between_rejects_a_wider_gap() {
    let grid = fed_grid(10, 5, b"content\r\n\r\n\r\nfooter");
    expect_exactly_one_blank_row_between(&grid, 1, 4);
}

#[test]
fn expect_at_least_one_blank_row_between_accepts_a_wider_gap() {
    let grid = fed_grid(10, 5, b"content\r\n\r\n\r\nfooter");
    expect_at_least_one_blank_row_between(&grid, 1, 4);
}

#[test]
fn expect_only_blank_rows_between_requires_every_row_in_the_gap_to_be_blank() {
    let grid = fed_grid(10, 5, b"content\r\n\r\n\r\nfooter");
    expect_only_blank_rows_between(&grid, 1, 4);
}

#[test]
#[should_panic]
fn expect_only_blank_rows_between_rejects_a_non_blank_row_in_the_gap() {
    let grid = fed_grid(10, 5, b"content\r\nstray\r\n\r\nfooter");
    expect_only_blank_rows_between(&grid, 1, 4);
}

#[test]
fn expect_grid_occurrence_count_matches_the_exact_count() {
    let grid = fed_grid(20, 3, b"aa\r\naa\r\naa");
    expect_grid_occurrence_count(&grid, "aa", 3);
}

#[test]
#[should_panic(expected = "expected 'aa' 4 time(s), found 3")]
fn expect_grid_occurrence_count_rejects_a_mismatched_count() {
    let grid = fed_grid(20, 3, b"aa\r\naa\r\naa");
    expect_grid_occurrence_count(&grid, "aa", 4);
}

#[test]
fn build_large_skill_list_fixture_lists_every_visible_and_managed_entry() {
    let fixture = build_large_skill_list_fixture(2);
    assert!(fixture.contains("Visible skills (2):"));
    assert!(fixture.contains("skill-000:"));
    assert!(fixture.contains("skill-001:"));
    assert!(fixture.contains("Managed installs (2):"));
    assert!(fixture.contains("managed-000:"));
    assert!(fixture.contains("managed-001:"));
}

#[test]
fn command_output_styles_carries_no_escape_sequences() {
    let styles = command_output_styles();
    assert_eq!(styles.reset_style, b"");
    assert_eq!(styles.dim_style, b"");
    assert_eq!(styles.red_style, b"");
}

#[test]
fn command_output_ansi_styles_carries_real_sgr_sequences() {
    let styles = command_output_ansi_styles();
    assert_eq!(styles.reset_style, b"\x1b[0m");
    assert_eq!(styles.dim_style, b"\x1b[2m");
    assert_eq!(styles.red_style, b"\x1b[31m");
}

#[test]
fn approval_scrollback_transcript_has_forty_numbered_lines() {
    let lines: Vec<&str> = APPROVAL_SCROLLBACK_TRANSCRIPT.lines().collect();
    assert_eq!(lines.len(), 40);
    assert_eq!(lines[0], "APPROVAL_SCROLLBACK_01");
    assert_eq!(lines[39], "APPROVAL_SCROLLBACK_40");
}

#[test]
fn append_completed_tool_status_records_a_terminal_tool_row() {
    let mut harness = Harness::init(80, 24, 4).expect("harness");
    let entry_id = append_completed_tool_status(&mut harness, "status-label").expect("tool");
    assert!(entry_id > 0);
}

#[test]
fn next_prompt_admission_preserves_committed_history_at_stable_geometry() {
    let mut harness = Harness::init(124, 36, 4).expect("harness");
    check_next_prompt_admission_preserves_committed_history(&mut harness, false).expect("stable geometry");
}

#[test]
fn next_prompt_admission_preserves_committed_history_after_a_settled_resize() {
    let mut harness = Harness::init(124, 36, 4).expect("harness");
    check_next_prompt_admission_preserves_committed_history(&mut harness, true).expect("settled resize");
}

// Recovery debt must clear during the re-anchor frame's geometry rebase,
// without requiring a later settling frame.
#[test]
fn structured_command_output_rewrite_clears_recovery_debt_within_the_re_anchor_frame() {
    let mut harness = Harness::init(80, 12, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness
        .shell
        .append_user_turn_owned(UserTurn::new("give me a table of my system information"));
    for index in 0..18 {
        harness
            .shell
            .append_raw_transcript_entry(format!("SYSTEM OUTPUT {:02}\\n", index + 1).as_bytes());
    }
    let first_assistant = harness.shell.append_assistant_turn_entry();
    for index in 0..24 {
        harness
            .shell
            .lookup_assistant_segments(first_assistant)
            .expect("assistant segments")
            .text
            .extend_from_slice(format!("assistant table row {}\n", index + 1).as_bytes());
    }
    harness.shell.transcript_release = harness.shell.transcript_release.with_assistant_tail_writable(false);

    harness.render_transcript_frame().expect("initial frame");
    harness.flush().expect("initial flush");
    assert_eq!(
        TranscriptCommitDiagnosticState::Stable,
        harness.shell.transcript_commit_diagnostic().state
    );

    let follow_up = (1..=60)
        .map(|index| format!("follow-up retained row {index}\n"))
        .collect::<String>();
    let retained_before = harness.shell.retained_structured_bytes_for_command_output();
    harness.shell.store.max_retained_transcript_bytes = retained_before + follow_up.len() / 2;
    harness.shell.append_assistant_code_block_owned(CodeBlockPayload {
        language: "zig".to_owned(),
        code: "const retained_boundary = true;\n".to_owned(),
    });
    harness.shell.stream_assistant_chunk(follow_up.as_bytes());
    assert!(
        harness.shell.retained_structured_bytes_for_command_output()
            <= harness.shell.store.max_retained_transcript_bytes
    );
    let retained_source = harness.shell.prepare_transcript_source(None);
    assert!(
        !retained_source
            .bytes
            .windows(b"SYSTEM OUTPUT 02".len())
            .any(|bytes| bytes == b"SYSTEM OUTPUT 02")
    );

    harness.render_transcript_frame().expect("re-anchor frame");
    harness.flush().expect("re-anchor flush");
    assert_eq!(0, harness.last_frame.planned_scroll_rows);
    assert_eq!(0, harness.last_frame.unplanned_scroll_rows);
    assert_eq!(
        TranscriptCommitDiagnosticState::Stable,
        harness.shell.transcript_commit_diagnostic().state
    );
    let TranscriptCommitState::Stable(anchor) = &harness.shell.transcript_commit_state else {
        panic!("expected stable transcript");
    };
    assert!(!anchor.normal_buffer_recovery_pending);

    harness.render_transcript_frame().expect("settling frame");
    harness.flush().expect("settling flush");
    assert_eq!(0, harness.last_frame.planned_scroll_rows);
    assert_eq!(0, harness.last_frame.committed_scroll_rows);
    assert_eq!(0, harness.last_frame.unplanned_scroll_rows);
    let TranscriptCommitState::Stable(anchor) = &harness.shell.transcript_commit_state else {
        panic!("expected stable transcript");
    };
    assert!(!anchor.normal_buffer_recovery_pending);
}

#[test]
fn stream_assistant_chunk_does_not_panic_when_retention_compacts_every_committed_entry() {
    let mut harness = Harness::init(80, 12, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness
        .shell
        .append_user_turn_owned(UserTurn::new("give me a table of my system information"));
    for index in 0..18 {
        harness
            .shell
            .append_raw_transcript_entry(format!("SYSTEM OUTPUT {:02}\\n", index + 1).as_bytes());
    }
    let first_assistant = harness.shell.append_assistant_turn_entry();
    for index in 0..24 {
        harness
            .shell
            .lookup_assistant_segments(first_assistant)
            .expect("assistant segments")
            .text
            .extend_from_slice(format!("assistant table row {}\n", index + 1).as_bytes());
    }
    harness.shell.transcript_release = harness.shell.transcript_release.with_assistant_tail_writable(false);

    harness.render_transcript_frame().expect("initial frame");
    harness.flush().expect("initial flush");

    // Cap retention tightly enough that every entry the committed frame
    // above owns compacts out of `retained.command.entries`, while
    // `store.transcript`'s byte cache is still non-empty.
    let follow_up = (1..=60)
        .map(|index| format!("follow-up retained row {index}\n"))
        .collect::<String>();
    let retained_before = harness.shell.retained_structured_bytes_for_command_output();
    harness.shell.store.max_retained_transcript_bytes = retained_before + follow_up.len() / 2;
    harness.shell.append_assistant_code_block_owned(CodeBlockPayload {
        language: "zig".to_owned(),
        code: "const retained_boundary = true;\n".to_owned(),
    });

    harness.shell.stream_assistant_chunk(follow_up.as_bytes());

    assert!(
        harness.shell.retained_structured_bytes_for_command_output()
            <= harness.shell.store.max_retained_transcript_bytes
    );
    harness.render_transcript_frame().expect("frame after retention rebase");
    harness.flush().expect("flush after retention rebase");
    assert_eq!(
        TranscriptCommitDiagnosticState::Stable,
        harness.shell.transcript_commit_diagnostic().state
    );
}

#[test]
fn append_pending_wrap_physical_observer_includes_automatic_eviction() {
    let mut probe = PhysicalHistoryProbe::new(8, 4).expect("probe");
    probe.feed(b"A\r\nB\r\nC\r\n12345678").expect("seed");
    probe.feed(b"X\r\nY\r\nZ\r\nW\r\n").expect("wrap");
    assert_eq!("A\nB\nC\n12345678\nX\n", probe.history);
}

#[test]
fn append_pending_wrap_continuous_recorded_frames_preserve_published_text() {
    let cases = [
        ("12345678", "X\nY\nZ\nW\n", "A\nB\nC\n12345678\n"),
        ("123456", "X\nY\nZ\nW\n", "A\nB\nC\n"),
        ("12345678", "\r\nX\nY\nZ\nW\n", "A\nB\nC\n12345678\n"),
    ];
    for (old, suffix, history) in cases {
        let mut harness = Harness::init(8, 8, 4).expect("harness");
        let mut probe = PhysicalHistoryProbe::new(8, 8).expect("probe");
        harness.shell.init_viewport(1);
        harness.shell.write_transcript_bytes(b"A\nB\nC\n", true);
        harness.shell.write_transcript_bytes(old.as_bytes(), true);
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
        expect_grid_contains(&harness.vt, old);
        assert!(probe.history.is_empty());
        harness.shell.write_transcript_bytes(suffix.as_bytes(), true);
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
        assert_eq!(history, probe.history);
        harness.shell.write_transcript_bytes(b"later\ninput\nproof\n", true);
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
        assert!(probe.history.starts_with(history));
        assert!(!probe.history.contains("1234567X"));
        assert_eq!(ShadowCommitState::Committed, harness.last_frame.shadow_state);
    }
}

#[test]
fn append_pending_wrap_repeated_recorded_continuations_retain_every_old_margin() {
    let mut harness = Harness::init(8, 8, 4).expect("harness");
    let mut probe = PhysicalHistoryProbe::new(8, 8).expect("probe");
    harness.shell.init_viewport(1);
    harness.shell.write_transcript_bytes(b"A\nB\nC\n12345678", true);
    harness.render_transcript_frame().expect("frame");
    capture_physical_frame(&mut harness, &mut probe).expect("capture");
    let segment = "X\nY\nZ\n12345678";
    let published_segment = "X\nY\nZ\n12345678\n";
    let prefix = "A\nB\nC\n12345678\n";
    let expected = format!("{prefix}{}", published_segment.repeat(3));
    for index in 0..4 {
        harness.shell.write_transcript_bytes(segment.as_bytes(), true);
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
        let expected_len = prefix.len() + index * published_segment.len();
        assert_eq!(&expected[..expected_len], &probe.history[..expected_len]);
        assert!(probe.history.starts_with(prefix));
        expect_grid_contains(&harness.vt, "12345678");
    }
}

#[test]
fn append_pending_wrap_bounded_resume_publishes_each_soft_wrapped_row_once() {
    let mut harness = Harness::init(8, 8, 4).expect("harness");
    let mut probe = PhysicalHistoryProbe::new(8, 8).expect("probe");
    harness.shell.init_viewport(1);
    let mut flow = String::new();
    let mut expected = String::new();
    for index in 0..300 {
        let row = format!("{index:0>8}");
        flow.push_str(&row);
        if index < 296 {
            expected.push_str(&row);
            expected.push('\n');
        }
    }
    harness.shell.store.pending_resume_source =
        Some(harness.shell.prepare_full_transcript_viewport_source(flow.into_bytes()));
    let mut frames = 0usize;
    while frames < 10 {
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
        if harness.shell.transcript_commit_diagnostic().state == TranscriptCommitDiagnosticState::Stable {
            break;
        }
        frames += 1;
    }
    assert!(frames > 0 && frames < 10);
    assert_eq!(expected, probe.history);
    expect_grid_contains(&harness.vt, "00000299");
}

#[test]
fn recorded_tool_rows_enter_physical_history_when_viewport_advances() {
    let mut harness = Harness::init(60, 12, 4).expect("harness");
    harness.shell.init_viewport(1);
    harness
        .shell
        .append_raw_transcript_entry_classified("● Wrote receipt.txt\n".as_bytes(), RawEntryClass::ToolStatus);
    harness.shell.append_raw_transcript_entry(b"Saved response\n");
    harness.render_transcript_frame().expect("frame");
    harness.flush().expect("flush");
    expect_grid_contains(&harness.vt, "Wrote receipt.txt");
    expect_grid_contains(&harness.vt, "Saved response");

    let mut committed_rows = 0u16;
    for index in 0..16 {
        harness
            .shell
            .append_raw_transcript_entry(format!("Continuation row {index}\n").as_bytes());
        harness.render_transcript_frame().expect("frame");
        harness.flush().expect("flush");
        committed_rows += harness.last_frame.committed_scroll_rows;
        assert!(harness.last_frame.transcript_history_floor_respected);
    }
    expect_grid_contains(&harness.vt, "Continuation row 15");
    assert!(committed_rows > 0);
    let TranscriptCommitState::Stable(anchor) = &harness.shell.transcript_commit_state else {
        panic!("expected stable transcript");
    };
    assert_eq!(anchor.visual_offset, anchor.history_visual_offset);
}

#[test]
fn assistant_retention_preserves_physical_rows_control() {
    expect_assistant_retention_preserves_history(false).expect("control");
}

#[test]
fn assistant_retention_preserves_physical_rows_after_prefix_removal() {
    expect_assistant_retention_preserves_history(true).expect("prefix removal");
}

#[test]
fn assistant_retention_unpainted_paragraph_prefix_control() {
    expect_unpainted_retention_identity(false).expect("prefix control");
}

#[test]
fn assistant_retention_unpainted_paragraph_reflow_keeps_physical_append_identity() {
    expect_unpainted_retention_identity(true).expect("reflow");
}

#[test]
fn assistant_retention_deleted_soft_wrapped_entry_preserves_the_next_physical_rows() {
    let mut harness = Harness::init(12, 12, 4).expect("harness");
    let mut probe = PhysicalHistoryProbe::new(12, 12).expect("probe");
    harness.shell.init_viewport(1);
    harness
        .shell
        .append_raw_transcript_entry("abcdefghijkl".repeat(10).as_bytes());
    harness
        .shell
        .append_raw_transcript_entry(b"KEEP00000001KEEP00000002KEEP00000003");
    harness.render_transcript_frame().expect("frame");
    capture_physical_frame(&mut harness, &mut probe).expect("capture");
    let old_history = history_visual_offset(&harness.shell);
    assert!(old_history > 0 && old_history < 10);
    harness.shell.store.max_retained_transcript_bytes =
        harness.shell.store.retained_structured_bytes() + b"tail\n".len() - 1;
    harness.shell.stream_assistant_chunk(b"tail\n");
    assert_eq!(old_history, history_visual_offset(&harness.shell));
    harness.render_transcript_frame().expect("frame");
    capture_physical_frame(&mut harness, &mut probe).expect("capture");
    harness.shell.store.max_retained_transcript_bytes = usize::MAX;
    harness.shell.stream_assistant_chunk(&b"next\n".repeat(12));
    for _ in 0..3 {
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
    }
    let grid = capture_trimmed_grid(&harness.vt);
    let full = format!("{}{grid}", probe.history);
    for marker in ["KEEP00000001", "KEEP00000002", "KEEP00000003"] {
        assert_eq!(1, full.matches(marker).count());
    }
}

#[test]
fn assistant_retention_partial_compact_group_preserves_surviving_physical_children() {
    let mut harness = Harness::init(60, 12, 4).expect("harness");
    harness.shell.store.presentation_mode = trogonai_harness_render::retired_settings::PresentationMode::Minimal;
    let mut probe = PhysicalHistoryProbe::new(60, 12).expect("probe");
    harness.shell.init_viewport(1);
    for index in 0..16 {
        harness.shell.append_raw_transcript_entry_classified(
            format!("● CHILD_{index:0>4}\n").as_bytes(),
            RawEntryClass::ToolStatus,
        );
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
    }
    harness.render_transcript_frame().expect("frame");
    capture_physical_frame(&mut harness, &mut probe).expect("capture");
    let initial_grid = capture_trimmed_grid(&harness.vt);
    let initial_full = format!("{}{initial_grid}", probe.history);
    for index in 0..16 {
        let marker = format!("CHILD_{index:0>4}");
        assert_eq!(1, initial_full.matches(&marker).count());
    }
    let history = history_visual_offset(&harness.shell);
    assert!(history > 2 && history < 16, "history={history}");
    let first_id = harness.shell.store.command.entries[0].id();
    harness.shell.store.max_retained_transcript_bytes =
        harness.shell.store.retained_structured_bytes() + b"after\n".len() - 1;
    harness.shell.stream_assistant_chunk(b"after\n");
    assert_ne!(first_id, harness.shell.store.command.entries[0].id());
    assert_eq!(history - 1, history_visual_offset(&harness.shell));
    harness.render_transcript_frame().expect("frame");
    capture_physical_frame(&mut harness, &mut probe).expect("capture");
    harness.shell.store.max_retained_transcript_bytes = usize::MAX;
    harness.shell.stream_assistant_chunk(&b"later\n".repeat(16));
    for _ in 0..3 {
        harness.render_transcript_frame().expect("frame");
        capture_physical_frame(&mut harness, &mut probe).expect("capture");
    }
    let grid = capture_trimmed_grid(&harness.vt);
    let full = format!("{}{grid}", probe.history);
    let mut last = 0usize;
    for index in 0..16 {
        let marker = format!("CHILD_{index:0>4}");
        assert_eq!(1, full.matches(&marker).count());
        let position = full.find(&marker).expect("child marker");
        assert!(position >= last);
        last = position;
    }
}

#[test]
fn assistant_retention_preserves_physical_rows_inside_a_protected_wrapped_entry() {
    for trim_lines in [0usize, 1, 80] {
        let mut harness = Harness::init(60, 24, 4).expect("harness");
        let mut probe = PhysicalHistoryProbe::new(harness.vt.cols(), harness.vt.rows()).expect("probe");
        harness.shell.init_viewport(1);
        harness.frame_redraw = true;
        paint_retention_frame(&mut harness, &mut probe).expect("paint");
        let mut entry_id = 0;
        let mut prefix_bytes = 0usize;
        for id in 0..120 {
            let text = wrapped_retention_row(id);
            if id < trim_lines {
                prefix_bytes += text.len();
            }
            entry_id = harness.shell.stream_assistant_chunk(text.as_bytes());
            paint_retention_frame(&mut harness, &mut probe).expect("paint");
            if id == 0 {
                expect_grid_contains(&harness.vt, "ROW_0000");
            }
        }
        expect_retention_rows(&probe, &harness, 120).expect("initial rows");
        let old_len = harness
            .shell
            .lookup_assistant_segments(entry_id)
            .expect("assistant segments")
            .text
            .len();
        let append = wrapped_retention_row(120);
        harness.shell.store.max_retained_transcript_bytes = old_len + append.len() - prefix_bytes + 1;
        assert_eq!(entry_id, harness.shell.stream_assistant_chunk(append.as_bytes()));
        assert_eq!(
            old_len + append.len() - prefix_bytes,
            harness
                .shell
                .lookup_assistant_segments(entry_id)
                .expect("assistant segments")
                .text
                .len()
        );
        paint_retention_frame(&mut harness, &mut probe).expect("paint");
        expect_retention_rows(&probe, &harness, 121).expect("retained rows");
        expect_grid_contains(&harness.vt, "ROW_0120");
        for id in 121..123 {
            harness
                .shell
                .stream_assistant_chunk(wrapped_retention_row(id).as_bytes());
        }
        paint_retention_frame(&mut harness, &mut probe).expect("paint");
        expect_retention_rows(&probe, &harness, 123).expect("final rows");
    }
}
