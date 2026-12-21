//! The grid as bytes: everything bounded about a terminal, written so a later
//! process can pick the session back up.
//!
//! The durable store owns cursor anchoring and wraps these opaque bytes in its
//! own envelope.

use crate::limits::MAX_CHECKPOINT_PAYLOAD_BYTES;
use crate::render::CursorShape;

use super::cell::Cell;
use super::color::Color;
use super::hyperlink::HyperlinkResource;
use super::saved::{SavedCursor, SavedScreen};
use super::style::{Style, StyleFlags};
use super::{
    CHECKPOINT_LAST_COLUMN_REVISION, CHECKPOINT_LEGACY_REVISION, CHECKPOINT_MAGIC, CHECKPOINT_SCHEMA_REVISION, Grid,
    LastColumnWrite, MAX_COMBINING_POOL_BYTES, MAX_CSI_INTERMEDIATES, MAX_CSI_PARAMS, MAX_HYPERLINK_POOL_BYTES,
    MAX_POOL_ENTRIES, MAX_STRING_BYTES, MAX_SYNC_BYTES, State,
};

use crate::engine::constants::{MOUSE_MODE_BITS, STYLE_FLAG_PADDING};

/// Why a grid and a checkpoint payload could not be turned into one another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidEngineCheckpointError {
    /// The payload would be, or is, larger than one may be.
    #[error("an engine checkpoint is at most {MAX_CHECKPOINT_PAYLOAD_BYTES} bytes")]
    TooLarge,
    /// The bytes are not an engine checkpoint, or describe a grid that is not
    /// one.
    #[error("the payload is not an engine checkpoint")]
    Malformed,
    /// The payload is an engine checkpoint from a build that wrote a different
    /// shape.
    #[error("engine checkpoint revision {0} is not this build's {CHECKPOINT_SCHEMA_REVISION}")]
    UnsupportedRevision(u16),
}

/// The name [`InvalidEngineCheckpointError`] had before every error type ended in `Error`.
pub type InvalidEngineCheckpoint = InvalidEngineCheckpointError;

impl Grid {
    /// Every bounded piece of terminal state, as bytes.
    ///
    /// # Errors
    ///
    /// [`InvalidEngineCheckpointError`] when the grid does not hold together, or
    /// when its payload would be larger than one may be.
    pub fn checkpoint_payload(&self) -> Result<Vec<u8>, InvalidEngineCheckpointError> {
        self.validate_checkpoint_state()?;
        let mut encoder = CheckpointEncoder::default();
        encoder.bytes(CHECKPOINT_MAGIC)?;
        encoder.int_u16(CHECKPOINT_SCHEMA_REVISION)?;
        encode_grid_state(&mut encoder, self)?;
        Ok(encoder.finish())
    }

    /// The grid a payload describes.
    ///
    /// Nothing is read or written and no reply is produced: a caller replays
    /// any later journal bytes observationally.
    ///
    /// # Errors
    ///
    /// [`InvalidEngineCheckpointError`] when the payload is too large, is not an
    /// engine checkpoint, comes from a build that wrote a different shape, or
    /// describes a grid that does not hold together.
    pub fn restore_checkpoint(payload: &[u8]) -> Result<Self, InvalidEngineCheckpointError> {
        if payload.len() > MAX_CHECKPOINT_PAYLOAD_BYTES {
            return Err(InvalidEngineCheckpointError::TooLarge);
        }
        let mut decoder = CheckpointDecoder::new(payload);
        if decoder.fixed(CHECKPOINT_MAGIC.len())? != CHECKPOINT_MAGIC {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        let revision = decoder.int_u16()?;
        if !super::supports_checkpoint_revision(revision) {
            return Err(InvalidEngineCheckpointError::UnsupportedRevision(revision));
        }
        let grid = decode_grid_state(&mut decoder, revision)?;
        if !decoder.finished() {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        grid.validate_checkpoint_state()?;
        Ok(grid)
    }

    /// The saved last-column cells, while they belong to the character last
    /// written.
    pub(crate) fn current_last_column_write(&self) -> Option<LastColumnWrite> {
        let write = self.last_column_write?;
        (self.last_printable_idx? == write.idx).then_some(write)
    }

    /// The saved cells must belong to a one-cell character in the last column
    /// and put back a valid row.
    fn validate_last_column_write(&self, write: LastColumnWrite) -> Result<(), InvalidEngineCheckpointError> {
        let cols = usize::from(self.cols);
        if write.idx % cols != cols - 1 || self.cells[write.idx].width != 1 {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        let row_start = write.idx - (cols - 1);
        let mut row = self.cells[row_start..row_start + cols].to_vec();
        if cols > 1 {
            row[cols - 2] = write.replaced[0];
        }
        row[cols - 1] = write.replaced[1];
        let hyperlinks = self.hyperlink_pool.len();
        let suffixes = self.combining_suffix_pool.len();
        validate_cells(&row, self.cols, 1, hyperlinks, suffixes)?;
        if cols == 1 {
            validate_cells(&write.replaced[..1], 1, 1, hyperlinks, suffixes)?;
        }
        Ok(())
    }

    /// Whether every bounded piece of state agrees with every other one.
    fn validate_checkpoint_state(&self) -> Result<(), InvalidEngineCheckpointError> {
        let cell_count = usize::from(self.rows) * usize::from(self.cols);
        if self.rows == 0
            || self.cols == 0
            || self.cells.len() != cell_count
            || self.row_origin >= self.rows
            || self.cursor_row == 0
            || self.cursor_row > self.rows
            || self.cursor_col == 0
            || self.cursor_col > self.cols
            || self.scroll_top == 0
            || self.scroll_top > self.scroll_bottom
            || self.scroll_bottom > self.rows
            || self.tab_stops.len() != usize::from(self.cols)
            || usize::from(self.csi_param_count) > MAX_CSI_PARAMS
            || usize::from(self.csi_intermediate_count) > MAX_CSI_INTERMEDIATES
            || self.osc_buffer.len() > MAX_STRING_BYTES
            || self.dcs_buffer.len() > MAX_STRING_BYTES
            || self.sync_buffer.len() > MAX_SYNC_BYTES
            || self.utf8_len > self.utf8_expected
            || usize::from(self.utf8_expected) > self.utf8_buffer.len()
            || self.hyperlink_pool.len() > MAX_POOL_ENTRIES
            || self.combining_suffix_pool.len() > MAX_POOL_ENTRIES
            || self.active_hyperlink_params.len() > MAX_STRING_BYTES
        {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        if (self.state == State::Csi && usize::from(self.csi_param_count) >= MAX_CSI_PARAMS)
            || (self.state != State::Osc && self.osc_saw_esc)
            || (self.state != State::Dcs && self.dcs_saw_esc)
            || self.mouse_modes & !MOUSE_MODE_BITS != 0
        {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        validate_utf8_continuation(self)?;
        validate_hyperlink_pool(&self.hyperlink_pool)?;
        validate_pool(&self.combining_suffix_pool, MAX_COMBINING_POOL_BYTES)?;
        let hyperlink_count = self.hyperlink_pool.len();
        let combining_count = self.combining_suffix_pool.len();
        validate_cells(&self.cells, self.cols, self.rows, hyperlink_count, combining_count)?;
        validate_style(self.current_style, hyperlink_count)?;
        validate_printable_index(self.last_printable_idx, &self.cells)?;
        if let Some(write) = self.current_last_column_write() {
            self.validate_last_column_write(write)?;
        }
        if let Some(saved) = self.saved_cursor {
            validate_saved_cursor(saved, self.rows, self.cols, hyperlink_count)?;
        }
        let Some(saved) = self.saved_normal_screen.as_ref() else {
            return Ok(());
        };
        if saved.rows != self.rows
            || saved.cols != self.cols
            || saved.cells.len() != self.cells.len()
            || saved.row_origin >= saved.rows
            || saved.cursor_row == 0
            || saved.cursor_row > saved.rows
            || saved.cursor_col == 0
            || saved.cursor_col > saved.cols
            || saved.scroll_top == 0
            || saved.scroll_top > saved.scroll_bottom
            || saved.scroll_bottom > saved.rows
            || saved.active_hyperlink_params.len() > MAX_STRING_BYTES
        {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        validate_cells(&saved.cells, saved.cols, saved.rows, hyperlink_count, combining_count)?;
        validate_style(saved.current_style, hyperlink_count)?;
        validate_printable_index(saved.last_printable_idx, &saved.cells)?;
        if let Some(cursor) = saved.saved_cursor {
            validate_saved_cursor(cursor, saved.rows, saved.cols, hyperlink_count)?;
        }
        Ok(())
    }
}

/// Appends the pieces of a checkpoint payload, refusing to grow past what one
/// may be.
#[derive(Debug, Default)]
struct CheckpointEncoder {
    output: Vec<u8>,
}

impl CheckpointEncoder {
    /// Makes room, or reports that there is none left to make.
    fn reserve(&mut self, additional: usize) -> Result<(), InvalidEngineCheckpointError> {
        if additional > MAX_CHECKPOINT_PAYLOAD_BYTES.saturating_sub(self.output.len()) {
            return Err(InvalidEngineCheckpointError::TooLarge);
        }
        self.output.reserve(additional);
        Ok(())
    }

    /// Appends bytes as they are.
    fn bytes(&mut self, value: &[u8]) -> Result<(), InvalidEngineCheckpointError> {
        self.reserve(value.len())?;
        self.output.extend_from_slice(value);
        Ok(())
    }

    /// Appends bytes behind their own length.
    fn sized_bytes(&mut self, value: &[u8]) -> Result<(), InvalidEngineCheckpointError> {
        let length = u32::try_from(value.len()).map_err(|_| InvalidEngineCheckpointError::TooLarge)?;
        self.int_u32(length)?;
        self.bytes(value)
    }

    /// Appends one byte.
    fn int_u8(&mut self, value: u8) -> Result<(), InvalidEngineCheckpointError> {
        self.bytes(&[value])
    }

    /// Appends a sixteen-bit value, least significant byte first.
    fn int_u16(&mut self, value: u16) -> Result<(), InvalidEngineCheckpointError> {
        self.bytes(&value.to_le_bytes())
    }

    /// Appends a thirty-two-bit value, least significant byte first.
    fn int_u32(&mut self, value: u32) -> Result<(), InvalidEngineCheckpointError> {
        self.bytes(&value.to_le_bytes())
    }

    /// Appends a sixty-four-bit value, least significant byte first.
    fn int_u64(&mut self, value: u64) -> Result<(), InvalidEngineCheckpointError> {
        self.bytes(&value.to_le_bytes())
    }

    /// Appends a boolean as the one byte that spells it.
    fn boolean(&mut self, value: bool) -> Result<(), InvalidEngineCheckpointError> {
        self.int_u8(u8::from(value))
    }

    /// The finished payload.
    fn finish(self) -> Vec<u8> {
        self.output
    }
}

/// Reads the pieces of a checkpoint payload in the order they were written.
#[derive(Debug)]
struct CheckpointDecoder<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> CheckpointDecoder<'a> {
    /// A decoder positioned at the start of a payload.
    const fn new(input: &'a [u8]) -> Self {
        Self { input, offset: 0 }
    }

    /// The next `length` bytes.
    fn fixed(&mut self, length: usize) -> Result<&'a [u8], InvalidEngineCheckpointError> {
        if length > self.input.len().saturating_sub(self.offset) {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        let start = self.offset;
        self.offset += length;
        Ok(&self.input[start..self.offset])
    }

    /// The next run of bytes written behind its own length, which may be no
    /// longer than `maximum`.
    fn sized_bytes(&mut self, maximum: usize) -> Result<&'a [u8], InvalidEngineCheckpointError> {
        let length = self.int_u32()? as usize;
        if length > maximum {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        self.fixed(length)
    }

    /// The next byte.
    fn int_u8(&mut self) -> Result<u8, InvalidEngineCheckpointError> {
        Ok(self.fixed(1)?[0])
    }

    /// The next sixteen-bit value.
    fn int_u16(&mut self) -> Result<u16, InvalidEngineCheckpointError> {
        let bytes = self.fixed(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// The next thirty-two-bit value.
    fn int_u32(&mut self) -> Result<u32, InvalidEngineCheckpointError> {
        let bytes = self.fixed(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The next sixty-four-bit value.
    fn int_u64(&mut self) -> Result<u64, InvalidEngineCheckpointError> {
        let bytes = self.fixed(8)?;
        let mut value = [0_u8; 8];
        value.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(value))
    }

    /// The next boolean, which is one byte and only ever zero or one.
    fn boolean(&mut self) -> Result<bool, InvalidEngineCheckpointError> {
        match self.int_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(InvalidEngineCheckpointError::Malformed),
        }
    }

    /// Whether every byte of the payload has been read.
    const fn finished(&self) -> bool {
        self.offset == self.input.len()
    }
}

/// Writes every field of a grid, in the order the decoder reads them.
fn encode_grid_state(encoder: &mut CheckpointEncoder, grid: &Grid) -> Result<(), InvalidEngineCheckpointError> {
    encoder.int_u16(grid.rows)?;
    encoder.int_u16(grid.cols)?;
    encode_cells(encoder, &grid.cells)?;
    encoder.int_u16(grid.row_origin)?;
    encoder.int_u16(grid.cursor_row)?;
    encoder.int_u16(grid.cursor_col)?;
    encoder.boolean(grid.autowrap)?;
    encoder.boolean(grid.pending_wrap)?;
    encoder.boolean(grid.cursor_visible)?;
    encoder.int_u8(cursor_shape_code(grid.cursor_shape))?;
    encoder.boolean(grid.cursor_blinking)?;
    encoder.int_u16(grid.scroll_top)?;
    encoder.int_u16(grid.scroll_bottom)?;
    encoder.boolean(grid.origin_mode)?;
    encoder.boolean(grid.insert_mode)?;
    encoder.boolean(grid.bracketed_paste)?;
    encoder.int_u16(grid.mouse_modes)?;
    encoder.boolean(grid.focus_tracking)?;
    encoder.boolean(grid.application_cursor_keys)?;
    encoder.boolean(grid.application_keypad)?;
    encoder.boolean(grid.keyboard_protocol)?;
    for stop in &grid.tab_stops {
        encoder.boolean(*stop)?;
    }
    encoder.boolean(grid.sync_active)?;
    encoder.boolean(grid.defer_sync_updates)?;
    encoder.sized_bytes(&grid.sync_buffer)?;
    encode_style(encoder, grid.current_style)?;
    encoder.int_u8(state_code(grid.state))?;
    for parameter in grid.csi_params {
        encoder.int_u16(parameter)?;
    }
    encoder.int_u8(grid.csi_param_count)?;
    encoder.boolean(grid.csi_has_digit)?;
    encoder.int_u8(grid.csi_private)?;
    encoder.bytes(&grid.csi_intermediates)?;
    encoder.int_u8(grid.csi_intermediate_count)?;
    encoder.boolean(grid.osc_saw_esc)?;
    encoder.sized_bytes(&grid.osc_buffer)?;
    encoder.boolean(grid.dcs_saw_esc)?;
    encoder.sized_bytes(&grid.dcs_buffer)?;
    let mut pending_utf8 = [0_u8; 4];
    let pending_len = usize::from(grid.utf8_len).min(pending_utf8.len());
    pending_utf8[..pending_len].copy_from_slice(&grid.utf8_buffer[..pending_len]);
    encoder.bytes(&pending_utf8)?;
    encoder.int_u8(grid.utf8_len)?;
    encoder.int_u8(grid.utf8_expected)?;
    encode_hyperlink_pool(encoder, &grid.hyperlink_pool)?;
    encode_pool(encoder, &grid.combining_suffix_pool)?;
    encoder.sized_bytes(&grid.active_hyperlink_params)?;
    encoder.boolean(grid.saved_normal_screen.is_some())?;
    if let Some(saved) = grid.saved_normal_screen.as_ref() {
        encode_saved_screen(encoder, saved)?;
    }
    encode_optional_saved_cursor(encoder, grid.saved_cursor)?;
    encode_optional_index(encoder, grid.last_printable_idx)?;
    let last_column_write = grid.current_last_column_write();
    encoder.boolean(last_column_write.is_some())?;
    if let Some(write) = last_column_write {
        encode_cells(encoder, &write.replaced)?;
    }
    Ok(())
}

/// Writes a run of cells behind its own count.
fn encode_cells(encoder: &mut CheckpointEncoder, cells: &[Cell]) -> Result<(), InvalidEngineCheckpointError> {
    let count = u32::try_from(cells.len()).map_err(|_| InvalidEngineCheckpointError::TooLarge)?;
    encoder.int_u32(count)?;
    for cell in cells {
        encoder.int_u32(cell.codepoint as u32)?;
        encoder.int_u8(cell.width)?;
        encoder.int_u32(cell.combining_suffix_id)?;
        encode_style(encoder, cell.style)?;
    }
    Ok(())
}

/// Writes one style: both colours, the flag byte, and the hyperlink id.
fn encode_style(encoder: &mut CheckpointEncoder, style: Style) -> Result<(), InvalidEngineCheckpointError> {
    encode_color(encoder, style.fg)?;
    encode_color(encoder, style.bg)?;
    encoder.int_u8(style.flags.to_byte())?;
    encoder.int_u32(style.hyperlink_id)
}

/// Writes one colour, tagged by which kind of colour it is.
fn encode_color(encoder: &mut CheckpointEncoder, color: Color) -> Result<(), InvalidEngineCheckpointError> {
    match color {
        Color::Default => encoder.int_u8(0),
        Color::Indexed(index) => {
            encoder.int_u8(1)?;
            encoder.int_u8(index)
        }
        Color::Rgb { r, g, b } => {
            encoder.int_u8(2)?;
            encoder.int_u8(r)?;
            encoder.int_u8(g)?;
            encoder.int_u8(b)
        }
    }
}

/// Writes an interning pool behind its own count.
fn encode_pool<Entry: AsRef<[u8]>>(
    encoder: &mut CheckpointEncoder,
    pool: &[Entry],
) -> Result<(), InvalidEngineCheckpointError> {
    let count = u32::try_from(pool.len()).map_err(|_| InvalidEngineCheckpointError::TooLarge)?;
    encoder.int_u32(count)?;
    for value in pool {
        encoder.sized_bytes(value.as_ref())?;
    }
    Ok(())
}

/// Writes every link as its URI followed by its OSC 8 parameters.
fn encode_hyperlink_pool(
    encoder: &mut CheckpointEncoder,
    pool: &[HyperlinkResource],
) -> Result<(), InvalidEngineCheckpointError> {
    let count = u32::try_from(pool.len()).map_err(|_| InvalidEngineCheckpointError::TooLarge)?;
    encoder.int_u32(count)?;
    for link in pool {
        encoder.sized_bytes(link.uri())?;
        encoder.sized_bytes(link.params())?;
    }
    Ok(())
}

/// Writes the screen a 1049 switch put aside.
fn encode_saved_screen(
    encoder: &mut CheckpointEncoder,
    saved: &SavedScreen,
) -> Result<(), InvalidEngineCheckpointError> {
    encoder.int_u16(saved.rows)?;
    encoder.int_u16(saved.cols)?;
    encode_cells(encoder, &saved.cells)?;
    encoder.int_u16(saved.row_origin)?;
    encoder.int_u16(saved.cursor_row)?;
    encoder.int_u16(saved.cursor_col)?;
    encoder.boolean(saved.autowrap)?;
    encoder.boolean(saved.pending_wrap)?;
    encoder.boolean(saved.cursor_visible)?;
    encoder.int_u8(cursor_shape_code(saved.cursor_shape))?;
    encoder.boolean(saved.cursor_blinking)?;
    encode_style(encoder, saved.current_style)?;
    encoder.sized_bytes(&saved.active_hyperlink_params)?;
    encode_optional_index(encoder, saved.last_printable_idx)?;
    encoder.int_u16(saved.scroll_top)?;
    encoder.int_u16(saved.scroll_bottom)?;
    encoder.boolean(saved.origin_mode)?;
    encoder.boolean(saved.insert_mode)?;
    encode_optional_saved_cursor(encoder, saved.saved_cursor)
}

/// Writes a remembered cursor, behind whether there is one.
fn encode_optional_saved_cursor(
    encoder: &mut CheckpointEncoder,
    cursor: Option<SavedCursor>,
) -> Result<(), InvalidEngineCheckpointError> {
    encoder.boolean(cursor.is_some())?;
    let Some(saved) = cursor else {
        return Ok(());
    };
    encoder.int_u16(saved.row)?;
    encoder.int_u16(saved.col)?;
    encoder.boolean(saved.pending_wrap)?;
    encode_style(encoder, saved.style)?;
    encoder.boolean(saved.origin_mode)
}

/// Writes an offset, behind whether there is one.
fn encode_optional_index(
    encoder: &mut CheckpointEncoder,
    index: Option<usize>,
) -> Result<(), InvalidEngineCheckpointError> {
    encoder.boolean(index.is_some())?;
    let Some(value) = index else {
        return Ok(());
    };
    let encoded = u64::try_from(value).map_err(|_| InvalidEngineCheckpointError::TooLarge)?;
    encoder.int_u64(encoded)
}

/// Reads every field of a grid, in the order the encoder wrote them.
fn decode_grid_state(decoder: &mut CheckpointDecoder<'_>, revision: u16) -> Result<Grid, InvalidEngineCheckpointError> {
    let rows = decoder.int_u16()?;
    let cols = decoder.int_u16()?;
    let mut grid = Grid::new(cols, rows).map_err(|_| InvalidEngineCheckpointError::Malformed)?;
    decode_cells(decoder, &mut grid.cells)?;
    grid.row_origin = decoder.int_u16()?;
    grid.cursor_row = decoder.int_u16()?;
    grid.cursor_col = decoder.int_u16()?;
    grid.autowrap = decoder.boolean()?;
    grid.pending_wrap = decoder.boolean()?;
    grid.cursor_visible = decoder.boolean()?;
    grid.cursor_shape = decode_cursor_shape(decoder)?;
    grid.cursor_blinking = decoder.boolean()?;
    grid.scroll_top = decoder.int_u16()?;
    grid.scroll_bottom = decoder.int_u16()?;
    grid.origin_mode = decoder.boolean()?;
    grid.insert_mode = decoder.boolean()?;
    grid.bracketed_paste = decoder.boolean()?;
    grid.mouse_modes = decoder.int_u16()?;
    grid.focus_tracking = decoder.boolean()?;
    grid.application_cursor_keys = decoder.boolean()?;
    grid.application_keypad = decoder.boolean()?;
    grid.keyboard_protocol = decoder.boolean()?;
    for index in 0..grid.tab_stops.len() {
        grid.tab_stops[index] = decoder.boolean()?;
    }
    grid.sync_active = decoder.boolean()?;
    grid.defer_sync_updates = decoder.boolean()?;
    grid.sync_buffer = decoder.sized_bytes(MAX_SYNC_BYTES)?.to_vec();
    grid.current_style = decode_style(decoder)?;
    grid.state = decode_state(decoder)?;
    for param in &mut grid.csi_params {
        *param = decoder.int_u16()?;
    }
    grid.csi_param_count = decoder.int_u8()?;
    grid.csi_has_digit = decoder.boolean()?;
    grid.csi_private = decoder.int_u8()?;
    grid.csi_intermediates
        .copy_from_slice(decoder.fixed(MAX_CSI_INTERMEDIATES)?);
    grid.csi_intermediate_count = decoder.int_u8()?;
    grid.osc_saw_esc = decoder.boolean()?;
    grid.osc_buffer = decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec();
    grid.dcs_saw_esc = decoder.boolean()?;
    grid.dcs_buffer = decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec();
    let utf8_buffer_len = grid.utf8_buffer.len();
    grid.utf8_buffer.copy_from_slice(decoder.fixed(utf8_buffer_len)?);
    grid.utf8_len = decoder.int_u8()?;
    grid.utf8_expected = decoder.int_u8()?;
    let (hyperlink_pool, hyperlink_bytes) = decode_hyperlink_pool(decoder, revision, MAX_HYPERLINK_POOL_BYTES)?;
    grid.hyperlink_pool = hyperlink_pool;
    grid.hyperlink_pool_bytes = hyperlink_bytes;
    let (combining_pool, combining_bytes) = decode_pool(decoder, MAX_COMBINING_POOL_BYTES)?;
    // A combining suffix is the tail of a decoded display unit, so a payload
    // whose pool is not text never came from a grid.
    grid.combining_suffix_pool = combining_pool
        .into_iter()
        .map(|entry| String::from_utf8(entry).map_err(|_| InvalidEngineCheckpointError::Malformed))
        .collect::<Result<Vec<_>, _>>()?;
    grid.combining_pool_bytes = combining_bytes;
    grid.active_hyperlink_params = decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec();
    if decoder.boolean()? {
        grid.saved_normal_screen = Some(decode_saved_screen(decoder, grid.cells.len())?);
    }
    grid.saved_cursor = decode_optional_saved_cursor(decoder)?;
    grid.last_printable_idx = decode_optional_index(decoder)?;
    if revision >= CHECKPOINT_LAST_COLUMN_REVISION && decoder.boolean()? {
        let mut replaced = [Cell::default(); 2];
        decode_cells(decoder, &mut replaced)?;
        grid.last_column_write = Some(LastColumnWrite {
            idx: grid.last_printable_idx.ok_or(InvalidEngineCheckpointError::Malformed)?,
            replaced,
        });
    }
    Ok(grid)
}

/// Reads exactly as many cells as the destination holds.
fn decode_cells(decoder: &mut CheckpointDecoder<'_>, cells: &mut [Cell]) -> Result<(), InvalidEngineCheckpointError> {
    let count = decoder.int_u32()? as usize;
    if count != cells.len() {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    for cell in cells.iter_mut() {
        let codepoint = char::from_u32(decoder.int_u32()?).ok_or(InvalidEngineCheckpointError::Malformed)?;
        *cell = Cell {
            codepoint,
            width: decoder.int_u8()?,
            combining_suffix_id: decoder.int_u32()?,
            style: decode_style(decoder)?,
        };
    }
    Ok(())
}

/// Reads one style, refusing a flag byte that claims a bit the wire form does
/// not have.
fn decode_style(decoder: &mut CheckpointDecoder<'_>) -> Result<Style, InvalidEngineCheckpointError> {
    let fg = decode_color(decoder)?;
    let bg = decode_color(decoder)?;
    let flags = decoder.int_u8()?;
    if flags & STYLE_FLAG_PADDING != 0 {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    Ok(Style {
        fg,
        bg,
        flags: StyleFlags::from_byte(flags),
        hyperlink_id: decoder.int_u32()?,
    })
}

/// Reads one colour by its kind tag.
fn decode_color(decoder: &mut CheckpointDecoder<'_>) -> Result<Color, InvalidEngineCheckpointError> {
    match decoder.int_u8()? {
        0 => Ok(Color::Default),
        1 => Ok(Color::Indexed(decoder.int_u8()?)),
        2 => Ok(Color::Rgb {
            r: decoder.int_u8()?,
            g: decoder.int_u8()?,
            b: decoder.int_u8()?,
        }),
        _ => Err(InvalidEngineCheckpointError::Malformed),
    }
}

/// Reads which shape the cursor is drawn as.
fn decode_cursor_shape(decoder: &mut CheckpointDecoder<'_>) -> Result<CursorShape, InvalidEngineCheckpointError> {
    match decoder.int_u8()? {
        0 => Ok(CursorShape::Block),
        1 => Ok(CursorShape::Underline),
        2 => Ok(CursorShape::Bar),
        _ => Err(InvalidEngineCheckpointError::Malformed),
    }
}

/// Reads where in a control sequence the byte stream was.
fn decode_state(decoder: &mut CheckpointDecoder<'_>) -> Result<State, InvalidEngineCheckpointError> {
    match decoder.int_u8()? {
        0 => Ok(State::Normal),
        1 => Ok(State::Escape),
        2 => Ok(State::Csi),
        3 => Ok(State::Osc),
        4 => Ok(State::Dcs),
        _ => Err(InvalidEngineCheckpointError::Malformed),
    }
}

/// Reads an interning pool and how many bytes it holds together.
fn decode_pool(
    decoder: &mut CheckpointDecoder<'_>,
    maximum_bytes: usize,
) -> Result<(Vec<Vec<u8>>, usize), InvalidEngineCheckpointError> {
    let count = decoder.int_u32()? as usize;
    if count > MAX_POOL_ENTRIES {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    let mut pool = Vec::with_capacity(count);
    let mut total = 0;
    for _ in 0..count {
        let value = decoder.sized_bytes(MAX_STRING_BYTES)?;
        if value.is_empty() || value.len() > maximum_bytes.saturating_sub(total) {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        total += value.len();
        pool.push(value.to_vec());
    }
    Ok((pool, total))
}

/// Reads the links a checkpoint holds. A legacy revision wrote only the URI,
/// so its links come back without parameters.
fn decode_hyperlink_pool(
    decoder: &mut CheckpointDecoder<'_>,
    revision: u16,
    maximum_bytes: usize,
) -> Result<(Vec<HyperlinkResource>, usize), InvalidEngineCheckpointError> {
    let count = decoder.int_u32()? as usize;
    if count > MAX_POOL_ENTRIES {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    let mut pool = Vec::with_capacity(count);
    let mut total = 0;
    for _ in 0..count {
        let uri = decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec();
        let params = if revision == CHECKPOINT_LEGACY_REVISION {
            Vec::new()
        } else {
            decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec()
        };
        let link = HyperlinkResource::new(uri, params);
        if link.uri().is_empty() || link.byte_len() > maximum_bytes.saturating_sub(total) {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        total += link.byte_len();
        pool.push(link);
    }
    Ok((pool, total))
}

/// Reads the screen a 1049 switch put aside, which covers the same cells the
/// live screen does.
fn decode_saved_screen(
    decoder: &mut CheckpointDecoder<'_>,
    expected_cell_count: usize,
) -> Result<SavedScreen, InvalidEngineCheckpointError> {
    let rows = decoder.int_u16()?;
    let cols = decoder.int_u16()?;
    let count = usize::from(rows)
        .checked_mul(usize::from(cols))
        .ok_or(InvalidEngineCheckpointError::Malformed)?;
    if count != expected_cell_count {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    let mut cells = vec![Cell::default(); count];
    decode_cells(decoder, &mut cells)?;
    Ok(SavedScreen {
        rows,
        cols,
        cells,
        row_origin: decoder.int_u16()?,
        cursor_row: decoder.int_u16()?,
        cursor_col: decoder.int_u16()?,
        autowrap: decoder.boolean()?,
        pending_wrap: decoder.boolean()?,
        cursor_visible: decoder.boolean()?,
        cursor_shape: decode_cursor_shape(decoder)?,
        cursor_blinking: decoder.boolean()?,
        current_style: decode_style(decoder)?,
        active_hyperlink_params: decoder.sized_bytes(MAX_STRING_BYTES)?.to_vec(),
        last_printable_idx: decode_optional_index(decoder)?,
        scroll_top: decoder.int_u16()?,
        scroll_bottom: decoder.int_u16()?,
        origin_mode: decoder.boolean()?,
        insert_mode: decoder.boolean()?,
        saved_cursor: decode_optional_saved_cursor(decoder)?,
    })
}

/// Reads a remembered cursor, if the payload says there is one.
fn decode_optional_saved_cursor(
    decoder: &mut CheckpointDecoder<'_>,
) -> Result<Option<SavedCursor>, InvalidEngineCheckpointError> {
    if !decoder.boolean()? {
        return Ok(None);
    }
    Ok(Some(SavedCursor {
        row: decoder.int_u16()?,
        col: decoder.int_u16()?,
        pending_wrap: decoder.boolean()?,
        style: decode_style(decoder)?,
        origin_mode: decoder.boolean()?,
    }))
}

/// Reads an offset, if the payload says there is one.
fn decode_optional_index(decoder: &mut CheckpointDecoder<'_>) -> Result<Option<usize>, InvalidEngineCheckpointError> {
    if !decoder.boolean()? {
        return Ok(None);
    }
    let value = usize::try_from(decoder.int_u64()?).map_err(|_| InvalidEngineCheckpointError::Malformed)?;
    Ok(Some(value))
}

/// Whether every entry of a pool is a non-empty string, and whether they fit
/// the budget together.
fn validate_pool<Entry: AsRef<[u8]>>(pool: &[Entry], maximum_bytes: usize) -> Result<(), InvalidEngineCheckpointError> {
    let mut total = 0;
    for value in pool {
        let length = value.as_ref().len();
        if length == 0 || length > MAX_STRING_BYTES || length > maximum_bytes.saturating_sub(total) {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        total += length;
    }
    Ok(())
}

/// Whether every link has a target and the pool stays within its bounds.
fn validate_hyperlink_pool(pool: &[HyperlinkResource]) -> Result<(), InvalidEngineCheckpointError> {
    let mut total = 0;
    for link in pool {
        if link.uri().is_empty()
            || link.uri().len() > MAX_STRING_BYTES
            || link.params().len() > MAX_STRING_BYTES
            || link.byte_len() > MAX_HYPERLINK_POOL_BYTES.saturating_sub(total)
        {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
        total += link.byte_len();
    }
    Ok(())
}

/// Whether a half-read UTF-8 sequence is one a feed could have left behind.
fn validate_utf8_continuation(grid: &Grid) -> Result<(), InvalidEngineCheckpointError> {
    if grid.utf8_len == 0 {
        return if grid.utf8_expected == 0 {
            Ok(())
        } else {
            Err(InvalidEngineCheckpointError::Malformed)
        };
    }
    if grid.state != State::Normal || grid.utf8_expected < 2 {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    if super::parser::utf8_sequence_length(grid.utf8_buffer[0]) != grid.utf8_expected {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    for byte in &grid.utf8_buffer[1..usize::from(grid.utf8_len)] {
        if byte & 0xc0 != 0x80 {
            return Err(InvalidEngineCheckpointError::Malformed);
        }
    }
    Ok(())
}

/// Whether every cell names a style and suffix the grid holds, and whether
/// every wide glyph is followed by exactly the continuation it needs.
fn validate_cells(
    cells: &[Cell],
    cols: u16,
    rows: u16,
    hyperlink_count: usize,
    combining_count: usize,
) -> Result<(), InvalidEngineCheckpointError> {
    if cells.len() != usize::from(cols) * usize::from(rows) {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    for row in 0..usize::from(rows) {
        let base = row * usize::from(cols);
        for col in 0..usize::from(cols) {
            let cell = cells[base + col];
            validate_style(cell.style, hyperlink_count)?;
            if cell.combining_suffix_id as usize > combining_count {
                return Err(InvalidEngineCheckpointError::Malformed);
            }
            match cell.width {
                0 => {
                    if col == 0 || cell.codepoint != '\0' || cell.combining_suffix_id != 0 {
                        return Err(InvalidEngineCheckpointError::Malformed);
                    }
                    let lead = cells[base + col - 1];
                    if lead.width != 2 || lead.style != cell.style {
                        return Err(InvalidEngineCheckpointError::Malformed);
                    }
                }
                1 => {
                    if cell.codepoint == '\0' {
                        return Err(InvalidEngineCheckpointError::Malformed);
                    }
                }
                2 => {
                    if cell.codepoint == '\0' || col + 1 >= usize::from(cols) {
                        return Err(InvalidEngineCheckpointError::Malformed);
                    }
                    let continuation = cells[base + col + 1];
                    if continuation.width != 0
                        || continuation.codepoint != '\0'
                        || continuation.combining_suffix_id != 0
                        || continuation.style != cell.style
                    {
                        return Err(InvalidEngineCheckpointError::Malformed);
                    }
                }
                _ => return Err(InvalidEngineCheckpointError::Malformed),
            }
        }
    }
    Ok(())
}

/// Whether a style names a hyperlink the grid holds.
const fn validate_style(style: Style, hyperlink_count: usize) -> Result<(), InvalidEngineCheckpointError> {
    if style.hyperlink_id as usize > hyperlink_count {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    Ok(())
}

/// Whether a remembered cursor is on a screen of this size.
const fn validate_saved_cursor(
    cursor: SavedCursor,
    rows: u16,
    cols: u16,
    hyperlink_count: usize,
) -> Result<(), InvalidEngineCheckpointError> {
    if cursor.row == 0 || cursor.row > rows || cursor.col == 0 || cursor.col > cols {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    validate_style(cursor.style, hyperlink_count)
}

/// Whether the last printable offset points at a cell that could have been
/// written.
fn validate_printable_index(index: Option<usize>, cells: &[Cell]) -> Result<(), InvalidEngineCheckpointError> {
    let Some(offset) = index else {
        return Ok(());
    };
    if offset >= cells.len() || cells[offset].width == 0 {
        return Err(InvalidEngineCheckpointError::Malformed);
    }
    Ok(())
}

/// The byte that spells a cursor shape on the wire.
const fn cursor_shape_code(shape: CursorShape) -> u8 {
    match shape {
        CursorShape::Block => 0,
        CursorShape::Underline => 1,
        CursorShape::Bar => 2,
    }
}

/// The byte that spells a parser state on the wire.
const fn state_code(state: State) -> u8 {
    match state {
        State::Normal => 0,
        State::Escape => 1,
        State::Csi => 2,
        State::Osc => 3,
        State::Dcs => 4,
    }
}

#[cfg(test)]
mod tests;
