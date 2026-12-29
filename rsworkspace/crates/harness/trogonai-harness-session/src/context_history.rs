//! Which slice of a history a conversation writer still owes the log.

use trogonai_harness_types::context_note::{CapturedRuntimeContext, ContextNoteKind, PersistedContextNote};
use trogonai_harness_types::history::{ContextHistoryCut, HistoryTurn};

use crate::durable_state::{DurableHistory, DurableSessionState};

/// Why a context cut does not fit the history it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContextHistoryError {
    /// The cut starts past what the history holds.
    #[error("the context cut starts past what the history holds")]
    InvalidContextHistoryStart,
}

/// Returns the turns visible from `start` up to but not including `end`.
///
/// # Errors
///
/// Returns [`ContextHistoryError::InvalidContextHistoryStart`] when the cut
/// does not match a causal prefix of the turn's tool steps, steering and external data.
pub fn context_history_range(
    history: &[HistoryTurn],
    start: ContextHistoryCut,
    end: Option<ContextHistoryCut>,
) -> Result<Vec<HistoryTurn>, ContextHistoryError> {
    let mut view = Vec::new();
    let mut raw_index = 0usize;
    for original in history {
        if matches!(original, HistoryTurn::CompactedSummary(_)) {
            continue;
        }
        let index = raw_index;
        raw_index += 1;
        if index < start.turns {
            continue;
        }
        if let Some(limit) = end
            && (index > limit.turns
                || (index == limit.turns
                    && limit.tool_steps == 0
                    && limit.steering == 0
                    && limit.external_observations == 0))
        {
            break;
        }
        let mut turn = original.clone();
        if index == start.turns
            && start.tool_steps > 0
            && let HistoryTurn::Interrupted(entry) = &mut turn
        {
            entry.settle_answered_call();
            // Legacy names describe the whole turn and have no step offsets.
            // The retained steps still carry their own calls and results.
            entry.completed_tool_names.clear();
        }
        let execution = match &mut turn {
            HistoryTurn::Assistant(entry) => &mut entry.execution,
            HistoryTurn::Interrupted(entry) => &mut entry.execution,
            HistoryTurn::CompactedSummary(_) => unreachable!("summaries are skipped above"),
        };
        let first_step = if index == start.turns { start.tool_steps } else { 0 };
        let first_steering = if index == start.turns { start.steering } else { 0 };
        let first_external = if index == start.turns {
            start.external_observations
        } else {
            0
        };
        let partial_limit = end.filter(|limit| index == limit.turns);
        let partial_end = partial_limit.is_some();
        let (last_step, last_steering, last_external) = match partial_limit {
            Some(limit) => (limit.tool_steps, limit.steering, limit.external_observations),
            None => (
                execution.tool_steps.len(),
                execution.steering.len(),
                execution.external_observations.len(),
            ),
        };
        if first_step > last_step
            || last_step > execution.tool_steps.len()
            || first_steering > last_steering
            || last_steering > execution.steering.len()
            || first_external > last_external
            || !external_cut_is_valid(execution, first_step, first_external)
            || !external_cut_is_valid(execution, last_step, last_external)
        {
            return Err(ContextHistoryError::InvalidContextHistoryStart);
        }
        if partial_end {
            execution.context_notes.retain(|entry| {
                entry.after_tool_steps <= last_step && entry.note.kind != ContextNoteKind::AnswerStatus
            });
        }
        if index == start.turns {
            retain_context_suffix(
                &mut execution.context_notes,
                &mut execution.initial_runtime_context,
                start,
            );
        }
        execution.tool_steps = execution.tool_steps[first_step..last_step].to_vec();
        execution.steering = execution.steering[first_steering..last_steering].to_vec();
        execution.external_observations = execution.external_observations[first_external..last_external].to_vec();
        for entry in &mut execution.external_observations {
            entry.after_tool_steps -= first_step;
        }
        if first_step > 0 && !execution.steering.is_empty() {
            for item in &mut execution.steering {
                if item.after_tool_steps < first_step {
                    return Err(ContextHistoryError::InvalidContextHistoryStart);
                }
                item.after_tool_steps -= first_step;
            }
        }
        if partial_end {
            execution.files.clear();
            execution.turn_summary = None;
            match &mut turn {
                HistoryTurn::Assistant(entry) => {
                    entry.assistant.clear();
                    entry.provider_replay = None;
                }
                HistoryTurn::Interrupted(entry) => {
                    entry.assistant = None;
                    entry.tool_call = None;
                    entry.completed_tool_names.clear();
                    entry.cancelled_command = None;
                }
                HistoryTurn::CompactedSummary(_) => {}
            }
        }
        view.push(turn);
    }
    Ok(view)
}

// Context precedes steering and observations at the same boundary. Only
// answer status follows the final reply, which is outside a partial cut.
pub(crate) fn retain_context_suffix(
    notes: &mut Vec<PersistedContextNote>,
    initial: &mut Option<CapturedRuntimeContext>,
    cut: ContextHistoryCut,
) {
    if cut.tool_steps == 0 && cut.steering == 0 && cut.external_observations == 0 {
        return;
    }
    *initial = None;
    notes.retain_mut(|entry| {
        if entry.after_tool_steps < cut.tool_steps
            || (entry.after_tool_steps == cut.tool_steps && entry.note.kind != ContextNoteKind::AnswerStatus)
        {
            return false;
        }
        entry.after_tool_steps -= cut.tool_steps;
        true
    });
}

fn external_cut_is_valid(execution: &trogonai_harness_types::ExecutionMemory, tool_steps: usize, count: usize) -> bool {
    count <= execution.external_observations.len()
        && execution.external_observations[..count]
            .iter()
            .all(|entry| entry.after_tool_steps <= tool_steps)
        && execution.external_observations[count..]
            .iter()
            .all(|entry| entry.after_tool_steps >= tool_steps)
}

/// Whether a new checkpoint follows the unchanged archive and keeps only a
/// causal suffix of its previous model context, as [`DurableHistory::compact`] does.
#[must_use]
pub fn is_context_compaction(previous: &DurableHistory, next: &DurableHistory) -> bool {
    let Some((HistoryTurn::CompactedSummary(summary), retained)) = next.context().split_first() else {
        return false;
    };
    let archive = &next.turns()[..next.context_start()];
    let Some(prefix) = archive.get(previous.len()..) else {
        return false;
    };
    if !previous
        .turns()
        .iter()
        .zip(archive)
        .all(|(before, after)| same_archive_turn(before, after))
    {
        return false;
    }
    if summary.summary.trim().is_empty()
        || (!prefix.is_empty()
            && !matches!(prefix, [HistoryTurn::Assistant(entry)] if entry.assistant.is_empty() && entry.provider_replay.is_none()))
    {
        return false;
    }
    let raw = raw_history_turn_count(archive);
    if summary.compaction_count != archive.len() - raw + 1
        || summary.removed_turn_count != raw
        || !summary.legacy.root_user_messages.is_empty()
        || !summary.legacy.permission_feedback.is_empty()
    {
        return false;
    }
    let mut source = archive[previous.context_start()..]
        .iter()
        .rev()
        .filter(|turn| !matches!(turn, HistoryTurn::CompactedSummary(_)));
    for (index, kept) in retained.iter().enumerate().rev() {
        let Some(original) = source.next() else {
            return false;
        };
        if original == kept {
            continue;
        }
        // Only the first retained turn can cross the cut.
        if index != 0 || !is_turn_suffix(original, kept) {
            return false;
        }
    }
    true
}

// The durable codec omits the two legacy completeness flags. On decode
// they depend on the removed count, unlike a newly constructed summary.
fn same_archive_turn(before: &HistoryTurn, after: &HistoryTurn) -> bool {
    match (before, after) {
        (HistoryTurn::CompactedSummary(left), HistoryTurn::CompactedSummary(right)) => {
            left.summary == right.summary
                && left.removed_turn_count == right.removed_turn_count
                && left.compaction_count == right.compaction_count
                && left.legacy.root_user_messages == right.legacy.root_user_messages
                && left.legacy.permission_feedback == right.legacy.permission_feedback
        }
        _ => before == after,
    }
}

fn is_turn_suffix(original: &HistoryTurn, kept: &HistoryTurn) -> bool {
    let (Some(before), Some(after)) = (original.execution(), kept.execution()) else {
        return false;
    };
    let cut = ContextHistoryCut {
        tool_steps: before.tool_steps.len().saturating_sub(after.tool_steps.len()),
        steering: before.steering.len().saturating_sub(after.steering.len()),
        external_observations: before
            .external_observations
            .len()
            .saturating_sub(after.external_observations.len()),
        ..Default::default()
    };
    context_history_range(std::slice::from_ref(original), cut, None)
        .is_ok_and(|suffix| suffix.as_slice() == std::slice::from_ref(kept))
}

pub(crate) fn valid_adoption_replacement(previous: &DurableSessionState, next: &DurableSessionState) -> bool {
    if previous.adopted_transcript.is_empty() {
        return true;
    }
    if is_context_compaction(&previous.history, &next.history) {
        next.adopted_transcript.is_empty()
    } else {
        previous.history.context_start() == next.history.context_start()
            && next.adopted_transcript.retains(&previous.adopted_transcript)
    }
}

/// Replaces an older prefix with one summary turn and the retained suffix.
pub fn prepare_compacted_history(
    history: &[HistoryTurn],
    summary: trogonai_harness_types::history::CompactedSummaryHistoryTurn,
    cut: ContextHistoryCut,
) -> Result<Vec<HistoryTurn>, ContextHistoryError> {
    let retained = context_history_range(history, cut, None)?;
    let mut next = Vec::with_capacity(retained.len() + 1);
    next.push(HistoryTurn::CompactedSummary(summary));
    next.extend(retained);
    Ok(next)
}

/// Counts turns that are not compaction summaries.
#[must_use]
pub fn raw_history_turn_count(history: &[HistoryTurn]) -> usize {
    history
        .iter()
        .filter(|turn| !matches!(turn, HistoryTurn::CompactedSummary(_)))
        .count()
}

/// How much older context a compaction may drop while keeping about
/// `keep_recent` recent tokens.
///
/// Walks raw turns from the newest until the estimated tokens reach
/// `keep_recent`. A history whose whole estimate stays under that budget has
/// nothing older to compact. A `keep_recent` of zero keeps only the last raw
/// turn, which is the cut a requested compaction still uses.
#[must_use]
pub fn keep_recent_history_cut(history: &[HistoryTurn], keep_recent: u32) -> Option<ContextHistoryCut> {
    let raw: Vec<&HistoryTurn> = history
        .iter()
        .filter(|turn| !matches!(turn, HistoryTurn::CompactedSummary(_)))
        .collect();
    if raw.len() < 2 {
        return None;
    }
    if keep_recent == 0 {
        return Some(cut_from(raw.len() - 1));
    }
    let mut accumulated = 0usize;
    let mut kept_from = 0usize;
    for (index, turn) in raw.iter().enumerate().rev() {
        accumulated += crate::compaction::estimate_history_turn_tokens(turn);
        if accumulated >= keep_recent as usize {
            kept_from = index;
            break;
        }
    }
    if kept_from == 0 {
        return None;
    }
    Some(cut_from(kept_from))
}

fn cut_from(turns: usize) -> ContextHistoryCut {
    ContextHistoryCut {
        turns,
        tool_steps: 0,
        steering: 0,
        external_observations: 0,
    }
}

#[cfg(test)]
#[path = "context_history_tests.rs"]
mod tests;
