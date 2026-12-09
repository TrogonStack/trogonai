//! Folding the older half of a conversation into a summary of it.
//!
//! The summary is written for the model rather than for a person, so it is
//! evidence rather than narrative: what was asked, what was answered, which
//! tools ran and what they left behind. It is capped in three directions at
//! once, by lines, by characters and by how much of any one line survives,
//! because a summary that grows with the conversation is not a compaction.

use crate::constants::BLANKS;
use crate::constants::EVIDENCE_ARGUMENTS_MAX_CHARS;
use crate::constants::EVIDENCE_PREVIEW_MAX_CHARS;
use crate::constants::MAX_PUBLIC_HANDLE_BYTES;
use crate::constants::READ_TOOL_RESULT;
use crate::constants::SUMMARY_MAX_BULLET_CHARS;
use crate::constants::SUMMARY_MAX_CHARS;
use crate::constants::SUMMARY_MAX_LINES;
use crate::constants::SUMMARY_MAX_USER_REQUESTS;
use std::collections::BTreeSet;

use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::history::{CompactedSummaryHistoryTurn, HistoryTurn, LegacyCompactedContext};
use trogonai_harness_types::memory::StoredOutput;
use trogonai_harness_types::persisted_result::PersistedToolResult;

use crate::turn::interrupted_turn_notice;

/// Replaces the older turns of a history with a summary of them.
///
/// Answers whether anything was folded away. A history that already fits, or
/// one whose ceiling is zero because no ceiling was asked for, is left alone.
///
/// A ceiling of one turn or less cannot hold both a summary and a turn, so it
/// drops the oldest turns without writing one: a summary that displaced the
/// only turn kept would leave the model with a description of a conversation
/// and none of it.
pub fn compact_history(history: &mut Vec<HistoryTurn>, max_history_turns: usize) -> bool {
    if max_history_turns == 0 || history.len() <= max_history_turns {
        return false;
    }

    if max_history_turns <= 1 {
        let excess = history.len() - max_history_turns;
        history.drain(..excess);
        return true;
    }

    let preserve_recent_turns = preserved_recent_turn_count(max_history_turns);
    let existing_summary_len = usize::from(matches!(history.first(), Some(HistoryTurn::CompactedSummary(_))));
    if history.len() <= existing_summary_len + preserve_recent_turns {
        return false;
    }

    let keep_from = history.len() - preserve_recent_turns;
    if keep_from <= existing_summary_len {
        return false;
    }

    let existing = match history.first() {
        Some(HistoryTurn::CompactedSummary(entry)) => Some(entry.clone()),
        _ => None,
    };
    let next_summary = build_compacted_summary_turn(existing.as_ref(), &history[existing_summary_len..keep_from]);

    let preserved = history.split_off(keep_from);
    history.clear();
    history.push(HistoryTurn::CompactedSummary(next_summary));
    history.extend(preserved);
    true
}

/// Adds a finished turn to a prompt history and puts the cap back on.
///
/// The projection a model is shown is capped, so a turn arriving at the end can
/// push an older one out. Compacting here is what keeps the projection at the
/// size it was asked for rather than letting it grow between snapshots.
pub fn append_history_turn_to_owned_context(
    context: &mut Vec<HistoryTurn>,
    turn: HistoryTurn,
    max_history_turns: usize,
) {
    context.push(turn);
    compact_history(context, max_history_turns);
}

/// The prompt history a model is shown, owned by whoever asked for it.
///
/// Everything before `context_history_start` is what the conversation has
/// already agreed to forget, so it arrives as a single summary rather than as
/// turns. What follows is the conversation itself, capped the same way a live
/// one is.
#[must_use]
pub fn snapshot_owned_context_history(
    canonical_history: &[HistoryTurn],
    context_history_start: usize,
    max_history_turns: usize,
) -> Vec<HistoryTurn> {
    let start = context_history_start.min(canonical_history.len());
    let mut copy = Vec::new();
    append_compacted_prefix(&mut copy, &canonical_history[..start]);
    copy.extend_from_slice(&canonical_history[start..]);
    compact_history(&mut copy, max_history_turns);
    copy
}

/// Puts what the conversation has forgotten into one summary.
///
/// A prefix that is nothing but an earlier summary is already in that shape and
/// is carried across as it stands.
fn append_compacted_prefix(destination: &mut Vec<HistoryTurn>, history: &[HistoryTurn]) {
    if history.is_empty() {
        return;
    }

    let existing = match history.first() {
        Some(HistoryTurn::CompactedSummary(summary)) => Some(summary),
        _ => None,
    };
    let removed = &history[usize::from(existing.is_some())..];
    if removed.is_empty() {
        destination.extend_from_slice(history);
        return;
    }

    destination.push(HistoryTurn::CompactedSummary(build_compacted_summary_turn(
        existing, removed,
    )));
}

/// The summary turn that stands in for the turns being removed.
///
/// The counts accumulate across compactions, so a session says how many turns
/// it has folded away in total and how many times it has done so, not how many
/// the last round took.
#[must_use]
pub fn build_compacted_summary_turn(
    existing: Option<&CompactedSummaryHistoryTurn>,
    removed: &[HistoryTurn],
) -> CompactedSummaryHistoryTurn {
    CompactedSummaryHistoryTurn {
        summary: build_compacted_summary_text(existing, removed),
        removed_turn_count: existing.map_or(0, |entry| entry.removed_turn_count) + removed.len(),
        compaction_count: existing.map_or(0, |entry| entry.compaction_count) + 1,
        legacy: LegacyCompactedContext {
            root_user_messages: Vec::new(),
            root_user_messages_complete: false,
            permission_feedback: Vec::new(),
            permission_feedback_complete: false,
        },
    }
}

/// What the removed turns amounted to.
fn build_compacted_summary_text(existing: Option<&CompactedSummaryHistoryTurn>, removed: &[HistoryTurn]) -> String {
    let mut lines = vec![
        "Conversation summary:".to_owned(),
        format!("- Earlier turns compacted: {}", removed.len()),
    ];

    // Derived memory must not consume the space needed for current corrections.
    append_user_summary_lines(&mut lines, removed);

    if let Some(entry) = existing {
        lines.push("- Previously compacted context:".to_owned());
        for line in entry.summary.split('\n') {
            let trimmed = line.trim_matches(BLANKS);
            if trimmed.is_empty() {
                continue;
            }
            lines.push(format!("  {trimmed}"));
        }
    }

    append_assistant_summary_lines(&mut lines, removed);
    append_execution_summary_lines(&mut lines, removed);
    append_interrupted_summary_lines(&mut lines, removed);

    if lines.len() <= 2 {
        lines.push("- Earlier conversation context compacted.".to_owned());
    }

    compress_summary_lines(&lines)
}

/// The original request and recent user guidance, shortened in their own words.
fn append_user_summary_lines(lines: &mut Vec<String>, removed: &[HistoryTurn]) {
    let mut requests = removed
        .iter()
        .filter_map(HistoryTurn::user)
        .map(|user| compact_line_text(&user.text, SUMMARY_MAX_BULLET_CHARS))
        .filter(|summary| !summary.is_empty());
    let Some(original) = requests.next() else {
        return;
    };
    lines.push("- Recent user requests:".to_owned());
    lines.push(format!("  - {original}"));
    let recent = requests.rev().take(SUMMARY_MAX_USER_REQUESTS - 1).collect::<Vec<_>>();
    for summary in recent.into_iter().rev() {
        lines.push(format!("  - {summary}"));
    }
}

/// The first few things the model answered, shortened.
fn append_assistant_summary_lines(lines: &mut Vec<String>, removed: &[HistoryTurn]) {
    let mut added = 0usize;
    let mut saw_header = false;
    for turn in removed {
        let Some(assistant) = turn.assistant_text() else {
            continue;
        };
        let summary = compact_line_text(assistant, SUMMARY_MAX_BULLET_CHARS);
        if summary.is_empty() {
            continue;
        }
        if !saw_header {
            lines.push("- Assistant outcomes:".to_owned());
            saw_header = true;
        }
        lines.push(format!("  - {summary}"));
        added += 1;
        if added >= 3 {
            break;
        }
    }
}

/// The first few things the tools did, and the files they left changed.
fn append_execution_summary_lines(lines: &mut Vec<String>, removed: &[HistoryTurn]) {
    let mut added = 0usize;
    let mut saw_header = false;
    for turn in removed {
        let Some(execution) = turn.execution() else {
            continue;
        };

        for step in &execution.tool_steps {
            for result in &step.tool_results {
                if !saw_header {
                    lines.push("- Tool execution evidence:".to_owned());
                    saw_header = true;
                }
                lines.push(format_tool_result_evidence_line(result, step.call_for(&result.call)));
                added += 1;
                if added >= 4 {
                    return;
                }
            }
        }

        for file in &execution.files {
            if !saw_header {
                lines.push("- Tool execution evidence:".to_owned());
                saw_header = true;
            }
            let stale = if file.stale { ", stale" } else { "" };
            lines.push(format!("  - file {}: {}{stale}", file.action.label(), file.path));
            added += 1;
            if added >= 4 {
                return;
            }
        }
    }
}

/// The turns that stopped before they were done, and why.
fn append_interrupted_summary_lines(lines: &mut Vec<String>, removed: &[HistoryTurn]) {
    let mut added = 0usize;
    let mut saw_header = false;
    for turn in removed {
        let HistoryTurn::Interrupted(entry) = turn else {
            continue;
        };

        if !saw_header {
            lines.push("- Incomplete turns:".to_owned());
            saw_header = true;
        }

        lines.push(format!("  - {}", interrupted_turn_notice(entry.terminal_reason).body));
        added += 1;
        if added >= 3 {
            break;
        }
    }
}

/// What the model is told when the context budget dropped older turns.
///
/// A different sentence from a compaction, because nothing was summarized: the
/// turns are simply not being sent this time, and the evidence they carried is
/// spelled out so that the work they did is not repeated.
#[must_use]
pub fn format_budget_trimmed_history_context(history: &[HistoryTurn], keep: &[bool]) -> String {
    let omitted = keep.iter().filter(|kept| !**kept).count();
    let mut lines = vec![format!(
        "Context budget trimmed {omitted} older history turn(s). \
         Recent turns are preserved verbatim."
    )];
    let mut evidence_lines = Vec::new();
    let mut added = 0usize;
    let mut handles = false;
    for (turn, kept) in history.iter().zip(keep) {
        if *kept {
            continue;
        }
        let evidence = append_budget_evidence_for_turn(&mut evidence_lines, turn, 6 - added.min(6));
        added += evidence.lines;
        handles |= evidence.handles;
        if added >= 6 {
            break;
        }
    }
    let mut header = "Preserved key evidence from trimmed turns".to_owned();
    if handles {
        header.push_str(&format!(
            " (open a handle with {READ_TOOL_RESULT} to see that result in full)"
        ));
    }
    header.push(':');
    lines.push(header);
    lines.append(&mut evidence_lines);
    if added == 0 {
        lines.push("- No tool evidence was present in trimmed turns.".to_owned());
    }
    // After the evidence, so that a long carried summary is what the
    // character cap drops rather than the handles that open the trimmed results.
    append_budget_compacted_summary_lines(&mut lines, history, keep);
    compress_summary_lines(&lines)
}

/// The summary a trimmed turn was itself carrying, when one of them was one.
///
/// Only the first, because a history holds at most one compacted summary and
/// finding a second would mean the history was assembled wrong.
fn append_budget_compacted_summary_lines(lines: &mut Vec<String>, history: &[HistoryTurn], keep: &[bool]) {
    for (turn, kept) in history.iter().zip(keep) {
        if *kept {
            continue;
        }
        let HistoryTurn::CompactedSummary(entry) = turn else {
            continue;
        };

        lines.push("Preserved compacted summary from trimmed history:".to_owned());
        let mut added = 0usize;
        for line in entry.summary.split('\n') {
            let summary = compact_line_text(line, carried_line_limit(line));
            if summary.is_empty() {
                continue;
            }
            lines.push(format!("- {summary}"));
            added += 1;
            if added >= 6 {
                break;
            }
        }
        if added == 0 {
            lines.push("- Compacted summary was present but empty.".to_owned());
        }
        return;
    }
}

/// How much of one carried summary line to keep.
///
/// A line naming a stored result keeps its whole handle even past the usual
/// cap: half a handle opens nothing, and a long tool name can push the handle
/// past the cap on its own.
fn carried_line_limit(line: &str) -> usize {
    let line = compact_line_text(line, SUMMARY_MAX_BULLET_CHARS + MAX_PUBLIC_HANDLE_BYTES);
    let handle_end = line.find("handle=").map(|start| {
        let value = start + "handle=".len();
        line[value..].find(' ').map_or(line.len(), |end| value + end)
    });
    handle_end.map_or(SUMMARY_MAX_BULLET_CHARS, |end| end.max(SUMMARY_MAX_BULLET_CHARS))
}

/// What one trimmed turn added to the note.
struct BudgetEvidence {
    /// How many evidence lines it wrote.
    lines: usize,
    /// Whether any of them named a handle the model can open.
    handles: bool,
}

/// The evidence one trimmed turn contributes, up to what is left of the budget.
fn append_budget_evidence_for_turn(lines: &mut Vec<String>, turn: &HistoryTurn, remaining: usize) -> BudgetEvidence {
    let mut evidence = BudgetEvidence {
        lines: 0,
        handles: false,
    };
    if remaining == 0 {
        return evidence;
    }
    let Some(execution) = turn.execution() else {
        return evidence;
    };

    for step in &execution.tool_steps {
        for result in &step.tool_results {
            lines.push(format_tool_result_evidence_line(result, step.call_for(&result.call)));
            evidence.lines += 1;
            evidence.handles |= result.memory.output().handle().is_some();
            if evidence.lines >= remaining {
                return evidence;
            }
        }
    }
    for file in &execution.files {
        let stale = if file.stale { ", stale" } else { "" };
        lines.push(format!("- file {}: {}{stale}", file.action.label(), file.path));
        evidence.lines += 1;
        if evidence.lines >= remaining {
            return evidence;
        }
    }
    evidence
}

/// One line saying which call a result answered, how it went and where the rest of it is.
///
/// The handle comes right after the name, so that cutting a long line short
/// never cuts the handle in half. The arguments follow because they are what
/// tells two calls to the same tool apart: a preview of the stored output often
/// opens with the same wrapper for every call, so it alone cannot say which
/// handle holds what.
fn format_tool_result_evidence_line(result: &PersistedToolResult, call: Option<&ToolCall>) -> String {
    let name = &result.tool_name;
    let status = result.status.label();
    let bytes = result.memory.stored_output_bytes();
    let mut arguments = String::new();
    if let Some(call) = call.filter(|call| !call.arguments_json.trim().is_empty()) {
        arguments = format!(
            " {}",
            compact_line_text(&call.arguments_json, EVIDENCE_ARGUMENTS_MAX_CHARS)
        );
    }
    match result.memory.output() {
        StoredOutput::OutOfLine { handle, preview } => {
            let compact_preview = compact_line_text(preview, EVIDENCE_PREVIEW_MAX_CHARS);
            format!("- {name} {status} handle={handle} ({bytes} stored bytes){arguments} preview={compact_preview}")
        }
        StoredOutput::Inline => format!("- {name} {status} ({bytes} stored bytes){arguments}"),
    }
}

/// Roughly how much of a model's context one stored turn would take up.
///
/// A count of words weighted by length rather than a real tokenizer, because
/// what it decides is which turns to drop, and being wrong about that by a few
/// percent drops the same turns.
#[must_use]
pub fn estimate_history_turn_tokens(turn: &HistoryTurn) -> usize {
    match turn {
        HistoryTurn::CompactedSummary(entry) => estimate_text_tokens(&entry.summary),
        HistoryTurn::Assistant(entry) => {
            estimate_text_tokens(&entry.user.text)
                + estimate_text_tokens(&entry.assistant)
                + estimate_execution_tokens(&entry.execution)
        }
        HistoryTurn::Interrupted(entry) => {
            estimate_text_tokens(&entry.user.text)
                + entry.assistant.as_deref().map_or(0, estimate_text_tokens)
                + estimate_execution_tokens(&entry.execution)
        }
    }
}

/// The same estimate, for what a turn's tool calls carried.
fn estimate_execution_tokens(execution: &ExecutionMemory) -> usize {
    // The named skills' instructions travel in the prompt.
    let mut total = trogonai_harness_types::context_note::named_skill_text(&execution.context_notes)
        .map_or(0, estimate_text_tokens);
    for step in &execution.tool_steps {
        if let Some(assistant) = &step.assistant {
            total += estimate_text_tokens(assistant);
        }
        for call in &step.tool_calls {
            total += estimate_text_tokens(call.name.as_str()) + estimate_text_tokens(&call.arguments_json);
        }
        for result in &step.tool_results {
            match result.memory.output() {
                StoredOutput::OutOfLine { handle, preview } => {
                    total += estimate_text_tokens(preview) + estimate_text_tokens(handle);
                }
                StoredOutput::Inline => total += estimate_text_tokens(&result.output),
            }
            for feedback in &result.permission_feedback {
                total += estimate_text_tokens(feedback);
            }
        }
    }
    for file in &execution.files {
        total += estimate_text_tokens(&file.path) + estimate_text_tokens(file.tool_name.as_str());
    }
    for steering in &execution.steering {
        total += estimate_text_tokens(&steering.text);
        total += steering.assistant_prefix.as_deref().map_or(0, estimate_text_tokens);
    }
    for entry in &execution.external_observations {
        total = total.saturating_add(entry.observation.render().map_or_else(
            |_| estimate_text_tokens(&entry.observation.text),
            |text| estimate_text_tokens(&text),
        ));
    }
    total
}

/// Roughly how many tokens a piece of text would become.
///
/// Four bytes to a token, rounded up, counted per run of non-blank bytes, so
/// that a long word costs more than a short one and the space between them
/// costs nothing.
fn estimate_text_tokens(text: &str) -> usize {
    let mut count = 0usize;
    let mut span_len = 0usize;
    for byte in text.bytes() {
        if matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r') {
            if span_len > 0 {
                count += span_len.div_ceil(4);
                span_len = 0;
            }
        } else {
            span_len += 1;
        }
    }
    if span_len > 0 {
        count += span_len.div_ceil(4);
    }
    count
}

/// The lines of a summary, deduplicated and cut to what a summary may spend.
///
/// A line that has already been said is dropped wherever it appears again, and
/// what will not fit is dropped from the end. Either way the count of what went
/// missing is stated, because a summary that silently stops is one a reader
/// takes for the whole of it.
fn compress_summary_lines(lines: &[String]) -> String {
    let mut out = String::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut line_count = 0usize;
    let mut char_count = 0usize;
    let mut omitted = 0usize;

    for line in lines {
        let normalized = line.trim_matches(BLANKS);
        if normalized.is_empty() {
            continue;
        }
        if !seen.insert(normalized) {
            omitted += 1;
            continue;
        }

        let candidate_chars = normalized.len() + usize::from(line_count > 0);
        if line_count >= SUMMARY_MAX_LINES || char_count + candidate_chars > SUMMARY_MAX_CHARS {
            omitted += 1;
            continue;
        }

        if line_count > 0 {
            out.push('\n');
        }
        out.push_str(normalized);
        line_count += 1;
        char_count += candidate_chars;
    }

    if omitted > 0 && line_count < SUMMARY_MAX_LINES {
        let notice = format!("- ... {omitted} additional line(s) omitted.");
        let candidate_chars = notice.len() + usize::from(line_count > 0);
        if char_count + candidate_chars <= SUMMARY_MAX_CHARS {
            if line_count > 0 {
                out.push('\n');
            }
            out.push_str(&notice);
        }
    }

    out
}

/// How many of the most recent turns a compaction keeps word for word.
fn preserved_recent_turn_count(max_history_turns: usize) -> usize {
    if max_history_turns <= 2 {
        return 1;
    }
    (max_history_turns - 1).min(4)
}

/// One line of text, with its runs of blanks collapsed and its tail cut off.
///
/// Cut on a character boundary rather than a byte one, so that shortening a
/// line never produces text that is not text.
fn compact_line_text(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut wrote_space = false;

    for character in text.chars() {
        if matches!(character, ' ' | '\n' | '\r' | '\t') {
            if !out.is_empty() {
                wrote_space = true;
            }
            continue;
        }

        if wrote_space && out.len() < max_bytes {
            out.push(' ');
            wrote_space = false;
        }
        if out.len() >= max_bytes {
            break;
        }
        if character.len_utf8() > max_bytes - out.len() {
            break;
        }
        out.push(character);
    }

    out.trim_matches(BLANKS).to_owned()
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "compaction_owned_context_history_tests.rs"]
mod owned_context_history_tests;

#[cfg(test)]
#[path = "compaction_owned_context_append_tests.rs"]
mod owned_context_append_tests;
