//! Terminal row layout for composer input.
//!
//! The input stays byte-addressed because cursor offsets and registered entity
//! spans are byte offsets, including while malformed UTF-8 is being repaired.

use trogonai_harness_images::{find_image_index_by_id, image_badge_visible_width, match_image_placeholder};
use trogonai_harness_input::{PastedBlock, SkillToken};
use trogonai_harness_text::visible_width;
use trogonai_harness_text::width::{Column, display_unit_at, next_tab_stop_column, should_wrap_at};
use trogonai_harness_types::{ImageAttachment, ImageToken, Span};

/// Direction of vertical cursor movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Move toward the preceding visual row.
    Up,
    /// Move toward the following visual row.
    Down,
}

/// Why a visual row ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakKind {
    /// An input newline ended the row.
    HardNewline,
    /// The terminal width forced a continuation row.
    SoftWrap,
    /// The row reaches the end of the input.
    InputEnd,
}

/// The prompt shown before one visual input row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputPrefix {
    /// Bytes painted before the row content.
    pub bytes: &'static str,
    /// Terminal cells occupied by the prefix.
    pub cell_width: usize,
}

/// The kind of atomic unit painted in an input row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// One terminal display unit of ordinary text.
    Text,
    /// One tab advancing to an absolute tab stop.
    Tab,
    /// A registered placeholder for pasted text.
    PastePlaceholder,
    /// A registered skill token at the given source-slice index.
    SkillToken(usize),
    /// A registered image badge resolved to the given attachment index.
    ImageBadge {
        /// Index of the matching entry in [`Source::images`].
        attachment_index: usize,
    },
}

/// A registered skill token used as one atomic visual unit.
pub type SkillTokenSpan = SkillToken;

/// A half-open range of raw input bytes.
pub type RawRange = Span;

/// A registered image placeholder used as one atomic visual unit.
pub type ImageTokenSpan = ImageToken;

fn skill_token_visible_width(token: &SkillToken) -> usize {
    visible_width(token.name())
}

/// Everything needed to lay out one composer input.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// Raw composer bytes.
    pub input: &'a [u8],
    /// Cursor byte offset, clamped to the input when measured.
    pub cursor: usize,
    /// Terminal width in cells.
    pub terminal_cols: u16,
    /// Attachments whose positive ids are unique in production.
    pub images: &'a [ImageAttachment],
    /// Registered paste placeholders, sorted and non-overlapping in production.
    pub pasted_blocks: &'a [PastedBlock],
    /// Registered image placeholders, sorted and non-overlapping in production.
    pub image_tokens: &'a [ImageTokenSpan],
    /// Registered skill tokens, sorted and non-overlapping in production.
    pub skill_tokens: &'a [SkillTokenSpan],
    /// Selected raw input range, when a selection is active.
    pub selection: Option<RawRange>,
}

impl<'a> Source<'a> {
    /// Creates a source with no registered entities or selection.
    #[must_use]
    pub const fn new(input: &'a [u8], cursor: usize, terminal_cols: u16) -> Self {
        Self {
            input,
            cursor,
            terminal_cols,
            images: &[],
            pasted_blocks: &[],
            image_tokens: &[],
            skill_tokens: &[],
            selection: None,
        }
    }
}

/// A legal cursor boundary projected into visual row coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPoint {
    /// Byte offset in the raw input.
    pub raw_offset: usize,
    /// Zero-based visual row.
    pub row_index: usize,
    /// Zero-based cell offset after the row prefix.
    pub content_column: usize,
}

/// One atomic visual unit in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    /// First raw byte occupied by the unit.
    pub raw_start: usize,
    /// Raw byte immediately after the unit.
    pub raw_end: usize,
    /// Visual row containing the unit.
    pub row_index: usize,
    /// Cell offset after the row prefix where the unit begins.
    pub content_column: usize,
    /// Cells occupied by the unit.
    pub cell_width: usize,
    /// What the unit represents.
    pub kind: UnitKind,
}

/// The measured facts for one completed visual row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// Zero-based row index.
    pub index: usize,
    /// First raw byte assigned to the row.
    pub raw_start: usize,
    /// Raw byte where the row ends.
    pub raw_end: usize,
    /// Why the row ended.
    pub break_kind: BreakKind,
    /// Cells occupied by the row prefix.
    pub prefix_cell_width: usize,
    /// Cells occupied by row content, including hanging spaces.
    pub content_width: usize,
    /// First legal cursor offset on the row.
    pub first_cursor_offset: usize,
    /// Last legal cursor offset owned by the row.
    pub last_cursor_offset: usize,
}

/// Complete row and cursor measurements for an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Number of visual rows, including the final empty row when present.
    pub total_rows: usize,
    /// Cursor position in visual coordinates.
    pub cursor: CursorPoint,
    /// Optional selection anchor in visual coordinates.
    pub anchor: Option<CursorPoint>,
}

/// Contiguous visual rows kept on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleWindow {
    /// First included row.
    pub first_row: usize,
    /// Number of included rows.
    pub row_count: usize,
}

/// One event produced while measuring input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// An atomic unit to paint.
    Unit(Unit),
    /// The facts for a row that just ended.
    RowEnd(Row),
}

#[derive(Debug, Clone, Copy)]
struct RawUnit {
    raw_start: usize,
    raw_end: usize,
    cell_width: usize,
    kind: UnitKind,
}

/// Streaming visual layout measurement.
#[derive(Debug, Clone, Copy)]
pub struct VisualLayoutIterator<'a> {
    source: Source<'a>,
    utf8: Utf8RunCache<'a>,
    i: usize,
    row_index: usize,
    row_start: usize,
    content_column: usize,
    last_cursor_offset: usize,
    previous_cursor_offset: usize,
    force_next_positive_wrap: bool,
    at_word_start: bool,
    done: bool,
}

impl VisualLayoutIterator<'_> {
    fn should_break_before(&self, raw: RawUnit) -> bool {
        if raw.kind == UnitKind::Text && self.source.input[raw.raw_start] == b' ' {
            return false;
        }
        self.should_soft_wrap_word(raw) || (raw.cell_width > 0 && self.should_soft_wrap(raw.cell_width))
    }

    fn finish_row(&mut self, break_kind: BreakKind, raw_end: usize) -> Event {
        let prefix = input_prefix(self.row_index);
        let last_cursor_offset = match break_kind {
            BreakKind::SoftWrap if self.last_cursor_offset == raw_end => self.previous_cursor_offset,
            BreakKind::SoftWrap => self.last_cursor_offset,
            BreakKind::HardNewline | BreakKind::InputEnd => raw_end,
        };
        let row = Row {
            index: self.row_index,
            raw_start: self.row_start,
            raw_end,
            break_kind,
            prefix_cell_width: prefix.cell_width,
            content_width: self.content_column,
            first_cursor_offset: self.row_start,
            last_cursor_offset,
        };

        match break_kind {
            BreakKind::InputEnd => self.done = true,
            BreakKind::HardNewline => self.start_next_row(raw_end.saturating_add(1)),
            BreakKind::SoftWrap => self.start_next_row(raw_end),
        }
        Event::RowEnd(row)
    }

    fn start_next_row(&mut self, raw_start: usize) {
        self.i = raw_start;
        self.row_index = self.row_index.saturating_add(1);
        self.row_start = raw_start;
        self.content_column = 0;
        self.last_cursor_offset = raw_start;
        self.previous_cursor_offset = raw_start;
        self.force_next_positive_wrap = false;
        self.at_word_start = true;
    }

    fn peek_raw_unit(&mut self) -> RawUnit {
        let input = self.source.input;
        let start = self.i;
        if let Some(span) = registered_placeholder_span_starting_at(input, start, self.source.pasted_blocks) {
            return RawUnit {
                raw_start: span.start(),
                raw_end: span.end(),
                cell_width: visible_width_bytes(&input[span.start()..span.end()]),
                kind: UnitKind::PastePlaceholder,
            };
        }

        if let Some(token_index) = skill_token_starting_at(self.source.skill_tokens, start, input.len()) {
            let token = &self.source.skill_tokens[token_index];
            return RawUnit {
                raw_start: token.span().start(),
                raw_end: token.span().end(),
                cell_width: skill_token_visible_width(token),
                kind: UnitKind::SkillToken(token_index),
            };
        }

        if input[start] == b'\t' {
            return RawUnit {
                raw_start: start,
                raw_end: start + 1,
                cell_width: tab_advance(
                    input_prefix(self.row_index).cell_width,
                    self.content_column,
                    self.source.terminal_cols,
                ),
                kind: UnitKind::Tab,
            };
        }

        if let Some(token) = image_token_starting_at(self.source, start) {
            let attachment_index = find_image_index_by_id(self.source.images, token.id.get())
                .expect("a validated image token has a matching attachment");
            return RawUnit {
                raw_start: token.span.start(),
                raw_end: token.span.end(),
                cell_width: image_badge_visible_width(token.id.get()),
                kind: UnitKind::ImageBadge { attachment_index },
            };
        }

        let display_unit = display_unit_at_bytes(input, &mut self.utf8, start);
        RawUnit {
            raw_start: start,
            raw_end: start + display_unit.byte_len,
            cell_width: display_unit.cell_width,
            kind: UnitKind::Text,
        }
    }

    fn consume_raw_unit(&mut self, raw: RawUnit) -> Event {
        let unit = Unit {
            raw_start: raw.raw_start,
            raw_end: raw.raw_end,
            row_index: self.row_index,
            content_column: self.content_column,
            cell_width: raw.cell_width,
            kind: raw.kind,
        };

        self.i = raw.raw_end;
        self.previous_cursor_offset = self.last_cursor_offset;
        self.last_cursor_offset = raw.raw_end;
        self.at_word_start = match raw.kind {
            UnitKind::Text => is_word_break_byte(self.source.input[raw.raw_start]),
            UnitKind::Tab | UnitKind::PastePlaceholder | UnitKind::SkillToken(_) | UnitKind::ImageBadge { .. } => true,
        };
        let available = self.available_content_cells();
        let oversized_empty_row = available > 0 && self.content_column == 0 && raw.cell_width > available;
        self.content_column = self.content_column.saturating_add(raw.cell_width);
        if oversized_empty_row {
            self.force_next_positive_wrap = true;
        }
        Event::Unit(unit)
    }

    fn should_soft_wrap_word(&self, raw: RawUnit) -> bool {
        if raw.kind != UnitKind::Text
            || !self.at_word_start
            || self.content_column == 0
            || self.force_next_positive_wrap
        {
            return false;
        }

        let available = self.available_content_cells();
        if self.content_column >= available {
            return false;
        }

        let remaining = available - self.content_column;
        let next_available = next_row_available_cells(self.row_index, self.source.terminal_cols);
        if next_available == 0 {
            return false;
        }
        let word_width = self.measure_word_width(raw.raw_start, next_available);
        word_width > remaining && word_width <= next_available
    }

    fn measure_word_width(&self, start: usize, cap: usize) -> usize {
        let mut width = 0usize;
        let mut index = start;
        let mut utf8 = self.utf8;
        while index < self.source.input.len() && !self.word_ends_at(index) {
            let display_unit = display_unit_at_bytes(self.source.input, &mut utf8, index);
            width = width.saturating_add(display_unit.cell_width);
            if width > cap {
                break;
            }
            index += display_unit.byte_len;
        }
        width
    }

    fn word_ends_at(&self, index: usize) -> bool {
        is_word_break_byte(self.source.input[index])
            || registered_placeholder_span_starting_at(self.source.input, index, self.source.pasted_blocks).is_some()
            || skill_token_starting_at(self.source.skill_tokens, index, self.source.input.len()).is_some()
            || image_token_starting_at(self.source, index).is_some()
    }

    fn should_soft_wrap(&self, cell_width: usize) -> bool {
        let available = self.available_content_cells();
        if available == 0 {
            return false;
        }
        if self.force_next_positive_wrap {
            return true;
        }
        if self.content_column == 0 {
            return false;
        }
        if self.content_column >= available || cell_width > usize::from(u16::MAX) {
            return true;
        }

        let start_column = input_prefix(self.row_index)
            .cell_width
            .saturating_add(self.content_column)
            .saturating_add(1);
        let Ok(start_column) = u16::try_from(start_column) else {
            return true;
        };
        should_wrap_at(
            Column::new(start_column).expect("a content column is one-based"),
            u16::try_from(cell_width).expect("the width was bounded above"),
            Column::new(self.source.terminal_cols).expect("zero columns returned above"),
        )
    }

    fn available_content_cells(&self) -> usize {
        usize::from(self.source.terminal_cols).saturating_sub(input_prefix(self.row_index).cell_width)
    }
}

impl std::iter::Iterator for VisualLayoutIterator<'_> {
    type Item = Event;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if self.i >= self.source.input.len() {
            return Some(self.finish_row(BreakKind::InputEnd, self.source.input.len()));
        }
        if self.source.input[self.i] == b'\n' {
            return Some(self.finish_row(BreakKind::HardNewline, self.i));
        }

        let raw = self.peek_raw_unit();
        if self.should_break_before(raw) {
            return Some(self.finish_row(BreakKind::SoftWrap, raw.raw_start));
        }
        Some(self.consume_raw_unit(raw))
    }
}

#[derive(Debug, Clone, Copy)]
struct ByteDisplayUnit {
    byte_len: usize,
    cell_width: usize,
}

#[derive(Debug, Clone, Copy)]
struct Utf8Run<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

#[derive(Debug, Clone, Copy)]
struct Utf8RunCache<'a> {
    run: Option<Utf8Run<'a>>,
}

impl<'a> Utf8RunCache<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            run: valid_run_starting_at(input, 0),
        }
    }

    fn run_containing(&mut self, input: &'a [u8], index: usize) -> Option<Utf8Run<'a>> {
        if self.run.is_none_or(|run| index < run.start || index >= run.end) {
            self.run = valid_run_starting_at(input, index);
        }
        self.run.filter(|run| run.start <= index && index < run.end)
    }
}

fn valid_run_starting_at(input: &[u8], start: usize) -> Option<Utf8Run<'_>> {
    let suffix = input.get(start..)?;
    let valid_len = match std::str::from_utf8(suffix) {
        Ok(_) => suffix.len(),
        Err(error) => error.valid_up_to(),
    };
    if valid_len == 0 {
        return None;
    }
    let text = std::str::from_utf8(&suffix[..valid_len]).expect("the UTF-8 validator identified this prefix as valid");
    Some(Utf8Run {
        start,
        end: start + valid_len,
        text,
    })
}

fn display_unit_at_bytes<'a>(input: &'a [u8], utf8: &mut Utf8RunCache<'a>, index: usize) -> ByteDisplayUnit {
    if let Some(run) = utf8.run_containing(input, index) {
        let unit = display_unit_at(run.text, index - run.start);
        return ByteDisplayUnit {
            byte_len: unit.byte_len(),
            cell_width: unit.cell_width(),
        };
    }
    if index >= input.len() {
        return ByteDisplayUnit {
            byte_len: 0,
            cell_width: 0,
        };
    }
    ByteDisplayUnit {
        byte_len: 1,
        cell_width: 1,
    }
}

fn visible_width_bytes(input: &[u8]) -> usize {
    let mut width = 0usize;
    let mut index = 0usize;
    let mut utf8 = Utf8RunCache::new(input);
    while index < input.len() {
        let unit = display_unit_at_bytes(input, &mut utf8, index);
        width = width.saturating_add(unit.cell_width);
        index += unit.byte_len;
    }
    width
}

fn registered_placeholder_span_starting_at(input: &[u8], raw_start: usize, blocks: &[PastedBlock]) -> Option<Span> {
    for block in blocks {
        let span = block.span();
        if span.start() < raw_start {
            continue;
        }
        if span.start() > raw_start {
            return None;
        }
        if span.is_empty() || span.end() > input.len() {
            return None;
        }
        let canonical = block.placeholder();
        return (input.get(span.start()..span.end()) == Some(canonical.as_bytes())).then_some(span);
    }
    None
}

fn is_word_break_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n')
}

fn next_row_available_cells(current_row_index: usize, terminal_cols: u16) -> usize {
    usize::from(terminal_cols).saturating_sub(input_prefix(current_row_index.saturating_add(1)).cell_width)
}

fn skill_token_starting_at(tokens: &[SkillToken], raw_start: usize, input_len: usize) -> Option<usize> {
    for (index, token) in tokens.iter().enumerate() {
        let span = token.span();
        if span.start() == raw_start && !span.is_empty() && span.end() <= input_len {
            return Some(index);
        }
        if span.start() > raw_start {
            return None;
        }
    }
    None
}

fn image_token_starting_at(source: Source<'_>, raw_start: usize) -> Option<ImageToken> {
    for &token in source.image_tokens {
        if token.span.start() < raw_start {
            continue;
        }
        if token.span.start() > raw_start || token.span.is_empty() || token.span.end() > source.input.len() {
            return None;
        }
        let token_bytes = source.input.get(token.span.start()..token.span.end())?;
        let token_text = std::str::from_utf8(token_bytes).ok()?;
        let found = match_image_placeholder(token_text, 0)?;
        if found.id != token.id.get()
            || found.length != token.span.len()
            || find_image_index_by_id(source.images, token.id.get()).is_none()
        {
            return None;
        }
        return Some(token);
    }
    None
}

/// Starts a streaming measurement at the beginning of `source`.
#[must_use]
pub fn iterator(source: Source<'_>) -> VisualLayoutIterator<'_> {
    VisualLayoutIterator {
        source,
        utf8: Utf8RunCache::new(source.input),
        i: 0,
        row_index: 0,
        row_start: 0,
        content_column: 0,
        last_cursor_offset: 0,
        previous_cursor_offset: 0,
        force_next_positive_wrap: false,
        at_word_start: true,
        done: false,
    }
}

/// Measures all rows, the cursor, and an optional raw selection anchor.
#[must_use]
pub fn summarize(source: Source<'_>, raw_anchor: Option<usize>) -> Summary {
    Summary {
        total_rows: count_rows(source),
        cursor: cursor_point_at(source, source.cursor),
        anchor: raw_anchor.map(|anchor| cursor_point_at(source, anchor)),
    }
}

fn point_at_unit_start(unit: Unit) -> CursorPoint {
    CursorPoint {
        raw_offset: unit.raw_start,
        row_index: unit.row_index,
        content_column: unit.content_column,
    }
}

fn point_after_unit(unit: Unit) -> CursorPoint {
    CursorPoint {
        raw_offset: unit.raw_end,
        row_index: unit.row_index,
        content_column: unit.content_column.saturating_add(unit.cell_width),
    }
}

fn point_at_row_end(row: Row) -> CursorPoint {
    CursorPoint {
        raw_offset: row.raw_end,
        row_index: row.index,
        content_column: row.content_width,
    }
}

fn point_within_unit(unit: Unit, target: usize) -> Option<CursorPoint> {
    (target == unit.raw_start || (target > unit.raw_start && target < unit.raw_end)).then(|| point_at_unit_start(unit))
}

fn pending_resolves_at(point: CursorPoint, row: Row) -> bool {
    point.raw_offset < row.raw_end || row.break_kind != BreakKind::SoftWrap
}

/// Maps a raw byte offset to its legal visual cursor boundary.
///
/// Offsets inside an atomic unit snap to its start. A soft-wrap boundary belongs
/// to the following row.
#[must_use]
pub fn cursor_point_at(source: Source<'_>, raw_offset: usize) -> CursorPoint {
    let target = raw_offset.min(source.input.len());
    let mut pending_after = None;

    for event in iterator(source) {
        match event {
            Event::Unit(unit) => {
                if let Some(point) = point_within_unit(unit, target) {
                    return point;
                }
                if target == unit.raw_end {
                    pending_after = Some(point_after_unit(unit));
                }
            }
            Event::RowEnd(row) => {
                if target == row.raw_end {
                    match row.break_kind {
                        BreakKind::SoftWrap => pending_after = None,
                        BreakKind::HardNewline | BreakKind::InputEnd => {
                            return point_at_row_end(row);
                        }
                    }
                } else if pending_after.is_some_and(|point| pending_resolves_at(point, row)) {
                    return pending_after.expect("the pending point was just matched");
                }
            }
        }
    }
    CursorPoint {
        raw_offset: target,
        row_index: 0,
        content_column: 0,
    }
}

/// Maps a visual row and cell column to the nearest legal cursor boundary.
#[must_use]
pub fn cursor_point_at_position(source: Source<'_>, row_index: usize, content_column: usize) -> Option<CursorPoint> {
    let mut target = TargetBuilder::new(content_column);
    for event in iterator(source) {
        match event {
            Event::Unit(unit) if unit.row_index == row_index => {
                target.consider(point_at_unit_start(unit));
            }
            Event::Unit(unit) if unit.row_index > row_index => return None,
            Event::Unit(_) => {}
            Event::RowEnd(row) if row.index < row_index => {}
            Event::RowEnd(row) if row.index > row_index => return None,
            Event::RowEnd(row) => {
                if row.break_kind != BreakKind::SoftWrap {
                    target.consider(point_at_row_end(row));
                }
                return target.result();
            }
        }
    }
    None
}

/// Result of measuring one vertical cursor move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerticalScan {
    /// Legal cursor boundary on the adjacent target row, when one exists.
    pub target: Option<CursorPoint>,
    /// Column kept for subsequent moves in the same direction.
    pub preferred_column: usize,
    /// Total visual rows measured.
    pub total_rows: usize,
    /// Visual row containing the source cursor.
    pub cursor_row: usize,
}

#[derive(Debug, Clone, Copy)]
struct ScanState {
    direction: Direction,
    preferred_column: Option<usize>,
    preferred: usize,
    cursor_found: bool,
    cursor_row: usize,
    target: Option<CursorPoint>,
    target_row: Option<usize>,
    target_builder: TargetBuilder,
}

impl ScanState {
    fn new(direction: Direction, preferred_column: Option<usize>) -> Self {
        Self {
            direction,
            preferred_column,
            preferred: preferred_column.unwrap_or(0),
            cursor_found: false,
            cursor_row: 0,
            target: None,
            target_row: None,
            target_builder: TargetBuilder::new(0),
        }
    }

    fn found_cursor(
        &mut self,
        point: CursorPoint,
        previous_row_checkpoint: Option<VisualLayoutIterator<'_>>,
        previous_row_target: Option<CursorPoint>,
    ) {
        self.cursor_found = true;
        self.cursor_row = point.row_index;
        if self.preferred_column.is_none() {
            self.preferred = point.content_column;
        }
        match self.direction {
            Direction::Up if point.row_index > 0 => {
                self.target = if self.preferred_column.is_none() {
                    target_point_in_checkpoint(
                        previous_row_checkpoint.expect("a cursor after row zero has a previous-row checkpoint"),
                        point.row_index - 1,
                        self.preferred,
                    )
                } else {
                    previous_row_target
                };
            }
            Direction::Up => {}
            Direction::Down => {
                self.target_row = Some(point.row_index.saturating_add(1));
                self.target_builder = TargetBuilder::new(self.preferred);
            }
        }
    }

    fn consider_target_unit(&mut self, unit: Unit) {
        if self.target_row == Some(unit.row_index) {
            self.target_builder.consider(point_at_unit_start(unit));
        }
    }

    fn finish_target_row(&mut self, row: Row) {
        if self.target_row != Some(row.index) {
            return;
        }
        if row.break_kind != BreakKind::SoftWrap {
            self.target_builder.consider(point_at_row_end(row));
        }
        self.target = self.target_builder.result();
        self.target_row = None;
    }
}

#[derive(Debug, Clone, Copy)]
struct TargetBuilder {
    preferred_column: usize,
    first: Option<CursorPoint>,
    best: Option<CursorPoint>,
}

impl TargetBuilder {
    const fn new(preferred_column: usize) -> Self {
        Self {
            preferred_column,
            first: None,
            best: None,
        }
    }

    fn consider(&mut self, point: CursorPoint) {
        if self.first.is_none() {
            self.first = Some(point);
        }
        if point.content_column > self.preferred_column {
            return;
        }
        if self.best.is_none_or(|current| {
            point.content_column > current.content_column
                || (point.content_column == current.content_column && point.raw_offset > current.raw_offset)
        }) {
            self.best = Some(point);
        }
    }

    const fn result(self) -> Option<CursorPoint> {
        match self.best {
            Some(best) => Some(best),
            None => self.first,
        }
    }
}

fn target_point_in_checkpoint(
    mut checkpoint: VisualLayoutIterator<'_>,
    row_index: usize,
    preferred_column: usize,
) -> Option<CursorPoint> {
    let mut builder = TargetBuilder::new(preferred_column);
    for event in &mut checkpoint {
        match event {
            Event::Unit(unit) if unit.row_index == row_index => {
                builder.consider(point_at_unit_start(unit));
            }
            Event::RowEnd(row) if row.index == row_index => {
                if row.break_kind != BreakKind::SoftWrap {
                    builder.consider(point_at_row_end(row));
                }
                return builder.result();
            }
            Event::Unit(_) | Event::RowEnd(_) => {}
        }
    }
    builder.result()
}

/// Finds the cursor target on the adjacent visual row in one streaming pass.
#[must_use]
pub fn scan_adjacent_row(source: Source<'_>, direction: Direction, preferred_column: Option<usize>) -> VerticalScan {
    let target_offset = source.cursor.min(source.input.len());
    let mut layout = iterator(source);
    let mut current_row_checkpoint = layout;
    let mut previous_row_checkpoint = None;
    let mut total_rows = 0usize;
    let mut pending_after = None;
    let mut previous_row_target = None;
    let mut scan = ScanState::new(direction, preferred_column);
    let mut row_builder = TargetBuilder::new(scan.preferred);

    while let Some(event) = layout.next() {
        match event {
            Event::Unit(unit) => {
                if preferred_column.is_some() {
                    row_builder.consider(point_at_unit_start(unit));
                }
                scan.consider_target_unit(unit);
                if !scan.cursor_found {
                    if let Some(point) = point_within_unit(unit, target_offset) {
                        scan.found_cursor(point, previous_row_checkpoint, previous_row_target);
                    } else if target_offset == unit.raw_end {
                        pending_after = Some(point_after_unit(unit));
                    }
                }
            }
            Event::RowEnd(row) => {
                total_rows = total_rows.saturating_add(1);
                if preferred_column.is_some() && row.break_kind != BreakKind::SoftWrap {
                    row_builder.consider(point_at_row_end(row));
                }
                scan.finish_target_row(row);

                if !scan.cursor_found {
                    if target_offset == row.raw_end {
                        match row.break_kind {
                            BreakKind::SoftWrap => pending_after = None,
                            BreakKind::HardNewline | BreakKind::InputEnd => {
                                scan.found_cursor(point_at_row_end(row), previous_row_checkpoint, previous_row_target)
                            }
                        }
                    } else if pending_after.is_some_and(|point| pending_resolves_at(point, row)) {
                        scan.found_cursor(
                            pending_after.expect("the pending point was just matched"),
                            previous_row_checkpoint,
                            previous_row_target,
                        );
                    }
                }

                if preferred_column.is_some() {
                    previous_row_target = row_builder.result();
                    row_builder = TargetBuilder::new(scan.preferred);
                }
                previous_row_checkpoint = Some(current_row_checkpoint);
                current_row_checkpoint = layout;
            }
        }
    }

    VerticalScan {
        target: scan.target,
        preferred_column: scan.preferred,
        total_rows,
        cursor_row: scan.cursor_row,
    }
}

/// Finds the cursor target `row_count` visual rows away.
#[must_use]
pub fn scan_row_delta(
    source: Source<'_>,
    direction: Direction,
    row_count: usize,
    preferred_column: Option<usize>,
) -> VerticalScan {
    let summary = summarize(source, None);
    let preferred = preferred_column.unwrap_or(summary.cursor.content_column);
    let target_row = match direction {
        Direction::Up => summary.cursor.row_index.saturating_sub(row_count),
        Direction::Down => summary
            .cursor
            .row_index
            .saturating_add(row_count)
            .min(summary.total_rows.saturating_sub(1)),
    };
    VerticalScan {
        target: (target_row != summary.cursor.row_index)
            .then(|| cursor_point_at_position(source, target_row, preferred))
            .flatten(),
        preferred_column: preferred,
        total_rows: summary.total_rows,
        cursor_row: summary.cursor.row_index,
    }
}

fn count_rows(source: Source<'_>) -> usize {
    iterator(source)
        .filter(|event| matches!(event, Event::RowEnd(_)))
        .count()
}

/// Computes a defensive row window containing the cursor.
#[must_use]
pub fn visible_window(cursor_row: usize, total_rows: usize, row_limit: usize) -> VisibleWindow {
    if total_rows == 0 {
        return VisibleWindow {
            first_row: 0,
            row_count: 0,
        };
    }
    let count = row_limit.max(1);
    let clamped_cursor = cursor_row.min(total_rows - 1);
    let first = clamped_cursor.saturating_add(1).saturating_sub(count);
    VisibleWindow {
        first_row: first,
        row_count: count.min(total_rows - first),
    }
}

/// Returns the first-row prompt or continuation-row indent.
#[must_use]
pub const fn input_prefix(row_index: usize) -> InputPrefix {
    if row_index == 0 {
        InputPrefix {
            bytes: "❯ ",
            cell_width: 2,
        }
    } else {
        InputPrefix {
            bytes: "  ",
            cell_width: 2,
        }
    }
}

/// Projects a visual cursor point to a one-based terminal column.
#[must_use]
pub fn terminal_column(point: CursorPoint, terminal_cols: u16) -> u16 {
    if terminal_cols == 0 {
        return 1;
    }
    usize::from(terminal_cols)
        .min(
            input_prefix(point.row_index)
                .cell_width
                .saturating_add(point.content_column)
                .saturating_add(1),
        )
        .try_into()
        .expect("the column was bounded by a u16 terminal width")
}

/// Projects a selection anchor relative to the cursor's visible row.
#[must_use]
pub fn projected_anchor_column(summary: Summary, terminal_cols: u16) -> u16 {
    let Some(anchor) = summary.anchor else {
        return 1;
    };
    if anchor.row_index == summary.cursor.row_index {
        return terminal_column(anchor, terminal_cols);
    }
    terminal_column(
        CursorPoint {
            raw_offset: summary.cursor.raw_offset,
            row_index: summary.cursor.row_index,
            content_column: 0,
        },
        terminal_cols,
    )
}

/// Computes the cells a tab advances using absolute eight-column stops.
#[must_use]
pub fn tab_advance(prefix_cell_width: usize, content_column: usize, terminal_cols: u16) -> usize {
    if terminal_cols == 0 {
        return 0;
    }
    let columns = Column::new(terminal_cols).expect("zero columns returned above");
    let absolute_zero_based = prefix_cell_width.saturating_add(content_column);
    let current_zero_based = absolute_zero_based.min(usize::from(terminal_cols) - 1);
    let current = Column::new(
        u16::try_from(current_zero_based + 1).expect("the current column is bounded by the terminal width"),
    )
    .expect("the current column is one-based");
    usize::from(next_tab_stop_column(current, columns).get() - current.get())
}

#[cfg(test)]
mod tests;
