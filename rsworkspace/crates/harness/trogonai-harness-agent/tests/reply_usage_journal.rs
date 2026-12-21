//! Portable session reply receipts cross acknowledged host storage independently of turns.

#![allow(clippy::unwrap_used)]

use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent};
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_session::event_log::EventIdentifier;
use trogonai_harness_session::reply_usage::ReplyUsage;
use trogonai_harness_types::ProviderUsage;

#[test]
fn portable_reply_receipts_survive_snapshot_and_do_not_cross_into_a_child() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let root = JournalId::new("root").unwrap();
        let child = JournalId::new("child").unwrap();
        let reply = ReplyUsage {
            id: EventIdentifier::from_bytes([9; 16]),
            usage: ProviderUsage {
                input_tokens: Some(7),
                cache_read_tokens: Some(0),
                cache_write_tokens: None,
                ..Default::default()
            },
        };
        let mut journal = Journal::open(store.clone(), root.clone()).await.unwrap();
        journal.append(JournalEvent::ReplyUsage(reply.clone())).await.unwrap();
        journal.append(JournalEvent::ReplyUsage(reply.clone())).await.unwrap();
        journal.snapshot().await.unwrap();
        drop(journal);
        let restored = Journal::open(store.clone(), root.clone()).await.unwrap();
        assert_eq!(restored.state().reply_usage().total(), reply.usage);
        let other = Journal::open(store.clone(), child).await.unwrap();
        assert_eq!(other.state().reply_usage().total(), ProviderUsage::default());
        let snapshot = store
            .load(&root, LoadBounds::default())
            .await
            .unwrap()
            .snapshot
            .unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&snapshot).unwrap()["v"], 15);
    });
}

#[test]
fn a_lost_append_acknowledgement_is_an_error_and_reopen_deduplicates_the_receipt() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("uncertain").unwrap();
        let reply = ReplyUsage {
            id: EventIdentifier::from_bytes([11; 16]),
            usage: ProviderUsage {
                output_tokens: Some(0),
                ..Default::default()
            },
        };
        let mut journal = Journal::open(store.clone(), id.clone()).await.unwrap();
        store.fail_next_append_after_write();
        assert!(journal.append(JournalEvent::ReplyUsage(reply.clone())).await.is_err());
        assert!(matches!(
            journal.append(JournalEvent::ReplyUsage(reply.clone())).await,
            Err(JournalError::Poisoned)
        ));
        drop(journal);
        let mut restored = Journal::open(store, id).await.unwrap();
        restored.append(JournalEvent::ReplyUsage(reply.clone())).await.unwrap();
        assert_eq!(restored.state().reply_usage().receipts().len(), 1);
        assert_eq!(restored.state().reply_usage().total(), reply.usage);
    });
}
