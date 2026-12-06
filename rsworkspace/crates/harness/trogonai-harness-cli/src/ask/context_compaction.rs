//! Committing a compacted context back into the live session history.

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::{CompactionCommitError, ContextCompactionCommitEffect};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_session::runtime::RestoredSession;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

use super::run::AskContext;

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// Writes one compaction result into the session the run is holding.
    ///
    /// # Errors
    ///
    /// [`CompactionCommitError`] when the session cannot accept the replacement
    /// history.
    pub async fn commit_context_compaction(
        &self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CompactionCommitError> {
        if self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            return Err(CompactionCommitError::new(
                "no session is open for writing, so compaction cannot be committed",
            ));
        }
        let cut = retained_from.unwrap_or(ContextHistoryCut {
            turns: raw_history_turn_count(
                self.session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .history(),
            ),
            tool_steps: 0,
            steering: 0,
            external_observations: 0,
        });
        let prepared = prepare_compacted_history(
            self.session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .history(),
            summary.clone(),
            cut,
        );
        let tracks_prompt_snapshot = active_prefix.is_some();
        if tracks_prompt_snapshot {
            // Image snapshots for the active prefix are retained by the caller
            // holding the parsed prompt input; nothing to do on the context here.
        }
        let host = self.session_host();
        let durable_result = self
            .with_writable_session(|mut writable| async move {
                let result = writable
                    .commit_context_compaction(summary, active_prefix, retained_from, &host)
                    .await;
                (writable, result)
            })
            .await;
        match durable_result {
            Ok(_) => {
                if tracks_prompt_snapshot {
                    self.prompt_snapshot_committed.set(true);
                }
            }
            Err(error @ (CommitError::Indeterminate | CommitError::CompactionIndeterminate))
                if tracks_prompt_snapshot =>
            {
                self.prompt_snapshot_committed.set(true);
                return Err(CompactionCommitError::new(error.to_string()));
            }
            Err(error) => return Err(CompactionCommitError::new(error.to_string())),
        }
        let language = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .conversation_language()
            .clone();
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restore(RestoredSession::new(language, prepared))
            .map_err(|error| CompactionCommitError::new(error.to_string()))?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl<'ctx, T: HttpTransport + Clone + 'static> ContextCompactionCommitEffect for AskContext<'ctx, T> {
    async fn commit(
        &self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), CompactionCommitError> {
        self.commit_context_compaction(summary, active_prefix, retained_from)
            .await
    }
}

fn raw_history_turn_count(history: &[HistoryTurn]) -> usize {
    history.len()
}

fn prepare_compacted_history(
    history: &[HistoryTurn],
    summary: CompactedSummaryHistoryTurn,
    cut: ContextHistoryCut,
) -> Vec<HistoryTurn> {
    let retain_from = cut.turns.min(history.len());
    let mut prepared = Vec::with_capacity(history.len().saturating_sub(retain_from) + 1);
    prepared.push(HistoryTurn::CompactedSummary(summary));
    prepared.extend_from_slice(&history[retain_from..]);
    prepared
}

#[cfg(test)]
mod tests;
