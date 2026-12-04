//! Question-panel and resolved-answer rendering.
//!
//! Renderer-owned borrowed views keep this crate below the agent state that supplies them.

use std::fmt::Write as _;

use trogonai_harness_text::width::{display_unit_at, prefix_by_width, prefix_by_width_ignoring_ansi, visible_width};
use trogonai_harness_types::question::QuestionAnswer;

use crate::facade::{BOLD_STYLE, RESET_STYLE, RenderTheme};
use crate::question_freeform_layout::{
    OPTION_ROW_INDENT, content_width, line_count, next_line, normalized_cursor, option_prefix_width,
};

mod constants;
use constants::{FREEFORM_OPTION_LABEL, REVERSE_STYLE};

/// One option in a question-panel projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuestionPanelOption<'a> {
    /// Text shown for the option.
    pub label: &'a str,
    /// Optional explanatory text.
    pub description: Option<&'a str>,
    /// Whether this option accepts typed text.
    pub is_freeform: bool,
}

/// The active entry in a question-panel projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuestionPanelEntry<'a> {
    /// Question text.
    pub question: &'a str,
    /// Available options.
    pub options: &'a [QuestionPanelOption<'a>],
    /// Highlighted option index.
    pub choice_index: usize,
    /// Text entered in the freeform option.
    pub freeform_buffer: &'a str,
    /// Byte cursor in the freeform text.
    pub freeform_cursor: usize,
}

/// Borrowed state required to render a question panel.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QuestionPanel<'a> {
    /// Current entry, or none after the batch has resolved.
    pub current: Option<QuestionPanelEntry<'a>>,
}

/// Measures the serialized rows occupied by a question panel.
#[must_use]
pub fn question_panel_rows_for_layout(projection: QuestionPanel<'_>, cols: u16) -> u16 {
    let Some(entry) = projection.current else {
        return 1;
    };
    let row_budget = usize::from(cols);
    let question_width = question_text_width(row_budget);
    let mut count = 2usize.saturating_add(wrapped_text_line_count(entry.question, question_width, question_width));
    for (index, option) in entry.options.iter().enumerate() {
        count = count.saturating_add(question_option_line_count(entry, *option, index, row_budget));
    }
    u16::try_from(count).unwrap_or(u16::MAX)
}

/// Returns the next newline-delimited panel row and advances `start`.
#[must_use]
pub fn next_panel_line<'a>(text: &'a str, start: &mut usize) -> &'a str {
    if *start >= text.len() {
        return "";
    }
    let line_end = text[*start..]
        .find('\n')
        .map_or(text.len(), |relative| *start + relative);
    let line = &text[*start..line_end];
    *start = if line_end < text.len() {
        line_end + 1
    } else {
        text.len()
    };
    line
}

/// Serializes the active question panel.
#[must_use]
pub fn compose_question_panel_text(projection: QuestionPanel<'_>, cols: u16, theme: &RenderTheme) -> String {
    let row_budget = usize::from(cols);
    let mut output = String::new();
    let Some(entry) = projection.current else {
        output.push('\n');
        return output;
    };

    write_question_panel_question(&mut output, entry.question, row_budget);
    output.push('\n');
    for (index, option) in entry.options.iter().enumerate() {
        write_question_panel_option_line(&mut output, entry, *option, index, row_budget, theme);
    }
    output.push('\n');
    output
}

fn write_question_panel_question(output: &mut String, question: &str, row_budget: usize) {
    let content_width = question_text_width(row_budget);
    let mut start = 0;
    let mut first = true;
    while first || start < question.len() {
        let line = if question.is_empty() {
            WrappedTextLine {
                content_end: 0,
                next_start: 0,
            }
        } else {
            next_wrapped_text_line(question, start, content_width)
        };
        let _ = writeln!(
            output,
            "  {BOLD_STYLE}{}{RESET_STYLE}",
            &question[start..line.content_end]
        );
        if question.is_empty() {
            break;
        }
        first = false;
        start = line.next_start;
    }
}

const fn question_text_width(row_budget: usize) -> usize {
    let width = row_budget.saturating_sub(2);
    if width == 0 { 1 } else { width }
}

fn write_question_panel_option_line(
    output: &mut String,
    entry: QuestionPanelEntry<'_>,
    option: QuestionPanelOption<'_>,
    index: usize,
    row_budget: usize,
    theme: &RenderTheme,
) {
    let selected = index == entry.choice_index;
    let option_style: &str = if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    };
    let ordinal = format!("{}) ", index.saturating_add(1));
    let prefix_width = option_prefix_width(index);

    if selected && option.is_freeform {
        write_selected_freeform_option_lines(output, entry, &ordinal, prefix_width, row_budget, theme);
        return;
    }

    let label = question_option_label(entry, option);
    let description = option.description.unwrap_or("");
    let has_description = !description.is_empty();
    let description_col = if has_description {
        question_description_column(row_budget)
    } else {
        0
    };
    let widths = question_option_label_widths(index, row_budget, has_description);

    if description_col > 0 {
        let description_width = row_budget.saturating_sub(description_col).max(1);
        let description_indent = description_col - 1;
        let mut label_start = 0;
        let mut description_start = 0;
        let mut row_index = 0;
        while row_index == 0 || label_start < label.len() || description_start < description.len() {
            let label_available = row_index == 0 || label_start < label.len();
            let label_line = if !label_available || label.is_empty() {
                WrappedTextLine {
                    content_end: label_start,
                    next_start: label_start,
                }
            } else {
                next_wrapped_text_line(
                    label,
                    label_start,
                    if row_index == 0 {
                        widths.first
                    } else {
                        widths.continuation
                    },
                )
            };
            let description_available = description_start < description.len();
            let description_line = if description_available {
                next_wrapped_text_line(description, description_start, description_width)
            } else {
                WrappedTextLine {
                    content_end: description_start,
                    next_start: description_start,
                }
            };

            if row_index == 0 {
                output.push_str(option_style);
                output.push_str(OPTION_ROW_INDENT);
                output.push_str(&ordinal);
            } else {
                push_spaces(output, prefix_width);
                output.push_str(option_style);
            }
            if label_available {
                output.push_str(&label[label_start..label_line.content_end]);
            }
            output.push_str(RESET_STYLE);

            if description_available {
                let visible = prefix_width
                    + if label_available {
                        visible_width(&label[label_start..label_line.content_end])
                    } else {
                        0
                    };
                if visible < description_indent {
                    push_spaces(output, description_indent - visible);
                } else {
                    output.push(' ');
                }
                output.push_str(&theme.dim_style);
                output.push_str(&description[description_start..description_line.content_end]);
                output.push_str(RESET_STYLE);
            }
            output.push('\n');

            if label_available {
                label_start = label_line.next_start;
            }
            if description_available {
                description_start = description_line.next_start;
            }
            row_index += 1;
        }
        return;
    }

    let mut start = 0;
    let mut first = true;
    while first || start < label.len() {
        let line = if label.is_empty() {
            WrappedTextLine {
                content_end: 0,
                next_start: 0,
            }
        } else {
            next_wrapped_text_line(label, start, if first { widths.first } else { widths.continuation })
        };
        if first {
            output.push_str(option_style);
            output.push_str(OPTION_ROW_INDENT);
            output.push_str(&ordinal);
        } else {
            push_spaces(output, prefix_width);
            output.push_str(option_style);
        }
        output.push_str(&label[start..line.content_end]);
        output.push_str(RESET_STYLE);
        output.push('\n');
        if label.is_empty() {
            break;
        }
        first = false;
        start = line.next_start;
    }

    if has_description {
        let description_width = row_budget.saturating_sub(prefix_width).max(1);
        let mut description_start = 0;
        while description_start < description.len() {
            let line = next_wrapped_text_line(description, description_start, description_width);
            push_spaces(output, prefix_width);
            output.push_str(&theme.dim_style);
            output.push_str(&description[description_start..line.content_end]);
            output.push_str(RESET_STYLE);
            output.push('\n');
            description_start = line.next_start;
        }
    }
}

fn question_option_line_count(
    entry: QuestionPanelEntry<'_>,
    option: QuestionPanelOption<'_>,
    index: usize,
    row_budget: usize,
) -> usize {
    if index == entry.choice_index && option.is_freeform {
        return line_count(
            entry.freeform_buffer,
            entry.freeform_cursor,
            content_width(entry.choice_index, row_budget),
        );
    }

    let description = option.description.unwrap_or("");
    let has_description = !description.is_empty();
    let widths = question_option_label_widths(index, row_budget, has_description);
    let label_lines = wrapped_text_line_count(question_option_label(entry, option), widths.first, widths.continuation);
    if !has_description {
        return label_lines;
    }

    let description_col = question_description_column(row_budget);
    let description_width = if description_col > 0 {
        row_budget.saturating_sub(description_col).max(1)
    } else {
        row_budget.saturating_sub(option_prefix_width(index)).max(1)
    };
    let description_lines = wrapped_text_line_count(description, description_width, description_width);
    if description_col > 0 {
        label_lines.max(description_lines)
    } else {
        label_lines.saturating_add(description_lines)
    }
}

fn question_option_label<'a>(entry: QuestionPanelEntry<'a>, option: QuestionPanelOption<'a>) -> &'a str {
    if !option.is_freeform {
        option.label
    } else if entry.freeform_buffer.is_empty() {
        FREEFORM_OPTION_LABEL
    } else {
        entry.freeform_buffer
    }
}

#[derive(Clone, Copy)]
struct QuestionOptionLabelWidths {
    first: usize,
    continuation: usize,
}

fn question_option_label_widths(index: usize, row_budget: usize, has_description: bool) -> QuestionOptionLabelWidths {
    let prefix_width = option_prefix_width(index);
    let description_col = if has_description {
        question_description_column(row_budget)
    } else {
        0
    };
    let label_end = if description_col > prefix_width.saturating_add(2) {
        description_col - 2
    } else {
        row_budget
    };
    let first = label_end.saturating_sub(prefix_width).max(1);
    QuestionOptionLabelWidths {
        first,
        continuation: if description_col > 0 {
            first
        } else {
            row_budget.saturating_sub(prefix_width).max(1)
        },
    }
}

#[derive(Clone, Copy)]
struct WrappedTextLine {
    content_end: usize,
    next_start: usize,
}

fn wrapped_text_line_count(text: &str, first_width: usize, continuation_width: usize) -> usize {
    if text.is_empty() {
        return 1;
    }
    let mut count = 0usize;
    let mut start = 0;
    while start < text.len() {
        let line = next_wrapped_text_line(text, start, if count == 0 { first_width } else { continuation_width });
        start = line.next_start;
        count = count.saturating_add(1);
    }
    count.max(1)
}

fn next_wrapped_text_line(text: &str, start: usize, content_width: usize) -> WrappedTextLine {
    if start >= text.len() {
        return WrappedTextLine {
            content_end: text.len(),
            next_start: text.len(),
        };
    }
    let segment_end = text[start..].find('\n').map_or(text.len(), |relative| start + relative);
    let segment = &text[start..segment_end];
    let prefix = wrap_cut_ignoring_ansi(segment, content_width);
    if prefix.len() < segment.len() {
        if !prefix.is_empty() {
            let content_end = start + prefix.len();
            let mut next_start = content_end;
            while matches!(text.as_bytes().get(next_start), Some(b' ' | b'\t')) && next_start < segment_end {
                next_start += 1;
            }
            return WrappedTextLine {
                content_end,
                next_start,
            };
        }
        let unit = display_unit_at(text, start);
        let end = start.saturating_add(unit.byte_len()).min(segment_end);
        return WrappedTextLine {
            content_end: end,
            next_start: end,
        };
    }
    WrappedTextLine {
        content_end: segment_end,
        next_start: if segment_end < text.len() {
            segment_end + 1
        } else {
            segment_end
        },
    }
}

fn wrap_cut_ignoring_ansi(text: &str, max_width: usize) -> &str {
    let prefix = prefix_by_width_ignoring_ansi(text, max_width);
    if prefix.len() == text.len() {
        return prefix;
    }
    prefix
        .as_bytes()
        .iter()
        .rposition(|byte| matches!(byte, b' ' | b'\t'))
        .filter(|index| *index > 0)
        .map_or(prefix, |index| &text[..index])
}

fn write_selected_freeform_option_lines(
    output: &mut String,
    entry: QuestionPanelEntry<'_>,
    ordinal: &str,
    prefix_width: usize,
    row_budget: usize,
    theme: &RenderTheme,
) {
    let buffer = entry.freeform_buffer;
    let cursor = normalized_cursor(buffer, entry.freeform_cursor);
    let content_width = content_width(entry.choice_index, row_budget);
    if buffer.is_empty() {
        output.push_str(&theme.selected_completion_style);
        output.push_str(OPTION_ROW_INDENT);
        output.push_str(ordinal);
        output.push_str(RESET_STYLE);
        output.push_str(REVERSE_STYLE);
        output.push(' ');
        output.push_str(RESET_STYLE);
        output.push('\n');
        return;
    }

    let mut start = 0;
    let mut first = true;
    let mut last_width = 0;
    let mut trailing_hard_break = false;
    while start < buffer.len() {
        let line = next_line(buffer, start, content_width);
        let end = line.content_end;
        last_width = visible_width(&buffer[start..end]);
        trailing_hard_break = line.hard_break && line.next_start == buffer.len();

        if first {
            output.push_str(&theme.selected_completion_style);
            output.push_str(OPTION_ROW_INDENT);
            output.push_str(ordinal);
        } else {
            push_spaces(output, prefix_width);
            output.push_str(&theme.selected_completion_style);
        }

        if cursor >= start && cursor < end {
            output.push_str(&buffer[start..cursor]);
            output.push_str(RESET_STYLE);
            output.push_str(REVERSE_STYLE);
            let cursor_unit = display_unit_at(buffer, cursor);
            let cursor_end = cursor.saturating_add(cursor_unit.byte_len()).min(end);
            output.push_str(&buffer[cursor..cursor_end]);
            output.push_str(RESET_STYLE);
            if cursor_end < end {
                output.push_str(&theme.selected_completion_style);
                output.push_str(&buffer[cursor_end..end]);
            }
        } else {
            output.push_str(&buffer[start..end]);
        }

        let cursor_needs_cell = (cursor == end && line.hard_break)
            || (line.next_start == buffer.len()
                && !line.hard_break
                && cursor == buffer.len()
                && last_width < content_width.get());
        if cursor_needs_cell {
            output.push_str(RESET_STYLE);
            output.push_str(REVERSE_STYLE);
            output.push(' ');
        }
        output.push_str(RESET_STYLE);
        output.push('\n');
        first = false;
        start = line.next_start;
    }

    if trailing_hard_break || (cursor == buffer.len() && last_width == content_width.get()) {
        push_spaces(output, prefix_width);
        output.push_str(REVERSE_STYLE);
        output.push(' ');
        output.push_str(RESET_STYLE);
        output.push('\n');
    }
}

const fn question_description_column(row_budget: usize) -> usize {
    if row_budget >= 72 {
        38
    } else if row_budget >= 52 {
        30
    } else {
        0
    }
}

/// Renders either a cancelled question batch or all of its answers.
#[must_use]
pub fn compose_question_resolutions(
    answers: &[QuestionAnswer],
    cancelled: bool,
    cols: u16,
    theme: &RenderTheme,
) -> String {
    if cancelled {
        return format!("{}▪{RESET_STYLE} Cancelled\n", theme.red_style);
    }
    compose_resolved_question_answers(answers, cols, theme)
}

/// Renders completed question-answer pairs for transcript replay.
#[must_use]
pub fn compose_resolved_question_answers(answers: &[QuestionAnswer], cols: u16, theme: &RenderTheme) -> String {
    let mut output = String::new();
    for (index, answer) in answers.iter().enumerate() {
        write_question_answer_resolution(
            &mut output,
            &answer.question,
            &answer.answer,
            index.saturating_add(1),
            cols,
            theme,
        );
    }
    output
}

fn write_question_answer_resolution(
    output: &mut String,
    question: &str,
    answer: &str,
    number: usize,
    cols: u16,
    theme: &RenderTheme,
) {
    let question_prefix = format!("  {number}) ");
    let indent = " ".repeat(visible_width(&question_prefix).min(16));
    write_resolution_field(output, &question_prefix, &indent, question, cols, None);
    write_resolution_field(output, &indent, &indent, answer, cols, Some(&theme.statusline_style));
}

fn write_resolution_field(
    output: &mut String,
    first_prefix: &str,
    continuation_prefix: &str,
    text: &str,
    cols: u16,
    style: Option<&str>,
) {
    let mut start = 0;
    let mut first = true;
    loop {
        let line_end = text[start..].find('\n').map_or(text.len(), |relative| start + relative);
        let prefix = if first { first_prefix } else { continuation_prefix };
        let budget = usize::from(cols).saturating_sub(visible_width(prefix));
        if let Some(row_style) = style {
            output.push_str(row_style);
        }
        output.push_str(prefix);
        write_truncated(output, &text[start..line_end], budget);
        if style.is_some() {
            output.push_str(RESET_STYLE);
        }
        output.push('\n');
        if line_end == text.len() {
            break;
        }
        start = line_end + 1;
        first = false;
    }
}

fn write_truncated(output: &mut String, text: &str, budget: usize) {
    if budget == 0 {
        return;
    }
    if visible_width(text) <= budget {
        output.push_str(text);
        return;
    }
    output.push_str(prefix_by_width(text, budget.saturating_sub(1)));
    output.push('…');
}

fn push_spaces(output: &mut String, count: usize) {
    output.extend(std::iter::repeat_n(' ', count));
}

#[cfg(test)]
mod tests;
