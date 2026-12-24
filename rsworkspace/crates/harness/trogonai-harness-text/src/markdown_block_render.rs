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
    CodeBlockPayload, FootnoteNumber, SinkFailureError, TableColumnAlign, TablePayload, TableRow,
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
fn write_inline_plain(inline: &mut Inline<'_>, text: &str, out: &mut String) -> Result<(), SinkFailureError> {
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
) -> Result<(), SinkFailureError> {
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
) -> Result<(), SinkFailureError> {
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
) -> Result<bool, SinkFailureError> {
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
) -> Result<bool, SinkFailureError> {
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
) -> Result<(), SinkFailureError> {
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
) -> Result<(), SinkFailureError> {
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
pub fn parse_table_payload(inline: &mut Inline<'_>, buf: &str) -> Result<TablePayload, SinkFailureError> {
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
pub fn render_table(inline: &mut Inline<'_>, buf: &str, out: &mut String) -> Result<(), SinkFailureError> {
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
) -> Result<(), SinkFailureError> {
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
mod tests;
