//! Pasted text that is too long to show, and the placeholder standing in for it.
//!
//! What makes a placeholder real is the block it belongs to: the same characters
//! typed by hand are not a placeholder and are sent as typed. So a block is only
//! expanded where the text at its own span still reads exactly as the placeholder
//! its id and line count produce.

use std::borrow::Cow;
use std::fmt;

use trogonai_harness_types::Span;

pub use crate::constants::LARGE_PASTE_CHARACTER_THRESHOLD;

/// The number a placeholder shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PasteId(usize);

impl PasteId {
    /// Takes the number a paste was registered under.
    #[must_use]
    pub const fn new(number: usize) -> Self {
        Self(number)
    }

    /// The number itself.
    #[must_use]
    pub const fn number(self) -> usize {
        self.0
    }
}

impl fmt::Display for PasteId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// Where a placeholder sits in the text, and which paste it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceholderSpan {
    span: Span,
    id: PasteId,
}

impl PlaceholderSpan {
    /// The bytes the placeholder occupies.
    #[must_use]
    pub const fn span(self) -> Span {
        self.span
    }

    /// The paste it stands for.
    #[must_use]
    pub const fn id(self) -> PasteId {
        self.id
    }
}

/// Text that was pasted, and the placeholder shown in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedBlock {
    id: PasteId,
    text: String,
    line_count: usize,
    span: Span,
}

impl PastedBlock {
    /// Registers `text` as the paste behind the placeholder at `span`.
    ///
    /// The line count is counted here rather than taken, because it is part of
    /// the placeholder: a count that disagrees with the text describes a
    /// placeholder that is not the one in the field, and the block would never be
    /// expanded again.
    #[must_use]
    pub fn new(id: PasteId, text: impl Into<String>, span: Span) -> Self {
        let text = text.into();
        Self {
            id,
            line_count: count_lines(&text),
            text,
            span,
        }
    }

    /// The paste's number.
    #[must_use]
    pub const fn id(&self) -> PasteId {
        self.id
    }

    /// The text that was pasted.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// How many lines the placeholder reports.
    #[must_use]
    pub const fn line_count(&self) -> usize {
        self.line_count
    }

    /// Where the placeholder sits in the field.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span
    }

    /// Moves the placeholder, after an edit elsewhere in the text shifted it.
    pub const fn move_to(&mut self, span: Span) {
        self.span = span;
    }

    /// The placeholder that stands for this paste.
    #[must_use]
    pub fn placeholder(&self) -> String {
        let noun = if self.line_count == 1 { "line" } else { "lines" };
        format!("[Pasted text #{}, {} {noun}]", self.id, self.line_count)
    }

    /// Whether `text` still reads as this block's placeholder at its own span.
    #[must_use]
    pub fn is_placed_in(&self, text: &str) -> bool {
        if !self.span.marks_text_in(text.len()) {
            return false;
        }
        text.get(self.span.start()..self.span.end())
            .is_some_and(|found| found == self.placeholder())
    }
}

/// The pastes a field is holding on behalf of its placeholders.
///
/// Ordered by where their placeholders sit, which is what lets a lookup at one offset stop
/// early.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PastedBlocks(Vec<PastedBlock>);

impl PastedBlocks {
    /// A field with nothing pasted into it.
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Remembers a paste, in the order its placeholder appears.
    pub fn register(&mut self, block: PastedBlock) {
        let at = self
            .0
            .iter()
            .position(|held| held.span.start() >= block.span.start())
            .unwrap_or(self.0.len());
        self.0.insert(at, block);
    }

    /// Forgets every paste.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Forgets the paste at `index`, handing back what it was holding.
    ///
    /// `None` when nothing is held there.
    pub fn forget(&mut self, index: usize) -> Option<PastedBlock> {
        (index < self.0.len()).then(|| self.0.remove(index))
    }

    /// The pastes, in the order their placeholders appear.
    #[must_use]
    pub fn blocks(&self) -> &[PastedBlock] {
        &self.0
    }

    /// The pastes, to be moved as the text around them changes.
    pub fn blocks_mut(&mut self) -> &mut [PastedBlock] {
        &mut self.0
    }

    /// How many pastes are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The whole text with every placeholder replaced by what it stands for.
    ///
    /// Borrows when there was nothing to replace, which is the common case: a
    /// field with no oversized paste in it is submitted as it stands.
    #[must_use]
    pub fn expand<'text>(&self, text: &'text str) -> Cow<'text, str> {
        self.expanded(text, Span::new(0, text.len()).unwrap_or_default())
            .unwrap_or(Cow::Borrowed(text))
    }

    /// The text of `range` with every placeholder inside it replaced.
    ///
    /// `None` when the range reaches past the text or cuts a character in half.
    #[must_use]
    pub fn expand_range<'text>(&self, text: &'text str, range: Span) -> Option<Cow<'text, str>> {
        let borrowed = text.get(range.start()..range.end())?;
        Some(self.expanded(text, range).unwrap_or(Cow::Borrowed(borrowed)))
    }

    /// How long the whole text is once every placeholder is replaced.
    ///
    /// `None` when the total would not fit in an offset.
    #[must_use]
    pub fn expanded_len(&self, text: &str) -> Option<usize> {
        let mut len = text.len();
        for block in &self.0 {
            if !block.is_placed_in(text) {
                continue;
            }
            let placeholder = block.span.len();
            len = if block.text.len() >= placeholder {
                len.checked_add(block.text.len() - placeholder)?
            } else {
                len.checked_sub(placeholder - block.text.len())?
            };
        }
        Some(len)
    }

    /// How long `range` is once the placeholders inside it are replaced.
    ///
    /// `None` on the same terms as [`Self::expand_range`], plus a total too large
    /// for an offset.
    #[must_use]
    pub fn expanded_range_len(&self, text: &str, range: Span) -> Option<usize> {
        text.get(range.start()..range.end())?;
        let mut len = 0usize;
        let mut cursor = range.start();
        for block in self.placed_within(text, range) {
            len = len
                .checked_add(block.span.start() - cursor)?
                .checked_add(block.text.len())?;
            cursor = block.span.end();
        }
        len.checked_add(range.end() - cursor)
    }

    /// The placeholder starting exactly at `at`, if one does.
    #[must_use]
    pub fn placeholder_at(&self, text: &str, at: usize) -> Option<PlaceholderSpan> {
        self.placed_at(text, at).map(|block| PlaceholderSpan {
            span: block.span,
            id: block.id,
        })
    }

    /// Where an offset in the field lands in the expanded text.
    ///
    /// `None` when the offset is past the text, or inside a placeholder: a
    /// position inside something that stands for other text does not name a
    /// position in that text.
    #[must_use]
    pub fn project_offset(&self, text: &str, offset: usize) -> Option<usize> {
        if offset > text.len() {
            return None;
        }
        let mut projected = 0usize;
        let mut cursor = 0usize;
        for block in &self.0 {
            if block.span.start() >= offset {
                break;
            }
            if block.span.start() < cursor || !block.is_placed_in(text) {
                continue;
            }
            if offset < block.span.end() {
                return None;
            }
            projected = projected
                .checked_add(block.span.start() - cursor)?
                .checked_add(block.text.len())?;
            cursor = block.span.end();
        }
        projected.checked_add(offset - cursor)
    }

    /// The block whose placeholder starts exactly at `at`.
    ///
    /// The scan stops at the first block starting later, because the blocks are ordered.
    fn placed_at(&self, text: &str, at: usize) -> Option<&PastedBlock> {
        self.0
            .iter()
            .take_while(|block| block.span.start() <= at)
            .find(|block| block.span.start() == at && block.is_placed_in(text))
    }

    /// The blocks whose placeholders sit inside `range`, none overlapping.
    fn placed_within<'blocks>(
        &'blocks self,
        text: &'blocks str,
        range: Span,
    ) -> impl Iterator<Item = &'blocks PastedBlock> {
        let mut cursor = range.start();
        self.0.iter().filter(move |block| {
            if block.span.start() < cursor || block.span.end() > range.end() || !block.is_placed_in(text) {
                return false;
            }
            cursor = block.span.end();
            true
        })
    }

    /// `None` when there was no placeholder to replace.
    fn expanded<'text>(&self, text: &'text str, range: Span) -> Option<Cow<'text, str>> {
        let mut expanded = String::new();
        let mut cursor = range.start();
        for block in self.placed_within(text, range) {
            expanded.push_str(text.get(cursor..block.span.start())?);
            expanded.push_str(&block.text);
            cursor = block.span.end();
        }
        if cursor == range.start() {
            return None;
        }
        expanded.push_str(text.get(cursor..range.end())?);
        Some(Cow::Owned(expanded))
    }
}

impl FromIterator<PastedBlock> for PastedBlocks {
    fn from_iter<I: IntoIterator<Item = PastedBlock>>(blocks: I) -> Self {
        let mut held = Self::new();
        for block in blocks {
            held.register(block);
        }
        held
    }
}

/// How many lines a paste is, as its placeholder reports it.
///
/// Nothing is no lines, and a trailing newline does not add one: text ending in a
/// newline is as many lines as it has, not one more.
#[must_use]
pub fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let lines = 1 + text.matches('\n').count();
    if text.ends_with('\n') && lines > 1 {
        lines - 1
    } else {
        lines
    }
}

/// Whether a paste is long enough to be shown as a placeholder.
///
/// Measured in characters rather than bytes, so accented text is not collapsed
/// at half the length of the same text in ASCII.
#[must_use]
pub fn should_use_placeholder(text: &str) -> bool {
    text.chars().count() > LARGE_PASTE_CHARACTER_THRESHOLD
}

#[cfg(test)]
mod tests;
