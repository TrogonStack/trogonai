use super::*;
use crate::markdown_ansi::{BOLD_CLOSE, BOLD_OPEN, DIM_CLOSE, DIM_OPEN, UNDERLINE_CLOSE, UNDERLINE_OPEN};
use crate::markdown_payload::{TableColumnAlign, TableRow, ThematicRuleCompletion};

#[derive(Default)]
struct Collected {
    tables: Vec<TablePayload>,
    blocks: Vec<CodeBlockPayload>,
    rules: usize,
}

impl TableCompletion for Collected {
    fn deliver(&mut self, table: TablePayload, _out: &mut String) -> Result<(), SinkFailureError> {
        self.tables.push(table);
        Ok(())
    }
}

impl CodeBlockCompletion for Collected {
    fn deliver(&mut self, block: CodeBlockPayload, _out: &mut String) -> Result<(), SinkFailureError> {
        self.blocks.push(block);
        Ok(())
    }
}

impl ThematicRuleCompletion for Collected {
    fn deliver(&mut self, _out: &mut String) -> Result<(), SinkFailureError> {
        self.rules += 1;
        Ok(())
    }
}

fn render(input: &str) -> String {
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor.push(input, &mut out).unwrap();
    processor.flush(&mut out).unwrap();
    out
}

#[test]
fn heading_is_bold_and_underlined() {
    assert_eq!(
        render("# Heading one\n"),
        format!("{BOLD_OPEN}{UNDERLINE_OPEN}Heading one{UNDERLINE_CLOSE}{BOLD_CLOSE}\n")
    );
}

#[test]
fn a_line_is_rendered_only_once_its_newline_arrives() {
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor.push("half a ", &mut out).unwrap();
    assert!(out.is_empty());
    processor.push("line\n", &mut out).unwrap();
    assert_eq!(out, "half a line\n");
}

#[test]
fn a_carriage_return_before_the_newline_is_not_rendered() {
    assert_eq!(render("line\r\nsecond\r\n"), "line\nsecond\n");
}

#[test]
fn a_line_left_unfinished_keeps_its_newline_off() {
    assert_eq!(render("partial line without newline"), "partial line without newline");
}

#[test]
fn multibyte_text_survives_being_split_across_chunks() {
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    let text = "日本語".as_bytes();
    processor
        .push(std::str::from_utf8(&text[..3]).unwrap(), &mut out)
        .unwrap();
    processor
        .push(std::str::from_utf8(&text[3..]).unwrap(), &mut out)
        .unwrap();
    processor.flush(&mut out).unwrap();
    assert_eq!(out, "日本語");
}

#[test]
fn a_streamed_link_wears_the_processor_theme_link_color_inside_its_osc8_scope() {
    let mut themed = Theme::trogonai_dark();
    themed.link_style = "\x1b[38;2;88;166;255m".into();
    for (theme, open) in [
        (Theme::trogonai_dark(), "\x1b[38;5;75m"),
        (Theme::trogonai_light(), "\x1b[38;5;25m"),
        (themed, "\x1b[38;2;88;166;255m"),
    ] {
        let mut processor = MarkdownProcessor::new(theme);
        let mut out = String::new();
        for chunk in [
            "[sample do",
            "cs](https://example.test/",
            "docs) and https://example.test",
            "\n",
        ] {
            processor.push(chunk, &mut out).unwrap();
        }
        processor.flush(&mut out).unwrap();
        assert_eq!(
            out,
            format!(
                "\x1b]8;id=trogonai-0;https://example.test/docs\x1b\\{open}{UNDERLINE_OPEN}sample docs{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\ and \
                     \x1b]8;id=trogonai-1;https://example.test\x1b\\{open}{UNDERLINE_OPEN}https://example.test{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\\n"
            )
        );
    }
}

#[test]
fn a_table_goes_to_the_sink_that_wants_it() {
    let mut collected = Collected::default();
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor
        .push_with_table_completion("| A | B |\n|---|---:|\n| 1 | 2 |\n", &mut out, Some(&mut collected))
        .unwrap();
    processor
        .flush_with_table_completion(&mut out, Some(&mut collected))
        .unwrap();

    assert_eq!(out, "");
    assert_eq!(collected.tables.len(), 1);
    let table = &collected.tables[0];
    assert_eq!(table.column_count, 2);
    assert_eq!(table.alignments, vec![TableColumnAlign::Left, TableColumnAlign::Right]);
    assert_eq!(table.rows[1].cells, vec!["1".to_owned(), "2".to_owned()]);
}

#[test]
fn a_table_can_be_read_on_its_own() {
    let mut processor = MarkdownProcessor::default();
    let table = processor.parse_table("| A | B |\n|---|---|\n| 1 | 2 |\n").unwrap();
    assert_eq!(table.column_count, 2);
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.rows[1].cells, vec!["1".to_owned(), "2".to_owned()]);
}

#[test]
fn a_table_is_drawn_when_nothing_wants_it() {
    let drawn = render("| A |\n|---|\n| 1 |\n");
    assert!(drawn.contains('A'), "{drawn:?}");
    assert!(drawn.contains('1'), "{drawn:?}");
}

#[test]
fn pipes_that_are_not_a_table_are_rendered_as_lines() {
    assert_eq!(render("not a table |\n"), "not a table |\n");
}

#[test]
fn a_fenced_block_goes_to_the_sink_with_its_language() {
    let mut collected = Collected::default();
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    {
        let mut completions = MarkdownCompletions {
            code: Some(&mut collected),
            ..MarkdownCompletions::default()
        };
        processor
            .push_with_completions("```zig\nconst x = 1;\n```\n", &mut out, &mut completions)
            .unwrap();
        processor.flush_with_completions(&mut out, &mut completions).unwrap();
    }
    assert_eq!(out, "");
    assert_eq!(collected.blocks.len(), 1);
    assert_eq!(collected.blocks[0].language, "zig");
    assert_eq!(collected.blocks[0].code, "const x = 1;\n");
}

#[test]
fn a_fence_left_open_is_finished_by_the_flush() {
    let mut collected = Collected::default();
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    {
        let mut completions = MarkdownCompletions {
            code: Some(&mut collected),
            ..MarkdownCompletions::default()
        };
        processor
            .push_with_completions("```\nunclosed\n", &mut out, &mut completions)
            .unwrap();
        processor.flush_with_completions(&mut out, &mut completions).unwrap();
    }
    assert_eq!(collected.blocks.len(), 1);
    assert_eq!(collected.blocks[0].code, "unclosed\n");
}

#[test]
fn an_indented_block_ends_at_the_first_line_that_is_not_indented() {
    assert_eq!(
        render("    indented code\n    more\nback to text\n"),
        format!(
            "{DIM_OPEN}\u{2502} {DIM_CLOSE}indented code\n\
                 {DIM_OPEN}\u{2502} {DIM_CLOSE}more\nback to text\n"
        )
    );
}

#[test]
fn a_quote_keeps_its_marker_over_lazy_continuations() {
    assert_eq!(
        render("> quote line\nlazy continuation\n"),
        format!(
            "{DIM_OPEN}\u{2502} {DIM_CLOSE}quote line\n\
                 {DIM_OPEN}\u{2502} {DIM_CLOSE}lazy continuation\n"
        )
    );
}

#[test]
fn a_thematic_break_goes_to_the_sink_that_wants_it() {
    let mut collected = Collected::default();
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    {
        let mut completions = MarkdownCompletions {
            thematic_rule: Some(&mut collected),
            ..MarkdownCompletions::default()
        };
        processor
            .push_with_completions("before\n***\nafter\n", &mut out, &mut completions)
            .unwrap();
        processor.flush_with_completions(&mut out, &mut completions).unwrap();
    }
    assert_eq!(collected.rules, 1);
    assert_eq!(out, "before\nafter\n");
}

#[test]
fn a_setext_underline_becomes_a_heading_only_where_a_rule_sink_can_tell_them_apart() {
    assert_eq!(
        render("Title\n---\n"),
        format!("Title\n{DIM_OPEN}{}{DIM_CLOSE}\n", "\u{2500}".repeat(60))
    );

    let mut collected = Collected::default();
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    {
        let mut completions = MarkdownCompletions {
            thematic_rule: Some(&mut collected),
            ..MarkdownCompletions::default()
        };
        processor
            .push_with_completions("Title\n---\n", &mut out, &mut completions)
            .unwrap();
        processor.flush_with_completions(&mut out, &mut completions).unwrap();
    }
    assert_eq!(collected.rules, 0);
    assert_eq!(out, format!("{BOLD_OPEN}Title{BOLD_CLOSE}\n"));
}

#[test]
fn footnotes_are_numbered_once_and_listed_at_the_end() {
    assert_eq!(
        render("ref[^x] and ref again[^x]\n\n[^x]: x body\n"),
        format!(
            "ref{DIM_OPEN}[1]{DIM_CLOSE} and ref again{DIM_OPEN}[1]{DIM_CLOSE}\n\n\
                 {DIM_OPEN}[1] {DIM_CLOSE}x body\n"
        )
    );
}

#[test]
fn a_footnote_first_seen_inside_another_footnote_is_still_listed() {
    assert_eq!(
        render("ref[^c] text\n\n[^c]: body with [^d] ref\n\n[^d]: d body\n"),
        format!(
            "ref{DIM_OPEN}[1]{DIM_CLOSE} text\n\n\
                 {DIM_OPEN}[1] {DIM_CLOSE}body with {DIM_OPEN}[2]{DIM_CLOSE} ref\n\
                 {DIM_OPEN}[2] {DIM_CLOSE}d body\n"
        )
    );
}

#[test]
fn a_footnote_nobody_referenced_is_not_listed() {
    assert_eq!(render("[^b]: orphan definition\n"), "");
}

#[test]
fn restoring_a_presented_prefix_writes_nothing_and_keeps_the_block_open() {
    let mut processor = MarkdownProcessor::default();
    processor.restore_presented_prefix("```zig\nconst x = 1;\n").unwrap();

    let mut out = String::new();
    processor.push("still code\n", &mut out).unwrap();
    assert_eq!(out, format!("{DIM_OPEN}\u{2502} {DIM_CLOSE}still code\n"));
}

#[test]
fn a_reset_forgets_the_open_block_but_not_the_link_numbering() {
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor.push("see [docs](https://example.com)\n", &mut out).unwrap();
    let numbered = processor.link_ids();
    assert_ne!(numbered, LinkIds::new());

    processor.push("```\nopen\n", &mut out).unwrap();
    processor.reset();
    assert_eq!(processor.link_ids(), numbered);

    out.clear();
    processor.push("plain\n", &mut out).unwrap();
    assert_eq!(out, "plain\n");
}

#[test]
fn an_event_says_whether_it_has_to_wait_for_the_text_before_it() {
    assert!(!Event::Text("x".to_owned()).requires_text_drain());
    assert!(Event::ThematicRule.requires_text_drain());
    assert!(Event::Table(TablePayload::default()).requires_text_drain());
    assert!(Event::CodeBlock(CodeBlockPayload::default()).requires_text_drain());
}

#[test]
fn an_event_reports_what_it_is_holding_on_to() {
    assert_eq!(Event::Text("four".to_owned()).retained_byte_count(), 4);
    assert_eq!(Event::ThematicRule.retained_byte_count(), 1);
    assert_eq!(
        Event::CodeBlock(CodeBlockPayload {
            language: "zig".to_owned(),
            code: "x".to_owned(),
        })
        .retained_byte_count(),
        4
    );
    let table = Event::Table(TablePayload {
        rows: vec![TableRow {
            cells: vec!["ab".to_owned()],
        }],
        alignments: vec![TableColumnAlign::Left],
        column_count: 1,
    });
    assert_eq!(table.retained_byte_count(), 1 + size_of::<String>() + 2);
}
