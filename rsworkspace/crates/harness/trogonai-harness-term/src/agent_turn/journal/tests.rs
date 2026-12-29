use std::sync::Arc;

use futures_util::FutureExt;
use trogonai_harness_agent::portable_journal::{InputKind, JournalInput, JournalInputId};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn};

use super::*;

fn completed() -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("hello"), "hi")))
}

#[test]
fn a_granted_journal_preserves_resumed_and_interrupted_turns_and_rejects_divergence() {
    async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("terminal").unwrap();
        let mut journal = Journal::open(store.clone(), id.clone()).await.unwrap();
        let mut turns = vec![completed()];
        prepare(&mut journal, &turns).await.unwrap();
        turns.push(interrupted());
        record(&mut journal, &turns).await.unwrap();
        let mut reopened = Journal::open(store, id).await.unwrap();
        assert_eq!(reopened.state().history(), turns);
        prepare(&mut reopened, &turns).await.unwrap();
        assert!(prepare(&mut reopened, &turns[..1]).await.is_err());
        assert!(record(&mut reopened, &turns[..1]).await.is_err());
        assert_eq!(reopened.state().history(), turns);
    }
    .now_or_never()
    .unwrap();
}

#[test]
fn a_fenced_terminal_cannot_publish_a_turn() {
    async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("terminal").unwrap();
        let mut journal = Journal::open(store.clone(), id.clone()).await.unwrap();
        store.takeover(&id).unwrap();
        assert!(record(&mut journal, &[completed()]).await.is_err());
        assert!(Journal::open(store, id).await.unwrap().state().history().is_empty());
    }
    .now_or_never()
    .unwrap();
}

fn interrupted() -> HistoryTurn {
    HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("stop"))))
}

#[test]
fn reopening_after_a_failed_append_restores_only_the_saved_suffix_once() {
    async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("terminal").unwrap();
        let mut journal = Journal::open(store.clone(), id.clone()).await.unwrap();
        let turns = [completed(), interrupted(), completed(), interrupted()];
        record(&mut journal, &turns[..1]).await.unwrap();
        store.fail_next_append();
        assert!(record(&mut journal, &turns[..2]).await.is_err());

        let mut reopened = Journal::open(store.clone(), id.clone()).await.unwrap();
        assert_eq!(reopened.state().history(), &turns[..1]);
        assert!(prepare(&mut reopened, &turns[..2]).await.is_ok());
        assert_eq!(reopened.state().history(), &turns[..2]);
        store.fail_next_append_after_write();
        assert!(prepare(&mut reopened, &turns).await.is_err());

        let mut acknowledged = Journal::open(store.clone(), id.clone()).await.unwrap();
        assert_eq!(acknowledged.state().history(), &turns[..3]);
        prepare(&mut acknowledged, &turns).await.unwrap();
        assert_eq!(acknowledged.state().history(), turns);
        let before = acknowledged.state().clone();
        prepare(&mut acknowledged, &turns).await.unwrap();
        assert_eq!(Journal::open(store, id).await.unwrap().state(), &before);
    }
    .now_or_never()
    .unwrap();
}

#[test]
fn recovery_requires_a_matching_prefix_and_a_current_writer_without_pending_work() {
    async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("terminal").unwrap();
        let mut journal = Journal::open(store.clone(), id.clone()).await.unwrap();
        let turns = [completed(), interrupted(), completed()];
        record(&mut journal, &turns[..1]).await.unwrap();
        assert!(prepare(&mut journal, &turns[1..]).await.is_err());
        store.takeover(&id).unwrap();
        assert!(prepare(&mut journal, &turns).await.is_err());
        let mut current = Journal::open(store.clone(), id.clone()).await.unwrap();
        assert_eq!(current.state().history(), &turns[..1]);
        current
            .append(JournalEvent::InputAccepted(JournalInput {
                id: JournalInputId::new("pending").unwrap(),
                operation: None,
                kind: InputKind::FollowUp,
                text: "queued".into(),
            }))
            .await
            .unwrap();
        let before = current.state().clone();
        assert!(prepare(&mut current, &turns).await.is_err());
        assert_eq!(Journal::open(store, id).await.unwrap().state(), &before);
    }
    .now_or_never()
    .unwrap();
}
