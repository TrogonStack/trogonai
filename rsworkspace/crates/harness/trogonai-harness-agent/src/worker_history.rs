//! History-turn image comparison helpers.

use trogonai_harness_session::compaction::snapshot_owned_context_history;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::history::{CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn};

/// The images a history turn attached to its user-facing half.
#[must_use]
pub fn history_turn_images(turn: &HistoryTurn) -> &[ImageAttachment] {
    match turn {
        HistoryTurn::Assistant(turn) => &turn.user.images,
        HistoryTurn::Interrupted(turn) => &turn.user.images,
        HistoryTurn::CompactedSummary(_) => &[],
    }
}

/// Whether two attachment lists name the same snapshots byte-for-byte.
#[must_use]
pub fn same_image_snapshots(left: &[ImageAttachment], right: &[ImageAttachment]) -> bool {
    if left.is_empty() || left.len() != right.len() {
        return false;
    }
    left.iter().all(|image| {
        let Some(other) = right.iter().find(|candidate| candidate.id == image.id) else {
            return false;
        };
        optional_bytes_equal(image.snapshot_path.as_deref(), other.snapshot_path.as_deref())
            && optional_bytes_equal(image.snapshot_sha256.as_deref(), other.snapshot_sha256.as_deref())
    })
}

/// Replaces an older prefix with one summary turn.
///
/// Refuses a cut that does not describe a causal execution prefix.
pub fn prepare_compacted_history(
    history: &[HistoryTurn],
    summary: CompactedSummaryHistoryTurn,
    cut: ContextHistoryCut,
) -> Result<Vec<HistoryTurn>, trogonai_harness_session::context_history::ContextHistoryError> {
    trogonai_harness_session::context_history::prepare_compacted_history(history, summary, cut)
}

/// Adds one turn to a shared history snapshot and caps it.
#[must_use]
pub fn append_history_turn_projection(
    history: &[HistoryTurn],
    turn: HistoryTurn,
    max_history_turns: usize,
) -> Vec<HistoryTurn> {
    let mut next = history.to_vec();
    next.push(turn);
    snapshot_owned_context_history(&next, 0, max_history_turns)
}

/// Whether two optional byte strings are both absent or equal.
#[must_use]
pub fn optional_bytes_equal(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
