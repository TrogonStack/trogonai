use super::{
    BuildCheckpoint, BuildCheckpointError, ByteUnitCursor, LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT,
    UNIT_WINDOW_BYTES, assistant_continuation, footnote_prefix, prose_indent, retention_source_map,
    visible_width_ignoring_ansi, wrap_assistant_text, wrap_literal_command_output, wrap_literal_command_output_prefix,
    wrap_literal_tool_output, wrap_transcript_assistant_text_interruptible,
    wrap_transcript_assistant_text_with_finality_interruptible,
};
use trogonai_harness_text::width;

#[test]
fn wraps_plain_ascii_at_columns() {
    assert_eq!(wrap_assistant_text(b"abcdefghij", 5), b"abcde\nfghij");
}

#[test]
fn keeps_paragraph_words_together_and_avoids_a_final_orphan() {
    assert_eq!(
        wrap_assistant_text(b"alpha beta gamma delta", 16),
        b"alpha beta\ngamma delta"
    );
}

#[test]
fn avoids_an_orphan_after_a_fitting_separator() {
    assert_eq!(wrap_assistant_text(b"aaaa bbbb cccc dddd", 16), b"aaaa bbbb\ncccc dddd");
}

#[test]
fn keeps_word_aware_list_continuations_aligned() {
    let input = b"\x1b[2m\xe2\x80\xa2 \x1b[22malpha beta gamma delta";
    assert_eq!(
        wrap_assistant_text(input, 18),
        b"\x1b[2m\xe2\x80\xa2 \x1b[22malpha beta\n  gamma delta"
    );
}

#[test]
fn repeats_every_styled_nested_blockquote_rule_on_word_aware_continuations() {
    let input = b"\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[1malpha beta gamma delta\x1b[22m";
    assert_eq!(
        wrap_assistant_text(input, 18),
        b"\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[1malpha beta\x1b[0m\n\
              \x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[1mgamma delta\x1b[22m"
    );
}

#[test]
fn repeats_paced_nested_blockquote_rules() {
    let paced_rule = b"\x1b[2m\xe2\x94\x82\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22m";
    let mut input = Vec::new();
    input.extend_from_slice(paced_rule);
    input.extend_from_slice(paced_rule);
    input.extend_from_slice(b"abcdefghijkl");
    let mut expected = Vec::new();
    expected.extend_from_slice(paced_rule);
    expected.extend_from_slice(paced_rule);
    expected.extend_from_slice(b"abcde\n\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22mfghij\n\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22mkl");
    assert_eq!(wrap_assistant_text(&input, 9), expected);
}

#[test]
fn preserves_bold_sgr_across_wrap_boundary() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[1mabcdef\x1b[22m", 3),
        b"\x1b[1mabc\x1b[0m\n\x1b[1mdef\x1b[22m"
    );
}

#[test]
fn preserves_inline_code_foreground_across_wrap_boundary() {
    for (input, expected) in [
        (
            b"\x1b[38;5;245mabcdef\x1b[39m".as_slice(),
            b"\x1b[38;5;245mabc\x1b[0m\n\x1b[38;5;245mdef\x1b[39m".as_slice(),
        ),
        (
            b"\x1b[38;5;247mabcdef\x1b[39m".as_slice(),
            b"\x1b[38;5;247mabc\x1b[0m\n\x1b[38;5;247mdef\x1b[39m".as_slice(),
        ),
    ] {
        assert_eq!(wrap_assistant_text(input, 3), expected);
    }
}

#[test]
fn preserves_heading_underline_across_wrap_boundary() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[1m\x1b[4mabcdef\x1b[24m\x1b[22m", 3),
        b"\x1b[1m\x1b[4mabc\x1b[0m\n\x1b[1m\x1b[4mdef\x1b[24m\x1b[22m"
    );
}

#[test]
fn preserves_an_underlined_osc8_link_across_a_wrap() {
    let input = b"\x1b]8;id=trogonai-1;https://example.com\x1b\\\x1b[4mabcdef\x1b[24m\x1b]8;;\x1b\\ tail";
    assert_eq!(
        wrap_assistant_text(input, 3),
        b"\x1b]8;id=trogonai-1;https://example.com\x1b\\\x1b[4mabc\x1b[0m\x1b]8;;\x1b\\\n\
              \x1b[4m\x1b]8;id=trogonai-1;https://example.com\x1b\\def\x1b[24m\x1b]8;;\x1b\\\ntai\nl"
    );
}

#[test]
fn reopens_an_osc8_link_after_a_word_balanced_wrap() {
    let input = b"\x1b]8;id=trogonai-1;https://example.com\x1b\\\x1b[4malpha beta\x1b[24m\x1b]8;;\x1b\\";
    assert_eq!(
        wrap_assistant_text(input, 6),
        b"\x1b]8;id=trogonai-1;https://example.com\x1b\\\x1b[4malpha\x1b[0m\x1b]8;;\x1b\\\n\
              \x1b[4m\x1b]8;id=trogonai-1;https://example.com\x1b\\beta\x1b[24m\x1b]8;;\x1b\\"
    );
}

#[test]
fn a_link_opening_a_guttered_row_keeps_its_theme_color_across_wraps() {
    let input =
        b"\x1b]8;id=trogonai-1;https://example.com\x1b\\\x1b[38;5;75m\x1b[4malpha beta\x1b[24m\x1b[39m\x1b]8;;\x1b\\";
    let output = wrap_transcript_assistant_text_interruptible::<fn() -> bool>(input, 8, None).expect("wrap");
    assert_eq!(
            output,
            b"  \x1b[4m\x1b[38;5;75m\x1b]8;id=trogonai-1;https://example.com\x1b\\alpha\x1b[0m\x1b]8;;\x1b\\\n  \x1b[4m\x1b[38;5;75m\x1b]8;id=trogonai-1;https://example.com\x1b\\beta\x1b[24m\x1b[39m\x1b]8;;\x1b\\"
        );
}

#[test]
fn honours_hard_newlines_without_extra_reset() {
    assert_eq!(wrap_assistant_text(b"ab\ncd", 10), b"ab\ncd");
}

#[test]
fn zero_columns_returns_empty() {
    assert!(wrap_assistant_text(b"foo", 0).is_empty());
}

#[test]
fn empty_text_returns_empty() {
    assert!(wrap_assistant_text(b"", 80).is_empty());
}

#[test]
fn passes_non_sgr_ansi_through_without_counting_its_width() {
    assert_eq!(wrap_assistant_text(b"a\x1b[Ab", 2), b"a\x1b[Ab");
}

#[test]
fn indents_unordered_list_continuations() {
    let input = b"\x1b[2m\xe2\x80\xa2 \x1b[22mabcdefghijkl";
    assert_eq!(
        wrap_assistant_text(input, 7),
        b"\x1b[2m\xe2\x80\xa2 \x1b[22mabcde\n  fghij\n  kl"
    );
}

#[test]
fn recognizes_paced_list_markers() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m\xe2\x80\xa2\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22mabcdefghij", 7,),
        b"\x1b[2m\xe2\x80\xa2\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22mabcde\n  fghij"
    );
    assert_eq!(
        wrap_assistant_text(
            b"\x1b[2m1\x1b[0m\x1b[2m2\x1b[0m\x1b[2m.\x1b[0m\x1b[2m\x1b[22m abcdefgh",
            10,
        ),
        b"\x1b[2m1\x1b[0m\x1b[2m2\x1b[0m\x1b[2m.\x1b[0m\x1b[2m\x1b[22m abcdef\n    gh"
    );
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m\xe2\x94\x82\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22mabcdefghij", 7,),
        b"\x1b[2m\xe2\x94\x82\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22mabcde\n\x1b[2m\xe2\x94\x82 \x1b[22mfghij"
    );
}

#[test]
fn indents_ordered_and_nested_list_continuations() {
    assert_eq!(
        wrap_assistant_text(b"  \x1b[2m12.\x1b[22m abcdefghij", 10),
        b"  \x1b[2m12.\x1b[22m abcd\n      efgh\n      ij"
    );
    assert_eq!(
        wrap_assistant_text(b"  \x1b[2m\xe2\x80\xa2 \x1b[22mabcdefgh", 8),
        b"  \x1b[2m\xe2\x80\xa2 \x1b[22mabcd\n    efgh"
    );
}

#[test]
fn indents_dim_definition_continuations() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m  \x1b[22malpha beta gamma delta", 14),
        b"\x1b[2m  \x1b[22malpha beta\n  gamma delta"
    );
}

#[test]
fn recognizes_paced_dim_definition_prefixes() {
    assert_eq!(
        wrap_assistant_text(
            b"\x1b[2m \x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22malpha beta gamma delta",
            14,
        ),
        b"\x1b[2m \x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22malpha beta\n  gamma delta"
    );
}

#[test]
fn indents_dim_footnote_continuations() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m[1] \x1b[22mabcdefghijkl", 8),
        b"\x1b[2m[1] \x1b[22mabcd\n    efgh\n    ijkl"
    );
}

#[test]
fn recognizes_reset_closed_dim_footnote_prefixes() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m[1] \x1b[0mabcdefghijkl", 8),
        b"\x1b[2m[1] \x1b[0mabcd\n    efgh\n    ijkl"
    );
}

#[test]
fn recognizes_paced_dim_footnote_prefixes() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m[1] \x1b[0m\x1b[2mabcdefghijkl\x1b[22m", 8,),
        b"\x1b[2m[1] \x1b[0m\x1b[2mabcd\x1b[0m\n    \x1b[2mefgh\x1b[0m\n    \x1b[2mijkl\x1b[22m"
    );
}

#[test]
fn recognizes_a_leading_paced_footnote_reassertion() {
    let output = wrap_assistant_text(
        b"\x1b[0m\x1b[2m[2] \x1b[0mThis definition appears before its reference.",
        32,
    );
    assert!(
        output
            .windows(b"\n    before its reference.".len())
            .any(|window| window == b"\n    before its reference.")
    );
}

#[test]
fn transcript_retains_reset_closed_footnote_indentation_after_prose() {
    let output = wrap_transcript_assistant_text_interruptible::<fn() -> bool>(
            b"Forward reference.\n\n\x1b[2m[2] \x1b[0mThis definition appears before its reference and ends with FOOTNOTE_DONE.",
            32,
            None,
        )
        .expect("wrapping without a checkpoint cannot be interrupted");
    assert!(
        output
            .windows(b"\n      before its reference".len())
            .any(|window| window == b"\n      before its reference")
    );
}

#[test]
fn transcript_retains_footnote_indentation_through_character_paced_markers() {
    const PROSE: &[u8] = b"Forward reference\n\n";
    let input = b"Forward reference\n\n\x1b[2m[\x1b[0m\x1b[2m1\x1b[0m\x1b[2m]\x1b[0m\x1b[2m \x1b[0m\x1b[2m\x1b[22mThe deferred body wraps through a narrow terminal.";
    assert!(footnote_prefix(input, PROSE.len()).is_some());
    assert!(assistant_continuation(input, PROSE.len()).is_some());
    let output = wrap_transcript_assistant_text_interruptible::<fn() -> bool>(input, 32, None)
        .expect("wrapping without a checkpoint cannot be interrupted");
    assert!(
        output
            .windows(b"\n      through a narrow terminal.".len())
            .any(|window| window == b"\n      through a narrow terminal.")
    );
}

#[test]
fn elides_infeasible_dim_footnote_markers_at_narrow_widths() {
    let ascii = b"\x1b[2m[1] \x1b[22malphabet";
    for columns in 1..=7 {
        let output = wrap_assistant_text(ascii, columns);
        for line in output.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            let width = visible_width_ignoring_ansi(line);
            assert!(width <= usize::from(columns));
            assert!(width > 0);
        }
        if columns <= 4 {
            assert!(!output.windows(3).any(|window| window == b"[1]"));
        } else {
            assert!(output.starts_with(b"\x1b[2m[1] \x1b[22m"));
        }
    }

    let wide = b"\x1b[2m[1] \x1b[22m\xe6\xbc\xa2\xe5\xad\x97abc";
    for columns in 2..=7 {
        let output = wrap_assistant_text(wide, columns);
        for line in output.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            let width = visible_width_ignoring_ansi(line);
            assert!(width <= usize::from(columns));
            assert!(width > 0);
        }
    }
}

#[test]
fn paragraph_indentation_ignores_blank_incomplete_and_non_prose_prefixes() {
    for text in [
        b"   ".as_slice(),
        b"   \nnext",
        b"   \rnext",
        b"  \ttext",
        b"  \x1b[",
        b"  \x1b[\ntext",
        b"  \x1b]8;;unfinished",
        b"  \x1b[Atext",
    ] {
        assert_eq!(prose_indent(text, 0), None);
    }
    assert_eq!(prose_indent(b"\x1b[2m \x1b[0m  text", 0), Some(3));
    assert_eq!(prose_indent(b" \x1b]8;;https://example.com\x07 text", 0), Some(2));
}

#[test]
fn explicit_indentation_respects_narrow_widths_and_wide_units() {
    const KAI: &[u8] = "\u{754c}".as_bytes();
    let mut input = b"  ".to_vec();
    input.extend_from_slice(KAI);
    input.extend_from_slice(KAI);
    input.extend_from_slice(KAI);
    let mut expected = b"  ".to_vec();
    expected.extend_from_slice(KAI);
    expected.push(b'\n');
    expected.extend_from_slice(b"  ");
    expected.extend_from_slice(KAI);
    expected.push(b'\n');
    expected.extend_from_slice(b"  ");
    expected.extend_from_slice(KAI);
    assert_eq!(wrap_assistant_text(b"   abcdef", 3), b"   \nabc\ndef");
    assert_eq!(wrap_assistant_text(&input, 4), expected);
}

#[test]
fn paragraph_indentation_preserves_finalized_source_boundaries() {
    let text = b"   alpha beta gamma delta\n  unfinished";
    let partial = wrap_transcript_assistant_text_with_finality_interruptible::<fn() -> bool>(text, 18, None)
        .expect("wrapping without a checkpoint cannot be interrupted");
    let mut finished_text = text.to_vec();
    finished_text.push(b'\n');
    let finished = wrap_transcript_assistant_text_with_finality_interruptible::<fn() -> bool>(&finished_text, 18, None)
        .expect("wrapping without a checkpoint cannot be interrupted");
    assert_eq!(
        &partial.bytes[..partial.finalized_prefix_bytes],
        b"     alpha beta\n     gamma delta\n"
    );
    assert_eq!(partial.bytes, finished.bytes[..finished.bytes.len() - 1]);
    assert_eq!(finished.finalized_prefix_bytes, finished.bytes.len());
}

#[test]
fn reopens_a_definition_link_after_a_wrap() {
    const LINK_OPEN: &[u8] = b"\x1b]8;id=trogonai-definition;https://example.com\x1b\\";
    const LINK_CLOSE: &[u8] = b"\x1b]8;;\x1b\\";
    let mut input = b"\x1b[2m  \x1b[22m".to_vec();
    input.extend_from_slice(LINK_OPEN);
    input.extend_from_slice(b"\x1b[4malpha beta\x1b[24m");
    input.extend_from_slice(LINK_CLOSE);
    let output = wrap_assistant_text(&input, 8);
    let mut start = b"\x1b[2m  \x1b[22m".to_vec();
    start.extend_from_slice(LINK_OPEN);
    start.extend_from_slice(b"\x1b[4malpha");
    assert!(output.starts_with(&start));
    let mut wrapped = b"\x1b[0m".to_vec();
    wrapped.extend_from_slice(LINK_CLOSE);
    wrapped.extend_from_slice(b"\n  \x1b[4m");
    wrapped.extend_from_slice(LINK_OPEN);
    wrapped.extend_from_slice(b"beta\x1b[24m");
    wrapped.extend_from_slice(LINK_CLOSE);
    assert!(output.windows(wrapped.len()).any(|window| window == wrapped.as_slice()));
}

#[test]
fn indents_pending_and_completed_task_list_continuations() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m\xe2\x98\x90 \x1b[22malpha beta gamma delta", 18),
        b"\x1b[2m\xe2\x98\x90 \x1b[22malpha beta\n  gamma delta"
    );
    assert_eq!(
        wrap_assistant_text(b"\x1b[38;5;252m\xe2\x9c\x93\x1b[39m alpha beta gamma delta", 18,),
        b"\x1b[38;5;252m\xe2\x9c\x93\x1b[39m alpha beta\n  gamma delta"
    );
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m12.\x1b[22m \x1b[2m\xe2\x98\x90 \x1b[22malpha beta gamma", 20,),
        b"\x1b[2m12.\x1b[22m \x1b[2m\xe2\x98\x90 \x1b[22malpha\n      beta gamma"
    );
    assert_eq!(
        wrap_assistant_text(b"  \x1b[38;5;252m\xe2\x9c\x93\x1b[39m abcdefghij", 10,),
        b"  \x1b[38;5;252m\xe2\x9c\x93\x1b[39m abcdef\n    ghij"
    );
}

#[test]
fn keeps_narrow_task_list_rows_within_terminal_width() {
    for task_row in [
        b"\x1b[2m\xe2\x98\x90 \x1b[22malphabet".as_slice(),
        b"\x1b[38;5;252m\xe2\x9c\x93\x1b[39m alphabet".as_slice(),
    ] {
        for columns in 1..=5 {
            let output = wrap_assistant_text(task_row, columns);
            for line in output.split(|byte| *byte == b'\n') {
                assert!(visible_width_ignoring_ansi(line) <= usize::from(columns));
            }
        }
    }
}

#[test]
fn keeps_styled_list_continuations_unstyled_at_indentation() {
    assert_eq!(
        wrap_assistant_text(b"\x1b[2m\xe2\x80\xa2 \x1b[22m\x1b[1mabcdefghij\x1b[22m", 7,),
        b"\x1b[2m\xe2\x80\xa2 \x1b[22m\x1b[1mabcde\x1b[0m\n  \x1b[1mfghij\x1b[22m"
    );
}

#[test]
fn keeps_narrow_list_rows_within_terminal_width() {
    let single_cell = b"\x1b[2m\xe2\x80\xa2 \x1b[22mabcdefghijkl";
    let two_cell = b"\x1b[2m\xe2\x80\xa2 \x1b[22m\xe6\xbc\xa2\xe5\xad\x97abcdef";
    for columns in 1..=5 {
        let output = wrap_assistant_text(single_cell, columns);
        for line in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(line) <= usize::from(columns));
        }
    }
    for columns in 2..=5 {
        let output = wrap_assistant_text(two_cell, columns);
        for line in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(line) <= usize::from(columns));
        }
    }
}

#[test]
fn keeps_unicode_display_units_intact_at_row_boundaries() {
    for unit in [
        "☀︎",
        "👍🏽",
        "🇺🇸",
        "#️⃣",
        "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "👩‍💻",
    ] {
        let input = format!("a{unit}b");
        let output = wrap_assistant_text(input.as_bytes(), 3);
        assert!(output.windows(unit.len()).any(|window| window == unit.as_bytes()));
        for line in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(line) <= 3);
        }
    }
}

#[test]
fn keeps_narrow_blockquote_rows_within_terminal_width() {
    const PREFIX: &[u8] = b"\x1b[2m\xe2\x94\x82 \x1b[22m\x1b[2m\xe2\x94\x82 \x1b[22m";
    let mut single_cell = PREFIX.to_vec();
    single_cell.extend_from_slice(b"abcdefghijkl");
    let mut two_cell = PREFIX.to_vec();
    two_cell.extend_from_slice(b"\xe6\xbc\xa2\xe5\xad\x97abcdef");

    for columns in 1..=7 {
        let output = wrap_assistant_text(&single_cell, columns);
        for line in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(line) <= usize::from(columns));
        }
    }
    for columns in 2..=7 {
        let output = wrap_assistant_text(&two_cell, columns);
        for line in output.split(|byte| *byte == b'\n') {
            assert!(visible_width_ignoring_ansi(line) <= usize::from(columns));
        }
    }
}

#[test]
fn literal_command_output_repeats_gutters_and_uses_absolute_tab_stops() {
    assert_eq!(
        wrap_literal_command_output(b"paragraph words\n\n\tvalue", 16),
        "│ paragraph\n│ words\n│ \n│       value".as_bytes()
    );
}

#[test]
fn literal_tool_output_repeats_the_detail_rail_on_physical_rows() {
    assert_eq!(
        wrap_literal_tool_output(b"alpha beta gamma delta", 16),
        "│  alpha beta\n│  gamma delta".as_bytes()
    );
}

#[test]
fn literal_command_output_prefix_bounds_oversized_record_work() {
    let input = vec![b'x'; 1024 * 1024];
    let prefix = wrap_literal_command_output_prefix(&input, 20, 5);
    assert!(prefix.has_more);
    assert_eq!(prefix.bytes.iter().filter(|byte| **byte == b'\n').count() + 1, 5);
    assert!(prefix.bytes.len() < 256);
}

#[test]
fn literal_command_output_preserves_and_rows_a_pathological_zero_width_run() {
    let combining_count = LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT + 512;
    let mut input = vec![b'a'];
    for _ in 0..combining_count {
        input.extend_from_slice(b"\xcc\x81");
    }
    let output = wrap_literal_command_output(&input, 80);
    assert_eq!(
        output.windows(2).filter(|window| *window == b"\xcc\x81").count(),
        combining_count
    );
    assert!(output.iter().filter(|byte| **byte == b'\n').count() > 1);
}

#[test]
fn transcript_replaces_a_wide_unit_when_only_one_content_column_exists() {
    assert_eq!(
        wrap_transcript_assistant_text_interruptible::<fn() -> bool>("漢".as_bytes(), 3, None,),
        Ok(b"  ?".to_vec())
    );
}

#[test]
fn wrapping_is_interruptible_at_checkpoint_boundaries() {
    let input = vec![b'a'; 4096];
    let mut checkpoint = BuildCheckpoint::init(|| true);
    assert_eq!(
        wrap_transcript_assistant_text_interruptible(&input, 80, Some(&mut checkpoint)),
        Err(BuildCheckpointError::InputPending)
    );
}

#[test]
fn preserves_invalid_utf8_as_single_width_bytes() {
    assert_eq!(wrap_assistant_text(b"a\xffb", 2), b"a\xff\nb");
}

#[test]
fn preserves_an_osc_with_invalid_payload_bytes_atomically() {
    assert_eq!(wrap_assistant_text(b"\x1b]0;\xff\x07ab", 1), b"\x1b]0;\xff\x07a\nb");
}

#[test]
fn retention_source_map_tracks_source_byte_boundaries() {
    let map = retention_source_map(b"abcdefghijkl", 8);
    assert_eq!(map.rows, [0, 6]);
    assert_eq!(map.source_at(0), 0);
    assert_eq!(map.rendered_at(6), 11);
}

#[test]
fn wraps_after_a_full_max_width_row() {
    let input = vec![b'a'; usize::from(u16::MAX) + 1];
    let mut expected = vec![b'a'; usize::from(u16::MAX)];
    expected.extend_from_slice(b"\na");

    assert_eq!(wrap_assistant_text(&input, u16::MAX), expected);
}

/// The unit a cursor that validated the whole rest of the text would read.
fn unit_with_whole_suffix_validated(bytes: &[u8], index: usize) -> (usize, usize) {
    let suffix = &bytes[index..];
    let valid_len = std::str::from_utf8(suffix).map_or_else(|error| error.valid_up_to(), str::len);
    if valid_len == 0 {
        return (1, 1);
    }
    let text = std::str::from_utf8(&suffix[..valid_len]).expect("validated above");
    let unit = width::display_unit_at(text, 0);
    (unit.byte_len(), unit.cell_width())
}

fn assert_cursor_matches_whole_text_validation(bytes: &[u8]) {
    let mut walking = ByteUnitCursor::new(bytes);
    let mut index = 0;
    while index < bytes.len() {
        let expected = unit_with_whole_suffix_validated(bytes, index);
        let walked = walking.unit_at(index);
        let fresh = ByteUnitCursor::new(bytes).unit_at(index);
        assert_eq!((walked.byte_len, walked.cell_width), expected, "at {index}");
        assert_eq!((fresh.byte_len, fresh.cell_width), expected, "at {index}");
        index += expected.0.max(1);
    }
}

#[test]
fn windowed_cursor_reads_units_across_a_window_end_as_whole_text_validation_does() {
    // Each sequence's width depends on code points after its first, so
    // each is cut by the first window's end at every offset.
    let sequences = [
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "1\u{fe0f}\u{20e3}",
        "\u{2764}\u{fe0f}",
        "\u{e9}",
    ];
    for sequence in sequences {
        for cut in 0..=sequence.len() {
            let mut bytes = vec![b'x'; UNIT_WINDOW_BYTES - cut];
            bytes.extend_from_slice(sequence.as_bytes());
            bytes.extend_from_slice(b" tail");
            assert_cursor_matches_whole_text_validation(&bytes);
        }
    }
}

#[test]
fn windowed_cursor_reads_invalid_and_truncated_bytes_as_whole_text_validation_does() {
    let mut bytes = vec![b'x'; UNIT_WINDOW_BYTES * 3];
    bytes[UNIT_WINDOW_BYTES - 1] = 0xff;
    bytes[UNIT_WINDOW_BYTES * 2] = 0xc3;
    bytes.extend_from_slice(&"\u{1f469}".as_bytes()[..2]);
    assert_cursor_matches_whole_text_validation(&bytes);
}
