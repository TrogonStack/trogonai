//! The portable journal kernel runs unchanged on the JetStream store, with
//! history past one broker record kept as blobs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

#[path = "support/nats.rs"]
mod nats;

use serde_json::Value;
use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::{JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::test_support::block_on;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::history::HistoryTurn;

/// Enough turns of this size outgrow one broker record.
const TURN_BYTES: usize = 22 * 1024;
const TURNS: usize = 60;

fn id() -> JournalId {
    JournalId::new("kernel-session").unwrap()
}

fn fixture_events() -> Vec<Vec<u8>> {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .unwrap();
    fixture["plain"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| serde_json::to_vec(event).unwrap())
        .collect()
}

/// The fixture's interrupted turn, answered with `bytes` of distinct text.
fn turn(base: &HistoryTurn, index: usize, bytes: usize) -> HistoryTurn {
    let mut value = serde_json::to_value(base).unwrap();
    let mut text = format!("turn {index}: ");
    while text.len() < bytes {
        text.push_str(&format!("{index}-{} ", text.len()));
    }
    value.as_object_mut().unwrap().values_mut().next().unwrap()["assistant"] = Value::String(text);
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_session_outgrowing_one_record_snapshots_by_reference_and_reopens_identically() {
    let nats = nats::Nats::start();
    block_on(session(&nats));
}

async fn session(nats: &nats::Nats) {
    let store = Arc::new(nats.store());
    let dyn_store: Arc<dyn JournalStore> = store.clone();

    let mut cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
    for event in fixture_events() {
        cursor = store.append(&id(), cursor, &event).await.unwrap();
    }
    let mut journal = Journal::open(dyn_store.clone(), id()).await.unwrap();
    let base = journal.state().open_turn().unwrap().checkpoint().interrupted_turn();
    for index in 0..TURNS {
        journal
            .append(JournalEvent::TurnCommitted(turn(&base, index, TURN_BYTES)))
            .await
            .unwrap();
    }
    journal.snapshot().await.unwrap();

    let load = store.load(&id(), LoadBounds::default()).await.unwrap();
    assert!(load.events.is_empty(), "the checkpoint replaced the tail");
    let snapshot: Value = serde_json::from_slice(&load.snapshot.unwrap()).unwrap();
    assert!(
        snapshot["history"][0].get("blob").is_some(),
        "{TURNS} turns of {TURN_BYTES} bytes do not fit one record"
    );
    let reopened = Journal::open(dyn_store.clone(), id()).await.unwrap();
    assert_eq!(reopened.state(), journal.state());

    store
        .claim(ClaimRequest {
            journal_id: id(),
            worker: WorkerId::new("successor").unwrap(),
            predecessor: None,
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::default(),
        })
        .await
        .unwrap();
    let fenced = journal
        .append(JournalEvent::TurnCommitted(turn(&base, TURNS, TURN_BYTES)))
        .await;
    assert_eq!(fenced.unwrap_err(), JournalError::Store(JournalStoreError::Fenced));
    let mut successor = Journal::open(dyn_store, id()).await.unwrap();
    successor
        .append(JournalEvent::TurnCommitted(turn(&base, TURNS, TURN_BYTES)))
        .await
        .unwrap();
    assert_eq!(successor.state().history().len(), journal.state().history().len() + 1);
}
