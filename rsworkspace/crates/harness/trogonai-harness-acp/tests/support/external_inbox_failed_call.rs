//! A host tool that fails after registering leaves no recorded result, so the
//! next progress alone answers its call. Only the journal's dispatch evidence
//! then says whether remote work may exist.

use super::unavailable_confirmation_tests::UndecidedStore;
use super::*;
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_host::journal::JournalStoreError;
use trogonai_harness_types::{PersistedToolResult, ToolExecutionStep};

fn failed_call_progress() -> JournalEvent {
    let mut progress = progress();
    let call = operation().call;
    let failure = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Failure,
        "the host tool failed",
    );
    progress
        .checkpoint
        .execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![failure]));
    JournalEvent::TurnProgress(Box::new(progress))
}

struct Service {
    dispatched: AtomicUsize,
    loses_the_reply: bool,
}

impl Service {
    const fn new(loses_the_reply: bool) -> Self {
        Self {
            dispatched: AtomicUsize::new(0),
            loses_the_reply,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl ExternalTransport for Service {
    fn producer(&self) -> &ProducerId {
        static PRODUCER: std::sync::OnceLock<ProducerId> = std::sync::OnceLock::new();
        PRODUCER.get_or_init(producer)
    }

    async fn dispatch(&self, registered: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.dispatched.fetch_add(1, Ordering::SeqCst);
        if self.loses_the_reply {
            return Err(ExternalTransportError::Indeterminate);
        }
        Ok(ExternalAcceptance {
            producer: producer(),
            operation: registered.id.clone(),
            request_digest: registered.request_digest,
            id: ExternalAcceptanceId::new("accepted-build").expect("acceptance identity"),
        })
    }

    async fn lookup(&self, _: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        Ok(ExternalLookup::Absent)
    }
}

async fn reopened(store: &Arc<MemoryJournalStore>) -> Journal {
    Journal::open(store.clone(), journal_id()).await.expect("open journal")
}

#[test]
fn progress_that_answers_a_registered_but_unsent_call_closes_its_operation() {
    block_on(async {
        let (store, owner) = seeded().await;
        let mut session = reopened(&store).await;
        let inbox = ExternalInbox::new(store.clone(), journal_id(), producer());
        inbox.register(&owner, operation()).await.expect("register operation");

        session
            .append_merging_inputs(failed_call_progress())
            .await
            .expect("a failed call that sent nothing must not end the turn");

        let journal = reopened(&store).await;
        assert!(journal.state().external_operations()[0].is_closed());
        let service = Service::new(false);
        assert_eq!(
            inbox.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Invalid),
            "an answered call can no longer be sent"
        );
        assert_eq!(service.dispatched.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn progress_that_answers_a_call_reconciled_as_absent_closes_its_operation() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let service = Service::new(true);
        inbox
            .dispatch(&owner, &operation().id, &service)
            .await
            .expect("record the lost reply");
        assert_eq!(
            inbox.reconcile(&owner, &operation().id, &service).await,
            Ok(DispatchState::ReconciledAbsent)
        );

        let mut journal = reopened(&store).await;
        journal
            .append(failed_call_progress())
            .await
            .expect("absent remote work does not hold the call open");
        assert!(journal.state().external_operations()[0].is_closed());
    });
}

#[test]
fn progress_cannot_answer_a_call_whose_remote_work_may_exist() {
    for loses_the_reply in [false, true] {
        block_on(async {
            let (store, owner, inbox) = registered().await;
            inbox
                .dispatch(&owner, &operation().id, &Service::new(loses_the_reply))
                .await
                .expect("dispatch operation");

            let mut journal = reopened(&store).await;
            assert_eq!(
                journal.append(failed_call_progress()).await,
                Err(JournalError::Invalid),
                "remote work must be reconciled, not dropped"
            );
            assert!(!reopened(&store).await.state().external_operations()[0].is_closed());
        });
    }
}

#[test]
fn progress_cannot_answer_a_call_over_its_unapplied_external_result() {
    block_on(async {
        let (store, _owner, inbox) = registered().await;
        inbox
            .accept(&operation().id, delivery(), completion("build passed"))
            .await
            .expect("accept result");

        let mut journal = reopened(&store).await;
        assert_eq!(
            journal.append(failed_call_progress()).await,
            Err(JournalError::Invalid),
            "an accepted result must be applied, not dropped"
        );
        assert_eq!(inbox.pending().await.expect("pending results").len(), 1);
    });
}

#[test]
fn a_dispatch_overtaken_by_the_progress_that_answers_its_call_sends_nothing() {
    block_on(async {
        let (memory, owner, inbox) = registered().await;
        let mut session = reopened(&memory).await;
        let progress = Box::pin(async move {
            session
                .append_merging_inputs(failed_call_progress())
                .await
                .expect("the progress lands while the dispatch is still unrecorded");
        });
        let store = UndecidedStore::overtaken(memory.clone(), progress);
        let service = Service::new(false);

        assert_eq!(
            ExternalInbox::new(store, journal_id(), producer())
                .dispatch(&owner, &operation().id, &service)
                .await,
            Err(ExternalWorkError::Journal(JournalError::Store(
                JournalStoreError::ConflictingAppend
            ))),
            "the dispatch read the operation as open, so only its write can find it closed"
        );
        assert_eq!(service.dispatched.load(Ordering::SeqCst), 0);
        assert!(reopened(&memory).await.state().external_operations()[0].is_closed());
        assert_eq!(
            inbox.dispatch(&owner, &operation().id, &service).await,
            Err(ExternalWorkError::Invalid),
            "asking again finds the answered call"
        );
        assert_eq!(service.dispatched.load(Ordering::SeqCst), 0);
    });
}

/// Sends while the session, which last read the operation as unsent, answers its call.
struct AnsweredMidSend {
    service: Service,
    session: Mutex<Option<Journal>>,
    answer: Mutex<Option<JournalError>>,
}

#[async_trait::async_trait(?Send)]
impl ExternalTransport for AnsweredMidSend {
    fn producer(&self) -> &ProducerId {
        self.service.producer()
    }

    async fn dispatch(&self, registered: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        let mut session = self.session.lock().expect("session").take().expect("one dispatch");
        let answer = session.append_merging_inputs(failed_call_progress()).await.err();
        *self.answer.lock().expect("answer") = answer;
        self.service.dispatch(registered).await
    }

    async fn lookup(&self, registered: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        self.service.lookup(registered).await
    }
}

#[test]
fn progress_overtaken_by_a_dispatch_cannot_drop_the_work_being_sent() {
    block_on(async {
        let (store, owner, inbox) = registered().await;
        let transport = AnsweredMidSend {
            service: Service::new(false),
            session: Mutex::new(Some(reopened(&store).await)),
            answer: Mutex::new(None),
        };

        assert!(matches!(
            inbox.dispatch(&owner, &operation().id, &transport).await,
            Ok(DispatchState::Accepted(_))
        ));
        assert_eq!(
            *transport.answer.lock().expect("answer"),
            Some(JournalError::Invalid),
            "the progress must see the recorded attempt, not the state it last read"
        );
        assert_eq!(transport.service.dispatched.load(Ordering::SeqCst), 1);
        assert!(!reopened(&store).await.state().external_operations()[0].is_closed());
    });
}
