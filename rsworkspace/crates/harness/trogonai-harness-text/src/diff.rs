//! What changed between two versions of a file, and how it reads on a terminal.
//!
//! The two versions are bytes, not text. A file that is being edited may hold
//! anything, and refusing to diff one because it is not UTF-8 would leave the
//! tool that mutates it unable to say what it is about to do. So lines are
//! borrowed as bytes and become text only where they are escaped, which is the
//! same boundary the rest of this crate draws.

use core::fmt;
use core::fmt::Write as _;

use trogonai_harness_types::{
    CommittedFileContent, CommittedFileLine, CommittedFileLineKind, CommittedFilePresentation, ToolLifecycleId,
};

use crate::terminal::TerminalSafe;

/// Which side of the comparison a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineOp {
    /// The line is in both versions.
    Equal,
    /// The line is only in the new version.
    Add,
    /// The line is only in the old version.
    Remove,
}

/// The role a rendered row plays, which is what picks its color and its sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewOp {
    /// An unchanged line shown for orientation.
    Context,
    /// A line the change added.
    Addition,
    /// A line the change removed.
    Deletion,
    /// A stand-in for rows that were left out.
    Elision,
    /// A remark about the change rather than a line of it.
    Notice,
}

impl PreviewOp {
    /// The name this role answers to where a row's op is written out.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Addition => "addition",
            Self::Deletion => "deletion",
            Self::Elision => "elision",
            Self::Notice => "notice",
        }
    }
}

mod constants;
use constants::{
    CANONICAL_MAX_INDEXED_LINES, CANONICAL_MAX_MATRIX_CELLS, MAX_DISPLAY_LINES, MAX_RUN_ROWS, NO_CHANGES_NOTICE,
    NO_CONTENT_CHANGES_NOTICE, OSC_BELL, TRAILING_NEWLINE_ADDED_MARKER, TRAILING_NEWLINE_REMOVED_MARKER,
};
pub use constants::{
    CONTEXT_LINES, DIFF_BLOCK_END_PREFIX, DIFF_BLOCK_START_PREFIX, MAX_ENCODED_LABEL_BYTES, MAX_ENCODED_LINE_BYTES,
    MAX_ENCODED_PATH_BYTES, MAX_ENCODED_PREVIEW_BYTES, MAX_PREVIEW_LINES, MAX_REQUEST_PROJECTION_BYTES,
    REVIEW_CONTEXT_LINES,
};

/// One line of a computed diff, holding only the numbers its side has.
///
/// Here each case names the number its side has, so a row cannot claim a position in a file it
/// is missing from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLine<'t> {
    /// A line present in both versions, at possibly different positions.
    Equal {
        /// Where the line sits in the old version.
        old_num: Option<u32>,
        /// Where the line sits in the new version.
        new_num: Option<u32>,
        /// The line itself, without its newline.
        text: &'t [u8],
    },
    /// A line the new version has and the old one does not.
    Added {
        /// Where the line sits in the new version.
        new_num: Option<u32>,
        /// The line itself, without its newline.
        text: &'t [u8],
    },
    /// A line the old version had and the new one does not.
    Removed {
        /// Where the line sat in the old version.
        old_num: Option<u32>,
        /// The line itself, without its newline.
        text: &'t [u8],
    },
}

impl<'t> DiffLine<'t> {
    /// Which side the line came from.
    #[must_use]
    pub const fn op(&self) -> LineOp {
        match self {
            Self::Equal { .. } => LineOp::Equal,
            Self::Added { .. } => LineOp::Add,
            Self::Removed { .. } => LineOp::Remove,
        }
    }

    /// The role this line plays when rendered.
    #[must_use]
    pub const fn preview_op(&self) -> PreviewOp {
        match self {
            Self::Equal { .. } => PreviewOp::Context,
            Self::Added { .. } => PreviewOp::Addition,
            Self::Removed { .. } => PreviewOp::Deletion,
        }
    }

    /// Where the line sits in the old version, if it is in it at all.
    #[must_use]
    pub const fn old_num(&self) -> Option<u32> {
        match self {
            Self::Equal { old_num, .. } | Self::Removed { old_num, .. } => *old_num,
            Self::Added { .. } => None,
        }
    }

    /// Where the line sits in the new version, if it is in it at all.
    #[must_use]
    pub const fn new_num(&self) -> Option<u32> {
        match self {
            Self::Equal { new_num, .. } | Self::Added { new_num, .. } => *new_num,
            Self::Removed { .. } => None,
        }
    }

    /// The number a single-column gutter shows, preferring the new version.
    #[must_use]
    pub const fn display_num(&self) -> Option<u32> {
        match self.new_num() {
            Some(number) => Some(number),
            None => self.old_num(),
        }
    }

    /// The line itself, borrowed from whichever version it came from.
    #[must_use]
    pub const fn text(&self) -> &'t [u8] {
        match self {
            Self::Equal { text, .. } | Self::Added { text, .. } | Self::Removed { text, .. } => text,
        }
    }
}

/// How many lines a change adds and removes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Lines the new version has and the old one does not.
    pub additions: u32,
    /// Lines the old version had and the new one does not.
    pub deletions: u32,
}

impl Stats {
    /// Counts the changed lines of a computed diff.
    #[must_use]
    pub fn of(diff: &[DiffLine<'_>]) -> Self {
        let mut stats = Self::default();
        for line in diff {
            match line.op() {
                LineOp::Equal => {}
                LineOp::Add => stats.additions = stats.additions.saturating_add(1),
                LineOp::Remove => stats.deletions = stats.deletions.saturating_add(1),
            }
        }
        stats
    }
}

/// The escape sequences a rendered diff is painted with.
///
/// A marker accent is optional, and absent rather than empty: the renderer
/// reasserts the line color after an accent, so an accent that is present but
/// says nothing would emit that second sequence for no visible reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatStyles<'s> {
    added_fg: &'s str,
    removed_fg: &'s str,
    context_fg: &'s str,
    added_marker_fg: Option<&'s str>,
    removed_marker_fg: Option<&'s str>,
    reset: &'s str,
}

impl Default for FormatStyles<'_> {
    fn default() -> Self {
        Self {
            added_fg: "\x1b[38;5;252m",
            removed_fg: "\x1b[38;5;252m",
            context_fg: "\x1b[38;5;245m",
            added_marker_fg: None,
            removed_marker_fg: None,
            reset: "\x1b[0m",
        }
    }
}

impl<'s> FormatStyles<'s> {
    /// Replaces the three line colors.
    #[must_use]
    pub const fn with_line_colors(mut self, added: &'s str, removed: &'s str, context: &'s str) -> Self {
        self.added_fg = added;
        self.removed_fg = removed;
        self.context_fg = context;
        self
    }

    /// Accents the line number and sign of changed rows only.
    #[must_use]
    pub fn with_marker_accents(mut self, added: &'s str, removed: &'s str) -> Self {
        self.added_marker_fg = (!added.is_empty()).then_some(added);
        self.removed_marker_fg = (!removed.is_empty()).then_some(removed);
        self
    }

    /// Replaces the sequence that ends every row.
    #[must_use]
    pub const fn with_reset(mut self, reset: &'s str) -> Self {
        self.reset = reset;
        self
    }

    /// The color the whole row is painted in.
    #[must_use]
    pub const fn line_style(&self, op: PreviewOp) -> &'s str {
        match op {
            PreviewOp::Addition => self.added_fg,
            PreviewOp::Deletion => self.removed_fg,
            PreviewOp::Context | PreviewOp::Elision | PreviewOp::Notice => self.context_fg,
        }
    }

    /// The color the line number and sign are painted in, when it differs.
    #[must_use]
    pub const fn marker_accent(&self, op: PreviewOp) -> Option<&'s str> {
        match op {
            PreviewOp::Addition => self.added_marker_fg,
            PreviewOp::Deletion => self.removed_marker_fg,
            PreviewOp::Context | PreviewOp::Elision | PreviewOp::Notice => None,
        }
    }

    /// The sequence that ends every row.
    #[must_use]
    pub const fn reset(&self) -> &'s str {
        self.reset
    }
}

/// Which side gained or lost the final newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrailingNewline {
    /// The new version ends with a newline the old one did not have.
    Added,
    /// The old version ended with a newline the new one does not have.
    Removed,
}

impl TrailingNewline {
    /// The stand-in line that reports the change.
    pub(crate) const fn marker(self) -> &'static [u8] {
        match self {
            Self::Added => TRAILING_NEWLINE_ADDED_MARKER,
            Self::Removed => TRAILING_NEWLINE_REMOVED_MARKER,
        }
    }

    /// Whether the stand-in belongs to the old version's lines.
    pub(crate) const fn is_on_old_side(self) -> bool {
        matches!(self, Self::Removed)
    }

    /// The marker the given side shows, which for the other side is nothing.
    pub(crate) const fn marker_for_side(self, old_side: bool) -> Option<&'static [u8]> {
        if self.is_on_old_side() == old_side {
            Some(self.marker())
        } else {
            None
        }
    }
}

/// Whether the two versions disagree about the final newline.
///
/// An empty version is not a disagreement: a file with no bytes has no final
/// newline to have lost, and reporting one would double-count a creation or a
/// truncation that every other line already shows.
pub(crate) fn trailing_newline_change(old_text: &[u8], new_text: &[u8]) -> Option<TrailingNewline> {
    if old_text.is_empty() || new_text.is_empty() {
        return None;
    }
    let old_ends_with_newline = old_text.ends_with(b"\n");
    if old_ends_with_newline == new_text.ends_with(b"\n") {
        return None;
    }
    Some(if old_ends_with_newline {
        TrailingNewline::Removed
    } else {
        TrailingNewline::Added
    })
}

/// One line of a file, with the number it has in that file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextLine<'t> {
    pub(crate) number: usize,
    pub(crate) text: &'t [u8],
}

/// The bytes that hold lines, which is everything but a final newline.
fn line_body(text: &[u8]) -> Option<&[u8]> {
    if text.is_empty() {
        return None;
    }
    Some(text.strip_suffix(b"\n").unwrap_or(text))
}

/// The lines of `text` in file order, numbered from one.
///
/// Lazy on purpose. The fallback preview runs on files too large to diff, and
/// the whole point of it is to touch a bounded number of lines rather than to
/// index every line first.
pub(crate) fn forward_lines(text: &[u8]) -> impl Iterator<Item = TextLine<'_>> {
    line_body(text)
        .into_iter()
        .flat_map(|body| body.split(|byte| *byte == b'\n'))
        .enumerate()
        .map(|(index, text)| TextLine {
            number: index + 1,
            text,
        })
}

/// The lines of `text` last to first, numbered down from `line_count`.
pub(crate) fn reverse_lines(text: &[u8], line_count: usize) -> impl Iterator<Item = TextLine<'_>> {
    line_body(text)
        .into_iter()
        .flat_map(|body| body.rsplit(|byte| *byte == b'\n'))
        .enumerate()
        .map(move |(index, text)| TextLine {
            number: line_count.saturating_sub(index),
            text,
        })
}

/// How many lines `text` holds, without materializing them.
#[must_use]
pub(crate) fn count_text_lines(text: &[u8]) -> usize {
    if text.is_empty() {
        return 0;
    }
    let newlines = text.iter().filter(|byte| **byte == b'\n').count();
    if text.ends_with(b"\n") { newlines } else { newlines + 1 }
}

/// The line-level difference between two versions of a file.
///
/// The rows are borrowed from the inputs, in file order, with equal lines
/// carrying both numbers and changed lines carrying only their own. A line
/// number past what a `u32` holds is reported as absent, matching how the
/// reference projects out-of-range numbers elsewhere in the same file.
///
/// The cost is one `u32` per pair of lines. Callers holding a file of unknown
/// size want [`build_bounded_preview`], which decides whether that matrix is
/// affordable before allocating it.
#[must_use]
pub fn compute<'t>(old_text: &'t [u8], new_text: &'t [u8]) -> Vec<DiffLine<'t>> {
    let mut old_lines: Vec<&[u8]> = forward_lines(old_text).map(|line| line.text).collect();
    let mut new_lines: Vec<&[u8]> = forward_lines(new_text).map(|line| line.text).collect();
    if let Some(change) = trailing_newline_change(old_text, new_text) {
        if change.is_on_old_side() {
            old_lines.push(change.marker());
        } else {
            new_lines.push(change.marker());
        }
    }

    let old_len = old_lines.len();
    let new_len = new_lines.len();
    let stride = new_len + 1;
    let mut table = vec![0u32; (old_len + 1) * stride];

    for old_index in 1..=old_len {
        for new_index in 1..=new_len {
            table[old_index * stride + new_index] = if old_lines[old_index - 1] == new_lines[new_index - 1] {
                table[(old_index - 1) * stride + new_index - 1] + 1
            } else {
                let left = table[old_index * stride + new_index - 1];
                let up = table[(old_index - 1) * stride + new_index];
                left.max(up)
            };
        }
    }

    let mut result = Vec::new();
    let mut old_cursor = old_len;
    let mut new_cursor = new_len;
    while old_cursor > 0 || new_cursor > 0 {
        let equal = old_cursor > 0 && new_cursor > 0 && old_lines[old_cursor - 1] == new_lines[new_cursor - 1];
        if equal {
            result.push(DiffLine::Equal {
                old_num: line_number(old_cursor),
                new_num: line_number(new_cursor),
                text: old_lines[old_cursor - 1],
            });
            old_cursor -= 1;
            new_cursor -= 1;
        } else if new_cursor > 0
            && (old_cursor == 0
                || table[old_cursor * stride + new_cursor - 1] >= table[(old_cursor - 1) * stride + new_cursor])
        {
            result.push(DiffLine::Added {
                new_num: line_number(new_cursor),
                text: new_lines[new_cursor - 1],
            });
            new_cursor -= 1;
        } else {
            result.push(DiffLine::Removed {
                old_num: line_number(old_cursor),
                text: old_lines[old_cursor - 1],
            });
            old_cursor -= 1;
        }
    }

    result.reverse();
    result
}

pub(crate) fn line_number(number: usize) -> Option<u32> {
    u32::try_from(number).ok()
}

/// Renders a computed diff as colored rows, with context and elisions.
///
/// Only changed lines and the [`CONTEXT_LINES`] around them appear. A gap
/// between two hunks becomes one elision row, and the whole rendering stops
/// after six rows with a final elision, so a large change cannot fill a screen.
///
/// The rows are the file's own bytes: this is the unescaped rendering, for a
/// caller that already knows what it is holding. The escaped one is
/// [`build_bounded_preview`].
#[must_use]
pub fn format_unified(diff: &[DiffLine<'_>], styles: &FormatStyles<'_>) -> Vec<u8> {
    let mut include = vec![false; diff.len()];
    for (index, line) in diff.iter().enumerate() {
        if line.op() == LineOp::Equal {
            continue;
        }
        let start = index.saturating_sub(CONTEXT_LINES);
        let end = (index + CONTEXT_LINES + 1).min(diff.len());
        include[start..end].fill(true);
    }

    let mut max_num: u32 = 1;
    for line in diff
        .iter()
        .zip(include.iter())
        .filter_map(|(line, included)| included.then_some(line))
    {
        max_num = max_num.max(line.display_num().unwrap_or(0));
    }
    let gutter = decimal_digits(max_num);

    let mut out = Vec::new();
    let mut previous_included = false;
    let mut emitted_any = false;
    let mut emitted_lines: usize = 0;
    for (index, line) in diff.iter().enumerate() {
        if !include[index] {
            previous_included = false;
            continue;
        }
        if emitted_lines >= MAX_DISPLAY_LINES {
            append_elision_row(&mut out, gutter, styles);
            break;
        }
        if !previous_included && emitted_any {
            append_elision_row(&mut out, gutter, styles);
        }

        append_render_row(
            &mut out,
            &RenderRow {
                op: line.preview_op(),
                line_number: line.display_num(),
                gutter_width: gutter,
                text: line.text(),
            },
            styles,
        );

        previous_included = true;
        emitted_any = true;
        emitted_lines += 1;
    }

    out
}

/// One row on its way to a terminal, whatever produced it.
pub(crate) struct RenderRow<'t> {
    pub(crate) op: PreviewOp,
    pub(crate) line_number: Option<u32>,
    pub(crate) gutter_width: usize,
    pub(crate) text: &'t [u8],
}

pub(crate) fn append_render_row(out: &mut Vec<u8>, row: &RenderRow<'_>, styles: &FormatStyles<'_>) {
    let line_style = styles.line_style(row.op);
    let accent = styles.marker_accent(row.op);

    out.extend_from_slice(line_style.as_bytes());
    out.extend_from_slice("  │ ".as_bytes());
    if let Some(accent) = accent {
        out.extend_from_slice(accent.as_bytes());
    }
    append_line_number(out, row.line_number, row.gutter_width);
    out.push(b' ');
    out.push(line_sign(row.op));
    if accent.is_some() {
        out.extend_from_slice(line_style.as_bytes());
    }
    out.push(b' ');
    let text = row.text.strip_suffix(b"\r").unwrap_or(row.text);
    for (index, part) in text.split(|byte| *byte == b'\t').enumerate() {
        if index > 0 {
            out.push(b'\t');
        }
        out.extend_from_slice(TerminalSafe::encode(part, usize::MAX).as_str().as_bytes());
    }
    out.extend_from_slice(styles.reset().as_bytes());
    out.push(b'\n');
}

pub(crate) fn append_elision_row(out: &mut Vec<u8>, gutter_width: usize, styles: &FormatStyles<'_>) {
    append_render_row(
        out,
        &RenderRow {
            op: PreviewOp::Elision,
            line_number: None,
            gutter_width,
            text: "⋯".as_bytes(),
        },
        styles,
    );
}

pub(crate) const fn line_sign(op: PreviewOp) -> u8 {
    match op {
        PreviewOp::Addition => b'+',
        PreviewOp::Deletion => b'-',
        PreviewOp::Context | PreviewOp::Elision | PreviewOp::Notice => b' ',
    }
}

fn append_line_number(out: &mut Vec<u8>, line_number: Option<u32>, width: usize) {
    let number = line_number.map(|value| value.to_string());
    let rendered = number.as_deref().unwrap_or("");
    for _ in 0..width.saturating_sub(rendered.len()) {
        out.push(b' ');
    }
    out.extend_from_slice(rendered.as_bytes());
}

pub(crate) const fn decimal_digits(value: u32) -> usize {
    let mut remaining = value;
    let mut digits: usize = 1;
    while remaining >= 10 {
        remaining /= 10;
        digits += 1;
    }
    digits
}

/// One row of a preview, holding only the numbers its role allows.
///
/// Validation then has to rule out the combinations the struct permits and the stages do not
/// produce: an addition with an old line number, an elision with any number at all. Here the
/// role is the variant, so those rows cannot be built, and what is left to check is only
/// whether a number that must be there is.
///
/// The text parameter is what the three stages differ in: bytes borrowed from a
/// file while rows are being selected, and an escaped [`String`] once they have
/// been.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRow<T> {
    /// An unchanged line, shown for orientation.
    Context {
        /// Where the line sits in the old version.
        old_line: Option<u32>,
        /// Where the line sits in the new version.
        new_line: Option<u32>,
        /// The line itself.
        text: T,
    },
    /// A line the change added.
    Addition {
        /// Where the line sits in the new version.
        new_line: Option<u32>,
        /// The line itself.
        text: T,
    },
    /// A line the change removed.
    Deletion {
        /// Where the line sat in the old version.
        old_line: Option<u32>,
        /// The line itself.
        text: T,
    },
    /// A stand-in for the rows that did not fit.
    Elision {
        /// What the stand-in says.
        text: T,
    },
    /// A remark about the change rather than a line of it.
    Notice {
        /// What the remark says.
        text: T,
    },
}

impl<T> PreviewRow<T> {
    /// The role this row plays.
    #[must_use]
    pub const fn op(&self) -> PreviewOp {
        match self {
            Self::Context { .. } => PreviewOp::Context,
            Self::Addition { .. } => PreviewOp::Addition,
            Self::Deletion { .. } => PreviewOp::Deletion,
            Self::Elision { .. } => PreviewOp::Elision,
            Self::Notice { .. } => PreviewOp::Notice,
        }
    }

    /// Where the line sits in the old version, if its role has a place there.
    #[must_use]
    pub const fn old_line(&self) -> Option<u32> {
        match self {
            Self::Context { old_line, .. } | Self::Deletion { old_line, .. } => *old_line,
            Self::Addition { .. } | Self::Elision { .. } | Self::Notice { .. } => None,
        }
    }

    /// Where the line sits in the new version, if its role has a place there.
    #[must_use]
    pub const fn new_line(&self) -> Option<u32> {
        match self {
            Self::Context { new_line, .. } | Self::Addition { new_line, .. } => *new_line,
            Self::Deletion { .. } | Self::Elision { .. } | Self::Notice { .. } => None,
        }
    }

    /// The row's own text, whatever it is held as.
    pub const fn content(&self) -> &T {
        match self {
            Self::Context { text, .. }
            | Self::Addition { text, .. }
            | Self::Deletion { text, .. }
            | Self::Elision { text }
            | Self::Notice { text } => text,
        }
    }

    /// The same row with its text replaced, which is what escaping produces.
    #[must_use]
    pub fn with_text<U>(&self, text: U) -> PreviewRow<U> {
        match self {
            Self::Context { old_line, new_line, .. } => PreviewRow::Context {
                old_line: *old_line,
                new_line: *new_line,
                text,
            },
            Self::Addition { new_line, .. } => PreviewRow::Addition {
                new_line: *new_line,
                text,
            },
            Self::Deletion { old_line, .. } => PreviewRow::Deletion {
                old_line: *old_line,
                text,
            },
            Self::Elision { .. } => PreviewRow::Elision { text },
            Self::Notice { .. } => PreviewRow::Notice { text },
        }
    }
}

impl<T: AsRef<[u8]>> PreviewRow<T> {
    /// The row's text as bytes.
    pub fn bytes(&self) -> &[u8] {
        self.content().as_ref()
    }
}

impl<T: AsRef<str>> PreviewRow<T> {
    /// The row's text, which an escaped row always is.
    pub fn text(&self) -> &str {
        self.content().as_ref()
    }
}

/// A preview row while it is still borrowed from the file it came from.
pub type SelectedLine<'t> = PreviewRow<&'t [u8]>;

/// A preview row that has been escaped and now owns its text.
pub type ProjectedLine = PreviewRow<String>;

/// A preview row as it is persisted and read back.
pub type PreviewLine<'t> = PreviewRow<&'t str>;

/// A ceiling that cannot be honored, either zero or above the canonical one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a preview ceiling is either zero or larger than the encoding allows")]
pub struct InvalidPreviewOptionsError;

/// The ceilings a bounded preview is built under.
///
/// Here a value of this type is valid because it was constructed, so the functions below take
/// the ceilings rather than the question of whether they are usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewOptions {
    max_lines: usize,
    max_indexed_lines: usize,
    max_matrix_cells: usize,
    max_encoded_line_bytes: usize,
    max_encoded_preview_bytes: usize,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            max_lines: MAX_PREVIEW_LINES,
            max_indexed_lines: CANONICAL_MAX_INDEXED_LINES,
            max_matrix_cells: CANONICAL_MAX_MATRIX_CELLS,
            max_encoded_line_bytes: MAX_ENCODED_LINE_BYTES,
            max_encoded_preview_bytes: MAX_ENCODED_PREVIEW_BYTES,
        }
    }
}

impl PreviewOptions {
    fn validated(self) -> Result<Self, InvalidPreviewOptionsError> {
        let within = |value: usize, ceiling: usize| value != 0 && value <= ceiling;
        if within(self.max_lines, MAX_PREVIEW_LINES)
            && within(self.max_indexed_lines, CANONICAL_MAX_INDEXED_LINES)
            && within(self.max_matrix_cells, CANONICAL_MAX_MATRIX_CELLS)
            && within(self.max_encoded_line_bytes, MAX_ENCODED_LINE_BYTES)
            && within(self.max_encoded_preview_bytes, MAX_ENCODED_PREVIEW_BYTES)
        {
            Ok(self)
        } else {
            Err(InvalidPreviewOptionsError)
        }
    }

    /// Narrows how many rows the preview may hold.
    pub fn with_max_lines(mut self, max_lines: usize) -> Result<Self, InvalidPreviewOptionsError> {
        self.max_lines = max_lines;
        self.validated()
    }

    /// Narrows how large a file the line-level diff will be attempted on.
    pub fn with_computation_bounds(
        mut self,
        max_indexed_lines: usize,
        max_matrix_cells: usize,
    ) -> Result<Self, InvalidPreviewOptionsError> {
        self.max_indexed_lines = max_indexed_lines;
        self.max_matrix_cells = max_matrix_cells;
        self.validated()
    }

    /// Narrows how many escaped bytes one row and the whole preview may take.
    pub fn with_encoded_budgets(
        mut self,
        max_encoded_line_bytes: usize,
        max_encoded_preview_bytes: usize,
    ) -> Result<Self, InvalidPreviewOptionsError> {
        self.max_encoded_line_bytes = max_encoded_line_bytes;
        self.max_encoded_preview_bytes = max_encoded_preview_bytes;
        self.validated()
    }

    /// How many rows the preview may hold, elision included.
    #[must_use]
    pub const fn max_lines(&self) -> usize {
        self.max_lines
    }

    /// How many lines both files may hold together before the fallback is used.
    #[must_use]
    pub const fn max_indexed_lines(&self) -> usize {
        self.max_indexed_lines
    }

    /// How large the comparison matrix may get before the fallback is used.
    #[must_use]
    pub const fn max_matrix_cells(&self) -> usize {
        self.max_matrix_cells
    }

    /// How many escaped bytes one row may take.
    #[must_use]
    pub const fn max_encoded_line_bytes(&self) -> usize {
        self.max_encoded_line_bytes
    }

    /// How many escaped bytes every row together may take.
    #[must_use]
    pub const fn max_encoded_preview_bytes(&self) -> usize {
        self.max_encoded_preview_bytes
    }
}

/// Two files holding more lines together than an index can count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the files hold more lines than can be counted")]
pub struct ArithmeticOverflowError;

/// Why a bounded preview could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BoundedPreviewError {
    /// The two files hold more lines together than an index can count.
    #[error(transparent)]
    Overflow(#[from] ArithmeticOverflowError),
    /// More rows were selected than the preview may hold.
    #[error("the selection produced more rows than the preview holds")]
    BudgetExceeded,
}

fn checked_add(left: usize, right: usize) -> Result<usize, ArithmeticOverflowError> {
    left.checked_add(right).ok_or(ArithmeticOverflowError)
}

fn checked_mul(left: usize, right: usize) -> Result<usize, ArithmeticOverflowError> {
    left.checked_mul(right).ok_or(ArithmeticOverflowError)
}

/// A bounded number of escaped rows standing for a whole file change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedDiffProjection {
    lines: Vec<ProjectedLine>,
    additions: usize,
    deletions: usize,
    truncated: bool,
}

impl BoundedDiffProjection {
    /// The rows, already escaped and within the byte budgets.
    #[must_use]
    pub fn lines(&self) -> &[ProjectedLine] {
        &self.lines
    }

    /// How many lines the whole change adds, not how many of them are shown.
    #[must_use]
    pub const fn additions(&self) -> usize {
        self.additions
    }

    /// How many lines the whole change removes, not how many of them are shown.
    #[must_use]
    pub const fn deletions(&self) -> usize {
        self.deletions
    }

    /// Whether rows or bytes were left out.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// A bounded, escaped preview of the change from `old_text` to `new_text`.
///
/// The line-level diff is used when the comparison matrix fits the ceilings in
/// `options`. When it does not, the change is described by the lines that fall
/// outside the files' common prefix and suffix, which costs one pass and no
/// matrix. Either way the result holds at most `options.max_lines()` rows and
/// says whether anything was left out.
pub fn build_bounded_preview(
    old_text: &[u8],
    new_text: &[u8],
    options: &PreviewOptions,
) -> Result<BoundedDiffProjection, BoundedPreviewError> {
    let change = trailing_newline_change(old_text, new_text);
    let old_marker = change.and_then(|change| change.marker_for_side(true));
    let new_marker = change.and_then(|change| change.marker_for_side(false));
    let old_line_count = checked_add(count_text_lines(old_text), usize::from(old_marker.is_some()))?;
    let new_line_count = checked_add(count_text_lines(new_text), usize::from(new_marker.is_some()))?;

    if preview_uses_compute(old_line_count, new_line_count, options)? {
        return build_computed_preview(old_text, new_text, options);
    }
    build_fallback_preview(old_text, new_text, old_marker, new_marker, options)
}

fn preview_uses_compute(
    old_line_count: usize,
    new_line_count: usize,
    options: &PreviewOptions,
) -> Result<bool, ArithmeticOverflowError> {
    if checked_add(old_line_count, new_line_count)? > options.max_indexed_lines() {
        return Ok(false);
    }
    let cells = checked_mul(checked_add(old_line_count, 1)?, checked_add(new_line_count, 1)?)?;
    Ok(cells <= options.max_matrix_cells())
}

fn build_computed_preview(
    old_text: &[u8],
    new_text: &[u8],
    options: &PreviewOptions,
) -> Result<BoundedDiffProjection, BoundedPreviewError> {
    let full_diff = compute(old_text, new_text);

    let mut additions: usize = 0;
    let mut deletions: usize = 0;
    for line in &full_diff {
        match line.op() {
            LineOp::Equal => {}
            LineOp::Add => additions = checked_add(additions, 1)?,
            LineOp::Remove => deletions = checked_add(deletions, 1)?,
        }
    }
    let total_changed = checked_add(additions, deletions)?;

    let selection = select_computed_lines(&full_diff, total_changed, options.max_lines());
    materialize_projection(&selection.rows, additions, deletions, selection.truncated, options)
}

struct ComputedSelection<'t> {
    rows: Vec<SelectedLine<'t>>,
    truncated: bool,
}

fn select_computed_lines<'t>(
    full_diff: &[DiffLine<'t>],
    total_changed: usize,
    max_lines: usize,
) -> ComputedSelection<'t> {
    let no_changes = || ComputedSelection {
        rows: vec![PreviewRow::Notice {
            text: NO_CHANGES_NOTICE,
        }],
        truncated: false,
    };
    if total_changed == 0 {
        return no_changes();
    }
    if total_changed > max_lines {
        let mut selection = Selection::new(SelectionPlan::new(total_changed, max_lines));
        for line in full_diff {
            if let Some(row) = changed_row(line) {
                selection.offer(row);
            }
        }
        return ComputedSelection {
            rows: selection.into_rows(),
            truncated: true,
        };
    }

    let mut first_changed: Option<usize> = None;
    let mut last_changed: usize = 0;
    let mut hunk_count: usize = 0;
    let mut in_hunk = false;
    for (index, line) in full_diff.iter().enumerate() {
        if line.op() == LineOp::Equal {
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            hunk_count += 1;
            in_hunk = true;
        }
        if first_changed.is_none() {
            first_changed = Some(index);
        }
        last_changed = index;
    }
    let Some(first) = first_changed else {
        return no_changes();
    };

    let before = (first > 0 && full_diff[first - 1].op() == LineOp::Equal).then(|| first - 1);
    let after = (last_changed + 1 < full_diff.len() && full_diff[last_changed + 1].op() == LineOp::Equal)
        .then_some(last_changed + 1);
    let context_slots = max_lines.saturating_sub(total_changed);
    let one_hunk = hunk_count == 1;
    let include_both = one_hunk && before.is_some() && after.is_some() && context_slots >= 2;
    let include_before = include_both || (one_hunk && before.is_some() && after.is_none() && context_slots >= 1);
    let include_after = include_both || (one_hunk && before.is_none() && after.is_some() && context_slots >= 1);

    let mut rows = Vec::new();
    if let Some(index) = before.filter(|_| include_before) {
        rows.extend(context_row(&full_diff[index]));
    }
    rows.extend(full_diff.iter().filter_map(changed_row));
    if let Some(index) = after.filter(|_| include_after) {
        rows.extend(context_row(&full_diff[index]));
    }
    ComputedSelection { rows, truncated: false }
}

fn changed_row<'t>(line: &DiffLine<'t>) -> Option<SelectedLine<'t>> {
    match *line {
        DiffLine::Equal { .. } => None,
        DiffLine::Added { new_num, text } => Some(PreviewRow::Addition {
            new_line: new_num,
            text,
        }),
        DiffLine::Removed { old_num, text } => Some(PreviewRow::Deletion {
            old_line: old_num,
            text,
        }),
    }
}

fn context_row<'t>(line: &DiffLine<'t>) -> Option<SelectedLine<'t>> {
    match *line {
        DiffLine::Equal { old_num, new_num, text } => Some(PreviewRow::Context {
            old_line: old_num,
            new_line: new_num,
            text,
        }),
        DiffLine::Added { .. } | DiffLine::Removed { .. } => None,
    }
}

fn build_fallback_preview<'t>(
    old_text: &'t [u8],
    new_text: &'t [u8],
    old_marker: Option<&'t [u8]>,
    new_marker: Option<&'t [u8]>,
    options: &PreviewOptions,
) -> Result<BoundedDiffProjection, BoundedPreviewError> {
    let old_normal_count = count_text_lines(old_text);
    let new_normal_count = count_text_lines(new_text);
    let comparable_count = old_normal_count.min(new_normal_count);

    let mut prefix_count: usize = 0;
    let mut old_forward = forward_lines(old_text);
    let mut new_forward = forward_lines(new_text);
    while prefix_count < comparable_count {
        match (old_forward.next(), new_forward.next()) {
            (Some(old_line), Some(new_line)) if old_line.text == new_line.text => prefix_count += 1,
            _ => break,
        }
    }

    let mut suffix_count: usize = 0;
    let mut old_reverse = reverse_lines(old_text, old_normal_count);
    let mut new_reverse = reverse_lines(new_text, new_normal_count);
    while prefix_count + suffix_count < comparable_count {
        match (old_reverse.next(), new_reverse.next()) {
            (Some(old_line), Some(new_line)) if old_line.text == new_line.text => suffix_count += 1,
            _ => break,
        }
    }

    let old_middle_count = old_normal_count - prefix_count - suffix_count;
    let new_middle_count = new_normal_count - prefix_count - suffix_count;
    let deletions = checked_add(old_middle_count, usize::from(old_marker.is_some()))?;
    let additions = checked_add(new_middle_count, usize::from(new_marker.is_some()))?;
    let total_changed = checked_add(additions, deletions)?;
    let plan = SelectionPlan::new(total_changed, options.max_lines());
    let mut selection = Selection::new(plan);

    for line in forward_lines(old_text).skip(prefix_count).take(old_middle_count) {
        selection.offer(PreviewRow::Deletion {
            old_line: line_number(line.number),
            text: line.text,
        });
    }
    for line in forward_lines(new_text).skip(prefix_count).take(new_middle_count) {
        selection.offer(PreviewRow::Addition {
            new_line: line_number(line.number),
            text: line.text,
        });
    }
    if let Some(marker) = old_marker {
        selection.offer(PreviewRow::Deletion {
            old_line: line_number(checked_add(old_normal_count, 1)?),
            text: marker,
        });
    }
    if let Some(marker) = new_marker {
        selection.offer(PreviewRow::Addition {
            new_line: line_number(checked_add(new_normal_count, 1)?),
            text: marker,
        });
    }

    materialize_projection(&selection.into_rows(), additions, deletions, plan.truncated, options)
}

/// Which of the changed rows a preview keeps when they do not all fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectionPlan {
    total_changed: usize,
    output_count: usize,
    head_count: usize,
    tail_count: usize,
    truncated: bool,
}

impl SelectionPlan {
    fn new(total_changed: usize, max_lines: usize) -> Self {
        if total_changed == 0 {
            return Self {
                total_changed,
                output_count: 1,
                head_count: 0,
                tail_count: 0,
                truncated: false,
            };
        }
        if total_changed <= max_lines {
            return Self {
                total_changed,
                output_count: total_changed,
                head_count: total_changed,
                tail_count: 0,
                truncated: false,
            };
        }

        let retained_lines = max_lines - 1;
        let head_count = retained_lines.div_ceil(2);
        Self {
            total_changed,
            output_count: max_lines,
            head_count,
            tail_count: retained_lines - head_count,
            truncated: true,
        }
    }

    /// Where the nth changed row lands, or nothing when it is one of the omitted.
    fn slot(&self, ordinal: usize) -> Option<usize> {
        if !self.truncated || ordinal < self.head_count {
            return Some(ordinal);
        }
        let tail_start = self.total_changed.saturating_sub(self.tail_count);
        if ordinal >= tail_start {
            return Some(self.head_count + 1 + ordinal - tail_start);
        }
        None
    }
}

/// The rows a preview keeps, filled in the order the changed rows arrive.
///
/// Counting here instead means a caller cannot offer a row under the wrong ordinal.
struct Selection<'t> {
    plan: SelectionPlan,
    rows: [Option<SelectedLine<'t>>; MAX_PREVIEW_LINES],
    ordinal: usize,
}

impl<'t> Selection<'t> {
    fn new(plan: SelectionPlan) -> Self {
        let mut rows = [None; MAX_PREVIEW_LINES];
        if plan.total_changed == 0 {
            rows[0] = Some(PreviewRow::Notice {
                text: NO_CHANGES_NOTICE,
            });
        } else if plan.truncated && plan.head_count < MAX_PREVIEW_LINES {
            rows[plan.head_count] = Some(PreviewRow::Elision { text: b"" });
        }
        Self { plan, rows, ordinal: 0 }
    }

    fn offer(&mut self, row: SelectedLine<'t>) {
        if let Some(cell) = self.plan.slot(self.ordinal).and_then(|slot| self.rows.get_mut(slot)) {
            *cell = Some(row);
        }
        self.ordinal += 1;
    }

    fn into_rows(self) -> Vec<SelectedLine<'t>> {
        self.rows.into_iter().take(self.plan.output_count).flatten().collect()
    }
}

fn materialize_projection(
    selected: &[SelectedLine<'_>],
    additions: usize,
    deletions: usize,
    initially_truncated: bool,
    options: &PreviewOptions,
) -> Result<BoundedDiffProjection, BoundedPreviewError> {
    if selected.len() > options.max_lines() {
        return Err(BoundedPreviewError::BudgetExceeded);
    }

    let retained = |op: PreviewOp| selected.iter().filter(|row| row.op() == op).count();
    let omitted_additions = additions.saturating_sub(retained(PreviewOp::Addition));
    let omitted_deletions = deletions.saturating_sub(retained(PreviewOp::Deletion));

    let mut lines = Vec::with_capacity(selected.len());
    let mut encoded_bytes: usize = 0;
    let mut truncated = initially_truncated;
    for row in selected {
        let remaining = options.max_encoded_preview_bytes().saturating_sub(encoded_bytes);
        let row_limit = options.max_encoded_line_bytes().min(remaining);
        let elision_text = matches!(row, PreviewRow::Elision { .. })
            .then(|| format_elision_text(omitted_additions, omitted_deletions));
        let source_text = elision_text.as_deref().map_or_else(|| row.bytes(), str::as_bytes);

        let encoded = TerminalSafe::encode(source_text, row_limit);
        truncated = truncated || encoded.was_truncated();
        encoded_bytes = encoded_bytes.saturating_add(encoded.as_str().len());
        lines.push(row.with_text(encoded.into_string()));
    }

    Ok(BoundedDiffProjection {
        lines,
        additions,
        deletions,
        truncated,
    })
}

/// What an elision row says about the rows it stands for.
fn format_elision_text(omitted_additions: usize, omitted_deletions: usize) -> String {
    if omitted_additions > 0 && omitted_deletions > 0 {
        format!("⋯ +{omitted_additions} -{omitted_deletions} omitted")
    } else if omitted_additions > 0 {
        format!("⋯ +{omitted_additions} omitted")
    } else {
        format!("⋯ -{omitted_deletions} omitted")
    }
}

/// Why a preview cannot be shown or persisted as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PreviewValidationError {
    /// More rows than a preview holds.
    #[error("a preview holds at most {MAX_PREVIEW_LINES} rows")]
    TooManyLines,
    /// A path longer than the encoding allows.
    #[error("the path is longer than {MAX_ENCODED_PATH_BYTES} bytes")]
    PathTooLong,
    /// A path that is empty, or whose basename does not start within it.
    #[error("the path and the offset of its last component disagree")]
    InvalidPathMetadata,
    /// A row longer than the encoding allows.
    #[error("a row is longer than {MAX_ENCODED_LINE_BYTES} bytes")]
    LineTooLong,
    /// Rows that are within their own budget but not within the preview's.
    #[error("the rows are longer together than {MAX_ENCODED_PREVIEW_BYTES} bytes")]
    PreviewTooLarge,
    /// A row whose line numbers or role disagree with the change it describes.
    #[error("a row's line numbers do not describe the change it belongs to")]
    InvalidLineNumbers,
    /// A path or row that still holds bytes a terminal would act on.
    #[error("a preview path or row is not escaped for the terminal")]
    NotTerminalSafe,
}

/// A path, and where its last component begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewPath<T> {
    path: T,
    basename_start: usize,
    source_truncated: bool,
}

impl<T: AsRef<str>> PreviewPath<T> {
    /// A path with the offset of its last component, if the two agree.
    pub fn new(path: T, basename_start: usize, source_truncated: bool) -> Result<Self, PreviewValidationError> {
        let text = path.as_ref();
        if text.len() > MAX_ENCODED_PATH_BYTES {
            return Err(PreviewValidationError::PathTooLong);
        }
        if text.is_empty() || basename_start >= text.len() || !text.is_char_boundary(basename_start) {
            return Err(PreviewValidationError::InvalidPathMetadata);
        }
        // A preview is printed as it stands, including one read back from disk.
        if !crate::terminal::is_terminal_safe(text.as_bytes()) {
            return Err(PreviewValidationError::NotTerminalSafe);
        }
        Ok(Self {
            path,
            basename_start,
            source_truncated,
        })
    }

    /// The whole path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.path.as_ref()
    }

    /// Where the last component begins.
    #[must_use]
    pub const fn basename_start(&self) -> usize {
        self.basename_start
    }

    /// Whether the path itself was shortened before it got here.
    #[must_use]
    pub const fn source_truncated(&self) -> bool {
        self.source_truncated
    }
}

/// How much a change did, and whether the preview shows all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreviewSummary {
    /// How many lines the whole change adds.
    pub additions: usize,
    /// How many lines the whole change removes.
    pub deletions: usize,
    /// Whether rows or bytes were left out of the preview.
    pub truncated: bool,
}

/// A preview of one file's change, checked against what a preview may say.
///
/// Here the check is the constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChangePreview<T> {
    path: PreviewPath<T>,
    lines: Vec<PreviewRow<T>>,
    summary: PreviewSummary,
}

impl<T: AsRef<str>> FileChangePreview<T> {
    /// A preview whose rows agree with the change they describe.
    pub fn new(
        path: PreviewPath<T>,
        lines: Vec<PreviewRow<T>>,
        summary: PreviewSummary,
    ) -> Result<Self, PreviewValidationError> {
        if lines.len() > MAX_PREVIEW_LINES {
            return Err(PreviewValidationError::TooManyLines);
        }

        let mut encoded_bytes: usize = 0;
        let mut addition_rows: usize = 0;
        let mut deletion_rows: usize = 0;
        let mut elision_rows: usize = 0;
        let mut notice_rows: usize = 0;
        for line in &lines {
            if line.text().len() > MAX_ENCODED_LINE_BYTES {
                return Err(PreviewValidationError::LineTooLong);
            }
            if !crate::terminal::is_terminal_safe(line.text().as_bytes()) {
                return Err(PreviewValidationError::NotTerminalSafe);
            }
            encoded_bytes = encoded_bytes
                .checked_add(line.text().len())
                .ok_or(PreviewValidationError::PreviewTooLarge)?;
            if encoded_bytes > MAX_ENCODED_PREVIEW_BYTES {
                return Err(PreviewValidationError::PreviewTooLarge);
            }
            if !numbers_positive(line) {
                return Err(PreviewValidationError::InvalidLineNumbers);
            }
            match line.op() {
                PreviewOp::Context => {}
                PreviewOp::Addition => addition_rows += 1,
                PreviewOp::Deletion => deletion_rows += 1,
                PreviewOp::Elision => elision_rows += 1,
                PreviewOp::Notice => notice_rows += 1,
            }
        }

        if elision_rows > 1 {
            return Err(PreviewValidationError::InvalidLineNumbers);
        }
        if summary.additions == 0 && summary.deletions == 0 {
            if lines.len() != 1 || notice_rows != 1 {
                return Err(PreviewValidationError::InvalidLineNumbers);
            }
            return Ok(Self { path, lines, summary });
        }
        if notice_rows != 0 || addition_rows + deletion_rows == 0 {
            return Err(PreviewValidationError::InvalidLineNumbers);
        }
        if addition_rows > summary.additions || deletion_rows > summary.deletions {
            return Err(PreviewValidationError::InvalidLineNumbers);
        }
        Ok(Self { path, lines, summary })
    }

    /// The file the change is to.
    #[must_use]
    pub const fn path(&self) -> &PreviewPath<T> {
        &self.path
    }

    /// The rows, escaped and within budget.
    #[must_use]
    pub fn lines(&self) -> &[PreviewRow<T>] {
        &self.lines
    }

    /// What the whole change does, whether or not the rows show all of it.
    #[must_use]
    pub const fn summary(&self) -> PreviewSummary {
        self.summary
    }
}

/// Whether a row's line numbers are present where its role requires one.
///
/// What is left is that a number which must be there is there, and that it counts from one.
fn numbers_positive<T>(line: &PreviewRow<T>) -> bool {
    let positive = |number: Option<u32>| number.is_some_and(|value| value > 0);
    match line {
        PreviewRow::Context { .. } => positive(line.old_line()) && positive(line.new_line()),
        PreviewRow::Addition { .. } => positive(line.new_line()),
        PreviewRow::Deletion { .. } => positive(line.old_line()),
        PreviewRow::Elision { .. } | PreviewRow::Notice { .. } => true,
    }
}

/// One row of a review, which is a change read at full length rather than
/// previewed.
///
/// This is [`PreviewRow`]'s shape with two differences, both of which come from
/// a review being read on a screen rather than persisted. An elision stands for a
/// counted run of unchanged lines rather than for omitted changes, so it carries
/// the count and no text. And a row's text is borrowed from the file rather than
/// escaped, because a review is materialized one viewport at a time and escaping
/// belongs to whoever draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewRow<'t> {
    /// An unchanged line, shown for orientation.
    Context {
        /// Where the line sits in the old version.
        old_line: Option<u32>,
        /// Where the line sits in the new version.
        new_line: Option<u32>,
        /// The line itself.
        text: &'t [u8],
    },
    /// A line the change added.
    Addition {
        /// Where the line sits in the new version.
        new_line: Option<u32>,
        /// The line itself.
        text: &'t [u8],
    },
    /// A line the change removed.
    Deletion {
        /// Where the line sat in the old version.
        old_line: Option<u32>,
        /// The line itself.
        text: &'t [u8],
    },
    /// A run of unchanged lines that is not worth reading through.
    Elision {
        /// How many lines the row stands for.
        count: usize,
    },
    /// A remark about the change rather than a line of it.
    Notice {
        /// What the remark says.
        text: &'t [u8],
    },
}

impl<'t> ReviewRow<'t> {
    /// The role this row plays.
    #[must_use]
    pub const fn op(&self) -> PreviewOp {
        match self {
            Self::Context { .. } => PreviewOp::Context,
            Self::Addition { .. } => PreviewOp::Addition,
            Self::Deletion { .. } => PreviewOp::Deletion,
            Self::Elision { .. } => PreviewOp::Elision,
            Self::Notice { .. } => PreviewOp::Notice,
        }
    }

    /// Where the line sits in the old version, if its role has a place there.
    #[must_use]
    pub const fn old_line(&self) -> Option<u32> {
        match self {
            Self::Context { old_line, .. } | Self::Deletion { old_line, .. } => *old_line,
            Self::Addition { .. } | Self::Elision { .. } | Self::Notice { .. } => None,
        }
    }

    /// Where the line sits in the new version, if its role has a place there.
    #[must_use]
    pub const fn new_line(&self) -> Option<u32> {
        match self {
            Self::Context { new_line, .. } | Self::Addition { new_line, .. } => *new_line,
            Self::Deletion { .. } | Self::Elision { .. } | Self::Notice { .. } => None,
        }
    }

    /// The row's own text, which an elision has none of.
    #[must_use]
    pub const fn text(&self) -> &'t [u8] {
        match self {
            Self::Context { text, .. }
            | Self::Addition { text, .. }
            | Self::Deletion { text, .. }
            | Self::Notice { text } => text,
            Self::Elision { .. } => b"",
        }
    }

    /// How many unchanged lines this row stands for, which only an elision does.
    #[must_use]
    pub const fn elided(&self) -> usize {
        match self {
            Self::Elision { count } => *count,
            Self::Context { .. } | Self::Addition { .. } | Self::Deletion { .. } | Self::Notice { .. } => 0,
        }
    }
}

/// A window on a review, and how far the window can be moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewViewport<'t> {
    rows: Vec<ReviewRow<'t>>,
    total_rows: usize,
}

impl<'t> ReviewViewport<'t> {
    /// The rows in the window.
    #[must_use]
    pub fn rows(&self) -> &[ReviewRow<'t>] {
        &self.rows
    }

    /// How many rows the whole review holds.
    #[must_use]
    pub const fn total_rows(&self) -> usize {
        self.total_rows
    }
}

/// A whole change, readable one window at a time.
///
/// Unlike [`build_bounded_preview`], nothing here is dropped to fit a budget:
/// every changed line is reachable, and unchanged runs longer than
/// [`REVIEW_CONTEXT_LINES`] on either side collapse into a counted elision rather
/// than disappearing. The rows borrow the two versions, and only the requested
/// window is built, so a review of a file too large to diff costs one index of
/// its line starts and nothing per row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReview<'t> {
    mode: ReviewMode<'t>,
    additions: usize,
    deletions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReviewMode<'t> {
    Computed(Vec<DiffLine<'t>>),
    Fallback(FallbackReview<'t>),
}

impl<'t> FileReview<'t> {
    /// A review of a change described only by its bounded preview.
    ///
    /// A Wasm guest never holds the file's contents, only the preview the host
    /// made when it staged the change, so this is the review a reviewer of that
    /// change can be shown. `None` when the preview left rows or bytes out: a
    /// reviewer is never asked to judge a change it is not shown in full.
    #[must_use]
    pub fn from_preview<T: AsRef<str>>(preview: &'t FileChangePreview<T>) -> Option<Self> {
        let summary = preview.summary();
        if summary.truncated {
            return None;
        }
        let mut lines = Vec::with_capacity(preview.lines().len());
        let (mut additions, mut deletions) = (0, 0);
        for row in preview.lines() {
            lines.push(match row {
                PreviewRow::Context {
                    old_line,
                    new_line,
                    text,
                } => DiffLine::Equal {
                    old_num: *old_line,
                    new_num: *new_line,
                    text: text.as_ref().as_bytes(),
                },
                PreviewRow::Addition { new_line, text } => {
                    additions += 1;
                    DiffLine::Added {
                        new_num: *new_line,
                        text: text.as_ref().as_bytes(),
                    }
                }
                PreviewRow::Deletion { old_line, text } => {
                    deletions += 1;
                    DiffLine::Removed {
                        old_num: *old_line,
                        text: text.as_ref().as_bytes(),
                    }
                }
                PreviewRow::Elision { .. } => return None,
                PreviewRow::Notice { .. } => continue,
            });
        }
        if additions != summary.additions || deletions != summary.deletions {
            return None;
        }
        Some(Self {
            additions: summary.additions,
            deletions: summary.deletions,
            mode: ReviewMode::Computed(lines),
        })
    }

    /// A review of the change from `old_text` to `new_text`.
    ///
    /// The line-level diff is used when the comparison matrix fits the canonical
    /// ceilings, and the prefix-and-suffix fallback otherwise, which is the same
    /// decision [`build_bounded_preview`] makes and for the same reason.
    pub fn new(old_text: &'t [u8], new_text: &'t [u8]) -> Result<Self, ArithmeticOverflowError> {
        let change = trailing_newline_change(old_text, new_text);
        let old_marker = change.and_then(|change| change.marker_for_side(true));
        let new_marker = change.and_then(|change| change.marker_for_side(false));
        let old_line_count = checked_add(count_text_lines(old_text), usize::from(old_marker.is_some()))?;
        let new_line_count = checked_add(count_text_lines(new_text), usize::from(new_marker.is_some()))?;

        if preview_uses_compute(old_line_count, new_line_count, &PreviewOptions::default())? {
            let lines = compute(old_text, new_text);
            let count_of = |op: LineOp| lines.iter().filter(|line| line.op() == op).count();
            return Ok(Self {
                additions: count_of(LineOp::Add),
                deletions: count_of(LineOp::Remove),
                mode: ReviewMode::Computed(lines),
            });
        }

        let fallback = FallbackReview::new(old_text, new_text, old_marker, new_marker)?;
        Ok(Self {
            additions: fallback.additions,
            deletions: fallback.deletions,
            mode: ReviewMode::Fallback(fallback),
        })
    }

    /// How many lines the change adds.
    #[must_use]
    pub const fn additions(&self) -> usize {
        self.additions
    }

    /// How many lines the change removes.
    #[must_use]
    pub const fn deletions(&self) -> usize {
        self.deletions
    }

    /// How many rows there are to read through.
    #[must_use]
    pub fn row_count(&self) -> usize {
        if self.additions + self.deletions == 0 {
            return 1;
        }
        match &self.mode {
            ReviewMode::Computed(lines) => computed_review_rows(lines).count(),
            ReviewMode::Fallback(fallback) => fallback.row_count(),
        }
    }

    /// At most `max_rows` rows, starting at `start_row`.
    ///
    /// A window past the end is empty rather than an error, so a caller that
    /// scrolled too far is told there is nothing there.
    #[must_use]
    pub fn viewport(&self, start_row: usize, max_rows: usize) -> ReviewViewport<'t> {
        let total_rows = self.row_count();
        let start = start_row.min(total_rows);
        let count = max_rows.min(total_rows - start);

        if self.additions + self.deletions == 0 {
            let rows = if count == 0 {
                Vec::new()
            } else {
                vec![ReviewRow::Notice {
                    text: NO_CONTENT_CHANGES_NOTICE,
                }]
            };
            return ReviewViewport { rows, total_rows };
        }

        let rows = match &self.mode {
            ReviewMode::Computed(lines) => computed_review_rows(lines).skip(start).take(count).collect(),
            ReviewMode::Fallback(fallback) => (start..start.saturating_add(count))
                .filter_map(|ordinal| fallback.row_at(ordinal))
                .collect(),
        };
        ReviewViewport { rows, total_rows }
    }
}

/// The rows of a computed review, in order and without materializing them all.
///
/// An iterator is both, so counting is `.count()` and a window is `.skip(start).take(count)`,
/// and there is no way for a third caller to walk the rows in a different order than the count
/// was taken in.
fn computed_review_rows<'d, 't>(source: &'d [DiffLine<'t>]) -> ComputedReviewRows<'d, 't> {
    ComputedReviewRows {
        source,
        index: 0,
        pending: [None; MAX_RUN_ROWS],
        pending_len: 0,
        next_pending: 0,
    }
}

struct ComputedReviewRows<'d, 't> {
    source: &'d [DiffLine<'t>],
    index: usize,
    pending: [Option<ReviewRow<'t>>; MAX_RUN_ROWS],
    pending_len: usize,
    next_pending: usize,
}

impl<'t> Iterator for ComputedReviewRows<'_, 't> {
    type Item = ReviewRow<'t>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.next_pending < self.pending_len {
                let row = self.pending.get(self.next_pending).copied().flatten();
                self.next_pending += 1;
                if row.is_some() {
                    return row;
                }
                continue;
            }

            let line = self.source.get(self.index)?;
            if line.op() == LineOp::Equal {
                let run_start = self.index;
                while self
                    .source
                    .get(self.index)
                    .is_some_and(|line| line.op() == LineOp::Equal)
                {
                    self.index += 1;
                }
                self.fill_equal_run(run_start, self.index);
                continue;
            }

            self.index += 1;
            if let Some(row) = changed_review_row(line) {
                return Some(row);
            }
        }
    }
}

impl<'t> ComputedReviewRows<'_, 't> {
    /// Turns one run of unchanged lines into the rows a review shows for it.
    ///
    /// A run at the top of the file keeps its last lines, a run at the bottom
    /// keeps its first, and a run between two changes keeps both ends, with the
    /// lines nobody will read collapsed into one counted row.
    fn fill_equal_run(&mut self, run_start: usize, run_end: usize) {
        self.pending = [None; MAX_RUN_ROWS];
        self.pending_len = 0;
        self.next_pending = 0;

        if run_start == 0 {
            let context_start = run_end.saturating_sub(REVIEW_CONTEXT_LINES).max(run_start);
            self.push_elision(context_start - run_start);
            self.push_context_range(context_start, run_end);
            return;
        }
        if run_end == self.source.len() {
            let context_end = run_end.min(run_start + REVIEW_CONTEXT_LINES);
            self.push_context_range(run_start, context_end);
            self.push_elision(run_end - context_end);
            return;
        }

        let first_context_end = run_end.min(run_start + REVIEW_CONTEXT_LINES);
        let last_context_start = run_end.saturating_sub(REVIEW_CONTEXT_LINES).max(first_context_end);
        self.push_context_range(run_start, first_context_end);
        self.push_elision(last_context_start - first_context_end);
        self.push_context_range(last_context_start, run_end);
    }

    fn push(&mut self, row: ReviewRow<'t>) {
        if let Some(cell) = self.pending.get_mut(self.pending_len) {
            *cell = Some(row);
            self.pending_len += 1;
        }
    }

    fn push_elision(&mut self, count: usize) {
        if count > 0 {
            self.push(ReviewRow::Elision { count });
        }
    }

    fn push_context_range(&mut self, start: usize, end: usize) {
        let rows: Vec<ReviewRow<'t>> = self
            .source
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .filter_map(review_context_row)
            .collect();
        for row in rows {
            self.push(row);
        }
    }
}

fn changed_review_row<'t>(line: &DiffLine<'t>) -> Option<ReviewRow<'t>> {
    match *line {
        DiffLine::Equal { .. } => None,
        DiffLine::Added { new_num, text } => Some(ReviewRow::Addition {
            new_line: new_num,
            text,
        }),
        DiffLine::Removed { old_num, text } => Some(ReviewRow::Deletion {
            old_line: old_num,
            text,
        }),
    }
}

fn review_context_row<'t>(line: &DiffLine<'t>) -> Option<ReviewRow<'t>> {
    match *line {
        DiffLine::Equal { old_num, new_num, text } => Some(ReviewRow::Context {
            old_line: old_num,
            new_line: new_num,
            text,
        }),
        DiffLine::Added { .. } | DiffLine::Removed { .. } => None,
    }
}

/// A review of two files too large to compare line by line.
///
/// What the two share is their common prefix and suffix, which one pass finds.
/// Everything between is reported as removed and then added. The index of line
/// starts is what makes a row reachable by its ordinal without walking the file
/// again, which is what scrolling needs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FallbackReview<'t> {
    old_text: &'t [u8],
    new_text: &'t [u8],
    old_line_starts: Vec<usize>,
    new_line_starts: Vec<usize>,
    prefix_count: usize,
    suffix_count: usize,
    old_middle_count: usize,
    new_middle_count: usize,
    old_marker: Option<&'t [u8]>,
    new_marker: Option<&'t [u8]>,
    additions: usize,
    deletions: usize,
}

impl<'t> FallbackReview<'t> {
    fn new(
        old_text: &'t [u8],
        new_text: &'t [u8],
        old_marker: Option<&'t [u8]>,
        new_marker: Option<&'t [u8]>,
    ) -> Result<Self, ArithmeticOverflowError> {
        let old_line_starts = line_starts(old_text);
        let new_line_starts = line_starts(new_text);
        let old_normal_count = old_line_starts.len();
        let new_normal_count = new_line_starts.len();
        let comparable_count = old_normal_count.min(new_normal_count);

        let line_pair = |index: usize| {
            let old_line = indexed_text_line(old_text, &old_line_starts, index);
            let new_line = indexed_text_line(new_text, &new_line_starts, index);
            old_line.zip(new_line)
        };

        let mut prefix_count = 0;
        while prefix_count < comparable_count
            && line_pair(prefix_count).is_some_and(|(old_line, new_line)| old_line.text == new_line.text)
        {
            prefix_count += 1;
        }

        let mut suffix_count = 0;
        while prefix_count + suffix_count < comparable_count {
            let old_line = indexed_text_line(old_text, &old_line_starts, old_normal_count - suffix_count - 1);
            let new_line = indexed_text_line(new_text, &new_line_starts, new_normal_count - suffix_count - 1);
            let same = old_line
                .zip(new_line)
                .is_some_and(|(old_line, new_line)| old_line.text == new_line.text);
            if !same {
                break;
            }
            suffix_count += 1;
        }

        let old_middle_count = old_normal_count - prefix_count - suffix_count;
        let new_middle_count = new_normal_count - prefix_count - suffix_count;
        Ok(Self {
            old_text,
            new_text,
            old_line_starts,
            new_line_starts,
            prefix_count,
            suffix_count,
            old_middle_count,
            new_middle_count,
            old_marker,
            new_marker,
            additions: checked_add(new_middle_count, usize::from(new_marker.is_some()))?,
            deletions: checked_add(old_middle_count, usize::from(old_marker.is_some()))?,
        })
    }

    fn row_count(&self) -> usize {
        equal_run_row_count(self.prefix_count)
            + self.deletions
            + self.additions
            + equal_run_row_count(self.suffix_count)
    }

    /// The row at `ordinal`, found by walking the sections rather than the file.
    fn row_at(&self, ordinal: usize) -> Option<ReviewRow<'t>> {
        let mut section_start = 0;
        let prefix_context_count = self.prefix_count.min(REVIEW_CONTEXT_LINES);
        let prefix_elision_count = self.prefix_count - prefix_context_count;
        if prefix_elision_count > 0 {
            if ordinal == section_start {
                return Some(ReviewRow::Elision {
                    count: prefix_elision_count,
                });
            }
            section_start += 1;
        }

        if ordinal < section_start + prefix_context_count {
            let line = self.old_line(prefix_elision_count + ordinal - section_start)?;
            return Some(ReviewRow::Context {
                old_line: line_number(line.number),
                new_line: line_number(line.number),
                text: line.text,
            });
        }
        section_start += prefix_context_count;

        if ordinal < section_start + self.old_middle_count {
            let line = self.old_line(self.prefix_count + ordinal - section_start)?;
            return Some(ReviewRow::Deletion {
                old_line: line_number(line.number),
                text: line.text,
            });
        }
        section_start += self.old_middle_count;

        if ordinal < section_start + self.new_middle_count {
            let line = self.new_line(self.prefix_count + ordinal - section_start)?;
            return Some(ReviewRow::Addition {
                new_line: line_number(line.number),
                text: line.text,
            });
        }
        section_start += self.new_middle_count;

        if let Some(marker) = self.old_marker {
            if ordinal == section_start {
                return Some(ReviewRow::Deletion {
                    old_line: line_number(self.old_line_starts.len() + 1),
                    text: marker,
                });
            }
            section_start += 1;
        }
        if let Some(marker) = self.new_marker {
            if ordinal == section_start {
                return Some(ReviewRow::Addition {
                    new_line: line_number(self.new_line_starts.len() + 1),
                    text: marker,
                });
            }
            section_start += 1;
        }

        let suffix_context_count = self.suffix_count.min(REVIEW_CONTEXT_LINES);
        if ordinal < section_start + suffix_context_count {
            let suffix_offset = ordinal - section_start;
            let old_line = self.old_line(self.prefix_count + self.old_middle_count + suffix_offset)?;
            let new_line = self.new_line(self.prefix_count + self.new_middle_count + suffix_offset)?;
            return Some(ReviewRow::Context {
                old_line: line_number(old_line.number),
                new_line: line_number(new_line.number),
                text: old_line.text,
            });
        }
        section_start += suffix_context_count;

        let suffix_elision_count = self.suffix_count - suffix_context_count;
        if suffix_elision_count > 0 && ordinal == section_start {
            return Some(ReviewRow::Elision {
                count: suffix_elision_count,
            });
        }
        None
    }

    fn old_line(&self, index: usize) -> Option<TextLine<'t>> {
        indexed_text_line(self.old_text, &self.old_line_starts, index)
    }

    fn new_line(&self, index: usize) -> Option<TextLine<'t>> {
        indexed_text_line(self.new_text, &self.new_line_starts, index)
    }
}

/// How many rows a run of unchanged lines takes, elision included.
fn equal_run_row_count(count: usize) -> usize {
    count.min(REVIEW_CONTEXT_LINES) + usize::from(count > REVIEW_CONTEXT_LINES)
}

/// Where every line of `text` begins, so a line can be read by its index.
fn line_starts(text: &[u8]) -> Vec<usize> {
    let line_count = count_text_lines(text);
    let mut starts = Vec::with_capacity(line_count);
    let mut cursor = 0;
    for _ in 0..line_count {
        starts.push(cursor);
        cursor = text
            .get(cursor..)
            .and_then(|rest| rest.iter().position(|byte| *byte == b'\n'))
            .map_or(text.len(), |offset| cursor + offset + 1);
    }
    starts
}

/// The `index`th line of `text`, without its newline.
fn indexed_text_line<'t>(text: &'t [u8], starts: &[usize], index: usize) -> Option<TextLine<'t>> {
    let start = *starts.get(index)?;
    let end = match starts.get(index + 1) {
        Some(next) => next.saturating_sub(1),
        None if text.last() == Some(&b'\n') => text.len() - 1,
        None => text.len(),
    };
    Some(TextLine {
        number: index + 1,
        text: text.get(start..end)?,
    })
}

/// Which diff block a marked region of output belongs to.
///
/// A block is rewritten in place as a tool call progresses, so the id is what
/// says the second rendering replaces the first rather than appending to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DiffBlockId(u32);

impl DiffBlockId {
    /// The block with this number.
    #[must_use]
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// The number itself.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl fmt::Display for DiffBlockId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Surrounds a rendering with the markers that make it one replaceable block.
#[must_use]
pub fn wrap_with_markers(id: DiffBlockId, content: &[u8]) -> Vec<u8> {
    let digits = id.to_string();
    let mut out = Vec::with_capacity(content.len() + 2 * (DIFF_BLOCK_START_PREFIX.len() + digits.len() + 1));
    out.extend_from_slice(DIFF_BLOCK_START_PREFIX);
    out.extend_from_slice(digits.as_bytes());
    out.push(OSC_BELL);
    out.extend_from_slice(content);
    out.extend_from_slice(DIFF_BLOCK_END_PREFIX);
    out.extend_from_slice(digits.as_bytes());
    out.push(OSC_BELL);
    out
}

/// Which block a rendering is, when it is a whole marked block and nothing else.
///
/// The closing marker is checked against the digits the opening one spelled
/// rather than against the number they parsed to, so a block cannot be closed by
/// a marker naming the same number differently.
#[must_use]
pub fn marked_diff_block_id(bytes: &[u8]) -> Option<DiffBlockId> {
    let body = bytes.strip_prefix(DIFF_BLOCK_START_PREFIX)?;
    let bell = body.iter().position(|byte| *byte == OSC_BELL)?;
    let digits = core::str::from_utf8(&body[..bell]).ok()?;
    let id = digits.parse::<u32>().ok()?;

    let mut end = Vec::with_capacity(DIFF_BLOCK_END_PREFIX.len() + digits.len() + 1);
    end.extend_from_slice(DIFF_BLOCK_END_PREFIX);
    end.extend_from_slice(digits.as_bytes());
    end.push(OSC_BELL);
    if !bytes.ends_with(&end) {
        return None;
    }
    Some(DiffBlockId::new(id))
}

/// The whole change, rendered, and the call it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullDiff {
    content: Vec<u8>,
    lifecycle_id: ToolLifecycleId,
}

impl FullDiff {
    /// A rendering of one call's whole change.
    #[must_use]
    pub const fn new(content: Vec<u8>, lifecycle_id: ToolLifecycleId) -> Self {
        Self { content, lifecycle_id }
    }

    /// The rendering.
    #[must_use]
    pub fn content(&self) -> &[u8] {
        &self.content
    }

    /// The call whose change this is.
    #[must_use]
    pub const fn lifecycle_id(&self) -> &ToolLifecycleId {
        &self.lifecycle_id
    }
}

/// One diff block, and the whole change behind it when there is one to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEntry {
    /// Which block this is.
    pub id: DiffBlockId,
    /// The whole change, when it was captured.
    pub full: Option<FullDiff>,
}

/// A rendered change, ready to be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEntryPayload {
    /// The few rows a transcript shows.
    pub preview: Vec<u8>,
    /// How many lines the whole change adds.
    pub additions: u32,
    /// How many lines the whole change removes.
    pub deletions: u32,
    /// The whole change, when it was captured.
    pub full: Option<FullDiff>,
}

/// A change too large to count in the width a payload reports it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a change of this size cannot be reported")]
pub struct DiffStatOverflowError;

/// What the whole change looks like, for the surface that can show all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileChangeFullView<'c> {
    /// What the file holds now.
    pub after_content: &'c [u8],
    /// The call that put it there.
    pub lifecycle_id: &'c ToolLifecycleId,
}

/// Renders the rows of a bounded preview.
#[must_use]
pub fn format_change_preview<T: AsRef<str>>(rows: &[PreviewRow<T>], styles: &FormatStyles<'_>) -> Vec<u8> {
    let gutter = gutter_width(rows.iter().map(display_number));
    let mut out = Vec::new();
    for row in rows {
        append_render_row(
            &mut out,
            &RenderRow {
                op: row.op(),
                line_number: display_number(row),
                gutter_width: gutter,
                text: row.text().as_bytes(),
            },
            styles,
        );
    }
    out
}

/// Renders every row of a review, elisions counted rather than drawn.
#[must_use]
pub fn format_review_rows(rows: &[ReviewRow<'_>], styles: &FormatStyles<'_>) -> Vec<u8> {
    let gutter = gutter_width(rows.iter().map(review_display_number));
    let mut out = Vec::new();
    for row in rows {
        let elided = matches!(row.op(), PreviewOp::Elision).then(|| format!("{} unchanged lines ⋯", row.elided()));
        append_render_row(
            &mut out,
            &RenderRow {
                op: row.op(),
                line_number: review_display_number(row),
                gutter_width: gutter,
                text: elided
                    .as_ref()
                    .map_or_else(|| row.text(), |text: &String| text.as_bytes()),
            },
            styles,
        );
    }
    out
}

/// Captures review rows within a serialized text and row budget.
///
/// The last row discloses omitted rows when the budget is exhausted.
///
/// # Errors
///
/// Returns [`ArithmeticOverflowError`] when the source review cannot be indexed.
pub fn capture_review_lines(
    before: Option<&[u8]>,
    after: &[u8],
    max_bytes: usize,
) -> Result<Vec<CommittedFileLine>, ArithmeticOverflowError> {
    let review = FileReview::new(before.unwrap_or_default(), after)?;
    let total = review.row_count();
    let mut rows = Vec::new();
    let mut used = 2usize;
    let notice = CommittedFileLine::notice(format!("{total} more rows not saved ⋯"));
    let notice_bytes = serde_json::to_vec(&notice)
        .expect("review rows contain only serializable values")
        .len()
        + 1;
    let row_budget = max_bytes.saturating_sub(notice_bytes);
    'capture: while rows.len() < total {
        let viewport = review.viewport(rows.len(), 64);
        for row in viewport.rows() {
            let elision = matches!(row.op(), PreviewOp::Elision).then(|| format!("{} unchanged lines ⋯", row.elided()));
            let raw = elision.as_ref().map_or_else(|| row.text(), |s| s.as_bytes());
            if raw.len() > row_budget.saturating_sub(used) {
                break 'capture;
            }
            let mut text = String::new();
            for chunk in raw.utf8_chunks() {
                text.push_str(chunk.valid());
                for byte in chunk.invalid() {
                    write!(text, "\\x{byte:02x}").expect("writing to a string succeeds");
                }
            }
            let charge = text.bytes().fold(128usize, |size, byte| {
                size.saturating_add(match byte {
                    b'"' | b'\\' => 2,
                    0..=31 => 6,
                    _ => 1,
                })
            });
            if charge > row_budget.saturating_sub(used) {
                break 'capture;
            }
            used += charge;
            let kind = match row.op() {
                PreviewOp::Context => CommittedFileLineKind::Context,
                PreviewOp::Addition => CommittedFileLineKind::Addition,
                PreviewOp::Deletion => CommittedFileLineKind::Deletion,
                PreviewOp::Elision => CommittedFileLineKind::Elision,
                PreviewOp::Notice => CommittedFileLineKind::Notice,
            };
            rows.push(CommittedFileLine::restored(kind, row.old_line(), row.new_line(), text));
        }
    }
    let omitted = total - rows.len();
    if omitted > 0 && max_bytes >= notice_bytes + 2 {
        rows.push(CommittedFileLine::restored(
            CommittedFileLineKind::Notice,
            None,
            None,
            format!("{omitted} more rows not saved ⋯"),
        ));
    }
    Ok(rows)
}

/// Renders the whole change, when there is a snapshot of it to render.
///
/// # Errors
///
/// Returns [`ArithmeticOverflowError`] when the two versions cannot be counted.
pub fn format_change_full_diff(
    previous_content: Option<&[u8]>,
    full_view: Option<FileChangeFullView<'_>>,
    styles: &FormatStyles<'_>,
) -> Result<Option<FullDiff>, ArithmeticOverflowError> {
    let Some(view) = full_view else {
        return Ok(None);
    };
    let review = FileReview::new(previous_content.unwrap_or(b""), view.after_content)?;
    let viewport = review.viewport(0, review.row_count());
    Ok(Some(FullDiff::new(
        format_review_rows(viewport.rows(), styles),
        view.lifecycle_id.clone(),
    )))
}

/// Renders a change into the payload a transcript carries.
///
/// It logs why, which the caller does here, because a crate that answers questions about text
/// does not own the diagnostic trace.
///
/// # Errors
///
/// Returns [`DiffStatOverflowError`] when the change adds or removes more lines than
/// the payload can report.
pub fn format_change_payload<T: AsRef<str>>(
    rows: &[PreviewRow<T>],
    summary: PreviewSummary,
    previous_content: Option<&[u8]>,
    full_view: Option<FileChangeFullView<'_>>,
    styles: &FormatStyles<'_>,
) -> Result<DiffEntryPayload, DiffStatOverflowError> {
    let additions = u32::try_from(summary.additions).map_err(|_| DiffStatOverflowError)?;
    let deletions = u32::try_from(summary.deletions).map_err(|_| DiffStatOverflowError)?;
    Ok(DiffEntryPayload {
        preview: format_change_preview(rows, styles),
        additions,
        deletions,
        full: format_change_full_diff(previous_content, full_view, styles).unwrap_or(None),
    })
}

/// Renders a change read back from a session file.
///
/// # Errors
///
/// Returns [`DiffStatOverflowError`] when the recorded totals cannot be reported.
pub fn format_persisted_change_payload(
    presentation: &CommittedFilePresentation,
    styles: &FormatStyles<'_>,
) -> Result<DiffEntryPayload, DiffStatOverflowError> {
    let rows: Vec<PreviewLine<'_>> = presentation
        .lines
        .iter()
        .map(|line| {
            let text = line.text();
            match line.kind() {
                CommittedFileLineKind::Context => PreviewRow::Context {
                    old_line: line.old_line(),
                    new_line: line.new_line(),
                    text,
                },
                CommittedFileLineKind::Addition => PreviewRow::Addition {
                    new_line: line.new_line(),
                    text,
                },
                CommittedFileLineKind::Deletion => PreviewRow::Deletion {
                    old_line: line.old_line(),
                    text,
                },
                CommittedFileLineKind::Elision => PreviewRow::Elision { text },
                CommittedFileLineKind::Notice => PreviewRow::Notice { text },
            }
        })
        .collect();
    // A full view is only produced from a snapshot held beside the change: a
    // spilled snapshot has no bytes here to hand the reviewer, and showing a
    // bounded preview without a wrong or missing whole-file diff is what the
    // reader needs rather than nothing.
    let full_view = presentation
        .after_content
        .as_ref()
        .and_then(CommittedFileContent::as_inline)
        .zip(presentation.lifecycle_id.as_ref())
        .filter(|_| presentation.review_lines.is_none())
        .map(|(after_content, lifecycle_id)| FileChangeFullView {
            after_content: after_content.as_bytes(),
            lifecycle_id,
        });
    let mut payload = format_change_payload(
        &rows,
        PreviewSummary {
            additions: presentation.stat.additions,
            deletions: presentation.stat.deletions,
            truncated: presentation.truncated,
        },
        presentation
            .previous_content
            .as_ref()
            .and_then(CommittedFileContent::as_inline)
            .map(str::as_bytes),
        full_view,
        styles,
    )?;
    if presentation.full_view_source_is_valid()
        && let Some(review) = presentation.review_lines.as_ref().and_then(|review| review.as_inline())
        && let Some(lifecycle) = &presentation.lifecycle_id
    {
        let rows: Vec<_> = review
            .iter()
            .map(|line| {
                let text = line.text();
                match line.kind() {
                    CommittedFileLineKind::Context => PreviewRow::Context {
                        old_line: line.old_line(),
                        new_line: line.new_line(),
                        text,
                    },
                    CommittedFileLineKind::Addition => PreviewRow::Addition {
                        new_line: line.new_line(),
                        text,
                    },
                    CommittedFileLineKind::Deletion => PreviewRow::Deletion {
                        old_line: line.old_line(),
                        text,
                    },
                    CommittedFileLineKind::Elision => PreviewRow::Elision { text },
                    CommittedFileLineKind::Notice => PreviewRow::Notice { text },
                }
            })
            .collect();
        payload.full = Some(FullDiff::new(format_change_preview(&rows, styles), lifecycle.clone()));
    }
    Ok(payload)
}

fn gutter_width(numbers: impl Iterator<Item = Option<u32>>) -> usize {
    let widest = numbers.flatten().fold(1, u32::max);
    decimal_digits(widest)
}

fn display_number<T>(row: &PreviewRow<T>) -> Option<u32> {
    row.new_line().or_else(|| row.old_line())
}

fn review_display_number(row: &ReviewRow<'_>) -> Option<u32> {
    row.new_line().or_else(|| row.old_line())
}

#[cfg(test)]
mod tests;
