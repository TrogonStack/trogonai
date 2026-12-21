use super::*;
use trogonai_harness_terminal::engine::color::Color;

fn raw(id: u32, text: &str, class: RawEntryClass) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        created_at_ms: 0,
        inline_hidden: false,
        bytes: text.as_bytes().to_vec(),
        class,
        lifecycle_pinned: false,
    }
}

fn assistant(id: u32, text: &str) -> TranscriptEntry {
    TranscriptEntry::AssistantTurn {
        id,
        created_at_ms: 0,
        inline_hidden: false,
        segments: AssistantTurnSegments {
            text: text.as_bytes().to_vec(),
        },
    }
}

fn assert_continuations_reopen_style_after_an_unstyled_rail(out: &[u8], cols: u16) -> u16 {
    let rows = out.split(|byte| *byte == b'\n').count();
    let rows = u16::try_from(rows).expect("row count");
    let mut grid = trogonai_harness_terminal::engine::Grid::new(cols, rows).expect("valid grid");
    grid.feed(out).expect("valid terminal output");
    for row in 2..=rows {
        let rail = grid.cell_at(row, 1).expect("rail cell");
        assert_eq!(rail.codepoint, '\u{2502}');
        assert_eq!(rail.style.fg, Color::Default);
        assert_eq!(
            grid.cell_at(row, 3).expect("content cell").style.fg,
            Color::Indexed(250)
        );
    }
    let mut last = String::new();
    grid.row_text_trimmed(rows, &mut last);
    assert!(!last.is_empty());
    rows
}

#[test]
fn full_tool_status_paints_its_continuation_prefix_unstyled_before_replaying_styles() {
    let source = "\u{251c} Ran \x1b[38;5;250m'every word of this quoted argument stays visible'\x1b[39m";
    let out = wrap_full_tool_status(source.as_bytes(), 20, "\u{2502} ".as_bytes());

    for line in out.split(|byte| *byte == b'\n') {
        assert!(byte_visible_width(line) <= 20);
    }
    assert!(!String::from_utf8_lossy(&out).contains('\u{2026}'));
    let rows = assert_continuations_reopen_style_after_an_unstyled_rail(&out, 20);
    assert!(rows >= 3);
    assert!(String::from_utf8_lossy(&out).ends_with("visible'\x1b[39m"));
}

#[test]
fn full_tool_status_drops_a_continuation_prefix_that_leaves_no_room() {
    let out = wrap_full_tool_status(b"abcdef", 2, "\u{2502} ".as_bytes());
    assert_eq!(out, b"ab\ncd\nef");
}

#[test]
fn full_tool_status_reopens_a_bounded_style_on_every_continuation_row() {
    let source = format!("\u{251c} Ran {}", "\x1b[38;5;250m'quoted token'\x1b[39m ".repeat(480));
    assert!(source.len() > 14 * 1024);
    let out = wrap_full_tool_status(source.as_bytes(), 20, "\u{2502} ".as_bytes());

    let rows = assert_continuations_reopen_style_after_an_unstyled_rail(&out, 20);
    assert!(rows > 100);
    assert!(out.len() <= source.len() + usize::from(rows) * 32);
}

#[test]
fn full_tool_status_marks_a_wide_character_that_cannot_fit() {
    let out = wrap_full_tool_status("\u{65e5}\u{672c}".as_bytes(), 1, b"");
    assert_eq!(out, b"?\n?");
}

mod constants;
use constants::{DECISION_TABLE, TRUECOLOR_MARKERS};

fn parsed_table(source: &str) -> TablePayload {
    let mut ids = trogonai_harness_text::markdown_inline::LinkIds::new();
    let mut inline = trogonai_harness_text::markdown_inline::Inline::new(
        trogonai_harness_text::markdown_ansi::Theme::trogonai_dark(),
        &mut ids,
    );
    trogonai_harness_text::markdown_block_render::parse_table_payload(&mut inline, source).expect("a table parses")
}

fn rendered_table(source: &str, cols: u16) -> String {
    String::from_utf8(render_table_for_transcript(&parsed_table(source), cols)).expect("a table renders as text")
}

/// Every line fits `cols` and the grid lines share one width.
fn grid_lines(out: &str, cols: u16) -> usize {
    let widths: Vec<usize> = out
        .trim_end_matches('\n')
        .lines()
        .map(visible_width_ignoring_ansi)
        .collect();
    assert!(widths.iter().all(|width| *width <= usize::from(cols)), "{out}");
    assert!(widths.windows(2).all(|pair| pair[0] == pair[1]), "{out}");
    widths.len()
}

#[test]
fn a_table_wraps_long_cells_inside_the_grid_instead_of_stacking_fields() {
    let cols = 100;
    let out = rendered_table(DECISION_TABLE, cols);

    assert!(out.starts_with("┌───┬"), "{out}");
    assert!(!out.contains("Choice: "), "{out}");
    assert!(!out.contains("#: "), "{out}");
    assert!(grid_lines(&out, cols) > 7, "{out}");
    assert!(out.contains("\n│ 1 │ "), "{out}");
    assert!(out.contains("\n│   │ "), "{out}");
    assert!(out.contains("\n│ 8 │ "), "{out}");
    for word in [
        "unfinished",
        "turn_interrupted{reason:",
        "recovery.asked",
        "boundaries",
        "consequences",
    ] {
        assert!(out.contains(word), "{word} in {out}");
    }
}

#[test]
fn a_table_keeps_its_grid_at_every_width_that_fits_minimum_columns() {
    // Borders take ten cells; "#" needs one and each wrapped column three.
    for cols in 3..121 {
        let out = rendered_table(DECISION_TABLE, cols);
        let grid = out.contains('┬');
        assert_eq!(grid, cols >= 17, "width {cols}: {out}");
        if grid {
            grid_lines(&out, cols);
        } else {
            assert!(
                out.lines()
                    .all(|line| visible_width_ignoring_ansi(line) <= usize::from(cols)),
                "width {cols}: {out}"
            );
        }
    }
}

#[test]
fn wrapped_cells_close_and_reopen_inline_styles_and_links_on_every_line() {
    let source = "| Name | Notes |\n\
            |------|-------|\n\
            | api | see `alpha beta gamma delta` and [the project documentation](https://example.com/docs) or [spaced reference](<https://example.com/a b>) now |\n";
    let cols = 30;
    let out = rendered_table(source, cols);
    assert!(grid_lines(&out, cols) > 5, "{out}");

    for line in out.trim_end_matches('\n').lines() {
        let mut style = crate::sgr_state::SgrState::new();
        let mut linked = false;
        let mut index = 0;
        while index < line.len() {
            if line.as_bytes()[index] == 0x1b {
                let end = ansi_sequence_end(line, index);
                let sequence = &line[index..end];
                style.apply(sequence.as_bytes());
                if let Some(payload) = sequence.strip_prefix("\x1b]8;") {
                    linked = !payload.starts_with(";\x1b\\") && !payload.starts_with(";\x07");
                }
                index = end;
                continue;
            }
            let word_end = line[index..]
                .find([' ', '\x1b'])
                .map_or(line.len(), |offset| index + offset);
            let word = &line[index..word_end];
            if ["alpha", "beta", "gamma", "delta"].contains(&word) {
                assert!(style.is_active(), "{word} keeps its code style in {line:?}");
            }
            if ["project", "documentation", "spaced", "reference"].contains(&word) {
                assert!(linked, "{word} stays linked in {line:?}");
            }
            index = word_end.max(index + 1);
        }
        assert!(!style.is_active(), "no style leaks past {line:?}");
        assert!(!linked, "no link leaks past {line:?}");
    }
}

#[test]
fn neighboring_command_output_and_subagent_status_blocks_stay_contiguous() {
    assert_eq!(
        block_gap_rows_between(TranscriptBlockKind::ToolStatus, TranscriptBlockKind::CommandOutput),
        0
    );
    assert_eq!(
        block_gap_rows_between(TranscriptBlockKind::SubagentStatus, TranscriptBlockKind::SubagentStatus),
        0
    );
}

#[test]
fn compact_projection_overrides_first_entry_and_hides_second() {
    let entries = [
        raw(1, "FIRST", RawEntryClass::ToolStatus),
        raw(2, "SECOND", RawEntryClass::ToolStatus),
    ];
    let actions = [
        EntryRenderAction::Override {
            kind: TranscriptBlockKind::ToolStatus,
            bytes: "● 2 tool calls".as_bytes(),
            line_provenance: &[],
        },
        EntryRenderAction::Hide,
    ];
    assert_eq!(
        render_entries_with_projection_to_bytes(&entries, 80, Styles::default(), &actions, PresentationMode::Minimal),
        "● 2 tool calls".as_bytes()
    );
}

#[test]
fn raw_tails_are_normalized_while_final_newlines_are_preserved() {
    let entries = [
        raw(1, "first\n\n", RawEntryClass::UnknownRaw),
        raw(2, "second\n", RawEntryClass::UnknownRaw),
    ];
    assert_eq!(
        render_entries_to_bytes(&entries, 80, Styles::default()),
        b"first\n\nsecond\n"
    );
}

#[test]
fn assistant_prose_reflows_at_paint_time() {
    let entries = [assistant(1, "abcdefghij")];
    assert_eq!(
        render_entries_to_bytes(&entries, 5, Styles::default()),
        b"  abc\n  def\n  ghi\n  j"
    );
}

#[test]
fn semantic_notice_visibility_and_context_provenance_remain_semantic() {
    let hidden = TranscriptEntry::SemanticNotice {
        inline_hidden: false,
        id: 41,
        created_at_ms: 0,
        topic: "context".to_owned(),
        tone: NoticeTone::Warning,
        body: "full only".to_owned(),
        visibility: NoticeVisibility::FullOnly,
        pending_replacement: false,
    };
    assert_eq!(
        tail_visible_block_kind(std::slice::from_ref(&hidden)),
        Some(TranscriptBlockKind::SystemNotice)
    );
    assert_eq!(compact_tail_visible_block_kind(&[hidden]), None);
}

#[test]
fn tool_status_preview_uses_deterministic_narrow_markers() {
    assert_eq!(format_tool_status_preview(b"abcdefg", 1), b"a\n.");
    assert_eq!(format_tool_status_preview(b"abcdefg", 2), b"ab\n..");
    assert_eq!(format_tool_status_preview(b"abcdefg", 3), b"abc\n...");
}

#[test]
fn flow_bytes_separate_final_boundary_blank_row() {
    let flow = render_entries_to_flow_bytes(
        &[raw(1, "assistant text\n\n", RawEntryClass::UnknownRaw)],
        80,
        Styles::default(),
    );
    assert_eq!(flow.bytes, b"assistant text");
    assert_eq!(flow.trailing_boundary_blank_rows, 1);
}

#[test]
fn footer_gap_applies_only_to_response_like_and_notice_tails() {
    assert_eq!(
        footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::AssistantTurn)),
        1
    );
    assert_eq!(
        footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::UserTurn)),
        0
    );
    assert_eq!(footer_boundary_gap_rows_for_tail(None), 0);
}

#[test]
fn code_block_language_is_embedded_in_top_border() {
    let block = CodeBlockPayload {
        language: "zig".to_owned(),
        code: "x".to_owned(),
    };
    assert_eq!(
        render_code_block_for_transcript(&block, 80),
        "\x1b[2m─ zig ─\x1b[22m\nx\n\x1b[2m───────\x1b[22m\n".as_bytes()
    );
}

fn code_block(language: &str, code: &str, cols: u16) -> Vec<u8> {
    let block = CodeBlockPayload {
        language: language.to_owned(),
        code: code.to_owned(),
    };
    render_code_block_with_theme(&block, cols, CodeHighlightTheme::Dark, TRUECOLOR_MARKERS)
}

#[test]
fn patch_fences_paint_lines_with_the_caller_markers_at_plain_width() {
    let previous = trogonai_harness_text::theme::current();
    trogonai_harness_text::theme::activate(trogonai_harness_text::theme::Theme::trogonai_dark());
    let painted = code_block("patch", "@@ -1 +1 @@\n-old\n+new\n ctx", 40);
    let mut disabled = trogonai_harness_text::theme::Theme::trogonai_dark();
    disabled.syntax.enabled = false;
    trogonai_harness_text::theme::activate(disabled);
    let plain = code_block("patch", "@@ -1 +1 @@\n-old\n+new\n ctx", 40);
    trogonai_harness_text::theme::activate(previous);

    assert_eq!(
        painted,
        "\x1b[2m─ patch ───\x1b[22m\n\x1b[38;5;252m@@ -1 +1 @@\x1b[39m\n\
             \x1b[38;2;229;72;77m-old\x1b[39m\n\x1b[38;2;48;164;108m+new\x1b[39m\n ctx\n\
             \x1b[2m───────────\x1b[22m\n"
            .as_bytes()
    );
    assert_eq!(
        plain,
        "\x1b[2m─ patch ───\x1b[22m\n@@ -1 +1 @@\n-old\n+new\n ctx\n\x1b[2m───────────\x1b[22m\n".as_bytes()
    );
}

#[test]
fn unlabeled_patches_are_inferred_and_prose_stays_plain() {
    let previous = trogonai_harness_text::theme::current();
    trogonai_harness_text::theme::activate(trogonai_harness_text::theme::Theme::trogonai_dark());
    let inferred = code_block("", "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new", 40);
    let prose = code_block("", "--- not a patch\nsome notes", 40);
    let text = code_block("text", "plain 42 \"q\" # c", 40);
    trogonai_harness_text::theme::activate(previous);

    assert!(inferred.starts_with("\x1b[2m─ diff ────\x1b[22m\n".as_bytes()));
    assert!(
        inferred
            .windows(b"\x1b[38;2;48;164;108m+new\x1b[39m".len())
            .any(|window| window == b"\x1b[38;2;48;164;108m+new\x1b[39m")
    );
    assert_eq!(
        prose,
        "\x1b[2m───────────────\x1b[22m\n--- not a patch\nsome notes\n\x1b[2m───────────────\x1b[22m\n".as_bytes()
    );
    assert_eq!(
        text,
        "\x1b[2m─ text ─────────\x1b[22m\nplain 42 \"q\" # c\n\x1b[2m────────────────\x1b[22m\n".as_bytes()
    );
}

#[test]
fn a_wrapped_diff_line_keeps_its_truecolor_marker_on_the_continuation_row() {
    let previous = trogonai_harness_text::theme::current();
    trogonai_harness_text::theme::activate(trogonai_harness_text::theme::Theme::trogonai_dark());
    let wrapped = code_block("diff", "+a long added line that wraps", 16);
    trogonai_harness_text::theme::activate(previous);

    assert_eq!(
        wrapped,
        "\x1b[2m─ diff ─────────\x1b[22m\n\x1b[38;2;48;164;108m+a long added li\x1b[0m\n\
             \x1b[38;2;48;164;108mne that wraps\x1b[39m\n\x1b[2m────────────────\x1b[22m\n"
            .as_bytes()
    );
}

#[test]
fn hide_inline_removes_entries_from_compact_presentation() {
    let mut entry = TranscriptEntry::AssistantTurn {
        id: 1,
        created_at_ms: 0,
        inline_hidden: false,
        segments: AssistantTurnSegments {
            text: b"visible".to_vec(),
        },
    };
    assert!(is_entry_visible_in_compact_presentation(&entry));
    entry.hide_inline();
    assert!(!is_entry_visible_in_compact_presentation(&entry));
}

#[test]
fn preparation_checks_inside_oversized_assistant_entry() {
    let entries = [assistant(1, &"x".repeat(16 * 1024))];
    let mut checkpoint = BuildCheckpoint::init(|| true);
    assert_eq!(
        render_entries_for_preparation_interruptible(
            &entries,
            80,
            Styles::default(),
            TranscriptPreparationOptions::default(),
            Some(&mut checkpoint)
        ),
        Err(BuildCheckpointError::InputPending)
    );
}
