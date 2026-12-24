use trogonai_harness_types::{CommittedFileKind, CommittedFileLine, DiffStat, ToolCallId, TurnId};

use super::*;

#[test]
fn a_marked_block_says_which_block_it_is_at_both_ends() {
    let wrapped = wrap_with_markers(DiffBlockId::new(7), b"hello\n");
    assert_eq!(wrapped, b"\x1b]9050;7\x07hello\n\x1b]9051;7\x07");
    assert_eq!(marked_diff_block_id(&wrapped), Some(DiffBlockId::new(7)));
}

#[test]
fn a_block_is_not_closed_by_a_marker_naming_another_block() {
    assert_eq!(marked_diff_block_id(b"\x1b]9050;7\x07body"), None);
    assert_eq!(marked_diff_block_id(b"\x1b]9050;7\x07body\x1b]9051;8\x07"), None);
    assert_eq!(marked_diff_block_id(b"\x1b]9050;7\x07body\x1b]9051;07\x07"), None);
    assert_eq!(marked_diff_block_id(b"plain output"), None);
}

#[test]
fn a_persisted_edit_renders_from_the_rows_it_recorded() {
    let payload = format_persisted_change_payload(
        &CommittedFilePresentation::new(
            "existing.md",
            CommittedFileKind::Edited,
            vec![CommittedFileLine::addition(1, "changed")],
            DiffStat {
                additions: 1,
                deletions: 0,
            },
        ),
        &FormatStyles::default(),
    )
    .expect("a payload");

    assert!(contains(&payload.preview, b"changed"));
    assert_eq!(payload.additions, 1);
    assert_eq!(payload.deletions, 0);
    assert!(payload.full.is_none());
}

#[test]
fn a_captured_snapshot_is_what_makes_the_whole_change_renderable() {
    let mut presentation = CommittedFilePresentation::new(
        "existing.md",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::addition(1, "after")],
        DiffStat {
            additions: 1,
            deletions: 1,
        },
    );
    presentation.previous_content = Some(CommittedFileContent::inline("before\n"));
    presentation.after_content = Some(CommittedFileContent::inline("after\n"));
    presentation.lifecycle_id = Some(ToolLifecycleId::new(
        TurnId::new(3),
        ToolCallId::new("call_one").expect("a call id"),
    ));

    let payload = format_persisted_change_payload(&presentation, &FormatStyles::default()).expect("a payload");
    let full = payload.full.expect("a whole change");

    assert!(contains(full.content(), b"after"));
    assert!(contains(full.content(), b"before"));
    assert_eq!(full.lifecycle_id().turn, TurnId::new(3));
}

#[test]
fn a_snapshot_of_only_one_side_renders_nothing_whole() {
    let mut presentation = CommittedFilePresentation::new(
        "existing.md",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::addition(1, "after")],
        DiffStat {
            additions: 1,
            deletions: 0,
        },
    );
    presentation.after_content = Some(CommittedFileContent::inline("after\n"));

    let payload = format_persisted_change_payload(&presentation, &FormatStyles::default()).expect("a payload");
    assert!(payload.full.is_none());
}

#[test]
fn a_change_larger_than_its_totals_can_report_is_refused() {
    let overflowing = PreviewSummary {
        additions: usize::MAX,
        deletions: 0,
        truncated: true,
    };
    let refused = format_change_payload(
        &[PreviewRow::Addition {
            new_line: Some(1),
            text: "one",
        }],
        overflowing,
        None,
        None,
        &FormatStyles::default(),
    );
    assert_eq!(refused, Err(DiffStatOverflowError));
}

#[test]
fn a_review_counts_the_lines_it_does_not_draw() {
    let before = (1..=40).map(|index| format!("line{index}\n")).collect::<String>();
    let after = before.replace("line1\n", "changed\n");
    let review = FileReview::new(before.as_bytes(), after.as_bytes()).expect("a review");
    let viewport = review.viewport(0, review.row_count());

    let rendered = format_review_rows(viewport.rows(), &FormatStyles::default());
    assert!(contains(&rendered, "unchanged lines ⋯".as_bytes()));
    assert!(contains(&rendered, b"changed"));
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn rendered(diff: &[DiffLine<'_>], styles: &FormatStyles<'_>) -> String {
    String::from_utf8(format_unified(diff, styles)).expect("the rows are text")
}

fn repeated_lines(prefix: &str, count: usize) -> Vec<u8> {
    let mut text = String::new();
    for index in 1..=count {
        text.push_str(&format!("{prefix}{index}\n"));
    }
    text.into_bytes()
}

fn preview(old_text: &[u8], new_text: &[u8], options: &PreviewOptions) -> BoundedDiffProjection {
    build_bounded_preview(old_text, new_text, options).expect("the preview fits its budget")
}

fn row_texts(projection: &BoundedDiffProjection) -> Vec<&str> {
    projection.lines().iter().map(PreviewRow::text).collect()
}

fn row_ops(projection: &BoundedDiffProjection) -> Vec<PreviewOp> {
    projection.lines().iter().map(PreviewRow::op).collect()
}

#[test]
fn identical_inputs_produce_only_equal_rows() {
    let diff = compute(b"a\nb\nc\n", b"a\nb\nc\n");

    assert_eq!(diff.len(), 3);
    assert!(diff.iter().all(|line| line.op() == LineOp::Equal));
    assert_eq!(Stats::of(&diff), Stats::default());
}

#[test]
fn an_inserted_line_keeps_the_lines_around_it_equal() {
    let diff = compute(b"a\nb\n", b"a\nX\nb\n");

    assert_eq!(diff.len(), 3);
    assert_eq!(diff[0].op(), LineOp::Equal);
    assert_eq!(
        diff[1],
        DiffLine::Added {
            new_num: Some(2),
            text: b"X",
        }
    );
    assert_eq!(diff[2].op(), LineOp::Equal);
    assert_eq!(
        Stats::of(&diff),
        Stats {
            additions: 1,
            deletions: 0,
        }
    );
}

#[test]
fn a_deleted_line_carries_only_its_old_number() {
    let diff = compute(b"a\nb\nc\n", b"a\nc\n");

    assert_eq!(diff.len(), 3);
    assert_eq!(
        diff[1],
        DiffLine::Removed {
            old_num: Some(2),
            text: b"b",
        }
    );
    assert_eq!(diff[1].new_num(), None);
    assert_eq!(diff[1].display_num(), Some(2));
    assert_eq!(
        Stats::of(&diff),
        Stats {
            additions: 0,
            deletions: 1,
        }
    );
}

#[test]
fn a_replaced_line_is_one_removal_and_one_addition() {
    let diff = compute(b"a\nold\nc\n", b"a\nnew\nc\n");

    assert_eq!(diff.len(), 4);
    assert_eq!(
        Stats::of(&diff),
        Stats {
            additions: 1,
            deletions: 1,
        }
    );
    let texts: Vec<&[u8]> = diff.iter().map(DiffLine::text).collect();
    assert_eq!(texts, vec![&b"a"[..], &b"old"[..], &b"new"[..], &b"c"[..]]);
    assert_eq!(diff[1].op(), LineOp::Remove);
    assert_eq!(diff[2].op(), LineOp::Add);
}

#[test]
fn a_trailing_newline_is_a_change_with_a_line_of_its_own() {
    let removed = compute(b"a\n", b"a");
    assert_eq!(
        Stats::of(&removed),
        Stats {
            additions: 0,
            deletions: 1,
        }
    );
    assert_eq!(removed[1].op(), LineOp::Remove);
    assert_eq!(removed[1].text(), TRAILING_NEWLINE_REMOVED_MARKER);

    let added = compute(b"a", b"a\n");
    assert_eq!(
        Stats::of(&added),
        Stats {
            additions: 1,
            deletions: 0,
        }
    );
    assert_eq!(added[1].op(), LineOp::Add);
    assert_eq!(added[1].text(), TRAILING_NEWLINE_ADDED_MARKER);
}

#[test]
fn an_empty_side_is_not_a_trailing_newline_change() {
    assert_eq!(trailing_newline_change(b"", b"a\n"), None);
    assert_eq!(trailing_newline_change(b"a\n", b""), None);
    assert_eq!(trailing_newline_change(b"a\n", b"b\n"), None);
    assert_eq!(trailing_newline_change(b"a\n", b"b"), Some(TrailingNewline::Removed));
}

#[test]
fn a_trailing_newline_marker_belongs_to_exactly_one_side() {
    let removed = TrailingNewline::Removed;
    assert_eq!(removed.marker(), TRAILING_NEWLINE_REMOVED_MARKER);
    assert!(removed.is_on_old_side());
    assert_eq!(removed.marker_for_side(true), Some(TRAILING_NEWLINE_REMOVED_MARKER));
    assert_eq!(removed.marker_for_side(false), None);

    let added = TrailingNewline::Added;
    assert_eq!(added.marker(), TRAILING_NEWLINE_ADDED_MARKER);
    assert!(!added.is_on_old_side());
    assert_eq!(added.marker_for_side(false), Some(TRAILING_NEWLINE_ADDED_MARKER));
    assert_eq!(added.marker_for_side(true), None);
}

#[test]
fn creating_a_file_is_every_line_added() {
    let diff = compute(b"", b"first\nsecond\n");

    assert_eq!(diff.len(), 2);
    assert_eq!(
        diff[0],
        DiffLine::Added {
            new_num: Some(1),
            text: b"first",
        }
    );
    assert_eq!(
        diff[1],
        DiffLine::Added {
            new_num: Some(2),
            text: b"second",
        }
    );
    assert_eq!(
        Stats::of(&diff),
        Stats {
            additions: 2,
            deletions: 0,
        }
    );
}

#[test]
fn line_numbers_count_each_side_separately() {
    let diff = compute(b"a\nb\nc\n", b"a\nX\nb\nc\n");

    assert_eq!(diff.len(), 4);
    let numbers: Vec<(Option<u32>, Option<u32>)> = diff.iter().map(|line| (line.old_num(), line.new_num())).collect();
    assert_eq!(
        numbers,
        vec![
            (Some(1), Some(1)),
            (None, Some(2)),
            (Some(2), Some(3)),
            (Some(3), Some(4)),
        ]
    );
}

#[test]
fn a_line_without_a_final_newline_is_still_a_line() {
    let texts = |text: &'static [u8]| -> Vec<&[u8]> { forward_lines(text).map(|line| line.text).collect() };

    assert_eq!(texts(b"a\nb"), vec![&b"a"[..], &b"b"[..]]);
    assert_eq!(texts(b"a\n"), vec![&b"a"[..]]);
    assert_eq!(texts(b"\n"), vec![&b""[..]]);
    assert!(texts(b"").is_empty());
    assert_eq!(texts(b"a\n\n"), vec![&b"a"[..], &b""[..]]);
}

#[test]
fn a_line_count_agrees_with_the_lines_there_are() {
    for text in [
        &b""[..],
        &b"\n"[..],
        &b"a"[..],
        &b"a\n"[..],
        &b"a\n\n"[..],
        &b"a\nb"[..],
    ] {
        assert_eq!(count_text_lines(text), forward_lines(text).count(), "counting {text:?}");
    }
}

#[test]
fn lines_read_backwards_keep_their_numbers() {
    let text = b"a\nb\nc";
    let numbered: Vec<(usize, &[u8])> = reverse_lines(text, count_text_lines(text))
        .map(|line| (line.number, line.text))
        .collect();

    assert_eq!(numbered, vec![(3, &b"c"[..]), (2, &b"b"[..]), (1, &b"a"[..])]);
}

#[test]
fn changed_rows_carry_their_sign() {
    let diff = compute(b"a\nold\nc\n", b"a\nnew\nc\n");
    let out = rendered(&diff, &FormatStyles::default());

    assert!(out.contains("+ new"));
    assert!(out.contains("- old"));
}

#[test]
fn an_accent_covers_the_number_and_sign_but_not_the_text() {
    let diff = compute(b"a\nold\nc\n", b"a\nnew\nc\n");
    let styles = FormatStyles::default().with_marker_accents("[G]", "[R]");
    let out = rendered(&diff, &styles);

    assert!(out.contains("[G]2 +"));
    assert!(out.contains("[R]2 -"));
    assert!(out.contains("+\x1b[38;5;252m new"));
    assert!(out.contains("-\x1b[38;5;252m old"));
    assert!(!out.contains("[G]2 + new"));
}

#[test]
fn an_empty_accent_leaves_the_row_in_one_color() {
    let diff = compute(b"a\nold\nc\n", b"a\nnew\nc\n");
    let styles = FormatStyles::default().with_marker_accents("", "");

    assert_eq!(
        format_unified(&diff, &styles),
        format_unified(&diff, &FormatStyles::default())
    );
}

#[test]
fn a_trailing_newline_change_renders_as_a_row() {
    let diff = compute(b"a\n", b"a");
    let out = rendered(&diff, &FormatStyles::default());

    assert!(out.contains("- (trailing newline removed)"));
}

#[test]
fn the_gutter_is_as_wide_as_the_largest_number_shown() {
    let old_text = repeated_lines("line", 12);
    let mut new_text = old_text.clone();
    new_text.extend_from_slice(b"extra\n");

    let diff = compute(&old_text, &new_text);
    let out = rendered(&diff, &FormatStyles::default());

    assert!(out.contains("13 + extra"));
}

#[test]
fn only_changed_hunks_and_their_context_are_shown() {
    let mut old_text = Vec::new();
    let mut new_text = Vec::new();
    for index in 1..=20 {
        if index == 10 {
            old_text.extend_from_slice(b"old-line-10\n");
            new_text.extend_from_slice(b"new-line-10\n");
        } else {
            old_text.extend_from_slice(b"same\n");
            new_text.extend_from_slice(b"same\n");
        }
    }

    let diff = compute(&old_text, &new_text);
    let out = rendered(&diff, &FormatStyles::default());

    assert!(out.contains("+ new-line-10"));
    assert!(out.contains("- old-line-10"));
    assert!(!out.contains(" 1   same"));
    assert!(!out.contains("20   same"));
}

#[test]
fn the_gutter_holds_one_number_not_two() {
    let diff = compute(b"a\nold\nc\n", b"a\nnew\nc\n");
    let out = rendered(&diff, &FormatStyles::default());

    assert!(!out.contains("1 1 "));
}

#[test]
fn separated_hunks_are_divided_by_an_elision_row() {
    let mut old_text = Vec::new();
    let mut new_text = Vec::new();
    for index in 1..=16 {
        match index {
            3 => {
                old_text.extend_from_slice(b"old-line-3\n");
                new_text.extend_from_slice(b"new-line-3\n");
            }
            14 => {
                old_text.extend_from_slice(b"old-line-14\n");
                new_text.extend_from_slice(b"new-line-14\n");
            }
            _ => {
                old_text.extend_from_slice(b"same\n");
                new_text.extend_from_slice(b"same\n");
            }
        }
    }

    let diff = compute(&old_text, &new_text);
    let out = rendered(&diff, &FormatStyles::default());

    assert!(out.contains('⋯'));
    assert!(out.contains("+ new-line-3"));
}

#[test]
fn the_rendering_stops_after_six_rows_with_an_elision() {
    let old_text = repeated_lines("old-", 12);
    let new_text = repeated_lines("new-", 12);
    let diff = compute(&old_text, &new_text);
    let out = rendered(&diff, &FormatStyles::default());

    assert_eq!(out.lines().count(), MAX_DISPLAY_LINES + 1);
    assert!(out.lines().next_back().is_some_and(|row| row.contains('⋯')));
}

#[test]
fn an_empty_diff_renders_nothing() {
    assert!(format_unified(&[], &FormatStyles::default()).is_empty());
    let unchanged = compute(b"a\nb\n", b"a\nb\n");
    assert!(format_unified(&unchanged, &FormatStyles::default()).is_empty());
}

#[test]
fn a_digit_count_covers_the_whole_range() {
    assert_eq!(decimal_digits(0), 1);
    assert_eq!(decimal_digits(9), 1);
    assert_eq!(decimal_digits(10), 2);
    assert_eq!(decimal_digits(999), 3);
    assert_eq!(decimal_digits(u32::MAX), 10);
}

#[test]
fn an_elision_row_carries_no_number_and_no_sign() {
    let styles = FormatStyles::default();
    let mut out = Vec::new();
    append_elision_row(&mut out, 3, &styles);

    assert_eq!(
        String::from_utf8(out).expect("the row is text"),
        format!(
            "{}  │       ⋯{}\n",
            styles.line_style(PreviewOp::Elision),
            styles.reset()
        )
    );
    assert_eq!(line_sign(PreviewOp::Elision), b' ');
    assert_eq!(styles.marker_accent(PreviewOp::Elision), None);
}

#[test]
fn a_ceiling_of_zero_is_not_a_ceiling() {
    assert_eq!(
        PreviewOptions::default().with_max_lines(0),
        Err(InvalidPreviewOptionsError)
    );
    assert_eq!(
        PreviewOptions::default().with_max_lines(MAX_PREVIEW_LINES + 1),
        Err(InvalidPreviewOptionsError)
    );
    assert_eq!(
        PreviewOptions::default().with_computation_bounds(1, 0),
        Err(InvalidPreviewOptionsError)
    );
    assert_eq!(
        PreviewOptions::default().with_encoded_budgets(0, 1),
        Err(InvalidPreviewOptionsError)
    );

    let options = PreviewOptions::default()
        .with_max_lines(3)
        .expect("three rows is within the ceiling");
    assert_eq!(options.max_lines(), 3);
    assert_eq!(options.max_indexed_lines(), CANONICAL_MAX_INDEXED_LINES);
    assert_eq!(options.max_encoded_line_bytes(), MAX_ENCODED_LINE_BYTES);
}

#[test]
fn an_unchanged_file_previews_as_a_notice() {
    let projection = preview(b"same\n", b"same\n", &PreviewOptions::default());

    assert_eq!(row_ops(&projection), vec![PreviewOp::Notice]);
    assert_eq!(row_texts(&projection), vec!["No changes"]);
    assert_eq!(projection.additions(), 0);
    assert_eq!(projection.deletions(), 0);
    assert!(!projection.truncated());
}

#[test]
fn a_previewed_row_keeps_the_number_the_diff_gave_it() {
    let projection = preview(
        b"alpha\nold\nomega\n",
        b"alpha\nnew\nomega\n",
        &PreviewOptions::default(),
    );

    assert_eq!(
        projection.lines(),
        &[
            PreviewRow::Context {
                old_line: Some(1),
                new_line: Some(1),
                text: "alpha".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(2),
                text: "old".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "new".to_owned(),
            },
            PreviewRow::Context {
                old_line: Some(3),
                new_line: Some(3),
                text: "omega".to_owned(),
            },
        ]
    );
    assert!(!projection.truncated());
}

#[test]
fn one_hunk_is_shown_between_the_lines_that_surround_it() {
    let projection = preview(
        b"alpha\nbefore\nomega\n",
        b"alpha\nafter\nomega\n",
        &PreviewOptions::default(),
    );

    assert_eq!(
        row_ops(&projection),
        vec![
            PreviewOp::Context,
            PreviewOp::Deletion,
            PreviewOp::Addition,
            PreviewOp::Context,
        ]
    );
}

#[test]
fn a_hunk_at_the_top_of_a_file_has_only_the_line_after_it() {
    let projection = preview(b"before\nomega\n", b"after\nomega\n", &PreviewOptions::default());

    assert_eq!(
        row_ops(&projection),
        vec![PreviewOp::Deletion, PreviewOp::Addition, PreviewOp::Context]
    );
    assert_eq!(row_texts(&projection), vec!["before", "after", "omega"]);
}

#[test]
fn a_lone_context_slot_is_left_unused_rather_than_spent_on_one_side() {
    let options = PreviewOptions::default()
        .with_max_lines(3)
        .expect("three rows is within the ceiling");
    let projection = preview(b"alpha\nbefore\nomega\n", b"alpha\nafter\nomega\n", &options);

    assert_eq!(row_ops(&projection), vec![PreviewOp::Deletion, PreviewOp::Addition]);
    assert!(!projection.truncated());
}

#[test]
fn two_hunks_are_shown_without_context_around_either() {
    let projection = preview(
        b"one\nalpha\ntwo\nomega\nthree\n",
        b"one\nbeta\ntwo\npsi\nthree\n",
        &PreviewOptions::default(),
    );

    assert_eq!(
        row_ops(&projection),
        vec![
            PreviewOp::Deletion,
            PreviewOp::Addition,
            PreviewOp::Deletion,
            PreviewOp::Addition,
        ]
    );
    assert_eq!(row_texts(&projection), vec!["alpha", "beta", "omega", "psi"]);
}

#[test]
fn a_change_larger_than_the_preview_keeps_its_head_and_its_tail() {
    let projection = preview(
        &repeated_lines("old-", 5),
        &repeated_lines("new-", 5),
        &PreviewOptions::default(),
    );

    assert_eq!(projection.lines().len(), MAX_PREVIEW_LINES);
    assert!(projection.truncated());
    assert_eq!(projection.additions(), 5);
    assert_eq!(projection.deletions(), 5);

    let elisions: Vec<&str> = projection
        .lines()
        .iter()
        .filter(|row| row.op() == PreviewOp::Elision)
        .map(PreviewRow::text)
        .collect();
    assert_eq!(elisions, vec!["⋯ +3 -2 omitted"]);
}

#[test]
fn an_elision_only_counts_the_side_that_lost_rows() {
    let created = preview(b"", &repeated_lines("line-", 7), &PreviewOptions::default());
    assert_eq!(created.additions(), 7);
    assert_eq!(created.deletions(), 0);
    assert!(created.truncated());
    assert!(row_texts(&created).contains(&"⋯ +2 omitted"));

    let emptied = preview(&repeated_lines("line-", 7), b"", &PreviewOptions::default());
    assert_eq!(emptied.deletions(), 7);
    assert_eq!(emptied.additions(), 0);
    assert!(row_texts(&emptied).contains(&"⋯ -2 omitted"));
}

#[test]
fn an_elision_says_nothing_was_omitted_when_nothing_was() {
    assert_eq!(format_elision_text(2, 3), "⋯ +2 -3 omitted");
    assert_eq!(format_elision_text(2, 0), "⋯ +2 omitted");
    assert_eq!(format_elision_text(0, 3), "⋯ -3 omitted");
    assert_eq!(format_elision_text(0, 0), "⋯ -0 omitted");
}

#[test]
fn a_file_too_large_to_compare_is_still_previewed() {
    let old_text = repeated_lines("", 1_001);
    let mut new_text = old_text.clone();
    new_text.extend_from_slice(b"tail\n");

    let projection = preview(&old_text, &new_text, &PreviewOptions::default());
    assert_eq!(projection.additions(), 1);
    assert_eq!(projection.deletions(), 0);
    assert_eq!(row_texts(&projection), vec!["tail"]);

    let huge = repeated_lines("", 20_000);
    let mut grown = huge.clone();
    grown.extend_from_slice(b"tail\n");
    let projection = preview(&huge, &grown, &PreviewOptions::default());
    assert_eq!(projection.additions(), 1);
    assert_eq!(projection.deletions(), 0);
}

#[test]
fn the_fallback_keeps_the_lines_the_two_files_do_not_share() {
    let options = PreviewOptions::default()
        .with_computation_bounds(1, 1)
        .expect("one cell is within the ceiling");
    let projection = preview(b"same\nold-a\nold-b\nlast\n", b"same\nnew-a\nlast\n", &options);

    assert_eq!(
        projection.lines(),
        &[
            PreviewRow::Deletion {
                old_line: Some(2),
                text: "old-a".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(3),
                text: "old-b".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "new-a".to_owned(),
            },
        ]
    );
    assert_eq!(projection.deletions(), 2);
    assert_eq!(projection.additions(), 1);
    assert!(!projection.truncated());
}

#[test]
fn the_fallback_shows_no_context_at_all() {
    let options = PreviewOptions::default()
        .with_computation_bounds(1, 1)
        .expect("one cell is within the ceiling");
    let projection = preview(b"head\nold\ntail\n", b"head\nnew\ntail\n", &options);

    assert!(!row_ops(&projection).contains(&PreviewOp::Context));
    assert_eq!(row_texts(&projection), vec!["old", "new"]);
}

#[test]
fn a_trailing_newline_change_survives_the_preview() {
    let projection = preview(b"alpha\nbeta\n", b"alpha\nbeta", &PreviewOptions::default());

    assert_eq!(
        projection.lines(),
        &[
            PreviewRow::Context {
                old_line: Some(2),
                new_line: Some(2),
                text: "beta".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(3),
                text: "(trailing newline removed)".to_owned(),
            },
        ]
    );
    assert_eq!(projection.deletions(), 1);
}

#[test]
fn a_trailing_newline_change_survives_the_fallback() {
    let options = PreviewOptions::default()
        .with_computation_bounds(1, 1)
        .expect("one cell is within the ceiling");
    let projection = preview(b"alpha\nbeta\n", b"alpha\nbeta", &options);

    assert_eq!(
        projection.lines(),
        &[PreviewRow::Deletion {
            old_line: Some(3),
            text: "(trailing newline removed)".to_owned(),
        }]
    );
    assert_eq!(projection.deletions(), 1);
    assert_eq!(projection.additions(), 0);
}

#[test]
fn a_previewed_row_cannot_carry_an_escape_sequence() {
    let projection = preview(b"", b"\x1b[31mred\x1b[0m\n", &PreviewOptions::default());

    let text = row_texts(&projection).join("");
    assert!(text.contains("\\x1b"));
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\n'));
}

#[test]
fn a_row_is_cut_to_its_own_budget_and_to_the_previews() {
    let options = PreviewOptions::default()
        .with_encoded_budgets(8, 12)
        .expect("the budgets are within the ceilings");
    let projection = preview(b"", b"aaaaaaaaaaaa\nbbbbbbbbbbbb\n", &options);

    assert!(projection.truncated());
    let encoded: usize = projection.lines().iter().map(|row| row.text().len()).sum();
    assert!(encoded <= 12, "the rows take {encoded} bytes together");
    assert!(projection.lines().iter().all(|row| row.text().len() <= 8));
}

#[test]
fn cutting_a_rows_bytes_does_not_invent_an_elision() {
    let options = PreviewOptions::default()
        .with_encoded_budgets(8, 12)
        .expect("the budgets are within the ceilings");
    let projection = preview(b"", b"aaaaaaaaaaaaaaaa\n", &options);

    assert_eq!(row_ops(&projection), vec![PreviewOp::Addition]);
    assert!(projection.truncated());
}

#[test]
fn a_plan_splits_what_it_keeps_between_the_head_and_the_tail() {
    let plan = SelectionPlan::new(0, MAX_PREVIEW_LINES);
    assert_eq!(plan.output_count, 1);
    assert!(!plan.truncated);

    let plan = SelectionPlan::new(4, MAX_PREVIEW_LINES);
    assert_eq!(plan.output_count, 4);
    assert_eq!(plan.head_count, 4);
    assert_eq!(plan.tail_count, 0);
    assert!(!plan.truncated);

    let plan = SelectionPlan::new(10, MAX_PREVIEW_LINES);
    assert_eq!(plan.output_count, MAX_PREVIEW_LINES);
    assert_eq!(plan.head_count, 3);
    assert_eq!(plan.tail_count, 2);
    assert!(plan.truncated);
    assert_eq!(plan.slot(2), Some(2));
    assert_eq!(plan.slot(3), None);
    assert_eq!(plan.slot(7), None);
    assert_eq!(plan.slot(8), Some(4));
    assert_eq!(plan.slot(9), Some(5));
}

#[test]
fn a_row_holds_only_the_numbers_its_role_has_a_place_for() {
    let context: SelectedLine<'_> = PreviewRow::Context {
        old_line: Some(1),
        new_line: Some(2),
        text: b"same",
    };
    assert_eq!(context.old_line(), Some(1));
    assert_eq!(context.new_line(), Some(2));

    let addition: SelectedLine<'_> = PreviewRow::Addition {
        new_line: Some(2),
        text: b"added",
    };
    assert_eq!(addition.old_line(), None);
    assert_eq!(addition.new_line(), Some(2));
    assert_eq!(addition.bytes(), b"added");

    let deletion: SelectedLine<'_> = PreviewRow::Deletion {
        old_line: Some(4),
        text: b"gone",
    };
    assert_eq!(deletion.old_line(), Some(4));
    assert_eq!(deletion.new_line(), None);

    let elision: SelectedLine<'_> = PreviewRow::Elision { text: b"" };
    assert_eq!(elision.old_line(), None);
    assert_eq!(elision.new_line(), None);

    let projected = addition.with_text("added".to_owned());
    assert_eq!(projected.op(), PreviewOp::Addition);
    assert_eq!(projected.new_line(), Some(2));
    assert_eq!(projected.text(), "added");
}

#[test]
fn a_complete_preview_is_reviewed_row_for_row() {
    let lines = [
        PreviewRow::Context {
            old_line: Some(1),
            new_line: Some(1),
            text: "kept",
        },
        PreviewRow::Deletion {
            old_line: Some(2),
            text: "removed",
        },
        PreviewRow::Addition {
            new_line: Some(2),
            text: "added",
        },
    ];
    let summary = PreviewSummary {
        additions: 1,
        deletions: 1,
        truncated: false,
    };
    let preview = FileChangePreview::new(a_path(), lines.to_vec(), summary).expect("preview");
    let review = FileReview::from_preview(&preview).expect("a complete preview is reviewable");
    assert_eq!((review.additions(), review.deletions()), (1, 1));
    let rows = review.viewport(0, 10);
    assert_eq!(rows.total_rows(), 3);
    assert!(matches!(
        rows.rows(),
        [
            ReviewRow::Context { text: b"kept", .. },
            ReviewRow::Deletion { text: b"removed", .. },
            ReviewRow::Addition { text: b"added", .. },
        ]
    ));
}

#[test]
fn a_preview_that_left_anything_out_is_not_reviewed() {
    let lines = [PreviewRow::Addition {
        new_line: Some(1),
        text: "added",
    }];
    let truncated = PreviewSummary {
        additions: 3,
        deletions: 0,
        truncated: true,
    };
    let preview = FileChangePreview::new(a_path(), lines.to_vec(), truncated).expect("truncated preview");
    assert!(FileReview::from_preview(&preview).is_none());
    let elided = [
        PreviewRow::Addition {
            new_line: Some(1),
            text: "added",
        },
        PreviewRow::Elision { text: "…" },
    ];
    let summary = PreviewSummary {
        additions: 1,
        deletions: 0,
        truncated: false,
    };
    let preview = FileChangePreview::new(a_path(), elided.to_vec(), summary).expect("elided preview");
    assert!(FileReview::from_preview(&preview).is_none());
}

fn a_path() -> PreviewPath<&'static str> {
    PreviewPath::new("src/main.rs", 4, false).expect("the path and its basename agree")
}

#[test]
fn a_path_is_checked_against_the_offset_of_its_own_basename() {
    let path = a_path();
    assert_eq!(path.as_str(), "src/main.rs");
    assert_eq!(path.basename_start(), 4);
    assert!(!path.source_truncated());

    assert_eq!(
        PreviewPath::new("", 0, false),
        Err(PreviewValidationError::InvalidPathMetadata)
    );
    assert_eq!(
        PreviewPath::new("src", 3, false),
        Err(PreviewValidationError::InvalidPathMetadata)
    );

    let long = "a".repeat(MAX_ENCODED_PATH_BYTES + 1);
    assert_eq!(
        PreviewPath::new(&long, 0, false),
        Err(PreviewValidationError::PathTooLong)
    );
}

#[test]
fn a_preview_of_a_change_needs_a_row_of_the_change() {
    let lines = [PreviewRow::Addition {
        new_line: Some(1),
        text: "added",
    }];
    let summary = PreviewSummary {
        additions: 1,
        deletions: 0,
        truncated: false,
    };
    let preview = FileChangePreview::new(a_path(), lines.to_vec(), summary).expect("one addition is one row");
    assert_eq!(preview.lines().len(), 1);
    assert_eq!(preview.summary(), summary);
    assert_eq!(preview.path().as_str(), "src/main.rs");

    let notice = [PreviewRow::Notice { text: "No changes" }];
    assert_eq!(
        FileChangePreview::new(a_path(), notice.to_vec(), summary),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
    assert_eq!(
        FileChangePreview::new(a_path(), lines.to_vec(), PreviewSummary::default()),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
}

#[test]
fn a_preview_of_no_change_is_exactly_one_notice() {
    let notice = [PreviewRow::Notice { text: "No changes" }];
    assert!(FileChangePreview::new(a_path(), notice.to_vec(), PreviewSummary::default()).is_ok());

    let two = [
        PreviewRow::Notice { text: "No changes" },
        PreviewRow::Notice { text: "No changes" },
    ];
    assert_eq!(
        FileChangePreview::new(a_path(), two.to_vec(), PreviewSummary::default()),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
}

#[test]
fn a_preview_cannot_show_more_rows_than_the_change_has() {
    let lines = [
        PreviewRow::Addition {
            new_line: Some(1),
            text: "one",
        },
        PreviewRow::Addition {
            new_line: Some(2),
            text: "two",
        },
    ];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            lines.to_vec(),
            PreviewSummary {
                additions: 1,
                deletions: 0,
                truncated: false,
            },
        ),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
}

#[test]
fn a_row_that_must_be_numbered_is() {
    let unnumbered = [PreviewRow::Addition {
        new_line: None,
        text: "added",
    }];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            unnumbered.to_vec(),
            PreviewSummary {
                additions: 1,
                deletions: 0,
                truncated: false,
            },
        ),
        Err(PreviewValidationError::InvalidLineNumbers)
    );

    let half_numbered = [PreviewRow::Context {
        old_line: Some(1),
        new_line: None,
        text: "same",
    }];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            half_numbered.to_vec(),
            PreviewSummary {
                additions: 1,
                deletions: 0,
                truncated: false,
            },
        ),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
}

#[test]
fn a_preview_holds_one_elision_at_most() {
    let lines = [PreviewRow::Elision { text: "⋯" }, PreviewRow::Elision { text: "⋯" }];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            lines.to_vec(),
            PreviewSummary {
                additions: 4,
                deletions: 0,
                truncated: true,
            },
        ),
        Err(PreviewValidationError::InvalidLineNumbers)
    );
}

#[test]
fn a_preview_is_bounded_by_rows_and_by_bytes() {
    let row = PreviewRow::Addition {
        new_line: Some(1),
        text: "added",
    };
    let too_many = vec![row; MAX_PREVIEW_LINES + 1];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            too_many,
            PreviewSummary {
                additions: MAX_PREVIEW_LINES + 1,
                deletions: 0,
                truncated: false,
            },
        ),
        Err(PreviewValidationError::TooManyLines)
    );

    let long = "a".repeat(MAX_ENCODED_LINE_BYTES + 1);
    let one_long_row = [PreviewRow::Addition {
        new_line: Some(1),
        text: long.as_str(),
    }];
    assert_eq!(
        FileChangePreview::new(
            a_path(),
            one_long_row.to_vec(),
            PreviewSummary {
                additions: 1,
                deletions: 0,
                truncated: false,
            },
        ),
        Err(PreviewValidationError::LineTooLong)
    );
}

#[test]
fn a_full_preview_of_full_rows_is_exactly_at_the_ceiling() {
    assert_eq!(
        MAX_PREVIEW_LINES * MAX_ENCODED_LINE_BYTES,
        MAX_ENCODED_PREVIEW_BYTES,
        "the aggregate ceiling is what the row ceiling allows, so a row within its own \
             budget can never put the preview over its"
    );

    let at_ceiling = "a".repeat(MAX_ENCODED_LINE_BYTES);
    let lines: Vec<PreviewLine<'_>> = (1..=MAX_PREVIEW_LINES)
        .map(|number| PreviewRow::Addition {
            new_line: u32::try_from(number).ok(),
            text: at_ceiling.as_str(),
        })
        .collect();

    assert!(
        FileChangePreview::new(
            a_path(),
            lines.to_vec(),
            PreviewSummary {
                additions: MAX_PREVIEW_LINES,
                deletions: 0,
                truncated: false,
            },
        )
        .is_ok()
    );
}

fn numbered_lines(format: impl Fn(usize) -> String, count: usize) -> Vec<u8> {
    let mut text = String::new();
    for number in 1..=count {
        text.push_str(&format(number));
    }
    text.into_bytes()
}

fn review<'t>(old_text: &'t [u8], new_text: &'t [u8]) -> FileReview<'t> {
    FileReview::new(old_text, new_text).expect("the files can be counted")
}

fn review_texts(viewport: &ReviewViewport<'_>) -> Vec<String> {
    viewport
        .rows()
        .iter()
        .map(|row| String::from_utf8(row.text().to_vec()).expect("the rows are text"))
        .collect()
}

#[test]
fn a_review_reaches_every_changed_line() {
    let after = numbered_lines(|number| format!("line {number}\n"), 30);
    let review = review(b"", &after);

    assert_eq!(review.row_count(), 30);
    assert_eq!(review.additions(), 30);
    assert_eq!(review.deletions(), 0);

    let viewport = review.viewport(24, 6);
    assert_eq!(viewport.total_rows(), 30);
    assert_eq!(viewport.rows().len(), 6);
    assert_eq!(viewport.rows()[0].new_line(), Some(25));
    assert_eq!(viewport.rows()[0].text(), b"line 25");
    assert_eq!(viewport.rows()[5].new_line(), Some(30));
    assert_eq!(viewport.rows()[5].text(), b"line 30");
}

#[test]
fn a_review_of_a_file_too_large_to_compare_still_scrolls() {
    let before = numbered_lines(|number| format!("old-{number:04}\n"), 2048);
    let after = numbered_lines(|number| format!("new-{number:04}\n"), 2048);
    let review = review(&before, &after);

    assert_eq!(review.row_count(), 4096);

    let middle = review.viewport(2047, 2);
    assert_eq!(middle.rows()[0].op(), PreviewOp::Deletion);
    assert_eq!(middle.rows()[0].text(), b"old-2048");
    assert_eq!(middle.rows()[1].op(), PreviewOp::Addition);
    assert_eq!(middle.rows()[1].text(), b"new-0001");

    let tail = review.viewport(review.row_count() - 2, 2);
    assert_eq!(review_texts(&tail), vec!["new-2047", "new-2048"]);
}

#[test]
fn a_review_keeps_five_lines_of_context_and_counts_the_rest() {
    let lead = "lead-01\nlead-02\nlead-03\nlead-04\nlead-05\nlead-06\nlead-07\nlead-08\n";
    let middle = "middle-01\nmiddle-02\nmiddle-03\nmiddle-04\nmiddle-05\nmiddle-06\n\
                      middle-07\nmiddle-08\nmiddle-09\nmiddle-10\nmiddle-11\nmiddle-12\n";
    let tail = "tail-01\ntail-02\ntail-03\ntail-04\ntail-05\ntail-06\ntail-07\ntail-08\n";
    let before = format!("{lead}old-one\n{middle}old-two\n{tail}").into_bytes();
    let after = format!("{lead}new-one\n{middle}new-two\n{tail}").into_bytes();

    let review = review(&before, &after);
    assert_eq!(review.row_count(), 27);

    let viewport = review.viewport(0, review.row_count());
    let rows = viewport.rows();
    assert_eq!(rows[0], ReviewRow::Elision { count: 3 });
    assert_eq!(rows[0].text(), b"");

    for (offset, row) in rows[1..=5].iter().copied().enumerate() {
        let number = u32::try_from(offset + 4).expect("the file is short");
        assert_eq!(row.op(), PreviewOp::Context);
        assert_eq!(row.old_line(), Some(number));
        assert_eq!(row.new_line(), Some(number));
    }
    assert_eq!(rows[1].text(), b"lead-04");
    assert_eq!(rows[5].text(), b"lead-08");
    assert_eq!(rows[6].op(), PreviewOp::Deletion);
    assert_eq!(rows[6].text(), b"old-one");
    assert_eq!(rows[7].op(), PreviewOp::Addition);
    assert_eq!(rows[7].text(), b"new-one");

    assert_eq!(rows[8].text(), b"middle-01");
    assert_eq!(rows[12].text(), b"middle-05");
    assert_eq!(rows[13], ReviewRow::Elision { count: 2 });
    assert_eq!(rows[14].text(), b"middle-08");
    assert_eq!(rows[18].text(), b"middle-12");
    assert_eq!(rows[21].text(), b"tail-01");
    assert_eq!(rows[25].text(), b"tail-05");
    assert_eq!(rows[26], ReviewRow::Elision { count: 3 });
}

#[test]
fn a_fallback_review_shows_only_the_context_it_can_prove() {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for number in 1..=1000 {
        let line = format!("line-{number:04}\n");
        before.extend_from_slice(line.as_bytes());
        after.extend_from_slice(line.as_bytes());
        if number == 500 {
            after.extend_from_slice(b"inserted-context-a\ninserted-context-b\n");
        }
    }

    let review = review(&before, &after);
    assert_eq!(review.row_count(), 14);

    let viewport = review.viewport(0, review.row_count());
    let rows = viewport.rows();
    assert_eq!(rows[0], ReviewRow::Elision { count: 495 });
    assert_eq!(rows[1].text(), b"line-0496");
    assert_eq!(rows[5].text(), b"line-0500");
    assert_eq!(rows[6].op(), PreviewOp::Addition);
    assert_eq!(rows[6].new_line(), Some(501));
    assert_eq!(rows[6].text(), b"inserted-context-a");
    assert_eq!(rows[7].op(), PreviewOp::Addition);
    assert_eq!(rows[7].new_line(), Some(502));
    assert_eq!(rows[7].text(), b"inserted-context-b");
    assert_eq!(rows[8].text(), b"line-0501");
    assert_eq!(rows[8].old_line(), Some(501));
    assert_eq!(rows[8].new_line(), Some(503));
    assert_eq!(rows[12].text(), b"line-0505");
    assert_eq!(rows[13], ReviewRow::Elision { count: 495 });
}

#[test]
fn a_review_keeps_a_replacement_and_a_trailing_newline_change() {
    let replacement = review(b"old\n", b"new\n");
    let rows = replacement.viewport(0, replacement.row_count());
    assert_eq!(rows.rows().len(), 2);
    assert_eq!(rows.rows()[0].op(), PreviewOp::Deletion);
    assert_eq!(rows.rows()[0].text(), b"old");
    assert_eq!(rows.rows()[1].op(), PreviewOp::Addition);
    assert_eq!(rows.rows()[1].text(), b"new");

    let newline_change = review(b"a\n", b"a");
    let rows = newline_change.viewport(0, newline_change.row_count());
    assert_eq!(rows.rows().len(), 2);
    assert_eq!(rows.rows()[0].op(), PreviewOp::Context);
    assert_eq!(rows.rows()[0].text(), b"a");
    assert_eq!(rows.rows()[1].op(), PreviewOp::Deletion);
    assert_eq!(rows.rows()[1].text(), TRAILING_NEWLINE_REMOVED_MARKER);
}

#[test]
fn a_review_of_no_change_is_one_notice() {
    let review = review(b"same\n", b"same\n");

    assert_eq!(review.row_count(), 1);
    assert_eq!(review.additions(), 0);
    assert_eq!(review.deletions(), 0);

    let viewport = review.viewport(0, 4);
    assert_eq!(
        viewport.rows(),
        &[ReviewRow::Notice {
            text: b"No content changes"
        }]
    );
    assert_eq!(viewport.total_rows(), 1);
    assert!(review.viewport(1, 4).rows().is_empty());
}

#[test]
fn a_window_past_the_end_of_a_review_is_empty() {
    let review = review(b"old\n", b"new\n");

    assert!(review.viewport(review.row_count(), 10).rows().is_empty());
    assert!(review.viewport(1_000, 10).rows().is_empty());
    assert_eq!(review.viewport(1_000, 10).total_rows(), 2);
    assert!(review.viewport(0, 0).rows().is_empty());
}

#[test]
fn a_run_of_unchanged_lines_costs_one_row_per_line_it_shows() {
    assert_eq!(equal_run_row_count(0), 0);
    assert_eq!(equal_run_row_count(5), 5);
    assert_eq!(equal_run_row_count(6), 6);
    assert_eq!(equal_run_row_count(500), REVIEW_CONTEXT_LINES + 1);
}

#[test]
fn an_elision_row_carries_a_count_and_no_text() {
    let elision: ReviewRow<'_> = ReviewRow::Elision { count: 7 };

    assert_eq!(elision.op(), PreviewOp::Elision);
    assert_eq!(elision.elided(), 7);
    assert_eq!(elision.text(), b"");
    assert_eq!(elision.old_line(), None);
    assert_eq!(elision.new_line(), None);

    let addition: ReviewRow<'_> = ReviewRow::Addition {
        new_line: Some(3),
        text: b"added",
    };
    assert_eq!(addition.elided(), 0);
    assert_eq!(addition.text(), b"added");
}

#[test]
fn a_line_can_be_read_by_its_index() {
    let text = b"first\nsecond\nthird";
    let starts = line_starts(text);
    assert_eq!(starts, vec![0, 6, 13]);

    let read = |index: usize| indexed_text_line(text, &starts, index).map(|line| (line.number, line.text));
    assert_eq!(read(0), Some((1, &b"first"[..])));
    assert_eq!(read(1), Some((2, &b"second"[..])));
    assert_eq!(read(2), Some((3, &b"third"[..])));
    assert_eq!(read(3), None);

    let with_newline = b"only\n";
    let starts = line_starts(with_newline);
    assert_eq!(starts, vec![0]);
    assert_eq!(
        indexed_text_line(with_newline, &starts, 0).map(|line| line.text),
        Some(&b"only"[..])
    );

    assert!(line_starts(b"").is_empty());
    assert_eq!(indexed_text_line(b"", &[], 0), None);
}

#[test]
fn a_preview_path_that_would_drive_the_terminal_is_refused() {
    let refused = PreviewPath::new("src/\u{1b}]52;c;cGF5bG9hZA==\u{7}.rs".to_owned(), 4, false);

    assert_eq!(refused, Err(PreviewValidationError::NotTerminalSafe));
}

#[test]
fn a_preview_row_that_would_drive_the_terminal_is_refused() {
    let path = PreviewPath::new("note.txt".to_owned(), 0, false).expect("a plain path");
    let row = PreviewRow::Addition {
        new_line: Some(1),
        text: "\u{1b}[2Jcleared".to_owned(),
    };
    let summary = PreviewSummary {
        additions: 1,
        deletions: 0,
        truncated: false,
    };

    assert_eq!(
        FileChangePreview::new(path, vec![row], summary).map(|_| ()),
        Err(PreviewValidationError::NotTerminalSafe)
    );
}
