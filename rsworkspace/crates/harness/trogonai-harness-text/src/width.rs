//! Measuring text in terminal cells.
//!
//! The unit of measurement is the [`DisplayUnit`]: the run of bytes a terminal
//! will draw as a single indivisible thing. Clipping happens on unit boundaries,
//! so a cut never lands inside a flag or between a base character and its skin
//! tone modifier.

use std::borrow::Cow;
use std::num::NonZeroU16;

use crate::unicode_data as data;

/// How many columns a tab advances.
const TAB_STOP: u32 = 8;

/// Compact runtime form of one recommended-emoji trie node.
///
/// The generated form uses wider fields because it is also the transcription
/// format. The lookup path only needs thirteen bits for the edge offset, eight
/// for the edge count, and one terminal bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RgiNode(u32);

impl RgiNode {
    const EDGE_START_BITS: u32 = 13;
    const EDGE_LEN_BITS: u32 = 8;
    const EDGE_START_MASK: u32 = (1 << Self::EDGE_START_BITS) - 1;
    const EDGE_LEN_MASK: u32 = (1 << Self::EDGE_LEN_BITS) - 1;
    const TERMINAL_BIT: u32 = Self::EDGE_START_BITS + Self::EDGE_LEN_BITS;
    const EMPTY: Self = Self(0);

    const fn new(node: data::TrieNode) -> Self {
        assert!(node.edge_start <= Self::EDGE_START_MASK);
        assert!(node.edge_len <= Self::EDGE_LEN_MASK as u16);
        Self(
            node.edge_start
                | (node.edge_len as u32) << Self::EDGE_START_BITS
                | (node.terminal as u32) << Self::TERMINAL_BIT,
        )
    }

    const fn edge_start(self) -> usize {
        (self.0 & Self::EDGE_START_MASK) as usize
    }

    const fn edge_len(self) -> usize {
        ((self.0 >> Self::EDGE_START_BITS) & Self::EDGE_LEN_MASK) as usize
    }

    const fn terminal(self) -> bool {
        self.0 & (1 << Self::TERMINAL_BIT) != 0
    }
}

const RGI_CODEPOINT_CAPACITY: usize = 255;

/// Lookup-only representation of the recommended-emoji trie.
struct RgiData {
    nodes: [RgiNode; data::RGI_TRIE_NODES.len()],
    edge_codepoint_ids: [u8; data::RGI_TRIE_EDGES.len()],
    codepoints: [u32; RGI_CODEPOINT_CAPACITY],
}

impl RgiData {
    const fn new() -> Self {
        let mut result = Self {
            nodes: [RgiNode::EMPTY; data::RGI_TRIE_NODES.len()],
            edge_codepoint_ids: [0; data::RGI_TRIE_EDGES.len()],
            codepoints: [0; RGI_CODEPOINT_CAPACITY],
        };

        let mut codepoint_count = 0;
        let mut edge_index = 0;
        while edge_index < data::RGI_TRIE_EDGES.len() {
            let edge = data::RGI_TRIE_EDGES[edge_index];
            assert!(edge.child as usize == edge_index + 1);

            let mut codepoint_id = 0;
            while codepoint_id < codepoint_count && result.codepoints[codepoint_id] != edge.codepoint {
                codepoint_id += 1;
            }
            if codepoint_id == codepoint_count {
                assert!(codepoint_count < RGI_CODEPOINT_CAPACITY);
                result.codepoints[codepoint_count] = edge.codepoint;
                codepoint_count += 1;
            }
            result.edge_codepoint_ids[edge_index] = codepoint_id as u8;
            edge_index += 1;
        }

        let mut node_index = 0;
        while node_index < data::RGI_TRIE_NODES.len() {
            result.nodes[node_index] = RgiNode::new(data::RGI_TRIE_NODES[node_index]);
            node_index += 1;
        }
        result
    }
}

static RGI_DATA: RgiData = RgiData::new();

/// One thing a terminal draws, and the cells it takes.
///
/// "Thing" is deliberately vague, because a terminal's idea of indivisible is
/// not a byte, a code point or a grapheme cluster: it is whatever the emoji
/// tables and variation selectors say renders as one glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayUnit {
    byte_len: usize,
    cell_width: usize,
}

impl DisplayUnit {
    /// The unit reported for a position that describes nothing.
    pub const NOTHING: Self = Self {
        byte_len: 0,
        cell_width: 0,
    };

    const fn new(byte_len: usize, cell_width: usize) -> Self {
        Self { byte_len, cell_width }
    }

    /// How many bytes the unit spans.
    #[must_use]
    pub const fn byte_len(self) -> usize {
        self.byte_len
    }

    /// How many terminal cells it occupies.
    #[must_use]
    pub const fn cell_width(self) -> usize {
        self.cell_width
    }
}

/// A one-based terminal column.
///
/// One-based because that is what the terminal's own cursor reports, and a distinct type
/// because the wrapping and tab arithmetic below subtract one from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Column(NonZeroU16);

impl Column {
    /// The leftmost column.
    pub const FIRST: Self = Self(NonZeroU16::MIN);

    /// Names a column, refusing zero.
    #[must_use]
    pub const fn new(value: u16) -> Option<Self> {
        match NonZeroU16::new(value) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// The column as a number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

/// How many cells the text occupies.
#[must_use]
pub fn visible_width(text: &str) -> usize {
    let mut width: usize = 0;
    let mut index = 0;
    while index < text.len() {
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 {
            break;
        }
        width = width.saturating_add(unit.cell_width);
        index += unit.byte_len;
    }
    width
}

/// How many cells the text occupies once styling is discounted.
///
/// Escape sequences are instructions rather than glyphs, so text that has
/// already been coloured measures the same as the text it was built from.
#[must_use]
pub fn visible_width_ignoring_ansi(text: &str) -> usize {
    let mut width: usize = 0;
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 {
            break;
        }
        width = width.saturating_add(unit.cell_width);
        index += unit.byte_len;
    }
    width
}

/// The first variant that fits, falling back to the last one offered.
///
/// Callers pass their wordings longest first. The fallback is deliberate: when
/// nothing fits, the shortest wording is still the best thing to clip, and
/// clipping is the caller's job.
#[must_use]
pub fn widest_fitting<'a>(variants: &[&'a str], max_width: usize) -> Option<&'a str> {
    variants
        .iter()
        .copied()
        .find(|variant| visible_width(variant) <= max_width)
        .or_else(|| variants.last().copied())
}

/// The longest leading run of text that fits.
#[must_use]
pub fn prefix_by_width(text: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return "";
    }

    let mut width: usize = 0;
    let mut index = 0;
    while index < text.len() {
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 || unit.cell_width > max_width - width {
            break;
        }
        width += unit.cell_width;
        index += unit.byte_len;
    }
    &text[..index]
}

/// The longest leading run that fits, not charging styling against the budget.
///
/// An escape sequence is kept whole and costs nothing, so the run that comes
/// back still carries the colour it was written in.
#[must_use]
pub fn prefix_by_width_ignoring_ansi(text: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return "";
    }

    let mut width: usize = 0;
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 || unit.cell_width > max_width - width {
            break;
        }
        width += unit.cell_width;
        index += unit.byte_len;
    }
    &text[..index]
}

/// The longest trailing run of text that fits.
#[must_use]
pub fn suffix_by_width(text: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return &text[text.len()..];
    }

    let mut remaining = visible_width(text);
    if remaining <= max_width {
        return text;
    }

    let mut index = 0;
    while index < text.len() && remaining > max_width {
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 {
            break;
        }
        remaining -= unit.cell_width;
        index += unit.byte_len;
    }
    &text[index..]
}

/// The longest trailing run that fits, not charging styling against the budget.
///
/// Walks forward rather than backward so an escape sequence stays attached to
/// the text it applies to. Cutting between the two halves of a hyperlink would
/// leave the terminal with an opening it never sees closed, or a closing for a
/// link it never saw opened.
#[must_use]
pub fn suffix_by_width_ignoring_ansi(text: &str, max_width: usize) -> &str {
    if max_width == 0 {
        return &text[text.len()..];
    }

    let total = visible_width_ignoring_ansi(text);
    if total <= max_width {
        return text;
    }

    let mut remaining = total;
    let mut index = 0;
    while index < text.len() && remaining > max_width {
        if text.as_bytes()[index] == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 {
            break;
        }
        remaining -= unit.cell_width;
        index += unit.byte_len;
    }
    &text[index..]
}

/// What the terminal will draw starting at `index`.
///
/// Reports [`DisplayUnit::NOTHING`] past the end of the text and at an offset
/// that is not a character boundary, since neither describes something to draw.
#[must_use]
pub fn display_unit_at(text: &str, index: usize) -> DisplayUnit {
    if index >= text.len() || !text.is_char_boundary(index) {
        return DisplayUnit::NOTHING;
    }

    let first_byte = text.as_bytes()[index];
    let may_start_keycap = matches!(first_byte, b'#' | b'*' | b'0'..=b'9') && has_rgi_keycap_suffix(text, index + 1);
    if first_byte < 0x80 && !may_start_keycap {
        let cell_width = usize::from(first_byte >= 32 && first_byte != 0x7f);
        return DisplayUnit::new(1, cell_width);
    }

    let rgi_len = match_rgi_sequence(text, index);
    if rgi_len != 0 {
        return DisplayUnit::new(rgi_len, 2);
    }

    let Some(first) = next_scalar(text, index) else {
        return DisplayUnit::NOTHING;
    };
    let next_index = index + first.len_utf8();
    if next_index < text.len() && is_in_ranges(first, &data::VARIATION_BASES) {
        // A variation selector is a request for one of the two renderings the
        // base character has. It is the request, not the character, that decides
        // the width: the same code point is one cell as text and two as emoji.
        match next_scalar(text, next_index) {
            Some(selector @ '\u{fe0e}') => {
                let cell_width = if is_in_ranges(first, &data::WIDE_RANGES) { 2 } else { 1 };
                return DisplayUnit::new(first.len_utf8() + selector.len_utf8(), cell_width);
            }
            Some(selector @ '\u{fe0f}') => {
                return DisplayUnit::new(first.len_utf8() + selector.len_utf8(), 2);
            }
            _ => {}
        }
    }

    DisplayUnit::new(first.len_utf8(), scalar_width(first))
}

/// Whether a keycap sequence follows, with or without its variation selector.
fn has_rgi_keycap_suffix(text: &str, suffix_start: usize) -> bool {
    let Some(rest) = text.get(suffix_start..) else {
        return false;
    };
    rest.strip_prefix('\u{fe0f}').unwrap_or(rest).starts_with('\u{20e3}')
}

/// How many cells one character takes when nothing around it changes that.
#[must_use]
pub fn scalar_width(scalar: char) -> usize {
    let codepoint = scalar as u32;
    if codepoint < 32 || (0x7f..0xa0).contains(&codepoint) {
        return 0;
    }
    if is_zero_width_continuation(scalar) {
        return 0;
    }
    if is_in_ranges(scalar, &data::WIDE_RANGES) || is_in_ranges(scalar, &data::EMOJI_PRESENTATION_RANGES) {
        return 2;
    }
    1
}

/// Whether drawing `width` cells at `column` runs past the right margin.
///
/// Strictly overflow-based: text that ends exactly in the last column has not
/// wrapped, because a terminal with automatic margins off leaves the cursor
/// there rather than moving to the next line.
#[must_use]
pub fn should_wrap_at(column: Column, width: u16, columns: Column) -> bool {
    u32::from(column.get()) + u32::from(width) - 1 > u32::from(columns.get())
}

/// The column a tab moves the cursor to, clamped to the right margin.
///
/// Tab stops are absolute positions in the line, not a distance from wherever
/// the cursor happens to be, so a tab at column 9 lands on 17 rather than 17
/// minus something.
#[must_use]
pub fn next_tab_stop_column(column: Column, columns: Column) -> Column {
    if column >= columns {
        return columns;
    }
    let zero_based = u32::from(column.get()) - 1;
    let next_stop = (zero_based / TAB_STOP + 1) * TAB_STOP + 1;
    let clamped = next_stop.min(u32::from(columns.get()));
    u16::try_from(clamped)
        .ok()
        .and_then(Column::new)
        .expect("a stop clamped to a non-zero column count is itself non-zero")
}

/// The character beginning at `index`, if there is one.
fn next_scalar(text: &str, index: usize) -> Option<char> {
    text.get(index..)?.chars().next()
}

/// Where the escape sequence beginning at `index` ends.
///
/// Returns `index` when nothing starts there, and the end of the text when a
/// sequence is left unterminated, so a truncated escape never leaks into the
/// measured width.
///
#[must_use]
pub fn ansi_sequence_end(text: &str, index: usize) -> usize {
    let bytes = text.as_bytes();
    if index >= bytes.len() || bytes[index] != 0x1b {
        return index;
    }
    if index + 1 >= bytes.len() {
        return bytes.len();
    }

    match bytes[index + 1] {
        // A control sequence runs until its final byte, which is the first one
        // in the printable range that follows the parameters.
        b'[' => bytes[index + 2..]
            .iter()
            .position(|byte| (b'@'..=b'~').contains(byte))
            .map_or(bytes.len(), |offset| index + 2 + offset + 1),
        // An operating system command carries a string, so it ends at a bell or
        // a string terminator rather than at a byte value.
        b']' => {
            let mut cursor = index + 2;
            while cursor < bytes.len() {
                if bytes[cursor] == 0x07 {
                    return cursor + 1;
                }
                if bytes[cursor] == 0x1b && bytes.get(cursor + 1) == Some(&b'\\') {
                    return cursor + 2;
                }
                cursor += 1;
            }
            bytes.len()
        }
        // Anything else is a two-byte escape. Skipping a whole character
        // keeps the next read on a UTF-8 boundary.
        _ => {
            let after_escape = index + 1;
            let skipped = next_scalar(text, after_escape).map_or(0, char::len_utf8);
            (after_escape + skipped).min(bytes.len())
        }
    }
}

/// Where the character ending at `end` begins.
#[must_use]
pub fn previous_scalar_start(text: &str, end: usize) -> usize {
    let bytes = text.as_bytes();
    let end = end.min(bytes.len());
    if end == 0 {
        return 0;
    }
    let mut index = end - 1;
    while index > 0 && bytes[index] & 0b1100_0000 == 0b1000_0000 {
        index -= 1;
    }
    index
}

/// Where a leading status marker and its separating space end.
///
/// Zero when the label does not open with one, which includes a label that is
/// nothing but the marker: a marker with no message after it is not a prefix.
#[must_use]
pub fn status_prefix_end(label: &str) -> usize {
    if label.is_empty() {
        return 0;
    }
    let first = display_unit_at(label, 0);
    if first.byte_len == 0 || first.byte_len >= label.len() {
        return 0;
    }
    if label.as_bytes()[first.byte_len] == b' ' {
        first.byte_len + 1
    } else {
        0
    }
}

/// Where to break a line, preferring a word boundary inside the budget.
///
/// Falls back to breaking mid-word when the budget holds no space at all, since
/// a word longer than the terminal is wide has to be broken somewhere.
#[must_use]
pub fn wrap_cut_ignoring_ansi(text: &str, max_width: usize) -> &str {
    let prefix = prefix_by_width_ignoring_ansi(text, max_width);
    if prefix.len() == text.len() {
        return prefix;
    }

    let mut last_space = None;
    let mut index = 0;
    while index < prefix.len() {
        if prefix.as_bytes()[index] == 0x1b {
            index = ansi_sequence_end(prefix, index);
            continue;
        }
        let unit = display_unit_at(prefix, index);
        if unit.byte_len == 0 {
            break;
        }
        if matches!(prefix.as_bytes()[index], b' ' | b'\t') {
            last_space = Some(index);
        }
        index += unit.byte_len;
    }
    match last_space {
        // A space at the very start is not a word boundary to break at; cutting
        // there would return nothing and the caller would never advance.
        Some(space_index) if space_index > 0 => &text[..space_index],
        _ => prefix,
    }
}

/// The label, shortened with an ellipsis when it does not fit.
///
/// The ellipsis is charged against the budget rather than added to it, so the
/// result never exceeds what the caller has room for. When the budget is too
/// small to hold both a marker and anything worth marking, the label is clipped
/// bare: three dots and nothing else say less than the first few characters do.
#[must_use]
pub fn clipped_label(text: &str, max_width: usize) -> Cow<'_, str> {
    const MARKER: &str = "...";

    if max_width == 0 {
        return Cow::Borrowed("");
    }
    if visible_width(text) <= max_width {
        return Cow::Borrowed(text);
    }

    let kept = prefix_by_width(text, max_width.saturating_sub(MARKER.len()));
    if kept.is_empty() {
        return Cow::Borrowed(prefix_by_width(text, max_width));
    }
    Cow::Owned(format!("{kept}{MARKER}"))
}

/// The text with the whitespace a line break already implied removed.
#[must_use]
pub fn trim_break_whitespace(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// Whether the character is one that renders on top of the previous one.
fn is_combining(scalar: char) -> bool {
    matches!(scalar as u32,
        0x0300..=0x036f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f)
}

/// Whether the character extends the one before it rather than starting a glyph.
fn is_zero_width_continuation(scalar: char) -> bool {
    if is_combining(scalar) || is_in_ranges(scalar, &data::EMOJI_MODIFIER_RANGES) {
        return true;
    }
    matches!(scalar as u32,
        0x200b..=0x200f
        | 0x202a..=0x202e
        | 0x2060..=0x206f
        | 0xfeff
        | 0xe0001..=0xe007f
        | 0xe0100..=0xe01ef)
}

/// Whether the character falls in one of the sorted, non-overlapping spans.
fn is_in_ranges(scalar: char, ranges: &[data::Range]) -> bool {
    let codepoint = scalar as u32;
    ranges
        .binary_search_by(|range| {
            if range.last < codepoint {
                std::cmp::Ordering::Less
            } else if range.first > codepoint {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// How many bytes of recommended emoji sequence start at `index`, zero if none.
///
/// Takes the longest match rather than the first, because a recommended sequence
/// can be a prefix of a longer one: a waving flag is also the start of every
/// tagged regional flag.
fn match_rgi_sequence(text: &str, index: usize) -> usize {
    let mut node_index = 0;
    let mut cursor = index;
    let mut longest = 0;

    for _ in 0..data::MAX_RGI_SEQUENCE_CODEPOINTS {
        let Some(scalar) = next_scalar(text, cursor) else {
            break;
        };
        let Some(child) = find_trie_child(node_index, scalar) else {
            break;
        };
        node_index = child;
        cursor += scalar.len_utf8();
        if RGI_DATA.nodes[node_index as usize].terminal() {
            longest = cursor - index;
        }
    }

    longest
}

/// The state reached by taking `scalar` out of `node_index`, if there is one.
fn find_trie_child(node_index: u32, scalar: char) -> Option<u32> {
    let node = RGI_DATA.nodes[node_index as usize];
    let start = node.edge_start();
    let edge_ids = &RGI_DATA.edge_codepoint_ids[start..start + node.edge_len()];
    let found = edge_ids
        .binary_search_by_key(&(scalar as u32), |id| RGI_DATA.codepoints[usize::from(*id)])
        .ok()?;
    u32::try_from(start + found + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(value: u16) -> Column {
        Column::new(value).expect("test columns are one-based")
    }

    #[test]
    fn recommended_emoji_lookup_data_stays_within_the_measured_size_budget() {
        assert!(std::mem::size_of::<RgiData>() <= 22_272);
    }

    #[test]
    fn a_clip_stops_before_an_emoji_it_cannot_fit() {
        let text = "a\u{1f600}b";
        assert_eq!(prefix_by_width(text, 2), "a");
        assert_eq!(prefix_by_width(text, 3), "a\u{1f600}");
    }

    #[test]
    fn a_trailing_run_starts_on_a_whole_character() {
        assert_eq!(suffix_by_width("ab\u{1f600}cd", 4), "\u{1f600}cd");
    }

    #[test]
    fn an_emoji_costs_two_cells() {
        assert_eq!(visible_width("a\u{1f600}b"), 4);
    }

    #[test]
    fn styling_costs_nothing_to_display() {
        assert_eq!(visible_width_ignoring_ansi("\x1b[1mhello\x1b[22m"), 5);
        assert_eq!(visible_width_ignoring_ansi("\x1b[48;5;236mfoo\x1b[49m"), 3);
        assert_eq!(visible_width_ignoring_ansi("\x1b[1mEnfoque\x1b[22m"), 7);
    }

    #[test]
    fn text_ending_in_the_last_column_has_not_wrapped() {
        assert!(!should_wrap_at(column(10), 1, column(10)));
        assert!(should_wrap_at(column(10), 2, column(10)));
        assert!(!should_wrap_at(Column::FIRST, 1, Column::FIRST));
        assert!(should_wrap_at(Column::FIRST, 2, Column::FIRST));
        assert!(!should_wrap_at(Column::FIRST, 1, column(80)));
        assert!(!should_wrap_at(column(80), 1, column(80)));
        assert!(should_wrap_at(column(80), 2, column(80)));
        assert!(should_wrap_at(column(u16::MAX), 2, column(u16::MAX)));

        for value in 2..=256 {
            assert!(!should_wrap_at(column(value), 1, column(value)));
            assert!(should_wrap_at(column(value), 1, column(value - 1)));
        }
    }

    #[test]
    fn a_tab_lands_on_an_absolute_stop() {
        assert_eq!(next_tab_stop_column(Column::FIRST, column(80)).get(), 9);
        assert_eq!(next_tab_stop_column(column(8), column(80)).get(), 9);
        assert_eq!(next_tab_stop_column(column(9), column(80)).get(), 17);
        assert_eq!(next_tab_stop_column(Column::FIRST, column(8)).get(), 8);
        assert_eq!(next_tab_stop_column(column(10), column(10)).get(), 10);
        assert_eq!(next_tab_stop_column(column(11), column(10)).get(), 10);
        assert_eq!(next_tab_stop_column(column(u16::MAX), column(u16::MAX)).get(), u16::MAX);
    }

    #[test]
    fn a_hyperlink_opening_stays_with_the_text_it_applies_to() {
        let text = "\x1b]8;;file:///x\x1b\\ab\x1b]8;;\x1b\\";
        let clipped = prefix_by_width_ignoring_ansi(text, 2);
        assert_eq!(visible_width_ignoring_ansi(clipped), 2);
        assert!(clipped.contains("\x1b]8;;file:///x\x1b\\"));
    }

    #[test]
    fn a_zero_budget_keeps_nothing_even_when_styling_is_free() {
        assert_eq!(prefix_by_width_ignoring_ansi("\x1b[31mhello\x1b[0m", 0), "");
    }

    #[test]
    fn a_trailing_run_survives_styling_around_a_multibyte_character() {
        let text = "a\x1b]8;;file:///\u{a0}.png\x1b\\[Image 1]\x1b]8;;\x1b\\";
        assert_eq!(visible_width_ignoring_ansi(suffix_by_width_ignoring_ansi(text, 9)), 9);
    }

    #[test]
    fn styled_text_that_fits_comes_back_whole() {
        let text = "\x1b[31mhi\x1b[0m";
        assert_eq!(suffix_by_width_ignoring_ansi(text, 5), text);
    }

    #[test]
    fn an_operating_system_command_ends_at_its_string_terminator() {
        let text = "\x1b]8;;file:///x\x1b\\body";
        assert_eq!(ansi_sequence_end(text, 0), 16);
        assert_eq!(visible_width_ignoring_ansi(text), 4);
    }

    #[test]
    fn the_width_table_answers_for_controls_accents_and_ideographs() {
        assert_eq!(scalar_width('\u{0}'), 0);
        assert_eq!(scalar_width('\u{7}'), 0);
        assert_eq!(scalar_width('\u{9}'), 0);
        assert_eq!(scalar_width('\u{1b}'), 0);
        assert_eq!(scalar_width('\u{80}'), 0);
        assert_eq!(scalar_width('\u{9f}'), 0);
        assert_eq!(scalar_width('\u{301}'), 0);
        assert_eq!(scalar_width('\u{1ab0}'), 0);
        assert_eq!(scalar_width('\u{4e00}'), 2);
        assert_eq!(scalar_width('\u{1f600}'), 2);
        assert_eq!(scalar_width('\u{ff66}'), 1);
        assert_eq!(scalar_width('a'), 1);
        assert_eq!(scalar_width(' '), 1);
    }

    #[test]
    fn control_and_operating_system_sequences_end_where_the_standard_says() {
        assert_eq!(ansi_sequence_end("\x1b[m", 0), 3);
        assert_eq!(ansi_sequence_end("\x1b[1;31m", 0), 7);
        assert_eq!(ansi_sequence_end("\x1b[K", 0), 3);
        assert_eq!(ansi_sequence_end("\x1b[", 0), 2);
        assert_eq!(ansi_sequence_end("\x1b]8;;url\x07", 0), 9);
        assert_eq!(ansi_sequence_end("\x1b]8;;url\x1b\\", 0), 10);
        assert_eq!(ansi_sequence_end("\x1b]8;;url", 0), 8);
        assert_eq!(ansi_sequence_end("\x1bA", 0), 2);
        assert_eq!(ansi_sequence_end("\x1b", 0), 1);
        assert_eq!(ansi_sequence_end("plain", 0), 0);
    }

    /// Regression for
    #[test]
    fn a_two_byte_escape_never_ends_inside_a_character() {
        let text = "\x1b\u{e9}x";
        let end = ansi_sequence_end(text, 0);
        assert!(
            text.is_char_boundary(end),
            "an escape ending at {end} splits the character that follows it"
        );
        assert_eq!(end, 3);
        assert_eq!(visible_width_ignoring_ansi(text), 1);
    }

    #[test]
    fn stepping_back_lands_on_the_start_of_the_previous_character() {
        assert_eq!(previous_scalar_start("hello", 5), 4);
        assert_eq!(previous_scalar_start("a\u{1f600}b", 5), 1);
        assert_eq!(previous_scalar_start("", 0), 0);
        assert_eq!(previous_scalar_start("a", 1), 0);
    }

    #[test]
    fn clipping_from_either_end_respects_the_budget() {
        assert_eq!(prefix_by_width("ab", 0), "");
        assert_eq!(prefix_by_width("ab", 1), "a");
        assert_eq!(prefix_by_width("ab", 2), "ab");
        assert_eq!(prefix_by_width("ab", 100), "ab");

        assert_eq!(suffix_by_width("ab", 0), "");
        assert_eq!(suffix_by_width("ab", 1), "b");
        assert_eq!(suffix_by_width("a\u{1f600}b", 3), "\u{1f600}b");
    }

    #[test]
    fn a_status_marker_is_recognised_only_with_a_message_after_it() {
        assert_eq!(status_prefix_end("\u{25b2} error"), 4);
        assert_eq!(status_prefix_end("x error"), 2);
        assert_eq!(status_prefix_end("error text"), 0);
        assert_eq!(status_prefix_end("\u{25b2}"), 0);
        assert_eq!(status_prefix_end(""), 0);
    }

    #[test]
    fn a_line_breaks_at_the_last_space_that_fits() {
        assert_eq!(wrap_cut_ignoring_ansi("aaaa bbbb cccc", 10), "aaaa bbbb");
        assert_eq!(wrap_cut_ignoring_ansi("aaaaabbbbbcc", 5), "aaaaa");
        assert_eq!(wrap_cut_ignoring_ansi(" abcd", 2), " a");
        assert_eq!(wrap_cut_ignoring_ansi("aaaa bbbb cccc", 20), "aaaa bbbb cccc");
        assert_eq!(wrap_cut_ignoring_ansi("\x1b[31maaaa bbbb\x1b[0m", 6), "\x1b[31maaaa");
        assert_eq!(
            wrap_cut_ignoring_ansi("see \x1b]8;id=1;https://x.io/a b\x1b\\docs more", 8),
            "see",
            "a space inside an OSC 8 target is not a break"
        );
    }

    #[test]
    fn a_label_too_wide_for_its_slot_ends_in_an_ellipsis() {
        assert_eq!(clipped_label("ab\u{1f600}cd", 5), "ab...");
        assert_eq!(clipped_label("short", 5), "short");
        assert_eq!(clipped_label("short", 0), "");
        assert_eq!(clipped_label("abcdef", 2), "ab");
        for max_width in 0..12 {
            let clipped = clipped_label("ab\u{1f600}cd", max_width);
            assert!(
                visible_width(&clipped) <= max_width,
                "a label clipped to {max_width} came back as {clipped:?}"
            );
        }
    }

    #[test]
    fn a_wrapped_line_does_not_start_with_the_space_it_broke_at() {
        assert_eq!(trim_break_whitespace(" \t abc"), "abc");
        assert_eq!(trim_break_whitespace("abc "), "abc ");
        assert_eq!(trim_break_whitespace("  "), "");
    }

    #[test]
    fn the_longest_wording_that_fits_is_chosen() {
        let variants = ["long variant here", "medium one", "short"];
        assert_eq!(widest_fitting(&variants, 40), Some("long variant here"));
        assert_eq!(widest_fitting(&variants, 17), Some("long variant here"));
        assert_eq!(widest_fitting(&variants, 16), Some("medium one"));
        assert_eq!(widest_fitting(&variants, 9), Some("short"));
        assert_eq!(widest_fitting(&variants, 2), Some("short"));

        let wide = ["\u{6f22}\u{6f22}\u{6f22}", "\u{6f22}"];
        assert_eq!(widest_fitting(&wide, 5), Some("\u{6f22}"));
        assert_eq!(widest_fitting(&[], 5), None);
    }

    /// The sequences a terminal draws as one glyph, and the cells each takes.
    const SEQUENCES: &[(&str, usize)] = &[
        ("A", 1),
        ("\u{754c}", 2),
        ("\u{2705}", 2),
        ("\u{274c}", 2),
        ("\u{2600}\u{fe0e}", 1),
        ("\u{231a}\u{fe0e}", 2),
        ("\u{26a1}\u{fe0e}", 2),
        ("\u{2600}\u{fe0f}", 2),
        ("\u{1f44d}\u{1f3fd}", 2),
        ("\u{1f1fa}\u{1f1f8}", 2),
        ("#\u{fe0f}\u{20e3}", 2),
        ("\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}", 2),
        ("\u{1f469}\u{200d}\u{1f4bb}", 2),
    ];

    #[test]
    fn a_recommended_sequence_measures_as_the_one_glyph_it_draws() {
        for &(text, width) in SEQUENCES {
            assert_eq!(visible_width(text), width, "measuring {text:?}");
        }
        assert_eq!(visible_width("a\u{301}"), 1);
    }

    #[test]
    fn a_recommended_sequence_is_scanned_as_one_indivisible_unit() {
        for &(text, cell_width) in SEQUENCES {
            assert_eq!(
                display_unit_at(text, 0),
                DisplayUnit::new(text.len(), cell_width),
                "scanning {text:?}"
            );
        }
        assert_eq!(display_unit_at("", 0), DisplayUnit::NOTHING);
        assert_eq!(display_unit_at("abc", 3), DisplayUnit::NOTHING);
        assert_eq!(display_unit_at("\u{1f600}", 1), DisplayUnit::NOTHING);
    }

    #[test]
    fn something_that_only_looks_like_a_sequence_is_not_joined() {
        let stray_selector = "A\u{fe0f}";
        assert_eq!(display_unit_at(stray_selector, 0), DisplayUnit::new(1, 1));
        assert_eq!(visible_width(stray_selector), 1);

        let invalid_flag = "\u{1f1e6}\u{1f1e6}";
        assert_eq!(visible_width(invalid_flag), 4);
        assert_eq!(display_unit_at(invalid_flag, 0).byte_len(), 4);

        let incomplete_keycap = "#\u{20e3}";
        assert_eq!(display_unit_at(incomplete_keycap, 0).byte_len(), 1);
        assert_eq!(visible_width(incomplete_keycap), 1);

        let incomplete_tag = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}";
        assert_eq!(display_unit_at(incomplete_tag, 0).byte_len(), 4);

        let invalid_zwj = "\u{1f469}\u{200d}A";
        assert_eq!(display_unit_at(invalid_zwj, 0).byte_len(), 4);
        assert_eq!(visible_width(invalid_zwj), 3);
    }

    #[test]
    fn a_digit_with_no_keycap_after_it_costs_nothing_extra_to_scan() {
        let text = "0123456789#*";
        for index in 0..text.len() {
            assert_eq!(display_unit_at(text, index), DisplayUnit::new(1, 1));
        }
    }

    #[test]
    fn clipping_never_lands_inside_a_sequence() {
        let sequence = "\u{1f44d}\u{1f3fd}";
        let text = format!("a{sequence}b");
        assert_eq!(prefix_by_width(&text, 2), "a");
        assert_eq!(prefix_by_width(&text, 3), format!("a{sequence}"));
        assert_eq!(suffix_by_width(&text, 1), "b");
        assert_eq!(suffix_by_width(&text, 3), format!("{sequence}b"));

        let styled = format!("\x1b[31m{sequence}\x1b[0m");
        assert_eq!(prefix_by_width_ignoring_ansi(&styled, 2), styled);
        assert_eq!(suffix_by_width_ignoring_ansi(&styled, 2), styled);
        assert_eq!(status_prefix_end(&format!("{sequence} active")), sequence.len() + 1);
    }

    /// Whether `target` is a place the scanner would stop.
    fn is_display_unit_boundary(text: &str, target: usize) -> bool {
        let mut index = 0;
        while index < target {
            let unit = display_unit_at(text, index);
            if unit.byte_len == 0 || unit.byte_len > target - index {
                return false;
            }
            index += unit.byte_len;
        }
        index == target
    }

    #[test]
    fn scanning_covers_every_byte_and_clipping_stays_on_its_boundaries() {
        let corpus = [
            "",
            "plain text",
            "\u{2600}\u{fe0e}\u{2600}\u{fe0f}",
            "\u{1f44d}\u{1f3fd}\u{1f1fa}\u{1f1f8}",
            "#\u{fe0f}\u{20e3}\u{1f469}\u{200d}\u{1f4bb}",
            "\x1b[31mstyled\x1b[0m\ta\u{301}\u{6f22}",
            "0\u{fe0f}\u{20e3}9\u{20e3}*\u{fe0f}\u{20e3}",
        ];

        for text in corpus {
            let mut expected_width = 0;
            let mut index = 0;
            while index < text.len() {
                let unit = display_unit_at(text, index);
                assert!(unit.byte_len() > 0, "no progress at {index} in {text:?}");
                assert!(unit.byte_len() <= text.len() - index);
                assert!(unit.cell_width() <= 2);
                expected_width += unit.cell_width();
                index += unit.byte_len();
            }
            assert_eq!(index, text.len(), "scanning overran {text:?}");
            assert_eq!(visible_width(text), expected_width);

            for budget in [0, expected_width / 2, expected_width + 2, 16] {
                let prefix = prefix_by_width(text, budget);
                let suffix = suffix_by_width(text, budget);
                assert!(is_display_unit_boundary(text, prefix.len()));
                assert!(is_display_unit_boundary(text, text.len() - suffix.len()));
                assert!(visible_width(prefix) <= budget);
                assert!(visible_width(suffix) <= budget);
            }
        }
    }
}
