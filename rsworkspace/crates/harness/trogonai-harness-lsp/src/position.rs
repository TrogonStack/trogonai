//! Turning protocol positions into the columns a person counts.
//!
//! The protocol counts a line's characters in UTF-16 code units unless both
//! sides agreed on another encoding. A model reads columns as characters. The
//! two agree only on ASCII, and an error pointed one column off on every line
//! with an accented name is an error pointed at the wrong token.

use trogonai_harness_host::Position;

/// How the server counts characters within a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PositionEncoding {
    /// UTF-16 code units, the protocol's default.
    #[default]
    Utf16,
    /// UTF-8 bytes.
    Utf8,
    /// Unicode scalar values.
    Utf32,
}

impl PositionEncoding {
    /// The encoding a server named in its capabilities. Anything unknown is
    /// the default, because the default is what a server that names nothing
    /// is using.
    #[must_use]
    pub fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("utf-8") => Self::Utf8,
            Some("utf-32") => Self::Utf32,
            _ => Self::Utf16,
        }
    }
}

/// A protocol position: zero-based line, and an offset in the server's encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WirePosition {
    /// The line, where the first is 0.
    pub line: u32,
    /// The offset within the line, in the server's encoding.
    pub character: u32,
}

/// The one-based, character-counted position a wire position names in `text`.
///
/// An offset past the end of its line lands on the column after the last
/// character, which is where the protocol says such an offset points; a line
/// past the end of the text keeps its number and starts at column 1, so a
/// diagnostic about a file that changed again since is still placed on the line
/// the server meant.
#[must_use]
pub fn to_position(text: &str, wire: WirePosition, encoding: PositionEncoding) -> Position {
    let line_number = wire.line.saturating_add(1);
    let Some(line) = line_at(text, wire.line) else {
        return Position {
            line: line_number,
            column: 1,
        };
    };
    let mut consumed = 0u32;
    let mut column = 1u32;
    for character in line.chars() {
        if consumed >= wire.character {
            break;
        }
        let width = match encoding {
            PositionEncoding::Utf16 => character.len_utf16(),
            PositionEncoding::Utf8 => character.len_utf8(),
            PositionEncoding::Utf32 => 1,
        };
        consumed = consumed.saturating_add(u32::try_from(width).unwrap_or(u32::MAX));
        column = column.saturating_add(1);
    }
    Position {
        line: line_number,
        column,
    }
}

/// The wire offset of the one-based character `column` on `line_text`.
#[must_use]
pub fn to_wire_character(line_text: &str, column: u32, encoding: PositionEncoding) -> u32 {
    line_text
        .chars()
        .take(usize::try_from(column.saturating_sub(1)).unwrap_or(usize::MAX))
        .map(|character| match encoding {
            PositionEncoding::Utf16 => character.len_utf16(),
            PositionEncoding::Utf8 => character.len_utf8(),
            PositionEncoding::Utf32 => 1,
        })
        .map(|width| u32::try_from(width).unwrap_or(u32::MAX))
        .fold(0u32, u32::saturating_add)
}

/// The text of the zero-based `line`, without its line ending.
#[must_use]
pub fn line_at(text: &str, line: u32) -> Option<&str> {
    let line = usize::try_from(line).ok()?;
    text.split('\n')
        .nth(line)
        .map(|found| found.strip_suffix('\r').unwrap_or(found))
}

#[cfg(test)]
mod tests;
