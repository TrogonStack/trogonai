//! Markdown rendered as it arrives, one chunk at a time.
//!
//! The renderer is fed bytes and answers with terminal text. What makes it more
//! than a line loop is that Markdown blocks span lines: a fenced block, a table,
//! a quote and a footnote definition all stay open across chunk boundaries, and
//! a chunk can end mid-line. The processor holds exactly the state those blocks
//! need and nothing else.
//!
//! Blocks a caller would rather draw itself are handed over instead of drawn:
//! see [`MarkdownCompletions`].

use core::mem;

use crate::markdown::{LineTermination, is_blank_line, left_trim, without_hard_break_marker};
use crate::markdown_ansi::{MAX_PIPE_BUFFER_BYTES, Theme, VERTICAL_RULE_PREFIX, write_dim, write_horizontal_rule};
use crate::markdown_block::{
    BlockquotePrefix, CodeFence, FootnoteDefinition, closes_code_fence, code_fence_language, definition_body,
    deindent_code_line, footnote_continuation_body, has_indented_code_prefix, is_horizontal_rule,
    is_lazy_blockquote_continuation, is_pipe_line, is_setext_candidate, is_table, parse_atx_heading, parse_blockquote,
    parse_code_fence, parse_footnote_definition, parse_ordered_item, parse_setext_underline, parse_unordered_item,
    strip_fence_indent,
};
use crate::markdown_block_render::{
    OrderedMarkerAlignment, ordered_marker_padding, parse_table_payload, render_table, write_blockquote_line,
    write_definition_line, write_footnote_body, write_footnote_definition_marker, write_heading,
    write_list_line_aligned,
};
use crate::markdown_inline::{Inline, LinkIds, SurroundingUnderline};
use crate::markdown_payload::{
    CodeBlockCompletion, CodeBlockPayload, FootnoteNumber, FootnoteSink, MarkdownCompletions, SinkFailureError,
    TableCompletion, TablePayload,
};

/// Assistant output that has been rendered and is waiting to be presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Terminal text, ready to write.
    Text(String),
    /// A table, for a presenter that draws its own.
    Table(TablePayload),
    /// A code block, for a presenter that draws its own.
    CodeBlock(CodeBlockPayload),
    /// A thematic break, which carries nothing beyond having happened.
    ThematicRule,
}

impl Event {
    /// Whether the text written so far has to reach the terminal before this
    /// event does, which is true of everything a presenter draws itself.
    #[must_use]
    pub const fn requires_text_drain(&self) -> bool {
        !matches!(self, Self::Text(_))
    }

    /// Roughly how much memory the event holds, for a queue that has to stop
    /// growing somewhere.
    #[must_use]
    pub fn retained_byte_count(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Table(table) => {
                let mut total = table.alignments.len();
                for row in &table.rows {
                    total = total.saturating_add(row.cells.len().saturating_mul(size_of::<String>()));
                    for cell in &row.cells {
                        total = total.saturating_add(cell.len());
                    }
                }
                total
            }
            Self::CodeBlock(block) => block.language.len().saturating_add(block.code.len()),
            Self::ThematicRule => 1,
        }
    }
}

#[derive(Debug, Default)]
struct Footnote {
    label: String,
    number: Option<FootnoteNumber>,
    body: String,
    has_definition: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActiveFootnote {
    index: usize,
    append_body: bool,
}

#[derive(Debug)]
struct OpenOrderedItem {
    content_column: usize,
    shift: usize,
}

/// The footnotes met so far, in the order they were first seen.
///
/// Separate from the processor because the inline renderer needs it while the
/// processor is still holding the line it is rendering.
#[derive(Debug, Default)]
struct Footnotes {
    notes: Vec<Footnote>,
    next_number: usize,
    active: Option<ActiveFootnote>,
}

impl Footnotes {
    fn find_or_append(&mut self, label: &str) -> usize {
        if let Some(index) = self.notes.iter().position(|note| note.label == label) {
            return index;
        }
        self.notes.push(Footnote {
            label: label.to_owned(),
            ..Footnote::default()
        });
        self.notes.len() - 1
    }
}

impl FootnoteSink for Footnotes {
    fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailureError> {
        let index = self.find_or_append(label);
        Ok(match self.notes[index].number {
            Some(number) => number,
            None => {
                self.next_number += 1;
                let number = FootnoteNumber::new(self.next_number);
                self.notes[index].number = Some(number);
                number
            }
        })
    }
}

/// Turns a stream of Markdown into terminal text.
///
/// Feed it with [`push`](Self::push) and close it with [`flush`](Self::flush):
/// the flush is what finishes a block the stream ended in the middle of, and it
/// is what writes the footnote definitions.
#[derive(Debug)]
pub struct MarkdownProcessor {
    /// How much contrast the terminal leaves to work with.
    pub theme: Theme,
    link_ids: LinkIds,
    line_buf: String,
    pending_top_level_line: String,
    pipe_buf: String,
    code_buf: String,
    code_language: String,
    in_code_block: bool,
    code_fence: Option<CodeFence>,
    in_pipe_block: bool,
    pipe_last_termination: LineTermination,
    active_blockquote: Option<BlockquotePrefix>,
    active_definition: bool,
    footnotes: Footnotes,
    previous_line_was_blank: bool,
    open_ordered_items: Vec<OpenOrderedItem>,
}

impl Default for MarkdownProcessor {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            link_ids: LinkIds::new(),
            line_buf: String::new(),
            pending_top_level_line: String::new(),
            pipe_buf: String::new(),
            code_buf: String::new(),
            code_language: String::new(),
            in_code_block: false,
            code_fence: None,
            in_pipe_block: false,
            pipe_last_termination: LineTermination::EndOfInput,
            active_blockquote: None,
            active_definition: false,
            footnotes: Footnotes::default(),
            previous_line_was_blank: true,
            open_ordered_items: Vec::new(),
        }
    }
}

impl MarkdownProcessor {
    /// A processor that has seen nothing yet.
    #[must_use]
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            ..Self::default()
        }
    }

    /// A processor that carries on numbering links where another left off.
    ///
    /// A terminal treats two links sharing an identifier as one underlined run,
    /// so two processors writing into the same terminal must not both start
    /// from zero.
    #[must_use]
    pub fn continuing(theme: Theme, link_ids: LinkIds) -> Self {
        Self {
            theme,
            link_ids,
            ..Self::default()
        }
    }

    /// Where link numbering has reached, to hand to the next processor.
    #[must_use]
    pub const fn link_ids(&self) -> LinkIds {
        self.link_ids
    }

    /// Forgets every open block, keeping only the theme and the link numbering.
    pub fn reset(&mut self) {
        *self = Self::continuing(self.theme.clone(), self.link_ids);
    }

    /// Reads a table out of pipe-table source.
    ///
    /// Links in the table are numbered from the same counter the processor
    /// renders with, so a table parsed here and text rendered there never share
    /// an identifier. Footnote references are left as written: a table read on
    /// its own has no list to number them into.
    pub fn parse_table(&mut self, source: &str) -> Result<TablePayload, SinkFailureError> {
        let mut inline = Inline::new(self.theme.clone(), &mut self.link_ids);
        parse_table_payload(&mut inline, source)
    }

    /// Renders `input`, which may begin or end mid-line.
    pub fn push(&mut self, input: &str, out: &mut String) -> Result<(), SinkFailureError> {
        self.push_with_completions(input, out, &mut MarkdownCompletions::default())
    }

    /// Renders `input`, handing finished tables to `completion`.
    pub fn push_with_table_completion(
        &mut self,
        input: &str,
        out: &mut String,
        completion: Option<&mut dyn TableCompletion>,
    ) -> Result<(), SinkFailureError> {
        self.push_with_completions(
            input,
            out,
            &mut MarkdownCompletions {
                table: completion,
                ..MarkdownCompletions::default()
            },
        )
    }

    /// Renders `input`, handing each finished block to whichever sink wants it.
    pub fn push_with_completions(
        &mut self,
        input: &str,
        out: &mut String,
        completions: &mut MarkdownCompletions<'_>,
    ) -> Result<(), SinkFailureError> {
        let mut rest = input;
        while let Some(index) = rest.find('\n') {
            let mut line = mem::take(&mut self.line_buf);
            line.push_str(&rest[..index]);
            rest = &rest[index + 1..];

            let content = line.strip_suffix('\r').unwrap_or(&line);
            let result = self.handle_line(content, LineTermination::Newline, out, completions);
            self.line_buf = line;
            result?;
            self.line_buf.clear();
        }
        self.line_buf.push_str(rest);
        Ok(())
    }

    /// Rebuilds block state from source that is already on screen.
    ///
    /// Nothing is written: the point is that the next chunk pushed renders as a
    /// continuation of what the reader can already see.
    pub fn restore_presented_prefix(&mut self, source: &str) -> Result<(), SinkFailureError> {
        self.reset();
        let mut discarded = String::new();
        self.push(source, &mut discarded)?;
        if !self.line_buf.is_empty() {
            let line = mem::take(&mut self.line_buf);
            let result = self.handle_line(
                &line,
                LineTermination::EndOfInput,
                &mut discarded,
                &mut MarkdownCompletions::default(),
            );
            self.line_buf = line;
            result?;
            self.line_buf.clear();
        }
        self.pending_top_level_line.clear();
        self.pipe_buf.clear();
        self.in_pipe_block = false;
        self.pipe_last_termination = LineTermination::EndOfInput;
        self.code_buf.clear();
        Ok(())
    }

    /// Finishes whatever block the stream ended inside, and writes the
    /// footnotes.
    pub fn flush(&mut self, out: &mut String) -> Result<(), SinkFailureError> {
        self.flush_with_completions(out, &mut MarkdownCompletions::default())
    }

    /// Finishes the stream, handing a table that was still open to `completion`.
    pub fn flush_with_table_completion(
        &mut self,
        out: &mut String,
        completion: Option<&mut dyn TableCompletion>,
    ) -> Result<(), SinkFailureError> {
        self.flush_with_completions(
            out,
            &mut MarkdownCompletions {
                table: completion,
                ..MarkdownCompletions::default()
            },
        )
    }

    /// Finishes the stream, handing each block that was still open to whichever
    /// sink wants it.
    pub fn flush_with_completions(
        &mut self,
        out: &mut String,
        completions: &mut MarkdownCompletions<'_>,
    ) -> Result<(), SinkFailureError> {
        let result = self.finish(out, completions);
        self.active_blockquote = None;
        self.active_definition = false;
        self.footnotes.active = None;
        self.open_ordered_items.clear();
        result
    }

    fn finish(&mut self, out: &mut String, completions: &mut MarkdownCompletions<'_>) -> Result<(), SinkFailureError> {
        let had_partial_line = !self.line_buf.is_empty();
        let len_before = out.len();
        if had_partial_line {
            let line = mem::take(&mut self.line_buf);
            let result = self.handle_line(&line, LineTermination::EndOfInput, out, completions);
            self.line_buf = line;
            result?;
            self.line_buf.clear();
        }
        self.flush_pending_top_level_line(out)?;
        if had_partial_line && out.len() > len_before && out.ends_with('\n') {
            out.pop();
        }
        if self.in_pipe_block {
            self.finalize_pipe_block(out, completions.table.as_deref_mut())?;
        }
        if self.in_code_block {
            self.finalize_code_block(out, completions.code.as_deref_mut())?;
            self.in_code_block = false;
            self.code_fence = None;
        }
        self.flush_footnotes(out)
    }

    fn inline(&mut self) -> Inline<'_> {
        Inline {
            theme: self.theme.clone(),
            underline: SurroundingUnderline::Absent,
            footnotes: Some(&mut self.footnotes),
            link_ids: &mut self.link_ids,
        }
    }

    fn handle_line(
        &mut self,
        line: &str,
        termination: LineTermination,
        out: &mut String,
        completions: &mut MarkdownCompletions<'_>,
    ) -> Result<(), SinkFailureError> {
        let result = self.classify_line(line, termination, out, completions);
        self.previous_line_was_blank = is_blank_line(line);
        result
    }

    fn classify_line(
        &mut self,
        line: &str,
        termination: LineTermination,
        out: &mut String,
        completions: &mut MarkdownCompletions<'_>,
    ) -> Result<(), SinkFailureError> {
        if self.in_code_block {
            self.active_definition = false;
            if let Some(fence) = self.code_fence {
                if closes_code_fence(line, fence) {
                    self.finalize_code_block(out, completions.code.as_deref_mut())?;
                    self.in_code_block = false;
                    self.code_fence = None;
                    return Ok(());
                }
            } else if !is_blank_line(line) && !has_indented_code_prefix(line) {
                self.finalize_code_block(out, completions.code.as_deref_mut())?;
                self.in_code_block = false;
                return self.handle_line(line, termination, out, completions);
            }
            let code_line = if let Some(fence) = self.code_fence {
                strip_fence_indent(line, fence.indent)
            } else if !is_blank_line(line) {
                deindent_code_line(line).unwrap_or(line)
            } else {
                line
            };
            return self.append_code_line(code_line, termination, out, completions.code.as_deref_mut());
        }

        if self.in_pipe_block {
            self.active_definition = false;
            if is_pipe_line(line) && self.pipe_buf.len() + line.len() < MAX_PIPE_BUFFER_BYTES {
                self.pipe_buf.push_str(line);
                self.pipe_buf.push('\n');
                self.pipe_last_termination = termination;
                return Ok(());
            }
            self.finalize_pipe_block(out, completions.table.as_deref_mut())?;
        }

        if let Some(active) = self.footnotes.active {
            if let Some(body) = footnote_continuation_body(line) {
                if active.append_body {
                    let note = &mut self.footnotes.notes[active.index];
                    note.body.push('\n');
                    note.body.push_str(body);
                }
                return Ok(());
            }
            self.footnotes.active = None;
        }

        if let Some(definition) = parse_footnote_definition(line) {
            self.ordered_item_shift(line);
            self.active_definition = false;
            self.flush_pending_top_level_line(out)?;
            self.begin_footnote_definition(definition);
            return Ok(());
        }

        if completions.thematic_rule.is_some() && !self.pending_top_level_line.is_empty() {
            if let Some(level) = parse_setext_underline(line) {
                self.active_definition = false;
                let pending = mem::take(&mut self.pending_top_level_line);
                let heading = without_hard_break_marker(&pending, LineTermination::Newline);
                let result = write_heading(&mut self.inline(), level, heading, out);
                self.pending_top_level_line = pending;
                result?;
                out.push('\n');
                self.pending_top_level_line.clear();
                return Ok(());
            }
            if let Some(body) = definition_body(line) {
                self.flush_pending_top_level_line(out)?;
                write_definition_line(&mut self.inline(), body, termination, out)?;
                self.active_definition = true;
                return Ok(());
            }
            self.active_definition = false;
            self.flush_pending_top_level_line(out)?;
        }

        if let Some(blockquote) = self.active_blockquote {
            self.active_definition = false;
            if is_lazy_blockquote_continuation(line) {
                let theme = self.theme.clone();
                write_blockquote_line(&mut self.inline(), theme, blockquote, line, termination, out)?;
                out.push('\n');
                return Ok(());
            }
            self.active_blockquote = None;
        }

        self.ordered_item_shift(line);
        let indented_list_item = has_indented_code_prefix(line)
            && (parse_unordered_item(line).is_some() || parse_ordered_item(line).is_some());
        let plus_in_code_position =
            indented_list_item && self.previous_line_was_blank && left_trim(line).starts_with('+');
        if indented_list_item && !plus_in_code_position {
            self.active_definition = false;
            self.process_line(line, termination, out)?;
            out.push('\n');
            return Ok(());
        }

        if self.previous_line_was_blank && has_indented_code_prefix(line) {
            self.active_definition = false;
            self.in_code_block = true;
            self.code_fence = None;
            self.code_language.clear();
            return self.append_code_line(
                deindent_code_line(line).unwrap_or(line),
                termination,
                out,
                completions.code.as_deref_mut(),
            );
        }

        if is_pipe_line(line) {
            self.active_definition = false;
            self.in_pipe_block = true;
            self.pipe_buf.push_str(line);
            self.pipe_buf.push('\n');
            self.pipe_last_termination = termination;
            return Ok(());
        }

        if let Some(fence) = parse_code_fence(line) {
            self.active_definition = false;
            self.in_code_block = true;
            self.code_fence = Some(fence);
            self.code_language.clear();
            self.code_language.push_str(code_fence_language(line));
            return Ok(());
        }

        if self.active_definition
            && let Some(body) = definition_body(line)
        {
            return write_definition_line(&mut self.inline(), body, termination, out);
        }
        self.active_definition = false;

        if matches!(termination, LineTermination::Newline)
            && completions.thematic_rule.is_some()
            && is_setext_candidate(line)
        {
            self.pending_top_level_line.push_str(line);
            return Ok(());
        }

        if is_horizontal_rule(line)
            && let Some(completion) = completions.thematic_rule.as_deref_mut()
        {
            return completion.deliver(out);
        }

        self.process_line(line, termination, out)?;
        out.push('\n');
        Ok(())
    }

    fn append_code_line<'sink>(
        &mut self,
        line: &str,
        termination: LineTermination,
        out: &mut String,
        completion: Option<&mut (dyn CodeBlockCompletion + 'sink)>,
    ) -> Result<(), SinkFailureError> {
        if completion.is_some() {
            self.code_buf.push_str(line);
            self.code_buf.push('\n');
            return Ok(());
        }
        self.process_line(line, termination, out)?;
        out.push('\n');
        Ok(())
    }

    fn flush_pending_top_level_line(&mut self, out: &mut String) -> Result<(), SinkFailureError> {
        if self.pending_top_level_line.is_empty() {
            return Ok(());
        }
        let pending = mem::take(&mut self.pending_top_level_line);
        let result = self.process_line(&pending, LineTermination::Newline, out);
        self.pending_top_level_line = pending;
        result?;
        out.push('\n');
        self.pending_top_level_line.clear();
        Ok(())
    }

    fn process_line(
        &mut self,
        line: &str,
        termination: LineTermination,
        out: &mut String,
    ) -> Result<(), SinkFailureError> {
        if self.in_code_block {
            write_dim(out, VERTICAL_RULE_PREFIX);
            out.push_str(line);
            return Ok(());
        }

        let shift = self.ordered_item_shift(line);

        if is_horizontal_rule(line) {
            write_horizontal_rule(out);
            return Ok(());
        }

        if let Some(heading) = parse_atx_heading(line) {
            let content = without_hard_break_marker(heading.content, termination);
            return write_heading(&mut self.inline(), heading.level, content, out);
        }

        if let Some(parsed) = parse_blockquote(line) {
            let mut blockquote = parsed.prefix();
            blockquote.indent += shift;
            self.active_blockquote = if is_lazy_blockquote_continuation(parsed.content) {
                Some(blockquote)
            } else {
                None
            };
            let theme = self.theme.clone();
            return write_blockquote_line(&mut self.inline(), theme, blockquote, parsed.content, termination, out);
        }

        let theme = self.theme.clone();
        out.extend(std::iter::repeat_n(' ', shift));
        if write_list_line_aligned(
            &mut self.inline(),
            theme,
            line,
            termination,
            OrderedMarkerAlignment::Right,
            out,
        )? {
            if let Some(item) = parse_ordered_item(line) {
                self.open_ordered_items.push(OpenOrderedItem {
                    content_column: item.indent.len() + item.marker.len() + 1,
                    shift: shift + ordered_marker_padding(item.marker),
                });
            }
            return Ok(());
        }

        let content = without_hard_break_marker(line, termination);
        self.inline().write(content, out)
    }

    fn ordered_item_shift(&mut self, line: &str) -> usize {
        if is_blank_line(line) {
            return 0;
        }
        let indent = line.len() - left_trim(line).len();
        while let Some(item) = self.open_ordered_items.last() {
            if indent >= item.content_column {
                return item.shift;
            }
            self.open_ordered_items.pop();
        }
        0
    }

    fn finalize_pipe_block<'sink>(
        &mut self,
        out: &mut String,
        completion: Option<&mut (dyn TableCompletion + 'sink)>,
    ) -> Result<(), SinkFailureError> {
        let mut pipe = mem::take(&mut self.pipe_buf);
        let last = self.pipe_last_termination;
        self.in_pipe_block = false;
        self.pipe_last_termination = LineTermination::EndOfInput;

        let result = self.render_pipe_block(&pipe, last, out, completion);
        pipe.clear();
        self.pipe_buf = pipe;
        result
    }

    fn render_pipe_block<'sink>(
        &mut self,
        pipe: &str,
        last: LineTermination,
        out: &mut String,
        completion: Option<&mut (dyn TableCompletion + 'sink)>,
    ) -> Result<(), SinkFailureError> {
        if is_table(pipe) {
            return match completion {
                Some(sink) => {
                    let table = parse_table_payload(&mut self.inline(), pipe)?;
                    sink.deliver(table, out)
                }
                None => render_table(&mut self.inline(), pipe, out),
            };
        }

        let mut start = 0;
        while start < pipe.len() {
            let end = pipe[start..].find('\n').map_or(pipe.len(), |offset| start + offset);
            let termination = if end + 1 == pipe.len() {
                last
            } else {
                LineTermination::Newline
            };
            self.process_line(&pipe[start..end], termination, out)?;
            if matches!(termination, LineTermination::Newline) {
                out.push('\n');
            }
            start = end + 1;
        }
        Ok(())
    }

    fn finalize_code_block<'sink>(
        &mut self,
        out: &mut String,
        completion: Option<&mut (dyn CodeBlockCompletion + 'sink)>,
    ) -> Result<(), SinkFailureError> {
        let code = mem::take(&mut self.code_buf);
        let language = mem::take(&mut self.code_language);
        let Some(sink) = completion else {
            return Ok(());
        };
        sink.deliver(CodeBlockPayload { language, code }, out)
    }

    fn begin_footnote_definition(&mut self, definition: FootnoteDefinition<'_>) {
        let index = self.footnotes.find_or_append(definition.label);
        let note = &mut self.footnotes.notes[index];
        if note.has_definition {
            self.footnotes.active = Some(ActiveFootnote {
                index,
                append_body: false,
            });
            return;
        }
        note.body.push_str(definition.body);
        note.has_definition = true;
        self.footnotes.active = Some(ActiveFootnote {
            index,
            append_body: true,
        });
    }

    fn flush_footnotes(&mut self, out: &mut String) -> Result<(), SinkFailureError> {
        let result = self.write_footnotes(out);
        self.footnotes = Footnotes::default();
        result
    }

    fn write_footnotes(&mut self, out: &mut String) -> Result<(), SinkFailureError> {
        let has_note = self
            .footnotes
            .notes
            .iter()
            .any(|note| note.number.is_some() && note.has_definition);
        if !has_note {
            return Ok(());
        }

        while out.ends_with('\n') {
            out.pop();
        }
        if out.is_empty() {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }

        let mut number = 1;
        while number <= self.footnotes.next_number {
            let printed = FootnoteNumber::new(number);
            let found = self
                .footnotes
                .notes
                .iter()
                .position(|note| note.number == Some(printed) && note.has_definition);
            if let Some(index) = found {
                let body = mem::take(&mut self.footnotes.notes[index].body);
                write_footnote_definition_marker(out, printed);
                let result = write_footnote_body(&mut self.inline(), &body, printed, out);
                self.footnotes.notes[index].body = body;
                result?;
            }
            number += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
