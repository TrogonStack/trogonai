//! Compact and expanded projections of transcript tool groups.

use std::collections::HashMap;
use std::fmt::Write as _;

use trogonai_harness_text::width::{prefix_by_width_ignoring_ansi, visible_width_ignoring_ansi};
use trogonai_harness_types::{CommandProcessOutcome, ToolActivityKind, ToolOutcomeKind, ToolPresentationGroupId};

use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::code_highlight::{self, Theme as HighlightTheme};
use crate::code_highlight_languages;
use crate::transcript_blocks::{
    self, RawEntryClass, Styles, ToolDetailRecord, ToolFallbackDisposition, TranscriptBlockKind, TranscriptEntry,
};

mod constants;
use constants::{
    CANCELLATION_FOLLOW_UP, CANONICAL_STATUS_MARKERS, CATEGORY_LABELS, COMMAND_CATEGORY_INDEX, KNOWN_MULTIWORD_LABELS,
    MCP_CATEGORY_INDEX, MIN_RECLIP_TAIL_BYTES, SUBAGENT_CATEGORY_INDEX,
};

/// One positional rendering decision owned by a projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectionAction {
    /// Render the source entry unchanged.
    Keep,
    /// Omit the source entry.
    Hide,
    /// Replace the source entry.
    Override {
        /// Replacement spacing kind.
        kind: TranscriptBlockKind,
        /// Replacement bytes.
        bytes: Vec<u8>,
        /// Logical source for each replacement hard line.
        line_provenance: Vec<transcript_blocks::LineProvenance>,
    },
}

/// Rendering decisions aligned with transcript entries.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Projection {
    /// One action per source entry.
    pub entry_actions: Vec<ProjectionAction>,
}

impl Projection {
    /// Replaces this projection's suffix, taking ownership of the replacement.
    pub fn replace_suffix(&mut self, start_index: usize, suffix: &mut Self) {
        assert!(start_index <= self.entry_actions.len());
        self.entry_actions.truncate(start_index);
        self.entry_actions.append(&mut suffix.entry_actions);
    }

    fn set_override(&mut self, entry_index: usize, kind: TranscriptBlockKind, bytes: Vec<u8>) {
        self.entry_actions[entry_index] = ProjectionAction::Override {
            kind,
            bytes,
            line_provenance: Vec::new(),
        };
    }

    fn set_group(&mut self, entry_index: usize, group: GroupBlock) {
        self.entry_actions[entry_index] = ProjectionAction::Override {
            kind: TranscriptBlockKind::ToolStatus,
            bytes: group.bytes,
            line_provenance: group.line_provenance,
        };
    }

    fn push_override(&mut self, kind: TranscriptBlockKind, bytes: Vec<u8>) {
        self.entry_actions.push(ProjectionAction::Override {
            kind,
            bytes,
            line_provenance: Vec::new(),
        });
    }
}

/// ANSI styles applied to a group header.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SummaryStyle<'a> {
    /// Style for the leading marker.
    pub marker_style: &'a [u8],
    /// Style for header and child text.
    pub text_style: &'a [u8],
    /// Terminal reset sequence.
    pub reset_style: &'a [u8],
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BuildStats {
    detail_lookups: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectionMode {
    Compact,
    Expanded,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Summary {
    total: usize,
    categories: [usize; CATEGORY_LABELS.len()],
    timed_out: usize,
    failed: usize,
    denied: usize,
    cancelled: usize,
    completion_unreported: usize,
    not_executed: usize,
}

#[derive(Clone, Debug)]
struct PresentationGroup {
    anchor_index: usize,
    status_indices: Vec<usize>,
    summary: Summary,
}

fn category_index(kind: ToolActivityKind) -> Option<usize> {
    match kind {
        ToolActivityKind::Read => Some(0),
        ToolActivityKind::List => Some(1),
        ToolActivityKind::Write => Some(2),
        ToolActivityKind::Edit => Some(3),
        ToolActivityKind::Open => Some(4),
        ToolActivityKind::Command => Some(COMMAND_CATEGORY_INDEX),
        ToolActivityKind::Subagent => Some(SUBAGENT_CATEGORY_INDEX),
        ToolActivityKind::Ask => None,
        ToolActivityKind::Mcp => Some(MCP_CATEGORY_INDEX),
    }
}

fn detail_for_entry<'a>(
    details: &'a [ToolDetailRecord],
    detail_indices: &HashMap<u32, usize>,
    entry_id: u32,
    stats: &mut Option<&mut BuildStats>,
) -> Option<&'a ToolDetailRecord> {
    if let Some(value) = stats {
        value.detail_lookups += 1;
    }
    detail_indices.get(&entry_id).map(|&index| &details[index])
}

fn tool_status_entry_id(entry: &TranscriptEntry) -> Option<u32> {
    match entry {
        TranscriptEntry::RawBytes {
            id,
            class: RawEntryClass::ToolStatus,
            ..
        } => Some(*id),
        _ => None,
    }
}

fn skip_sgr_sequence(text: &[u8], index: &mut usize) -> bool {
    if *index + 2 > text.len() || text.get(*index) != Some(&0x1b) || text.get(*index + 1) != Some(&b'[') {
        return false;
    }
    let mut end = *index + 2;
    while end < text.len() && !(0x40..=0x7e).contains(&text[end]) {
        end += 1;
    }
    if text.get(end) != Some(&b'm') {
        return false;
    }
    *index = end + 1;
    true
}

fn raw_status_names_ask_tool(text: &[u8]) -> bool {
    let mut index = 0;
    while skip_sgr_sequence(text, &mut index) {}
    let label = b"\xe2\x97\x8f ask_user_question";
    if !text[index..].starts_with(label) {
        return false;
    }
    index += label.len();
    while skip_sgr_sequence(text, &mut index) {}
    matches!(&text[index..], b"" | b"\n" | b"\r\n")
}

fn status_names_ask(entry: &TranscriptEntry, detail: Option<&ToolDetailRecord>) -> bool {
    if let Some(record) = detail {
        return record.activity_kind == Some(ToolActivityKind::Ask) || record.tool_name == "ask_user_question";
    }
    match entry {
        TranscriptEntry::RawBytes { bytes, .. } => raw_status_names_ask_tool(bytes),
        _ => false,
    }
}

fn is_attached_entry(entry: &TranscriptEntry) -> bool {
    matches!(
        entry,
        TranscriptEntry::RawBytes {
            inline_hidden: false,
            class: RawEntryClass::CommandOutput | RawEntryClass::DiffBlock,
            ..
        }
    )
}

fn is_transparent_compact_entry(entry: &TranscriptEntry) -> bool {
    if !transcript_blocks::is_entry_visible_in_compact_presentation(entry) {
        return true;
    }
    matches!(
        entry,
        TranscriptEntry::AssistantTurn { segments, .. } if segments.text.is_empty()
    )
}

fn command_process_failed(record: &ToolDetailRecord) -> bool {
    if record.activity_kind != Some(ToolActivityKind::Command) {
        return false;
    }
    match record.command_process_presentation {
        Some(CommandProcessOutcome::Exited { code }) => code != 0,
        Some(
            CommandProcessOutcome::Signaled { .. }
            | CommandProcessOutcome::TimedOut
            | CommandProcessOutcome::OutputCaptureFailed,
        ) => true,
        None => false,
    }
}

fn command_process_timed_out(record: &ToolDetailRecord) -> bool {
    if record.activity_kind != Some(ToolActivityKind::Command) {
        return false;
    }
    matches!(
        record.command_process_presentation,
        Some(CommandProcessOutcome::TimedOut)
    )
}

fn observe_tool(summary: &mut Summary, detail: Option<&ToolDetailRecord>) {
    summary.total += 1;
    let Some(record) = detail else {
        return;
    };
    if let Some(kind) = record.activity_kind
        && let Some(index) = category_index(kind)
    {
        summary.categories[index] += 1;
    }
    if let Some(disposition) = record.fallback_disposition {
        match disposition {
            ToolFallbackDisposition::CompletionUnreported => summary.completion_unreported += 1,
            ToolFallbackDisposition::NotExecuted => summary.not_executed += 1,
        }
        return;
    }
    let process_failed = command_process_failed(record);
    let process_timed_out = command_process_timed_out(record);
    match record.outcome {
        Some(ToolOutcomeKind::Completed) if process_timed_out => summary.timed_out += 1,
        Some(ToolOutcomeKind::Completed) if process_failed => summary.failed += 1,
        Some(ToolOutcomeKind::Failed) if process_timed_out => summary.timed_out += 1,
        Some(ToolOutcomeKind::Failed) => summary.failed += 1,
        Some(ToolOutcomeKind::Denied) => summary.denied += 1,
        Some(ToolOutcomeKind::Cancelled) => summary.cancelled += 1,
        Some(ToolOutcomeKind::Unknown) => summary.completion_unreported += 1,
        Some(ToolOutcomeKind::Completed | ToolOutcomeKind::Deferred) | None => {}
    }
}

fn append_segment(output: &mut String, count: usize, label: &str) {
    if count != 0 {
        write!(output, " \u{b7} {count} {label}").expect("writing to a String cannot fail");
    }
}

fn command_tail_match<'a>(text: &'a [u8], base: &[u8]) -> Option<&'a [u8]> {
    (MIN_RECLIP_TAIL_BYTES..=text.len().min(base.len()))
        .rev()
        .map(|len| &text[text.len() - len..])
        .find(|tail| base.starts_with(tail))
}

/// The row keeps its own label because the stored action label is a
/// start-time prediction that cannot know the settled outcome; the command
/// itself proves the record belongs to the row.
fn reproject_truncated_command_phrase(phrase: &[u8], detail: Option<&ToolDetailRecord>) -> Option<Vec<u8>> {
    let command = detail?.command_display.as_deref()?.as_bytes();
    if command.is_empty() {
        return None;
    }
    let body = phrase.strip_suffix(b"...")?;
    let tail = command_tail_match(body, command)?;
    let label = &body[..body.len() - tail.len()];
    if !label.ends_with(b" ") {
        return None;
    }
    let mut reprojected = label.to_vec();
    reprojected.extend_from_slice(command);
    Some(reprojected)
}

/// Where the status label ends and the command begins: the recorded action label,
/// else the stored command as the row's suffix (prose-prefixed rows end with it),
/// else a known multi-word label, else the first space.
fn command_phrase_split(phrase: &[u8], record: &ToolDetailRecord) -> Option<usize> {
    let label_boundary =
        |label: &[u8]| (phrase.starts_with(label) && phrase.get(label.len()) == Some(&b' ')).then_some(label.len());
    let action_split = record
        .command_action_label
        .as_deref()
        .and_then(|action| label_boundary(action.as_bytes()));
    let display_split = record.command_display.as_deref().and_then(|display| {
        let display = display.as_bytes();
        if display.is_empty() || phrase.len() <= display.len() + 1 || !phrase.ends_with(display) {
            return None;
        }
        let split = phrase.len() - display.len() - 1;
        (phrase[split] == b' ').then_some(split)
    });
    action_split
        .or(display_split)
        .or_else(|| KNOWN_MULTIWORD_LABELS.iter().find_map(|label| label_boundary(label)))
        .or_else(|| phrase.iter().position(|byte| *byte == b' '))
}

fn highlight_command_phrase(phrase: &[u8], detail: Option<&ToolDetailRecord>, base_style: &[u8]) -> Vec<u8> {
    let Some(record) = detail else {
        return phrase.to_vec();
    };
    if record.activity_kind != Some(ToolActivityKind::Command) {
        return phrase.to_vec();
    }
    let Some(split) = command_phrase_split(phrase, record) else {
        return phrase.to_vec();
    };
    let (label, command) = (&phrase[..split], &phrase[split + 1..]);
    if command.is_empty() {
        return phrase.to_vec();
    }
    let Some(profile) = code_highlight_languages::resolve(b"sh") else {
        return phrase.to_vec();
    };
    let theme = if trogonai_harness_text::theme::current().light {
        HighlightTheme::Light
    } else {
        HighlightTheme::Dark
    };
    let mut highlighted = label.to_vec();
    highlighted.push(b' ');
    highlighted.extend(code_highlight::highlight_with_base(
        command,
        profile,
        theme,
        (!base_style.is_empty()).then_some(base_style),
    ));
    highlighted
}

fn normalize_canonical_status(text: &[u8]) -> Option<Vec<u8>> {
    let mut index = 0;
    while skip_sgr_sequence(text, &mut index) {}
    let marker = CANONICAL_STATUS_MARKERS
        .iter()
        .find(|marker| text[index..].starts_with(marker))?;
    index += marker.len();
    while skip_sgr_sequence(text, &mut index) {}
    while matches!(text.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    let mut output = Vec::new();
    while index < text.len() {
        if skip_sgr_sequence(text, &mut index) {
            continue;
        }
        let byte = text[index];
        if matches!(byte, b'\n' | b'\r') {
            break;
        }
        if byte >= 0x20 {
            output.push(byte);
        }
        index += 1;
    }
    trim_status_phrase(&mut output);
    if output.ends_with(CANCELLATION_FOLLOW_UP) {
        output.truncate(output.len() - CANCELLATION_FOLLOW_UP.len());
        trim_status_phrase(&mut output);
    }
    (!output.is_empty()).then_some(output)
}

fn normalize_status_phrase(text: &[u8]) -> Option<Vec<u8>> {
    if let Some(phrase) = normalize_canonical_status(text) {
        return Some(phrase);
    }
    let mut output = Vec::new();
    let mut index = 0;
    while index < text.len() {
        if skip_sgr_sequence(text, &mut index) {
            continue;
        }
        let byte = text[index];
        if matches!(byte, b'\n' | b'\r') {
            break;
        }
        if byte >= 0x20 {
            output.push(byte);
        }
        index += 1;
    }
    trim_status_phrase(&mut output);
    (!output.is_empty()).then_some(output)
}

fn trim_status_phrase(bytes: &mut Vec<u8>) {
    let start = bytes
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(start, |index| index + 1);
    bytes.drain(end..);
    bytes.drain(..start);
}

fn subagent_status_continuation<'a>(entry: &'a TranscriptEntry, detail: Option<&ToolDetailRecord>) -> Option<&'a [u8]> {
    let record = detail?;
    if record.activity_kind != Some(ToolActivityKind::Subagent) {
        return None;
    }
    let text = raw_bytes(entry)?;
    let newline = text.iter().position(|byte| *byte == b'\n')?;
    let continuation = trim_ascii_whitespace(&text[newline + 1..]);
    (!continuation.is_empty()).then_some(continuation)
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

fn clip_summary(text: &[u8], cols: u16) -> Vec<u8> {
    let text = String::from_utf8_lossy(text);
    if visible_width_ignoring_ansi(&text) <= usize::from(cols) {
        return text.into_owned().into_bytes();
    }
    let mut clipped = match cols {
        0 => Vec::new(),
        1 => "\u{2026}".as_bytes().to_vec(),
        _ => {
            let mut clipped = prefix_by_width_ignoring_ansi(&text, usize::from(cols) - 1)
                .as_bytes()
                .to_vec();
            clipped.extend_from_slice("\u{2026}".as_bytes());
            clipped
        }
    };
    if clipped.contains(&0x1b) && !clipped.ends_with(b"\x1b[0m") {
        clipped.extend_from_slice(b"\x1b[0m");
    }
    clipped
}

#[derive(Clone, Copy)]
struct StatToken {
    start: usize,
    added: bool,
}

fn entry_shows_diff_stats(detail: Option<&ToolDetailRecord>) -> bool {
    detail.is_some_and(|record| matches!(record.tool_name.as_str(), "write_file" | "edit_file"))
}

fn trailing_stat_token(text: &[u8]) -> Option<StatToken> {
    let mut index = text.len();
    while index > 0 && text[index - 1].is_ascii_digit() {
        index -= 1;
    }
    if index == text.len() || index < 2 || text[index - 2] != b' ' {
        return None;
    }
    let sign = text[index - 1];
    if !matches!(sign, b'+' | b'-') {
        return None;
    }
    Some(StatToken {
        start: index - 1,
        added: sign == b'+',
    })
}

fn accent_trailing_diff_stats(text: &[u8], ambient_style: &[u8], styles: Styles<'_>) -> Vec<u8> {
    let Some(last) = trailing_stat_token(text) else {
        return text.to_vec();
    };
    let reset = b"\x1b[0m";
    if !last.added && last.start >= 2 && text[last.start - 2] == b'/' {
        let mut before_slash_end = last.start - 2;
        while before_slash_end > 0 && text[before_slash_end - 1] == b' ' {
            before_slash_end -= 1;
        }
        if let Some(first) = trailing_stat_token(&text[..before_slash_end])
            && first.added
        {
            let mut output = Vec::new();
            output.extend_from_slice(&text[..first.start]);
            output.extend_from_slice(styles.diff_added_marker_style);
            output.extend_from_slice(&text[first.start..before_slash_end]);
            output.extend_from_slice(reset);
            output.extend_from_slice(ambient_style);
            output.extend_from_slice(b" / ");
            output.extend_from_slice(styles.diff_removed_marker_style);
            output.extend_from_slice(&text[last.start..]);
            output.extend_from_slice(reset);
            return output;
        }
    }
    let style = if last.added {
        styles.diff_added_marker_style
    } else {
        styles.diff_removed_marker_style
    };
    if style.is_empty() {
        return text.to_vec();
    }
    let mut output = Vec::new();
    output.extend_from_slice(&text[..last.start]);
    output.extend_from_slice(style);
    output.extend_from_slice(&text[last.start..]);
    output.extend_from_slice(reset);
    output
}

fn apply_summary_style(text: &[u8], style: SummaryStyle<'_>) -> Vec<u8> {
    if style.marker_style.is_empty() && style.text_style.is_empty() && style.reset_style.is_empty() {
        return text.to_vec();
    }
    let marker = b"\xe2\x97\x8f";
    if !text.starts_with(marker) {
        return text.to_vec();
    }
    let mut content_start = marker.len();
    let has_separator = text.get(content_start) == Some(&b' ');
    if has_separator {
        content_start += 1;
    }
    let mut output = Vec::new();
    output.extend_from_slice(style.marker_style);
    output.extend_from_slice(marker);
    output.extend_from_slice(style.reset_style);
    if content_start < text.len() {
        if has_separator {
            output.push(b' ');
        }
        output.extend_from_slice(style.text_style);
        output.extend_from_slice(&text[content_start..]);
        output.extend_from_slice(style.reset_style);
    }
    output
}

fn format_group_header(summary: Summary, cols: u16, style: SummaryStyle<'_>) -> Vec<u8> {
    apply_summary_style(&clip_summary(&format_group_summary(summary), cols), style)
}

fn format_group_summary(summary: Summary) -> Vec<u8> {
    let mut output = format!(
        "\u{25cf} {} tool call{}",
        summary.total,
        if summary.total == 1 { "" } else { "s" }
    );
    let mut emitted = [false; CATEGORY_LABELS.len()];
    for _ in 0..CATEGORY_LABELS.len() {
        let next = summary
            .categories
            .iter()
            .enumerate()
            .filter(|(index, count)| **count != 0 && !emitted[*index])
            .max_by_key(|(index, count)| (**count, std::cmp::Reverse(*index)));
        let Some((index, &count)) = next else {
            break;
        };
        emitted[index] = true;
        let label = if count == 1 {
            CATEGORY_LABELS[index]
        } else {
            match index {
                COMMAND_CATEGORY_INDEX => "commands",
                SUBAGENT_CATEGORY_INDEX => "subagents",
                MCP_CATEGORY_INDEX => "MCP calls",
                _ => CATEGORY_LABELS[index],
            }
        };
        append_segment(&mut output, count, label);
    }
    append_segment(&mut output, summary.completion_unreported, "unreported");
    append_segment(&mut output, summary.not_executed, "not executed");
    append_segment(&mut output, summary.timed_out, "timed out");
    append_segment(&mut output, summary.failed, "failed");
    append_segment(&mut output, summary.denied, "denied");
    append_segment(&mut output, summary.cancelled, "cancelled");
    output.into_bytes()
}

struct GroupBlock {
    bytes: Vec<u8>,
    line_provenance: Vec<transcript_blocks::LineProvenance>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "the arguments mirror the two independent render inputs and policies"
)]
fn format_group_block(
    entries: &[TranscriptEntry],
    status_indices: &[usize],
    details: &[ToolDetailRecord],
    detail_indices: &HashMap<u32, usize>,
    summary: Summary,
    focused_entry_id: Option<u32>,
    collapse_tool_calls: bool,
    cols: u16,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
) -> GroupBlock {
    let output = format_group_header(summary, cols, style);
    let mut line_provenance = vec![transcript_blocks::LineProvenance::Entry {
        entry_id: entries[status_indices[0]].id(),
        entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
        projection_part: transcript_blocks::ProjectionPart::GroupHeader,
    }];
    if collapse_tool_calls {
        return GroupBlock {
            bytes: output,
            line_provenance,
        };
    }
    let mut output = output;
    let mut focused_in_group = false;
    let mut static_count = 0;
    for &status_index in status_indices {
        let entry = &entries[status_index];
        let Some(entry_id) = tool_status_entry_id(entry) else {
            continue;
        };
        let detail = detail_indices.get(&entry_id).map(|&index| &details[index]);
        if status_names_ask(entry, detail) {
            continue;
        }
        if focused_entry_id == Some(entry_id) {
            focused_in_group = true;
        } else {
            static_count += 1;
        }
    }
    let mut static_index = 0;
    for &status_index in status_indices {
        let entry = &entries[status_index];
        let Some(entry_id) = tool_status_entry_id(entry) else {
            continue;
        };
        let detail = detail_indices.get(&entry_id).map(|&index| &details[index]);
        if status_names_ask(entry, detail) || focused_entry_id == Some(entry_id) {
            continue;
        }
        let raw_phrase = raw_bytes(entry)
            .and_then(normalize_canonical_status)
            .unwrap_or_else(|| {
                detail.map_or_else(
                    || b"tool activity".to_vec(),
                    |record| record.tool_name.as_bytes().to_vec(),
                )
            });
        let phrase = reproject_truncated_command_phrase(&raw_phrase, detail).unwrap_or(raw_phrase);
        let phrase = highlight_command_phrase(&phrase, detail, style.text_style);
        static_index += 1;
        let last_static_row = !focused_in_group && static_index == static_count;
        let connector = if last_static_row { "\u{2514}" } else { "\u{251c}" };
        line_provenance.push(transcript_blocks::LineProvenance::Entry {
            entry_id,
            entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
            projection_part: transcript_blocks::ProjectionPart::GroupChild,
        });
        let mut child = format!("{connector} ").into_bytes();
        child.extend_from_slice(&phrase);
        output.push(b'\n');
        if !style.text_style.is_empty() {
            output.extend_from_slice(style.text_style);
        }
        let clipped = clip_summary(&child, cols);
        let accented = if entry_shows_diff_stats(detail) {
            accent_trailing_diff_stats(&clipped, style.text_style, styles)
        } else {
            clipped
        };
        output.extend_from_slice(&accented);
        if !style.text_style.is_empty() {
            output.extend_from_slice(style.reset_style);
        }
        if let Some(continuation) = subagent_status_continuation(entry, detail) {
            let mut continuation_row = if last_static_row {
                b"  ".to_vec()
            } else {
                "\u{2502} ".as_bytes().to_vec()
            };
            continuation_row.extend_from_slice(continuation);
            let clipped_continuation = clip_summary(&continuation_row, cols);
            line_provenance.push(transcript_blocks::LineProvenance::Entry {
                entry_id,
                entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
                projection_part: transcript_blocks::ProjectionPart::GroupChild,
            });
            output.push(b'\n');
            if !style.text_style.is_empty() {
                output.extend_from_slice(style.text_style);
            }
            output.extend_from_slice(&clipped_continuation);
            if !style.text_style.is_empty() {
                output.extend_from_slice(style.reset_style);
            }
        }
    }
    for &status_index in status_indices {
        let entry = &entries[status_index];
        let Some(entry_id) = tool_status_entry_id(entry) else {
            continue;
        };
        let Some(detail) = detail_indices.get(&entry_id).map(|&index| &details[index]) else {
            continue;
        };
        if detail.outcome != Some(ToolOutcomeKind::Cancelled) {
            continue;
        }
        let terminal = transcript_blocks::render_entry_to_block(entry, cols, styles);
        if !terminal.bytes.is_empty() {
            line_provenance.push(transcript_blocks::LineProvenance::BlockSeparator);
            let trimmed = terminal.bytes.strip_suffix(b"\n").unwrap_or(&terminal.bytes);
            let line_count = 1 + trimmed.iter().filter(|byte| **byte == b'\n').count();
            line_provenance.extend(std::iter::repeat_n(
                transcript_blocks::LineProvenance::Entry {
                    entry_id,
                    entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
                    projection_part: transcript_blocks::ProjectionPart::GroupCancel,
                },
                line_count,
            ));
            output.extend_from_slice(b"\n\n");
            output.extend_from_slice(&terminal.bytes);
        }
    }
    GroupBlock {
        bytes: output,
        line_provenance,
    }
}

fn raw_bytes(entry: &TranscriptEntry) -> Option<&[u8]> {
    match entry {
        TranscriptEntry::RawBytes { bytes, .. } => Some(bytes),
        _ => None,
    }
}

fn format_expanded_child(
    entry: &TranscriptEntry,
    detail: Option<&ToolDetailRecord>,
    connector: &str,
    styles: Styles<'_>,
) -> Vec<u8> {
    let raw_phrase = raw_bytes(entry).and_then(normalize_status_phrase).unwrap_or_else(|| {
        detail.map_or_else(
            || b"tool activity".to_vec(),
            |record| record.tool_name.as_bytes().to_vec(),
        )
    });
    let phrase = reproject_truncated_command_phrase(&raw_phrase, detail).unwrap_or(raw_phrase);
    let phrase = highlight_command_phrase(&phrase, detail, b"");
    let mut child = format!("{connector} ").into_bytes();
    child.extend_from_slice(&phrase);
    let mut row = if entry_shows_diff_stats(detail) {
        accent_trailing_diff_stats(&child, b"", styles)
    } else {
        child
    };
    let Some(continuation) = subagent_status_continuation(entry, detail) else {
        return row;
    };
    row.push(b'\n');
    row.extend_from_slice(if connector == "\u{2514}" {
        b"  "
    } else {
        "\u{2502} ".as_bytes()
    });
    row.extend_from_slice(continuation);
    row
}

#[allow(
    clippy::too_many_arguments,
    reason = "group installation combines projection state, source data, and render policy"
)]
fn install_expanded_group<F>(
    projection: &mut Projection,
    entries: &[TranscriptEntry],
    status_indices: &[usize],
    details: &[ToolDetailRecord],
    detail_indices: &HashMap<u32, usize>,
    summary: Summary,
    styles: Styles<'_>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let header = format_group_summary(summary);
    for (child_index, &status_index) in status_indices.iter().enumerate() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        let entry = &entries[status_index];
        let Some(entry_id) = tool_status_entry_id(entry) else {
            continue;
        };
        let detail = detail_indices.get(&entry_id).map(|&index| &details[index]);
        let connector = if child_index + 1 == status_indices.len() {
            "\u{2514}"
        } else {
            "\u{251c}"
        };
        let child = format_expanded_child(entry, detail, connector, styles);
        let bytes = if child_index == 0 {
            let mut bytes = header.clone();
            bytes.push(b'\n');
            bytes.extend_from_slice(&child);
            bytes
        } else {
            child
        };
        projection.set_override(status_index, TranscriptBlockKind::ToolStatus, bytes);
    }
    Ok(())
}

fn presentation_group_id(detail: Option<&ToolDetailRecord>) -> Option<ToolPresentationGroupId> {
    detail.and_then(|record| record.presentation_group_id)
}

fn sorted_detail_for_entry(details: &[ToolDetailRecord], entry_id: u32) -> Option<&ToolDetailRecord> {
    details
        .binary_search_by_key(&entry_id, |detail| detail.entry_id)
        .ok()
        .map(|index| &details[index])
}

/// Returns the first entry that an incremental relationship rebuild must revisit.
#[must_use]
pub fn incremental_rebuild_start(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    dirty_entry_index: usize,
) -> Option<usize> {
    if dirty_entry_index >= entries.len() {
        return None;
    }
    let mut first = dirty_entry_index;
    let dirty_group = presentation_group_id(sorted_detail_for_entry(details, entries[first].id()));
    if let Some(group_id) = dirty_group {
        for (index, entry) in entries.iter().enumerate() {
            let Some(detail) = sorted_detail_for_entry(details, entry.id()) else {
                continue;
            };
            let Some(candidate) = detail.presentation_group_id else {
                continue;
            };
            if candidate == group_id {
                first = first.min(index);
            }
        }
    }
    let first_entry = &entries[first];
    if tool_status_entry_id(first_entry).is_none()
        && !is_attached_entry(first_entry)
        && !is_transparent_compact_entry(first_entry)
    {
        return Some(first);
    }
    while first > 0 {
        let previous = &entries[first - 1];
        if tool_status_entry_id(previous).is_none()
            && !is_attached_entry(previous)
            && !is_transparent_compact_entry(previous)
        {
            break;
        }
        first -= 1;
    }
    Some(first)
}

fn hide_attached_rows(entries: &[TranscriptEntry], entry_actions: &mut [ProjectionAction], status_index: usize) {
    for index in status_index + 1..entries.len() {
        if tool_status_entry_id(&entries[index]).is_some() {
            break;
        }
        if is_attached_entry(&entries[index]) {
            entry_actions[index] = ProjectionAction::Hide;
            continue;
        }
        if !is_transparent_compact_entry(&entries[index]) {
            break;
        }
    }
}

#[allow(
    dead_code,
    reason = "the unstyled entry point is retained for callers without terminal styling"
)]
fn build(entries: &[TranscriptEntry], details: &[ToolDetailRecord], cols: u16) -> Projection {
    build_with_style_and_stats::<fn() -> bool>(
        entries,
        details,
        cols,
        None,
        false,
        SummaryStyle::default(),
        Styles::default(),
        ProjectionMode::Compact,
        None,
        None,
    )
    .expect("no checkpoint can report pending input")
}

/// Builds a compact tool-group projection.
#[must_use]
pub fn build_styled(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
) -> Projection {
    build_with_style_and_stats::<fn() -> bool>(
        entries,
        details,
        cols,
        None,
        false,
        style,
        styles,
        ProjectionMode::Compact,
        None,
        None,
    )
    .expect("no checkpoint can report pending input")
}

/// Builds an expanded projection and checks for pending input at bounded intervals.
///
/// Materializes the same relationships the live full transcript caches, so
/// every full-transcript build shares one width policy.
pub fn build_expanded_styled_interruptible<F>(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let relationships = build_with_style_and_stats(
        entries,
        details,
        u16::MAX,
        None,
        false,
        SummaryStyle::default(),
        styles,
        ProjectionMode::Expanded,
        None,
        checkpoint.as_deref_mut(),
    )?;
    materialize_expanded_relationships_range_interruptible(&relationships, 0, cols, style, checkpoint)
}

/// Builds unclipped expanded relationships for later width-specific materialization.
pub fn build_expanded_relationships_interruptible<F>(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    build_with_style_and_stats(
        entries,
        details,
        u16::MAX,
        None,
        false,
        SummaryStyle::default(),
        Styles::default(),
        ProjectionMode::Expanded,
        None,
        checkpoint,
    )
}

/// Materializes an expanded relationship suffix at a concrete width and style.
pub fn materialize_expanded_relationships_range_interruptible<F>(
    relationships: &Projection,
    start_index: usize,
    cols: u16,
    style: SummaryStyle<'_>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    assert!(start_index <= relationships.entry_actions.len());
    let mut projection = Projection {
        entry_actions: Vec::with_capacity(relationships.entry_actions.len() - start_index),
    };
    for action in &relationships.entry_actions[start_index..] {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        match action {
            ProjectionAction::Keep => projection.entry_actions.push(ProjectionAction::Keep),
            ProjectionAction::Hide => projection.entry_actions.push(ProjectionAction::Hide),
            ProjectionAction::Override { kind, bytes, .. } => {
                projection.push_override(*kind, materialize_expanded_override(bytes, cols, style));
            }
        }
    }
    Ok(projection)
}

/// Fits one expanded override to `cols` without hiding any of it. The full
/// transcript exists to show everything, so rows word-wrap instead of
/// clipping, and each wrapped row continues under its own tree rail.
fn materialize_expanded_override(bytes: &[u8], cols: u16, style: SummaryStyle<'_>) -> Vec<u8> {
    let mut output = Vec::new();
    for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        if index != 0 {
            output.push(b'\n');
        }
        let styled = if line.starts_with(b"\xe2\x97\x8f") {
            apply_summary_style(line, style)
        } else {
            line.to_vec()
        };
        output.extend(transcript_blocks::wrap_full_tool_status(
            &styled,
            cols,
            TreeContinuation::for_row(line).prefix(),
        ));
    }
    output
}

/// How a wrapped expanded row continues below its tree glyph.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TreeContinuation {
    /// A non-final child and its continuation keep the rail.
    Rail,
    /// The header and the final child indent past their marker.
    Indent,
}

impl TreeContinuation {
    fn for_row(row: &[u8]) -> Self {
        if row.starts_with("\u{251c}".as_bytes()) || row.starts_with("\u{2502}".as_bytes()) {
            Self::Rail
        } else {
            Self::Indent
        }
    }

    const fn prefix(self) -> &'static [u8] {
        match self {
            Self::Rail => "\u{2502} ".as_bytes(),
            Self::Indent => b"  ",
        }
    }
}

/// Builds a compact projection while omitting the focused tool's stable child row.
#[must_use]
pub fn build_styled_focused(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    focused_entry_id: Option<u32>,
    collapse_tool_calls: bool,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
) -> Projection {
    build_styled_focused_interruptible::<fn() -> bool>(
        entries,
        details,
        cols,
        focused_entry_id,
        collapse_tool_calls,
        style,
        styles,
        None,
    )
    .expect("no checkpoint can report pending input")
}

/// Builds a focused compact projection with bounded interruption checks.
#[allow(clippy::too_many_arguments)]
pub fn build_styled_focused_interruptible<F>(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    focused_entry_id: Option<u32>,
    collapse_tool_calls: bool,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
    checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    build_with_style_and_stats(
        entries,
        details,
        cols,
        focused_entry_id,
        collapse_tool_calls,
        style,
        styles,
        ProjectionMode::Compact,
        None,
        checkpoint,
    )
}

#[allow(dead_code, reason = "retained as the indexed-lookup proof seam")]
fn build_with_stats(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    stats: &mut BuildStats,
) -> Projection {
    build_with_style_and_stats::<fn() -> bool>(
        entries,
        details,
        cols,
        None,
        false,
        SummaryStyle::default(),
        Styles::default(),
        ProjectionMode::Compact,
        Some(stats),
        None,
    )
    .expect("no checkpoint can report pending input")
}

#[allow(clippy::too_many_arguments)]
fn build_with_style_and_stats<F>(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    cols: u16,
    focused_entry_id: Option<u32>,
    collapse_tool_calls: bool,
    style: SummaryStyle<'_>,
    styles: Styles<'_>,
    mode: ProjectionMode,
    mut stats: Option<&mut BuildStats>,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<Projection, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut projection = Projection {
        entry_actions: vec![ProjectionAction::Keep; entries.len()],
    };
    if mode == ProjectionMode::Compact {
        for (entry, action) in entries.iter().zip(&mut projection.entry_actions) {
            if matches!(
                entry,
                TranscriptEntry::RawBytes {
                    inline_hidden: false,
                    class: RawEntryClass::CommandOutput,
                    ..
                }
            ) {
                *action = ProjectionAction::Hide;
            }
        }
    }

    let mut detail_indices = HashMap::with_capacity(details.len());
    for (detail_index, detail) in details.iter().enumerate() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        detail_indices.entry(detail.entry_id).or_insert(detail_index);
    }

    let mut presentation_group_indices = vec![None; entries.len()];
    let mut presentation_groups = Vec::<PresentationGroup>::new();
    let mut presentation_group_by_id = HashMap::<ToolPresentationGroupId, usize>::new();
    for (entry_index, entry) in entries.iter().enumerate() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if mode == ProjectionMode::Compact && !transcript_blocks::is_entry_visible_in_compact_presentation(entry) {
            continue;
        }
        let Some(entry_id) = tool_status_entry_id(entry) else {
            continue;
        };
        let detail = detail_for_entry(details, &detail_indices, entry_id, &mut stats);
        if status_names_ask(entry, detail) {
            continue;
        }
        let Some(group_id) = presentation_group_id(detail) else {
            continue;
        };
        let group_index = *presentation_group_by_id.entry(group_id).or_insert_with(|| {
            presentation_groups.push(PresentationGroup {
                anchor_index: entry_index,
                status_indices: Vec::new(),
                summary: Summary::default(),
            });
            presentation_groups.len() - 1
        });
        let group = &mut presentation_groups[group_index];
        group.status_indices.push(entry_index);
        observe_tool(&mut group.summary, detail);
        presentation_group_indices[entry_index] = Some(group_index);
    }
    for group in &mut presentation_groups {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        group
            .status_indices
            .sort_by_key(|&index| tool_status_entry_id(&entries[index]).expect("status entry"));
    }

    if mode == ProjectionMode::Expanded {
        for group in &presentation_groups {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            install_expanded_group(
                &mut projection,
                entries,
                &group.status_indices,
                details,
                &detail_indices,
                group.summary,
                styles,
                checkpoint.as_deref_mut(),
            )?;
        }
        let mut index = 0;
        while index < entries.len() {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            if presentation_group_indices[index].is_some() || tool_status_entry_id(&entries[index]).is_none() {
                index += 1;
                continue;
            }
            let entry_id = tool_status_entry_id(&entries[index]).expect("checked status entry");
            let detail = detail_for_entry(details, &detail_indices, entry_id, &mut stats);
            if status_names_ask(&entries[index], detail) {
                index += 1;
                continue;
            }
            let mut status_indices = Vec::new();
            let mut summary = Summary::default();
            while index < entries.len() {
                build_checkpoint::tick(checkpoint.as_deref_mut())?;
                if presentation_group_indices[index].is_some() {
                    break;
                }
                if let Some(group_entry_id) = tool_status_entry_id(&entries[index]) {
                    let group_detail = detail_for_entry(details, &detail_indices, group_entry_id, &mut stats);
                    if status_names_ask(&entries[index], group_detail) {
                        break;
                    }
                    observe_tool(&mut summary, group_detail);
                    status_indices.push(index);
                    index += 1;
                    continue;
                }
                if !is_attached_entry(&entries[index]) && !is_transparent_compact_entry(&entries[index]) {
                    break;
                }
                index += 1;
            }
            install_expanded_group(
                &mut projection,
                entries,
                &status_indices,
                details,
                &detail_indices,
                summary,
                styles,
                checkpoint.as_deref_mut(),
            )?;
        }
        return Ok(projection);
    }

    let mut index = 0;
    while index < entries.len() {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        if projection.entry_actions[index] != ProjectionAction::Keep
            || !transcript_blocks::is_entry_visible_in_compact_presentation(&entries[index])
        {
            index += 1;
            continue;
        }
        let Some(entry_id) = tool_status_entry_id(&entries[index]) else {
            index += 1;
            continue;
        };
        if let Some(group_index) = presentation_group_indices[index] {
            let group = &presentation_groups[group_index];
            if index != group.anchor_index {
                projection.entry_actions[index] = ProjectionAction::Hide;
                index += 1;
                continue;
            }
            for &status_index in &group.status_indices {
                projection.entry_actions[status_index] = ProjectionAction::Hide;
                hide_attached_rows(entries, &mut projection.entry_actions, status_index);
            }
            let group = format_group_block(
                entries,
                &group.status_indices,
                details,
                &detail_indices,
                group.summary,
                focused_entry_id,
                collapse_tool_calls,
                cols,
                style,
                styles,
            );
            projection.set_group(index, group);
            index += 1;
            continue;
        }
        let detail = detail_for_entry(details, &detail_indices, entry_id, &mut stats);
        if status_names_ask(&entries[index], detail) {
            index += 1;
            continue;
        }
        let first_index = index;
        let mut status_indices = Vec::new();
        let mut summary = Summary::default();
        while index < entries.len() {
            build_checkpoint::tick(checkpoint.as_deref_mut())?;
            if !transcript_blocks::is_entry_visible_in_compact_presentation(&entries[index]) {
                index += 1;
                continue;
            }
            if presentation_group_indices[index].is_some() {
                break;
            }
            if let Some(group_entry_id) = tool_status_entry_id(&entries[index]) {
                let group_detail = detail_for_entry(details, &detail_indices, group_entry_id, &mut stats);
                if status_names_ask(&entries[index], group_detail) {
                    break;
                }
                observe_tool(&mut summary, group_detail);
                status_indices.push(index);
                projection.entry_actions[index] = ProjectionAction::Hide;
                index += 1;
                continue;
            }
            if is_attached_entry(&entries[index]) {
                projection.entry_actions[index] = ProjectionAction::Hide;
                index += 1;
                continue;
            }
            if !is_transparent_compact_entry(&entries[index]) {
                break;
            }
            index += 1;
        }
        let group = format_group_block(
            entries,
            &status_indices,
            details,
            &detail_indices,
            summary,
            focused_entry_id,
            collapse_tool_calls,
            cols,
            style,
            styles,
        );
        projection.set_group(first_index, group);
    }
    Ok(projection)
}

#[cfg(test)]
mod tests;
