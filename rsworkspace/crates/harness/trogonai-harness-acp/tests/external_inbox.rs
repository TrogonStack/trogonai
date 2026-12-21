#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! External completion intake through the public journal and claimed host seam.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DeliveryId, DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId,
    ExternalTransport, ExternalTransportError, ExternalWorkError, MAX_EXTERNAL_OPERATIONS, MAX_EXTERNAL_RESULT_BYTES,
    MAX_EXTERNAL_RETAINED_BYTES, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress, JournalToolResult};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::{ContentHash, PersistedToolStatus, ToolCall, ToolCallId, ToolName, UnixMillis};

fn journal_id() -> JournalId {
    JournalId::new("external-session").expect("journal identity")
}

fn producer() -> ProducerId {
    ProducerId::new("admitted-build-service").expect("producer identity")
}

fn delivery() -> DeliveryId {
    DeliveryId::new("build-completion").expect("delivery identity")
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("build-operation").expect("operation identity"),
        call: ToolCall::local(
            ToolCallId::new("call-build").expect("call identity"),
            ToolName::new("build_status").expect("tool identity"),
            "{\"build\":\"requested-build\"}".to_owned(),
        ),
        request_digest: ContentHash::of(b"admitted read-only build status request"),
    }
}

fn completion(output: &str) -> JournalToolResult {
    let operation = operation();
    JournalToolResult::new(
        operation.call.id,
        operation.call.name,
        PersistedToolStatus::Success,
        output.to_owned(),
        Vec::new(),
    )
}

fn progress() -> JournalProgress {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .expect("portable journal fixture");
    JournalProgress {
        checkpoint: trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &fixture["plain"]["events"][0]["data"],
        )
        .expect("checkpoint fixture"),
        placed: Vec::new(),
        model: None,
        turn_id: None,
    }
}

async fn claim(store: &MemoryJournalStore, worker: &str, predecessor: Option<JournalEpoch>) -> WorkerClaim {
    store
        .claim(ClaimRequest {
            journal_id: journal_id(),
            worker: WorkerId::new(worker).expect("worker identity"),
            predecessor,
            deadline: UnixMillis::new(1000),
            recovery_limit: RecoveryLimit::new(4).expect("bounded recovery"),
        })
        .await
        .expect("worker claim")
}

async fn seeded() -> (Arc<MemoryJournalStore>, WorkerClaim) {
    let store = Arc::new(MemoryJournalStore::default());
    let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
    journal
        .append(JournalEvent::TurnProgress(Box::new(progress())))
        .await
        .expect("persist original authority");
    journal
        .append(JournalEvent::ToolIntent(vec![operation().call]))
        .await
        .expect("persist admitted tool intent");
    let owner = claim(store.as_ref(), "registering-worker", None).await;
    (store, owner)
}

#[test]
fn an_external_completion_reopens_as_a_distinct_input_and_applies_only_under_a_fresh_claim() {
    block_on(async {
        let (store, owner) = seeded().await;
        let original = Journal::open(store.clone(), journal_id())
            .await
            .expect("read admitted state");
        let captured = original.state().open_turn().expect("open turn").checkpoint().clone();
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        inbox
            .register(&owner, operation())
            .await
            .expect("register the exact recorded tool intent");
        drop(original);
        drop(inbox);

        let intake = ExternalInbox::new(store.clone(), journal_id(), producer());
        let accepted = intake
            .accept(&operation().id, delivery(), completion("build passed"))
            .await
            .expect("durably accept while no execution owner is retained");
        let retry = intake
            .accept(&operation().id, delivery(), completion("build passed"))
            .await
            .expect("acknowledge exact redelivery");
        assert_eq!(retry, accepted, "redelivery must retain its first receipt");
        assert_eq!(
            intake
                .accept(&operation().id, delivery(), completion("different result"))
                .await,
            Err(ExternalWorkError::Conflict),
            "changed bytes under a delivery identity cannot replace accepted input"
        );
        drop(intake);

        let restored = ExternalInbox::new(store.clone(), journal_id(), producer());
        let pending = restored.pending().await.expect("reconstruct durable inbox");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt, accepted);
        assert_eq!(pending[0].result.output, "build passed");
        let journal = Journal::open(store.clone(), journal_id())
            .await
            .expect("reopen native portable state");
        assert!(
            journal.state().inputs().is_empty(),
            "a tool completion is not a user follow-up"
        );
        assert_eq!(journal.state().open_turn().expect("open turn").checkpoint(), &captured);

        let next = claim(store.as_ref(), "resuming-worker", Some(owner.epoch())).await;
        assert!(restored.apply_result(&owner, &accepted).await.is_err());
        restored
            .apply_result(&next, &accepted)
            .await
            .expect("apply the result under current host authority");
        restored
            .apply_result(&next, &accepted)
            .await
            .expect("an exact application retry does not repeat work");
        assert!(restored.pending().await.expect("read pending inputs").is_empty());
        let journal = Journal::open(store, journal_id()).await.expect("reopen applied state");
        let open = journal.state().open_turn().expect("retained interrupted turn");
        assert_eq!(open.checkpoint().authority, captured.authority);
        assert!(open.ambiguous_calls().next().is_none());
        let resumed = open.resume_checkpoint();
        let step = resumed.execution.tool_steps.last().expect("recorded result");
        assert_eq!(step.tool_calls, vec![operation().call]);
        assert_eq!(step.tool_results.len(), 1);
        assert_eq!(step.tool_results[0].output, "build passed");
    });
}

#[test]
fn an_external_callback_cannot_create_an_operation_from_its_locator() {
    block_on(async {
        let (store, _) = seeded().await;
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        assert_eq!(
            inbox
                .accept(&operation().id, delivery(), completion("unregistered result"))
                .await,
            Err(ExternalWorkError::UnknownOperation)
        );
        let journal = Journal::open(store, journal_id()).await.expect("read journal");
        assert!(journal.state().inputs().is_empty());
        assert_eq!(
            journal
                .state()
                .open_turn()
                .expect("open turn")
                .ambiguous_calls()
                .count(),
            1
        );
    });
}

#[derive(Clone, Copy)]
enum RemoteMode {
    Accept,
    LoseReply,
    PauseBeforeAccept,
    LoseAcceptanceReceipt,
}

struct RemoteService {
    producer: ProducerId,
    store: Arc<MemoryJournalStore>,
    mode: Mutex<RemoteMode>,
    effects: Mutex<HashMap<ExternalOperationId, RegisteredOperation>>,
    sent: Mutex<Vec<RegisteredOperation>>,
    lookups: AtomicUsize,
    lookup_override: Mutex<Option<ExternalLookup>>,
}

impl RemoteService {
    fn new(store: Arc<MemoryJournalStore>, mode: RemoteMode) -> Self {
        Self {
            producer: producer(),
            store,
            mode: Mutex::new(mode),
            effects: Mutex::default(),
            sent: Mutex::default(),
            lookups: AtomicUsize::new(0),
            lookup_override: Mutex::default(),
        }
    }

    fn acceptance(&self, operation: &RegisteredOperation) -> ExternalAcceptance {
        ExternalAcceptance {
            producer: self.producer.clone(),
            operation: operation.id.clone(),
            request_digest: operation.request_digest,
            id: ExternalAcceptanceId::new("service-acceptance").expect("service receipt identity"),
        }
    }

    fn effects(&self) -> usize {
        self.effects.lock().expect("effect table").len()
    }

    fn attempts(&self) -> usize {
        self.sent.lock().expect("request table").len()
    }
}

#[async_trait::async_trait(?Send)]
impl ExternalTransport for RemoteService {
    fn producer(&self) -> &ProducerId {
        &self.producer
    }

    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.sent.lock().expect("request table").push(operation.clone());
        let mode = *self.mode.lock().expect("remote mode");
        if matches!(mode, RemoteMode::PauseBeforeAccept) {
            return std::future::pending().await;
        }
        {
            let mut effects = self.effects.lock().expect("effect table");
            if let Some(existing) = effects.get(&operation.id) {
                if existing != operation {
                    return Err(ExternalTransportError::Conflict);
                }
            } else {
                effects.insert(operation.id.clone(), operation.clone());
            }
        }
        if matches!(mode, RemoteMode::LoseReply) {
            return Err(ExternalTransportError::Indeterminate);
        }
        if matches!(mode, RemoteMode::LoseAcceptanceReceipt) {
            self.store.fail_next_append_after_write();
        }
        Ok(self.acceptance(operation))
    }

    async fn lookup(&self, operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if let Some(reply) = self.lookup_override.lock().expect("lookup reply").clone() {
            return Ok(reply);
        }
        match self.effects.lock().expect("effect table").get(&operation.id) {
            Some(existing) if existing == operation => Ok(ExternalLookup::Accepted(self.acceptance(operation))),
            Some(_) => Err(ExternalTransportError::Conflict),
            None => Ok(ExternalLookup::Absent),
        }
    }
}

async fn registered() -> (Arc<MemoryJournalStore>, WorkerClaim, ExternalInbox) {
    let (store, owner) = seeded().await;
    let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
    inbox.register(&owner, operation()).await.expect("register operation");
    (store, owner, inbox)
}

#[test]
fn a_lost_remote_reply_requires_lookup_of_the_original_operation_without_resending() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let service = RemoteService::new(store.clone(), RemoteMode::LoseReply);
        assert_eq!(
            inbox.dispatch_status(&operation().id).await.expect("prepared state"),
            DispatchState::Prepared
        );
        assert_eq!(
            inbox
                .dispatch(&owner, &operation().id, &service)
                .await
                .expect("retain uncertain outcome"),
            DispatchState::Indeterminate
        );
        assert_eq!(service.effects(), 1);
        assert_eq!(service.attempts(), 1);
        drop(inbox);
        let reopened = ExternalInbox::new(store.clone(), journal_id(), producer());
        assert_eq!(
            reopened
                .dispatch_status(&operation().id)
                .await
                .expect("restore dispatch state"),
            DispatchState::Indeterminate
        );
        assert_eq!(
            reopened.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::NeedsReconciliation)
        );
        assert_eq!(service.attempts(), 1, "an uncertain request must not be resent");
        let next = claim(store.as_ref(), "reconciliation-worker", Some(owner.epoch())).await;
        assert!(reopened.reconcile(&owner, &operation().id, &service).await.is_err());
        assert_eq!(
            service.lookups.load(Ordering::SeqCst),
            0,
            "stale claims must not contact the service"
        );
        assert_eq!(
            reopened
                .reconcile(&next, &operation().id, &service)
                .await
                .expect("recover existing effect"),
            DispatchState::Accepted(service.acceptance(&operation()))
        );
        assert_eq!(
            reopened
                .dispatch(&next, &operation().id, &service)
                .await
                .expect("return retained acceptance"),
            DispatchState::Accepted(service.acceptance(&operation()))
        );
        assert_eq!(service.attempts(), 1);
        assert_eq!(service.effects(), 1);
        assert_eq!(service.sent.lock().expect("requests")[0], operation());
    });
}

#[test]
fn a_dropped_dispatch_future_retains_attempted_state_until_absence_is_proven() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let service = RemoteService::new(store.clone(), RemoteMode::PauseBeforeAccept);
        let op = operation();
        let mut dispatch = Box::pin(inbox.dispatch(&owner, &op.id, &service));
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(dispatch.as_mut().poll(&mut context), Poll::Pending));
        assert_eq!(service.attempts(), 1);
        assert_eq!(service.effects(), 0);
        drop(dispatch);
        let reopened = ExternalInbox::new(store.clone(), journal_id(), producer());
        assert_eq!(
            reopened.dispatch_status(&op.id).await.expect("durable attempt"),
            DispatchState::Attempted
        );
        assert_eq!(
            reopened.dispatch(&owner, &op.id, &service).await,
            Err(ExternalWorkError::NeedsReconciliation)
        );
        assert_eq!(
            reopened
                .reconcile(&owner, &op.id, &service)
                .await
                .expect("service proves absence"),
            DispatchState::ReconciledAbsent
        );
        *service.mode.lock().expect("remote mode") = RemoteMode::Accept;
        assert_eq!(
            reopened
                .dispatch(&owner, &op.id, &service)
                .await
                .expect("explicit original-identity retry"),
            DispatchState::Accepted(service.acceptance(&op))
        );
        assert_eq!(service.effects(), 1);
        let sent = service.sent.lock().expect("requests");
        assert_eq!(sent.as_slice(), &[op.clone(), op]);
    });
}

#[test]
fn an_unacknowledged_attempt_never_reaches_transport_and_an_unacknowledged_acceptance_is_not_resent() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let service = RemoteService::new(store.clone(), RemoteMode::LoseAcceptanceReceipt);
        store.fail_next_append_after_write();
        assert!(matches!(
            inbox.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        assert_eq!(
            service.attempts(),
            0,
            "dispatch attempt must be acknowledged before I/O"
        );
        assert_eq!(
            inbox
                .dispatch_status(&operation().id)
                .await
                .expect("recover persisted attempt"),
            DispatchState::Attempted
        );
        assert_eq!(
            inbox
                .reconcile(&owner, &operation().id, &service)
                .await
                .expect("prove no effect"),
            DispatchState::ReconciledAbsent
        );
        assert!(matches!(
            inbox.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        assert_eq!(service.effects(), 1);
        assert_eq!(service.attempts(), 1);
        assert_eq!(
            inbox
                .dispatch(&owner, &operation().id, &service)
                .await
                .expect("recover durable acceptance"),
            DispatchState::Accepted(service.acceptance(&operation()))
        );
        assert_eq!(service.attempts(), 1);
    });
}

#[test]
fn reconciliation_cannot_accept_a_receipt_for_another_request_digest_or_producer() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let service = RemoteService::new(store, RemoteMode::LoseReply);
        assert_eq!(
            inbox
                .dispatch(&owner, &operation().id, &service)
                .await
                .expect("uncertain dispatch"),
            DispatchState::Indeterminate
        );
        let mut forged = service.acceptance(&operation());
        forged.request_digest = ContentHash::of(b"a different admitted request");
        *service.lookup_override.lock().expect("lookup reply") = Some(ExternalLookup::Accepted(forged));
        assert_eq!(
            inbox.reconcile(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Invalid)
        );
        let mut forged = service.acceptance(&operation());
        forged.producer = ProducerId::new("unregistered-service").expect("producer identity");
        *service.lookup_override.lock().expect("lookup reply") = Some(ExternalLookup::Accepted(forged));
        assert_eq!(
            inbox.reconcile(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Invalid)
        );
        *service.lookup_override.lock().expect("lookup reply") = Some(ExternalLookup::Unknown);
        assert_eq!(
            inbox
                .reconcile(&owner, &operation().id, &service)
                .await
                .expect("retain uncertainty"),
            DispatchState::Indeterminate
        );
        assert_eq!(
            inbox.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::NeedsReconciliation)
        );
        assert_eq!(service.effects(), 1);
        assert_eq!(service.attempts(), 1);
    });
}

#[test]
fn another_producer_and_changed_registration_cannot_take_over_an_admitted_call() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let other = ExternalInbox::new(
            store.clone(),
            journal_id(),
            ProducerId::new("another-service").expect("producer identity"),
        );
        assert_eq!(
            other
                .accept(&operation().id, delivery(), completion("build passed"))
                .await,
            Err(ExternalWorkError::UnknownOperation)
        );
        assert_eq!(
            other.register(&owner, operation()).await,
            Err(ExternalWorkError::Conflict)
        );
        let mut changed = operation();
        changed.request_digest = ContentHash::of(b"changed request");
        assert_eq!(inbox.register(&owner, changed).await, Err(ExternalWorkError::Conflict));
        let mut changed = operation();
        changed.call.arguments_json = "{\"build\":\"different-build\"}".to_owned();
        assert_eq!(inbox.register(&owner, changed).await, Err(ExternalWorkError::Conflict));
        let journal = Journal::open(store, journal_id())
            .await
            .expect("read exact registration");
        assert_eq!(journal.state().external_operations().len(), 1);
        assert_eq!(journal.state().external_operations()[0].registration(), &operation());
    });
}

#[test]
fn lost_intake_and_application_acknowledgements_recover_the_original_receipt_once() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        store.fail_next_append();
        assert!(matches!(
            inbox
                .accept(&operation().id, delivery(), completion("build passed"))
                .await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        assert!(inbox.pending().await.expect("no acknowledged result").is_empty());
        store.fail_next_append_after_write();
        assert!(matches!(
            inbox
                .accept(&operation().id, delivery(), completion("build passed"))
                .await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        let accepted = inbox
            .accept(&operation().id, delivery(), completion("build passed"))
            .await
            .expect("recover accepted identity");
        assert_eq!(inbox.pending().await.expect("pending result").len(), 1);
        store.fail_next_append_after_write();
        assert!(matches!(
            inbox.apply_result(&owner, &accepted).await,
            Err(ExternalWorkError::Indeterminate(_))
        ));
        inbox
            .apply_result(&owner, &accepted)
            .await
            .expect("recover applied identity");
        assert!(inbox.pending().await.expect("result consumed once").is_empty());
        assert_eq!(
            inbox
                .accept(&operation().id, delivery(), completion("build passed"))
                .await
                .expect("original receipt after apply"),
            accepted
        );
        let journal = Journal::open(store.clone(), journal_id())
            .await
            .expect("read applied journal");
        assert_eq!(
            journal
                .state()
                .open_turn()
                .expect("open turn")
                .resume_checkpoint()
                .execution
                .tool_steps
                .last()
                .expect("result step")
                .tool_results
                .len(),
            1
        );
        assert_eq!(
            inbox
                .dispatch_status(&operation().id)
                .await
                .expect("terminal dispatch evidence"),
            DispatchState::Completed
        );
    });
}

#[test]
fn accepted_receipts_survive_turn_close_and_snapshot_while_new_delivery_ids_do_not_duplicate_a_result() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let accepted = inbox
            .accept(&operation().id, delivery(), completion("equal text"))
            .await
            .expect("first result");
        assert_eq!(
            inbox
                .accept(
                    &operation().id,
                    DeliveryId::new("different-delivery").expect("delivery identity"),
                    completion("equal text")
                )
                .await,
            Err(ExternalWorkError::Conflict)
        );
        inbox.apply_result(&owner, &accepted).await.expect("apply result");
        let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
        journal
            .append(JournalEvent::TurnProgressCleared)
            .await
            .expect("close original turn");
        journal.snapshot().await.expect("snapshot receipts");
        let reopened = ExternalInbox::new(store, journal_id(), producer());
        assert_eq!(
            reopened
                .accept(&operation().id, delivery(), completion("equal text"))
                .await
                .expect("retained exact receipt"),
            accepted
        );
        assert!(reopened.pending().await.expect("no revived completion").is_empty());
    });
}

fn numbered_operation(number: usize) -> RegisteredOperation {
    let mut operation = operation();
    operation.id = ExternalOperationId::new(format!("operation-{number}")).expect("operation identity");
    operation.call.id = ToolCallId::new(format!("call-{number}")).expect("call identity");
    operation
}

#[test]
fn equal_text_for_distinct_operations_is_retained_as_distinct_deliveries() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let another = numbered_operation(1);
        let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
        journal
            .append(JournalEvent::ToolIntent(vec![another.call.clone()]))
            .await
            .expect("record second admitted intent");
        inbox
            .register(&owner, another.clone())
            .await
            .expect("register second operation");
        inbox
            .accept(&operation().id, delivery(), completion("equal text"))
            .await
            .expect("first event");
        let another_result = JournalToolResult::new(
            another.call.id,
            another.call.name,
            PersistedToolStatus::Success,
            "equal text".to_owned(),
            Vec::new(),
        );
        inbox
            .accept(
                &another.id,
                DeliveryId::new("second-delivery").expect("delivery identity"),
                another_result,
            )
            .await
            .expect("legitimate equal event");
        assert_eq!(inbox.pending().await.expect("separate events").len(), 2);
    });
}

#[test]
fn external_intake_rebases_a_retained_writer_but_applied_execution_state_requires_reopen() {
    block_on(async {
        let (store, owner) = seeded().await;
        let mut held = Journal::open(store.clone(), journal_id())
            .await
            .expect("retained worker journal");
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        inbox.register(&owner, operation()).await.expect("register operation");
        held.merge_inputs().await.expect("registration intake is mergeable");
        let accepted = inbox
            .accept(&operation().id, delivery(), completion("build passed"))
            .await
            .expect("accept result");
        held.merge_inputs().await.expect("callback intake is mergeable");
        assert_eq!(held.state().pending_external_results().count(), 1);
        assert_eq!(
            held.state()
                .open_turn()
                .expect("unchanged execution")
                .ambiguous_calls()
                .count(),
            1
        );
        inbox
            .apply_result(&owner, &accepted)
            .await
            .expect("explicit claimed application");
        assert!(
            held.merge_inputs().await.is_err(),
            "a different execution writer cannot be merged as mere intake"
        );
        assert!(held.is_poisoned());
    });
}

#[test]
fn payload_and_retained_operation_bounds_refuse_new_work_without_evicting_receipts() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        assert_eq!(
            inbox
                .accept(
                    &operation().id,
                    delivery(),
                    completion(&"x".repeat(MAX_EXTERNAL_RESULT_BYTES + 1))
                )
                .await,
            Err(ExternalWorkError::TooLarge)
        );
        assert!(inbox.pending().await.expect("oversized result refused").is_empty());
        for number in 1..=MAX_EXTERNAL_OPERATIONS {
            let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
            journal
                .append(JournalEvent::TurnProgressCleared)
                .await
                .expect("close previous intent");
            journal
                .append(JournalEvent::TurnProgress(Box::new(progress())))
                .await
                .expect("record captured next work");
            let op = numbered_operation(number);
            journal
                .append(JournalEvent::ToolIntent(vec![op.call.clone()]))
                .await
                .expect("record admitted intent");
            let registered = inbox.register(&owner, op).await;
            if number == MAX_EXTERNAL_OPERATIONS {
                assert_eq!(registered, Err(ExternalWorkError::TooLarge));
            } else {
                registered.expect("within retained operation bound");
            }
        }
        let journal = Journal::open(store, journal_id()).await.expect("read retained state");
        assert_eq!(journal.state().external_operations().len(), MAX_EXTERNAL_OPERATIONS);
        assert_eq!(journal.state().external_operations()[0].registration(), &operation());
    });
}

#[test]
fn the_combined_retained_byte_bound_preserves_existing_exact_retries() {
    block_on(async {
        let (store, owner) = seeded().await;
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        let count = MAX_EXTERNAL_RETAINED_BYTES / MAX_EXTERNAL_RESULT_BYTES + 1;
        let operations: Vec<_> = (0..count).map(numbered_operation).collect();
        let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
        journal
            .append(JournalEvent::ToolIntent(
                operations.iter().map(|op| op.call.clone()).collect(),
            ))
            .await
            .expect("record independent intents");
        for op in &operations {
            inbox
                .register(&owner, op.clone())
                .await
                .expect("register bounded operation");
        }
        let mut receipts = Vec::new();
        let mut refused = false;
        for op in &operations {
            let result = JournalToolResult::new(
                op.call.id.clone(),
                op.call.name.clone(),
                PersistedToolStatus::Success,
                "x".repeat(MAX_EXTERNAL_RESULT_BYTES),
                Vec::new(),
            );
            match inbox.accept(&op.id, delivery(), result).await {
                Ok(receipt) => receipts.push(receipt),
                Err(ExternalWorkError::TooLarge) => {
                    refused = true;
                    break;
                }
                error => panic!("unexpected bounded intake outcome: {error:?}"),
            }
        }
        assert!(
            refused,
            "serialized aggregate state must be bounded independently of each result"
        );
        assert!(!receipts.is_empty());
        assert_eq!(
            inbox.pending().await.expect("retained result count").len(),
            receipts.len()
        );
        let first = &operations[0];
        let result = JournalToolResult::new(
            first.call.id.clone(),
            first.call.name.clone(),
            PersistedToolStatus::Success,
            "x".repeat(MAX_EXTERNAL_RESULT_BYTES),
            Vec::new(),
        );
        assert_eq!(
            inbox
                .accept(&first.id, delivery(), result)
                .await
                .expect("retry at full capacity"),
            receipts[0]
        );
    });
}

#[test]
fn snapshot_tail_reopen_preserves_external_receipts_and_refuses_foreign_or_future_data() {
    block_on(async {
        for future in [false, true] {
            let (store, _, inbox) = registered().await;
            let accepted = inbox
                .accept(&operation().id, delivery(), completion("build passed"))
                .await
                .expect("accept completion");
            let mut journal = Journal::open(store.clone(), journal_id()).await.expect("open journal");
            journal.snapshot().await.expect("snapshot external state");
            journal
                .append(JournalEvent::InputAccepted(
                    trogonai_harness_agent::portable_journal::JournalInput {
                        id: trogonai_harness_agent::portable_journal::JournalInputId::new("after-snapshot")
                            .expect("input identity"),
                        operation: None,
                        kind: trogonai_harness_agent::portable_journal::InputKind::FollowUp,
                        text: "queued after snapshot".to_owned(),
                    },
                ))
                .await
                .expect("append a real snapshot tail");
            let mut with_tail = Journal::open(store.clone(), journal_id())
                .await
                .expect("reopen snapshot and tail");
            assert_eq!(with_tail.state().pending_inputs().count(), 1);
            assert_eq!(with_tail.state().pending_external_results().count(), 1);
            assert_eq!(
                inbox
                    .accept(&operation().id, delivery(), completion("build passed"))
                    .await
                    .expect("receipt after snapshot"),
                accepted
            );
            with_tail
                .snapshot()
                .await
                .expect("capture a current complete snapshot before corrupting it");
            let load = store
                .load(&journal_id(), LoadBounds::default())
                .await
                .expect("load opaque snapshot");
            let mut snapshot: Value =
                serde_json::from_slice(load.snapshot.as_ref().expect("snapshot bytes")).expect("snapshot JSON");
            if future {
                snapshot["v"] = serde_json::json!(99);
            } else {
                snapshot["external"][0]["result"]["receipt"]["operation"] = serde_json::json!("another-operation");
            }
            store
                .checkpoint(
                    &journal_id(),
                    load.cursor,
                    &serde_json::to_vec(&snapshot).expect("snapshot encoding"),
                )
                .await
                .expect("write opaque malformed snapshot");
            assert!(
                Journal::open(store, journal_id()).await.is_err(),
                "kernel must validate host-returned snapshot bytes"
            );
        }
    });
}

#[test]
fn altered_intent_and_closed_unconsumed_operations_cannot_admit_completion() {
    block_on(async {
        let (store, owner) = seeded().await;
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        let mut changed = operation();
        changed.call.arguments_json = "{\"build\":\"substituted-build\"}".to_owned();
        assert_eq!(inbox.register(&owner, changed).await, Err(ExternalWorkError::Invalid));
        let journal = Journal::open(store.clone(), journal_id())
            .await
            .expect("read unchanged intent");
        assert!(journal.state().external_operations().is_empty());
        inbox
            .register(&owner, operation())
            .await
            .expect("register exact intent");
        let mut journal = Journal::open(store.clone(), journal_id())
            .await
            .expect("open registered state");
        journal
            .append(JournalEvent::TurnProgressCleared)
            .await
            .expect("close the original turn");
        inbox
            .register(&owner, operation())
            .await
            .expect("exact registration retry retains its closed state");
        assert_eq!(
            inbox
                .accept(&operation().id, delivery(), completion("late completion"))
                .await,
            Err(ExternalWorkError::Invalid)
        );
        assert!(inbox.pending().await.expect("no revived input").is_empty());
    });
}

#[cfg(unix)]
#[path = "support/external_inbox_native_contention.rs"]
mod native_contention_tests;

#[path = "support/external_inbox_unavailable_confirmation.rs"]
mod unavailable_confirmation_tests;

#[path = "support/external_inbox_failed_call.rs"]
mod failed_call_tests;
