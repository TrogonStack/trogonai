//! Telling one line of assistant markdown from another.

use crate::markdown::{is_blank_line, is_escaped_punctuation_at, is_space, left_trim, lines};

/// Which character a fenced code block is fenced with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceMarker {
    /// ```` ``` ````
    Backtick,
    /// `~~~`
    Tilde,
}

/// A fence that opened a code block.
///
/// The fence that closes a block has to match the one that opened it in both
/// character and run length, and any indentation before the opening fence is
/// stripped from the block's code lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeFence {
    /// Which character fences it.
    pub marker: FenceMarker,
    /// How many marker characters opened the block.
    pub run: usize,
    /// Leading spaces or tabs before the opening fence.
    pub indent: usize,
}

/// How deep a heading is.
///
/// Six, and no deeper: a seventh `#` is not a heading at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeadingLevel {
    /// `#`
    One,
    /// `##`
    Two,
    /// `###`
    Three,
    /// `####`
    Four,
    /// `#####`
    Five,
    /// `######`
    Six,
}

impl HeadingLevel {
    /// How many `#` the heading is written with.
    #[must_use]
    pub const fn depth(self) -> usize {
        match self {
            Self::One => 1,
            Self::Two => 2,
            Self::Three => 3,
            Self::Four => 4,
            Self::Five => 5,
            Self::Six => 6,
        }
    }

    /// The level a count of markers stands for, when markdown has one.
    const fn of(count: usize) -> Option<Self> {
        Some(match count {
            1 => Self::One,
            2 => Self::Two,
            3 => Self::Three,
            4 => Self::Four,
            5 => Self::Five,
            6 => Self::Six,
            _ => return None,
        })
    }
}

/// A heading written with leading `#`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtxHeading<'a> {
    /// How deep it is.
    pub level: HeadingLevel,
    /// What it says.
    pub content: &'a str,
}

/// A line inside one or more levels of quoting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blockquote<'a> {
    /// The spaces in front of the first marker, kept so the quote can be shown
    /// where it was written.
    pub indent: &'a str,
    /// How many markers deep the line is.
    pub depth: usize,
    /// What is left once the markers are taken off.
    pub content: &'a str,
}

impl Blockquote<'_> {
    /// What has to be reproduced in front of a line to keep it in this quote.
    #[must_use]
    pub const fn prefix(&self) -> BlockquotePrefix {
        BlockquotePrefix {
            indent: self.indent.len(),
            depth: self.depth,
        }
    }
}

/// A quote's own position, without the line that was in it.
///
/// What a renderer carries from one line to the next: a lazy continuation has
/// no markers of its own and belongs to whatever quote was open above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockquotePrefix {
    /// How many spaces stand in front of the first marker.
    pub indent: usize,
    /// How many markers deep the quote is.
    pub depth: usize,
}

/// A footnote's definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FootnoteDefinition<'a> {
    /// What the footnote is referred to by.
    pub label: &'a str,
    /// The first line of what it says.
    pub body: &'a str,
}

/// An item of a bulleted list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnorderedItem<'a> {
    /// What stands in front of the bullet, which is how deep the item is.
    pub indent: &'a str,
    /// What the item says.
    pub content: &'a str,
}

/// An item of a numbered list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderedItem<'a> {
    /// What stands in front of the number, which is how deep the item is.
    pub indent: &'a str,
    /// The number and its closing punctuation, kept as written so a list that
    /// starts at seven is shown starting at seven.
    pub marker: &'a str,
    /// What the item says.
    pub content: &'a str,
}

/// An item of a list written as a checkbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskItem<'a> {
    /// Whether the box is ticked.
    pub completed: bool,
    /// Whether a space followed the box.
    ///
    /// An item written as `[x]` with nothing after it is still a task, and a
    /// renderer that assumed the space would eat the first character of a task
    /// written as `[x]done`.
    pub has_separator: bool,
    /// What the item says.
    pub content: &'a str,
}

/// The fence a line opens or closes a code block with.
///
/// Leading spaces and tabs are allowed so fences inside list items are
/// recognized.
#[must_use]
pub fn parse_code_fence(line: &str) -> Option<CodeFence> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    let indent = index;
    if index >= bytes.len() {
        return None;
    }
    let marker_byte = bytes[index];
    let marker = match marker_byte {
        b'`' => FenceMarker::Backtick,
        b'~' => FenceMarker::Tilde,
        _ => return None,
    };
    let mut run = 0;
    while index < bytes.len() && bytes[index] == marker_byte {
        run += 1;
        index += 1;
    }
    if run < 3 {
        return None;
    }
    Some(CodeFence { marker, run, indent })
}

/// The first word of a fence's info string, which is the language, if it has one.
#[must_use]
pub fn code_fence_language(line: &str) -> &str {
    let Some(fence) = parse_code_fence(line) else {
        return "";
    };
    let info = line[fence.indent + fence.run..].trim_matches([' ', '\t']);
    let end = info
        .as_bytes()
        .iter()
        .position(|byte| is_space(*byte))
        .unwrap_or(info.len());
    &info[..end]
}

/// Whether a line closes a block opened by `open`.
///
/// The closing fence must use the same marker, run at least as long, and leave
/// nothing but whitespace after it.
#[must_use]
pub fn closes_code_fence(line: &str, open: CodeFence) -> bool {
    let Some(fence) = parse_code_fence(line) else {
        return false;
    };
    if fence.marker != open.marker || fence.run < open.run {
        return false;
    }
    is_blank_line(&line[fence.indent + fence.run..])
}

/// Strips up to `indent` leading spaces or tabs from a code line.
#[must_use]
pub fn strip_fence_indent(line: &str, indent: usize) -> &str {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && index < indent && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    &line[index..]
}

/// Whether a line begins with the indentation that makes it a code block.
#[must_use]
pub fn has_indented_code_prefix(line: &str) -> bool {
    let bytes = line.as_bytes();
    !bytes.is_empty() && (bytes[0] == b'\t' || (bytes.len() >= 4 && &bytes[..4] == b"    "))
}

/// The line without the indentation that made it a code block.
///
/// One tab or four spaces, and nothing else counts.
#[must_use]
pub fn deindent_code_line(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix('\t') {
        return Some(rest);
    }
    line.strip_prefix("    ")
}

/// The heading a line written with leading `#` is.
#[must_use]
pub fn parse_atx_heading(line: &str) -> Option<AtxHeading<'_>> {
    let bytes = line.as_bytes();
    let mut start = 0;
    while start < 3 && start < bytes.len() && bytes[start] == b' ' {
        start += 1;
    }
    let markers = bytes[start..].iter().take(6).take_while(|byte| **byte == b'#').count();
    let level = HeadingLevel::of(markers)?;
    let marker_end = start + markers;
    if bytes.get(marker_end) != Some(&b' ') {
        return None;
    }
    Some(AtxHeading {
        level,
        content: without_closing_hashes(&line[marker_end + 1..]),
    })
}

fn without_closing_hashes(content: &str) -> &str {
    let trimmed = content.trim_end_matches([' ', '\t']);
    let bytes = trimmed.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b'#' {
        end -= 1;
    }
    if end == bytes.len() {
        return content;
    }
    if end == 0 {
        return &trimmed[..0];
    }
    if !matches!(bytes[end - 1], b' ' | b'\t') {
        return content;
    }
    trimmed[..end].trim_end_matches([' ', '\t'])
}

/// The heading level a line of `=` or `-` under a paragraph makes it.
///
/// One character, repeated: a line mixing them underlines nothing.
#[must_use]
pub fn parse_setext_underline(line: &str) -> Option<HeadingLevel> {
    let mut level = None;
    for byte in line.bytes() {
        if is_space(byte) {
            continue;
        }
        let next = match byte {
            b'=' => HeadingLevel::One,
            b'-' => HeadingLevel::Two,
            _ => return None,
        };
        match level {
            Some(existing) if existing != next => return None,
            _ => level = Some(next),
        }
    }
    level
}

/// Whether a paragraph line could be the one a setext underline underlines.
///
/// Everything markdown reads as a block of its own is disqualified, because an
/// underline under a list is not a heading of that list.
#[must_use]
pub fn is_setext_candidate(line: &str) -> bool {
    let Some(first) = line.as_bytes().first() else {
        return false;
    };
    if is_space(*first) || *first == b':' {
        return false;
    }
    parse_atx_heading(line).is_none()
        && parse_blockquote(line).is_none()
        && parse_unordered_item(line).is_none()
        && parse_ordered_item(line).is_none()
        && parse_code_fence(line).is_none()
        && !is_pipe_line(line)
        && !is_horizontal_rule(line)
        && parse_setext_underline(line).is_none()
}

/// What a line beginning with `:` defines.
///
/// The marker has to be followed by something and then by something else: a
/// lone colon defines nothing, and neither does a colon with only spaces after
/// it.
#[must_use]
pub fn definition_body(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(':')?;
    let body = rest.trim_start_matches([' ', '\t']);
    if body.len() == rest.len() || body.is_empty() {
        return None;
    }
    Some(body)
}

/// The footnote a line beginning `[^label]:` defines.
#[must_use]
pub fn parse_footnote_definition(line: &str) -> Option<FootnoteDefinition<'_>> {
    let bytes = line.as_bytes();
    if bytes.len() < 6 || bytes[0] != b'[' || bytes[1] != b'^' {
        return None;
    }
    let close = 2 + bytes[2..].iter().position(|byte| *byte == b']')?;
    if close == 2 || bytes.get(close + 1) != Some(&b':') {
        return None;
    }
    let body = line[close + 2..].trim_start_matches([' ', '\t']);
    if body.is_empty() {
        return None;
    }
    Some(FootnoteDefinition {
        label: &line[2..close],
        body,
    })
}

/// What a line indented under a footnote definition adds to it.
#[must_use]
pub fn footnote_continuation_body(line: &str) -> Option<&str> {
    line.strip_prefix('\t').or_else(|| line.strip_prefix("  "))
}

/// The quote a line beginning with `>` is inside.
///
/// A marker that is not followed by a space is not a marker: `>>` quotes
/// nothing, and reading it as two levels would swallow a line the model meant
/// literally.
#[must_use]
pub fn parse_blockquote(line: &str) -> Option<Blockquote<'_>> {
    let bytes = line.as_bytes();
    let indent_end = bytes.iter().position(|byte| *byte != b' ')?;
    if bytes[indent_end] != b'>' {
        return None;
    }
    let indent = &line[..indent_end];
    let mut cursor = indent_end + 1;
    if cursor == bytes.len() {
        return Some(Blockquote {
            indent,
            depth: 1,
            content: &line[cursor..],
        });
    }
    if bytes[cursor] != b' ' {
        return None;
    }
    cursor += 1;

    let mut depth = 1;
    while cursor < bytes.len() && bytes[cursor] == b'>' {
        let after = cursor + 1;
        if after < bytes.len() && bytes[after] != b' ' {
            break;
        }
        depth += 1;
        cursor = after;
        if cursor == bytes.len() {
            break;
        }
        cursor += 1;
    }
    Some(Blockquote {
        indent,
        depth,
        content: &line[cursor..],
    })
}

/// Whether a line with no marker of its own carries on the quote above it.
///
/// A line that opens any block of its own starts something new instead, which
/// is what ends a quote without a blank line after it.
#[must_use]
pub fn is_lazy_blockquote_continuation(line: &str) -> bool {
    if line.bytes().all(is_space) {
        return false;
    }
    parse_blockquote(line).is_none()
        && parse_atx_heading(line).is_none()
        && parse_unordered_item(line).is_none()
        && parse_ordered_item(line).is_none()
        && parse_code_fence(left_trim(line)).is_none()
        && !is_pipe_line(line)
        && !is_horizontal_rule(line)
}

/// The bulleted item a line is.
#[must_use]
pub fn parse_unordered_item(line: &str) -> Option<UnorderedItem<'_>> {
    let bytes = line.as_bytes();
    let marker = bytes.iter().position(|byte| !is_space(*byte))?;
    if !matches!(bytes[marker], b'-' | b'*') || bytes.get(marker + 1) != Some(&b' ') {
        return None;
    }
    Some(UnorderedItem {
        indent: &line[..marker],
        content: &line[marker + 2..],
    })
}

/// The numbered item a line is.
#[must_use]
pub fn parse_ordered_item(line: &str) -> Option<OrderedItem<'_>> {
    let bytes = line.as_bytes();
    let indent_end = bytes.iter().position(|byte| !is_space(*byte)).unwrap_or(bytes.len());
    let digits = bytes[indent_end..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits > 9 {
        return None;
    }
    let stop = indent_end + digits;
    if !matches!(bytes.get(stop), Some(b'.' | b')')) || bytes.get(stop + 1) != Some(&b' ') {
        return None;
    }
    Some(OrderedItem {
        indent: &line[..indent_end],
        marker: &line[indent_end..=stop],
        content: &line[stop + 2..],
    })
}

/// The checkbox an item's own text opens with.
///
/// Asked of what a list item says, not of the line, because the bullet has
/// already been taken off by the time anything wants to know.
#[must_use]
pub fn parse_task_item(content: &str) -> Option<TaskItem<'_>> {
    let bytes = content.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    let completed = match bytes[1] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    if bytes.len() == 3 {
        return Some(TaskItem {
            completed,
            has_separator: false,
            content: &content[3..],
        });
    }
    if bytes[3] != b' ' {
        return None;
    }
    Some(TaskItem {
        completed,
        has_separator: true,
        content: &content[4..],
    })
}

/// Whether a line is a rule across the page.
///
/// Three or more of one character, and nothing but that character and spaces.
#[must_use]
pub fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = left_trim(line);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 3 || !matches!(bytes[0], b'-' | b'*' | b'_') {
        return false;
    }
    let rule = bytes[0];
    let mut count = 0;
    for byte in bytes {
        if *byte == rule {
            count += 1;
        } else if !is_space(*byte) {
            return false;
        }
    }
    count >= 3
}

/// Whether a line holds a pipe that was not escaped.
///
/// The one question that says a line might be part of a table. An escaped pipe
/// is a pipe the model wanted shown, not a column boundary.
#[must_use]
pub fn is_pipe_line(line: &str) -> bool {
    let trimmed = left_trim(line);
    trimmed
        .bytes()
        .enumerate()
        .any(|(index, byte)| byte == b'|' && !is_escaped_punctuation_at(trimmed, index))
}

/// Whether a line is the one under a table's header row.
fn is_separator_line(line: &str) -> bool {
    let trimmed = left_trim(line);
    if trimmed.is_empty() {
        return false;
    }
    let mut seen_dash = false;
    let mut seen_pipe = false;
    for byte in trimmed.bytes() {
        match byte {
            b'|' => seen_pipe = true,
            b'-' => seen_dash = true,
            b':' | b' ' | b'\t' => {}
            _ => return false,
        }
    }
    seen_dash && seen_pipe
}

/// Whether some lines are a table.
///
/// A header and the separator under it, which is the least a table can be. The
/// separator has to be the second line: a table that starts three lines down is
/// something else with a table inside it.
#[must_use]
pub fn is_table(text: &str) -> bool {
    let mut count = 0;
    let mut separated = false;
    for line in lines(text) {
        if count == 1 && is_separator_line(line) {
            separated = true;
        }
        count += 1;
    }
    count >= 2 && separated
}

#[cfg(test)]
mod tests;
