//! Transcript line indexing and viewport selection.

use crate::build_checkpoint::{BuildCheckpoint, BuildCheckpointError, tick};
use crate::transcript_blocks::{CommandOutputStream, TranscriptBlockKind};
use crate::transcript_measure::visual_rows_for_line;
use crate::widen::usize_from_u32;

/// A byte range identifying one hard line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineRef {
    /// Byte offset at which the line starts.
    pub start: u32,
    /// Number of bytes in the line.
    pub len: u32,
}

impl LineRef {
    /// Resolves this range against its source buffer.
    #[must_use]
    pub fn resolve(self, buffer: &[u8]) -> &[u8] {
        let start = usize_from_u32(self.start);
        // An end past usize cannot be inside the buffer, so the assertion still refuses it.
        let end = start.saturating_add(usize_from_u32(self.len));
        assert!(end <= buffer.len());
        &buffer[start..end]
    }
}

/// Policy used to interpret a newline at the end of the buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardLinePolicy {
    /// The position after a trailing newline belongs only to the cursor.
    EofAfterTrailingNewlineIsCursorOnly,
}

mod constants;
pub use constants::HARD_LINE_POLICY;

/// Starting byte offsets of hard lines in a transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HardLineStarts {
    /// Starting byte offset of each hard line.
    pub starts: Vec<usize>,
    /// Whether the source buffer ends in a newline.
    pub ends_with_newline: bool,
}

impl HardLineStarts {
    /// Returns the number of hard lines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// Returns whether there are no hard lines.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }
}

/// A captured transcript byte buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptBuffer<'a> {
    /// Captured transcript bytes.
    pub bytes: &'a [u8],
}

/// A line reference resolved against a captured transcript buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptRef {
    /// Referenced byte range.
    pub line_ref: LineRef,
}

impl TranscriptRef {
    /// Resolves this reference against the captured transcript.
    #[must_use]
    pub fn resolve<'a>(self, buffer: TranscriptBuffer<'a>) -> &'a [u8] {
        self.line_ref.resolve(buffer.bytes)
    }
}

/// One line visible in the prepared transcript.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisibleTranscriptLine<'a> {
    /// A line backed by the captured transcript.
    Transcript {
        /// Reference into the captured transcript buffer.
        line_ref: TranscriptRef,
    },
    /// A folded command-output line.
    FoldedLine {
        /// Folded line bytes.
        text: &'a [u8],
        /// Command-output stream that produced the line.
        stream: CommandOutputStream,
    },
}

/// Visible transcript lines and the snapshot against which they resolve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleTranscriptBatch<'a> {
    /// Captured transcript bytes.
    pub transcript: TranscriptBuffer<'a>,
    /// Visible line descriptors.
    pub lines: &'a [VisibleTranscriptLine<'a>],
}

impl<'a> VisibleTranscriptBatch<'a> {
    /// Resolves a visible line to its bytes.
    #[must_use]
    pub fn resolve(self, line: VisibleTranscriptLine<'a>) -> &'a [u8] {
        match line {
            VisibleTranscriptLine::Transcript { line_ref } => line_ref.resolve(self.transcript),
            VisibleTranscriptLine::FoldedLine { text, .. } => text,
        }
    }
}

/// The transcript lines selected for a physical viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ViewportSelection {
    /// First physical row in the viewport.
    pub top_row: u16,
    /// Last physical row in the viewport.
    pub bottom_row: u16,
    /// First selected source line.
    pub start_line: usize,
    /// Visual rows skipped within the first source line.
    pub partial_skip_rows: u16,
    /// Number of selected lines.
    pub line_count: usize,
    /// Last physical row containing selected content.
    pub last_visible_row: u16,
    /// Whether the last visible row is blank.
    pub last_visible_row_blank: bool,
    /// Semantic kind of the transcript tail.
    pub tail_kind: Option<TranscriptBlockKind>,
    /// First row whose content may be replaced.
    pub replaceable_start_row: u16,
    /// Whether the selection joins a welcome prefix to a tail suffix.
    pub split_active: bool,
    /// Number of source lines in the split prefix.
    pub split_prefix_lines: usize,
    /// First source line in the split suffix.
    pub split_suffix_start_line: usize,
}

/// How viewport selection handled the welcome prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WelcomeDecision {
    /// No welcome-specific adjustment was made.
    None,
    /// The complete welcome prefix was pinned.
    PinnedWelcome,
    /// A partial welcome prefix was dropped.
    DroppedPartialWelcome,
}

/// Inputs used to select transcript lines for a viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuildInput<'a> {
    /// First physical viewport row.
    pub top_row: u16,
    /// Last physical viewport row.
    pub bottom_row: u16,
    /// Visual row count for every hard line.
    pub line_visual_rows: &'a [u16],
    /// Number of visual rows available.
    pub visible_rows: u16,
    /// First line after the welcome prefix, when present.
    pub welcome_cut_line: Option<usize>,
    /// Source line whose rendered content may be replaced.
    pub replaceable_line_index: usize,
    /// Semantic kind of the transcript tail.
    pub tail_kind: Option<TranscriptBlockKind>,
}

/// Result of selecting transcript lines for a viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuildResult {
    /// Selected viewport.
    pub selection: ViewportSelection,
    /// Available rows not consumed by selected lines.
    pub rows_budget_unused: u16,
    /// Replaceable line index in the selected line space.
    pub replaceable_line_index: usize,
    /// Welcome-prefix adjustment performed.
    pub welcome_decision: WelcomeDecision,
    /// Requested welcome cut line.
    pub welcome_cut_line: Option<usize>,
    /// Tail-only start line before welcome adjustment.
    pub natural_start_line: usize,
    /// Number of source lines before welcome adjustment.
    pub original_total_lines: usize,
}

/// Request for resolving a viewport position measured from the transcript tail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TailOffsetRequest {
    /// Total visual rows in the transcript.
    pub total_rows: u32,
    /// Number of visible rows.
    pub visible_rows: u16,
    /// Tail anchoring policy.
    pub policy: TailViewportPolicy,
}

/// Policy for positioning a viewport relative to the transcript tail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TailViewportPolicy {
    /// Current distance from the bottom in visual rows.
    pub rows_from_bottom: u32,
    /// Total rows before an append.
    pub prior_total_rows: Option<u32>,
    /// Whether an unpinned viewport preserves its visual row after an append.
    pub preserve_after_append: bool,
}

/// Resolved viewport position relative to the transcript tail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TailOffsetResolution {
    /// Zero-based first visual row.
    pub start_visual_row: u32,
    /// Clamped distance from the bottom.
    pub rows_from_bottom: u32,
    /// Maximum possible distance from the bottom.
    pub max_rows_from_bottom: u32,
    /// Total visual rows used for the resolution.
    pub total_rows: u32,
}

/// Resolves a viewport offset without retaining transcript content.
#[must_use]
pub fn resolve_tail_offset(request: TailOffsetRequest) -> TailOffsetResolution {
    let max_rows_from_bottom = request.total_rows.saturating_sub(u32::from(request.visible_rows));
    let mut rows_from_bottom = request.policy.rows_from_bottom.min(max_rows_from_bottom);
    if request.policy.preserve_after_append
        && rows_from_bottom > 0
        && let Some(prior_total_rows) = request.policy.prior_total_rows
    {
        rows_from_bottom = rows_from_bottom
            .saturating_add(request.total_rows.saturating_sub(prior_total_rows))
            .min(max_rows_from_bottom);
    }
    TailOffsetResolution {
        start_visual_row: max_rows_from_bottom - rows_from_bottom,
        rows_from_bottom,
        max_rows_from_bottom,
        total_rows: request.total_rows,
    }
}

/// Inputs used to map a source line to a physical row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RowForLineInput<'a> {
    /// Active viewport selection.
    pub selection: ViewportSelection,
    /// Transcript bytes.
    pub bytes: &'a [u8],
    /// Source line to locate.
    pub line_index: usize,
    /// Terminal columns.
    pub cols: u16,
    /// Last row on which the line may begin.
    pub max_row: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TailSelection {
    start_line: usize,
    partial_skip_rows: u16,
    rows_budget_unused: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SplitLineMapping {
    prefix_lines: usize,
    suffix_start_line: usize,
}

impl SplitLineMapping {
    fn from_selection(selection: ViewportSelection) -> Self {
        Self {
            prefix_lines: selection.split_prefix_lines,
            suffix_start_line: selection.split_suffix_start_line,
        }
    }

    fn source_line_for_selected(self, selected_index: usize) -> Option<usize> {
        if selected_index < self.prefix_lines {
            return Some(selected_index);
        }
        let suffix_offset = selected_index - self.prefix_lines;
        self.suffix_start_line.checked_add(suffix_offset)
    }

    fn selected_index_for_source(self, source_line_index: usize) -> Option<usize> {
        if source_line_index < self.prefix_lines {
            return Some(source_line_index);
        }
        if source_line_index < self.suffix_start_line {
            return None;
        }
        self.prefix_lines
            .checked_add(source_line_index - self.suffix_start_line)
    }
}

/// Creates a visible line backed by the captured transcript.
#[must_use]
pub const fn visible_from_transcript(line_ref: LineRef) -> VisibleTranscriptLine<'static> {
    VisibleTranscriptLine::Transcript {
        line_ref: TranscriptRef { line_ref },
    }
}

/// Builds the hard-line index for a transcript.
#[must_use]
pub fn build_hard_line_starts(bytes: &[u8]) -> HardLineStarts {
    let mut starts = Vec::new();
    if !bytes.is_empty() {
        starts.push(0);
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' && index + 1 < bytes.len() {
                starts.push(index + 1);
            }
        }
    }
    HardLineStarts {
        starts,
        ends_with_newline: bytes.last() == Some(&b'\n'),
    }
}

/// Builds the hard-line index while honoring an optional work checkpoint.
pub fn build_hard_line_starts_interruptible<F>(
    bytes: &[u8],
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<HardLineStarts, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut starts = Vec::new();
    if !bytes.is_empty() {
        starts.push(0);
        for (index, byte) in bytes.iter().enumerate() {
            tick(checkpoint.as_deref_mut())?;
            if *byte == b'\n' && index + 1 < bytes.len() {
                starts.push(index + 1);
            }
        }
    }
    Ok(HardLineStarts {
        starts,
        ends_with_newline: bytes.last() == Some(&b'\n'),
    })
}

/// Returns the byte range of a hard line.
#[must_use]
pub fn hard_line_ref_at(lines: &HardLineStarts, total_len: usize, index: usize) -> LineRef {
    let start = lines.starts[index];
    let end = if index + 1 < lines.starts.len() {
        lines.starts[index + 1] - 1
    } else if lines.ends_with_newline {
        total_len - 1
    } else {
        total_len
    };
    line_ref(start, end)
}

/// Returns the hard-line index containing a byte offset under the viewport policy.
#[must_use]
pub fn hard_line_index_at_with_policy(bytes: &[u8], offset: usize) -> usize {
    bytes[..offset.min(bytes.len())]
        .iter()
        .enumerate()
        .filter(|(index, byte)| **byte == b'\n' && index + 1 < bytes.len())
        .count()
}

/// Returns a transcript line range from a caller-provided line index.
#[must_use]
pub fn transcript_line_at(starts: &[usize], total_len: usize, index: usize) -> LineRef {
    let start = starts[index];
    let end = if index + 1 < starts.len() {
        starts[index + 1] - 1
    } else {
        total_len
    };
    line_ref(start, end)
}

#[expect(
    clippy::expect_used,
    reason = "line references keep u32 offsets so line indexes stay compact, and the renderer does not index a transcript past 4 GiB"
)]
fn line_ref(start: usize, end: usize) -> LineRef {
    LineRef {
        start: u32::try_from(start).expect("a line start within 4 GiB"),
        len: u32::try_from(end - start).expect("a line length within 4 GiB"),
    }
}

/// Returns the hard-line index containing a byte offset.
#[must_use]
pub fn hard_line_index_at(bytes: &[u8], offset: usize) -> usize {
    hard_line_index_at_with_policy(bytes, offset)
}

/// Returns a hard line by index, excluding its newline.
#[must_use]
pub fn hard_line_at(bytes: &[u8], index: usize) -> &[u8] {
    let mut line = 0;
    let mut start = 0;
    for (position, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        if line == index {
            return &bytes[start..position];
        }
        if position + 1 < bytes.len() {
            line += 1;
            start = position + 1;
        }
    }
    if line == index && start < bytes.len() {
        return &bytes[start..];
    }
    if line == index && bytes.last() == Some(&b'\n') {
        return &bytes[start..bytes.len() - 1];
    }
    &[]
}

/// Sums visual rows over a half-open line range, clamped to `u16::MAX`.
#[must_use]
pub fn sum_visual_rows(line_visual_rows: &[u16], start_line: usize, end_line: usize) -> u16 {
    let total = line_visual_rows[start_line..end_line]
        .iter()
        .fold(0_u32, |sum, rows| sum.saturating_add(u32::from(*rows)));
    total.min(u32::from(u16::MAX)) as u16
}

/// Finds the earliest whole-line suffix that fits a visual-row budget.
#[must_use]
pub fn suffix_start_for_rows_budget(
    line_visual_rows: &[u16],
    min_start: usize,
    total_lines: usize,
    rows_budget: u16,
) -> usize {
    let mut remaining = rows_budget;
    let mut start = total_lines;
    while start > min_start {
        let rows = line_visual_rows[start - 1];
        if rows > remaining {
            break;
        }
        remaining -= rows;
        start -= 1;
    }
    start
}

/// Selects transcript lines for the available viewport rows.
#[must_use]
pub fn build_viewport_selection(input: BuildInput<'_>) -> BuildResult {
    let total_lines = input.line_visual_rows.len();
    let tail = select_tail(input.line_visual_rows, input.visible_rows);
    let mut result = BuildResult {
        selection: ViewportSelection {
            top_row: input.top_row,
            bottom_row: input.bottom_row,
            start_line: tail.start_line,
            partial_skip_rows: tail.partial_skip_rows,
            line_count: total_lines,
            last_visible_row: 0,
            last_visible_row_blank: false,
            tail_kind: input.tail_kind,
            replaceable_start_row: input.top_row,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        rows_budget_unused: tail.rows_budget_unused,
        replaceable_line_index: input.replaceable_line_index,
        welcome_decision: WelcomeDecision::None,
        welcome_cut_line: input.welcome_cut_line,
        natural_start_line: tail.start_line,
        original_total_lines: total_lines,
    };
    apply_welcome_cut(input, &mut result);
    result
}

fn apply_welcome_cut(input: BuildInput<'_>, result: &mut BuildResult) {
    let Some(welcome_cut_line) = input.welcome_cut_line else {
        return;
    };
    let total_lines = input.line_visual_rows.len();
    if result.selection.start_line == 0 || welcome_cut_line >= total_lines {
        return;
    }

    let welcome_rows = sum_visual_rows(input.line_visual_rows, 0, welcome_cut_line);
    let suffix_start = if welcome_rows < input.visible_rows {
        suffix_start_for_rows_budget(
            input.line_visual_rows,
            welcome_cut_line,
            total_lines,
            input.visible_rows - welcome_rows,
        )
    } else {
        total_lines
    };
    if suffix_start >= welcome_cut_line && suffix_start < total_lines {
        let selected_line_count = welcome_cut_line + (total_lines - suffix_start);
        result.selection.start_line = 0;
        result.selection.partial_skip_rows = 0;
        result.selection.line_count = selected_line_count;
        result.selection.split_active = true;
        result.selection.split_prefix_lines = welcome_cut_line;
        result.selection.split_suffix_start_line = suffix_start;
        result.replaceable_line_index = remap_replaceable_line_index(
            result.replaceable_line_index,
            welcome_cut_line,
            suffix_start,
            selected_line_count,
        );
        result.rows_budget_unused = unused_rows_budget_for_split(
            input.line_visual_rows,
            welcome_cut_line,
            suffix_start,
            total_lines,
            input.visible_rows,
        );
        result.welcome_decision = WelcomeDecision::PinnedWelcome;
        return;
    }

    let suffix_tail = select_tail(&input.line_visual_rows[welcome_cut_line..], input.visible_rows);
    result.selection.start_line = welcome_cut_line + suffix_tail.start_line;
    result.selection.partial_skip_rows = suffix_tail.partial_skip_rows;
    result.rows_budget_unused = suffix_tail.rows_budget_unused;
    result.welcome_decision = WelcomeDecision::DroppedPartialWelcome;
}

/// Maps a source line index to its physical viewport row.
#[must_use]
pub fn row_for_line_index(input: RowForLineInput<'_>) -> Option<u16> {
    let selection = input.selection;
    if selection.split_active {
        let mapping = SplitLineMapping::from_selection(selection);
        let target_visible = mapping.selected_index_for_source(input.line_index)?;
        let mut row = selection.top_row;
        for selected_index in 0..target_visible {
            let source_line = mapping.source_line_for_selected(selected_index)?;
            row = row.saturating_add(visual_rows_for_line(hard_line_at(input.bytes, source_line), input.cols));
        }
        return (row <= input.max_row).then_some(row);
    }

    if input.line_index < selection.start_line {
        return None;
    }
    let mut row = selection.top_row;
    let mut skip_rows = selection.partial_skip_rows;
    for line_index in selection.start_line..input.line_index {
        let rows = visual_rows_for_line(hard_line_at(input.bytes, line_index), input.cols);
        if skip_rows >= rows {
            skip_rows -= rows;
            continue;
        }
        row = row.saturating_add(rows - skip_rows);
        skip_rows = 0;
    }
    (row <= input.max_row).then_some(row)
}

/// Maps a selected line index back to its source line index.
#[must_use]
pub fn selected_source_line_index(selection: ViewportSelection, selected_index: usize) -> Option<usize> {
    if !selection.split_active {
        return Some(selected_index);
    }
    SplitLineMapping::from_selection(selection).source_line_for_selected(selected_index)
}

fn select_tail(line_visual_rows: &[u16], visible_rows: u16) -> TailSelection {
    let total_lines = line_visual_rows.len();
    let mut rows_budget = visible_rows;
    let mut start_line = total_lines;
    let mut partial_skip_rows = 0;
    while start_line > 0 {
        let line_rows = line_visual_rows[start_line - 1];
        if line_rows > rows_budget {
            if rows_budget > 0 {
                start_line -= 1;
                partial_skip_rows = line_rows - rows_budget;
                rows_budget = 0;
            }
            break;
        }
        rows_budget -= line_rows;
        start_line -= 1;
    }
    if start_line == total_lines && total_lines > 0 {
        start_line = total_lines - 1;
    }
    TailSelection {
        start_line,
        partial_skip_rows,
        rows_budget_unused: rows_budget,
    }
}

fn remap_replaceable_line_index(
    replaceable_line_index: usize,
    welcome_cut_line: usize,
    suffix_start: usize,
    selected_line_count: usize,
) -> usize {
    SplitLineMapping {
        prefix_lines: welcome_cut_line,
        suffix_start_line: suffix_start,
    }
    .selected_index_for_source(replaceable_line_index)
    .unwrap_or(selected_line_count)
}

fn unused_rows_budget_for_split(
    line_visual_rows: &[u16],
    welcome_cut_line: usize,
    suffix_start: usize,
    total_lines: usize,
    visible_rows: u16,
) -> u16 {
    let mapping = SplitLineMapping {
        prefix_lines: welcome_cut_line,
        suffix_start_line: suffix_start,
    };
    let selected_line_count = welcome_cut_line + (total_lines - suffix_start);
    let mut used = 0_u32;
    for selected_index in 0..selected_line_count {
        let Some(source_line) = mapping.source_line_for_selected(selected_index) else {
            return 0;
        };
        // Below `visible_rows` before this line, so adding one more u16 stays far inside u32.
        used += u32::from(line_visual_rows[source_line]);
        if used >= u32::from(visible_rows) {
            return 0;
        }
    }
    visible_rows - used as u16
}

#[cfg(test)]
mod tests;
