//! Restart, failure, and replay acceptance for portable host storage.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use futures_executor::block_on;
use futures_util::FutureExt;
use serde_json::Value;
use trogonai_harness_agent::portable_journal::{ChangeEnding, InputDisposition, Journal, JournalError, JournalEvent};
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};
use trogonai_harness_types::memory::{ImageUnavailableCause, ToolResultMemory};
use trogonai_harness_types::result::{CommandOutputReplay, CommandOutputReplayDescriptor, CommandProcessOutcome};
use trogonai_harness_types::{
    ContentHash, ReadCoverage, ToolOutputFragment, ToolReadEvidence, ToolResultObservations, ToolStructuredContent,
    UnixMillis,
};

fn id() -> JournalId {
    JournalId::new("session").unwrap()
}

fn events() -> Vec<Vec<u8>> {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/portable_journal/libtrogonai-journal-v1.json")).unwrap();
    fixture["plain"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| serde_json::to_vec(event).unwrap())
        .collect()
}

async fn seeded() -> Arc<MemoryJournalStore> {
    let store = Arc::new(MemoryJournalStore::default());
    let mut cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
    for event in events() {
        cursor = store.append(&id(), cursor, &event).await.unwrap();
    }
    store
}

#[test]
fn versioned_interrupted_turn_retains_authority_call_identity_and_pending_inputs() {
    block_on(async {
        let store = seeded().await;
        let journal = Journal::open(store, id()).await.unwrap();
        let state = journal.state();
        assert_eq!(state.history().len(), 1);
        let open = state.open_turn().unwrap();
        assert_eq!(open.checkpoint().user.text, "use the tool");
        assert_eq!(open.checkpoint().authority.model.as_str(), "journal/model");
        assert_eq!(open.ambiguous_calls().next().unwrap().id.as_str(), "q-call");
        assert_eq!(state.pending_inputs().count(), 2);
        let resumed = open.resume_checkpoint();
        let step = resumed.execution.tool_steps.last().unwrap();
        assert_eq!(step.tool_calls[0].id.as_str(), "q-call");
        assert_eq!(step.tool_results.len(), 1);
        assert!(step.tool_results[0].output.contains("may have executed"));
        assert_eq!(open.resume_checkpoint(), resumed);
        assert_eq!(open.checkpoint().execution.tool_steps.len(), 0);
    });
}

#[test]
fn accepted_inputs_survive_snapshot_tail_withdrawal_and_turn_cancellation() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let inputs: Vec<_> = journal.state().pending_inputs().cloned().collect();
        journal
            .append(JournalEvent::InputWithdrawn(inputs[0].input.id.clone()))
            .await
            .unwrap();
        journal.snapshot().await.unwrap();
        let turn = journal.state().open_turn().unwrap().checkpoint().interrupted_turn();
        journal.append(JournalEvent::TurnCommitted(turn)).await.unwrap();
        let restored = Journal::open(store.clone(), id()).await.unwrap();
        assert!(restored.state().open_turn().is_none());
        assert_eq!(restored.state().inputs()[0].disposition, InputDisposition::Withdrawn);
        assert_eq!(restored.state().pending_inputs().count(), 1);
        assert_eq!(
            restored.state().pending_inputs().next().unwrap().input.text,
            "then summarize"
        );
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap().events.len(), 1);
    });
}

#[test]
fn append_failure_poisoning_preserves_unacknowledged_inputs_for_restart_only() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let input = journal.state().pending_inputs().next().unwrap().input.id.clone();
        store.fail_next_append_after_write();
        assert!(
            journal
                .append(JournalEvent::InputWithdrawn(input.clone()))
                .await
                .is_err()
        );
        assert_eq!(journal.state().pending_inputs().count(), 2);
        assert_eq!(
            journal.append(JournalEvent::InputWithdrawn(input)).await,
            Err(JournalError::Poisoned)
        );
        assert_eq!(journal.snapshot().await, Err(JournalError::Poisoned));
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().pending_inputs().count(), 1);
    });
}

#[test]
fn takeover_fences_predecessor_appends_and_snapshots() {
    block_on(async {
        let store = seeded().await;
        let mut predecessor = Journal::open(store.clone(), id()).await.unwrap();
        store.takeover(&id()).unwrap();
        let mut successor = Journal::open(store.clone(), id()).await.unwrap();
        successor.append(JournalEvent::TurnYielded).await.unwrap();
        assert!(predecessor.append(JournalEvent::TurnYielded).await.is_err());
        assert_eq!(predecessor.snapshot().await, Err(JournalError::Poisoned));
        assert!(
            Journal::open(store, id())
                .await
                .unwrap()
                .state()
                .open_turn()
                .unwrap()
                .is_yielded()
        );
    });
}

#[test]
fn opaque_appends_are_idempotent_but_different_bytes_conflict() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        let bytes = &events()[0];
        let receipt = store.append(&id(), cursor, bytes).await.unwrap();
        assert_eq!(store.append(&id(), cursor, bytes).await.unwrap(), receipt);
        assert!(store.append(&id(), cursor, b"different").await.is_err());
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap().events.len(), 1);
    });
}

#[test]
fn version_order_and_load_bounds_are_checked_before_replay() {
    block_on(async {
        let store = seeded().await;
        assert!(store.load(&id(), LoadBounds::new(1, 1).unwrap()).await.is_err());
        for field in ["v", "seq", "turn"] {
            let store = Arc::new(MemoryJournalStore::default());
            let mut event: Value = serde_json::from_slice(&events()[0]).unwrap();
            event[field] = 99.into();
            let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
            store
                .append(&id(), cursor, &serde_json::to_vec(&event).unwrap())
                .await
                .unwrap();
            assert!(Journal::open(store, id()).await.is_err(), "{field}");
        }
    });
}

#[test]
fn prior_release_checkpoint_restores_without_authority_or_effects() {
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/portable_journal/libtrogonai-0.0.11-checkpoint.json"
    ))
    .unwrap();
    let bytes = trogonai_harness_text::base64::decode(fixture["checkpoint"].as_str().unwrap()).unwrap();
    let decoded = trogonai_harness_agent::kernel_checkpoint::decode(&bytes).unwrap();
    assert_eq!(decoded.history.len(), 2);
    assert_eq!(decoded.history[0].user().unwrap().text, "remember plums");
    assert_eq!(decoded.usage.input_tokens, Some(2));
}

fn progress() -> trogonai_harness_agent::portable_journal::JournalProgress {
    let event: Value = serde_json::from_slice(&events()[0]).unwrap();
    trogonai_harness_agent::portable_journal::JournalProgress {
        checkpoint: trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&event["data"]).unwrap(),
        placed: Vec::new(),
        model: None,
        turn_id: Some(trogonai_harness_agent::portable_journal::JournalTurnId::new("host-turn").unwrap()),
    }
}

fn input(
    name: &str,
    kind: trogonai_harness_agent::portable_journal::InputKind,
) -> trogonai_harness_agent::portable_journal::JournalInput {
    trogonai_harness_agent::portable_journal::JournalInput {
        id: trogonai_harness_agent::portable_journal::JournalInputId::new(name).unwrap(),
        operation: None,
        kind,
        text: "retained input".to_owned(),
    }
}

#[test]
fn pending_inputs_are_acknowledged_only_after_successful_durable_append() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let input = input(
            "follow-up",
            trogonai_harness_agent::portable_journal::InputKind::FollowUp,
        );
        store.fail_next_append();
        assert!(
            journal
                .append(JournalEvent::InputAccepted(input.clone()))
                .await
                .is_err()
        );
        assert!(journal.state().inputs().is_empty());
        assert!(
            Journal::open(store.clone(), id())
                .await
                .unwrap()
                .state()
                .inputs()
                .is_empty()
        );
        assert_eq!(
            journal.append(JournalEvent::InputAccepted(input.clone())).await,
            Err(JournalError::Poisoned)
        );
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal
            .append(JournalEvent::InputAccepted(input.clone()))
            .await
            .unwrap();
        let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        assert_eq!(
            journal.append(JournalEvent::InputAccepted(input)).await,
            Err(JournalError::Invalid)
        );
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap().cursor, cursor);
        assert_eq!(
            Journal::open(store, id())
                .await
                .unwrap()
                .state()
                .pending_inputs()
                .count(),
            1
        );
    });
}

#[test]
fn placement_is_durable_before_withdrawal_becomes_invalid() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let mut progress = progress();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress.clone())))
            .await
            .unwrap();
        let input = input("steer", trogonai_harness_agent::portable_journal::InputKind::Steer);
        journal
            .append(JournalEvent::InputAccepted(input.clone()))
            .await
            .unwrap();
        progress.turn_id = None;
        progress.placed.push(input.id.clone());
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress)))
            .await
            .unwrap();
        assert_eq!(
            journal.append(JournalEvent::InputWithdrawn(input.id)).await,
            Err(JournalError::Invalid)
        );
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().inputs()[0].disposition, InputDisposition::Placed);
        assert_eq!(restored.state().pending_inputs().count(), 0);
        assert_eq!(
            restored.state().open_turn().unwrap().turn_id().unwrap().as_str(),
            "host-turn"
        );
    });
}

#[test]
fn yielded_snapshot_preserves_images_call_results_and_pending_inputs() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let mut progress = progress();
        progress
            .checkpoint
            .user
            .images
            .push(trogonai_harness_types::ImageAttachment {
                id: 7,
                path: "image.png".to_owned(),
                media_type: "image/png".to_owned(),
                snapshot_path: Some("images/snapshot.png".to_owned()),
                snapshot_sha256: Some("a".repeat(64)),
            });
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress.clone())))
            .await
            .unwrap();
        let call = trogonai_harness_types::ToolCall::local(
            trogonai_harness_types::ToolCallId::new("call").unwrap(),
            trogonai_harness_types::ToolName::new("lookup").unwrap(),
            "{}".to_owned(),
        );
        journal
            .append(JournalEvent::ToolIntent(vec![call.clone()]))
            .await
            .unwrap();
        let resumed = journal.state().open_turn().unwrap().resume_checkpoint();
        progress.checkpoint = resumed.clone();
        progress.turn_id = None;
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress)))
            .await
            .unwrap();
        journal
            .append(JournalEvent::InputAccepted(input(
                "queued",
                trogonai_harness_agent::portable_journal::InputKind::FollowUp,
            )))
            .await
            .unwrap();
        journal.append(JournalEvent::TurnYielded).await.unwrap();
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        let open = restored.state().open_turn().unwrap();
        assert!(open.is_yielded());
        assert!(open.ambiguous_calls().next().is_none());
        assert_eq!(open.resume_checkpoint(), resumed);
        assert_eq!(open.checkpoint().execution.tool_steps[0].tool_results.len(), 1);
        assert_eq!(open.checkpoint().user.images[0].id, 7);
        assert_eq!(restored.state().pending_inputs().count(), 1);
    });
}

#[test]
fn cancellation_accounts_for_unplaced_steers_without_losing_follow_ups() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert!(restored.state().open_turn().is_none());
        assert_eq!(restored.state().inputs()[0].disposition, InputDisposition::TurnEnded);
        assert_eq!(restored.state().inputs()[1].disposition, InputDisposition::Pending);
    });
}

struct StalledStore(Arc<MemoryJournalStore>);

#[async_trait::async_trait]
impl JournalStore for StalledStore {
    async fn load(
        &self,
        id: &JournalId,
        bounds: LoadBounds,
    ) -> Result<trogonai_harness_host::journal::JournalLoad, trogonai_harness_host::journal::JournalStoreError> {
        self.0.load(id, bounds).await
    }

    async fn append(
        &self,
        _: &JournalId,
        _: trogonai_harness_host::journal::JournalCursor,
        _: &[u8],
    ) -> Result<trogonai_harness_host::journal::JournalCursor, trogonai_harness_host::journal::JournalStoreError> {
        std::future::pending().await
    }

    async fn checkpoint(
        &self,
        _: &JournalId,
        _: trogonai_harness_host::journal::JournalCursor,
        _: &[u8],
    ) -> Result<(), trogonai_harness_host::journal::JournalStoreError> {
        std::future::pending().await
    }
}

#[test]
fn cancelled_append_and_snapshot_futures_poison_the_owner() {
    block_on(async {
        for snapshot in [false, true] {
            let store = Arc::new(StalledStore(seeded().await));
            let mut journal = Journal::open(store, id()).await.unwrap();
            if snapshot {
                assert!(journal.snapshot().now_or_never().is_none());
            } else {
                assert!(journal.append(JournalEvent::TurnYielded).now_or_never().is_none());
            }
            assert_eq!(
                journal.append(JournalEvent::TurnYielded).await,
                Err(JournalError::Poisoned)
            );
            assert_eq!(journal.snapshot().await, Err(JournalError::Poisoned));
            assert!(!journal.state().open_turn().unwrap().is_yielded());
        }
    });
}

#[test]
fn compaction_preserves_append_retry_identity_and_rejects_stale_checkpoint() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        let event = &events()[0];
        let receipt = store.append(&id(), cursor, event).await.unwrap();
        assert!(store.checkpoint(&id(), cursor, b"prefix").await.is_err());
        store.checkpoint(&id(), receipt, b"prefix").await.unwrap();
        assert_eq!(store.append(&id(), cursor, event).await.unwrap(), receipt);
        assert!(
            store
                .load(&id(), LoadBounds::default())
                .await
                .unwrap()
                .events
                .is_empty()
        );
        store.takeover(&id()).unwrap();
        assert!(store.append(&id(), cursor, event).await.is_err());
        assert!(store.checkpoint(&id(), receipt, b"prefix").await.is_err());
    });
}

#[test]
fn versioned_snapshot_matches_full_journal_and_accepts_only_contiguous_tail() {
    block_on(async {
        let store = seeded().await;
        let expected = Journal::open(store.clone(), id()).await.unwrap().state().clone();
        let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        store
            .checkpoint(
                &id(),
                cursor,
                include_bytes!("fixtures/portable_journal/trogonai-session-journal-v1.json"),
            )
            .await
            .unwrap();
        let mut restored = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restored.state(), &expected);
        restored.append(JournalEvent::TurnYielded).await.unwrap();
        assert!(
            Journal::open(store.clone(), id())
                .await
                .unwrap()
                .state()
                .open_turn()
                .unwrap()
                .is_yielded()
        );
        let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        store
            .append(
                &id(),
                cursor,
                br#"{"v":1,"seq":11,"turn":2,"type":"turn_progress_cleared"}"#,
            )
            .await
            .unwrap();
        assert!(matches!(Journal::open(store, id()).await, Err(JournalError::Order)));
    });
}

#[test]
fn snapshots_reject_bad_versions_positions_sizes_and_duplicate_input_ids() {
    block_on(async {
        let original: Value = serde_json::from_slice(include_bytes!(
            "fixtures/portable_journal/trogonai-session-journal-v1.json"
        ))
        .unwrap();
        let mut variants = Vec::new();
        for field in ["v", "seq", "turn"] {
            let mut invalid = original.clone();
            invalid[field] = 99.into();
            variants.push(serde_json::to_vec(&invalid).unwrap());
        }
        let mut invalid = original.clone();
        invalid["inputs"][1]["input"]["id"] = invalid["inputs"][0]["input"]["id"].clone();
        variants.push(serde_json::to_vec(&invalid).unwrap());
        let mut invalid = original.clone();
        invalid["open"]["checkpoint"]["turn_id"] = 1.into();
        variants.push(serde_json::to_vec(&invalid).unwrap());
        variants.push(vec![
            b' ';
            trogonai_harness_agent::portable_journal::MAX_EVENT_BYTES + 1
        ]);
        for bytes in variants {
            let store = seeded().await;
            let cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
            store.checkpoint(&id(), cursor, &bytes).await.unwrap();
            assert!(Journal::open(store, id()).await.is_err());
        }
    });
}

#[test]
fn intent_requires_durable_open_progress_and_retains_exact_call_arguments() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let call = trogonai_harness_types::ToolCall::local(
            trogonai_harness_types::ToolCallId::new("call").unwrap(),
            trogonai_harness_types::ToolName::new("write").unwrap(),
            "{ \"text\": \"a\" }".to_owned(),
        );
        assert_eq!(
            journal.append(JournalEvent::ToolIntent(vec![call.clone()])).await,
            Err(JournalError::Invalid)
        );
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        store.fail_next_append();
        assert!(
            journal
                .append(JournalEvent::ToolIntent(vec![call.clone()]))
                .await
                .is_err()
        );
        assert!(journal.state().open_turn().unwrap().ambiguous_calls().next().is_none());
        let mut restored = Journal::open(store.clone(), id()).await.unwrap();
        restored
            .append(JournalEvent::ToolIntent(vec![call.clone()]))
            .await
            .unwrap();
        assert_eq!(
            restored.append(JournalEvent::ToolIntent(vec![call.clone()])).await,
            Err(JournalError::Invalid)
        );
        assert_eq!(
            Journal::open(store, id())
                .await
                .unwrap()
                .state()
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .collect::<Vec<_>>(),
            [&call]
        );
    });
}

#[test]
fn history_replacement_keeps_queued_follow_ups_and_open_turn_authority_is_immutable() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal
            .append(JournalEvent::InputAccepted(input(
                "next",
                trogonai_harness_agent::portable_journal::InputKind::FollowUp,
            )))
            .await
            .unwrap();
        let history = vec![trogonai_harness_types::history::HistoryTurn::from(
            trogonai_harness_types::history::AssistantHistoryTurn::new(
                trogonai_harness_types::execution::UserTurn::new("before"),
                "after",
            ),
        )];
        journal
            .append(JournalEvent::HistoryReplaced(history.clone()))
            .await
            .unwrap();
        let mut progress = progress();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress.clone())))
            .await
            .unwrap();
        progress.checkpoint.authority.model = trogonai_harness_types::ModelId::new("another/model").unwrap();
        assert_eq!(
            journal.append(JournalEvent::TurnProgress(Box::new(progress))).await,
            Err(JournalError::Invalid)
        );
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().history(), history);
        assert_eq!(restored.state().pending_inputs().count(), 1);
        assert_eq!(
            restored
                .state()
                .open_turn()
                .unwrap()
                .checkpoint()
                .authority
                .model
                .as_str(),
            "journal/model"
        );
    });
}

#[test]
fn known_fence_disables_all_writes_without_changing_the_durable_prefix() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let before = store.load(&id(), LoadBounds::default()).await.unwrap();
        journal.fence();
        assert_eq!(
            journal.append(JournalEvent::TurnYielded).await,
            Err(JournalError::Poisoned)
        );
        assert_eq!(journal.snapshot().await, Err(JournalError::Poisoned));
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap(), before);
    });
}

#[test]
fn clearing_open_progress_preserves_the_version_one_wire_turn_position() {
    block_on(async {
        let store = seeded().await;
        let mut cursor = store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        cursor = store
            .append(
                &id(),
                cursor,
                br#"{"v":1,"seq":9,"turn":2,"type":"turn_progress_cleared"}"#,
            )
            .await
            .unwrap();
        let mut next: Value = serde_json::from_slice(&events()[3]).unwrap();
        next["seq"] = 10.into();
        store
            .append(&id(), cursor, &serde_json::to_vec(&next).unwrap())
            .await
            .unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().open_turn().unwrap().checkpoint().turn_id.get(), 2);
        assert_eq!(restored.state().inputs()[0].disposition, InputDisposition::TurnEnded);
    });
}

#[test]
fn an_explicit_rerun_keeps_its_ambiguity_through_a_snapshot_and_restart() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let call = journal
            .state()
            .open_turn()
            .unwrap()
            .ambiguous_calls()
            .next()
            .unwrap()
            .clone();
        journal.append(JournalEvent::ToolRerun(call.id.clone())).await.unwrap();
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        let open = restored.state().open_turn().unwrap();
        assert_eq!(open.ambiguous_calls().collect::<Vec<_>>(), [&call]);
        let resumed = open.resume_checkpoint();
        let answers = resumed
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|answer| answer.call == call.id)
            .collect::<Vec<_>>();
        assert_eq!(answers.len(), 1);
        assert!(answers[0].output.contains("may have executed"));
    });
}

struct IntakeRace {
    store: Arc<MemoryJournalStore>,
    race: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl JournalStore for IntakeRace {
    async fn load(
        &self,
        id: &JournalId,
        bounds: LoadBounds,
    ) -> Result<trogonai_harness_host::journal::JournalLoad, trogonai_harness_host::journal::JournalStoreError> {
        self.store.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: trogonai_harness_host::journal::JournalCursor,
        event: &[u8],
    ) -> Result<trogonai_harness_host::journal::JournalCursor, trogonai_harness_host::journal::JournalStoreError> {
        if self.race.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let mut intake = Journal::open(self.store.clone(), id.clone()).await.unwrap();
            intake
                .append(JournalEvent::InputAccepted(
                    trogonai_harness_agent::portable_journal::JournalInput {
                        id: trogonai_harness_agent::portable_journal::JournalInputId::new("raced-input").unwrap(),
                        operation: None,
                        kind: trogonai_harness_agent::portable_journal::InputKind::FollowUp,
                        text: "queued during progress append".to_owned(),
                    },
                ))
                .await
                .unwrap();
        }
        self.store.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: trogonai_harness_host::journal::JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), trogonai_harness_host::journal::JournalStoreError> {
        self.store.checkpoint(id, expected, snapshot).await
    }
}

#[test]
fn input_acceptance_between_reload_and_progress_append_is_rebased_without_losing_authority() {
    block_on(async {
        let store = seeded().await;
        let race = Arc::new(IntakeRace {
            store,
            race: std::sync::atomic::AtomicBool::new(true),
        });
        let mut journal = Journal::open(race, id()).await.unwrap();
        let checkpoint = journal.state().open_turn().unwrap().checkpoint().clone();
        let authority = checkpoint.authority.clone();
        journal
            .append_merging_inputs(JournalEvent::TurnProgress(Box::new(
                trogonai_harness_agent::portable_journal::JournalProgress {
                    checkpoint,
                    placed: Vec::new(),
                    model: None,
                    turn_id: None,
                },
            )))
            .await
            .unwrap();
        assert!(!journal.is_poisoned());
        assert_eq!(journal.state().open_turn().unwrap().checkpoint().authority, authority);
        assert_eq!(
            journal.state().inputs().last().unwrap().input.id.as_str(),
            "raced-input"
        );
        assert_eq!(
            journal.state().inputs().last().unwrap().disposition,
            InputDisposition::Pending
        );
    });
}

#[test]
fn input_rebase_refuses_unchanged_execution_barriers_from_another_writer() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let mut concurrent = Journal::open(store, id()).await.unwrap();
        let checkpoint = journal.state().open_turn().unwrap().checkpoint().clone();
        concurrent
            .append(JournalEvent::TurnProgress(Box::new(
                trogonai_harness_agent::portable_journal::JournalProgress {
                    checkpoint,
                    placed: Vec::new(),
                    model: None,
                    turn_id: None,
                },
            )))
            .await
            .unwrap();
        assert_eq!(journal.merge_inputs().await, Err(JournalError::Order));
        assert!(journal.is_poisoned());
    });
}

#[test]
fn input_rebase_never_replays_an_append_with_an_ambiguous_acknowledgement() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        store.fail_next_append_after_write();
        assert!(journal.append_merging_inputs(JournalEvent::TurnYielded).await.is_err());
        assert!(journal.is_poisoned());
        assert_eq!(
            journal
                .append_merging_inputs(JournalEvent::TurnYielded)
                .await
                .unwrap_err(),
            JournalError::Poisoned
        );
        let restored = Journal::open(store, id()).await.unwrap();
        assert!(restored.state().open_turn().unwrap().is_yielded());
    });
}

fn lookup(name: &str) -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new(name).unwrap(),
        trogonai_harness_types::ToolName::new("lookup").unwrap(),
        "{}".to_owned(),
    )
}

fn finished(call: &trogonai_harness_types::ToolCall, output: &str) -> JournalEvent {
    JournalEvent::ToolResult(trogonai_harness_agent::portable_journal::JournalToolResult::new(
        call.id.clone(),
        call.name.clone(),
        trogonai_harness_types::PersistedToolStatus::Success,
        output.to_owned(),
        Vec::new(),
    ))
}

async fn raw(store: &MemoryJournalStore) -> trogonai_harness_host::journal::JournalLoad {
    store.load(&id(), LoadBounds::default()).await.unwrap()
}

#[test]
fn a_crash_after_the_first_of_two_calls_resumes_with_its_recorded_result() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let (first, second) = (lookup("call-first"), lookup("call-second"));
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![first.clone(), second.clone()]))
            .await
            .unwrap();
        journal.append(finished(&first, "stale")).await.unwrap();
        let mut barrier = progress();
        barrier.turn_id = None;
        journal
            .append(JournalEvent::TurnProgress(Box::new(barrier)))
            .await
            .unwrap();
        journal.append(finished(&first, "contents")).await.unwrap();
        let written: Value = serde_json::from_slice(raw(&store).await.events.last().unwrap()).unwrap();
        assert_eq!(written["v"], 14);
        assert_eq!(written["type"], "tool_result");
        drop(journal);

        let restored = Journal::open(store.clone(), id()).await.unwrap();
        let open = restored.state().open_turn().unwrap();
        assert_eq!(open.ambiguous_calls().collect::<Vec<_>>(), [&second]);
        let resumed = open.resume_checkpoint();
        let answers = resumed
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .collect::<Vec<_>>();
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].call, first.id);
        assert_eq!(answers[0].status, trogonai_harness_types::PersistedToolStatus::Success);
        assert_eq!(answers[0].output, "contents");
        assert_eq!(answers[1].call, second.id);
        assert!(answers[1].output.contains("may have executed"));

        let mut restored = restored;
        restored.snapshot().await.unwrap();
        let snapshot: Value = serde_json::from_slice(&raw(&store).await.snapshot.unwrap()).unwrap();
        assert_eq!(snapshot["v"], 14);
        let mut restored = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restored.state().open_turn().unwrap().resume_checkpoint(), resumed);

        let mut answered = progress();
        answered.turn_id = None;
        answered.checkpoint = resumed;
        restored
            .append(JournalEvent::TurnProgress(Box::new(answered)))
            .await
            .unwrap();
        restored.snapshot().await.unwrap();
        let snapshot: Value = serde_json::from_slice(&raw(&store).await.snapshot.unwrap()).unwrap();
        assert_eq!(snapshot["v"], 13);
        let reopened = Journal::open(store, id()).await.unwrap();
        assert!(reopened.state().open_turn().unwrap().ambiguous_calls().next().is_none());
    });
}

#[test]
fn a_recorded_result_binds_only_its_announced_call_and_cannot_be_rerun() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let call = lookup("call-done");
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![call.clone()]))
            .await
            .unwrap();
        let mut renamed = call.clone();
        renamed.name = trogonai_harness_types::ToolName::new("write").unwrap();
        assert_eq!(
            journal.append(finished(&renamed, "contents")).await,
            Err(JournalError::Invalid)
        );
        journal
            .append(finished(&lookup("call-unannounced"), "ignored"))
            .await
            .unwrap();
        assert_eq!(journal.state().open_turn().unwrap().ambiguous_calls().count(), 1);
        journal.append(finished(&call, "contents")).await.unwrap();
        assert_eq!(
            journal.append(JournalEvent::ToolRerun(call.id.clone())).await,
            Err(JournalError::Invalid)
        );
        journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
        assert_eq!(
            journal.append(finished(&call, "contents")).await,
            Err(JournalError::Invalid)
        );
    });
}

#[test]
fn result_events_keep_their_version_and_future_versions_are_unsupported() {
    block_on(async {
        let result = br#"{"id":"q-call","name":"lookup","status":"success","output":"contents"}"#;
        let result: Value = serde_json::from_slice(result).unwrap();
        let next = events().len() as u64 + 1;
        let cases = [
            (1, "tool_result", Some(result.clone()), JournalError::Invalid),
            (2, "turn_progress_cleared", None, JournalError::Invalid),
            (3, "tool_result", Some(result.clone()), JournalError::Invalid),
            (4, "tool_result", Some(result.clone()), JournalError::Invalid),
            (5, "tool_result", Some(result.clone()), JournalError::Invalid),
            // Version 6 is the code-mode replay events' own, so a result
            // claiming it is malformed rather than from the future.
            (6, "tool_result", Some(result.clone()), JournalError::Invalid),
            // Past every encoding of the newest version (plain, legacy and
            // current writer), which is what a newer writer would produce.
            (19, "tool_result", Some(result), JournalError::UnsupportedVersion),
        ];
        for (version, kind, data, expected) in cases {
            let store = seeded().await;
            let mut event = serde_json::json!({"v": version, "seq": next, "turn": 2, "type": kind});
            if let Some(data) = data {
                event["data"] = data;
            }
            let cursor = raw(&store).await.cursor;
            store
                .append(&id(), cursor, &serde_json::to_vec(&event).unwrap())
                .await
                .unwrap();
            assert_eq!(Journal::open(store, id()).await.err(), Some(expected), "{event}");
        }
    });
}

fn screenshot(data: &str) -> trogonai_harness_types::ToolImage {
    trogonai_harness_types::ToolImage {
        data: data.to_owned(),
        mime_type: "image/png".to_owned(),
    }
}

async fn open_with_intent(call: &trogonai_harness_types::ToolCall) -> (Arc<MemoryJournalStore>, Journal) {
    let store = Arc::new(MemoryJournalStore::default());
    let mut journal = Journal::open(store.clone(), id()).await.unwrap();
    journal
        .append(JournalEvent::TurnProgress(Box::new(progress())))
        .await
        .unwrap();
    journal
        .append(JournalEvent::ToolIntent(vec![call.clone()]))
        .await
        .unwrap();
    (store, journal)
}

fn answer_of(journal: &Journal) -> trogonai_harness_types::PersistedToolResult {
    journal
        .state()
        .open_turn()
        .unwrap()
        .resume_checkpoint()
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| step.tool_results.clone())
        .next()
        .unwrap()
}

#[test]
fn a_recorded_result_keeps_its_images_through_restart_and_snapshot() {
    block_on(async {
        let call = lookup("call-shot");
        let (store, mut journal) = open_with_intent(&call).await;
        let image = screenshot("c2hvdA==");
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "captured".to_owned(),
                    vec![image.clone()],
                ),
            ))
            .await
            .unwrap();
        drop(journal);

        let mut restored = Journal::open(store.clone(), id()).await.unwrap();
        let answer = answer_of(&restored);
        assert_eq!(answer.output, "captured");
        assert_eq!(answer.memory.images(), std::slice::from_ref(&image));

        restored.snapshot().await.unwrap();
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(answer_of(&reopened).memory.images(), [image]);
    });
}

#[test]
fn a_result_event_written_without_images_still_loads() {
    block_on(async {
        let call = lookup("call-old");
        let (store, journal) = open_with_intent(&call).await;
        drop(journal);
        let last: Value = serde_json::from_slice(raw(&store).await.events.last().unwrap()).unwrap();
        let old = serde_json::json!({
            "v": 2,
            "seq": last["seq"].as_u64().unwrap() + 1,
            "turn": last["turn"],
            "type": "tool_result",
            "data": {"id": "call-old", "name": "lookup", "status": "success", "output": "contents"},
        });
        let cursor = raw(&store).await.cursor;
        store
            .append(&id(), cursor, &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();

        let restored = Journal::open(store, id()).await.unwrap();
        let answer = answer_of(&restored);
        assert_eq!(answer.output, "contents");
        assert!(answer.memory.images().is_empty());
    });
}

fn is_stored_by_hash(events: &[Vec<u8>], image: &trogonai_harness_types::ToolImage) -> bool {
    let digest = trogonai_harness_types::hash::ContentHash::of(image.data.as_bytes()).to_string();
    events.iter().all(|event| {
        let text = String::from_utf8_lossy(event);
        !text.contains(&image.data)
    }) && events
        .iter()
        .any(|event| String::from_utf8_lossy(event).contains(&digest))
}

#[test]
fn images_larger_than_one_event_are_stored_by_content_hash_and_restored_after_restart() {
    block_on(async {
        let call = lookup("call-big-stored");
        let (store, mut journal) = open_with_intent(&call).await;
        let small = screenshot("c21hbGw=");
        let huge = screenshot(&"A".repeat(3 * 1024 * 1024));
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "captured".to_owned(),
                    vec![small.clone(), huge.clone()],
                ),
            ))
            .await
            .unwrap();
        drop(journal);

        let events = raw(&store).await.events;
        assert!(is_stored_by_hash(&events, &huge));

        let restored = Journal::open(store.clone(), id()).await.unwrap();
        let answer = answer_of(&restored);
        assert_eq!(answer.output, "captured");
        assert_eq!(answer.memory.images(), [small.clone(), huge.clone()]);

        let mut restored = restored;
        restored.snapshot().await.unwrap();
        let snapshot = raw(&store).await.snapshot.unwrap();
        assert!(!String::from_utf8_lossy(&snapshot).contains(&huge.data));
        let reopened = Journal::open(store, id()).await.unwrap();
        assert_eq!(answer_of(&reopened).memory.images(), [small, huge]);
    });
}

#[test]
fn a_result_whose_stored_image_is_gone_is_answered_with_the_missing_image_notice() {
    block_on(async {
        let call = lookup("call-gone");
        let (store, mut journal) = open_with_intent(&call).await;
        let huge = screenshot(&"B".repeat(3 * 1024 * 1024));
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "captured".to_owned(),
                    vec![huge],
                ),
            ))
            .await
            .unwrap();
        drop(journal);
        store.discard_blobs();

        let restored = Journal::open(store, id()).await.unwrap();
        let answer = answer_of(&restored);
        assert_eq!(answer.output, "captured");
        assert!(answer.memory.images().is_empty());
        assert!(answer.memory.images_unavailable());
        assert_eq!(
            answer.memory.image_unavailable_cause(),
            Some(trogonai_harness_types::memory::ImageUnavailableCause::Missing)
        );
    });
}

#[test]
fn a_stored_image_that_no_longer_matches_its_digest_is_reported_corrupt() {
    block_on(async {
        let call = lookup("call-corrupt");
        let (store, mut journal) = open_with_intent(&call).await;
        let huge = screenshot(&"C".repeat(3 * 1024 * 1024));
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "captured".to_owned(),
                    vec![huge.clone()],
                ),
            ))
            .await
            .unwrap();
        drop(journal);
        let digest = trogonai_harness_types::hash::ContentHash::of(huge.data.as_bytes());
        store.put_blob(&id(), &digest, b"tampered").await.unwrap();

        let restored = Journal::open(store, id()).await.unwrap();
        let answer = answer_of(&restored);
        assert!(answer.memory.images().is_empty());
        assert_eq!(
            answer.memory.image_unavailable_cause(),
            Some(trogonai_harness_types::memory::ImageUnavailableCause::Corrupt)
        );
    });
}

#[test]
fn a_result_event_that_inlined_its_images_still_loads_them() {
    block_on(async {
        let call = lookup("call-inline");
        let (store, journal) = open_with_intent(&call).await;
        drop(journal);
        let last: Value = serde_json::from_slice(raw(&store).await.events.last().unwrap()).unwrap();
        let old = serde_json::json!({
            "v": 2,
            "seq": last["seq"].as_u64().unwrap() + 1,
            "turn": last["turn"],
            "type": "tool_result",
            "data": {"id": "call-inline", "name": "lookup", "status": "success", "output": "contents",
                     "images": [{"data": "c2hvdA==", "mime_type": "image/png"}]},
        });
        let cursor = raw(&store).await.cursor;
        store
            .append(&id(), cursor, &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();

        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(answer_of(&restored).memory.images(), [screenshot("c2hvdA==")]);
    });
}

struct WithoutBlobs(MemoryJournalStore);

#[async_trait::async_trait]
impl JournalStore for WithoutBlobs {
    async fn load(
        &self,
        id: &JournalId,
        bounds: LoadBounds,
    ) -> Result<trogonai_harness_host::journal::JournalLoad, trogonai_harness_host::journal::JournalStoreError> {
        self.0.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: trogonai_harness_host::journal::JournalCursor,
        event: &[u8],
    ) -> Result<trogonai_harness_host::journal::JournalCursor, trogonai_harness_host::journal::JournalStoreError> {
        self.0.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: trogonai_harness_host::journal::JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), trogonai_harness_host::journal::JournalStoreError> {
        self.0.checkpoint(id, expected, snapshot).await
    }
}

#[test]
fn images_too_large_for_one_event_are_left_out_with_a_note_when_the_store_keeps_no_blobs() {
    block_on(async {
        let call = lookup("call-big");
        let store = Arc::new(WithoutBlobs(MemoryJournalStore::default()));
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![call.clone()]))
            .await
            .unwrap();
        let small = screenshot("c21hbGw=");
        let huge = screenshot(&"A".repeat(3 * 1024 * 1024));
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "captured".to_owned(),
                    vec![small.clone(), huge],
                ),
            ))
            .await
            .unwrap();
        drop(journal);

        let restored = Journal::open(store, id()).await.unwrap();
        let answer = answer_of(&restored);
        assert_eq!(answer.memory.images(), [small]);
        assert!(answer.output.starts_with("captured"));
        assert!(answer.output.contains("too large to keep"), "{}", answer.output);
    });
}

#[test]
fn witnessed_history_replacement_preserves_archive_queues_and_snapshot_recovery() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        for text in ["old", "recent"] {
            journal
                .append(JournalEvent::TurnCommitted(HistoryTurn::from(
                    AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new(text), "answer"),
                )))
                .await
                .unwrap();
        }
        journal
            .append(JournalEvent::InputAccepted(input(
                "queued",
                trogonai_harness_agent::portable_journal::InputKind::FollowUp,
            )))
            .await
            .unwrap();
        let canonical = journal.state().history().to_vec();
        let replacement = journal
            .state()
            .prepare_history_replacement(
                CompactedSummaryHistoryTurn::new("summary", 1, 1),
                None,
                Some(ContextHistoryCut {
                    turns: 1,
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        journal
            .append(JournalEvent::ContextCompacted(Box::new(replacement)))
            .await
            .unwrap();
        assert_eq!(journal.state().context_history_start(), 2);
        assert!(journal.state().authenticates_history(&canonical, 0));
        assert!(!journal.state().authenticates_history(&canonical, 1));
        let unrelated = vec![HistoryTurn::from(AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new("unrelated"),
            "answer",
        ))];
        assert!(!journal.state().authenticates_history(&unrelated, 0));
        assert!(journal.state().history().starts_with(&canonical));
        assert_eq!(journal.state().history()[3], canonical[1]);
        assert_eq!(journal.state().pending_inputs().count(), 1);
        let expected = journal.state().clone();
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state(), &expected);
        assert!(restored.state().authenticates_history(&canonical, 0));
        assert!(restored.state().authenticates_history(restored.state().history(), 2));
    });
}

#[test]
fn history_replacement_requires_the_exact_source_and_current_writer_epoch() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal
            .append(JournalEvent::TurnCommitted(HistoryTurn::from(
                AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("old"), "answer"),
            )))
            .await
            .unwrap();
        let replacement = journal
            .state()
            .prepare_history_replacement(CompactedSummaryHistoryTurn::new("summary", 1, 1), None, None, None)
            .unwrap();
        journal
            .append(JournalEvent::TurnCommitted(HistoryTurn::from(
                AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("new"), "answer"),
            )))
            .await
            .unwrap();
        assert_eq!(
            journal
                .append(JournalEvent::ContextCompacted(Box::new(replacement)))
                .await,
            Err(JournalError::Invalid)
        );
        let replacement = journal
            .state()
            .prepare_history_replacement(CompactedSummaryHistoryTurn::new("summary", 2, 1), None, None, None)
            .unwrap();
        store.takeover(&id()).unwrap();
        assert!(
            journal
                .append(JournalEvent::ContextCompacted(Box::new(replacement)))
                .await
                .is_err()
        );
        let current = Journal::open(store, id()).await.unwrap();
        assert_eq!(current.state().history().len(), 2);
        assert_eq!(current.state().context_history_start(), 0);
    });
}

#[test]
fn a_context_replacement_keeps_uncertain_effects_and_captured_open_turn_authority() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let open = journal.state().open_turn().unwrap().clone();
        let inputs = journal.state().inputs().to_vec();
        let replacement = journal
            .state()
            .prepare_history_replacement(
                trogonai_harness_types::history::CompactedSummaryHistoryTurn::new("previous work", 1, 1),
                None,
                None,
                None,
            )
            .unwrap();
        journal
            .append(JournalEvent::ContextCompacted(Box::new(replacement)))
            .await
            .unwrap();
        assert_eq!(journal.state().open_turn(), Some(&open));
        assert_eq!(journal.state().inputs(), inputs);
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().open_turn(), Some(&open));
        assert_eq!(restored.state().open_turn().unwrap().ambiguous_calls().count(), 1);
    });
}

#[test]
fn an_active_compaction_prefix_uses_canonical_call_identity_and_survives_snapshot() {
    block_on(async {
        let store = seeded().await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let open = journal.state().open_turn().unwrap().clone();
        let call = open
            .ambiguous_calls()
            .next()
            .unwrap()
            .clone()
            .announced_as(trogonai_harness_types::ToolCallId::new("presentation-only").unwrap());
        let mut prefix = AssistantHistoryTurn::new(open.checkpoint().user.clone(), "");
        prefix
            .execution
            .tool_steps
            .push(trogonai_harness_types::ToolExecutionStep::new(vec![call], Vec::new()));
        let replacement = journal
            .state()
            .prepare_history_replacement(
                CompactedSummaryHistoryTurn::new("previous work", 1, 1),
                Some(prefix),
                None,
                None,
            )
            .unwrap();
        journal
            .append(JournalEvent::ContextCompacted(Box::new(replacement)))
            .await
            .unwrap();
        let HistoryTurn::Assistant(prefix) = &journal.state().history()[1] else {
            panic!("archived active prefix");
        };
        assert!(
            prefix.execution.tool_steps[0].tool_calls[0].provisional_id.is_none(),
            "presentation identities must not become durable compaction history"
        );
        assert_eq!(journal.state().open_turn(), Some(&open));
        journal.snapshot().await.unwrap();
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().open_turn(), Some(&open));
    });
}

async fn recorded_image_for_reencoding(
    include_checkpoint_image: bool,
) -> (
    Arc<MemoryJournalStore>,
    Journal,
    trogonai_harness_session::RecoveryCheckpoint,
    trogonai_harness_types::ToolImage,
) {
    let call = lookup("call-reencoded-image");
    let (store, mut journal) = open_with_intent(&call).await;
    let image =
        screenshot("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==");
    journal
        .append(JournalEvent::ToolResult(
            trogonai_harness_agent::portable_journal::JournalToolResult::new(
                call.id.clone(),
                call.name.clone(),
                trogonai_harness_types::PersistedToolStatus::Success,
                "captured before reencoding".to_owned(),
                vec![image.clone()],
            ),
        ))
        .await
        .unwrap();
    drop(journal);
    let journal = Journal::open(store.clone(), id()).await.unwrap();
    assert_eq!(answer_of(&journal).memory.images(), std::slice::from_ref(&image));
    assert!(is_stored_by_hash(&raw(&store).await.events, &image));
    let mut checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
    if !include_checkpoint_image {
        checkpoint.execution.tool_steps[0].tool_results[0].memory = checkpoint.execution.tool_steps[0].tool_results[0]
            .memory
            .clone()
            .carrying(Vec::new());
    }
    (store, journal, checkpoint, image)
}

#[test]
fn a_recorded_image_can_enter_progress_without_inline_journal_duplication() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            let mut next = progress();
            next.checkpoint = checkpoint;
            next.turn_id = None;
            println!(
                "portable-image-reencoding progress before-append include_checkpoint_image={include_checkpoint_image}"
            );
            journal
                .append(JournalEvent::TurnProgress(Box::new(next)))
                .await
                .expect("recorded image progress must remain appendable");
            assert!(journal.state().open_turn().unwrap().ambiguous_calls().next().is_none());
            assert_eq!(answer_of(&journal).output, "captured before reencoding");
            assert!(is_stored_by_hash(&raw(&store).await.events, &image));
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert!(restored.state().open_turn().unwrap().ambiguous_calls().next().is_none());
            assert_eq!(answer_of(&restored).output, "captured before reencoding");
            println!(
                "portable-image-reencoding progress iteration-complete include_checkpoint_image={include_checkpoint_image}"
            );
        }
    });
}

#[test]
fn a_recorded_image_can_commit_without_inline_journal_duplication() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            let mut turn =
                trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "screenshot turn complete");
            turn.execution = checkpoint.execution;
            println!(
                "portable-image-reencoding commit before-append include_checkpoint_image={include_checkpoint_image}"
            );
            journal
                .append(JournalEvent::TurnCommitted(turn.into()))
                .await
                .expect("recorded image commit must close its turn");
            assert!(journal.state().open_turn().is_none());
            assert_eq!(journal.state().history().len(), 1);
            assert!(is_stored_by_hash(&raw(&store).await.events, &image));
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert!(restored.state().open_turn().is_none());
            assert_eq!(restored.state().history().len(), 1);
            let answer = &restored.state().history()[0].execution().unwrap().tool_steps[0].tool_results[0];
            assert_eq!(answer.output, "captured before reencoding");
            assert_eq!(answer.status, trogonai_harness_types::PersistedToolStatus::Success);
            println!(
                "portable-image-reencoding commit iteration-complete include_checkpoint_image={include_checkpoint_image}"
            );
        }
    });
}

#[test]
fn a_recorded_image_can_replace_assistant_history_without_inline_journal_duplication() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            eprintln!(
                "portable-image-normalization: scenario=assistant-history-replaced image={include_checkpoint_image} phase=blob-reopen-positive"
            );
            let mut turn =
                trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "screenshot history restored");
            turn.execution = checkpoint.execution;
            journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
            journal
                .append(JournalEvent::HistoryReplaced(vec![turn.into()]))
                .await
                .expect("recorded assistant image history must remain replaceable");
            eprintln!(
                "portable-image-normalization: scenario=assistant-history-replaced image={include_checkpoint_image} phase=append-positive"
            );
            assert!(journal.state().open_turn().is_none());
            assert_eq!(journal.state().history().len(), 1);
            assert!(
                is_stored_by_hash(&raw(&store).await.events, &image),
                "assistant replacement must keep the image in its blob-backed result"
            );
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(
                !String::from_utf8_lossy(&snapshot).contains(&image.data),
                "assistant replacement snapshot must not repeat inline image bytes"
            );
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert!(restored.state().open_turn().is_none());
            let answer = &restored.state().history()[0].execution().unwrap().tool_steps[0].tool_results[0];
            assert_eq!(answer.output, "captured before reencoding");
            assert_eq!(answer.status, trogonai_harness_types::PersistedToolStatus::Success);
            eprintln!(
                "portable-image-normalization: scenario=assistant-history-replaced image={include_checkpoint_image} phase=snapshot-reopen-positive"
            );
        }
    });
}

#[test]
fn a_recorded_image_can_commit_an_interrupted_turn_without_inline_journal_duplication() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            eprintln!(
                "portable-image-normalization: scenario=interrupted-commit image={include_checkpoint_image} phase=blob-reopen-positive"
            );
            let turn = checkpoint.interrupted_turn();
            journal
                .append(JournalEvent::TurnCommitted(turn))
                .await
                .expect("recorded interrupted image commit must close its turn");
            eprintln!(
                "portable-image-normalization: scenario=interrupted-commit image={include_checkpoint_image} phase=append-positive"
            );
            assert!(journal.state().open_turn().is_none());
            assert_eq!(journal.state().history().len(), 1);
            assert!(
                is_stored_by_hash(&raw(&store).await.events, &image),
                "interrupted commit must keep the image in its blob-backed result"
            );
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(
                !String::from_utf8_lossy(&snapshot).contains(&image.data),
                "interrupted commit snapshot must not repeat inline image bytes"
            );
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert!(restored.state().open_turn().is_none());
            assert!(matches!(
                restored.state().history()[0],
                trogonai_harness_types::HistoryTurn::Interrupted(_)
            ));
            let answer = &restored.state().history()[0].execution().unwrap().tool_steps[0].tool_results[0];
            assert_eq!(answer.output, "captured before reencoding");
            assert_eq!(answer.status, trogonai_harness_types::PersistedToolStatus::Success);
            eprintln!(
                "portable-image-normalization: scenario=interrupted-commit image={include_checkpoint_image} phase=snapshot-reopen-positive"
            );
        }
    });
}

#[test]
fn a_recorded_image_can_replace_interrupted_history_without_inline_journal_duplication() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            eprintln!(
                "portable-image-normalization: scenario=interrupted-history-replaced image={include_checkpoint_image} phase=blob-reopen-positive"
            );
            let turn = checkpoint.interrupted_turn();
            journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
            journal
                .append(JournalEvent::HistoryReplaced(vec![turn]))
                .await
                .expect("recorded interrupted image history must remain replaceable");
            eprintln!(
                "portable-image-normalization: scenario=interrupted-history-replaced image={include_checkpoint_image} phase=append-positive"
            );
            assert!(journal.state().open_turn().is_none());
            assert_eq!(journal.state().history().len(), 1);
            assert!(
                is_stored_by_hash(&raw(&store).await.events, &image),
                "interrupted replacement must keep the image in its blob-backed result"
            );
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(
                !String::from_utf8_lossy(&snapshot).contains(&image.data),
                "interrupted replacement snapshot must not repeat inline image bytes"
            );
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert!(restored.state().open_turn().is_none());
            assert!(matches!(
                restored.state().history()[0],
                trogonai_harness_types::HistoryTurn::Interrupted(_)
            ));
            let answer = &restored.state().history()[0].execution().unwrap().tool_steps[0].tool_results[0];
            assert_eq!(answer.output, "captured before reencoding");
            assert_eq!(answer.status, trogonai_harness_types::PersistedToolStatus::Success);
            eprintln!(
                "portable-image-normalization: scenario=interrupted-history-replaced image={include_checkpoint_image} phase=snapshot-reopen-positive"
            );
        }
    });
}

#[test]
fn an_active_compaction_prefix_keeps_recorded_images_blob_owned() {
    block_on(async {
        for include_checkpoint_image in [false, true] {
            let (store, mut journal, checkpoint, image) = recorded_image_for_reencoding(include_checkpoint_image).await;
            let open = journal.state().open_turn().unwrap().clone();
            let mut prefix = AssistantHistoryTurn::new(checkpoint.user, "");
            prefix.execution = checkpoint.execution;
            let exact_input_prefix = HistoryTurn::from(prefix.clone());
            prefix.execution.tool_steps[0].tool_calls[0] = prefix.execution.tool_steps[0].tool_calls[0]
                .clone()
                .announced_as(trogonai_harness_types::ToolCallId::new("prefix-presentation-only").unwrap());
            let replacement = journal
                .state()
                .prepare_history_replacement(
                    CompactedSummaryHistoryTurn::new("retained image work", 1, 1),
                    Some(prefix),
                    None,
                    None,
                )
                .expect("the actual recorded-result prefix must be a legal compaction input");
            println!("portable-image-active-prefix prepared image={include_checkpoint_image}");
            journal
                .append(JournalEvent::ContextCompacted(Box::new(replacement)))
                .await
                .expect("a recorded image prefix must remain compactable");
            println!("portable-image-active-prefix appended image={include_checkpoint_image}");
            assert_eq!(journal.state().open_turn(), Some(&open));
            assert_eq!(journal.state().history().len(), 2);
            assert_eq!(journal.state().context_history_start(), 1);
            let HistoryTurn::Assistant(archived) = &journal.state().history()[0] else {
                panic!("compaction must archive its actual active prefix");
            };
            assert!(archived.execution.tool_steps[0].tool_calls[0].provisional_id.is_none());
            assert_eq!(
                archived.execution.tool_steps[0].tool_results[0].output,
                "captured before reencoding"
            );
            assert!(
                is_stored_by_hash(&raw(&store).await.events, &image),
                "active compaction prefix must not duplicate blob-owned image bytes in its event"
            );
            assert_eq!(
                journal
                    .state()
                    .authenticates_history(std::slice::from_ref(&exact_input_prefix), 0),
                !include_checkpoint_image,
                "wire normalization cannot authenticate an image-bearing prefix by ignoring image differences"
            );
            journal.snapshot().await.unwrap();
            let snapshot = raw(&store).await.snapshot.unwrap();
            assert!(
                !String::from_utf8_lossy(&snapshot).contains(&image.data),
                "active compaction prefix must not duplicate blob-owned image bytes in its snapshot"
            );
            let restored = Journal::open(store, id()).await.unwrap();
            assert_eq!(restored.state(), journal.state());
            assert_eq!(restored.state().open_turn(), Some(&open));
            assert_eq!(answer_of(&restored).memory.images(), [image]);
            assert_eq!(
                restored
                    .state()
                    .authenticates_history(std::slice::from_ref(&exact_input_prefix), 0),
                !include_checkpoint_image,
                "reopen must retain the exact same image authentication boundary"
            );
            println!("portable-image-active-prefix iteration-complete image={include_checkpoint_image}");
        }
    });
}

fn assert_distinct_journal_images(
    execution: &trogonai_harness_types::ExecutionMemory,
    images: &[trogonai_harness_types::ToolImage; 2],
) {
    let results = execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    for (index, call) in ["original-image-call", "later-image-call"].iter().enumerate() {
        let result = results.iter().find(|result| result.call.as_str() == *call).unwrap();
        assert_eq!(
            result.memory.images(),
            std::slice::from_ref(&images[index]),
            "{call} must retain its own original image data and MIME type"
        );
        assert_eq!(result.output, format!("image result {index}"));
        assert_eq!(result.status, trogonai_harness_types::PersistedToolStatus::Success);
        assert!(!result.memory.images_unavailable());
        assert_eq!(result.memory.image_unavailable_cause(), None);
    }
}

async fn assert_distinct_journal_blobs(store: &MemoryJournalStore, images: &[trogonai_harness_types::ToolImage; 2]) {
    for image in images {
        let digest = trogonai_harness_types::ContentHash::of(image.data.as_bytes());
        assert_eq!(
            store.get_blob(&id(), &digest).await.unwrap(),
            Some(image.data.as_bytes().to_vec())
        );
    }
}

async fn recorded_distinct_journal_images() -> (Arc<MemoryJournalStore>, Journal, [trogonai_harness_types::ToolImage; 2])
{
    let images = [
        screenshot("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg=="),
        screenshot("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="),
    ];
    assert_ne!(images[0].data, images[1].data);
    let calls = [lookup("original-image-call"), lookup("later-image-call")];
    let (store, mut journal) = open_with_intent(&calls[0]).await;
    journal
        .append(JournalEvent::ToolIntent(vec![calls[1].clone()]))
        .await
        .unwrap();
    for (index, (call, image)) in calls.iter().zip(&images).enumerate() {
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    format!("image result {index}"),
                    vec![image.clone()],
                ),
            ))
            .await
            .unwrap();
    }
    assert_distinct_journal_blobs(store.as_ref(), &images).await;
    let recorded = raw(&store).await;
    for image in &images {
        assert!(is_stored_by_hash(&recorded.events, image));
    }
    drop(journal);
    let journal = Journal::open(store.clone(), id()).await.unwrap();
    let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
    assert_distinct_journal_images(&checkpoint.execution, &images);
    (store, journal, images)
}

#[test]
fn original_recorded_images_survive_progress_and_snapshot_reopen() {
    block_on(async {
        let (store, mut journal, images) = recorded_distinct_journal_images().await;
        let mut next = progress();
        next.checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
        next.turn_id = None;
        journal
            .append(JournalEvent::TurnProgress(Box::new(next)))
            .await
            .unwrap();
        let open = journal.state().open_turn().unwrap();
        assert!(open.ambiguous_calls().next().is_none());
        assert_distinct_journal_images(&open.resume_checkpoint().execution, &images);
        journal.snapshot().await.unwrap();
        let recorded = raw(&store).await;
        let snapshot = recorded.snapshot.unwrap();
        for image in &images {
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
        }
        assert_distinct_journal_blobs(store.as_ref(), &images).await;
        drop(journal);
        let restored = Journal::open(store, id()).await.unwrap();
        let open = restored.state().open_turn().unwrap();
        assert!(open.ambiguous_calls().next().is_none());
        assert_distinct_journal_images(&open.resume_checkpoint().execution, &images);
    });
}

#[test]
fn original_recorded_images_survive_direct_commit_and_snapshot_reopen() {
    block_on(async {
        let (store, mut journal, images) = recorded_distinct_journal_images().await;
        let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
        let mut turn =
            trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "both original images retained");
        turn.execution = checkpoint.execution;
        journal.append(JournalEvent::TurnCommitted(turn.into())).await.unwrap();
        assert!(journal.state().open_turn().is_none());
        assert_eq!(journal.state().history().len(), 1);
        assert_distinct_journal_images(journal.state().history()[0].execution().unwrap(), &images);
        journal.snapshot().await.unwrap();
        let recorded = raw(&store).await;
        let snapshot = recorded.snapshot.unwrap();
        for image in &images {
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
        }
        assert_distinct_journal_blobs(store.as_ref(), &images).await;
        drop(journal);
        let restored = Journal::open(store, id()).await.unwrap();
        assert!(restored.state().open_turn().is_none());
        assert_eq!(restored.state().history().len(), 1);
        assert_distinct_journal_images(restored.state().history()[0].execution().unwrap(), &images);
    });
}

#[test]
fn original_recorded_images_survive_history_replacement_and_snapshot_reopen() {
    block_on(async {
        let (store, mut journal, images) = recorded_distinct_journal_images().await;
        let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
        let mut turn =
            trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "original image history retained");
        turn.execution = checkpoint.execution;
        let captured: trogonai_harness_types::HistoryTurn = turn.into();
        assert_distinct_journal_images(captured.execution().unwrap(), &images);
        journal
            .append(JournalEvent::TurnCommitted(captured.clone()))
            .await
            .unwrap();
        assert!(journal.state().open_turn().is_none());
        assert_eq!(journal.state().history().len(), 1);
        journal
            .append(JournalEvent::HistoryReplaced(vec![captured]))
            .await
            .unwrap();
        assert!(journal.state().open_turn().is_none());
        assert_eq!(journal.state().history().len(), 1);
        assert_distinct_journal_images(journal.state().history()[0].execution().unwrap(), &images);
        journal.snapshot().await.unwrap();
        let snapshot = raw(&store).await.snapshot.unwrap();
        for image in &images {
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
        }
        assert_distinct_journal_blobs(store.as_ref(), &images).await;
        drop(journal);
        let restored = Journal::open(store, id()).await.unwrap();
        assert!(restored.state().open_turn().is_none());
        assert_eq!(restored.state().history().len(), 1);
        assert_distinct_journal_images(restored.state().history()[0].execution().unwrap(), &images);
    });
}

#[test]
fn image_companions_preserve_missing_and_corrupt_causes_after_transitions() {
    block_on(async {
        for transition in ["progress", "commit", "replace"] {
            for snapshot in [false, true] {
                for corrupt in [false, true] {
                    let (store, mut journal, images) = recorded_distinct_journal_images().await;
                    let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
                    if transition == "progress" {
                        let mut next = progress();
                        next.checkpoint = checkpoint;
                        next.turn_id = None;
                        journal
                            .append(JournalEvent::TurnProgress(Box::new(next)))
                            .await
                            .unwrap();
                    } else {
                        let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "finished");
                        turn.execution = checkpoint.execution;
                        journal.append(JournalEvent::TurnCommitted(turn.into())).await.unwrap();
                        if transition == "replace" {
                            journal
                                .append(JournalEvent::HistoryReplaced(journal.state().history().to_vec()))
                                .await
                                .unwrap();
                        }
                    }
                    if snapshot {
                        journal.snapshot().await.unwrap();
                    }
                    drop(journal);
                    if corrupt {
                        let digest = trogonai_harness_types::ContentHash::of(images[0].data.as_bytes());
                        store.put_blob(&id(), &digest, b"wrong image bytes").await.unwrap();
                    } else {
                        store.discard_blobs();
                    }
                    let restored = Journal::open(store, id()).await.unwrap();
                    let execution = restored
                        .state()
                        .open_turn()
                        .map(|open| open.resume_checkpoint().execution)
                        .unwrap_or_else(|| restored.state().history()[0].execution().unwrap().clone());
                    let results: Vec<_> = execution
                        .tool_steps
                        .iter()
                        .flat_map(|step| &step.tool_results)
                        .collect();
                    assert_eq!(results.len(), 2);
                    for (index, call) in ["original-image-call", "later-image-call"].iter().enumerate() {
                        let result = results.iter().find(|result| result.call.as_str() == *call).unwrap();
                        assert_eq!(result.output, format!("image result {index}"));
                        assert_eq!(result.status, trogonai_harness_types::PersistedToolStatus::Success);
                        if corrupt && index == 1 {
                            assert_eq!(result.memory.images(), std::slice::from_ref(&images[index]));
                            assert!(!result.memory.images_unavailable());
                            assert_eq!(result.memory.image_unavailable_cause(), None);
                        } else {
                            assert!(result.memory.images().is_empty());
                            assert!(result.memory.images_unavailable());
                            assert_eq!(
                                result.memory.image_unavailable_cause(),
                                Some(if corrupt {
                                    trogonai_harness_types::memory::ImageUnavailableCause::Corrupt
                                } else {
                                    trogonai_harness_types::memory::ImageUnavailableCause::Missing
                                })
                            );
                        }
                    }
                }
            }
        }
    });
}

#[test]
fn progress_rejects_image_descriptors_cross_bound_between_distinct_calls() {
    block_on(async {
        let (store, mut journal, images) = recorded_distinct_journal_images().await;
        let mut next = progress();
        next.checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
        next.turn_id = None;
        journal
            .append(JournalEvent::TurnProgress(Box::new(next)))
            .await
            .unwrap();
        let mut recorded = raw(&store).await.events;
        let mut forged: Value = serde_json::from_slice(recorded.last().unwrap()).unwrap();
        let companions = forged["data"]["images"].as_array_mut().unwrap();
        assert_eq!(companions.len(), 2);
        for (index, record) in companions.iter().enumerate() {
            assert_eq!(
                record["stored_images"][0]["sha256"],
                trogonai_harness_types::ContentHash::of(images[index].data.as_bytes()).to_string()
            );
        }
        let first = companions[0]["stored_images"].clone();
        let second = companions[1]["stored_images"].clone();
        assert_ne!(first, second);
        companions[0]["stored_images"] = second;
        companions[1]["stored_images"] = first;
        *recorded.last_mut().unwrap() = serde_json::to_vec(&forged).unwrap();
        let forged_store = Arc::new(MemoryJournalStore::default());
        let mut cursor = forged_store.load(&id(), LoadBounds::default()).await.unwrap().cursor;
        for event in recorded {
            cursor = forged_store.append(&id(), cursor, &event).await.unwrap();
        }
        assert!(matches!(
            Journal::open(forged_store, id()).await,
            Err(JournalError::Invalid)
        ));
    });
}

#[test]
fn identical_call_ids_in_distinct_turns_keep_own_images_when_history_is_reordered() {
    block_on(async {
        let images = [screenshot("first original image"), screenshot("second original image")];
        let store = Arc::new(MemoryJournalStore::default());
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let call = lookup("same-call-id");
        for image in &images {
            let mut next = progress();
            next.checkpoint.turn_id = journal.state().turn_id();
            journal
                .append(JournalEvent::TurnProgress(Box::new(next)))
                .await
                .unwrap();
            journal
                .append(JournalEvent::ToolIntent(vec![call.clone()]))
                .await
                .unwrap();
            journal
                .append(JournalEvent::ToolResult(
                    trogonai_harness_agent::portable_journal::JournalToolResult::new(
                        call.id.clone(),
                        call.name.clone(),
                        trogonai_harness_types::PersistedToolStatus::Success,
                        "same logical result text".into(),
                        vec![image.clone()],
                    ),
                ))
                .await
                .unwrap();
            let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
            let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "finished");
            turn.execution = checkpoint.execution;
            journal.append(JournalEvent::TurnCommitted(turn.into())).await.unwrap();
        }
        let mut history = journal.state().history().to_vec();
        history.reverse();
        journal.append(JournalEvent::HistoryReplaced(history)).await.unwrap();
        journal.snapshot().await.unwrap();
        drop(journal);
        let restored = Journal::open(store, id()).await.unwrap();
        assert_eq!(restored.state().history().len(), 2);
        for (turn, image) in restored.state().history().iter().zip(images.iter().rev()) {
            let results: Vec<_> = turn
                .execution()
                .unwrap()
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .collect();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].call, call.id);
            assert_eq!(results[0].output, "same logical result text");
            assert_eq!(results[0].memory.images(), std::slice::from_ref(image));
        }
    });
}

async fn image_acceptance_named_store(
    events: &[Vec<u8>],
    snapshot: Option<&[u8]>,
    original_digest: &str,
    image: &trogonai_harness_types::ToolImage,
) -> Arc<MemoryJournalStore> {
    let store = Arc::new(MemoryJournalStore::default());
    let digest = trogonai_harness_types::ContentHash::of(image.data.as_bytes());
    let replacement = digest.to_string();
    store.put_blob(&id(), &digest, image.data.as_bytes()).await.unwrap();
    let mut cursor = raw(&store).await.cursor;
    for event in events {
        let rewritten = std::str::from_utf8(event)
            .unwrap()
            .replace(original_digest, &replacement);
        cursor = store.append(&id(), cursor, rewritten.as_bytes()).await.unwrap();
    }
    if let Some(snapshot) = snapshot {
        let rewritten = std::str::from_utf8(snapshot)
            .unwrap()
            .replace(original_digest, &replacement);
        store.checkpoint(&id(), cursor, rewritten.as_bytes()).await.unwrap();
    }
    store
}

fn image_acceptance_execution(journal: &Journal) -> trogonai_harness_types::ExecutionMemory {
    journal
        .state()
        .open_turn()
        .map(|open| open.resume_checkpoint().execution)
        .unwrap_or_else(|| journal.state().history()[0].execution().unwrap().clone())
}

async fn image_acceptance_advance(journal: &mut Journal, phase: &str) {
    match phase {
        "pending" => {}
        "progress" => {
            let mut next = progress();
            next.checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
            next.turn_id = None;
            journal
                .append(JournalEvent::TurnProgress(Box::new(next)))
                .await
                .unwrap();
        }
        "commit" => {
            let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
            let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "finished");
            turn.execution = checkpoint.execution;
            journal.append(JournalEvent::TurnCommitted(turn.into())).await.unwrap();
        }
        "replace" => {
            let history = journal.state().history().to_vec();
            journal.append(JournalEvent::HistoryReplaced(history)).await.unwrap();
        }
        _ => panic!("unknown acceptance phase"),
    }
}

#[test]
fn retained_image_evidence_accepts_exact_byte_ceiling_and_refuses_one_more_byte() {
    block_on(async {
        let call = lookup("bound-image-call");
        let (seed, mut journal) = open_with_intent(&call).await;
        let small = screenshot("original-seed-image");
        journal
            .append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "bounded image result".into(),
                    vec![small.clone()],
                ),
            ))
            .await
            .unwrap();
        let seed_events = raw(&seed).await.events;
        drop(journal);
        let original_digest = trogonai_harness_types::ContentHash::of(small.data.as_bytes()).to_string();
        let cap = trogonai_harness_host::journal::MAX_LOAD_BYTES;
        assert_eq!(cap, 8 * 1024 * 1024);
        let exact = screenshot(&"Q".repeat(cap - small.mime_type.len()));
        assert_eq!(exact.data.len() + exact.mime_type.len(), cap);
        let mut over = exact.clone();
        over.data.push('Q');
        assert_eq!(over.data.len() + over.mime_type.len(), cap + 1);
        let retained = screenshot(&"Q".repeat(cap - small.mime_type.len() - 10));
        let additional = screenshot("QQ");
        assert_eq!(retained.data.len() + retained.mime_type.len(), cap - 10);
        assert_eq!(additional.data.len() + additional.mime_type.len(), 11);
        let live_store = image_acceptance_named_store(&seed_events, None, &original_digest, &retained).await;
        let mut live = Journal::open(live_store.clone(), id()).await.unwrap();
        let second = lookup("bound-overflow-image-call");
        live.append(JournalEvent::ToolIntent(vec![second.clone()]))
            .await
            .unwrap();
        let before_state = live.state().clone();
        let before = raw(&live_store).await;
        assert_eq!(
            live.append(JournalEvent::ToolResult(
                trogonai_harness_agent::portable_journal::JournalToolResult::new(
                    second.id.clone(),
                    second.name.clone(),
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "one byte beyond retained evidence limit".into(),
                    vec![additional],
                ),
            ))
            .await,
            Err(JournalError::TooLarge)
        );
        let after = raw(&live_store).await;
        assert_eq!(live.state(), &before_state);
        assert_eq!(after.cursor, before.cursor);
        assert_eq!(after.events, before.events);
        assert_eq!(after.snapshot, before.snapshot);
        live.snapshot().await.unwrap();
        drop((live, live_store, before_state, retained));

        let store = image_acceptance_named_store(&seed_events, None, &original_digest, &exact).await;
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(answer_of(&journal).memory.images(), std::slice::from_ref(&exact));

        let exact_digest = trogonai_harness_types::ContentHash::of(exact.data.as_bytes()).to_string();
        for phase in ["pending", "progress", "commit", "replace"] {
            image_acceptance_advance(&mut journal, phase).await;
            let execution = image_acceptance_execution(&journal);
            let results: Vec<_> = execution
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .collect();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].memory.images(), std::slice::from_ref(&exact));
            let events = raw(&store).await.events;
            let exact_store = image_acceptance_named_store(&events, None, &exact_digest, &exact).await;
            let mut fresh = Journal::open(exact_store.clone(), id()).await.unwrap();
            assert_eq!(image_acceptance_execution(&fresh), execution);
            fresh.snapshot().await.unwrap();
            let snapshot = raw(&exact_store).await.snapshot.unwrap();
            drop(fresh);
            let fresh = Journal::open(exact_store, id()).await.unwrap();
            assert_eq!(image_acceptance_execution(&fresh), execution);
            drop(fresh);
            for with_snapshot in [false, true] {
                let oversized = image_acceptance_named_store(
                    &events,
                    with_snapshot.then_some(snapshot.as_slice()),
                    &exact_digest,
                    &over,
                )
                .await;
                let digest = trogonai_harness_types::ContentHash::of(over.data.as_bytes());
                assert_eq!(
                    oversized.get_blob(&id(), &digest).await.unwrap().unwrap().len(),
                    over.data.len()
                );
                assert!(matches!(
                    Journal::open(oversized, id()).await,
                    Err(JournalError::TooLarge)
                ));
            }
        }
    });
}

fn image_acceptance_offered_event(phase: &str, image: &trogonai_harness_types::ToolImage) -> JournalEvent {
    let call = lookup("offered-image-call");
    let mut result = trogonai_harness_types::PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        trogonai_harness_types::PersistedToolStatus::Success,
        "offered image result",
    );
    result.memory = result.memory.carrying(vec![image.clone()]);
    let mut next = progress();
    next.checkpoint
        .execution
        .tool_steps
        .push(trogonai_harness_types::ToolExecutionStep::new(vec![call], vec![result]));
    if phase == "progress" {
        JournalEvent::TurnProgress(Box::new(next))
    } else {
        let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(next.checkpoint.user, "finished");
        turn.execution = next.checkpoint.execution;
        if phase == "commit" {
            JournalEvent::TurnCommitted(turn.into())
        } else {
            assert_eq!(phase, "replace");
            JournalEvent::HistoryReplaced(vec![turn.into()])
        }
    }
}

#[test]
fn blobless_offered_images_keep_pixels_below_fit_and_refuse_above_fit_without_output_changes() {
    block_on(async {
        let fit = 2 * 1024 * 1024;
        for phase in ["progress", "commit", "replace"] {
            for extra in [false, true] {
                let total = if extra { fit + 1 } else { fit - 1 };
                let image = screenshot(&"R".repeat(total - "image/png".len()));
                assert_eq!(image.data.len() + image.mime_type.len(), total);
                let store = Arc::new(WithoutBlobs(MemoryJournalStore::default()));
                let mut journal = Journal::open(store.clone(), id()).await.unwrap();
                if phase == "commit" {
                    journal
                        .append(JournalEvent::TurnProgress(Box::new(progress())))
                        .await
                        .unwrap();
                }
                let before_state = journal.state().clone();
                let before = raw(&store.0).await;
                let offered = image_acceptance_offered_event(phase, &image);
                if extra {
                    assert_eq!(journal.append(offered).await, Err(JournalError::TooLarge));
                    let after = raw(&store.0).await;
                    assert_eq!(journal.state(), &before_state);
                    assert_eq!(after.cursor, before.cursor);
                    assert_eq!(after.events, before.events);
                    assert_eq!(after.snapshot, before.snapshot);
                    journal.snapshot().await.unwrap();
                } else {
                    journal.append(offered).await.unwrap();
                    let expected = image_acceptance_execution(&journal);
                    let results: Vec<_> = expected.tool_steps.iter().flat_map(|step| &step.tool_results).collect();
                    assert_eq!(results.len(), 1);
                    assert_eq!(results[0].output, "offered image result");
                    assert_eq!(results[0].memory.images(), std::slice::from_ref(&image));
                    drop(journal);
                    let mut restored = Journal::open(store.clone(), id()).await.unwrap();
                    assert_eq!(image_acceptance_execution(&restored), expected);
                    restored.snapshot().await.unwrap();
                    drop(restored);
                    let restored = Journal::open(store, id()).await.unwrap();
                    assert_eq!(image_acceptance_execution(&restored), expected);
                }
            }
        }
    });
}

#[test]
fn hydration_preserves_complete_rich_result_metadata_through_progress_commit_and_replacement() {
    block_on(async {
        for phase in ["progress", "commit", "replace"] {
            for availability in ["present", "missing", "corrupt"] {
                let (store, mut journal, images) = recorded_distinct_journal_images().await;
                let mut next = progress();
                next.checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
                next.turn_id = None;
                let original = next
                    .checkpoint
                    .execution
                    .tool_steps
                    .iter_mut()
                    .flat_map(|step| &mut step.tool_results)
                    .find(|result| result.call.as_str() == "original-image-call")
                    .unwrap();
                original.memory = ToolResultMemory::inline(8192, 128, true)
                    .stored("full-text-output", "image preview")
                    .covering(ReadCoverage::FileHashed)
                    .replayable(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
                        handle: "command-output".into(),
                        framed_bytes: 2048,
                    }))
                    .ending(CommandProcessOutcome::Signaled { signal: 9 })
                    .carrying_output_fragments(vec![ToolOutputFragment::Json(
                        ToolStructuredContent::parse(r#"{"result":"image","count":2}"#).unwrap(),
                    )])
                    .observing(ToolResultObservations {
                        touched_paths: vec!["relative/image.png".into()],
                        coverage: Some(ReadCoverage::FileHashed),
                        read: Some(ToolReadEvidence {
                            path: "relative/image.png".into(),
                            modified: Some(UnixMillis::new(1_700_000_000_123)),
                            content_hash: ContentHash::of(b"observed source bytes"),
                        }),
                        usage: None,
                        selected_dynamic_tool: None,
                    })
                    .saving_images("native-image-artifact-handle")
                    .carrying(vec![images[0].clone()]);
                original.created_at = Some(UnixMillis::new(1_700_000_000_456));
                original.permission_feedback = vec!["accepted once".into()];
                let mut expected = original.clone();
                let mut premise = trogonai_harness_types::AssistantHistoryTurn::new(
                    next.checkpoint.user.clone(),
                    "existing format roundtrip premise",
                );
                premise.execution = next.checkpoint.execution.clone();
                for result in premise
                    .execution
                    .tool_steps
                    .iter_mut()
                    .flat_map(|step| &mut step.tool_results)
                {
                    assert!(!result.memory.images_unavailable());
                    assert_eq!(result.memory.image_unavailable_cause(), None);
                    result.memory = result.memory.clone().carrying(Vec::new());
                }
                let premise: trogonai_harness_types::HistoryTurn = premise.into();
                let encoded = trogonai_harness_session::durable_turn::durable_turn_json(&premise);
                let decoded = trogonai_harness_session::durable_turn::parse_durable_turn(&encoded).unwrap();
                assert_eq!(
                    decoded, premise,
                    "non-image metadata must already be representable by the existing durable turn format"
                );
                journal
                    .append(JournalEvent::TurnProgress(Box::new(next)))
                    .await
                    .unwrap();
                if phase != "progress" {
                    image_acceptance_advance(&mut journal, "commit").await;
                }
                if phase == "replace" {
                    image_acceptance_advance(&mut journal, "replace").await;
                }
                let execution = image_acceptance_execution(&journal);
                let actual = execution
                    .tool_steps
                    .iter()
                    .flat_map(|step| &step.tool_results)
                    .find(|result| result.call == expected.call)
                    .unwrap();
                assert_eq!(actual, &expected);
                journal.snapshot().await.unwrap();
                drop(journal);
                if availability == "missing" {
                    store.discard_blobs();
                    expected.memory = expected
                        .memory
                        .marking_images_unavailable_because(Some(ImageUnavailableCause::Missing));
                } else if availability == "corrupt" {
                    let digest = ContentHash::of(images[0].data.as_bytes());
                    store.put_blob(&id(), &digest, b"corrupt image bytes").await.unwrap();
                    expected.memory = expected
                        .memory
                        .marking_images_unavailable_because(Some(ImageUnavailableCause::Corrupt));
                }
                let restored = Journal::open(store, id()).await.unwrap();
                let execution = image_acceptance_execution(&restored);
                let actual = execution
                    .tool_steps
                    .iter()
                    .flat_map(|step| &step.tool_results)
                    .find(|result| result.call == expected.call)
                    .unwrap();
                assert_eq!(actual, &expected);
            }
        }
    });
}

fn script_call() -> trogonai_harness_types::ToolCall {
    script_call_named("run_script")
}

fn script_call_named(name: &str) -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("script").unwrap(),
        trogonai_harness_types::ToolName::new(name).unwrap(),
        r#"{"code":"return 1"}"#.to_owned(),
    )
}

fn script_started(call: &trogonai_harness_types::ToolCall) -> JournalEvent {
    JournalEvent::ScriptStarted(trogonai_harness_agent::portable_journal::ScriptStart {
        call: call.id.clone(),
        started_at_ms: 1_795_000_000_000,
    })
}

fn script_answered(call: &trogonai_harness_types::ToolCall, ordinal: u32) -> JournalEvent {
    JournalEvent::ScriptAnswered(trogonai_harness_agent::portable_journal::ScriptAnswer {
        call: call.id.clone(),
        ordinal,
        request: trogonai_harness_types::hash::ContentHash::of(format!("request {ordinal}").as_bytes()),
        answer: trogonai_harness_agent::portable_journal::RecordedAnswer::Value(format!("{ordinal}")),
    })
}

#[test]
fn a_script_run_keeps_its_start_and_answers_until_its_call_has_a_result() {
    keeps_its_start_and_answers_until_its_call_has_a_result(script_call());
}

/// A journal written before the tool was renamed names its call `mcp_run_script`.
#[test]
fn a_script_journaled_under_the_retired_name_still_loads_and_replays() {
    keeps_its_start_and_answers_until_its_call_has_a_result(script_call_named("mcp_run_script"));
}

fn keeps_its_start_and_answers_until_its_call_has_a_result(call: trogonai_harness_types::ToolCall) {
    block_on(async {
        let (store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.append(script_answered(&call, 1)).await.unwrap();
        journal.append(script_answered(&call, 0)).await.unwrap();
        let recorded = journal
            .state()
            .open_turn()
            .unwrap()
            .script(&call.id)
            .cloned()
            .expect("a record");
        assert_eq!(recorded.start.started_at_ms, 1_795_000_000_000);
        // Kept in the order the program was given them, not by ordinal.
        let order: Vec<u32> = recorded.answers.iter().map(|step| step.ordinal).collect();
        assert_eq!(order, [1, 0]);

        let restarted = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restarted.state().open_turn().unwrap().script(&call.id), Some(&recorded));
        journal.snapshot().await.unwrap();
        let from_snapshot = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(
            from_snapshot.state().open_turn().unwrap().script(&call.id),
            Some(&recorded)
        );

        let mut journal = from_snapshot;
        journal.append(finished(&call, "1")).await.unwrap();
        assert_eq!(journal.state().open_turn().unwrap().script(&call.id), None);
    });
}

/// The progress a resumed turn writes, with every open call answered.
fn resumed(journal: &Journal) -> trogonai_harness_agent::portable_journal::JournalProgress {
    let mut next = progress();
    next.checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
    next
}

async fn snapshot_open_turn(store: &MemoryJournalStore) -> Value {
    let bytes = raw(store).await.snapshot.expect("a snapshot");
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    snapshot["open"].clone()
}

#[test]
fn a_script_answered_as_interrupted_keeps_its_start_until_the_turn_ends() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.append(script_answered(&call, 0)).await.unwrap();
        assert_eq!(journal.state().open_turn().unwrap().interrupted_script(&call.id), None);

        // Progress is written again after every later step, so the start outlives more than one.
        for _ in 0..2 {
            let next = resumed(&journal);
            journal
                .append(JournalEvent::TurnProgress(Box::new(next)))
                .await
                .unwrap();
        }
        let started_at = |journal: &Journal| {
            let open = journal.state().open_turn().unwrap();
            assert_eq!(open.script(&call.id), None, "the call has an answer");
            open.interrupted_script(&call.id).map(|start| start.started_at_ms)
        };
        assert_eq!(started_at(&journal), Some(1_795_000_000_000));
        let restarted = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(started_at(&restarted), Some(1_795_000_000_000));
        journal.snapshot().await.unwrap();
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(started_at(&journal), Some(1_795_000_000_000));

        journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        assert_eq!(started_at(&journal), None);
    });
}

#[test]
fn a_script_with_a_result_leaves_no_start_and_no_trace_in_a_snapshot() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.append(finished(&call, "1")).await.unwrap();
        let next = resumed(&journal);
        journal
            .append(JournalEvent::TurnProgress(Box::new(next)))
            .await
            .unwrap();
        assert_eq!(journal.state().open_turn().unwrap().interrupted_script(&call.id), None);
        journal.snapshot().await.unwrap();
        // A build that does not know the field refuses it, so it is there only when needed.
        assert_eq!(snapshot_open_turn(&store).await.get("interrupted_scripts"), None);
    });
}

#[test]
fn a_script_record_survives_an_explicit_rerun_of_its_call() {
    block_on(async {
        let call = script_call();
        let (_store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.append(script_answered(&call, 0)).await.unwrap();
        journal.append(JournalEvent::ToolRerun(call.id.clone())).await.unwrap();
        let open = journal.state().open_turn().unwrap();
        assert_eq!(open.script(&call.id).map(|record| record.answers.len()), Some(1));
    });
}

#[test]
fn script_events_are_refused_off_an_open_call_or_out_of_order() {
    block_on(async {
        let call = script_call();
        let other = lookup("other");
        let cases: Vec<(&str, Vec<JournalEvent>)> = vec![
            ("an answer before the start", vec![script_answered(&call, 0)]),
            ("a start for a call never announced", vec![script_started(&other)]),
            (
                "a second start for the same call",
                vec![script_started(&call), script_started(&call)],
            ),
            (
                "the same request answered twice",
                vec![
                    script_started(&call),
                    script_answered(&call, 0),
                    script_answered(&call, 0),
                ],
            ),
        ];
        for (case, events) in cases {
            let (_store, mut journal) = open_with_intent(&call).await;
            let (last, earlier) = events.split_last().unwrap();
            for event in earlier {
                journal.append(event.clone()).await.unwrap();
            }
            assert_eq!(
                journal.append(last.clone()).await.err(),
                Some(JournalError::Invalid),
                "{case}"
            );
        }
    });
}

#[test]
fn a_script_run_keeps_no_more_answers_than_its_bound() {
    block_on(async {
        let call = script_call();
        let (_store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        let bound = u32::try_from(trogonai_harness_agent::portable_journal::MAX_SCRIPT_ANSWERS).unwrap();
        for ordinal in 0..bound {
            journal.append(script_answered(&call, ordinal)).await.unwrap();
        }
        assert_eq!(
            journal.append(script_answered(&call, bound)).await.err(),
            Some(JournalError::Invalid)
        );
    });
}

#[test]
fn script_events_are_written_at_their_own_version() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.append(script_answered(&call, 0)).await.unwrap();
        let load = raw(&store).await;
        let written: Vec<Value> = load
            .events
            .iter()
            .map(|event| serde_json::from_slice(event).unwrap())
            .collect();
        let scripts: Vec<(u64, &str)> = written
            .iter()
            .filter(|event| event["type"].as_str().is_some_and(|kind| kind.starts_with("script_")))
            .map(|event| (event["v"].as_u64().unwrap(), event["type"].as_str().unwrap()))
            .collect();
        // Version 6 under the current writer's epoch.
        assert_eq!(scripts, [(18, "script_started"), (18, "script_answered")]);
    });
}

fn change_started(call: &trogonai_harness_types::ToolCall, ordinal: u32) -> JournalEvent {
    JournalEvent::ScriptChangeStarted(trogonai_harness_agent::portable_journal::ScriptChangeStart {
        call: call.id.clone(),
        ordinal,
        request: trogonai_harness_types::hash::ContentHash::of(format!("request {ordinal}").as_bytes()),
        tool: trogonai_harness_types::ToolName::new("edit_file").unwrap(),
        change: trogonai_harness_agent::file_change::FileChange::Edited {
            path: trogonai_harness_agent::file_change::ChangedPath::new(format!("{ordinal}.txt")),
        }
        .into(),
    })
}

fn command_started(call: &trogonai_harness_types::ToolCall, ordinal: u32) -> JournalEvent {
    let JournalEvent::ScriptChangeStarted(mut start) = change_started(call, ordinal) else {
        unreachable!("a change was asked for");
    };
    start.tool = trogonai_harness_types::ToolName::new("shell").unwrap();
    start.change = trogonai_harness_agent::script_change::ScriptChange::ran(
        trogonai_harness_agent::script_change::CommandLine::of("make"),
    );
    JournalEvent::ScriptChangeStarted(start)
}

fn change_ended(call: &trogonai_harness_types::ToolCall, ordinal: u32, ending: ChangeEnding) -> JournalEvent {
    JournalEvent::ScriptChangeEnded(trogonai_harness_agent::portable_journal::ScriptChangeEnd {
        call: call.id.clone(),
        ordinal,
        ending,
        answer: trogonai_harness_agent::portable_journal::RecordedAnswer::Value("\"edited\"".to_owned()),
    })
}

fn diverged(call: &trogonai_harness_types::ToolCall, kept: u32) -> JournalEvent {
    JournalEvent::ScriptDiverged(trogonai_harness_agent::portable_journal::ScriptDivergence {
        call: call.id.clone(),
        kept,
    })
}

#[test]
fn a_scripts_changes_survive_a_restart_and_a_snapshot_with_how_each_ended() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        for event in [
            script_started(&call),
            script_answered(&call, 0),
            change_started(&call, 1),
            change_ended(&call, 1, ChangeEnding::Made),
            script_answered(&call, 2),
            change_started(&call, 3),
        ] {
            journal.append(event).await.unwrap();
        }
        let recorded = journal.state().open_turn().unwrap().script(&call.id).cloned().unwrap();
        let endings: Vec<_> = recorded
            .changes
            .iter()
            .map(|change| (change.ordinal, change.ending))
            .collect();
        assert_eq!(endings, [(1, Some(ChangeEnding::Made)), (3, None)]);
        let order: Vec<u32> = recorded.answers.iter().map(|step| step.ordinal).collect();
        assert_eq!(order, [0, 1, 2], "a change's answer keeps its place among the others");

        let restarted = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restarted.state().open_turn().unwrap().script(&call.id), Some(&recorded));
        journal.snapshot().await.unwrap();
        let restarted = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restarted.state().open_turn().unwrap().script(&call.id), Some(&recorded));
    });
}

#[test]
fn a_script_answered_as_interrupted_keeps_what_it_changed_until_the_turn_ends() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        for event in [
            script_started(&call),
            change_started(&call, 0),
            change_ended(&call, 0, ChangeEnding::Made),
            change_started(&call, 1),
        ] {
            journal.append(event).await.unwrap();
        }
        for _ in 0..2 {
            let next = resumed(&journal);
            journal
                .append(JournalEvent::TurnProgress(Box::new(next)))
                .await
                .unwrap();
        }
        let changed = |journal: &Journal| {
            let open = journal.state().open_turn().unwrap();
            assert_eq!(open.script(&call.id), None, "the call has an answer");
            open.interrupted_script_changes(&call.id)
                .iter()
                .map(|change| (change.ordinal, change.ending))
                .collect::<Vec<_>>()
        };
        let expected = [(0, Some(ChangeEnding::Made)), (1, None)];
        assert_eq!(changed(&journal), expected);
        journal.snapshot().await.unwrap();
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(changed(&journal), expected);

        journal.append(JournalEvent::TurnProgressCleared).await.unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        assert!(changed(&journal).is_empty());
    });
}

#[test]
fn a_change_is_refused_out_of_order_and_a_changed_script_never_leaves_its_record() {
    block_on(async {
        let call = script_call();
        let made = |ordinal| change_ended(&call, ordinal, ChangeEnding::Made);
        let cases: Vec<(&str, Vec<JournalEvent>)> = vec![
            ("a change before the start", vec![change_started(&call, 0)]),
            ("an ending without a start", vec![script_started(&call), made(0)]),
            (
                "a change started twice",
                vec![
                    script_started(&call),
                    change_started(&call, 0),
                    change_started(&call, 0),
                ],
            ),
            (
                "a change that ends twice",
                vec![script_started(&call), change_started(&call, 0), made(0), made(0)],
            ),
            (
                "a change answered as something else",
                vec![
                    script_started(&call),
                    change_started(&call, 0),
                    script_answered(&call, 0),
                ],
            ),
            (
                "a change where an answer is",
                vec![
                    script_started(&call),
                    script_answered(&call, 0),
                    change_started(&call, 0),
                ],
            ),
            (
                "leaving a record that holds a change",
                vec![
                    script_started(&call),
                    script_answered(&call, 0),
                    change_started(&call, 1),
                    made(1),
                    diverged(&call, 0),
                ],
            ),
            (
                "leaving a record with nothing past the point",
                vec![script_started(&call), script_answered(&call, 0), diverged(&call, 1)],
            ),
        ];
        for (case, events) in cases {
            let (_store, mut journal) = open_with_intent(&call).await;
            let (last, earlier) = events.split_last().unwrap();
            for event in earlier {
                journal.append(event.clone()).await.unwrap();
            }
            assert_eq!(
                journal.append(last.clone()).await.err(),
                Some(JournalError::Invalid),
                "{case}"
            );
        }
    });
}

#[test]
fn a_rerun_that_left_the_record_can_record_its_own_path() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        for event in [
            script_started(&call),
            script_answered(&call, 0),
            script_answered(&call, 1),
            script_answered(&call, 2),
            diverged(&call, 1),
            // The place the old run's answer had is free for this run's change.
            change_started(&call, 1),
            change_ended(&call, 1, ChangeEnding::Made),
        ] {
            journal.append(event).await.unwrap();
        }
        let restarted = Journal::open(store, id()).await.unwrap();
        let record = restarted
            .state()
            .open_turn()
            .unwrap()
            .script(&call.id)
            .cloned()
            .unwrap();
        let order: Vec<u32> = record.answers.iter().map(|step| step.ordinal).collect();
        assert_eq!(order, [0, 1]);
        assert!(record.has_changes());
    });
}

#[test]
fn records_of_a_scripts_changes_are_written_where_an_earlier_reader_refuses_them() {
    block_on(async {
        let call = script_call();
        let (store, mut journal) = open_with_intent(&call).await;
        journal.append(script_started(&call)).await.unwrap();
        journal.snapshot().await.unwrap();
        let version = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap()["v"].as_u64().unwrap();
        let before = version(&raw(&store).await.snapshot.unwrap());
        assert!(
            (13..=18).contains(&before),
            "a script without a change is written as before"
        );

        journal.append(change_started(&call, 0)).await.unwrap();
        journal
            .append(change_ended(&call, 0, ChangeEnding::Made))
            .await
            .unwrap();
        let events = raw(&store).await.events;
        assert_eq!(events.iter().map(|event| version(event)).collect::<Vec<_>>(), [30, 30]);
        journal.snapshot().await.unwrap();
        // The same shape, one band up from every version an earlier reader knows.
        assert_eq!(version(&raw(&store).await.snapshot.unwrap()), before + 12);
    });
}

/// The events were written by the last writer that recorded no changes.
#[test]
fn a_journal_from_before_changes_were_recorded_still_loads_and_goes_on() {
    let events: Vec<Value> =
        serde_json::from_slice(include_bytes!("fixtures/portable_journal/scripts/events-v18.json")).unwrap();
    block_on(async {
        let call = script_call();
        let store = Arc::new(MemoryJournalStore::default());
        let mut cursor = raw(&store).await.cursor;
        for event in events {
            let bytes = serde_json::to_vec(&event).unwrap();
            cursor = store.append(&id(), cursor, &bytes).await.unwrap();
        }
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let record = journal.state().open_turn().unwrap().script(&call.id).cloned().unwrap();
        let order: Vec<u32> = record.answers.iter().map(|step| step.ordinal).collect();
        assert_eq!(order, [1, 0]);
        assert!(record.changes.is_empty());

        // A rerun of it may now make a change, and that is recorded.
        journal.append(change_started(&call, 2)).await.unwrap();
        journal
            .append(change_ended(&call, 2, ChangeEnding::Made))
            .await
            .unwrap();
        let again = Journal::open(store, id()).await.unwrap();
        assert!(
            again
                .state()
                .open_turn()
                .unwrap()
                .script(&call.id)
                .unwrap()
                .has_changes()
        );
    });
}

/// The events were written by the last writer that knew no commands.
#[test]
fn a_journal_of_file_changes_from_before_commands_still_loads_and_may_go_on_to_run_one() {
    let events: Vec<Value> =
        serde_json::from_slice(include_bytes!("fixtures/portable_journal/scripts/events-v30.json")).unwrap();
    block_on(async {
        let call = script_call();
        let store = Arc::new(MemoryJournalStore::default());
        let mut cursor = raw(&store).await.cursor;
        for event in events {
            let bytes = serde_json::to_vec(&event).unwrap();
            cursor = store.append(&id(), cursor, &bytes).await.unwrap();
        }
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        let endings = |journal: &Journal| -> Vec<Option<ChangeEnding>> {
            let open = journal.state().open_turn().unwrap();
            let record = open.script(&call.id).unwrap();
            record.changes.iter().map(|change| change.ending).collect()
        };
        let before = [Some(ChangeEnding::Made), Some(ChangeEnding::Failed), None];
        assert_eq!(endings(&journal), before);

        journal.append(command_started(&call, 4)).await.unwrap();
        journal
            .append(change_ended(&call, 4, ChangeEnding::Exited(2)))
            .await
            .unwrap();
        journal.append(command_started(&call, 5)).await.unwrap();
        let after = [&before[..], &[Some(ChangeEnding::Exited(2)), None]].concat();
        for reopened in [false, true] {
            if reopened {
                journal.snapshot().await.unwrap();
            }
            let again = Journal::open(store.clone(), id()).await.unwrap();
            assert_eq!(endings(&again), after);
        }
    });
}

#[test]
fn recorded_images_survive_a_by_reference_snapshot_and_its_incremental_successor() {
    block_on(async {
        let (store, mut journal, images) = recorded_distinct_journal_images().await;
        let checkpoint = journal.state().open_turn().unwrap().resume_checkpoint();
        let user = checkpoint.user.clone();
        let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(checkpoint.user, "images first");
        turn.execution = checkpoint.execution;
        journal.append(JournalEvent::TurnCommitted(turn.into())).await.unwrap();
        let padded = |index: usize| {
            let text = format!("{index} {}", "padding ".repeat(14_000));
            trogonai_harness_types::AssistantHistoryTurn::new(user.clone(), text).into()
        };
        // Enough later history, over one event, that the snapshot leaves the inline form.
        for index in 0..40 {
            journal
                .append(JournalEvent::TurnCommitted(padded(index)))
                .await
                .unwrap();
        }
        journal.snapshot().await.unwrap();
        let snapshot = raw(&store).await.snapshot.unwrap();
        assert!(String::from_utf8_lossy(&snapshot).contains(r#"{"blob":"#));
        for image in &images {
            assert!(!String::from_utf8_lossy(&snapshot).contains(&image.data));
        }
        assert_distinct_journal_blobs(store.as_ref(), &images).await;
        let restored = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(restored.state(), journal.state());
        assert_distinct_journal_images(restored.state().history()[0].execution().unwrap(), &images);
        // The successor's checkpoint reuses the image turn's digest from the manifest.
        let mut successor = restored;
        for index in 40..45 {
            successor
                .append(JournalEvent::TurnCommitted(padded(index)))
                .await
                .unwrap();
        }
        successor.snapshot().await.unwrap();
        let again = Journal::open(store, id()).await.unwrap();
        assert_eq!(again.state(), successor.state());
        assert_distinct_journal_images(again.state().history()[0].execution().unwrap(), &images);
    });
}
