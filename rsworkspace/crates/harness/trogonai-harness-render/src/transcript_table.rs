//! Boxed transcript tables whose cells wrap inside the grid.
//!
//! A table keeps its grid while every column can hold a legible minimum; the caller stacks `header: value` fields only when even that does not fit.

use trogonai_harness_text::markdown_block_render::write_table_header_cell;
use trogonai_harness_text::markdown_payload::TablePayload;
use trogonai_harness_text::width::{
    ansi_sequence_end, display_unit_at, prefix_by_width_ignoring_ansi, visible_width_ignoring_ansi,
    wrap_cut_ignoring_ansi,
};

use crate::sgr_state::SgrState;

mod constants;
use constants::{MIN_COLUMN_WIDTH, OSC8_CLOSE, SCALE_BITS, SGR_RESET};

/// How much room one column's cells ask for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ColumnMeasure {
    /// Width of the widest cell laid out on one line.
    natural: usize,
    /// Width of the widest run between spaces.
    word: usize,
}

impl ColumnMeasure {
    fn floor(self) -> usize {
        self.natural.min(MIN_COLUMN_WIDTH)
    }

    /// The width a wrapped column starts from and the width it grows toward.
    /// Columns first keep their longest word and grow toward one line; when
    /// words must break, they start at the legible minimum and grow toward it.
    fn span(self, break_words: bool) -> ColumnSpan {
        let word = self.floor().max(self.word.min(self.natural));
        if break_words {
            ColumnSpan {
                base: self.floor(),
                target: word,
            }
        } else {
            ColumnSpan {
                base: word,
                target: self.natural,
            }
        }
    }

    fn scaled(self, break_words: bool, scale: u64) -> usize {
        let span = self.span(break_words);
        let scaled = (u128::from(self.natural as u64) * u128::from(scale)) >> SCALE_BITS;
        let scaled = usize::try_from(scaled).unwrap_or(usize::MAX);
        if scaled >= span.target {
            span.target
        } else {
            span.base.max(scaled)
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ColumnSpan {
    base: usize,
    target: usize,
}

pub(crate) fn measure_columns(table: &TablePayload) -> Vec<ColumnMeasure> {
    let mut measures = vec![ColumnMeasure::default(); table.column_count];
    for row in &table.rows {
        for (measure, cell) in measures.iter_mut().zip(&row.cells) {
            measure.natural = measure.natural.max(visible_width_ignoring_ansi(cell));
            measure.word = measure.word.max(longest_word_width(cell));
        }
    }
    measures
}

fn longest_word_width(text: &str) -> usize {
    let mut longest = 0;
    let mut current = 0;
    let mut index = 0;
    while index < text.len() {
        match text.as_bytes()[index] {
            0x1b => {
                index = ansi_sequence_end(text, index);
                continue;
            }
            b' ' | b'\t' => {
                longest = longest.max(current);
                current = 0;
                index += 1;
                continue;
            }
            _ => {}
        }
        let unit = display_unit_at(text, index);
        if unit.byte_len() == 0 {
            break;
        }
        current += unit.cell_width();
        index += unit.byte_len();
    }
    longest.max(current)
}

/// Chooses content widths so the boxed grid fits within `cols`.
///
/// Columns that fit within an even share keep their natural width. The rest
/// wrap and grow by one shared factor of their natural width, keeping whole
/// words when every column can. `None` when the minimum legible widths do not
/// fit, which is the only reason to stack.
pub(crate) fn fit_column_widths(measures: &[ColumnMeasure], cols: usize) -> Option<Vec<usize>> {
    let border_width = measures.len() * 3 + 1;
    let available = cols.checked_sub(border_width).filter(|room| *room > 0)?;

    let natural_total: usize = measures.iter().map(|measure| measure.natural).sum();
    if natural_total <= available {
        return Some(measures.iter().map(|measure| measure.natural).collect());
    }
    let floor_total: usize = measures.iter().map(|measure| measure.floor()).sum();
    if floor_total > available {
        return None;
    }

    // A settled column takes no more than an even share of what remains, so
    // the share only grows for the columns still open.
    let mut settled: Vec<Option<usize>> = vec![None; measures.len()];
    let mut settled_total = 0;
    let mut open_count = measures.len();
    let mut settled_any = true;
    while settled_any && open_count > 0 {
        settled_any = false;
        let share = (available - settled_total) / open_count;
        for (measure, slot) in measures.iter().zip(settled.iter_mut()) {
            if slot.is_some() || measure.natural > share {
                continue;
            }
            *slot = Some(measure.natural);
            settled_total += measure.natural;
            open_count -= 1;
            settled_any = true;
        }
    }

    let open = || {
        measures
            .iter()
            .zip(&settled)
            .filter(|(_, slot)| slot.is_none())
            .map(|(measure, _)| *measure)
    };
    let word_total = settled_total + open().map(|measure| measure.span(false).base).sum::<usize>();
    let break_words = word_total > available;
    let open_width = |scale| open().map(|measure| measure.scaled(break_words, scale)).sum::<usize>();

    // At `high` every open column reaches its target, which overflows
    // `available`, so the largest fitting scale is lower.
    let mut low: u64 = 0;
    let mut high: u64 = (available as u64 + 1) << SCALE_BITS;
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if settled_total + open_width(middle) <= available {
            low = middle;
        } else {
            high = middle;
        }
    }

    let mut widths: Vec<usize> = measures
        .iter()
        .zip(&settled)
        .map(|(measure, slot)| slot.unwrap_or_else(|| measure.scaled(break_words, low)))
        .collect();
    let mut assigned: usize = widths.iter().sum();
    while assigned < available {
        let before = assigned;
        for (measure, width) in measures.iter().zip(widths.iter_mut()) {
            if assigned == available {
                break;
            }
            if *width >= measure.span(break_words).target {
                continue;
            }
            *width += 1;
            assigned += 1;
        }
        if assigned == before {
            break;
        }
    }
    Some(widths)
}

/// One physical line of a wrapped cell, drawable on its own between borders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CellLine<'a> {
    text: &'a str,
    width: usize,
    /// Styles still open from earlier lines of the cell.
    style: SgrState,
    /// The link still open from earlier lines of the cell.
    hyperlink: Option<&'a str>,
    /// Whether the line must reset styles before its padding.
    close_style: bool,
    /// Whether the line must close a link before its padding.
    close_hyperlink: bool,
}

impl<'a> CellLine<'a> {
    const fn empty() -> Self {
        Self {
            text: "",
            width: 0,
            style: SgrState::new(),
            hyperlink: None,
            close_style: false,
            close_hyperlink: false,
        }
    }

    pub(crate) const fn width(&self) -> usize {
        self.width
    }

    pub(crate) fn write(&self, out: &mut String, header: bool) {
        if self.style.is_active() {
            out.push_str(&self.style.opens());
        }
        if let Some(open) = self.hyperlink {
            out.push_str(open);
        }
        if header {
            write_table_header_cell(out, self.text);
        } else {
            out.push_str(self.text);
        }
        if self.close_style {
            out.push_str(SGR_RESET);
        }
        if self.close_hyperlink {
            out.push_str(OSC8_CLOSE);
        }
    }
}

/// What a cell's escapes leave open while it is split into lines.
#[derive(Debug, Clone, Copy, Default)]
struct CarriedState<'a> {
    style: SgrState,
    hyperlink: Option<&'a str>,
}

impl<'a> CarriedState<'a> {
    /// Applies every escape in `text`, returning whether any set SGR state.
    /// Lines that do are reset before the border even when the tracker cannot
    /// restore the style they set.
    fn track(&mut self, text: &'a str) -> bool {
        let mut styled = false;
        let mut index = 0;
        while let Some(offset) = text[index..].find('\x1b') {
            let start = index + offset;
            let end = ansi_sequence_end(text, start);
            let sequence = &text[start..end];
            if sequence.len() > 2 && sequence.starts_with("\x1b[") && sequence.ends_with('m') {
                styled = true;
            }
            self.style.apply(sequence.as_bytes());
            if let Some(link) = osc8_state(sequence) {
                self.hyperlink = link;
            }
            index = end.max(start + 1);
        }
        styled
    }

    /// Drops the spaces at a break. Escapes among them only update the
    /// carried state, which the next line reopens.
    fn skip_break(&mut self, text: &'a str) -> &'a str {
        let mut index = 0;
        while index < text.len() {
            match text.as_bytes()[index] {
                b' ' | b'\t' => index += 1,
                0x1b => {
                    let end = ansi_sequence_end(text, index);
                    self.track(&text[index..end]);
                    index = end;
                }
                _ => break,
            }
        }
        &text[index..]
    }
}

/// `Some(Some(open))` for an OSC 8 opener, `Some(None)` for a close.
fn osc8_state(sequence: &str) -> Option<Option<&str>> {
    let payload = sequence.strip_prefix("\x1b]8;")?;
    let payload = payload
        .strip_suffix('\x07')
        .or_else(|| payload.strip_suffix("\x1b\\"))?;
    let separator = payload.find(';')?;
    Some((separator + 1 != payload.len()).then_some(sequence))
}

/// Byte offset and length of the first unit that draws something.
fn first_glyph(text: &str) -> Option<(usize, usize)> {
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        let unit = display_unit_at(text, index);
        if unit.byte_len() == 0 {
            return None;
        }
        if unit.cell_width() > 0 {
            return Some((index, unit.byte_len()));
        }
        index += unit.byte_len();
    }
    None
}

fn has_visible_text(text: &str) -> bool {
    let mut index = 0;
    while let Some((start, len)) = first_glyph(&text[index..]) {
        if text.as_bytes()[index + start] != b' ' {
            return true;
        }
        index += start + len;
    }
    false
}

/// Cuts at the last space that fits, or at the width itself when the text
/// continues with a space there.
fn cell_cut(text: &str, width: usize) -> &str {
    let prefix = prefix_by_width_ignoring_ansi(text, width);
    if matches!(text.as_bytes().get(prefix.len()), Some(b' ' | b'\t')) {
        return prefix;
    }
    wrap_cut_ignoring_ansi(text, width)
}

/// Splits a rendered cell into lines no wider than `width`, breaking at
/// spaces where possible and inside a word only when it cannot fit. Callers
/// choose widths no narrower than the cell's widest display unit.
pub(crate) fn wrap_cell(cell: &str, width: usize) -> Vec<CellLine<'_>> {
    let mut lines = Vec::new();
    let mut state = CarriedState::default();
    let mut remaining = cell;
    while let Some((glyph_start, glyph_len)) = first_glyph(remaining) {
        let mut text = cell_cut(remaining, width);
        if !has_visible_text(text) {
            // A leading space is a break like any other, not a line of its own.
            // Skipping from the space itself always consumes input, even when
            // zero-width units precede it.
            if remaining.as_bytes()[glyph_start] == b' ' {
                state.track(&remaining[..glyph_start]);
                let next = state.skip_break(&remaining[glyph_start..]);
                debug_assert!(next.len() < remaining.len());
                remaining = next;
                continue;
            }
            text = &remaining[..glyph_start + glyph_len];
        }
        let mut line = CellLine {
            text,
            width: visible_width_ignoring_ansi(text),
            style: state.style,
            hyperlink: state.hyperlink,
            close_style: false,
            close_hyperlink: false,
        };
        let styled = state.track(text);
        line.close_style = styled || state.style.is_active();
        line.close_hyperlink = state.hyperlink.is_some();
        lines.push(line);
        remaining = state.skip_break(&remaining[text.len()..]);
    }
    if lines.is_empty() {
        lines.push(CellLine::empty());
    }
    lines
}

#[cfg(test)]
mod tests;
