use super::*;
use crate::markdown_inline::LinkIds;
use crate::markdown_payload::FootnoteSink;

struct Numbering {
    handed_out: usize,
}

impl FootnoteSink for Numbering {
    fn register(&mut self, _label: &str) -> Result<FootnoteNumber, SinkFailureError> {
        self.handed_out += 1;
        Ok(FootnoteNumber::new(self.handed_out))
    }
}

fn rendered(body: impl FnOnce(&mut Inline<'_>, &mut String)) -> String {
    let mut ids = LinkIds::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    let mut out = String::new();
    body(&mut inline, &mut out);
    out
}

#[test]
fn a_heading_is_styled_by_how_deep_it_is() {
    let one = rendered(|inline, out| write_heading(inline, HeadingLevel::One, "top", out).unwrap());
    assert_eq!(
        one,
        format!("{BOLD_OPEN}{UNDERLINE_OPEN}top{UNDERLINE_CLOSE}{BOLD_CLOSE}")
    );

    let six = rendered(|inline, out| write_heading(inline, HeadingLevel::Six, "deep", out).unwrap());
    assert_eq!(six, format!("{DIM_OPEN}deep{BOLD_CLOSE}"));
}

#[test]
fn a_heading_does_not_let_its_own_bold_end_partway() {
    let heading = rendered(|inline, out| write_heading(inline, HeadingLevel::Two, "a **b** c", out).unwrap());
    assert_eq!(heading, format!("{BOLD_OPEN}a b c{BOLD_CLOSE}"));
}

#[test]
fn a_quote_is_drawn_behind_one_rule_per_level() {
    let quote = rendered(|inline, out| {
        write_blockquote_line(
            inline,
            Theme::trogonai_dark(),
            BlockquotePrefix { indent: 2, depth: 2 },
            "said",
            LineTermination::EndOfInput,
            out,
        )
        .unwrap();
    });
    let rule = format!("{DIM_OPEN}{VERTICAL_RULE_PREFIX}{DIM_CLOSE}");
    assert_eq!(quote, format!("  {rule}{rule}said"));
}

#[test]
fn a_line_that_is_continued_does_not_show_what_continues_it() {
    let broken = rendered(|inline, out| {
        write_definition_line(inline, r"term\", LineTermination::Newline, out).unwrap();
    });
    assert_eq!(broken, format!("{DIM_OPEN}  {DIM_CLOSE}term\n"));

    let last = rendered(|inline, out| {
        write_definition_line(inline, r"term\", LineTermination::EndOfInput, out).unwrap();
    });
    assert_eq!(last, format!("{DIM_OPEN}  {DIM_CLOSE}term\\\n"));
}

#[test]
fn a_ticked_box_reads_against_the_terminal_it_is_drawn_on() {
    let mut dark = String::new();
    write_task_list_marker(
        Theme::trogonai_dark(),
        TaskItem {
            completed: true,
            has_separator: true,
            content: "done",
        },
        &mut dark,
    );
    let dark_theme = Theme::trogonai_dark();
    assert_eq!(
        dark,
        format!(
            "{}{TASK_COMPLETED_MARKER}{} ",
            dark_theme.task_completed_open,
            dark_theme.task_completed_close()
        )
    );

    let mut light = String::new();
    write_task_list_marker(
        Theme::trogonai_light(),
        TaskItem {
            completed: true,
            has_separator: true,
            content: "done",
        },
        &mut light,
    );
    assert_ne!(dark, light);
}

#[test]
fn a_box_written_with_nothing_after_it_does_not_eat_the_next_character() {
    let mut out = String::new();
    write_task_list_marker(
        Theme::trogonai_dark(),
        TaskItem {
            completed: false,
            has_separator: false,
            content: "todo",
        },
        &mut out,
    );
    assert_eq!(out, format!("{DIM_OPEN}{TASK_PENDING_MARKER}{DIM_CLOSE}"));
}

#[test]
fn a_table_lines_its_columns_up() {
    let table = rendered(|inline, out| {
        render_table(inline, "| a | bb |\n| --- | ---: |\n| 1 | 2 |", out).unwrap();
    });
    let rows: Vec<&str> = table.lines().collect();
    assert_eq!(
        rows[0],
        format!("{BOLD_OPEN}a{BOLD_CLOSE}{TABLE_COLUMN_SEP}{BOLD_OPEN}bb{BOLD_CLOSE}")
    );
    assert_eq!(
        rows[1],
        format!("{TABLE_HORIZ}{TABLE_JUNCTION}{TABLE_HORIZ}{TABLE_HORIZ}")
    );
    assert_eq!(rows[2], format!("1{TABLE_COLUMN_SEP} 2"));
}

#[test]
fn a_row_short_of_cells_is_still_as_wide_as_the_table() {
    let table = rendered(|inline, out| {
        render_table(inline, "| a | b |\n| --- | --- |\n| 1 |", out).unwrap();
    });
    let rows: Vec<&str> = table.lines().collect();
    assert_eq!(rows[2], format!("1{TABLE_COLUMN_SEP} "));
}

#[test]
fn an_escaped_pipe_stays_in_the_cell_it_was_written_in() {
    let mut ids = LinkIds::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    let parsed = parse_table_payload(&mut inline, "| a \\| b | c |\n| --- | --- |").unwrap();
    assert_eq!(parsed.column_count, 2);
    assert_eq!(parsed.rows[0].cells, vec!["a | b".to_owned(), "c".to_owned()]);
}

#[test]
fn the_row_that_says_how_columns_line_up_is_read_rather_than_shown() {
    let mut ids = LinkIds::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    let parsed = parse_table_payload(&mut inline, "| a | b | c |\n| :-- | :-: | --: |\n| 1 | 2 | 3 |").unwrap();
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(
        parsed.alignments,
        vec![
            TableColumnAlign::Left,
            TableColumnAlign::Center,
            TableColumnAlign::Right
        ]
    );
}

#[test]
fn a_header_cell_keeps_its_bold_across_emphasis_of_its_own() {
    let mut out = String::new();
    write_table_header_cell(&mut out, &format!("a{BOLD_CLOSE}b"));
    assert_eq!(out, format!("{BOLD_OPEN}a{BOLD_CLOSE}{BOLD_OPEN}b{BOLD_CLOSE}"));
}

#[test]
fn a_footnote_of_several_lines_lines_up_under_its_first() {
    let mut ids = LinkIds::new();
    let mut numbering = Numbering { handed_out: 0 };
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    inline.footnotes = Some(&mut numbering);
    let mut out = String::new();
    let number = FootnoteNumber::new(7);
    write_footnote_definition_marker(&mut out, number);
    write_footnote_body(&mut inline, "first\nsecond", number, &mut out).unwrap();
    assert_eq!(
        out,
        format!("{DIM_OPEN}[7] {DIM_CLOSE}first\n{DIM_OPEN}    {DIM_CLOSE}second\n")
    );
}

#[test]
fn a_code_block_is_drawn_behind_a_rule() {
    let mut out = String::new();
    render_code_block_payload(
        &CodeBlockPayload {
            language: "rust".to_owned(),
            code: "one\ntwo\n".to_owned(),
        },
        &mut out,
    );
    let rule = format!("{DIM_OPEN}{VERTICAL_RULE_PREFIX}{DIM_CLOSE}");
    assert_eq!(out, format!("{rule}one\n{rule}two\n"));
}

#[test]
fn a_table_with_nothing_in_it_renders_nothing() {
    let table = rendered(|inline, out| render_table(inline, "", out).unwrap());
    assert!(table.is_empty());
}

#[test]
fn a_cell_measures_by_what_is_seen_rather_than_by_what_is_written() {
    let table = rendered(|inline, out| {
        render_table(inline, "| `x` | b |\n| --- | --- |\n| yy | z |", out).unwrap();
    });
    let rows: Vec<&str> = table.lines().collect();
    assert!(rows[0].contains(Theme::trogonai_dark().inline_code_close()));
    assert_eq!(
        rows[1],
        format!("{TABLE_HORIZ}{TABLE_HORIZ}{TABLE_JUNCTION}{TABLE_HORIZ}")
    );
}
