use super::*;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::{PersistedToolResult, ToolCall, ToolCallId, ToolName};

fn id() -> JournalId {
    JournalId::new("replay").unwrap()
}
fn session() -> SessionId {
    SessionId::new("replay-session").unwrap()
}
fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("lookup").unwrap(),
        "{}".to_owned(),
    )
}
fn result(call: &ToolCall, text: &str) -> PersistedToolResult {
    PersistedToolResult::new(call.id.clone(), call.name.clone(), PersistedToolStatus::Success, text)
}
fn turn() -> HistoryTurn {
    let a = call("a");
    let b = call("b");
    let c = call("c");
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("question"), "final answer");
    turn.execution.tool_steps = vec![
        ToolExecutionStep::new(
            vec![a.clone(), b.clone()],
            vec![result(&b, "result-b"), result(&a, "result-a")],
        )
        .said("before-a-b"),
        ToolExecutionStep::new(vec![c.clone()], vec![result(&c, "result-c")]).said("before-c"),
    ];
    HistoryTurn::Assistant(Box::new(turn))
}
async fn journal() -> (Arc<MemoryJournalStore>, Journal) {
    let store = Arc::new(MemoryJournalStore::default());
    let journal = Journal::open(store.clone(), id()).await.unwrap();
    (store, journal)
}
fn page(state: &JournalState, cursor: Option<&DurableEventCursor>, limit: usize) -> DurableEventPage {
    project(
        &id(),
        &session(),
        state,
        cursor,
        ReplayLimit::new(NonZeroUsize::new(limit).unwrap()).unwrap(),
    )
    .unwrap()
}
fn source(event: &SessionEvent) -> String {
    match event {
        SessionEvent::TextChunk { text, .. } => text.clone(),
        SessionEvent::ToolStarted { call_id, .. } => format!("start-{}", call_id.as_str()),
        SessionEvent::ToolFinished { result, .. } => result.clone().unwrap(),
        SessionEvent::TurnFinished { outcome } => format!("{outcome:?}"),
        SessionEvent::Compaction { summary, .. } => summary.clone(),
        _ => panic!("unexpected durable projection"),
    }
}

#[test]
fn committed_assistant_rounds_precede_calls_and_results_follow_model_order() {
    block_on(async {
        let (_, mut journal) = journal().await;
        journal.append(JournalEvent::TurnCommitted(turn())).await.unwrap();
        let replay = page(journal.state(), None, 256);
        assert_eq!(
            replay
                .events
                .iter()
                .map(|event| source(&event.event))
                .collect::<Vec<_>>(),
            [
                "before-a-b",
                "start-a",
                "start-b",
                "result-a",
                "result-b",
                "before-c",
                "start-c",
                "result-c",
                "final answer",
                "Completed"
            ]
        );
        assert!(
            replay
                .events
                .iter()
                .all(|event| event.session_id == session() && event.turn_id == TurnId::new(1))
        );
        assert!(!replay.has_more);
    });
}

#[test]
fn bounded_restart_suffix_replay_survives_snapshot_and_new_turn_without_duplicates() {
    block_on(async {
        let (store, mut journal) = journal().await;
        journal.append(JournalEvent::TurnCommitted(turn())).await.unwrap();
        let first = page(journal.state(), None, 3);
        assert!(first.has_more);
        let cursor = DurableEventCursor::from_json(&first.cursor.to_json()).unwrap();
        journal.snapshot().await.unwrap();
        let mut restarted = Journal::open(store.clone(), id()).await.unwrap();
        restarted
            .append(JournalEvent::TurnCommitted(HistoryTurn::Assistant(Box::new(
                AssistantHistoryTurn::new(UserTurn::new("next"), "next answer"),
            ))))
            .await
            .unwrap();
        let mut delivered = first.events;
        let mut cursor = cursor;
        loop {
            let reopened = Journal::open(store.clone(), id()).await.unwrap();
            let replay = page(reopened.state(), Some(&cursor), 3);
            delivered.extend(replay.events);
            cursor = DurableEventCursor::from_json(&replay.cursor.to_json()).unwrap();
            if !replay.has_more {
                break;
            }
        }
        assert_eq!(
            delivered.iter().map(|event| event.seq.get()).collect::<Vec<_>>(),
            (1..=12).collect::<Vec<_>>()
        );
        assert!(page(restarted.state(), Some(&cursor), 3).events.is_empty());
        assert_eq!(source(&delivered[10].event), "next answer");
        assert_eq!(delivered[10].turn_id, TurnId::new(2));
    });
}

#[test]
fn history_replacement_invalidates_cursor_and_replays_compaction_source() {
    block_on(async {
        let (_, mut journal) = journal().await;
        journal.append(JournalEvent::TurnCommitted(turn())).await.unwrap();
        let cursor = page(journal.state(), None, 3).cursor;
        let mut summary = CompactedSummaryHistoryTurn::new("summary source", 1, 1);
        summary.legacy.root_user_messages_complete = false;
        summary.legacy.permission_feedback_complete = false;
        journal
            .append(JournalEvent::HistoryReplaced(vec![HistoryTurn::CompactedSummary(
                summary,
            )]))
            .await
            .unwrap();
        assert_eq!(
            project(
                &id(),
                &session(),
                journal.state(),
                Some(&cursor),
                ReplayLimit::default()
            ),
            Err(ReplayError::CursorInvalid)
        );
        let replay = page(journal.state(), None, 3);
        assert_eq!(replay.events.len(), 1);
        assert_eq!(
            replay.events[0].event,
            SessionEvent::Compaction {
                summary: "summary source".to_owned(),
                removed_turn_count: 1,
                compaction_count: 1
            }
        );
        assert_eq!(
            project(
                &JournalId::new("other").unwrap(),
                &session(),
                journal.state(),
                Some(&replay.cursor),
                ReplayLimit::default()
            ),
            Err(ReplayError::CursorInvalid)
        );
        assert_eq!(
            project(
                &id(),
                &SessionId::new("other-session").unwrap(),
                journal.state(),
                Some(&replay.cursor),
                ReplayLimit::default()
            ),
            Err(ReplayError::CursorInvalid)
        );
    });
}

#[test]
fn open_checkpoint_chunks_are_not_replayed_and_failed_commit_has_failed_outcome() {
    block_on(async {
        let (_, mut journal) = journal().await;
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
        ))
        .unwrap();
        let mut checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &fixture["plain"]["events"][0]["data"],
        )
        .unwrap();
        checkpoint.assistant_source = trogonai_harness_session::DurableBytes::from("provisional chunk");
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint: checkpoint.clone(),
                placed: Vec::new(),
                model: None,
                turn_id: None,
            })))
            .await
            .unwrap();
        let replay = page(journal.state(), None, 3);
        assert!(replay.events.is_empty());
        assert_eq!(replay.cursor.sequence(), EventSequence::new(0));
        let mut interrupted = InterruptedHistoryTurn::cancelled(checkpoint.user);
        interrupted.assistant = Some("committed partial".to_owned());
        interrupted.terminal_reason = InterruptedTerminalReason::Failed;
        journal
            .append(JournalEvent::TurnCommitted(HistoryTurn::Interrupted(Box::new(
                interrupted,
            ))))
            .await
            .unwrap();
        let committed = page(journal.state(), Some(&replay.cursor), 3);
        assert_eq!(
            committed
                .events
                .iter()
                .map(|event| source(&event.event))
                .collect::<Vec<_>>(),
            ["committed partial", "Failed"]
        );
    });
}

#[test]
fn replay_page_limit_and_future_cursor_fail_without_silent_eviction() {
    block_on(async {
        assert_eq!(
            ReplayLimit::new(NonZeroUsize::new(MAX_PAGE_EVENTS + 1).unwrap()),
            Err(ReplayError::TooLarge)
        );
        let (_, journal) = journal().await;
        let mut cursor = page(journal.state(), None, 3).cursor;
        cursor.sequence = EventSequence::new(1);
        assert_eq!(
            project(
                &id(),
                &session(),
                journal.state(),
                Some(&cursor),
                ReplayLimit::default()
            ),
            Err(ReplayError::CursorInvalid)
        );
    });
}

#[test]
fn projected_event_budget_refuses_history_without_returning_a_partial_page() {
    block_on(async {
        let (_, mut journal) = journal().await;
        journal
            .append(JournalEvent::HistoryReplaced(vec![turn(); 1024]))
            .await
            .unwrap();
        assert_eq!(
            project(&id(), &session(), journal.state(), None, ReplayLimit::default()),
            Err(ReplayError::TooLarge)
        );
    });
}

#[test]
fn encoded_event_budget_refuses_escaped_source_without_silent_truncation() {
    let envelope = EventEnvelope {
        protocol_version: trogonai_harness_output::session_event::PROTOCOL_VERSION,
        seq: EventSequence::new(1),
        session_id: session(),
        turn_id: TurnId::new(1),
        event: text_event(&"\\\n".repeat(1_000_000)),
    };
    let mut budget = ProjectionBudget::default();
    budget.retain(&envelope).unwrap();
    budget.retain(&envelope).unwrap();
    let retained = budget.encoded_bytes;
    assert_eq!(budget.retain(&envelope), Err(ReplayError::TooLarge));
    assert_eq!(budget.encoded_bytes, retained);
    assert!(retained <= MAX_LOAD_BYTES);
}

#[test]
fn cursor_prefix_hash_budget_remains_closed_after_exhaustion() {
    let mut writer = PrefixHasher::default();
    let bytes = vec![0; MAX_LOAD_BYTES];
    writer.write_all(&bytes).unwrap();
    writer.write_all(&bytes).unwrap();
    assert!(writer.write_all(b"overflow").is_err());
    assert!(writer.write_all(b"retry").is_err());
    assert!(writer.exhausted);
    assert_eq!(writer.bytes, MAX_LOAD_BYTES * 2);
}
