//! Rendering of the markdown blocks a line belongs to.
//!
//! Headings, quotes, task markers, tables, footnote bodies and code blocks:
//! everything whose shape spans more than the run of text [`Inline`] renders.

use core::mem;

use crate::markdown::{
    LineTermination, is_escaped_punctuation_at, left_trim, lines, nth_line, without_hard_break_marker,
};
use crate::markdown_ansi::{
    BOLD_CLOSE, BOLD_OPEN, BULLET_MARKER, DIM_CLOSE, DIM_OPEN, TABLE_COLUMN_SEP, TABLE_HORIZ, TABLE_JUNCTION,
    TASK_COMPLETED_MARKER, TASK_PENDING_MARKER, Theme, UNDERLINE_CLOSE, UNDERLINE_OPEN, VERTICAL_RULE_PREFIX,
    write_dim,
};
use crate::markdown_block::{
    BlockquotePrefix, HeadingLevel, TaskItem, parse_atx_heading, parse_ordered_item, parse_task_item,
    parse_unordered_item,
};
use crate::markdown_inline::{Inline, SurroundingUnderline};
use crate::markdown_payload::{
    CodeBlockPayload, FootnoteNumber, SinkFailure, TableColumnAlign, TablePayload, TableRow,
};
use crate::width::visible_width_ignoring_ansi;

/// Which of a table's rows is being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    /// The first row, which names the columns.
    Header,
    /// Any row after it.
    Body,
}

impl RowKind {
    const fn of_index(index: usize) -> Self {
        if index == 0 { Self::Header } else { Self::Body }
    }

    const fn alignment(self, declared: TableColumnAlign) -> TableColumnAlign {
        match self {
            Self::Header => TableColumnAlign::Left,
            Self::Body => declared,
        }
    }
}

fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

/// Renders text that is not itself inside an underlined run.
fn write_inline_plain(inline: &mut Inline<'_>, text: &str, out: &mut String) -> Result<(), SinkFailure> {
    let previous = mem::replace(&mut inline.underline, SurroundingUnderline::Absent);
    let result = inline.write(text, out);
    inline.underline = previous;
    result
}

/// Renders a heading, styled by how deep it is.
///
/// Bold markers inside a heading are taken out rather than honoured, because a
/// heading is already bold and a second layer would end the first one partway
/// through.
pub fn write_heading(
    inline: &mut Inline<'_>,
    level: HeadingLevel,
    content: &str,
    out: &mut String,
) -> Result<(), SinkFailure> {
    match level {
        HeadingLevel::One => {
            out.push_str(BOLD_OPEN);
            out.push_str(UNDERLINE_OPEN);
        }
        HeadingLevel::Two => out.push_str(BOLD_OPEN),
        HeadingLevel::Three => out.push_str(UNDERLINE_OPEN),
        HeadingLevel::Four => {
            out.push_str(BOLD_OPEN);
            out.push_str(DIM_OPEN);
        }
        HeadingLevel::Five => {
            out.push_str(DIM_OPEN);
            out.push_str(UNDERLINE_OPEN);
        }
        HeadingLevel::Six => out.push_str(DIM_OPEN),
    }

    let underlined = match level {
        HeadingLevel::One | HeadingLevel::Three | HeadingLevel::Five => SurroundingUnderline::Present,
        HeadingLevel::Two | HeadingLevel::Four | HeadingLevel::Six => SurroundingUnderline::Absent,
    };
    let previous = mem::replace(&mut inline.underline, underlined);
    let rendered = inline.write_without_bold(content, out);
    inline.underline = previous;
    rendered?;

    match level {
        HeadingLevel::One => {
            out.push_str(UNDERLINE_CLOSE);
            out.push_str(BOLD_CLOSE);
        }
        HeadingLevel::Two | HeadingLevel::Four | HeadingLevel::Six => out.push_str(BOLD_CLOSE),
        HeadingLevel::Three => out.push_str(UNDERLINE_CLOSE),
        HeadingLevel::Five => {
            out.push_str(UNDERLINE_CLOSE);
            out.push_str(DIM_CLOSE);
        }
    }
    Ok(())
}

/// Renders a quoted line behind as many rules as it is deep.
pub fn write_blockquote_line(
    inline: &mut Inline<'_>,
    theme: Theme,
    blockquote: BlockquotePrefix,
    content: &str,
    termination: LineTermination,
    out: &mut String,
) -> Result<(), SinkFailure> {
    push_spaces(out, blockquote.indent);
    for _ in 0..blockquote.depth {
        write_dim(out, VERTICAL_RULE_PREFIX);
    }
    write_quoted_block_content(inline, theme, content, termination, out)
}

/// Renders an unordered, ordered, or task list line without a trailing newline.
///
/// Returns false when `line` is not a list item.
pub fn write_list_line(
    inline: &mut Inline<'_>,
    theme: Theme,
    line: &str,
    termination: LineTermination,
    out: &mut String,
) -> Result<bool, SinkFailure> {
    write_list_line_aligned(inline, theme, line, termination, OrderedMarkerAlignment::Source, out)
}

#[derive(Clone, Copy)]
pub(crate) enum OrderedMarkerAlignment {
    Source,
    Right,
}

pub(crate) fn ordered_marker_padding(marker: &str) -> usize {
    4_usize.saturating_sub(marker.len())
}

pub(crate) fn write_list_line_aligned(
    inline: &mut Inline<'_>,
    theme: Theme,
    line: &str,
    termination: LineTermination,
    alignment: OrderedMarkerAlignment,
    out: &mut String,
) -> Result<bool, SinkFailure> {
    if let Some(parsed) = parse_unordered_item(line) {
        out.push_str(parsed.indent);
        if let Some(task) = parse_task_item(parsed.content) {
            write_task_list_marker(theme, task, out);
            write_inline_plain(inline, without_hard_break_marker(task.content, termination), out)?;
            return Ok(true);
        }
        write_dim(out, BULLET_MARKER);
        write_inline_plain(inline, without_hard_break_marker(parsed.content, termination), out)?;
        return Ok(true);
    }
    if let Some(parsed) = parse_ordered_item(line) {
        out.push_str(parsed.indent);
        if matches!(alignment, OrderedMarkerAlignment::Right) {
            push_spaces(out, ordered_marker_padding(parsed.marker));
        }
        write_dim(out, parsed.marker);
        out.push(' ');
        if let Some(task) = parse_task_item(parsed.content) {
            write_task_list_marker(theme, task, out);
            write_inline_plain(inline, without_hard_break_marker(parsed.content, termination), out)?;
            return Ok(true);
        }
        write_inline_plain(inline, without_hard_break_marker(parsed.content, termination), out)?;
        return Ok(true);
    }
    Ok(false)
}

fn write_quoted_block_content(
    inline: &mut Inline<'_>,
    theme: Theme,
    content: &str,
    termination: LineTermination,
    out: &mut String,
) -> Result<(), SinkFailure> {
    let content = without_hard_break_marker(content, termination);
    if let Some(header) = parse_atx_heading(content) {
        return write_heading(inline, header.level, header.content, out);
    }
    if write_list_line(inline, theme, content, termination, out)? {
        return Ok(());
    }
    write_inline_plain(inline, content, out)
}

/// Renders the body of a definition, indented under the term it defines.
pub fn write_definition_line(
    inline: &mut Inline<'_>,
    body: &str,
    termination: LineTermination,
    out: &mut String,
) -> Result<(), SinkFailure> {
    write_dim(out, "  ");
    write_inline_plain(inline, without_hard_break_marker(body, termination), out)?;
    out.push('\n');
    Ok(())
}

/// Renders the box in front of a task, ticked or not.
pub fn write_task_list_marker(theme: Theme, task: TaskItem<'_>, out: &mut String) {
    if task.completed {
        out.push_str(&theme.task_completed_open);
        out.push_str(TASK_COMPLETED_MARKER);
        out.push_str(theme.task_completed_close());
        if task.has_separator {
            out.push(' ');
        }
        return;
    }

    out.push_str(DIM_OPEN);
    out.push_str(TASK_PENDING_MARKER);
    if task.has_separator {
        out.push(' ');
    }
    out.push_str(DIM_CLOSE);
}

/// The cells of one row of a pipe table.
///
/// The outer pipes are optional and the inner ones can be escaped, so a cell
/// holding a `\|` keeps it rather than being split in two.
fn split_cells(line: &str) -> Vec<&str> {
    let mut rest = left_trim(line);
    if let Some(after) = rest.strip_prefix('|') {
        rest = after;
    }
    while rest.ends_with(' ') || rest.ends_with('\t') {
        rest = &rest[..rest.len() - 1];
    }
    if rest.ends_with('|') && !is_escaped_punctuation_at(rest, rest.len() - 1) {
        rest = &rest[..rest.len() - 1];
    }

    let bytes = rest.as_bytes();
    let mut cells = Vec::new();
    let mut cell_start = 0;
    let mut index = 0;
    while index <= bytes.len() {
        if index == bytes.len() || (bytes[index] == b'|' && !is_escaped_punctuation_at(rest, index)) {
            cells.push(trim_cell(&rest[cell_start..index]));
            cell_start = index + 1;
        }
        index += 1;
    }
    cells
}

fn trim_cell(cell: &str) -> &str {
    cell.trim_matches(|scalar| scalar == ' ' || scalar == '\t')
}

/// What the row of colons under the header says each column's alignment is.
fn parse_column_alignments(buf: &str, column_count: usize) -> Vec<TableColumnAlign> {
    let mut alignments = vec![TableColumnAlign::Left; column_count];
    let Some(separator) = nth_line(buf, 1) else {
        return alignments;
    };

    for (column, cell) in split_cells(separator).into_iter().enumerate() {
        let Some(slot) = alignments.get_mut(column) else {
            break;
        };
        let trimmed = trim_cell(cell);
        if trimmed.is_empty() {
            continue;
        }
        let starts = trimmed.starts_with(':');
        let ends = trimmed.ends_with(':');
        *slot = if starts && ends {
            TableColumnAlign::Center
        } else if ends {
            TableColumnAlign::Right
        } else {
            TableColumnAlign::Left
        };
    }
    alignments
}

/// Reads a pipe table into the rendered cells it is made of.
///
/// The row of colons under the header says how the columns line up rather than
/// holding anything to show, so it is read for its alignments and skipped.
pub fn parse_table_payload(inline: &mut Inline<'_>, buf: &str) -> Result<TablePayload, SinkFailure> {
    let mut rows: Vec<TableRow> = Vec::new();
    for (line_index, line) in lines(buf).enumerate() {
        if line_index == 1 {
            continue;
        }
        let mut cells = Vec::new();
        for raw in split_cells(line) {
            let mut rendered = String::new();
            write_inline_plain(inline, raw, &mut rendered)?;
            cells.push(rendered);
        }
        rows.push(TableRow { cells });
    }

    let column_count = rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    let alignments = parse_column_alignments(buf, column_count);
    Ok(TablePayload {
        rows,
        alignments,
        column_count,
    })
}

/// Renders a pipe table, aligned into columns.
pub fn render_table(inline: &mut Inline<'_>, buf: &str, out: &mut String) -> Result<(), SinkFailure> {
    let table = parse_table_payload(inline, buf)?;
    render_table_payload(&table, out);
    Ok(())
}

/// Renders a table that was read earlier.
pub fn render_table_payload(table: &TablePayload, out: &mut String) {
    if table.rows.is_empty() || table.column_count == 0 {
        return;
    }

    let widths = column_widths(&table.rows, table.column_count);
    for (row_index, row) in table.rows.iter().enumerate() {
        let kind = RowKind::of_index(row_index);
        write_row(&row.cells, &widths, &table.alignments, kind, out);
        if kind == RowKind::Header {
            write_table_separator(&widths, out);
        }
    }
}

/// How wide each column has to be for the widest cell in it to fit.
fn column_widths(rows: &[TableRow], column_count: usize) -> Vec<usize> {
    let mut widths = vec![0usize; column_count];
    for row in rows {
        for (column, cell) in row.cells.iter().enumerate() {
            let Some(slot) = widths.get_mut(column) else {
                break;
            };
            *slot = (*slot).max(visible_width_ignoring_ansi(cell));
        }
    }
    widths
}

fn write_row(cells: &[String], widths: &[usize], alignments: &[TableColumnAlign], kind: RowKind, out: &mut String) {
    for (column, col_width) in widths.iter().copied().enumerate() {
        if column > 0 {
            out.push_str(TABLE_COLUMN_SEP);
        }

        let Some(cell) = cells.get(column) else {
            push_spaces(out, col_width);
            continue;
        };

        let declared = alignments.get(column).copied().unwrap_or_default();
        let pad = col_width.saturating_sub(visible_width_ignoring_ansi(cell));
        let left_pad = match kind.alignment(declared) {
            TableColumnAlign::Left => 0,
            TableColumnAlign::Right => pad,
            TableColumnAlign::Center => pad / 2,
        };

        push_spaces(out, left_pad);
        match kind {
            RowKind::Header => write_table_header_cell(out, cell),
            RowKind::Body => out.push_str(cell),
        }
        push_spaces(out, pad - left_pad);
    }
    out.push('\n');
}

/// Renders a header cell, keeping it bold all the way across.
///
/// A cell holding emphasis of its own closes bold partway through, which would
/// leave the rest of the heading unstyled, so every close is reopened.
pub fn write_table_header_cell(out: &mut String, cell: &str) {
    out.push_str(BOLD_OPEN);
    let mut remaining = cell;
    while let Some(close_index) = remaining.find(BOLD_CLOSE) {
        out.push_str(&remaining[..close_index]);
        out.push_str(BOLD_CLOSE);
        out.push_str(BOLD_OPEN);
        remaining = &remaining[close_index + BOLD_CLOSE.len()..];
    }
    out.push_str(remaining);
    out.push_str(BOLD_CLOSE);
}

fn write_table_separator(widths: &[usize], out: &mut String) {
    for (column, col_width) in widths.iter().copied().enumerate() {
        if column > 0 {
            out.push_str(TABLE_JUNCTION);
        }
        for _ in 0..col_width {
            out.push_str(TABLE_HORIZ);
        }
    }
    out.push('\n');
}

fn footnote_marker(number: FootnoteNumber) -> String {
    format!("[{number}] ")
}

/// Renders the number a footnote's definition is listed under.
pub fn write_footnote_definition_marker(out: &mut String, number: FootnoteNumber) {
    write_dim(out, &footnote_marker(number));
}

/// Renders what a footnote says, under the number it is listed as.
///
/// Every line after the first is indented to where the first one's text begins,
/// so a footnote of several lines reads as one block rather than as several
/// unrelated ones.
pub fn write_footnote_body(
    inline: &mut Inline<'_>,
    body: &str,
    number: FootnoteNumber,
    out: &mut String,
) -> Result<(), SinkFailure> {
    let indent = " ".repeat(footnote_marker(number).len());
    let mut start = 0;
    let mut is_first = true;
    while start <= body.len() {
        let end = body[start..].find('\n').map_or(body.len(), |offset| start + offset);
        if !is_first {
            out.push('\n');
            write_dim(out, &indent);
        }
        write_inline_plain(inline, &body[start..end], out)?;
        if end == body.len() {
            break;
        }
        is_first = false;
        start = end + 1;
    }
    out.push('\n');
    Ok(())
}

/// Renders a code block behind a rule, so its lines are not read as prose.
pub fn render_code_block_payload(block: &CodeBlockPayload, out: &mut String) {
    for line in lines(&block.code) {
        write_dim(out, VERTICAL_RULE_PREFIX);
        out.push_str(line);
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown_inline::LinkIds;
    use crate::markdown_payload::FootnoteSink;

    struct Numbering {
        handed_out: usize,
    }

    impl FootnoteSink for Numbering {
        fn register(&mut self, _label: &str) -> Result<FootnoteNumber, SinkFailure> {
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
}
