//! Paint-time transcript block rendering.
//!
//! Entries retain semantic content and are reshaped for the active terminal width.

use std::fmt::Write as _;

use crate::retired_settings::PresentationMode;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TableColumnAlign, TablePayload};
use trogonai_harness_text::width::{
    ansi_sequence_end, display_unit_at, prefix_by_width, prefix_by_width_ignoring_ansi, visible_width,
    visible_width_ignoring_ansi,
};
use trogonai_harness_types::{
    CommandOutputReplay, CommandProcessOutcome, NoticeTone, NoticeVisibility, ToolActivityKind, ToolLifecycleId,
    ToolOutcomeKind, ToolPresentationGroupId, UserTurn,
};

use crate::assistant_wrap::{
    gutter_width, prefix_structural_rows, wrap_transcript_assistant_text_with_finality_interruptible,
};
use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::code_highlight::{self, DiffMarkers, Theme as CodeHighlightTheme};
use crate::code_highlight_languages::{self, Painting};
use crate::sgr_state::SgrState;
use crate::user_message_card::UserMessageCard;
use crate::visual_layout::SkillTokenSpan;

pub use crate::transcript_measure::{
    WalkResult, next_cursor_col_for_line, skip_visual_rows_in_line, visual_rows_for_line, walk_text,
};

/// Tracks adjacent command-output blocks while a transcript is assembled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommandOutputDisplayState {
    /// The currently open output block.
    pub open_block: Option<usize>,
    /// The currently open command block.
    pub open_command_block: Option<usize>,
}

/// Theme and ANSI styles supplied by the active surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Styles<'a> {
    /// Style for the legacy system label.
    pub system_notice_label_style: &'a [u8],
    /// Style for ordinary notice text.
    pub system_notice_text_style: &'a [u8],
    /// Terminal reset sequence.
    pub reset_style: &'a [u8],
    /// Dim style.
    pub dim_style: &'a [u8],
    /// Error style.
    pub red_style: &'a [u8],
    /// Cancelled text style.
    pub cancelled_text_style: &'a [u8],
    /// Information notice label style.
    pub notice_information_style: &'a [u8],
    /// Success notice label style.
    pub notice_success_style: &'a [u8],
    /// Warning notice label style.
    pub notice_warning_style: &'a [u8],
    /// Error notice label style.
    pub notice_error_style: &'a [u8],
    /// Cancelled notice label style.
    pub notice_cancelled_style: &'a [u8],
    /// Accent for an added-line count in a grouped file-mutation status.
    pub diff_added_marker_style: &'a [u8],
    /// Accent for a removed-line count in a grouped file-mutation status.
    pub diff_removed_marker_style: &'a [u8],
    /// Syntax highlighting palette.
    pub code_highlight_theme: CodeHighlightTheme,
}

impl Default for Styles<'_> {
    fn default() -> Self {
        Self {
            system_notice_label_style: b"",
            system_notice_text_style: b"",
            reset_style: b"",
            dim_style: b"",
            red_style: b"",
            cancelled_text_style: b"",
            notice_information_style: b"",
            notice_success_style: b"",
            notice_warning_style: b"",
            notice_error_style: b"",
            notice_cancelled_style: b"",
            diff_added_marker_style: b"\x1b[38;5;71m",
            diff_removed_marker_style: b"\x1b[38;5;167m",
            code_highlight_theme: CodeHighlightTheme::Dark,
        }
    }
}

impl<'a> Styles<'a> {
    const fn diff_markers(&self) -> DiffMarkers<'a> {
        DiffMarkers {
            added: self.diff_added_marker_style,
            removed: self.diff_removed_marker_style,
        }
    }
}

/// Why a tool has no ordinary completion detail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolFallbackDisposition {
    /// Execution ended without a reported completion.
    CompletionUnreported,
    /// The tool was not executed.
    NotExecuted,
}

/// Retained detail for one tool transcript entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolDetailRecord {
    /// Transcript entry identity.
    pub entry_id: u32,
    /// Wall-clock time when the detail was recorded, when known.
    pub created_at_ms: i64,
    /// Tool name.
    pub tool_name: String,
    /// Whether command output was captured.
    pub captured_command: bool,
    /// Coarse presentation activity.
    pub activity_kind: Option<ToolActivityKind>,
    /// Serialized call arguments.
    pub arguments_json: Option<String>,
    /// Tool result.
    pub result: Option<String>,
    /// Stored result handle.
    pub result_handle: Option<String>,
    /// Stored command artifact.
    pub command_artifact_handle: Option<String>,
    /// Command replay metadata.
    pub command_output_replay: Option<CommandOutputReplay>,
    /// Process outcome retained for presentation.
    pub command_process_presentation: Option<CommandProcessOutcome>,
    /// Full command text retained for truncated status reprojection.
    pub command_display: Option<String>,
    /// Action label paired with [`Self::command_display`].
    pub command_action_label: Option<String>,
    /// Terminal tool outcome.
    pub outcome: Option<ToolOutcomeKind>,
    /// Fallback disposition.
    pub fallback_disposition: Option<ToolFallbackDisposition>,
    /// Lifecycle identity.
    pub lifecycle_id: Option<ToolLifecycleId>,
    /// Presentation group.
    pub presentation_group_id: Option<ToolPresentationGroupId>,
    /// Command-output entry identity.
    pub command_output_entry_id: Option<u32>,
}

impl ToolDetailRecord {
    /// Whether this record follows captured-command presentation.
    #[must_use]
    pub fn is_captured_command(&self) -> bool {
        self.captured_command || self.tool_name == "run_command"
    }
}

/// What appending expanded detail changed about the output.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FullDetailAppend {
    /// Whether detail was attached.
    pub attached: bool,
    /// Whether attached bytes end in a newline.
    pub ends_with_newline: bool,
}

/// Sink used to interleave full transcript entries with expanded tool detail.
pub trait FullPresentationSink {
    /// Whether an entry is omitted.
    fn skip_entry(&self, entry: &TranscriptEntry, index: usize) -> bool;
    /// Overrides the block kind and bytes for an entry.
    fn override_entry(&mut self, entry: &TranscriptEntry) -> Option<(TranscriptBlockKind, Vec<u8>)>;
    /// Appends bytes that must precede an entry.
    fn before_entry(&mut self, entry_id: u32, output: &mut Vec<u8>);
    /// Appends expanded detail.
    fn append_detail(&mut self, entry_id: u32, output: &mut Vec<u8>) -> FullDetailAppend;
}

/// Raw streamed assistant bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AssistantTurnSegments {
    /// Streamed text, including inline terminal controls.
    pub text: Vec<u8>,
}

/// Classification for byte-shaped entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawEntryClass {
    /// Welcome banner.
    Welcome,
    /// Turn timing summary.
    TurnSummary,
    /// Tool lifecycle status.
    ToolStatus,
    /// Command output.
    CommandOutput,
    /// Diff panel.
    DiffBlock,
    /// Resolved question.
    QuestionResolution,
    /// Turn-level cancellation notice.
    TurnCancellation,
    /// Subagent status.
    SubagentStatus,
    /// Unclassified bytes.
    UnknownRaw,
}

/// Spacing and footer class of a rendered block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptBlockKind {
    /// Submitted user turn.
    UserTurn,
    /// Assistant prose.
    AssistantTurn,
    /// Assistant table.
    AssistantTable,
    /// Assistant code block.
    AssistantCodeBlock,
    /// Assistant thematic rule.
    AssistantThematicRule,
    /// Turn summary.
    TurnSummary,
    /// Welcome banner.
    Welcome,
    /// Tool status.
    ToolStatus,
    /// Command output.
    CommandOutput,
    /// Diff block.
    DiffBlock,
    /// Informational notice.
    SystemNotice,
    /// Error notice.
    ErrorNotice,
    /// Cancellation notice.
    CancelNotice,
    /// Subagent status.
    SubagentStatus,
    /// Unknown raw block.
    UnknownRaw,
}

/// Semantic class attached to provenance.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TranscriptEntryClass {
    /// Submitted user turn.
    UserTurn,
    /// Assistant prose.
    AssistantTurn,
    /// Assistant table.
    AssistantTable,
    /// Assistant code block.
    AssistantCodeBlock,
    /// Assistant thematic rule.
    AssistantThematicRule,
    /// Welcome banner.
    Welcome,
    /// Turn summary.
    TurnSummary,
    /// Tool status.
    ToolStatus,
    /// Command output.
    CommandOutput,
    /// Diff block.
    DiffBlock,
    /// System notice.
    SystemNotice,
    /// Context-only notice.
    ContextNotice,
    /// Error notice.
    ErrorNotice,
    /// Cancellation notice.
    CancelNotice,
    /// Subagent status.
    SubagentStatus,
    /// Unknown raw bytes.
    UnknownRaw,
}

/// Which part of a projected entry one hard line represents.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ProjectionPart {
    /// Primary entry body.
    #[default]
    Body,
    /// Compact tool-group header row.
    GroupHeader,
    /// Compact tool-group child row.
    GroupChild,
    /// Compact tool-group cancellation row.
    GroupCancel,
}

/// Origin of one prepared transcript line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineProvenance {
    /// A retained entry.
    Entry {
        /// Entry identity.
        entry_id: u32,
        /// Entry semantic class.
        entry_class: TranscriptEntryClass,
        /// Which projected part this line represents.
        projection_part: ProjectionPart,
    },
    /// Blank row separating blocks.
    BlockSeparator,
    /// Blank row moved to the flow boundary.
    BoundaryBlank,
    /// Continuation introduced by a row cap.
    CappedContinuation,
    /// Folded command output.
    FoldedCommandOutput {
        /// Entry identity when known.
        entry_id: Option<u32>,
        /// Standard stream.
        stream: CommandOutputStream,
    },
    /// No source was available.
    Unattributed,
    /// Placeholder for an empty transcript.
    EmptyTranscript,
}

/// Command output stream retained in provenance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandOutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// Source attached to one physical viewport row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RowProvenance {
    /// One-based physical row.
    pub row: u16,
    /// Logical line source.
    pub source: LineProvenance,
}

/// Maps a raw entry class to its spacing kind.
#[must_use]
pub const fn block_kind_for_raw_class(class: RawEntryClass) -> TranscriptBlockKind {
    match class {
        RawEntryClass::Welcome => TranscriptBlockKind::Welcome,
        RawEntryClass::TurnSummary => TranscriptBlockKind::TurnSummary,
        RawEntryClass::ToolStatus => TranscriptBlockKind::ToolStatus,
        RawEntryClass::CommandOutput => TranscriptBlockKind::CommandOutput,
        RawEntryClass::DiffBlock => TranscriptBlockKind::DiffBlock,
        RawEntryClass::QuestionResolution | RawEntryClass::TurnCancellation => TranscriptBlockKind::CancelNotice,
        RawEntryClass::SubagentStatus => TranscriptBlockKind::SubagentStatus,
        RawEntryClass::UnknownRaw => TranscriptBlockKind::UnknownRaw,
    }
}

/// Maps a notice tone to its spacing kind.
#[must_use]
pub const fn block_kind_for_notice_tone(tone: NoticeTone) -> TranscriptBlockKind {
    match tone {
        NoticeTone::Information | NoticeTone::Success | NoticeTone::Warning | NoticeTone::Neutral => {
            TranscriptBlockKind::SystemNotice
        }
        NoticeTone::Error => TranscriptBlockKind::ErrorNotice,
        NoticeTone::Cancelled => TranscriptBlockKind::CancelNotice,
    }
}

/// Policy for blank rows between neighboring blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockGapPolicy {
    /// Default blank row count.
    pub default_gap_rows: u16,
}

impl BlockGapPolicy {
    /// Returns the blank rows between two kinds.
    #[must_use]
    pub const fn gap_between(self, previous: TranscriptBlockKind, next: TranscriptBlockKind) -> u16 {
        match (previous, next) {
            (TranscriptBlockKind::ToolStatus, TranscriptBlockKind::CommandOutput)
            | (TranscriptBlockKind::CommandOutput, TranscriptBlockKind::CommandOutput)
            | (TranscriptBlockKind::SubagentStatus, TranscriptBlockKind::SubagentStatus) => 0,
            _ => self.default_gap_rows,
        }
    }
}

mod constants;
use constants::CODE_PANEL_RULE;
pub use constants::DEFAULT_BLOCK_GAP_POLICY;

/// Returns blank rows between neighboring blocks.
#[must_use]
pub const fn block_gap_rows_between(previous: TranscriptBlockKind, next: TranscriptBlockKind) -> u16 {
    DEFAULT_BLOCK_GAP_POLICY.gap_between(previous, next)
}

/// Byte override for a retained entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryRenderOverride<'a> {
    /// Entry identity.
    pub entry_id: u32,
    /// Replacement spacing kind.
    pub kind: TranscriptBlockKind,
    /// Replacement bytes.
    pub bytes: &'a [u8],
    /// Logical source for each replacement hard line.
    pub line_provenance: &'a [LineProvenance],
}

/// Projection action for one retained entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryRenderAction<'a> {
    /// Render normally.
    Keep,
    /// Omit the entry.
    Hide,
    /// Render replacement bytes.
    Override {
        /// Replacement spacing kind.
        kind: TranscriptBlockKind,
        /// Replacement bytes.
        bytes: &'a [u8],
        /// Logical source for each replacement hard line.
        line_provenance: &'a [LineProvenance],
    },
}

/// One retained semantic transcript entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TranscriptEntry {
    /// Fixed byte-shaped content.
    RawBytes {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Retained bytes.
        bytes: Vec<u8>,
        /// Byte class.
        class: RawEntryClass,
        /// Whether lifecycle replacement is still possible.
        lifecycle_pinned: bool,
    },
    /// Semantic notice rendered at paint time.
    SemanticNotice {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Notice topic.
        topic: String,
        /// Notice tone.
        tone: NoticeTone,
        /// Notice body.
        body: String,
        /// Presentation visibility.
        visibility: NoticeVisibility,
        /// Whether a producer will replace this entry.
        pending_replacement: bool,
    },
    /// Submitted user turn.
    UserTurn {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Logical turn.
        turn: UserTurn,
        /// Selected skill spans.
        skill_tokens: Vec<SkillTokenSpan>,
    },
    /// Streamed assistant prose.
    AssistantTurn {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Streamed segments.
        segments: AssistantTurnSegments,
    },
    /// Completed assistant table.
    AssistantTable {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Parsed table.
        table: TablePayload,
    },
    /// Completed assistant code block.
    AssistantCodeBlock {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
        /// Literal block.
        block: CodeBlockPayload,
    },
    /// Completed thematic rule.
    AssistantThematicRule {
        /// Entry identity.
        id: u32,
        /// Creation time in Unix milliseconds.
        created_at_ms: i64,
        /// Whether compact presentation hides this entry inline.
        inline_hidden: bool,
    },
}

impl TranscriptEntry {
    /// Entry identity.
    #[must_use]
    pub const fn id(&self) -> u32 {
        match self {
            Self::RawBytes { id, .. }
            | Self::SemanticNotice { id, .. }
            | Self::UserTurn { id, .. }
            | Self::AssistantTurn { id, .. }
            | Self::AssistantTable { id, .. }
            | Self::AssistantCodeBlock { id, .. }
            | Self::AssistantThematicRule { id, .. } => *id,
        }
    }

    /// Creation time in Unix milliseconds.
    #[must_use]
    pub const fn created_at_ms(&self) -> i64 {
        match self {
            Self::RawBytes { created_at_ms, .. }
            | Self::SemanticNotice { created_at_ms, .. }
            | Self::UserTurn { created_at_ms, .. }
            | Self::AssistantTurn { created_at_ms, .. }
            | Self::AssistantTable { created_at_ms, .. }
            | Self::AssistantCodeBlock { created_at_ms, .. }
            | Self::AssistantThematicRule { created_at_ms, .. } => *created_at_ms,
        }
    }

    /// Hides this entry from compact inline presentation.
    pub fn hide_inline(&mut self) {
        match self {
            Self::RawBytes { inline_hidden, .. }
            | Self::SemanticNotice { inline_hidden, .. }
            | Self::UserTurn { inline_hidden, .. }
            | Self::AssistantTurn { inline_hidden, .. }
            | Self::AssistantTable { inline_hidden, .. }
            | Self::AssistantCodeBlock { inline_hidden, .. }
            | Self::AssistantThematicRule { inline_hidden, .. } => *inline_hidden = true,
        }
    }
}

fn block_kind_for_entry(entry: &TranscriptEntry) -> TranscriptBlockKind {
    match entry {
        TranscriptEntry::RawBytes { class, .. } => block_kind_for_raw_class(*class),
        TranscriptEntry::SemanticNotice { tone, .. } => block_kind_for_notice_tone(*tone),
        TranscriptEntry::UserTurn { .. } => TranscriptBlockKind::UserTurn,
        TranscriptEntry::AssistantTurn { .. } => TranscriptBlockKind::AssistantTurn,
        TranscriptEntry::AssistantTable { .. } => TranscriptBlockKind::AssistantTable,
        TranscriptEntry::AssistantCodeBlock { .. } => TranscriptBlockKind::AssistantCodeBlock,
        TranscriptEntry::AssistantThematicRule { .. } => TranscriptBlockKind::AssistantThematicRule,
    }
}

/// Whether an entry belongs in compact presentation.
#[must_use]
pub fn is_entry_visible_in_compact_presentation(entry: &TranscriptEntry) -> bool {
    match entry {
        TranscriptEntry::SemanticNotice {
            inline_hidden,
            visibility,
            ..
        } => !inline_hidden && *visibility == NoticeVisibility::CompactAndFull,
        TranscriptEntry::RawBytes { inline_hidden, .. }
        | TranscriptEntry::UserTurn { inline_hidden, .. }
        | TranscriptEntry::AssistantTurn { inline_hidden, .. }
        | TranscriptEntry::AssistantTable { inline_hidden, .. }
        | TranscriptEntry::AssistantCodeBlock { inline_hidden, .. }
        | TranscriptEntry::AssistantThematicRule { inline_hidden, .. } => !inline_hidden,
    }
}

/// Returns an entry's provenance class.
#[must_use]
pub fn entry_class_for_entry(entry: &TranscriptEntry) -> TranscriptEntryClass {
    match entry {
        TranscriptEntry::UserTurn { .. } => TranscriptEntryClass::UserTurn,
        TranscriptEntry::AssistantTurn { .. } => TranscriptEntryClass::AssistantTurn,
        TranscriptEntry::AssistantTable { .. } => TranscriptEntryClass::AssistantTable,
        TranscriptEntry::AssistantCodeBlock { .. } => TranscriptEntryClass::AssistantCodeBlock,
        TranscriptEntry::AssistantThematicRule { .. } => TranscriptEntryClass::AssistantThematicRule,
        TranscriptEntry::SemanticNotice { topic, tone, .. } => match tone {
            NoticeTone::Information | NoticeTone::Success | NoticeTone::Warning | NoticeTone::Neutral => {
                if topic.eq_ignore_ascii_case("context") {
                    TranscriptEntryClass::ContextNotice
                } else {
                    TranscriptEntryClass::SystemNotice
                }
            }
            NoticeTone::Error => TranscriptEntryClass::ErrorNotice,
            NoticeTone::Cancelled => TranscriptEntryClass::CancelNotice,
        },
        TranscriptEntry::RawBytes { class, .. } => match class {
            RawEntryClass::Welcome => TranscriptEntryClass::Welcome,
            RawEntryClass::TurnSummary => TranscriptEntryClass::TurnSummary,
            RawEntryClass::ToolStatus => TranscriptEntryClass::ToolStatus,
            RawEntryClass::CommandOutput => TranscriptEntryClass::CommandOutput,
            RawEntryClass::DiffBlock => TranscriptEntryClass::DiffBlock,
            RawEntryClass::QuestionResolution | RawEntryClass::TurnCancellation => TranscriptEntryClass::CancelNotice,
            RawEntryClass::SubagentStatus => TranscriptEntryClass::SubagentStatus,
            RawEntryClass::UnknownRaw => TranscriptEntryClass::UnknownRaw,
        },
    }
}

fn ansi_end(bytes: &[u8], start: usize) -> usize {
    let Ok(text) = std::str::from_utf8(bytes) else {
        if bytes.get(start) != Some(&0x1b) {
            return start;
        }
        let mut end = start + 1;
        while end < bytes.len() {
            if (b'@'..=b'~').contains(&bytes[end]) || bytes[end] == 0x07 {
                return end + 1;
            }
            if bytes[end] == b'\\' && bytes.get(end.wrapping_sub(1)) == Some(&0x1b) {
                return end + 1;
            }
            end += 1;
        }
        return bytes.len();
    };
    ansi_sequence_end(text, start)
}

fn byte_unit(bytes: &[u8], start: usize) -> (usize, usize) {
    let suffix = &bytes[start..];
    let valid = std::str::from_utf8(suffix).map_or_else(|error| error.valid_up_to(), str::len);
    if valid == 0 {
        return (1, 1);
    }
    let text = std::str::from_utf8(&suffix[..valid]).expect("valid UTF-8 prefix");
    let unit = display_unit_at(text, 0);
    (unit.byte_len(), unit.cell_width())
}

fn byte_visible_width(bytes: &[u8]) -> usize {
    let mut width = 0;
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x1b {
            cursor = ansi_end(bytes, cursor);
            continue;
        }
        let (len, cells) = byte_unit(bytes, cursor);
        width += cells;
        cursor += len;
    }
    width
}

fn byte_prefix_by_width(bytes: &[u8], budget: usize) -> usize {
    let mut width = 0;
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x1b {
            cursor = ansi_end(bytes, cursor);
            continue;
        }
        let (len, cells) = byte_unit(bytes, cursor);
        if width + cells > budget {
            break;
        }
        width += cells;
        cursor += len;
    }
    cursor
}

fn tool_status_omission_marker(cols: u16) -> &'static [u8] {
    match cols {
        0 => b"",
        1 => b".",
        2 => b"..",
        _ => b"...",
    }
}

fn status_line(bytes: &[u8], start: usize, width: usize) -> (usize, usize, bool) {
    if width == 0 {
        return (start, start, false);
    }
    let mut cursor = start;
    let mut cells = 0;
    let mut wrap = None;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x1b {
            cursor = ansi_end(bytes, cursor);
            continue;
        }
        if matches!(bytes[cursor], b'\r' | b'\n') {
            let next = if bytes[cursor] == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
                cursor + 2
            } else {
                cursor + 1
            };
            return (cursor, next, true);
        }
        if matches!(bytes[cursor], b' ' | b'\t') {
            let mut next = cursor + 1;
            while matches!(bytes.get(next), Some(b' ' | b'\t')) {
                next += 1;
            }
            wrap = Some((cursor, next));
        }
        let (len, unit_width) = byte_unit(bytes, cursor);
        if cells + unit_width > width {
            return wrap.map_or((cursor, cursor, false), |(end, next)| (end, next, false));
        }
        cells += unit_width;
        cursor += len;
    }
    (cursor, cursor, false)
}

fn append_sgr_replay(output: &mut Vec<u8>, text: &[u8]) {
    let mut cursor = 0;
    let mut reset = false;
    while cursor < text.len() {
        if text[cursor] != 0x1b {
            cursor += 1;
            continue;
        }
        let end = ansi_end(text, cursor);
        if end <= cursor {
            cursor += 1;
            continue;
        }
        let sequence = &text[cursor..end];
        if sequence.starts_with(b"\x1b[") && sequence.ends_with(b"m") {
            if !reset {
                output.extend_from_slice(b"\x1b[0m");
                reset = true;
            }
            output.extend_from_slice(sequence);
        }
        cursor = end;
    }
}

fn tool_status_needs_preview(text: &[u8], cols: u16) -> bool {
    if cols == 0 || text.is_empty() {
        return false;
    }
    if !text.contains(&0x1b)
        && text.len() <= usize::from(cols)
        && text.iter().filter(|byte| **byte == b'\n' || **byte == b'\r').count() <= 1
    {
        return false;
    }
    let (end, next, _) = status_line(text, 0, usize::from(cols));
    end < text.len() || next < text.len()
}

fn format_tool_status_preview(text: &[u8], cols: u16) -> Vec<u8> {
    if cols == 0 || text.is_empty() {
        return Vec::new();
    }
    let (first_end, first_next, first_hard) = status_line(text, 0, usize::from(cols));
    let mut output = text[..first_end].to_vec();
    if first_next >= text.len() {
        if first_hard {
            output.push(b'\n');
        }
        return output;
    }
    output.push(b'\n');
    append_sgr_replay(&mut output, &text[..first_end]);
    let indent = usize::from(cols >= 6) * 2;
    output.resize(output.len() + indent, b' ');
    let marker = tool_status_omission_marker(cols);
    let available = usize::from(cols).saturating_sub(indent);
    let (second_end, second_next, second_hard) = status_line(text, first_next, available);
    if second_next >= text.len() {
        output.extend_from_slice(&text[first_next..second_end]);
        if second_hard {
            output.push(b'\n');
        }
        return output;
    }
    let clipped = byte_prefix_by_width(&text[first_next..], available.saturating_sub(marker.len()));
    output.extend_from_slice(&text[first_next..first_next + clipped]);
    output.extend_from_slice(marker);
    if text.contains(&0x1b) {
        output.extend_from_slice(b"\x1b[0m");
    }
    output
}

/// Renders a typed command status as one clipped physical row.
#[must_use]
pub fn format_compact_command_status(text: &[u8], cols: u16) -> Vec<u8> {
    if cols == 0 || text.is_empty() {
        return Vec::new();
    }
    let line_end = text
        .iter()
        .position(|byte| matches!(byte, b'\r' | b'\n'))
        .unwrap_or(text.len());
    let preserve_newline = matches!(text.last(), Some(b'\r' | b'\n'));
    if line_end == text.len() && byte_visible_width(text) <= usize::from(cols) {
        return text.to_vec();
    }
    let end = byte_prefix_by_width(&text[..line_end], usize::from(cols.saturating_sub(1)));
    let mut output = text[..end].to_vec();
    output.extend_from_slice("…".as_bytes());
    if output.contains(&0x1b) {
        output.extend_from_slice(b"\x1b[0m");
    }
    if preserve_newline {
        output.push(b'\n');
    }
    output
}

fn format_full_tool_status(text: &[u8], cols: u16) -> Vec<u8> {
    let mut output = Vec::new();
    let mut start = 0;
    let mut continuation = false;
    while start < text.len() && cols > 0 {
        let indent = if continuation && cols >= 6 { 2 } else { 0 };
        let (end, next, hard) = status_line(text, start, usize::from(cols) - indent);
        if continuation {
            output.push(b'\n');
            append_sgr_replay(&mut output, &text[..start]);
            output.resize(output.len() + indent, b' ');
        }
        output.extend_from_slice(&text[start..end]);
        start = next.max(end);
        if start == end {
            let (len, _) = byte_unit(text, start);
            output.push(b'?');
            start += len;
        }
        continuation = true;
        if hard && start == text.len() {
            output.push(b'\n');
        }
    }
    output
}

/// Word-wraps one expanded tool row for the full transcript without dropping
/// any of its text. Each continuation row starts with `continuation_prefix`
/// in the default style, then reopens the attributes active at the wrap
/// point from tracked state, so output stays linear in the row length;
/// styles the tracked state does not cover, such as backgrounds, are not
/// reopened. A prefix that leaves no room for content is omitted, and a wide
/// character that cannot fit leaves a `?` marker.
#[must_use]
pub fn wrap_full_tool_status(text: &[u8], cols: u16, continuation_prefix: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    if cols == 0 || text.is_empty() {
        return output;
    }
    let prefix_width = byte_visible_width(continuation_prefix);
    let prefix: &[u8] = if prefix_width < usize::from(cols) {
        continuation_prefix
    } else {
        b""
    };
    let indent = if prefix.is_empty() { 0 } else { prefix_width };
    let mut style = SgrState::new();
    let mut styled = false;
    let mut start = 0;
    let mut continuation = false;
    while start < text.len() {
        let width = usize::from(cols) - if continuation { indent } else { 0 };
        let (end, next, hard) = status_line(text, start, width);
        if continuation {
            output.push(b'\n');
            if styled {
                output.extend_from_slice(b"\x1b[0m");
            }
            output.extend_from_slice(prefix);
            if style.is_active() {
                let mut reopen = [0; 128];
                let written = style.write_opens(&mut reopen);
                output.extend_from_slice(&reopen[..written]);
            }
        }
        output.extend_from_slice(&text[start..end]);
        let next = if next > start {
            next
        } else if end > start {
            end
        } else {
            output.push(b'?');
            start + byte_unit(text, start).0
        };
        styled |= track_tool_status_style(&mut style, &text[start..next]);
        start = next;
        continuation = true;
        if hard && start == text.len() {
            output.push(b'\n');
        }
    }
    output
}

fn track_tool_status_style(style: &mut SgrState, text: &[u8]) -> bool {
    let mut styled = false;
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].iter().position(|byte| *byte == 0x1b) {
        let escape = cursor + offset;
        let end = ansi_end(text, escape).max(escape + 1);
        let sequence = &text[escape..end];
        if sequence.len() > 2 && sequence[1] == b'[' && sequence.ends_with(b"m") {
            styled = true;
            style.apply(sequence);
        }
        cursor = end;
    }
    styled
}

fn diff_prefix(line: &[u8]) -> Option<(usize, u16)> {
    let text = std::str::from_utf8(line).ok()?;
    let plain = strip_ansi(text);
    let bytes = plain.as_bytes();
    if !bytes.starts_with("  │ ".as_bytes()) {
        return None;
    }
    let mut cursor = "  │ ".len();
    while bytes.get(cursor) == Some(&b' ') {
        cursor += 1;
    }
    let digits = cursor;
    while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
        cursor += 1;
    }
    if cursor == digits || bytes.get(cursor) != Some(&b' ') {
        return None;
    }
    cursor += 1;
    if !matches!(bytes.get(cursor), Some(b'+' | b'-' | b' ')) {
        return None;
    }
    cursor += 1;
    if bytes.get(cursor) != Some(&b' ') {
        return None;
    }
    cursor += 1;
    let plain_prefix = &plain[..cursor];
    let mut source_cursor = 0;
    let mut visible = 0;
    while source_cursor < text.len() && visible < plain_prefix.len() {
        if text.as_bytes()[source_cursor] == 0x1b {
            source_cursor = ansi_sequence_end(text, source_cursor);
        } else {
            let unit = display_unit_at(text, source_cursor);
            source_cursor += unit.byte_len();
            visible += unit.byte_len();
        }
    }
    Some((source_cursor, u16::try_from(visible_width(plain_prefix)).ok()?))
}

pub(crate) fn strip_ansi(text: &str) -> String {
    let mut plain = String::new();
    let mut cursor = 0;
    while cursor < text.len() {
        if text.as_bytes()[cursor] == 0x1b {
            cursor = ansi_sequence_end(text, cursor);
        } else {
            let scalar = text[cursor..].chars().next().expect("character");
            plain.push(scalar);
            cursor += scalar.len_utf8();
        }
    }
    plain
}

/// Reflows logical diff rows inside their retained gutter.
#[must_use]
pub fn reflow_diff_block(text: &[u8], cols: u16) -> Vec<u8> {
    if cols == 0 || text.is_empty() {
        return text.to_vec();
    }
    let mut output = Vec::new();
    for segment in text.split_inclusive(|byte| *byte == b'\n') {
        let newline = segment.ends_with(b"\n");
        let line = segment.strip_suffix(b"\n").unwrap_or(segment);
        let Some((text_start, prefix_width)) = diff_prefix(line) else {
            output.extend_from_slice(segment);
            continue;
        };
        if prefix_width >= cols {
            output.extend_from_slice(segment);
            continue;
        }
        output.extend_from_slice(&line[..text_start]);
        let mut remaining = &line[text_start..];
        let available = usize::from(cols - prefix_width);
        while byte_visible_width(remaining) > available {
            let end = byte_prefix_by_width(remaining, available);
            output.extend_from_slice(&remaining[..end]);
            output.extend_from_slice(b"\x1b[0m\n  \xe2\x94\x82 ");
            output.resize(output.len() + usize::from(prefix_width.saturating_sub(4)), b' ');
            remaining = &remaining[end..];
        }
        output.extend_from_slice(remaining);
        if newline {
            output.push(b'\n');
        }
    }
    output
}

/// Renders a parsed table at the active width as a boxed grid whose cells wrap
/// onto extra lines when the natural layout is wider than `cols`. Stacked
/// `header: value` fields are used only when even the narrowest legible grid
/// cannot fit.
#[must_use]
pub fn render_table_for_transcript(table: &TablePayload, cols: u16) -> Vec<u8> {
    if table.rows.is_empty() || table.column_count == 0 {
        return Vec::new();
    }
    if cols <= 2 {
        return render_unboxed_table(table, cols).into_bytes();
    }
    let measures = crate::transcript_table::measure_columns(table);
    match crate::transcript_table::fit_column_widths(&measures, usize::from(cols)) {
        Some(widths) => render_boxed_grid(table, &widths).into_bytes(),
        None => render_boxed_vertical(table, cols).into_bytes(),
    }
}

fn table_border(output: &mut String, left: char, middle: char, right: char, widths: &[usize]) {
    output.push(left);
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            output.push(middle);
        }
        output.extend(std::iter::repeat_n('─', width + 2));
    }
    output.push(right);
    output.push('\n');
}

fn render_boxed_grid(table: &TablePayload, widths: &[usize]) -> String {
    let mut output = String::new();
    table_border(&mut output, '┌', '┬', '┐', widths);
    for (row_index, row) in table.rows.iter().enumerate() {
        let header = row_index == 0;
        let cells: Vec<_> = (0..widths.len())
            .map(|column| {
                let cell = row.cells.get(column).map_or("", String::as_str);
                crate::transcript_table::wrap_cell(cell, widths[column])
            })
            .collect();
        let row_height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for line_index in 0..row_height {
            output.push('│');
            for (column, (width, lines)) in widths.iter().copied().zip(&cells).enumerate() {
                output.push(' ');
                if let Some(line) = lines.get(line_index) {
                    let pad = width.saturating_sub(line.width());
                    let alignment = if header {
                        TableColumnAlign::Left
                    } else {
                        table.alignments.get(column).copied().unwrap_or_default()
                    };
                    let left = match alignment {
                        TableColumnAlign::Left => 0,
                        TableColumnAlign::Right => pad,
                        TableColumnAlign::Center => pad / 2,
                    };
                    output.extend(std::iter::repeat_n(' ', left));
                    line.write(&mut output, header);
                    output.extend(std::iter::repeat_n(' ', pad - left));
                } else {
                    output.extend(std::iter::repeat_n(' ', width));
                }
                output.push_str(" │");
            }
            output.push('\n');
        }
        if row_index + 1 < table.rows.len() {
            table_border(&mut output, '├', '┼', '┤', widths);
        }
    }
    table_border(&mut output, '└', '┴', '┘', widths);
    output
}

fn render_boxed_vertical(table: &TablePayload, cols: u16) -> String {
    let inner = usize::from(cols - 2);
    let mut output = format!("┌{}┐\n", "─".repeat(inner));
    let Some(header) = table.rows.first() else {
        return output;
    };
    for (row_index, row) in table.rows.iter().skip(1).enumerate() {
        for column in 0..table.column_count {
            let field = format!(
                "{}: {}",
                header.cells.get(column).map_or("", String::as_str),
                row.cells.get(column).map_or("", String::as_str)
            );
            let mut remaining = field.as_str();
            while !remaining.is_empty() {
                let prefix = prefix_by_width_ignoring_ansi(remaining, inner);
                let (shown, consumed) = if prefix.is_empty() {
                    ("?", display_unit_at(remaining, 0).byte_len())
                } else {
                    (prefix, prefix.len())
                };
                let pad = inner.saturating_sub(visible_width_ignoring_ansi(shown));
                let _ = writeln!(output, "│{shown}{}│", " ".repeat(pad));
                remaining = &remaining[consumed..];
            }
        }
        if row_index + 2 < table.rows.len() {
            let _ = writeln!(output, "├{}┤", "─".repeat(inner));
        }
    }
    let _ = writeln!(output, "└{}┘", "─".repeat(inner));
    output
}

fn render_unboxed_table(table: &TablePayload, cols: u16) -> String {
    let Some(header) = table.rows.first() else {
        return String::new();
    };
    let mut output = String::new();
    for row in table.rows.iter().skip(1) {
        for column in 0..table.column_count {
            let field = format!(
                "{}: {}",
                header.cells.get(column).map_or("", String::as_str),
                row.cells.get(column).map_or("", String::as_str)
            );
            output.push_str(prefix_by_width(&field, usize::from(cols)));
            output.push('\n');
        }
    }
    output
}

/// Renders a semantic code block using the dark palette.
#[must_use]
pub fn render_code_block_for_transcript(block: &CodeBlockPayload, cols: u16) -> Vec<u8> {
    let styles = Styles::default();
    render_code_block_with_theme(block, cols, CodeHighlightTheme::Dark, styles.diff_markers())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CodeStyle {
    foreground: Option<Vec<u8>>,
}

impl CodeStyle {
    fn apply(&mut self, text: &[u8]) {
        let mut index = 0;
        while index < text.len() {
            if text[index] == 0x1b {
                let end = ansi_end(text, index);
                if end > index {
                    self.apply_sequence(&text[index..end]);
                    index = end;
                    continue;
                }
            }
            let (len, _) = byte_unit(text, index);
            index += len;
        }
    }

    fn apply_sequence(&mut self, sequence: &[u8]) {
        if sequence.len() < 4 || sequence[0] != 0x1b || sequence[1] != b'[' || sequence[sequence.len() - 1] != b'm' {
            return;
        }
        if std::str::from_utf8(sequence).is_ok_and(|open| trogonai_harness_text::theme::sgr_has_param(open, "38")) {
            self.foreground = Some(sequence.to_vec());
        } else if sequence == b"\x1b[39m" || sequence == b"\x1b[0m" {
            self.foreground = None;
        }
    }
}

fn first_code_glyph(text: &[u8]) -> Option<(usize, usize, usize)> {
    let mut index = 0;
    while index < text.len() {
        if text[index] == 0x1b {
            let end = ansi_end(text, index);
            if end > index {
                index = end;
                continue;
            }
        }
        let (len, width) = byte_unit(text, index);
        if width > 0 {
            return Some((index, len, width));
        }
        index += len;
    }
    None
}

fn max_code_line_width(code: &[u8]) -> usize {
    let mut max_width = 0;
    let mut start = 0;
    while start < code.len() {
        let end = code[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(code.len(), |relative| start + relative);
        max_width = max_width.max(byte_visible_width(&code[start..end]));
        if end == code.len() {
            break;
        }
        start = end + 1;
    }
    max_width
}

fn code_panel_width(max_code_width: usize, language: &str, cols: u16) -> usize {
    let label_width = if language.is_empty() {
        0
    } else {
        visible_width(language).min(usize::from(cols).saturating_sub(4))
    };
    usize::from(cols).min(6.max(max_code_width.max(label_width + 4)))
}

fn append_code_panel_header(output: &mut Vec<u8>, panel_width: usize, language: &str) {
    let label_limit = panel_width.saturating_sub(4);
    let label_prefix = prefix_by_width(language, label_limit);
    let label = if label_prefix.is_empty() { "?" } else { label_prefix };
    let label_width = visible_width(label);
    output.extend_from_slice(b"\x1b[2m");
    output.extend_from_slice(CODE_PANEL_RULE);
    output.push(b' ');
    output.extend_from_slice(label.as_bytes());
    output.push(b' ');
    for _ in 0..panel_width.saturating_sub(3 + label_width) {
        output.extend_from_slice(CODE_PANEL_RULE);
    }
    output.extend_from_slice(b"\x1b[22m\n");
}

fn append_code_panel_rule(output: &mut Vec<u8>, panel_width: usize) {
    output.extend_from_slice(b"\x1b[2m");
    for _ in 0..panel_width {
        output.extend_from_slice(CODE_PANEL_RULE);
    }
    output.extend_from_slice(b"\x1b[22m\n");
}

fn append_code_row(output: &mut Vec<u8>, leading: &[u8], before: &CodeStyle, content: &[u8], after: &CodeStyle) {
    output.extend_from_slice(leading);
    if let Some(foreground) = &before.foreground {
        output.extend_from_slice(foreground);
    }
    output.extend_from_slice(content);
    if after.foreground.is_some() {
        output.extend_from_slice(b"\x1b[0m");
    }
    output.push(b'\n');
}

fn leading_code_indent(line: &[u8]) -> &[u8] {
    let mut index = 0;
    while index < line.len() && (line[index] == b' ' || line[index] == b'\t') {
        index += 1;
    }
    &line[..index]
}

fn append_code_panel_line(output: &mut Vec<u8>, line: &[u8], panel_width: usize) {
    let indent = leading_code_indent(line);
    let indent_width = byte_visible_width(indent);
    let mut remaining = line;
    let mut continuation = false;
    let mut style = CodeStyle::default();
    if remaining.is_empty() {
        output.push(b'\n');
        return;
    }
    while !remaining.is_empty() {
        let continuation_indent = if continuation && indent_width < panel_width {
            indent
        } else {
            b""
        };
        let available_width = panel_width.saturating_sub(byte_visible_width(continuation_indent));
        let mut prefix_len = byte_prefix_by_width(remaining, available_width);
        if first_code_glyph(&remaining[..prefix_len]).is_none() {
            let Some((start, len, width)) = first_code_glyph(remaining) else {
                style.apply(remaining);
                break;
            };
            if width > available_width {
                let mut fallback_style = style;
                fallback_style.apply(&remaining[..start]);
                append_code_row(output, continuation_indent, &fallback_style, b"?", &fallback_style);
                style = fallback_style;
                remaining = &remaining[start + len..];
                continuation = true;
                continue;
            }
            prefix_len = start + len;
        }
        let row_style = style.clone();
        style.apply(&remaining[..prefix_len]);
        append_code_row(
            output,
            continuation_indent,
            &row_style,
            &remaining[..prefix_len],
            &style,
        );
        remaining = &remaining[prefix_len..];
        continuation = true;
    }
}

fn render_code_block_with_theme(
    block: &CodeBlockPayload,
    cols: u16,
    theme: CodeHighlightTheme,
    markers: DiffMarkers<'_>,
) -> Vec<u8> {
    if cols == 0 {
        return Vec::new();
    }
    let profile = if block.language.is_empty() {
        code_highlight_languages::infer(block.code.as_bytes())
    } else {
        code_highlight_languages::resolve(block.language.as_bytes())
    };
    let language = if block.language.is_empty() {
        profile.map_or("", |resolved| resolved.label)
    } else {
        block.language.as_str()
    };
    let styled = profile.map_or_else(
        || block.code.as_bytes().to_vec(),
        |resolved| match resolved.painting {
            Painting::Tokens => code_highlight::highlight(block.code.as_bytes(), resolved, theme),
            Painting::DiffLines => code_highlight::highlight_diff(block.code.as_bytes(), theme, markers),
        },
    );
    if cols <= 5 {
        return render_unboxed_code(&styled, cols);
    }
    let panel_width = code_panel_width(max_code_line_width(block.code.as_bytes()), language, cols);
    let mut output = Vec::new();
    if language.is_empty() {
        append_code_panel_rule(&mut output, panel_width);
    } else {
        append_code_panel_header(&mut output, panel_width, language);
    }
    let mut start = 0;
    let mut emitted_line = false;
    while start < styled.len() {
        let end = styled[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(styled.len(), |relative| start + relative);
        append_code_panel_line(&mut output, &styled[start..end], panel_width);
        emitted_line = true;
        if end == styled.len() {
            break;
        }
        start = end + 1;
    }
    if !emitted_line {
        append_code_panel_line(&mut output, b"", panel_width);
    }
    append_code_panel_rule(&mut output, panel_width);
    output
}

fn render_unboxed_code(code: &[u8], cols: u16) -> Vec<u8> {
    let mut output = Vec::new();
    for line in code.split_inclusive(|byte| *byte == b'\n') {
        let mut remaining = line.strip_suffix(b"\n").unwrap_or(line);
        if remaining.is_empty() {
            output.push(b'\n');
        }
        while !remaining.is_empty() {
            let end = byte_prefix_by_width(remaining, usize::from(cols));
            if end == 0 {
                output.push(b'?');
                remaining = &remaining[byte_unit(remaining, 0).0..];
            } else {
                output.extend_from_slice(&remaining[..end]);
                remaining = &remaining[end..];
            }
            output.push(b'\n');
        }
    }
    output
}

/// Status glyph leading every semantic notice, keyed by tone.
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

fn notice_style<'a>(styles: Styles<'a>, tone: NoticeTone) -> &'a [u8] {
    match tone {
        NoticeTone::Information => styles.notice_information_style,
        NoticeTone::Success => styles.notice_success_style,
        NoticeTone::Warning => styles.notice_warning_style,
        NoticeTone::Error => styles.notice_error_style,
        NoticeTone::Cancelled => styles.notice_cancelled_style,
        NoticeTone::Neutral => styles.system_notice_text_style,
    }
}

fn notice_word_break(text: &str) -> Option<usize> {
    let mut offset = 0;
    let mut last = None;
    while offset < text.len() {
        if text.as_bytes()[offset] == 0x1b {
            offset = ansi_sequence_end(text, offset);
            continue;
        }
        if matches!(text.as_bytes()[offset], b' ' | b'\t' | b'/' | b'\\') {
            last = Some(offset + usize::from(matches!(text.as_bytes()[offset], b'/' | b'\\')));
        }
        offset += display_unit_at(text, offset).byte_len();
    }
    last
}

fn append_notice_fragment<'a>(output: &mut Vec<u8>, text: &'a str, link: &mut Option<&'a str>) {
    let mut offset = 0;
    while offset < text.len() {
        let end = if text.as_bytes()[offset] == 0x1b {
            ansi_sequence_end(text, offset)
        } else {
            offset + display_unit_at(text, offset).byte_len()
        };
        let unit = &text[offset..end];
        if let Some(payload) = unit
            .strip_prefix("\x1b]8;")
            .and_then(|payload| payload.strip_suffix("\x1b\\").or_else(|| payload.strip_suffix('\x07')))
            .and_then(|payload| payload.split_once(';'))
        {
            if payload.1.is_empty() {
                output.extend_from_slice(b"\x1b[24m");
                *link = None;
            } else {
                *link = Some(unit);
            }
            output.extend_from_slice(unit.as_bytes());
            if link.is_some() {
                output.extend_from_slice(b"\x1b[4m");
            }
        } else {
            output.extend_from_slice(unit.as_bytes());
        }
        offset = end;
    }
}

/// Renders a semantic notice without surrounding blank rows.
#[must_use]
pub fn render_semantic_notice(topic: &str, tone: NoticeTone, body: &str, styles: Styles<'_>, cols: u16) -> Vec<u8> {
    let mut logical = notice_glyph(tone).to_owned();
    logical.push(' ');
    if !topic.is_empty() {
        logical.push_str(topic);
        logical.push(':');
    }
    let label_end = logical.len();
    let body = body.trim_end_matches(['\r', '\n']);
    if !body.is_empty() {
        if !topic.is_empty() {
            logical.push(' ');
        }
        logical.push_str(body);
    }
    let mut output = Vec::new();
    let mut cursor = 0;
    let mut row = 0;
    let mut link: Option<&str> = None;
    while cursor < logical.len() {
        if row > 0 {
            output.push(b'\n');
        }
        let indent = usize::from(row > 0 && cols > 2) * 2;
        output.resize(output.len() + indent, b' ');
        let available = usize::from(cols).saturating_sub(indent).max(1);
        let rest = &logical[cursor..];
        let hard = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let width_prefix = prefix_by_width_ignoring_ansi(&rest[..hard], available);
        let mut end = cursor + width_prefix.len();
        if end < cursor + hard
            && let Some(boundary) = notice_word_break(&logical[cursor..end])
            && boundary > 0
        {
            end = cursor + boundary;
        }
        if end == cursor {
            end += display_unit_at(&logical, cursor).byte_len();
        }
        let label_split = label_end.clamp(cursor, end);
        output.extend_from_slice(notice_style(styles, tone));
        output.extend_from_slice(&logical.as_bytes()[cursor..label_split]);
        output.extend_from_slice(styles.reset_style);
        if end > label_split {
            output.extend_from_slice(styles.system_notice_text_style);
            if let Some(open) = link {
                output.extend_from_slice(open.as_bytes());
                output.extend_from_slice(b"\x1b[4m");
            }
            append_notice_fragment(&mut output, &logical[label_split..end], &mut link);
            output.extend_from_slice(styles.reset_style);
        }
        if link.is_some() {
            output.extend_from_slice(b"\x1b[24m\x1b]8;;\x1b\\");
        }
        cursor = end;
        while matches!(logical.as_bytes().get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        if matches!(logical.as_bytes().get(cursor), Some(b'\r')) {
            cursor += 1;
        }
        if matches!(logical.as_bytes().get(cursor), Some(b'\n')) {
            cursor += 1;
        }
        row += 1;
    }
    output
}

/// One rendered block and its normalized tail metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderedBlock {
    /// Spacing kind.
    pub kind: TranscriptBlockKind,
    /// Rendered bytes without retained trailing newlines.
    pub bytes: Vec<u8>,
    /// Newlines removed from the byte tail.
    pub stored_tail_newlines: usize,
    /// Finalized rendered prefix for a streamed assistant block.
    pub assistant_finalized_prefix_bytes: Option<usize>,
}

fn normalize_rendered_block_tail(kind: TranscriptBlockKind, bytes: &[u8]) -> RenderedBlock {
    let mut end = bytes.len();
    let mut tail = 0;
    while end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
        tail += 1;
    }
    RenderedBlock {
        kind,
        bytes: bytes[..end].to_vec(),
        stored_tail_newlines: tail,
        assistant_finalized_prefix_bytes: None,
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TranscriptPresentation {
    Compact,
    Full,
}

fn render_entry_to_block_interruptible<F>(
    entry: &TranscriptEntry,
    cols: u16,
    styles: Styles<'_>,
    presentation: TranscriptPresentation,
    _mode: PresentationMode,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<RenderedBlock, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let kind = block_kind_for_entry(entry);
    if presentation == TranscriptPresentation::Compact && !is_entry_visible_in_compact_presentation(entry) {
        return Ok(normalize_rendered_block_tail(kind, b""));
    }
    let rendered = match entry {
        TranscriptEntry::RawBytes { bytes, class, .. }
            if *class == RawEntryClass::ToolStatus && presentation == TranscriptPresentation::Full =>
        {
            format_full_tool_status(bytes, cols)
        }
        TranscriptEntry::RawBytes { bytes, class, .. }
            if *class == RawEntryClass::ToolStatus && tool_status_needs_preview(bytes, cols) =>
        {
            format_tool_status_preview(bytes, cols)
        }
        TranscriptEntry::RawBytes { bytes, class, .. }
            if *class == RawEntryClass::DiffBlock && presentation == TranscriptPresentation::Compact =>
        {
            reflow_diff_block(bytes, cols)
        }
        TranscriptEntry::RawBytes { bytes, .. } => bytes.clone(),
        TranscriptEntry::SemanticNotice { topic, tone, body, .. } => {
            render_semantic_notice(topic, *tone, body, styles, cols)
        }
        TranscriptEntry::UserTurn { turn, skill_tokens, .. } => UserMessageCard::default()
            .build_user_prompt_card_with_skill_tokens_for_terminal_presentation_interruptible(
                turn.text.as_bytes(),
                &turn.images,
                cols,
                skill_tokens,
                checkpoint,
            )?,
        TranscriptEntry::AssistantTurn { segments, .. } => {
            let wrapped = wrap_transcript_assistant_text_with_finality_interruptible(&segments.text, cols, checkpoint)?;
            let trimmed_head_bytes = wrapped.bytes.iter().take_while(|byte| **byte == b'\n').count();
            let mut block = normalize_rendered_block_tail(kind, &wrapped.bytes[trimmed_head_bytes..]);
            block.assistant_finalized_prefix_bytes =
                Some(wrapped.finalized_prefix_bytes.saturating_sub(trimmed_head_bytes));
            return Ok(block);
        }
        TranscriptEntry::AssistantTable { table, .. } => prefix_structural_rows(
            &render_table_for_transcript(table, cols.saturating_sub(gutter_width(cols))),
            gutter_width(cols),
        ),
        TranscriptEntry::AssistantCodeBlock { block, .. } => prefix_structural_rows(
            &render_code_block_with_theme(
                block,
                cols.saturating_sub(gutter_width(cols)),
                styles.code_highlight_theme,
                styles.diff_markers(),
            ),
            gutter_width(cols),
        ),
        TranscriptEntry::AssistantThematicRule { .. } => {
            let gutter = gutter_width(cols);
            let mut bytes = vec![b' '; usize::from(gutter)];
            bytes.extend_from_slice(b"\x1b[2m");
            for _ in 0..cols.saturating_sub(gutter) {
                bytes.extend_from_slice("─".as_bytes());
            }
            bytes.extend_from_slice(b"\x1b[22m");
            bytes
        }
    };
    Ok(normalize_rendered_block_tail(kind, &rendered))
}

/// Renders one entry for compact presentation.
#[must_use]
pub fn render_entry_to_block(entry: &TranscriptEntry, cols: u16, styles: Styles<'_>) -> RenderedBlock {
    render_entry_to_block_interruptible::<fn() -> bool>(
        entry,
        cols,
        styles,
        TranscriptPresentation::Compact,
        PresentationMode::Legacy,
        None,
    )
    .expect("no checkpoint can report pending input")
}

#[derive(Default)]
struct BlockSequenceState {
    previous_kind: Option<TranscriptBlockKind>,
    previous_ends_with_newline: bool,
    emitted_any: bool,
    final_tail_newlines: usize,
}

impl BlockSequenceState {
    fn separator_newlines(&self, next: TranscriptBlockKind) -> u16 {
        if !self.emitted_any {
            return 0;
        }
        block_separator_newline_count(self.previous_kind.expect("previous kind"), next)
            .saturating_sub(u16::from(self.previous_ends_with_newline))
    }

    fn observe(&mut self, block: &RenderedBlock, ends_with_newline: bool) {
        self.previous_kind = Some(block.kind);
        self.previous_ends_with_newline = ends_with_newline;
        self.final_tail_newlines = block.stored_tail_newlines;
        self.emitted_any = true;
    }
}

struct RenderOptions<'a> {
    target_entry_id: Option<u32>,
    target_byte_entry_id: Option<u32>,
    omitted_entry_id: Option<u32>,
    entry_actions: &'a [EntryRenderAction<'a>],
    entry_overrides: &'a [EntryRenderOverride<'a>],
    finality_entry_ids: &'a [u32],
    folded_summary_entry_ids: &'a [Option<u32>],
    mode: PresentationMode,
    capture_provenance: bool,
}

struct RenderedEntries {
    bytes: Vec<u8>,
    target_entry_start_line: Option<usize>,
    target_entry_start_byte: Option<usize>,
    provenance: Vec<LineProvenance>,
    finality_entry_start_bytes: Vec<Option<usize>>,
    folded_summary_indices: Vec<usize>,
}

fn rendered_hard_line_count(bytes: &[u8]) -> usize {
    usize::from(!bytes.is_empty())
        + bytes[..bytes.len().saturating_sub(1)]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
}

fn render_entries_interruptible<F>(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
    options: RenderOptions<'_>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<RenderedEntries, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut output = Vec::new();
    let mut sequence = BlockSequenceState::default();
    let mut line = 0;
    let mut target_line = None;
    let mut target_byte = None;
    let mut provenance = Vec::new();
    let mut finality_entry_start_bytes = vec![None; options.finality_entry_ids.len()];
    let mut folded_summary_indices = vec![0; options.folded_summary_entry_ids.len()];
    for (index, entry) in entries.iter().enumerate() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if options.omitted_entry_id == Some(entry.id())
            || matches!(options.entry_actions.get(index), Some(EntryRenderAction::Hide))
        {
            continue;
        }
        let override_value = match options.entry_actions.get(index) {
            Some(EntryRenderAction::Override {
                kind,
                bytes,
                line_provenance,
            }) => Some((*kind, *bytes, *line_provenance)),
            _ => options
                .entry_overrides
                .iter()
                .find(|value| value.entry_id == entry.id())
                .map(|value| (value.kind, value.bytes, value.line_provenance)),
        };
        let block = if let Some((kind, bytes, _)) = override_value {
            normalize_rendered_block_tail(kind, bytes)
        } else {
            render_entry_to_block_interruptible(
                entry,
                cols,
                styles,
                TranscriptPresentation::Compact,
                options.mode,
                checkpoint.as_deref_mut(),
            )?
        };
        if block.bytes.is_empty() {
            continue;
        }
        let newlines = sequence.separator_newlines(block.kind);
        output.resize(output.len() + usize::from(newlines), b'\n');
        if options.capture_provenance && sequence.emitted_any {
            for _ in 0..block_gap_rows_between(sequence.previous_kind.expect("previous kind"), block.kind) {
                provenance.push(LineProvenance::BlockSeparator);
            }
        }
        line += usize::from(newlines);
        if options.target_entry_id == Some(entry.id()) {
            target_line = Some(line);
        }
        if options.target_byte_entry_id == Some(entry.id()) {
            target_byte = Some(output.len());
        }
        for (slot, finality_id) in finality_entry_start_bytes.iter_mut().zip(options.finality_entry_ids) {
            if *finality_id == entry.id() {
                *slot = Some(output.len() + block.assistant_finalized_prefix_bytes.unwrap_or_default());
            }
        }
        for (slot, summary_id) in folded_summary_indices.iter_mut().zip(options.folded_summary_entry_ids) {
            if *summary_id == Some(entry.id()) {
                *slot = line + 1;
            }
        }
        output.extend_from_slice(&block.bytes);
        if options.capture_provenance {
            let line_count = rendered_hard_line_count(&block.bytes);
            let override_provenance = override_value.map_or(&[][..], |(_, _, lines)| lines);
            if override_provenance.is_empty() {
                provenance.extend(std::iter::repeat_n(
                    LineProvenance::Entry {
                        entry_id: entry.id(),
                        entry_class: entry_class_for_entry(entry),
                        projection_part: ProjectionPart::Body,
                    },
                    line_count,
                ));
            } else {
                assert!(override_provenance.len() >= line_count);
                provenance.extend_from_slice(&override_provenance[..line_count]);
            }
        }
        for byte in &block.bytes {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            line += usize::from(*byte == b'\n');
        }
        sequence.observe(&block, false);
    }
    if sequence.emitted_any {
        output.resize(
            output.len() + usize::from(final_block_tail_newline_count(sequence.final_tail_newlines)),
            b'\n',
        );
    }
    Ok(RenderedEntries {
        bytes: output,
        target_entry_start_line: target_line,
        target_entry_start_byte: target_byte,
        provenance,
        finality_entry_start_bytes,
        folded_summary_indices,
    })
}

fn default_options() -> RenderOptions<'static> {
    RenderOptions {
        target_entry_id: None,
        target_byte_entry_id: None,
        omitted_entry_id: None,
        entry_actions: &[],
        entry_overrides: &[],
        finality_entry_ids: &[],
        folded_summary_entry_ids: &[],
        mode: PresentationMode::Legacy,
        capture_provenance: false,
    }
}

/// Renders compact transcript entries to bytes.
#[must_use]
pub fn render_entries_to_bytes(entries: &[TranscriptEntry], cols: u16, styles: Styles<'_>) -> Vec<u8> {
    render_entries_interruptible::<fn() -> bool>(entries, cols, styles, default_options(), None)
        .expect("no checkpoint can report pending input")
        .bytes
}

/// Renders entries with a positional projection.
#[must_use]
pub fn render_entries_with_projection_to_bytes(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
    actions: &[EntryRenderAction<'_>],
    mode: PresentationMode,
) -> Vec<u8> {
    assert!(actions.is_empty() || actions.len() == entries.len());
    let mut options = default_options();
    options.entry_actions = actions;
    options.mode = mode;
    render_entries_interruptible::<fn() -> bool>(entries, cols, styles, options, None)
        .expect("no checkpoint can report pending input")
        .bytes
}

/// Returns an entry's first rendered line.
#[must_use]
pub fn rendered_entry_start_line(
    entries: &[TranscriptEntry],
    entry_id: u32,
    cols: u16,
    styles: Styles<'_>,
) -> Option<usize> {
    let mut options = default_options();
    options.target_entry_id = Some(entry_id);
    render_entries_interruptible::<fn() -> bool>(entries, cols, styles, options, None)
        .expect("no checkpoint can report pending input")
        .target_entry_start_line
}

/// Compact transcript bytes with final boundary rows separated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptFlowBytes {
    /// Content bytes.
    pub bytes: Vec<u8>,
    /// Final blank boundary rows.
    pub trailing_boundary_blank_rows: u16,
    /// Requested entry's first line.
    pub target_entry_start_line: Option<usize>,
}

fn split_trailing_boundary_rows(bytes: &[u8]) -> (usize, u16) {
    let mut rows = 0_usize;
    let mut content = if bytes.ends_with(b"\n") {
        bytes.len() - 1
    } else {
        bytes.len()
    };
    while content > 0 {
        let start = bytes[..content]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let line = &bytes[start..content];
        if line.iter().any(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | 0x1b)) && byte_visible_width(line) > 0 {
            break;
        }
        rows += 1;
        content = start.saturating_sub(1);
    }
    (content, u16::try_from(rows).unwrap_or(u16::MAX))
}

/// Renders compact flow bytes.
#[must_use]
pub fn render_entries_to_flow_bytes(entries: &[TranscriptEntry], cols: u16, styles: Styles<'_>) -> TranscriptFlowBytes {
    render_entries_to_flow_bytes_for_entry(entries, cols, styles, None)
}

/// Renders compact flow bytes and locates an entry.
#[must_use]
pub fn render_entries_to_flow_bytes_for_entry(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
    target_entry_id: Option<u32>,
) -> TranscriptFlowBytes {
    let mut options = default_options();
    options.target_entry_id = target_entry_id;
    let rendered = render_entries_interruptible::<fn() -> bool>(entries, cols, styles, options, None)
        .expect("no checkpoint can report pending input");
    let (content, rows) = split_trailing_boundary_rows(&rendered.bytes);
    TranscriptFlowBytes {
        bytes: rendered.bytes[..content].to_vec(),
        trailing_boundary_blank_rows: rows,
        target_entry_start_line: rendered.target_entry_start_line,
    }
}

/// Options for preparing compact transcript bytes.
#[derive(Clone, Copy, Debug)]
pub struct TranscriptPreparationOptions<'a> {
    /// Entry whose first line is requested.
    pub target_entry_id: Option<u32>,
    /// Entry whose first byte is requested.
    pub target_byte_entry_id: Option<u32>,
    /// Entries whose first rendered byte is requested.
    pub finality_entry_ids: &'a [u32],
    /// Entry omitted from this preparation.
    pub omitted_entry_id: Option<u32>,
    /// Positional projection.
    pub entry_actions: &'a [EntryRenderAction<'a>],
    /// Summary entries whose one-based transcript line is requested.
    pub folded_summary_entry_ids: &'a [Option<u32>],
    /// Whether line provenance is captured.
    pub capture_provenance: bool,
    /// Identity-based replacements.
    pub entry_overrides: &'a [EntryRenderOverride<'a>],
    /// User card presentation.
    pub mode: PresentationMode,
}

impl Default for TranscriptPreparationOptions<'_> {
    fn default() -> Self {
        Self {
            target_entry_id: None,
            target_byte_entry_id: None,
            finality_entry_ids: &[],
            omitted_entry_id: None,
            entry_actions: &[],
            folded_summary_entry_ids: &[],
            capture_provenance: false,
            entry_overrides: &[],
            mode: PresentationMode::Legacy,
        }
    }
}

/// Prepared compact bytes and source metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptPreparationBytes {
    /// Content bytes.
    pub bytes: Vec<u8>,
    /// Final boundary rows.
    pub trailing_boundary_blank_rows: u16,
    /// Requested entry line.
    pub target_entry_start_line: Option<usize>,
    /// Requested entry byte.
    pub target_entry_start_byte: Option<usize>,
    /// First rendered byte for each requested finality entry.
    pub finality_entry_start_bytes: Vec<Option<usize>>,
    /// Folded summary indices.
    pub folded_summary_indices: Vec<usize>,
    /// Logical line origins.
    pub line_provenance: Vec<LineProvenance>,
}

/// Prepares compact transcript bytes with bounded interruption checks.
pub fn render_entries_for_preparation_interruptible<F>(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
    options: TranscriptPreparationOptions<'_>,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<TranscriptPreparationBytes, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let rendered = render_entries_interruptible(
        entries,
        cols,
        styles,
        RenderOptions {
            target_entry_id: options.target_entry_id,
            target_byte_entry_id: options.target_byte_entry_id,
            omitted_entry_id: options.omitted_entry_id,
            entry_actions: options.entry_actions,
            entry_overrides: options.entry_overrides,
            finality_entry_ids: options.finality_entry_ids,
            folded_summary_entry_ids: options.folded_summary_entry_ids,
            mode: options.mode,
            capture_provenance: options.capture_provenance,
        },
        checkpoint,
    )?;
    let (content, rows) = split_trailing_boundary_rows(&rendered.bytes);
    let kept_lines = rendered_hard_line_count(&rendered.bytes[..content]);
    Ok(TranscriptPreparationBytes {
        bytes: rendered.bytes[..content].to_vec(),
        trailing_boundary_blank_rows: rows,
        target_entry_start_line: rendered.target_entry_start_line,
        target_entry_start_byte: rendered.target_entry_start_byte,
        finality_entry_start_bytes: rendered.finality_entry_start_bytes,
        folded_summary_indices: rendered.folded_summary_indices,
        line_provenance: rendered.provenance[..kept_lines.min(rendered.provenance.len())].to_vec(),
    })
}

/// Renders full presentation and interleaves expanded detail.
pub fn render_entries_for_full_presentation_interruptible<F>(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
    sink: &mut impl FullPresentationSink,
    output: &mut Vec<u8>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut sequence = BlockSequenceState::default();
    for (index, entry) in entries.iter().enumerate() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if sink.skip_entry(entry, index) {
            sink.before_entry(entry.id(), output);
            continue;
        }
        let block = if let Some((kind, bytes)) = sink.override_entry(entry) {
            normalize_rendered_block_tail(kind, &bytes)
        } else {
            render_entry_to_block_interruptible(
                entry,
                cols,
                styles,
                TranscriptPresentation::Full,
                PresentationMode::Minimal,
                checkpoint.as_deref_mut(),
            )?
        };
        if block.bytes.is_empty() {
            continue;
        }
        output.resize(
            output.len() + usize::from(sequence.separator_newlines(block.kind)),
            b'\n',
        );
        sink.before_entry(entry.id(), output);
        output.extend_from_slice(&block.bytes);
        let detail = sink.append_detail(entry.id(), output);
        sequence.observe(
            &block,
            if detail.attached {
                detail.ends_with_newline
            } else {
                false
            },
        );
        if detail.attached {
            sequence.final_tail_newlines = 0;
        }
    }
    if sequence.emitted_any {
        output.resize(
            output.len() + usize::from(final_block_tail_newline_count(sequence.final_tail_newlines)),
            b'\n',
        );
    }
    Ok(())
}

/// Boundary around a leading welcome block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LeadingWelcomeBoundary {
    /// First line after the complete welcome and separator.
    pub full_cut_line: usize,
    /// Welcome line replayed at the tail.
    pub tail_replay_line: usize,
}

/// Returns a leading welcome boundary.
#[must_use]
pub fn leading_welcome_boundary(
    entries: &[TranscriptEntry],
    cols: u16,
    styles: Styles<'_>,
) -> Option<LeadingWelcomeBoundary> {
    if !matches!(
        entries.first(),
        Some(TranscriptEntry::RawBytes {
            inline_hidden: false,
            class: RawEntryClass::Welcome,
            ..
        })
    ) {
        return None;
    }
    let welcome = render_entry_to_block(&entries[0], cols, styles);
    if welcome.bytes.is_empty() {
        return None;
    }
    let next = entries[1..]
        .iter()
        .map(|entry| render_entry_to_block(entry, cols, styles))
        .find(|block| !block.bytes.is_empty())?;
    let welcome_ends_with_newline = matches!(
        &entries[0],
        TranscriptEntry::RawBytes { bytes, .. } if bytes.ends_with(b"\n")
    );
    let separator_lines =
        block_separator_newline_count(welcome.kind, next.kind).saturating_sub(u16::from(welcome_ends_with_newline));
    Some(LeadingWelcomeBoundary {
        full_cut_line: rendered_hard_line_count(&welcome.bytes) + usize::from(separator_lines),
        tail_replay_line: rendered_hard_line_count(&welcome.bytes) - 1,
    })
}

/// Returns the leading welcome cut only before a conversational turn.
#[must_use]
pub fn leading_welcome_cut_line(entries: &[TranscriptEntry], cols: u16, styles: Styles<'_>) -> Option<usize> {
    if entries.iter().skip(1).any(|entry| {
        matches!(
            entry,
            TranscriptEntry::UserTurn { .. }
                | TranscriptEntry::AssistantTurn { .. }
                | TranscriptEntry::AssistantTable { .. }
                | TranscriptEntry::AssistantCodeBlock { .. }
                | TranscriptEntry::AssistantThematicRule { .. }
        )
    }) {
        return None;
    }
    leading_welcome_boundary(entries, cols, styles).map(|boundary| boundary.full_cut_line)
}

/// Removes one final line feed.
#[must_use]
pub fn strip_trailing_newline(text: &[u8]) -> &[u8] {
    text.strip_suffix(b"\n").unwrap_or(text)
}

/// Whether a line has no visible cells.
#[must_use]
pub fn is_visually_blank_line(text: &[u8]) -> bool {
    byte_visible_width(strip_trailing_newline(text)) == 0
}

/// Removes trailing line feeds and a terminal-control-only suffix.
#[must_use]
pub fn trim_block_tail(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
    }
    &bytes[..end]
}

fn tail_kind(
    entries: &[TranscriptEntry],
    omitted: Option<u32>,
    actions: &[EntryRenderAction<'_>],
    compact: bool,
) -> Option<TranscriptBlockKind> {
    for (index, entry) in entries.iter().enumerate().rev() {
        if omitted == Some(entry.id())
            || matches!(actions.get(index), Some(EntryRenderAction::Hide))
            || (compact && !is_entry_visible_in_compact_presentation(entry))
        {
            continue;
        }
        match entry {
            TranscriptEntry::RawBytes { bytes, class, .. } if !trim_block_tail(bytes).is_empty() => {
                return Some(block_kind_for_raw_class(*class));
            }
            TranscriptEntry::SemanticNotice {
                inline_hidden: false,
                topic,
                body,
                tone,
                ..
            } if !topic.is_empty() || !body.is_empty() => {
                return Some(block_kind_for_notice_tone(*tone));
            }
            TranscriptEntry::AssistantTurn { segments, .. } if segments.text.is_empty() => {}
            TranscriptEntry::RawBytes { .. } | TranscriptEntry::SemanticNotice { .. } => {}
            _ => return Some(block_kind_for_entry(entry)),
        }
    }
    None
}

/// Returns the final visible full-presentation block kind.
#[must_use]
pub fn tail_visible_block_kind(entries: &[TranscriptEntry]) -> Option<TranscriptBlockKind> {
    tail_kind(entries, None, &[], false)
}

/// Returns the final visible compact-presentation block kind.
#[must_use]
pub fn compact_tail_visible_block_kind(entries: &[TranscriptEntry]) -> Option<TranscriptBlockKind> {
    tail_kind(entries, None, &[], true)
}

/// Returns the compact tail under a positional projection.
#[must_use]
pub fn compact_tail_visible_block_kind_for_projection(
    entries: &[TranscriptEntry],
    omitted_entry_id: Option<u32>,
    actions: &[EntryRenderAction<'_>],
) -> Option<TranscriptBlockKind> {
    assert!(actions.is_empty() || actions.len() == entries.len());
    tail_kind(entries, omitted_entry_id, actions, true)
}

/// Blank rows required between a transcript tail and footer.
#[must_use]
pub const fn footer_boundary_gap_rows_for_tail(kind: Option<TranscriptBlockKind>) -> u16 {
    match kind {
        Some(
            TranscriptBlockKind::AssistantTurn
            | TranscriptBlockKind::TurnSummary
            | TranscriptBlockKind::ToolStatus
            | TranscriptBlockKind::SystemNotice
            | TranscriptBlockKind::ErrorNotice
            | TranscriptBlockKind::CancelNotice
            | TranscriptBlockKind::SubagentStatus,
        ) => 1,
        _ => 0,
    }
}

/// Physical newlines inserted before a neighboring block.
#[must_use]
pub const fn block_separator_newline_count(previous: TranscriptBlockKind, next: TranscriptBlockKind) -> u16 {
    1 + block_gap_rows_between(previous, next)
}

/// Physical newlines retained after the final block.
#[must_use]
pub const fn final_block_tail_newline_count(stored_tail_newlines: usize) -> u16 {
    match stored_tail_newlines {
        0 => 0,
        1 => 1,
        _ => 2,
    }
}

/// Counts logical lines, including the initial line.
#[must_use]
pub fn transcript_line_count(text: &[u8]) -> usize {
    1 + text.iter().filter(|byte| **byte == b'\n').count()
}

#[cfg(test)]
mod tests;
