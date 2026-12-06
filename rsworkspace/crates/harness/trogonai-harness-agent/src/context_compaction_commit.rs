//! Committing a compaction summary back into live history.

use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

use crate::runtime_deps::{CompactionCommitError, ContextCompactionCommitEffect};

/// Why the orchestrator cannot commit compaction without a host effect.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("context compaction is unavailable")]
pub struct ContextCompactionUnavailableError;

/// Commits one compaction summary through the host effect or direct propagation.
pub async fn commit_context_compaction(
    effect: Option<&dyn ContextCompactionCommitEffect>,
    propagate: Option<&(dyn Fn(HistoryTurn) -> Result<(), CompactionCommitError> + Send + Sync)>,
    summary: CompactedSummaryHistoryTurn,
    active_prefix: Option<AssistantHistoryTurn>,
    retained_from: Option<ContextHistoryCut>,
) -> Result<(), CompactionCommitError> {
    if let Some(effect) = effect {
        return effect.commit(summary, active_prefix, retained_from).await;
    }
    if active_prefix.is_some() || retained_from.is_some() {
        return Err(CompactionCommitError::new("context compaction unavailable"));
    }
    let Some(propagate) = propagate else {
        return Err(CompactionCommitError::new("context compaction unavailable"));
    };
    propagate(HistoryTurn::CompactedSummary(summary))
}
