//! Bounded, protocol-level queries against this process's terminal.
//!
//! Cursor position and terminal background are request/response exchanges:
//! The runtime writes an escape sequence to standard output and reads the terminal's
//! reply from standard input. Keeping those exchanges behind a host capability
//! prevents a core crate from reaching platform I/O directly.

use core::time::Duration;

/// Maximum time allowed for a cursor-position reply.
pub const CURSOR_QUERY_TIMEOUT: Duration = Duration::from_millis(100);

/// Maximum time allowed for an OSC 11 background-color reply.
pub const BACKGROUND_QUERY_TIMEOUT: Duration = Duration::from_millis(200);

/// The terminal cursor-position request.
pub const CURSOR_POSITION_QUERY: &[u8] = b"\x1b[6n";

/// The OSC 11 request for the terminal's background color.
pub const BACKGROUND_COLOR_QUERY: &[u8] = b"\x1b]11;?\x1b\\";

/// A one-based terminal cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalPosition {
    row: u16,
    col: u16,
}

impl TerminalPosition {
    /// Builds a position when both coordinates are one-based.
    #[must_use]
    pub const fn new(row: u16, col: u16) -> Option<Self> {
        if row == 0 || col == 0 {
            None
        } else {
            Some(Self { row, col })
        }
    }

    /// The one-based row.
    #[must_use]
    pub const fn row(self) -> u16 {
        self.row
    }

    /// The one-based column.
    #[must_use]
    pub const fn col(self) -> u16 {
        self.col
    }
}

/// An eight-bit terminal color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalRgb {
    /// Red channel.
    pub red: u8,
    /// Green channel.
    pub green: u8,
    /// Blue channel.
    pub blue: u8,
}

/// What an OSC 11 reply says about the terminal background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalBackground {
    /// Whether the background is light enough for dark foreground text.
    pub light: bool,
    /// The detected background color.
    pub rgb: TerminalRgb,
}

/// Why a bounded terminal query did not produce an answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalProbeError {
    /// This host has no shell terminal to interrogate.
    #[error("this host has no shell terminal to interrogate")]
    Unsupported,
    /// The terminal did not answer before the protocol deadline.
    #[error("the terminal query timed out")]
    TimedOut,
    /// Bytes arrived, but they were not a reply to the query.
    #[error("the terminal returned an invalid query response")]
    InvalidResponse,
    /// Writing, polling, or reading the terminal failed.
    #[error("the terminal query failed: {0}")]
    Failed(String),
}

/// Safe terminal request/response handshakes supplied by a host.
pub trait TerminalProbe {
    /// Whether standard input is attached to an interactive terminal.
    fn stdin_is_interactive(&self) -> bool;

    /// Queries the actual cursor position, bounded by
    /// [`CURSOR_QUERY_TIMEOUT`].
    fn query_cursor_position(&self) -> Result<TerminalPosition, TerminalProbeError>;

    /// Queries the actual background color, bounded by
    /// [`BACKGROUND_QUERY_TIMEOUT`].
    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError>;
}

/// Finds the first ANSI cursor-position report in a block of bytes.
#[must_use]
pub fn parse_cursor_position(bytes: &[u8]) -> Option<TerminalPosition> {
    (0..bytes.len()).find_map(|start| {
        let rest = bytes.get(start..)?.strip_prefix(b"\x1b[")?;
        let row_end = rest.iter().position(|byte| *byte == b';')?;
        let row = parse_decimal(&rest[..row_end])?;
        let columns = &rest[row_end + 1..];
        let col_end = columns.iter().position(|byte| *byte == b'R')?;
        let col = parse_decimal(&columns[..col_end])?;
        TerminalPosition::new(row, col)
    })
}

/// Parses one complete OSC 11 background reply.
#[must_use]
pub fn parse_terminal_background(bytes: &[u8]) -> Option<TerminalBackground> {
    let rest = bytes.strip_prefix(b"\x1b]11;rgb:")?;
    let body = rest.strip_suffix(b"\x1b\\").or_else(|| rest.strip_suffix(b"\x07"))?;
    let mut parts = body.split(|byte| *byte == b'/');
    let red = normalize_component(parts.next()?)?;
    let green = normalize_component(parts.next()?)?;
    let blue = normalize_component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    let luminance = (red * 299 + green * 587 + blue * 114) / 1000;
    Some(TerminalBackground {
        light: luminance > 32768,
        rgb: TerminalRgb {
            red: u8::try_from(red >> 8).ok()?,
            green: u8::try_from(green >> 8).ok()?,
            blue: u8::try_from(blue >> 8).ok()?,
        },
    })
}

fn parse_decimal(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    core::str::from_utf8(bytes).ok()?.parse().ok()
}

fn normalize_component(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    let digits = core::str::from_utf8(bytes).ok()?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    let maximum = (1u32 << (bytes.len() * 4)) - 1;
    Some(value * 0xffff / maximum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_parser_finds_a_report_surrounded_by_other_bytes() {
        assert_eq!(
            parse_cursor_position(b"noise\x1b[42;7Rtail"),
            TerminalPosition::new(42, 7)
        );
    }

    #[test]
    fn cursor_parser_rejects_zero_and_garbage_coordinates() {
        for reply in [
            b"garbage".as_slice(),
            b"\x1b[0;1R",
            b"\x1b[1;0R",
            b"\x1b[;1R",
            b"\x1b[1;R",
        ] {
            assert_eq!(parse_cursor_position(reply), None, "{reply:?}");
        }
    }

    #[test]
    fn background_parser_accepts_both_terminators_and_component_widths() {
        let white = parse_terminal_background(b"\x1b]11;rgb:f/f/f\x07").expect("white");
        assert!(white.light);
        assert_eq!(white.rgb.red, 0xff);

        let black = parse_terminal_background(b"\x1b]11;rgb:0000/0000/0000\x1b\\").expect("black");
        assert!(!black.light);
        assert_eq!(black.rgb.red, 0);
    }
}
