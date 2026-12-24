//! Turning terminal text into text an editor can render.
//!
//! An ACP client is shown Markdown, not a terminal. Everything the runtime says on its
//! way to a person is written for a terminal first, so it arrives here with
//! colour and hyperlink escapes still in it. Colour has no Markdown spelling
//! and is dropped; a hyperlink does, so an OSC-8 link keeps its target by
//! becoming `[text](uri)` rather than losing it along with the escape.

use std::borrow::Cow;

use trogonai_harness_text::width::ansi_sequence_end;

mod constants;
use constants::OSC8_PREFIX;

/// A parsed OSC-8 hyperlink sequence.
///
/// An empty [`Self::uri`] is not a link to nowhere: it is how the terminal
/// spells the end of a hyperlink span that an earlier sequence opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Osc8Link<'text> {
    /// Where the link points, empty when this sequence closes a span.
    pub uri: &'text str,
    /// The byte just past the whole sequence, including its terminator.
    pub end: usize,
}

/// Reads the OSC-8 hyperlink sequence (`ESC ]8;params;uri ST`) at `index`.
///
/// `None` when nothing of that shape starts there, which includes a sequence
/// whose body carries no `;` to separate its parameters from its target.
#[must_use]
pub fn parse_osc8_link(text: &str, index: usize) -> Option<Osc8Link<'_>> {
    if !text.get(index..)?.starts_with(OSC8_PREFIX) {
        return None;
    }
    let bytes = text.as_bytes();
    let end = ansi_sequence_end(text, index);
    let mut body_end = end;
    if body_end > index && bytes[body_end - 1] == 0x07 {
        body_end -= 1;
    } else if body_end >= index + 2 && bytes[body_end - 2] == 0x1b && bytes[body_end - 1] == b'\\' {
        body_end -= 2;
    }
    let body_start = index + OSC8_PREFIX.len();
    if body_end < body_start {
        return None;
    }
    let body = text.get(body_start..body_end)?;
    let separator = body.find(';')?;
    Some(Osc8Link {
        uri: &body[separator + 1..],
        end,
    })
}

/// Closes a Markdown link that [`strip_ansi`] opened, with its target.
pub fn append_markdown_link_close(out: &mut String, uri: &str) {
    out.push_str("](");
    out.push_str(uri);
    out.push(')');
}

/// Removes ANSI escape sequences, keeping OSC-8 targets as Markdown links.
///
/// Borrows when there is no escape byte to remove, so text that was never
/// written for a terminal is passed along rather than copied.
///
/// A span still open when the text runs out is closed anyway. Agent output
/// arrives in chunks and a link can straddle a chunk boundary, so the
/// alternative is emitting an unbalanced `[` that the client renders as a
/// literal bracket and never repairs.
#[must_use]
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut open_link_uri: Option<&str> = None;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != 0x1b {
            let rest = &text[index..];
            let run = rest.find('\x1b').unwrap_or(rest.len());
            out.push_str(&rest[..run]);
            index += run;
            continue;
        }
        let Some(link) = parse_osc8_link(text, index) else {
            index = ansi_sequence_end(text, index);
            continue;
        };
        if link.uri.is_empty() {
            if let Some(uri) = open_link_uri.take() {
                append_markdown_link_close(&mut out, uri);
            }
        } else if open_link_uri.is_none() {
            out.push('[');
            open_link_uri = Some(link.uri);
        }
        index = link.end;
    }
    if let Some(uri) = open_link_uri {
        append_markdown_link_close(&mut out, uri);
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests;
