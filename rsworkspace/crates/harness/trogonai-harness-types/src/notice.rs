//! Lines the runtime says on its own behalf.

use crate::constants::NOTICE_CONTEXT_MARKER;
use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// What a notice means, which is what decides how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeTone {
    /// Something happened that the person should know about.
    Information,
    /// Something the person asked for worked.
    Success,
    /// Something is off but the turn continues.
    Warning,
    /// Something failed.
    Error,
    /// Something stopped because it was asked to stop.
    Cancelled,
    /// Nothing in particular, so the line reads like an ordinary response.
    Neutral,
}

/// Status glyph leading every semantic notice, keyed by tone.
///
/// Tool activity owns "●"; notices deliberately use distinct git-style status
/// glyphs so the two channels never read as the same raw marker. The neutral
/// marker "*" avoids the middot, which the footer already uses as a separator.
#[must_use]
pub fn notice_glyph(tone: NoticeTone) -> &'static str {
    match tone {
        NoticeTone::Information => "i",
        NoticeTone::Success => "✓",
        NoticeTone::Warning => "!",
        NoticeTone::Error => "✗",
        NoticeTone::Cancelled => "⊘",
        NoticeTone::Neutral => "*",
    }
}

/// Where a notice is worth the space it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeVisibility {
    /// Shown however much of the transcript is on screen.
    #[default]
    CompactAndFull,
    /// Shown only when there is room for the whole transcript.
    FullOnly,
}

/// One thing the runtime has to say, before anyone has decided how it looks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticNotice {
    /// What the notice is about, such as the tool or subsystem it came from.
    pub topic: String,
    /// What it means.
    pub tone: NoticeTone,
    /// What it says.
    pub body: String,
    /// Where it is worth showing.
    pub visibility: NoticeVisibility,
}

impl SemanticNotice {
    /// Says something, everywhere the transcript is shown.
    #[must_use]
    pub fn new(topic: impl Into<String>, tone: NoticeTone, body: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            tone,
            body: body.into(),
            visibility: NoticeVisibility::default(),
        }
    }

    /// Says it only where there is room for the whole transcript.
    #[must_use]
    pub fn only_in_full(mut self) -> Self {
        self.visibility = NoticeVisibility::FullOnly;
        self
    }
}

/// Turns a context notice written as marked-up text into a notice body.
///
/// Sessions written before notices had a tone carry the marker inline on every
/// line. Stripping it per line rather than once at the front is what keeps a
/// multi-line notice from ending up half marked; a line that is nothing but the
/// marker becomes an empty line, because it was a spacer.
///
/// Borrows when there is no marker to remove, which is every notice written
/// since.
#[must_use]
pub fn context_notice_body(text: &str) -> Cow<'_, str> {
    if !text.contains(NOTICE_CONTEXT_MARKER) {
        return Cow::Borrowed(text);
    }

    let prefix = format!("{NOTICE_CONTEXT_MARKER} ");
    let mut body = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            body.push('\n');
        }
        if line == NOTICE_CONTEXT_MARKER {
            continue;
        }
        body.push_str(line.strip_prefix(&prefix).unwrap_or(line));
    }
    Cow::Owned(body)
}

#[cfg(test)]
mod tests;
