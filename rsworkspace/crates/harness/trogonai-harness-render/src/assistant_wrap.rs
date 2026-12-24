//! Terminal-width reflow for assistant and literal output.
//!
//! Input remains byte-oriented because streamed terminal text may contain
//! incomplete UTF-8 or arbitrary bytes inside terminal control sequences.

use crate::transcript_measure::ansi_sequence_end;
use trogonai_harness_text::width;

use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError, Uninterrupted};
use crate::sgr_state::SgrState;
use crate::widen::usize_from_u32;

mod constants;
pub use constants::LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT;
use constants::{UNIT_LOOKAHEAD_BYTES, UNIT_WINDOW_BYTES};

#[derive(Clone, Copy)]
struct WordBreak<'a> {
    start: usize,
    end: usize,
    source_end: usize,
    sgr: SgrState,
    hyperlink: Option<&'a [u8]>,
    has_preceding_word: bool,
}

#[derive(Default)]
struct WordBreaks<'a> {
    last: Option<WordBreak<'a>>,
    previous: Option<WordBreak<'a>>,
}

impl<'a> WordBreaks<'a> {
    fn record(&mut self, word_break: WordBreak<'a>) {
        if let Some(last) = self.last.as_mut() {
            if last.end == word_break.start {
                last.end = word_break.end;
                last.source_end = word_break.source_end;
                return;
            }
            self.previous = Some(*last);
        }
        self.last = Some(word_break);
    }
}

enum Osc8Update<'a> {
    Open(&'a [u8]),
    Close,
}

#[derive(Clone, Copy)]
enum AssistantContinuation {
    ListIndent(usize),
    Blockquote { indent: usize, depth: usize },
}

#[derive(Clone, Copy)]
struct ByteDisplayUnit {
    byte_len: usize,
    cell_width: usize,
}

impl ByteDisplayUnit {
    #[expect(
        clippy::expect_used,
        reason = "a display unit is one glyph, which is at most two cells wide"
    )]
    fn cell_width_u32(self) -> u32 {
        u32::try_from(self.cell_width).expect("a display unit is at most two cells wide")
    }
}

struct ByteUnitCursor<'a> {
    bytes: &'a [u8],
    valid_start: usize,
    valid_text: &'a str,
    /// Whether the valid run ends where the text's valid UTF-8 does, rather
    /// than where the window was cut.
    valid_run_complete: bool,
    window: usize,
}

impl<'a> ByteUnitCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            valid_start: 0,
            valid_text: "",
            valid_run_complete: true,
            window: UNIT_WINDOW_BYTES,
        }
    }

    fn unit_at(&mut self, index: usize) -> ByteDisplayUnit {
        if index >= self.bytes.len() {
            return ByteDisplayUnit {
                byte_len: 0,
                cell_width: 0,
            };
        }
        loop {
            if let Some(unit) = self.settled_unit(index) {
                return unit;
            }
            let end = self.bytes.len().min(index.saturating_add(self.window));
            let chunk: &'a [u8] = &self.bytes[index..end];
            let (valid_text, invalid) = chunk
                .utf8_chunks()
                .next()
                .map_or(("", &[][..]), |chunk| (chunk.valid(), chunk.invalid()));
            // Bytes that only stop short of a full character may finish once the window grows.
            let complete =
                end == self.bytes.len() || std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_some());
            self.valid_start = index;
            self.valid_text = valid_text;
            self.valid_run_complete = complete;
            if valid_text.is_empty() && complete {
                return ByteDisplayUnit {
                    byte_len: 1,
                    cell_width: 1,
                };
            }
            self.window = self.window.saturating_mul(2);
        }
    }

    /// The unit at `index` when the validated run already decides it.
    fn settled_unit(&self, index: usize) -> Option<ByteDisplayUnit> {
        let run_end = self.valid_start + self.valid_text.len();
        if index < self.valid_start || index >= run_end {
            return None;
        }
        (self.valid_run_complete || index + UNIT_LOOKAHEAD_BYTES <= run_end).then(|| self.unit_in_valid_run(index))
    }

    fn unit_in_valid_run(&self, index: usize) -> ByteDisplayUnit {
        let unit = width::display_unit_at(self.valid_text, index - self.valid_start);
        ByteDisplayUnit {
            byte_len: unit.byte_len(),
            cell_width: unit.cell_width(),
        }
    }
}

fn should_wrap_at(current: u32, unit_width: u32, columns: u16) -> bool {
    current + unit_width - 1 > u32::from(columns)
}

fn next_tab_stop_column(current: u32, columns: u16) -> u32 {
    let columns = u32::from(columns);
    if current >= columns {
        return columns;
    }
    let zero_based = current - 1;
    ((zero_based / 8 + 1) * 8 + 1).min(columns)
}

fn visible_width_ignoring_ansi(bytes: &[u8]) -> usize {
    let mut units = ByteUnitCursor::new(bytes);
    let mut total = 0_usize;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index = ansi_sequence_end(bytes, index);
            continue;
        }
        let unit = units.unit_at(index);
        if unit.byte_len == 0 {
            break;
        }
        total = total.saturating_add(unit.cell_width);
        index += unit.byte_len;
    }
    total
}

#[derive(Clone, Copy)]
struct WrapOptions {
    columns: u16,
    base_gutter: u16,
    replace_wide_at_one_content_column: bool,
    literal_command: bool,
}

/// Reflows assistant text to fit terminal columns while preserving styling.
///
/// Logical columns remain wider than `u16` so a full maximum-width row can
/// advance to its one-past-margin position.
///
/// Only the tests drive the wrapper with default options; production wraps
/// through the transcript and literal-output entry points.
#[cfg(test)]
#[must_use]
pub(crate) fn wrap_assistant_text(text: &[u8], columns: u16) -> Vec<u8> {
    wrap_without_checkpoint(
        text,
        WrapOptions {
            columns,
            base_gutter: 0,
            replace_wide_at_one_content_column: false,
            literal_command: false,
        },
    )
}

/// Width reserved for transcript assistant rows.
#[must_use]
pub const fn gutter_width(columns: u16) -> u16 {
    if columns >= 3 {
        2
    } else if columns == 2 {
        1
    } else {
        0
    }
}

/// Prefixes non-empty structural rows with `gutter` spaces.
#[must_use]
pub fn prefix_structural_rows(bytes: &[u8], gutter: u16) -> Vec<u8> {
    if gutter == 0 || bytes.is_empty() {
        return bytes.to_vec();
    }

    let mut output = Vec::with_capacity(bytes.len());
    let mut line_start = 0;
    while line_start < bytes.len() {
        let newline = bytes[line_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| line_start + offset);
        let line_end = newline.unwrap_or(bytes.len());
        if first_visible_width(&bytes[line_start..line_end]).is_some() {
            output.extend(std::iter::repeat_n(b' ', usize::from(gutter)));
        }
        output.extend_from_slice(&bytes[line_start..line_end]);
        if newline.is_some() {
            output.push(b'\n');
        }
        line_start = line_end + 1;
    }
    output
}

/// Wrapped transcript assistant text with a finalized source boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptAssistantWrap {
    /// Reflowed terminal bytes.
    pub bytes: Vec<u8>,
    /// Byte length ending after the last source hard newline.
    pub finalized_prefix_bytes: usize,
}

/// Reflows transcript assistant text and checks for pending input while building.
///
/// Logical columns use the widened representation.
pub fn wrap_transcript_assistant_text_interruptible<F>(
    text: &[u8],
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    wrap_with_checkpoint(
        text,
        WrapOptions {
            columns,
            base_gutter: gutter_width(columns),
            replace_wide_at_one_content_column: true,
            literal_command: false,
        },
        checkpoint,
        None,
        None,
    )
}

/// Reflows transcript assistant text and records the finalized source prefix.
///
/// `finalized_prefix_bytes` ends after the last source hard newline and excludes
/// soft wraps from the unfinished line.
pub fn wrap_transcript_assistant_text_with_finality_interruptible<F>(
    text: &[u8],
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptAssistantWrap, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut finalized_prefix_bytes = 0;
    let bytes = wrap_with_checkpoint(
        text,
        WrapOptions {
            columns,
            base_gutter: gutter_width(columns),
            replace_wide_at_one_content_column: true,
            literal_command: false,
        },
        checkpoint,
        Some(&mut finalized_prefix_bytes),
        None,
    )?;
    Ok(TranscriptAssistantWrap {
        bytes,
        finalized_prefix_bytes,
    })
}

/// Reflows canonical command output as literal terminal text.
///
/// Logical columns use the widened representation.
#[must_use]
pub fn wrap_literal_command_output(text: &[u8], columns: u16) -> Vec<u8> {
    if columns == 0 {
        return Vec::new();
    }
    wrap_without_checkpoint(
        text,
        WrapOptions {
            columns,
            base_gutter: if columns >= 3 { 2 } else { 0 },
            replace_wide_at_one_content_column: true,
            literal_command: true,
        },
    )
}

/// Reflows literal tool detail with the rail used by expanded tool output.
///
/// Logical columns use the widened representation.
#[must_use]
pub fn wrap_literal_tool_output(text: &[u8], columns: u16) -> Vec<u8> {
    match wrap_literal_tool_output_interruptible::<fn() -> bool>(text, columns, None) {
        Ok(output) => output,
        Err(BuildCheckpointError::InputPending) => {
            unreachable!("no checkpoint can report pending input")
        }
    }
}

/// Reflows literal tool detail and checks for pending input while building.
///
/// Logical columns use the widened representation.
pub fn wrap_literal_tool_output_interruptible<F>(
    text: &[u8],
    columns: u16,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Vec<u8>, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    if columns == 0 {
        return Ok(Vec::new());
    }
    wrap_with_checkpoint(
        text,
        WrapOptions {
            columns,
            base_gutter: if columns >= 4 {
                3
            } else if columns >= 3 {
                2
            } else {
                0
            },
            replace_wide_at_one_content_column: true,
            literal_command: true,
        },
        checkpoint,
        None,
        None,
    )
}

fn wrap_without_checkpoint(text: &[u8], options: WrapOptions) -> Vec<u8> {
    match wrap_with_checkpoint::<fn() -> bool>(text, options, None, None, None) {
        Ok(output) => output,
        Err(BuildCheckpointError::InputPending) => {
            unreachable!("no checkpoint can report pending input")
        }
    }
}

fn wrap_with_checkpoint<F>(
    text: &[u8],
    options: WrapOptions,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    mut finalized_prefix_bytes: Option<&mut usize>,
    mut source_map: Option<&mut RetentionSourceMap>,
) -> Result<Vec<u8>, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let WrapOptions {
        columns,
        base_gutter,
        replace_wide_at_one_content_column,
        literal_command,
    } = options;
    let mut output = Vec::new();
    if let Some(bytes) = finalized_prefix_bytes.as_deref_mut() {
        *bytes = 0;
    }
    let finalized_source_end = finalized_prefix_bytes
        .is_some()
        .then(|| text.iter().rposition(|byte| *byte == b'\n').map(|index| index + 1))
        .flatten();
    if columns == 0 {
        return Ok(output);
    }
    if text.is_empty() {
        if literal_command {
            append_assistant_row_start(&mut output, base_gutter, SgrState::default(), None, true);
        }
        return Ok(output);
    }
    if let Some(map) = source_map.as_deref_mut() {
        map.rows.push(0);
    }

    let mut sgr = SgrState::default();
    let mut hyperlink = None;
    let content_columns = columns.saturating_sub(base_gutter);
    let mut current_column = u32::from(base_gutter) + 1;
    let mut continuation = (!literal_command).then(|| assistant_continuation(text, 0)).flatten();
    let mut word_breaks = WordBreaks::default();
    let mut has_word_on_row = false;
    let mut row_has_content = false;
    let mut zero_width_run_bytes = 0_usize;
    let mut units = ByteUnitCursor::new(text);
    let mut index = 0;

    while index < text.len() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if !row_has_content
            && !literal_command
            && let Some(marker_end) = infeasible_marker_end(text, index, base_gutter, columns)
        {
            index = marker_end;
            continue;
        }
        if let Some(map) = source_map.as_deref_mut() {
            map.record(index, output.len());
        }

        let byte = text[index];
        if byte == 0x1b {
            let end = ansi_sequence_end(text, index);
            if end <= index {
                output.extend_from_slice(&text[index..]);
                break;
            }
            let sequence = &text[index..end];
            sgr.apply(sequence);
            if let Some(update) = osc8_update(sequence) {
                match update {
                    Osc8Update::Open(open) => hyperlink = Some(open),
                    Osc8Update::Close => hyperlink = None,
                }
            }
            if base_gutter == 0 || row_has_content {
                output.extend_from_slice(sequence);
            }
            index = end;
            continue;
        }

        if matches!(byte, b'\r' | b'\n') {
            if literal_command && !row_has_content {
                append_assistant_row_start(&mut output, base_gutter, sgr, hyperlink, true);
            }
            if base_gutter > 0 && row_has_content {
                close_assistant_row_styles(&mut output, sgr, hyperlink);
            }
            output.push(byte);
            current_column = u32::from(base_gutter) + 1;
            index += 1;
            if byte == b'\n'
                && let Some(map) = source_map.as_deref_mut()
            {
                map.rows.push(index);
            }
            if let (Some(bytes), Some(source_end)) = (finalized_prefix_bytes.as_deref_mut(), finalized_source_end)
                && index == source_end
            {
                *bytes = output.len();
            }
            continuation = (!literal_command)
                .then(|| assistant_continuation(text, index))
                .flatten();
            word_breaks = WordBreaks::default();
            has_word_on_row = false;
            row_has_content = false;
            zero_width_run_bytes = 0;
            continue;
        }

        if byte == b'\t' {
            if base_gutter > 0 && !row_has_content {
                append_assistant_row_start(&mut output, base_gutter, sgr, hyperlink, literal_command);
                row_has_content = true;
            }
            let next_column = next_tab_stop_column(current_column, columns);
            output.extend(std::iter::repeat_n(
                b' ',
                usize_from_u32(next_column.saturating_sub(current_column)),
            ));
            current_column = current_column.max(next_column);
            index += 1;
            zero_width_run_bytes = 0;
            continue;
        }
        if byte < 32 {
            if base_gutter == 0 || row_has_content {
                output.push(byte);
            }
            index += 1;
            continue;
        }

        let unit = units.unit_at(index);
        let unit_width = unit.cell_width;
        if unit_width == 0 {
            if literal_command
                && zero_width_run_bytes.saturating_add(unit.byte_len) > LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT
            {
                current_column = append_assistant_continuation(&mut output, sgr, hyperlink, continuation, options, 1);
                word_breaks = WordBreaks::default();
                has_word_on_row = false;
                row_has_content = true;
                zero_width_run_bytes = 0;
                if let Some(map) = source_map.as_deref_mut() {
                    map.rows.push(index);
                }
            }
            if base_gutter > 0 && !row_has_content {
                append_assistant_row_start(&mut output, base_gutter, sgr, hyperlink, literal_command);
                row_has_content = true;
            }
            if let Some(map) = source_map.as_deref_mut() {
                map.record(index, output.len());
            }
            output.extend_from_slice(&text[index..index + unit.byte_len]);
            if literal_command {
                zero_width_run_bytes += unit.byte_len;
            }
            index += unit.byte_len;
            continue;
        } else if literal_command {
            zero_width_run_bytes = 0;
        }

        let replace_wide_unit = replace_wide_at_one_content_column && content_columns == 1 && unit_width == 2;
        let visible_width = if replace_wide_unit {
            1_u32
        } else {
            unit.cell_width_u32()
        };

        if byte == b' ' && should_wrap_at(current_column, visible_width, columns) {
            let mut moved_for_orphan = false;
            if let Some(word_break) = word_breaks.last {
                let next_word_start = index + unit.byte_len;
                if remaining_word_width(text, next_word_start) > 0
                    && is_final_word_on_line(text, next_word_start)
                    && word_break_fits(
                        &output[word_break.end..],
                        text,
                        next_word_start,
                        continuation,
                        columns,
                        base_gutter,
                    )
                {
                    let next_width = first_visible_width(&text[next_word_start..]).unwrap_or(visible_width);
                    if let Some(reflowed_column) = reflow_at_word_break(
                        &mut output,
                        word_break,
                        continuation,
                        options,
                        next_width,
                        source_map.as_deref_mut(),
                    ) {
                        current_column = reflowed_column;
                        word_breaks = WordBreaks::default();
                        has_word_on_row = true;
                        row_has_content = true;
                        moved_for_orphan = true;
                        if let Some(map) = source_map.as_deref_mut() {
                            map.rows.push(word_break.source_end);
                        }
                    }
                }
            }
            if !moved_for_orphan {
                current_column =
                    append_assistant_continuation(&mut output, sgr, hyperlink, continuation, options, visible_width);
                word_breaks = WordBreaks::default();
                has_word_on_row = false;
                row_has_content = true;
                index += unit.byte_len;
                if let Some(map) = source_map.as_deref_mut() {
                    map.rows.push(index);
                }
                continue;
            }
        }

        if should_wrap_at(current_column, visible_width, columns)
            && let Some(word_break) = word_breaks.last
        {
            let mut break_to_use = word_break;
            if let Some(previous) = word_breaks.previous
                && previous.has_preceding_word
                && is_final_word_on_line(text, index)
                && word_break_fits(&output[previous.end..], text, index, continuation, columns, base_gutter)
            {
                break_to_use = previous;
            }

            if let Some(reflowed_column) = reflow_at_word_break(
                &mut output,
                break_to_use,
                continuation,
                options,
                visible_width,
                source_map.as_deref_mut(),
            ) {
                current_column = reflowed_column;
                word_breaks = WordBreaks::default();
                row_has_content = true;
                if let Some(map) = source_map.as_deref_mut() {
                    map.rows.push(break_to_use.source_end);
                }
            }
        }

        if should_wrap_at(current_column, visible_width, columns) {
            current_column =
                append_assistant_continuation(&mut output, sgr, hyperlink, continuation, options, visible_width);
            word_breaks = WordBreaks::default();
            has_word_on_row = false;
            row_has_content = true;
            if let Some(map) = source_map.as_deref_mut() {
                map.rows.push(index);
            }
        }

        if base_gutter > 0 && !row_has_content {
            append_assistant_row_start(&mut output, base_gutter, sgr, hyperlink, literal_command);
            row_has_content = true;
        }
        if let Some(map) = source_map.as_deref_mut() {
            map.record(index, output.len());
        }

        let space_start = output.len();
        if replace_wide_unit {
            output.push(b'?');
        } else {
            output.extend_from_slice(&text[index..index + unit.byte_len]);
        }
        current_column += visible_width;
        if byte == b' '
            && has_word_on_row
            && !is_continuation_marker_separator(current_column - 1, continuation, base_gutter)
        {
            word_breaks.record(WordBreak {
                start: space_start,
                end: output.len(),
                source_end: index + unit.byte_len,
                sgr,
                hyperlink,
                has_preceding_word: word_breaks.last.is_some(),
            });
        } else if byte != b' ' {
            has_word_on_row = true;
        }
        index += unit.byte_len;
    }
    if let Some(map) = source_map {
        map.record(text.len(), output.len());
    }

    if literal_command && !row_has_content {
        append_assistant_row_start(&mut output, base_gutter, sgr, hyperlink, true);
    }
    Ok(output)
}

fn close_assistant_row_styles(output: &mut Vec<u8>, sgr: SgrState, hyperlink: Option<&[u8]>) {
    if sgr.is_active() {
        output.extend_from_slice(b"\x1b[0m");
    }
    if hyperlink.is_some() {
        output.extend_from_slice(b"\x1b]8;;\x1b\\");
    }
}

fn append_assistant_row_start(
    output: &mut Vec<u8>,
    base_gutter: u16,
    sgr: SgrState,
    hyperlink: Option<&[u8]>,
    literal_command: bool,
) {
    if literal_command && base_gutter >= 2 {
        output.extend_from_slice("│ ".as_bytes());
        output.extend(std::iter::repeat_n(b' ', usize::from(base_gutter - 2)));
    } else {
        output.extend(std::iter::repeat_n(b' ', usize::from(base_gutter)));
    }
    if sgr.is_active() {
        let mut reopen = [0_u8; 64];
        let count = sgr.write_opens(&mut reopen);
        output.extend_from_slice(&reopen[..count]);
    }
    if let Some(open) = hyperlink {
        output.extend_from_slice(open);
    }
}

/// A bounded physical-row projection of literal command output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralCommandOutputPrefix {
    /// Wrapped bytes admitted by the row limit.
    pub bytes: Vec<u8>,
    /// Whether source or wrapped rows remain after the prefix.
    pub has_more: bool,
}

/// Produces a bounded literal-output prefix with stable wrap lookahead.
///
/// Logical columns use the widened representation.
#[must_use]
pub fn wrap_literal_command_output_prefix(text: &[u8], columns: u16, row_limit: usize) -> LiteralCommandOutputPrefix {
    if row_limit == 0 || columns == 0 {
        return LiteralCommandOutputPrefix {
            bytes: Vec::new(),
            has_more: !text.is_empty(),
        };
    }

    let lookahead_rows = row_limit.saturating_add(3);
    let source_end = literal_lookahead_end(text, columns, lookahead_rows);
    let wrapped = wrap_literal_command_output(&text[..source_end], columns);
    let prefix = literal_physical_row_prefix(&wrapped, row_limit);
    LiteralCommandOutputPrefix {
        bytes: prefix.to_vec(),
        has_more: source_end < text.len() || literal_hard_line_count(&wrapped) > row_limit,
    }
}

fn literal_lookahead_end(text: &[u8], columns: u16, row_limit: usize) -> usize {
    let gutter: u16 = if columns >= 3 { 2 } else { 0 };
    let mut current_column = u32::from(gutter) + 1;
    let mut rows = 1_usize;
    let mut zero_width_run_bytes = 0_usize;
    let mut units = ByteUnitCursor::new(text);
    let mut index = 0;
    while index < text.len() && rows <= row_limit {
        let byte = text[index];
        if matches!(byte, b'\r' | b'\n') {
            rows += 1;
            current_column = u32::from(gutter) + 1;
            zero_width_run_bytes = 0;
            index += 1;
            continue;
        }
        if byte == b'\t' {
            current_column = current_column.max(next_tab_stop_column(current_column, columns));
            zero_width_run_bytes = 0;
            index += 1;
            continue;
        }
        let unit = units.unit_at(index);
        if unit.cell_width == 0 {
            if zero_width_run_bytes.saturating_add(unit.byte_len) > LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT {
                rows += 1;
                current_column = u32::from(gutter) + 1;
                zero_width_run_bytes = 0;
                if rows > row_limit {
                    break;
                }
            }
            zero_width_run_bytes += unit.byte_len;
            index += unit.byte_len;
            continue;
        }
        zero_width_run_bytes = 0;
        let unit_width = unit.cell_width_u32();
        if should_wrap_at(current_column, unit_width, columns) {
            rows += 1;
            current_column = u32::from(gutter) + 1;
            if rows > row_limit {
                break;
            }
        }
        current_column += unit_width;
        index += unit.byte_len;
    }
    index
}

fn literal_hard_line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        0
    } else {
        bytes.iter().filter(|byte| **byte == b'\n').count() + 1
    }
}

fn literal_physical_row_prefix(bytes: &[u8], row_count: usize) -> &[u8] {
    if row_count == 0 {
        return &bytes[..0];
    }
    let mut rows = 1;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        if rows == row_count {
            return &bytes[..index];
        }
        rows += 1;
    }
    bytes
}

fn append_assistant_continuation(
    output: &mut Vec<u8>,
    sgr: SgrState,
    hyperlink: Option<&[u8]>,
    continuation: Option<AssistantContinuation>,
    options: WrapOptions,
    next_width: u32,
) -> u32 {
    close_assistant_row_styles(output, sgr, hyperlink);
    output.push(b'\n');

    let base_gutter = options.base_gutter;
    if options.literal_command && base_gutter >= 2 {
        output.extend_from_slice("│ ".as_bytes());
        output.extend(std::iter::repeat_n(b' ', usize::from(base_gutter - 2)));
    } else {
        output.extend(std::iter::repeat_n(b' ', usize::from(base_gutter)));
    }
    let mut current_column = u32::from(base_gutter) + 1;
    if let Some(prefix) = continuation {
        let indent = continuation_width(prefix);
        if let Ok(total_indent) = u16::try_from(usize::from(base_gutter) + indent)
            && total_indent < options.columns
            && usize_from_u32(next_width) <= usize::from(options.columns - total_indent)
        {
            match prefix {
                AssistantContinuation::ListIndent(_) => {
                    output.extend(std::iter::repeat_n(b' ', indent));
                }
                AssistantContinuation::Blockquote { indent, depth } => {
                    output.extend(std::iter::repeat_n(b' ', indent));
                    for _ in 0..depth {
                        output.extend_from_slice(b"\x1b[2m\xe2\x94\x82 \x1b[22m");
                    }
                }
            }
            current_column = u32::from(total_indent) + 1;
        }
    }
    if sgr.is_active() {
        let mut reopen = [0_u8; 64];
        let count = sgr.write_opens(&mut reopen);
        output.extend_from_slice(&reopen[..count]);
    }
    if let Some(open) = hyperlink {
        output.extend_from_slice(open);
    }
    current_column
}

fn reflow_at_word_break(
    output: &mut Vec<u8>,
    word_break: WordBreak<'_>,
    continuation: Option<AssistantContinuation>,
    options: WrapOptions,
    next_width: u32,
    source_map: Option<&mut RetentionSourceMap>,
) -> Option<u32> {
    let suffix_width = visible_width_ignoring_ansi(&output[word_break.end..]);
    let first_width = first_visible_width(&output[word_break.end..]).unwrap_or(next_width);
    let local_indent = continuation.map_or(0, continuation_width);
    let indent = usize::from(options.base_gutter) + local_indent;
    // A suffix too wide for u16 is wider than any terminal row, so it cannot fit either.
    let Ok(suffix_width) = u16::try_from(suffix_width) else {
        return None;
    };
    if indent >= usize::from(options.columns)
        || usize::from(suffix_width) + usize_from_u32(next_width) > usize::from(options.columns) - indent
    {
        return None;
    }

    let mut replacement = Vec::new();
    let current_column = append_assistant_continuation(
        &mut replacement,
        word_break.sgr,
        word_break.hyperlink,
        continuation,
        options,
        first_width,
    );
    let replacement_len = replacement.len();
    output.splice(word_break.start..word_break.end, replacement);
    if let Some(map) = source_map {
        for point in map.points.iter_mut().rev() {
            if point.rendered <= word_break.start {
                break;
            }
            point.rendered = if point.rendered >= word_break.end {
                word_break.start + replacement_len + point.rendered - word_break.end
            } else {
                word_break.start
            };
        }
    }
    Some(current_column + u32::from(suffix_width))
}

fn osc8_update(sequence: &[u8]) -> Option<Osc8Update<'_>> {
    if !sequence.starts_with(b"\x1b]8;") {
        return None;
    }
    let terminator_len = if sequence.last() == Some(&0x07) {
        1
    } else if sequence.ends_with(b"\x1b\\") {
        2
    } else {
        return None;
    };
    let payload = &sequence[4..sequence.len() - terminator_len];
    let separator = payload.iter().position(|byte| *byte == b';')?;
    if separator + 1 == payload.len() {
        Some(Osc8Update::Close)
    } else {
        Some(Osc8Update::Open(sequence))
    }
}

fn first_visible_width(text: &[u8]) -> Option<u32> {
    let mut units = ByteUnitCursor::new(text);
    let mut index = 0;
    while index < text.len() {
        if text[index] == 0x1b {
            let end = ansi_sequence_end(text, index);
            if end <= index {
                return None;
            }
            index = end;
            continue;
        }
        if text[index] < 32 {
            return None;
        }
        let unit = units.unit_at(index);
        if unit.cell_width > 0 {
            return Some(unit.cell_width_u32());
        }
        index += unit.byte_len;
    }
    None
}

fn infeasible_marker_end(text: &[u8], start: usize, base_gutter: u16, columns: u16) -> Option<usize> {
    let marker = footnote_prefix(text, start)
        .or_else(|| definition_prefix_end(text, start).map(|end| MarkerPrefix { end, indent: 2 }))?;
    let next_width = first_visible_width(&text[marker.end..]).unwrap_or(1);
    (usize::from(base_gutter) + marker.indent + usize_from_u32(next_width) > usize::from(columns)).then_some(marker.end)
}

fn is_continuation_marker_separator(
    column_before_space: u32,
    continuation: Option<AssistantContinuation>,
    base_gutter: u16,
) -> bool {
    continuation.is_some_and(|prefix| {
        usize_from_u32(column_before_space) == usize::from(base_gutter) + continuation_width(prefix)
    })
}

fn word_break_fits(
    suffix: &[u8],
    text: &[u8],
    word_start: usize,
    continuation: Option<AssistantContinuation>,
    columns: u16,
    base_gutter: u16,
) -> bool {
    let indent = usize::from(base_gutter) + continuation.map_or(0, continuation_width);
    if indent >= usize::from(columns) {
        return false;
    }
    let available = usize::from(columns) - indent;
    visible_width_ignoring_ansi(suffix) + remaining_word_width(text, word_start) <= available
}

fn remaining_word_width(text: &[u8], start: usize) -> usize {
    let mut units = ByteUnitCursor::new(text);
    let mut width = 0;
    let mut index = start;
    while index < text.len() {
        if text[index] == 0x1b {
            let end = ansi_sequence_end(text, index);
            if end <= index {
                break;
            }
            index = end;
            continue;
        }
        if matches!(text[index], b' ' | b'\r' | b'\n') {
            break;
        }
        let unit = units.unit_at(index);
        width += unit.cell_width;
        index += unit.byte_len;
    }
    width
}

fn is_final_word_on_line(text: &[u8], start: usize) -> bool {
    let mut units = ByteUnitCursor::new(text);
    let mut index = start;
    let mut passed_current_word = false;
    while index < text.len() {
        if text[index] == 0x1b {
            let end = ansi_sequence_end(text, index);
            if end <= index {
                return true;
            }
            index = end;
            continue;
        }
        if matches!(text[index], b'\r' | b'\n') {
            return true;
        }
        if text[index] == b' ' {
            passed_current_word = true;
            index += 1;
            continue;
        }
        if passed_current_word {
            return false;
        }
        index += units.unit_at(index).byte_len;
    }
    true
}

const fn continuation_width(continuation: AssistantContinuation) -> usize {
    match continuation {
        AssistantContinuation::ListIndent(indent) => indent,
        AssistantContinuation::Blockquote { indent, depth } => indent + 2 * depth,
    }
}

fn assistant_continuation(text: &[u8], line_start: usize) -> Option<AssistantContinuation> {
    if let Some(indent) = list_continuation_indent_width(text, line_start) {
        return Some(AssistantContinuation::ListIndent(indent));
    }
    if definition_prefix_end(text, line_start).is_some() {
        return Some(AssistantContinuation::ListIndent(2));
    }
    if let Some(prefix) = footnote_prefix(text, line_start) {
        return Some(AssistantContinuation::ListIndent(prefix.indent));
    }
    if let Some(indent) = footnote_continuation_indent(text, line_start) {
        return Some(AssistantContinuation::ListIndent(indent));
    }

    let mut index = line_start;
    while text.get(index) == Some(&b' ') {
        index += 1;
    }
    let indent = index - line_start;
    let mut depth = 0;
    while let Some(end) = blockquote_marker_end(text, index) {
        depth += 1;
        index = end;
    }
    if depth > 0 {
        return Some(AssistantContinuation::Blockquote { indent, depth });
    }
    prose_indent(text, line_start).map(AssistantContinuation::ListIndent)
}

fn prose_indent(text: &[u8], line_start: usize) -> Option<usize> {
    let mut index = line_start;
    let mut width = 0;
    let mut line_end = None;
    while index < text.len() {
        match text[index] {
            b' ' => {
                width += 1;
                index += 1;
            }
            0x1b => {
                if line_end.is_none() {
                    let end = text[index..]
                        .iter()
                        .position(|byte| *byte == b'\r' || *byte == b'\n')
                        .map(|offset| index + offset)
                        .unwrap_or(text.len());
                    line_end = Some(end);
                }
                let sequence_end = ansi_sequence_end(text, index);
                let sequence = text.get(index..sequence_end)?;
                if sequence.len() < 3 {
                    return None;
                }
                let sgr = sequence.starts_with(b"\x1b[") && sequence.ends_with(b"m");
                if !sgr && osc8_update(sequence).is_none() {
                    return None;
                }
                index = sequence_end;
            }
            0..=8 | 9..=13 | 14..=26 | 28..=31 | 127 => return None,
            _ => return (width > 0).then_some(width),
        }
    }
    None
}

fn definition_prefix_end(text: &[u8], start: usize) -> Option<usize> {
    const DIM_OPEN: &[u8] = b"\x1b[2m";
    const DIM_CLOSE: &[u8] = b"\x1b[22m";

    let mut index = start;
    if !text.get(index..)?.starts_with(DIM_OPEN) {
        return None;
    }
    index += DIM_OPEN.len();
    index = skip_pacer_dim_reassertions(text, index);
    if text.get(index) != Some(&b' ') {
        return None;
    }
    index += 1;
    index = skip_pacer_dim_reassertions(text, index);
    if text.get(index) != Some(&b' ') {
        return None;
    }
    index += 1;
    index = skip_pacer_dim_reassertions(text, index);
    text.get(index..)?
        .starts_with(DIM_CLOSE)
        .then_some(index + DIM_CLOSE.len())
}

#[derive(Clone, Copy)]
struct MarkerPrefix {
    end: usize,
    indent: usize,
}

fn footnote_prefix(text: &[u8], start: usize) -> Option<MarkerPrefix> {
    let mut index = footnote_dim_open_end(text, start)?;
    index = skip_pacer_dim_reassertions(text, index);
    if text.get(index) != Some(&b'[') {
        return None;
    }
    index += 1;
    index = skip_pacer_dim_reassertions(text, index);

    let mut digits = 0;
    while text.get(index).is_some_and(u8::is_ascii_digit) {
        digits += 1;
        index += 1;
        index = skip_pacer_dim_reassertions(text, index);
    }
    if digits == 0 || text.get(index) != Some(&b']') {
        return None;
    }
    index += 1;
    index = skip_pacer_dim_reassertions(text, index);
    if text.get(index) != Some(&b' ') {
        return None;
    }
    index += 1;
    let close_end = footnote_prefix_boundary_end(text, index)?;
    Some(MarkerPrefix {
        end: close_end,
        indent: digits + 3,
    })
}

fn footnote_continuation_indent(text: &[u8], start: usize) -> Option<usize> {
    let mut index = footnote_dim_open_end(text, start)?;
    let mut indent = 0;
    loop {
        index = skip_pacer_dim_reassertions(text, index);
        if text.get(index) != Some(&b' ') {
            break;
        }
        indent += 1;
        index += 1;
    }
    if indent < 4 {
        return None;
    }
    footnote_prefix_boundary_end(text, index)?;
    Some(indent)
}

fn footnote_prefix_boundary_end(text: &[u8], start: usize) -> Option<usize> {
    if let Some(end) = dim_close_end(text, start) {
        return Some(end);
    }
    const REASSERT: &[u8] = b"\x1b[0m\x1b[2m";
    text.get(start..)?
        .starts_with(REASSERT)
        .then_some(start + REASSERT.len())
}

fn footnote_dim_open_end(text: &[u8], start: usize) -> Option<usize> {
    const RESET: &[u8] = b"\x1b[0m";
    const DIM_OPEN: &[u8] = b"\x1b[2m";

    let mut index = start;
    if text.get(index..)?.starts_with(RESET) {
        index += RESET.len();
    }
    if !text.get(index..)?.starts_with(DIM_OPEN) {
        return None;
    }
    while text.get(index..).is_some_and(|tail| tail.starts_with(DIM_OPEN)) {
        index += DIM_OPEN.len();
    }
    Some(index)
}

fn dim_close_end(text: &[u8], start: usize) -> Option<usize> {
    for close in [b"\x1b[22m".as_slice(), b"\x1b[0m".as_slice()] {
        if text.get(start..)?.starts_with(close) {
            return Some(start + close.len());
        }
    }
    None
}

fn blockquote_marker_end(text: &[u8], start: usize) -> Option<usize> {
    const DIM_OPEN: &[u8] = b"\x1b[2m";
    const DIM_CLOSE: &[u8] = b"\x1b[22m";
    const VERTICAL_RULE: &[u8] = b"\xe2\x94\x82";

    let mut index = start;
    if !text.get(index..)?.starts_with(DIM_OPEN) {
        return None;
    }
    index += DIM_OPEN.len();
    index = skip_pacer_dim_reassertions(text, index);
    if !text.get(index..)?.starts_with(VERTICAL_RULE) {
        return None;
    }
    index += VERTICAL_RULE.len();
    index = skip_pacer_dim_reassertions(text, index);
    if text.get(index) != Some(&b' ') {
        return None;
    }
    index += 1;
    index = skip_pacer_dim_reassertions(text, index);
    text.get(index..)?
        .starts_with(DIM_CLOSE)
        .then_some(index + DIM_CLOSE.len())
}

fn list_continuation_indent_width(text: &[u8], line_start: usize) -> Option<usize> {
    const DIM_OPEN: &[u8] = b"\x1b[2m";
    const DIM_CLOSE: &[u8] = b"\x1b[22m";
    const BULLET: &[u8] = b"\xe2\x80\xa2";

    let mut index = line_start;
    while text.get(index) == Some(&b' ') {
        index += 1;
    }
    let indent = index - line_start;
    if let Some(task_width) = task_marker_width(text, index) {
        return Some(indent + task_width);
    }
    if !text.get(index..)?.starts_with(DIM_OPEN) {
        return None;
    }
    index += DIM_OPEN.len();
    index = skip_pacer_dim_reassertions(text, index);

    if let Some(task_width) = dim_task_marker_width(text, index) {
        return Some(indent + task_width);
    }

    if text.get(index..)?.starts_with(BULLET) {
        index += BULLET.len();
        index = skip_pacer_dim_reassertions(text, index);
        if text.get(index) != Some(&b' ') {
            return None;
        }
        index += 1;
        index = skip_pacer_dim_reassertions(text, index);
        if !text.get(index..)?.starts_with(DIM_CLOSE) {
            return None;
        }
        return Some(indent + 2);
    }

    let mut marker_width = 0;
    while text.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
        marker_width += 1;
        index = skip_pacer_dim_reassertions(text, index);
    }
    if marker_width == 0 || text.get(index) != Some(&b'.') {
        return None;
    }
    index += 1;
    marker_width += 1;
    index = skip_pacer_dim_reassertions(text, index);
    if !text.get(index..)?.starts_with(DIM_CLOSE) {
        return None;
    }
    index += DIM_CLOSE.len();
    if text.get(index) != Some(&b' ') {
        return None;
    }
    index += 1;

    if let Some(task_width) = task_marker_width(text, index) {
        return Some(indent + marker_width + 1 + task_width);
    }
    Some(indent + marker_width + 1)
}

fn dim_task_marker_width(text: &[u8], start: usize) -> Option<usize> {
    const DIM_CLOSE: &[u8] = b"\x1b[22m";
    const PENDING: &[u8] = b"\xe2\x98\x90";

    let mut index = skip_pacer_dim_reassertions(text, start);
    if !text.get(index..)?.starts_with(PENDING) {
        return None;
    }
    index += PENDING.len();
    index = skip_pacer_dim_reassertions(text, index);

    let mut width = 1;
    if text.get(index) == Some(&b' ') {
        index += 1;
        width += 1;
        index = skip_pacer_dim_reassertions(text, index);
    }
    text.get(index..)?.starts_with(DIM_CLOSE).then_some(width)
}

fn task_marker_width(text: &[u8], start: usize) -> Option<usize> {
    const DIM_OPEN: &[u8] = b"\x1b[2m";
    const COMPLETED_OPENS: [&[u8]; 2] = [b"\x1b[38;5;252m", b"\x1b[38;5;238m"];
    const COMPLETED_CLOSE: &[u8] = b"\x1b[39m";
    const COMPLETED: &[u8] = b"\xe2\x9c\x93";

    if text.get(start..)?.starts_with(DIM_OPEN) {
        return dim_task_marker_width(text, start + DIM_OPEN.len());
    }

    let mut index = start;
    let open_len = COMPLETED_OPENS
        .iter()
        .find(|open| text.get(index..).is_some_and(|tail| tail.starts_with(open)))?
        .len();
    index += open_len;
    if !text.get(index..)?.starts_with(COMPLETED) {
        return None;
    }
    index += COMPLETED.len();
    if !text.get(index..)?.starts_with(COMPLETED_CLOSE) {
        return None;
    }
    index += COMPLETED_CLOSE.len();

    let mut width = 1;
    if text.get(index) == Some(&b' ') {
        width += 1;
    }
    Some(width)
}

fn skip_pacer_dim_reassertions(text: &[u8], start: usize) -> usize {
    const REASSERT: &[u8] = b"\x1b[0m\x1b[2m";
    let mut index = start;
    while text.get(index..).is_some_and(|tail| tail.starts_with(REASSERT)) {
        index += REASSERT.len();
    }
    index
}

/// Source/rendered coordinate map emitted by assistant wrapping.
#[derive(Clone, Debug, Default)]
pub struct RetentionSourceMap {
    /// Source byte offset at the start of each wrapped row.
    pub rows: Vec<usize>,
    points: Vec<RetentionSourcePoint>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RetentionSourcePoint {
    source: usize,
    rendered: usize,
}

impl RetentionSourceMap {
    /// Maps one rendered offset back to its source byte.
    #[must_use]
    pub fn source_at(&self, rendered: usize) -> usize {
        self.boundary(BoundaryField::Rendered, rendered).source
    }

    /// Maps one source byte to its rendered offset.
    #[must_use]
    pub fn rendered_at(&self, source: usize) -> usize {
        self.boundary(BoundaryField::Source, source).rendered
    }

    fn boundary(&self, field: BoundaryField, offset: usize) -> RetentionSourcePoint {
        let value = |point: RetentionSourcePoint| match field {
            BoundaryField::Source => point.source,
            BoundaryField::Rendered => point.rendered,
        };
        let mut lo = 0;
        let mut hi = self.points.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if value(self.points[mid]) <= offset {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            RetentionSourcePoint { source: 0, rendered: 0 }
        } else {
            self.points[lo - 1]
        }
    }

    fn record(&mut self, source: usize, rendered: usize) {
        self.points.push(RetentionSourcePoint { source, rendered });
    }
}

#[derive(Clone, Copy)]
enum BoundaryField {
    Source,
    Rendered,
}

/// Builds a source map from the same wrapping decisions as transcript output.
#[must_use]
pub fn retention_source_map(text: &[u8], columns: u16) -> RetentionSourceMap {
    let mut map = RetentionSourceMap::default();
    let wrapped = wrap_with_checkpoint::<fn() -> bool>(
        text,
        WrapOptions {
            columns,
            base_gutter: gutter_width(columns),
            replace_wide_at_one_content_column: true,
            literal_command: false,
        },
        None,
        None,
        Some(&mut map),
    )
    .uninterrupted();
    let mut leading = 0;
    while leading < wrapped.len() && wrapped[leading] == b'\n' {
        leading += 1;
    }
    for point in &mut map.points {
        point.rendered = point.rendered.saturating_sub(leading);
    }
    map.rows.drain(..leading.min(map.rows.len()));
    map
}

#[cfg(test)]
mod tests;
