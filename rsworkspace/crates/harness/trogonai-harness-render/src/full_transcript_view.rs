//! The full-transcript screen as whole-screen terminal bytes.
//!
//! The inline frame pipeline publishes into scrollback and diffs against a
//! shadow of the normal buffer. The full transcript owns the alternate buffer
//! instead, where there is no scrollback to keep and nothing else to diff
//! against, so each of its frames is composed whole here.

use trogonai_harness_types::Layout;

use crate::facade::RESET_STYLE;

mod constants;
pub use constants::FULL_TRANSCRIPT_NAVIGATION_HINT;

/// Rows of transcript the screen shows above its navigation row.
///
/// One row is always left for transcript, so a one-row terminal still shows
/// something even though the hint then has nowhere to go.
#[must_use]
pub const fn body_rows(layout: Layout) -> u16 {
    let rows = layout.rows();
    if rows > 1 { rows - 1 } else { 1 }
}

/// Composes one frame of the full-transcript screen.
///
/// `body` is the visible window as the projection walker produced it: rows
/// that soft-wrap carry no line break, because the walker measured them at the
/// terminal's width and expects the terminal to wrap them the same way. So
/// autowrap is on while the body is written, and off again afterwards to match
/// the interactive mode the rest of the session runs in.
#[must_use]
pub fn compose_screen(body: &[u8], layout: Layout) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 128);
    out.extend_from_slice(b"\x1b[?2026h");
    out.extend_from_slice(RESET_STYLE.as_bytes());
    out.extend_from_slice(b"\x1b[H\x1b[2J\x1b[?7h");
    for &byte in body {
        // Raw mode leaves line feeds uncooked, so each one needs its carriage
        // return to start the next row at the left edge.
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    // A window can end inside a styled run or a hyperlink; neither may leak
    // into the navigation row.
    out.extend_from_slice(RESET_STYLE.as_bytes());
    out.extend_from_slice(b"\x1b]8;;\x1b\\\x1b[?7l");
    if layout.rows() > 1 {
        let mut hint = String::new();
        crate::row_text::append_clipped(&mut hint, FULL_TRANSCRIPT_NAVIGATION_HINT, layout.cols());
        out.extend_from_slice(format!("\x1b[{};1H\x1b[2K\x1b[2m", layout.rows()).as_bytes());
        out.extend_from_slice(hint.as_bytes());
        out.extend_from_slice(RESET_STYLE.as_bytes());
    }
    out.extend_from_slice(b"\x1b[?2026l");
    out
}

#[cfg(test)]
mod tests;
