use super::*;
use futures_util::future::{Either, select};
use trogonai_harness_acp::worker_scheduler::{SchedulerBounds, WorkerScheduler};
use trogonai_harness_host::clock::Timer as _;
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdmin, ScopeAdminError, ScopeChange, ScopeChangeId, ScopeDisposition, ScopeGeneration,
};

async fn change(
    fixture: &Fixture,
    name: &str,
    expected: u64,
    disposition: ScopeDisposition,
) -> Result<trogonai_harness_host::scope_lifecycle::ScopeChangeReceipt, ScopeAdminError> {
    ScopeAdmin::new(fixture.store(), fixture.binding.journal.clone())
        .change(ScopeChange {
            id: ScopeChangeId::new(name).unwrap(),
            expected: ScopeGeneration::new(expected).unwrap(),
            disposition,
        })
        .await
}

#[test]
fn a_backend_without_the_scope_read_contract_cannot_default_to_active_runtime_admission() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("unknown-policy-backend").await;
        let backend = Arc::new(FaultStore::new(fixture.store()));
        assert_eq!(
            backend.scope_status(&fixture.binding.journal).await,
            Err(HandoffError::Unsupported)
        );
        let adapter = PortableWorkerHost::new(
            fixture.profile("fresh-host"),
            fixture.binding.clone(),
            HostScopeState::Active,
            fixture.request("missing-scope-capability", None),
            backend,
            fixture.factory.clone(),
        );
        assert!(
            adapter.reopen().await.is_err(),
            "an unknown backend must not assume active host policy"
        );
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
    });
}

#[test]
fn a_host_stop_during_fresh_runtime_open_refuses_late_claim_publication() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("stop-during-open").await;
        let gate = Rc::new(GatedFactory {
            inner: fixture.factory.clone(),
            entered: Cell::new(false),
            released: Cell::new(false),
        });
        let adapter = PortableWorkerHost::new(
            fixture.profile("late-host"),
            fixture.binding.clone(),
            HostScopeState::Active,
            fixture.request("late-worker", None),
            fixture.store(),
            gate.clone(),
        );
        let mut opening = Box::pin(adapter.reopen());
        assert!(
            opening
                .as_mut()
                .poll(&mut Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        assert!(gate.entered.get());
        change(&fixture, "stop-opening", 1, ScopeDisposition::Stopped)
            .await
            .unwrap();
        gate.released.set(true);
        assert!(matches!(
            opening
                .as_mut()
                .poll(&mut Context::from_waker(std::task::Waker::noop())),
            Poll::Ready(Err(HostAdapterError::Stopped))
        ));
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(
            fixture
                .store()
                .scope_status(&fixture.binding.journal)
                .await
                .unwrap()
                .disposition,
            ScopeDisposition::Stopped
        );
    });
}

#[test]
fn stopped_policy_survives_fresh_adapter_and_scheduler_defaulting_to_live_active() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("accepted-before-host-stop").await;
        change(&fixture, "host-stop", 1, ScopeDisposition::Stopped)
            .await
            .expect("host stop must be durable independently of adapter resources");
        fixture.enqueue("late-callback-while-stopped").await;
        let adapter = Rc::new(fixture.adapter(
            fixture.profile("fresh-host"),
            fixture.request("fresh-after-stop", None),
            HostScopeState::Active,
        ));
        assert!(matches!(adapter.reopen().await, Err(HostAdapterError::Stopped)));
        assert_eq!(fixture.factory.opens.get(), 0);
        let scheduler = WorkerScheduler::new(SchedulerBounds {
            registered_scopes: std::num::NonZeroUsize::new(1).unwrap(),
            ready_scopes: std::num::NonZeroUsize::new(1).unwrap(),
            hint_bytes: std::num::NonZeroUsize::new(256).unwrap(),
            active_workers: std::num::NonZeroUsize::new(1).unwrap(),
        });
        let scope = scheduler
            .register(fixture.binding.clone(), fixture.store(), adapter)
            .unwrap();
        scheduler
            .notify(&scope, JournalInputId::new("late-callback-while-stopped").unwrap())
            .unwrap();
        scheduler.rescan().await.unwrap();
        assert!(
            !matches!(scheduler.next().await, Ok(Some(_))),
            "reconstructed scheduler cannot activate a durably stopped scope"
        );
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 2);
    });
}

#[test]
fn closed_policy_is_final_after_host_reconstruction_and_cannot_be_resumed_by_admin_retry() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("kept-under-close").await;
        change(&fixture, "host-close", 1, ScopeDisposition::Closed)
            .await
            .unwrap();
        assert_eq!(
            change(&fixture, "resume-closed", 2, ScopeDisposition::Active).await,
            Err(ScopeAdminError::Closed)
        );
        let fresh = fixture.adapter(
            fixture.profile("new-host"),
            fixture.request("after-close", None),
            HostScopeState::Active,
        );
        assert!(matches!(fresh.reopen().await, Err(HostAdapterError::Closed)));
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
    });
}

#[test]
fn stop_fences_an_existing_real_worker_and_explicit_resume_requires_a_new_invocation() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("real-host-work").await;
        fixture.factory.model.hold.store(true, Ordering::SeqCst);
        let adapter = fixture.adapter(
            fixture.profile("host"),
            fixture.request("running-worker", None),
            HostScopeState::Active,
        );
        let worker = adapter.reopen().await.unwrap();
        let original = worker.claim_receipt().clone();
        let mut task = worker.run().await.unwrap();
        let waker = futures_util::task::noop_waker_ref();
        assert!(task.as_mut().poll(&mut Context::from_waker(waker)).is_pending());
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        change(&fixture, "stop-running", 1, ScopeDisposition::Stopped)
            .await
            .unwrap();
        // The native store looks for a stop on a timer, so the worker has to be woken to see one.
        let deadline = BlockingTimer.sleep(Duration::from_secs(10));
        let fenced = match select(task, deadline).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => panic!("a recorded stop never fenced the running worker"),
        };
        assert!(matches!(fenced, Err(WorkerError::Handoff(HandoffError::Fenced))));
        drop(worker);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.factory.model.live_streams.load(Ordering::SeqCst), 0);
        change(&fixture, "explicit-resume", 2, ScopeDisposition::Active)
            .await
            .unwrap();
        assert_eq!(fixture.store().check(&original), Err(HandoffError::Fenced));
        assert!(
            adapter.reopen().await.is_err(),
            "same invocation cannot regain execution after host resume"
        );
        fixture.factory.model.hold.store(false, Ordering::SeqCst);
        let fresh = fixture.adapter(
            fixture.profile("host"),
            fixture.request("new-after-resume", Some(original.epoch())),
            HostScopeState::Active,
        );
        run(fresh.reopen().await.unwrap()).await;
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn stop_preserves_already_dispatched_external_identity_and_late_exact_result_receipts() {
    block_on(async {
        let fixture = Fixture::new().await;
        let service = LostReplyRemote(RemoteService {
            producer: ProducerId::new("host-owned-remote-service").unwrap(),
            dispatches: AtomicUsize::new(0),
        });
        let operation = RegisteredOperation {
            id: ExternalOperationId::new("scope-retained-operation").unwrap(),
            call: ToolCall::local(
                ToolCallId::new("scope-remote-call").unwrap(),
                ToolName::new("remote_status").unwrap(),
                "{}".into(),
            ),
            request_digest: ContentHash::of(b"admitted scope effect"),
        };
        let saved: serde_json::Value = serde_json::from_str(include_str!(
            "../../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
        ))
        .unwrap();
        let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &saved["plain"]["events"][0]["data"],
        )
        .unwrap();
        let mut journal = Journal::open(fixture.store(), fixture.binding.journal.clone())
            .await
            .unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed: Vec::new(),
                model: None,
                turn_id: None,
            })))
            .await
            .unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![operation.call.clone()]))
            .await
            .unwrap();
        drop(journal);
        let (_, original) = fixture.source().await;
        let inbox = ExternalInbox::new(
            fixture.store(),
            fixture.binding.journal.clone(),
            service.0.producer.clone(),
        );
        inbox.register(&original, operation.clone()).await.unwrap();
        let dispatched = inbox.dispatch(&original, &operation.id, &service).await.unwrap();
        assert!(matches!(dispatched, DispatchState::Indeterminate));
        assert_eq!(service.0.dispatches.load(Ordering::SeqCst), 1);
        change(&fixture, "stop-after-effect", 1, ScopeDisposition::Stopped)
            .await
            .unwrap();
        assert_eq!(inbox.dispatch_status(&operation.id).await.unwrap(), dispatched);
        assert!(inbox.dispatch(&original, &operation.id, &service).await.is_err());
        let result = JournalToolResult::new(
            operation.call.id.clone(),
            operation.call.name.clone(),
            PersistedToolStatus::Success,
            "remote effect completed while host stopped".into(),
            Vec::new(),
        );
        let delivery = DeliveryId::new("scope-late-terminal").unwrap();
        let accepted = inbox
            .accept(&operation.id, delivery.clone(), result.clone())
            .await
            .unwrap();
        assert_eq!(inbox.accept(&operation.id, delivery, result).await.unwrap(), accepted);
        assert!(inbox.apply_result(&original, &accepted).await.is_err());
        drop(inbox);
        let fresh = ExternalInbox::new(
            fixture.store(),
            fixture.binding.journal.clone(),
            service.0.producer.clone(),
        );
        assert_eq!(fresh.pending().await.unwrap()[0].receipt, accepted);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        change(&fixture, "resume-after-effect", 2, ScopeDisposition::Active)
            .await
            .unwrap();
        assert_eq!(fixture.store().check(&original), Err(HandoffError::Fenced));
        let successor = fixture
            .store()
            .claim(fixture.request("scope-effect-successor", Some(original.epoch())))
            .await
            .unwrap();
        fresh.apply_result(&successor, &accepted).await.unwrap();
        assert_eq!(
            fresh.dispatch_status(&operation.id).await.unwrap(),
            DispatchState::Completed
        );
        assert_eq!(
            service.0.dispatches.load(Ordering::SeqCst),
            1,
            "host stop cannot erase or redispatch an already sent effect"
        );
    });
}

struct LostReplyRemote(RemoteService);

#[async_trait(?Send)]
impl ExternalTransport for LostReplyRemote {
    fn producer(&self) -> &ProducerId {
        &self.0.producer
    }
    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.0.dispatch(operation).await?;
        Err(ExternalTransportError::Indeterminate)
    }
    async fn lookup(&self, operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        self.0.lookup(operation).await
    }
}
