//! History-publication commit path on the worker queue.

use std::slice;
use std::sync::Arc;

use futures_channel::oneshot;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_types::history::SnapshotFileHold;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

use crate::prompt_queue::QueuedPrompt;
use crate::snapshot_ownership::ActivePromptSnapshotOwnership;
use crate::worker_event::{ContextCompaction, WorkerEvent};
use crate::worker_history::{append_history_turn_projection, prepare_compacted_history};
use crate::worker_runtime::{HistoryPropagationFailedError, WORKER_TRACE_SCOPE, WorkerRuntime};

/// Why history publication failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HistoryPublicationError {
    /// The turn or worker stopped before publication finished.
    #[error("history publication was aborted")]
    Aborted,
    /// The surface returned an unexpected answer.
    #[error("invalid history publication response")]
    InvalidHistoryPublication,
    /// Publication failed for a stated reason.
    #[error("history publication failed: {0}")]
    Failed(String),
}

/// Commits compacted history to its durable owner.
pub trait ContextCompactionHandler {
    /// Commits one context-compaction event.
    fn commit(&self, event: ContextCompaction) -> Result<(), HistoryPublicationError>;
}

/// Whether a history-publication commit is idle or waiting on the surface.
#[derive(Debug, Default)]
pub(crate) enum HistoryPublicationState {
    #[default]
    Idle,
    Waiting {
        turn_id: trogonai_harness_types::TurnId,
        responder: oneshot::Sender<Result<(), HistoryPublicationError>>,
    },
}

/// A turn awaiting the surface to finish publishing history.
pub struct HistoryPublicationWait {
    receiver: oneshot::Receiver<Result<(), HistoryPublicationError>>,
}

impl HistoryPublicationWait {
    /// Waits until a context compaction commit finishes.
    pub async fn wait_compaction(self) -> Result<(), HistoryPublicationError> {
        // A dropped sender means the surface never answered, which is not the
        // same as a commit that reported its own failure.
        self.receiver
            .await
            .unwrap_or(Err(HistoryPublicationError::InvalidHistoryPublication))
    }
}

impl WorkerRuntime {
    fn begin_history_publication(
        &mut self,
        event: WorkerEvent,
    ) -> Result<HistoryPublicationWait, HistoryPublicationError> {
        if self.signals.is_cancel_requested() || self.stop_requested {
            return Err(HistoryPublicationError::Aborted);
        }
        if !matches!(self.history_publication, HistoryPublicationState::Idle) {
            return Err(HistoryPublicationError::Failed(
                "history publication is already pending".to_owned(),
            ));
        }
        let turn_id = self
            .active_turn_id
            .unwrap_or_else(|| trogonai_harness_types::TurnId::new(0));
        let (responder, receiver) = oneshot::channel();
        self.history_publication = HistoryPublicationState::Waiting { turn_id, responder };
        self.push_event(event);
        Ok(HistoryPublicationWait { receiver })
    }

    /// Queues a context compaction commit and waits for the surface to resolve it.
    pub fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
        max_history_turns: usize,
    ) -> Result<HistoryPublicationWait, HistoryPublicationError> {
        self.begin_history_publication(WorkerEvent::ContextCompaction(ContextCompaction {
            turn_id: self
                .active_turn_id
                .unwrap_or_else(|| trogonai_harness_types::TurnId::new(0)),
            summary,
            active_prefix,
            retained_from,
            max_history_turns,
        }))
    }

    /// Resolves a context compaction once the session commit succeeded.
    pub fn resolve_context_compaction<H: ContextCompactionHandler>(&mut self, event: ContextCompaction, handler: &H) {
        let HistoryPublicationState::Waiting { turn_id, responder } = std::mem::take(&mut self.history_publication)
        else {
            return;
        };
        if turn_id != event.turn_id {
            trace_log!(
                Tracer::disabled(),
                WORKER_TRACE_SCOPE,
                "compaction delivery dropped reason=stale turn_id={}",
                event.turn_id.get()
            );
            return;
        }
        let result = if self.stop_requested || self.signals.is_cancel_requested() {
            Err(HistoryPublicationError::Aborted)
        } else {
            self.publish_context_compaction(&event, handler)
        };
        let _ = responder.send(result);
    }

    /// Publishes a context compaction without waiting on the worker queue.
    pub fn publish_context_compaction<H: ContextCompactionHandler>(
        &mut self,
        event: &ContextCompaction,
        handler: &H,
    ) -> Result<(), HistoryPublicationError> {
        let turn = HistoryTurn::CompactedSummary(event.summary.clone());
        self.propagate_history_publication(turn, event.max_history_turns, event.retained_from, || {
            handler.commit(event.clone())
        })?;
        if event.active_prefix.is_some() {
            let _ = self
                .active_prompt_snapshots
                .as_mut()
                .is_some_and(ActivePromptSnapshotOwnership::preserve);
        }
        Ok(())
    }

    fn propagate_history_publication(
        &mut self,
        turn: HistoryTurn,
        max_history_turns: usize,
        retained_from: Option<ContextHistoryCut>,
        commit: impl FnOnce() -> Result<(), HistoryPublicationError>,
    ) -> Result<(), HistoryPublicationError> {
        if self.queued.is_empty() {
            return commit();
        }
        let next_history = if let (HistoryTurn::CompactedSummary(summary), Some(cut)) = (&turn, retained_from) {
            prepare_compacted_history(&self.queued_history, summary.clone(), cut)
                .map_err(|error| HistoryPublicationError::Failed(error.to_string()))?
        } else {
            append_history_turn_projection(&self.queued_history, turn.clone(), max_history_turns)
        };
        let handed_over = self
            .active_prompt_snapshots
            .as_mut()
            .and_then(ActivePromptSnapshotOwnership::handoff);
        let mut prepared = Vec::with_capacity(self.queued.len());
        for prompt in &self.queued {
            prepared.push(
                prepare_prompt_history(prompt, &turn)
                    .map_err(|error| HistoryPublicationError::Failed(error.to_string()))?,
            );
        }
        commit()?;
        if next_history.len() <= self.queued_history.len() {
            trace_log!(
                Tracer::disabled(),
                WORKER_TRACE_SCOPE,
                "queued history replaced by context checkpoint turns={}",
                self.queued_history.len()
            );
        }
        self.queued_history = next_history;
        for (prompt, update) in self.queued.iter_mut().zip(prepared) {
            apply_prompt_history(prompt, update, handed_over.clone());
        }
        Ok(())
    }
}

struct PromptHistoryUpdate {
    catalog: trogonai_harness_images::ImageCatalog,
    root_user_intent_context: RootUserContext,
}

fn prepare_prompt_history(
    prompt: &QueuedPrompt,
    turn: &HistoryTurn,
) -> Result<PromptHistoryUpdate, HistoryPropagationFailedError> {
    let catalog = prompt.authorized_image_catalog.merging_history_turn(turn)?;
    let root_user_intent_context = match &prompt.root_user_intent_context {
        Some(context) => context.refreshed(&prompt.prompt, turn)?,
        None => RootUserContext::from_history(&prompt.prompt, slice::from_ref(turn))?,
    };
    Ok(PromptHistoryUpdate {
        catalog,
        root_user_intent_context,
    })
}

fn apply_prompt_history(
    prompt: &mut QueuedPrompt,
    update: PromptHistoryUpdate,
    handed_over: Option<Arc<dyn SnapshotFileHold>>,
) {
    prompt.authorized_image_catalog = update.catalog;
    prompt.root_user_intent_context = Some(update.root_user_intent_context);
    if let Some(hold) = handed_over {
        prompt.snapshot_file_holds.push(hold);
    }
}

#[cfg(test)]
mod tests;
