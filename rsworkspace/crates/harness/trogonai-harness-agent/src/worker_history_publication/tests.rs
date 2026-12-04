use futures_executor::block_on;

use trogonai_harness_types::history::CompactedSummaryHistoryTurn;

use super::*;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::gateway::Credential;

struct CommitHandler;

impl ContextCompactionHandler for CommitHandler {
    fn commit(&self, _event: ContextCompaction) -> Result<(), HistoryPublicationError> {
        Ok(())
    }
}

fn route() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("model"),
        authorization: Credential::new("secret").expect("credential").into(),
        credential_source: None,
    }
}

#[test]
fn context_compaction_publication_updates_shared_history() {
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(
            QueuedPrompt::new(
                "queued",
                route(),
                PermissionSnapshot {
                    mode: PermissionMode::Auto,
                },
            ),
            &Tracer::disabled(),
        )
        .expect("enqueue");
    runtime.processing = true;
    runtime.active_turn_id = Some(trogonai_harness_types::TurnId::new(1));
    runtime.queued_history = vec![HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
        "old", 1, 1,
    ))];
    let wait = runtime
        .commit_context_compaction(
            CompactedSummaryHistoryTurn::new("new", 2, 2),
            None,
            Some(trogonai_harness_types::history::ContextHistoryCut {
                turns: 1,
                tool_steps: 0,
                steering: 0,
                external_observations: 0,
            }),
            8,
        )
        .expect("publication");
    let event = match runtime.take_events().pop() {
        Some(WorkerEvent::ContextCompaction(event)) => event,
        other => panic!("expected compaction event, got {other:?}"),
    };
    runtime.resolve_context_compaction(event, &CommitHandler);
    block_on(wait.wait_compaction()).expect("compaction committed");
    assert_eq!(runtime.queued_history.len(), 1);
    let HistoryTurn::CompactedSummary(summary) = &runtime.queued_history[0] else {
        panic!("history was replaced by the summary turn");
    };
    assert_eq!(summary.summary, "new");
}
