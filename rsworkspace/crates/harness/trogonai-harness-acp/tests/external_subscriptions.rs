#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Subscription lifecycle through admitted host capabilities and durable journals.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::external_subscriptions::SubscriptionInbox;
use trogonai_harness_agent::external_subscription::{
    MAX_SUBSCRIPTION_EVENT_BYTES, MAX_SUBSCRIPTION_EVENTS, MAX_SUBSCRIPTION_REORDER, ProducerGeneration,
    ProducerPosition, RemoteCleanup, SubscriptionDrainLimit, SubscriptionError, SubscriptionEvent,
    SubscriptionEventKind, SubscriptionGeneration, SubscriptionId, SubscriptionRegistration, SubscriptionStatus,
};
use trogonai_harness_agent::external_work::{DeliveryId, ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress, JournalToolResult};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::{ContentHash, PersistedToolStatus, ToolCall, ToolCallId, ToolName, UnixMillis};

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

async fn active(store: Arc<dyn HandoffStore>) -> (WorkerClaim, SubscriptionInbox) {
    let claim = seed(store.clone()).await;
    let inbox = SubscriptionInbox::new(store.clone(), id(), producer(), binding(1));
    inbox
        .establish(&claim, registration(), UnixMillis::new(0))
        .await
        .expect("persist host-owned establishment before callback intake");
    finish_initial(store, &claim).await;
    inbox
        .activate(&claim, &subscription(), UnixMillis::new(0))
        .await
        .expect("activate only the settled initial operation");
    (claim, inbox)
}

fn limit(value: usize) -> SubscriptionDrainLimit {
    SubscriptionDrainLimit::new(value).unwrap()
}

#[test]
fn establishment_requires_the_registered_operation_and_its_applied_initial_result() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let claim = seed(store.clone()).await;
        let inbox = SubscriptionInbox::new(store.clone(), id(), producer(), binding(1));
        let mut forged = registration();
        forged.operation = ExternalOperationId::new("callback-invented-operation").unwrap();
        assert_eq!(
            inbox.establish(&claim, forged, UnixMillis::new(0)).await,
            Err(SubscriptionError::Unknown)
        );
        inbox
            .establish(&claim, registration(), UnixMillis::new(0))
            .await
            .expect("retain pending establishment");
        assert_eq!(
            inbox.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::PendingEstablishment
        );
        assert_eq!(
            inbox.activate(&claim, &subscription(), UnixMillis::new(0)).await,
            Err(SubscriptionError::Invalid)
        );
        assert_eq!(
            inbox.accept(event(1, "premature"), UnixMillis::new(0)).await,
            Err(SubscriptionError::Invalid)
        );
        finish_initial(store, &claim).await;
        inbox
            .activate(&claim, &subscription(), UnixMillis::new(0))
            .await
            .unwrap();
        assert_eq!(
            inbox.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::Active
        );
    });
}

#[test]
fn exact_delivery_retry_does_not_collapse_distinct_identical_events_or_become_user_input() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, inbox) = active(store.clone()).await;
        let first = inbox.accept(event(1, "same text"), UnixMillis::new(1)).await.unwrap();
        assert_eq!(
            inbox.accept(event(1, "same text"), UnixMillis::new(2)).await.unwrap(),
            first
        );
        assert_eq!(
            inbox.accept(event(1, "changed bytes"), UnixMillis::new(2)).await,
            Err(SubscriptionError::Conflict)
        );
        let second = inbox.accept(event(2, "same text"), UnixMillis::new(2)).await.unwrap();
        assert_ne!(first.arrival, second.arrival);
        let journal = Journal::open(store.clone(), id()).await.unwrap();
        assert!(
            journal.state().inputs().is_empty(),
            "external data cannot be unrestricted prompts"
        );
        assert!(journal.state().pending_external_results().next().is_none());
        drop(journal);
        let drain = inbox.apply_ready(&claim, limit(1), UnixMillis::new(2)).await.unwrap();
        assert_eq!(drain.applied, vec![first.clone()]);
        assert_eq!(drain.deferred, 1);
        let drain = inbox.apply_ready(&claim, limit(1), UnixMillis::new(2)).await.unwrap();
        assert_eq!(drain.applied, vec![second]);
        assert_eq!(drain.deferred, 0);
        assert!(
            inbox
                .apply_ready(&claim, limit(1), UnixMillis::new(2))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        assert_eq!(
            inbox.accept(event(1, "same text"), UnixMillis::new(2)).await.unwrap(),
            first
        );
    });
}

#[test]
fn final_before_a_gap_retains_producer_order_and_a_terminal_tombstone() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, inbox) = active(store).await;
        let mut terminal = event(3, "watch complete");
        terminal.kind = SubscriptionEventKind::Final;
        let last = inbox.accept(terminal.clone(), UnixMillis::new(1)).await.unwrap();
        assert!(
            inbox
                .apply_ready(&claim, limit(8), UnixMillis::new(1))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        let second = inbox.accept(event(2, "second"), UnixMillis::new(1)).await.unwrap();
        let first = inbox.accept(event(1, "first"), UnixMillis::new(1)).await.unwrap();
        let drain = inbox.apply_ready(&claim, limit(8), UnixMillis::new(1)).await.unwrap();
        assert_eq!(drain.applied, vec![first, second, last.clone()]);
        assert_eq!(
            inbox.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::Final
        );
        assert_eq!(inbox.accept(terminal, UnixMillis::new(2)).await.unwrap(), last);
        assert_eq!(
            inbox.accept(event(4, "late"), UnixMillis::new(2)).await,
            Err(SubscriptionError::Closed)
        );
        assert_eq!(
            inbox
                .renew(
                    &claim,
                    &subscription(),
                    generation(1),
                    generation(2),
                    UnixMillis::new(2000),
                    UnixMillis::new(2)
                )
                .await,
            Err(SubscriptionError::Closed)
        );
        inbox.cancel(&claim, &subscription()).await.unwrap();
        assert_eq!(
            inbox.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::Final
        );
    });
}

#[test]
fn local_cancellation_discards_deferred_work_but_retains_exact_retries_and_remote_uncertainty() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, inbox) = active(store.clone()).await;
        let accepted = inbox
            .accept(event(1, "deferred before cancel"), UnixMillis::new(1))
            .await
            .unwrap();
        inbox.cancel(&claim, &subscription()).await.unwrap();
        let state = inbox.inspect(&subscription()).await.unwrap();
        assert_eq!(state.status, SubscriptionStatus::LocallyRevoked);
        assert_eq!(state.remote_cleanup, RemoteCleanup::Requested);
        assert!(inbox.pending().await.unwrap().is_empty());
        assert!(
            inbox
                .apply_ready(&claim, limit(8), UnixMillis::new(2))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        assert_eq!(
            inbox
                .accept(event(1, "deferred before cancel"), UnixMillis::new(2))
                .await
                .unwrap(),
            accepted
        );
        let mut final_event = event(2, "late remote final");
        final_event.kind = SubscriptionEventKind::Final;
        assert_eq!(
            inbox.accept(final_event, UnixMillis::new(2)).await,
            Err(SubscriptionError::Closed)
        );
        assert_eq!(
            inbox
                .renew(
                    &claim,
                    &subscription(),
                    generation(1),
                    generation(2),
                    UnixMillis::new(2000),
                    UnixMillis::new(2)
                )
                .await,
            Err(SubscriptionError::Closed)
        );
        inbox.confirm_remote_closed(&claim, &subscription()).await.unwrap();
        drop(inbox);
        let restored = SubscriptionInbox::new(store, id(), producer(), binding(1));
        let state = restored.inspect(&subscription()).await.unwrap();
        assert_eq!(state.status, SubscriptionStatus::LocallyRevoked);
        assert_eq!(state.remote_cleanup, RemoteCleanup::Confirmed);
        assert_eq!(
            restored.accept(event(3, "cannot revive"), UnixMillis::new(2)).await,
            Err(SubscriptionError::Closed)
        );
    });
}

#[test]
fn renewal_rotates_both_generations_and_expiry_cannot_be_reversed_by_delayed_callbacks() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, old) = active(store.clone()).await;
        old.accept(event(1, "old pending data"), UnixMillis::new(1))
            .await
            .unwrap();
        let rotated = SubscriptionInbox::new(store, id(), producer(), binding(2));
        rotated
            .renew(
                &claim,
                &subscription(),
                generation(1),
                generation(2),
                UnixMillis::new(2000),
                UnixMillis::new(2),
            )
            .await
            .unwrap();
        assert_eq!(
            old.accept(event(2, "stale credential"), UnixMillis::new(2)).await,
            Err(SubscriptionError::StaleGeneration)
        );
        assert_eq!(
            rotated.accept(event(2, "stale lifecycle"), UnixMillis::new(2)).await,
            Err(SubscriptionError::StaleGeneration)
        );
        assert!(rotated.pending().await.unwrap().is_empty());
        let mut current = event(1, "current generation");
        current.generation = generation(2);
        current.delivery = DeliveryId::new("new-generation-event").unwrap();
        rotated.accept(current, UnixMillis::new(3)).await.unwrap();
        assert_eq!(
            rotated.inspect(&subscription()).await.unwrap().producer_generation,
            binding(2)
        );
        rotated.expire(&subscription(), UnixMillis::new(2000)).await.unwrap();
        let state = rotated.inspect(&subscription()).await.unwrap();
        assert_eq!(state.status, SubscriptionStatus::Expired);
        assert_eq!(state.remote_cleanup, RemoteCleanup::Requested);
        assert!(rotated.pending().await.unwrap().is_empty());
        assert_eq!(
            rotated
                .renew(
                    &claim,
                    &subscription(),
                    generation(2),
                    generation(3),
                    UnixMillis::new(3000),
                    UnixMillis::new(2001)
                )
                .await,
            Err(SubscriptionError::Closed)
        );
    });
}

#[test]
fn bounded_reorder_and_retention_refuse_new_work_without_evicting_receipts() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, inbox) = active(store.clone()).await;
        let mut terminal_operation = operation();
        terminal_operation.id = ExternalOperationId::new("independent-terminal-operation").unwrap();
        terminal_operation.call.id = ToolCallId::new("independent-terminal-call").unwrap();
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![terminal_operation.call.clone()]))
            .await
            .unwrap();
        drop(journal);
        let external = ExternalInbox::new(store.clone(), id(), producer());
        external.register(&claim, terminal_operation.clone()).await.unwrap();
        assert_eq!(
            inbox
                .accept(event(MAX_SUBSCRIPTION_REORDER + 2, "too far ahead"), UnixMillis::new(1))
                .await,
            Err(SubscriptionError::OutOfOrder)
        );
        assert_eq!(
            inbox
                .accept(
                    event(1, &"x".repeat(MAX_SUBSCRIPTION_EVENT_BYTES + 1)),
                    UnixMillis::new(1)
                )
                .await,
            Err(SubscriptionError::Capacity)
        );
        let first = inbox
            .accept(event(1, "first retained"), UnixMillis::new(1))
            .await
            .unwrap();
        for position in 2..=MAX_SUBSCRIPTION_EVENTS as u64 {
            inbox
                .accept(event(position, "bounded pending"), UnixMillis::new(1))
                .await
                .unwrap();
        }
        assert_eq!(inbox.pending().await.unwrap().len(), MAX_SUBSCRIPTION_EVENTS);
        assert_eq!(
            inbox
                .accept(event(MAX_SUBSCRIPTION_EVENTS as u64 + 1, "excess"), UnixMillis::new(1))
                .await,
            Err(SubscriptionError::Capacity)
        );
        assert_eq!(
            inbox
                .accept(event(1, "first retained"), UnixMillis::new(2))
                .await
                .unwrap(),
            first
        );
        let terminal = external
            .accept(
                &terminal_operation.id,
                DeliveryId::new("terminal-under-subscription-pressure").unwrap(),
                JournalToolResult::new(
                    terminal_operation.call.id,
                    terminal_operation.call.name,
                    PersistedToolStatus::Success,
                    "terminal completion survives noisy subscription".to_owned(),
                    Vec::new(),
                ),
            )
            .await
            .expect("subscription capacity cannot consume terminal result capacity");
        external.apply_result(&claim, &terminal).await.unwrap();
        let journal = Journal::open(store, id()).await.unwrap();
        assert!(journal.state().open_turn().unwrap().ambiguous_calls().next().is_none());
    });
}

#[test]
fn a_lost_acceptance_ack_reopens_with_one_receipt_and_never_with_a_user_prompt() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (_, inbox) = active(store.clone()).await;
        store.fail_next_append_after_write();
        assert!(
            inbox
                .accept(event(1, "written before lost reply"), UnixMillis::new(1))
                .await
                .is_err()
        );
        drop(inbox);
        let restored = SubscriptionInbox::new(store.clone(), id(), producer(), binding(1));
        let accepted = restored
            .accept(event(1, "written before lost reply"), UnixMillis::new(2))
            .await
            .unwrap();
        assert_eq!(restored.pending().await.unwrap(), vec![accepted]);
        let mut journal = Journal::open(store.clone(), id()).await.unwrap();
        assert!(journal.state().inputs().is_empty());
        journal.snapshot().await.unwrap();
        drop(journal);
        assert_eq!(
            SubscriptionInbox::new(store, id(), producer(), binding(1))
                .pending()
                .await
                .unwrap()
                .len(),
            1
        );
    });
}

#[test]
fn foreign_scope_producer_and_stale_claim_cannot_mutate_subscription_work() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let (claim, inbox) = active(store.clone()).await;
        let alien = SubscriptionInbox::new(
            store.clone(),
            JournalId::new("other-session").unwrap(),
            producer(),
            binding(1),
        );
        assert_eq!(
            alien.accept(event(1, "cross-session"), UnixMillis::new(1)).await,
            Err(SubscriptionError::Unknown)
        );
        let alien = SubscriptionInbox::new(
            store.clone(),
            id(),
            ProducerId::new("other-producer").unwrap(),
            binding(1),
        );
        assert_eq!(
            alien.accept(event(1, "cross-producer"), UnixMillis::new(1)).await,
            Err(SubscriptionError::Unknown)
        );
        let accepted = inbox
            .accept(event(1, "retained under takeover"), UnixMillis::new(1))
            .await
            .unwrap();
        let successor = store.claim(request("successor", Some(claim.epoch()))).await.unwrap();
        assert!(matches!(
            inbox.cancel(&claim, &subscription()).await,
            Err(SubscriptionError::Authority(_))
        ));
        assert!(matches!(
            inbox.apply_ready(&claim, limit(8), UnixMillis::new(1)).await,
            Err(SubscriptionError::Authority(_))
        ));
        assert_eq!(
            inbox
                .apply_ready(&successor, limit(8), UnixMillis::new(1))
                .await
                .unwrap()
                .applied,
            vec![accepted]
        );
    });
}

#[cfg(unix)]
#[path = "support/subscription_native_restart.rs"]
mod native_restart_tests;

#[test]
fn independently_rotated_subscription_bindings_drain_only_their_own_ordered_data() {
    block_on(async {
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
        assert_eq!(
            old.inspect(&subscription()).await.unwrap().status,
            SubscriptionStatus::PendingEstablishment
        );
        assert_eq!(
            old.inspect(&second).await.unwrap().status,
            SubscriptionStatus::PendingEstablishment
        );
        finish_initial(store.clone(), &claim).await;
        old.activate(&claim, &subscription(), UnixMillis::new(0)).await.unwrap();
        old.activate(&claim, &second, UnixMillis::new(0)).await.unwrap();

        let mut progress_event = event(1, "first binding progress");
        progress_event.kind = SubscriptionEventKind::Progress;
        let trigger_event = event(2, "first binding observation");
        let first_progress = old.accept(progress_event.clone(), UnixMillis::new(1)).await.unwrap();
        let first_trigger = old.accept(trigger_event.clone(), UnixMillis::new(1)).await.unwrap();

        let rotated = SubscriptionInbox::new(store.clone(), id(), producer(), binding(2));
        rotated
            .renew(
                &claim,
                &second,
                generation(1),
                generation(2),
                UnixMillis::new(2000),
                UnixMillis::new(2),
            )
            .await
            .unwrap();
        let current_event = SubscriptionEvent {
            subscription: second.clone(),
            generation: generation(2),
            position: ProducerPosition::new(1).unwrap(),
            delivery: DeliveryId::new("rotated-watch-delivery-1").unwrap(),
            kind: SubscriptionEventKind::Trigger,
            text: "second binding observation".to_owned(),
        };
        let current = rotated.accept(current_event.clone(), UnixMillis::new(3)).await.unwrap();
        let first_state = old.inspect(&subscription()).await.unwrap();
        assert_eq!(first_state.producer_generation, binding(1));
        assert_eq!(first_state.registration.generation, generation(1));
        assert_eq!(first_state.status, SubscriptionStatus::Active);
        let second_state = rotated.inspect(&second).await.unwrap();
        assert_eq!(second_state.producer_generation, binding(2));
        assert_eq!(second_state.registration.generation, generation(2));
        assert_eq!(second_state.status, SubscriptionStatus::Active);
        assert_eq!(
            old.pending().await.unwrap(),
            vec![first_progress.clone(), first_trigger.clone(), current.clone()]
        );
        assert_eq!(
            old.accept(trigger_event.clone(), UnixMillis::new(3)).await.unwrap(),
            first_trigger
        );
        assert_eq!(
            rotated.accept(current_event.clone(), UnixMillis::new(3)).await.unwrap(),
            current
        );
        assert_eq!(
            old.accept(current_event.clone(), UnixMillis::new(3)).await,
            Err(SubscriptionError::StaleGeneration)
        );
        assert_eq!(
            rotated.accept(trigger_event.clone(), UnixMillis::new(3)).await,
            Err(SubscriptionError::StaleGeneration)
        );
        assert_eq!(store.check(&claim), Ok(()));
        let journal = Journal::open(store.clone(), id()).await.unwrap();
        assert!(journal.state().open_turn().unwrap().ambiguous_calls().next().is_none());
        assert!(journal.state().inputs().is_empty());
        drop(journal);

        assert_eq!(
            rotated.apply_ready(&claim, limit(8), UnixMillis::new(3)).await,
            Ok(trogonai_harness_agent::external_subscription::SubscriptionDrain {
                applied: vec![current.clone()],
                deferred: 2,
            }),
            "a bound generation must not be poisoned by another still-valid generation"
        );
        assert_eq!(
            old.pending().await.unwrap(),
            vec![first_progress.clone(), first_trigger.clone()]
        );
        assert_eq!(
            old.apply_ready(&claim, limit(8), UnixMillis::new(3)).await,
            Ok(trogonai_harness_agent::external_subscription::SubscriptionDrain {
                applied: vec![first_progress.clone(), first_trigger.clone()],
                deferred: 0,
            })
        );
        assert!(old.pending().await.unwrap().is_empty());
        assert!(rotated.pending().await.unwrap().is_empty());
        assert_eq!(
            old.accept(progress_event, UnixMillis::new(4)).await.unwrap(),
            first_progress
        );
        assert_eq!(
            old.accept(trigger_event, UnixMillis::new(4)).await.unwrap(),
            first_trigger
        );
        assert_eq!(
            rotated.accept(current_event, UnixMillis::new(4)).await.unwrap(),
            current
        );
        assert!(
            old.apply_ready(&claim, limit(8), UnixMillis::new(4))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        assert!(
            rotated
                .apply_ready(&claim, limit(8), UnixMillis::new(4))
                .await
                .unwrap()
                .applied
                .is_empty()
        );
        let journal = Journal::open(store, id()).await.unwrap();
        assert!(journal.state().inputs().is_empty());
        let observations = &journal
            .state()
            .open_turn()
            .unwrap()
            .checkpoint()
            .execution
            .external_observations;
        assert_eq!(
            observations
                .iter()
                .map(|entry| entry.observation.text.as_str())
                .collect::<Vec<_>>(),
            vec!["second binding observation", "first binding observation"]
        );
    });
}
