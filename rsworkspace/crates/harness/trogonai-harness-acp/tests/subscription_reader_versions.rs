#![allow(clippy::unwrap_used)]
//! Reader requirements survive encoded subscription tails, checkpoints and reopen.

use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::external_subscriptions::SubscriptionInbox;
use trogonai_harness_agent::external_subscription::{
    ProducerGeneration, ProducerPosition, SubscriptionDrainLimit, SubscriptionEvent, SubscriptionEventKind,
    SubscriptionGeneration, SubscriptionId, SubscriptionRegistration,
};
use trogonai_harness_agent::external_work::{DeliveryId, ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress, JournalToolResult};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::{ContentHash, PersistedToolStatus, ToolCall, ToolCallId, ToolName, UnixMillis};

// Reader e2666d4b has these independent event and snapshot capabilities.
const PRE307_MAX_EVENT_VERSION: u64 = 5;
const PRE307_MAX_SNAPSHOT_VERSION: u64 = 6;

fn id() -> JournalId {
    JournalId::new("subscription-session").unwrap()
}

fn producer() -> ProducerId {
    ProducerId::new("configured-watch-service").unwrap()
}

fn generation(value: u64) -> SubscriptionGeneration {
    SubscriptionGeneration::new(value).unwrap()
}

fn binding(value: u64) -> ProducerGeneration {
    ProducerGeneration::new(value).unwrap()
}

fn subscription() -> SubscriptionId {
    SubscriptionId::new("registered-watch").unwrap()
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("watch-operation").unwrap(),
        call: ToolCall::local(
            ToolCallId::new("watch-call").unwrap(),
            ToolName::new("watch_status").unwrap(),
            "{\"target\":\"configured-target\"}".to_owned(),
        ),
        request_digest: ContentHash::of(b"admitted read-only watch request"),
    }
}

fn registration() -> SubscriptionRegistration {
    SubscriptionRegistration {
        id: subscription(),
        operation: operation().id,
        generation: generation(1),
        expires_at: UnixMillis::new(1000),
    }
}

fn event(position: u64, text: &str) -> SubscriptionEvent {
    SubscriptionEvent {
        subscription: subscription(),
        generation: generation(1),
        position: ProducerPosition::new(position).unwrap(),
        delivery: DeliveryId::new(format!("producer-event-{position}")).unwrap(),
        kind: SubscriptionEventKind::Trigger,
        text: text.to_owned(),
    }
}

fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(10000),
        recovery_limit: RecoveryLimit::new(4).unwrap(),
    }
}

fn progress() -> JournalProgress {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .unwrap();
    JournalProgress {
        checkpoint: trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &fixture["plain"]["events"][0]["data"],
        )
        .unwrap(),
        placed: Vec::new(),
        model: None,
        turn_id: None,
    }
}

async fn seed(store: Arc<dyn HandoffStore>) -> WorkerClaim {
    let mut journal = Journal::open(store.clone(), id()).await.unwrap();
    journal
        .append(JournalEvent::TurnProgress(Box::new(progress())))
        .await
        .unwrap();
    journal
        .append(JournalEvent::ToolIntent(vec![operation().call]))
        .await
        .unwrap();
    let claim = store.claim(request("initial-owner", None)).await.unwrap();
    ExternalInbox::new(store, id(), producer())
        .register(&claim, operation())
        .await
        .unwrap();
    claim
}

async fn finish_initial(store: Arc<dyn HandoffStore>, claim: &WorkerClaim) {
    let external = ExternalInbox::new(store, id(), producer());
    let receipt = external
        .accept(
            &operation().id,
            DeliveryId::new("watch-established").unwrap(),
            JournalToolResult::new(
                operation().call.id,
                operation().call.name,
                PersistedToolStatus::Success,
                "watch established".to_owned(),
                Vec::new(),
            ),
        )
        .await
        .unwrap();
    external.apply_result(claim, &receipt).await.unwrap();
}

async fn independently_bound_store() -> (
    Arc<MemoryJournalStore>,
    WorkerClaim,
    SubscriptionInbox,
    SubscriptionInbox,
) {
    let store = Arc::new(MemoryJournalStore::default());
    let claim = seed(store.clone()).await;
    let old = SubscriptionInbox::new(store.clone(), id(), producer(), binding(1));
    old.establish(&claim, registration(), UnixMillis::new(0)).await.unwrap();
    let second = SubscriptionId::new("independently-rotated-watch").unwrap();
    old.establish(
        &claim,
        SubscriptionRegistration {
            id: second.clone(),
            operation: operation().id,
            generation: generation(1),
            expires_at: UnixMillis::new(1000),
        },
        UnixMillis::new(0),
    )
    .await
    .unwrap();
    finish_initial(store.clone(), &claim).await;
    old.activate(&claim, &subscription(), UnixMillis::new(0)).await.unwrap();
    old.activate(&claim, &second, UnixMillis::new(0)).await.unwrap();
    let mut progress = event(1, "first binding progress");
    progress.kind = SubscriptionEventKind::Progress;
    old.accept(progress, UnixMillis::new(1)).await.unwrap();
    old.accept(event(2, "first binding observation"), UnixMillis::new(1))
        .await
        .unwrap();
    let new = SubscriptionInbox::new(store.clone(), id(), producer(), binding(2));
    new.renew(
        &claim,
        &second,
        generation(1),
        generation(2),
        UnixMillis::new(2000),
        UnixMillis::new(2),
    )
    .await
    .unwrap();
    new.accept(
        SubscriptionEvent {
            subscription: second,
            generation: generation(2),
            position: ProducerPosition::new(1).unwrap(),
            delivery: DeliveryId::new("rotated-watch-delivery-1").unwrap(),
            kind: SubscriptionEventKind::Trigger,
            text: "second binding observation".to_owned(),
        },
        UnixMillis::new(3),
    )
    .await
    .unwrap();
    let applied = new
        .apply_ready(&claim, SubscriptionDrainLimit::new(1).unwrap(), UnixMillis::new(3))
        .await
        .unwrap();
    assert_eq!(applied.applied.len(), 1);
    assert_eq!(applied.applied[0].event.text, "second binding observation");
    assert_eq!(old.pending().await.unwrap().len(), 2);
    (store, claim, old, new)
}

#[test]
fn bound_subscription_apply_names_an_event_version_unreadable_by_pre307() {
    block_on(async {
        let (store, _, old, _) = independently_bound_store().await;
        let load = JournalStore::load(store.as_ref(), &id(), LoadBounds::default())
            .await
            .unwrap();
        let event: serde_json::Value = serde_json::from_slice(load.events.last().unwrap()).unwrap();
        assert_eq!(event["type"], "subscription_changed");
        assert!(
            event["v"].as_u64().unwrap() > PRE307_MAX_EVENT_VERSION,
            "a newly valid bound-generation Apply must advertise an unsupported reader version"
        );
        let first = Journal::open(store.clone(), id()).await.unwrap().state().clone();
        let reopened = Journal::open(store.clone(), id()).await.unwrap();
        assert_eq!(reopened.state(), &first);
        assert_eq!(old.pending().await.unwrap().len(), 2);
        assert_eq!(
            JournalStore::load(store.as_ref(), &id(), LoadBounds::default())
                .await
                .unwrap(),
            load
        );
    });
}

#[test]
fn subscription_minimum_reader_survives_checkpoint_reopen_and_further_drain() {
    block_on(async {
        let (store, claim, old, new) = independently_bound_store().await;
        for remaining in [2_usize, 1, 0] {
            let before = Journal::open(store.clone(), id()).await.unwrap().state().clone();
            Journal::open(store.clone(), id())
                .await
                .unwrap()
                .snapshot()
                .await
                .unwrap();
            let load = JournalStore::load(store.as_ref(), &id(), LoadBounds::default())
                .await
                .unwrap();
            let snapshot: serde_json::Value = serde_json::from_slice(load.snapshot.as_deref().unwrap()).unwrap();
            assert!(
                snapshot["v"].as_u64().unwrap() > PRE307_MAX_SNAPSHOT_VERSION,
                "checkpointing must preserve the semantic minimum reader requirement"
            );
            assert!(load.events.is_empty());
            let reopened = Journal::open(store.clone(), id()).await.unwrap();
            assert_eq!(reopened.state(), &before);
            assert_eq!(old.pending().await.unwrap().len(), remaining);
            if remaining > 0 {
                assert_eq!(
                    old.apply_ready(&claim, SubscriptionDrainLimit::new(1).unwrap(), UnixMillis::new(4))
                        .await
                        .unwrap()
                        .applied
                        .len(),
                    1
                );
            }
        }
        assert!(
            old.apply_ready(&claim, SubscriptionDrainLimit::new(8).unwrap(), UnixMillis::new(4))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        assert!(
            new.apply_ready(&claim, SubscriptionDrainLimit::new(8).unwrap(), UnixMillis::new(4))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        let journal = Journal::open(store, id()).await.unwrap();
        assert_eq!(
            journal
                .state()
                .open_turn()
                .unwrap()
                .checkpoint()
                .execution
                .external_observations
                .iter()
                .map(|entry| entry.observation.text.as_str())
                .collect::<Vec<_>>(),
            vec!["second binding observation", "first binding observation"]
        );
        assert!(journal.state().inputs().is_empty());
        assert!(journal.state().open_turn().unwrap().ambiguous_calls().next().is_none());
    });
}
