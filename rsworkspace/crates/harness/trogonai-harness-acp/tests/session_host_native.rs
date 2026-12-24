#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Shared session ownership across native worker teardown and callback process loss.

#![cfg(unix)]

#[path = "support/external_worker_e1_host.rs"]
mod host;
#[path = "support/external_worker_e1_process.rs"]
mod process;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_acp::durable_event_replay::ReplayLimit;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::session_host::{SessionCompletion, SessionHost};
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{SchedulerBounds, WorkerActivationSource, WorkerBinding};
use trogonai_harness_agent::external_work::{DispatchState, ExternalReceipt};
use trogonai_harness_agent::portable_journal::{Journal, JournalInputId};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::JournalEpoch;
use trogonai_harness_host::memory::{FixedClock, OfflineTransport};
use trogonai_harness_host_native::durable_journal::DurableJournalStore;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, UnixMillis};

type Host = SessionHost<OfflineTransport>;

#[test]
#[ignore = "subprocess-only independent durable service"]
fn controlled_service_process() {
    process::service_helper();
}

#[test]
#[ignore = "subprocess-only worker-free callback intake"]
fn callback_acceptor_process() {
    process::callback_helper();
}

struct Model {
    calls: bool,
    requests: Mutex<Vec<ProviderRequest>>,
}
impl Model {
    fn new(calls: bool) -> Arc<Self> {
        Arc::new(Self {
            calls,
            requests: Mutex::default(),
        })
    }
}
#[async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let mut events = Vec::new();
        let calls = if self.calls {
            let call = process::operation().call;
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
            vec![call]
        } else {
            events.push(Ok(StreamEvent::Content("done".into())));
            vec![]
        };
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: (!self.calls).then(|| "done".into()),
            tool_calls: calls,
            finish_reason: Some(if self.calls {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }),
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("offline/model").unwrap()])
    }
}
struct Live(Arc<AtomicUsize>);
impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
struct Effect {
    spec: ToolSpec,
    calls: AtomicUsize,
    live: Arc<AtomicUsize>,
    accepted: AtomicUsize,
    binding: Mutex<Option<(ExternalInbox, WorkerClaim, process::Transport)>>,
}
impl Effect {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: process::operation().call.name,
                description: "Record through the admitted independent service".into(),
                input_schema: json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
            live: Arc::new(AtomicUsize::new(0)),
            accepted: AtomicUsize::new(0),
            binding: Mutex::default(),
        })
    }
}
#[async_trait(?Send)]
impl Tool for Effect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn call(&self, args: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        assert_eq!(args, json!({"value":"original"}));
        assert_eq!(context.call_id, process::operation().call.id);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.live.fetch_add(1, Ordering::SeqCst);
        let _live = Live(self.live.clone());
        let (inbox, claim, transport) = self
            .binding
            .lock()
            .unwrap()
            .clone()
            .expect("host-bound confirmed worker");
        inbox
            .register(&claim, process::operation())
            .await
            .expect("actual durable model tool intent exists before dispatch");
        assert!(matches!(
            inbox
                .dispatch(&claim, &process::operation().id, &transport)
                .await
                .unwrap(),
            DispatchState::Accepted(_)
        ));
        self.accepted.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

struct Source {
    store: Arc<DurableJournalStore>,
    model: Arc<Model>,
    effect: Arc<Effect>,
    transport: process::Transport,
    predecessor: Cell<Option<JournalEpoch>>,
    stale: Option<WorkerClaim>,
    expected: Option<ExternalReceipt>,
    activations: Cell<usize>,
    last_claim: RefCell<Option<WorkerClaim>>,
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Source {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        let activation = self.activations.get() + 1;
        self.activations.set(activation);
        let request = ClaimRequest {
            journal_id: binding.journal.clone(),
            worker: WorkerId::new(format!(
                "native-host-{}-{activation}",
                if self.model.calls { "original" } else { "successor" }
            ))?,
            predecessor: self.predecessor.get(),
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::new(4)?,
        };
        let claim = self.store.claim(request.clone()).await?;
        let inbox = ExternalInbox::new(self.store.clone(), binding.journal.clone(), process::producer());
        if let Some(expected) = &self.expected {
            let stale = self.stale.as_ref().expect("predecessor execution receipt");
            assert_eq!(self.store.check(stale), Err(HandoffError::Fenced));
            assert!(inbox.apply_result(stale, expected).await.is_err());
            let pending = inbox.pending().await.expect("worker-free accepted result");
            assert_eq!(pending.len(), 1);
            assert_eq!(&pending[0].receipt, expected);
            assert_eq!(pending[0].result, process::completion(process::RESULT));
            inbox
                .apply_result(&claim, expected)
                .await
                .expect("fresh claimed application");
            inbox
                .apply_result(&claim, expected)
                .await
                .expect("exact application retry");
            assert!(inbox.pending().await.expect("consumed result").is_empty());
        }
        let runtime = host::observing_runtime(
            self.model.clone(),
            Arc::new(FixedClock::new()),
            11,
            trogonai_harness_tooling::Registry::new()
                .with(self.effect.clone())
                .unwrap(),
        )
        .await
        .map_err(WorkerError::Admission)?;
        assert_eq!(runtime.id(), &binding.session, "same canonical session on reopen");
        let worker = WorkerSession::claim(runtime, self.store.clone(), request).await?;
        assert_eq!(worker.claim_receipt(), &claim);
        if self.model.calls {
            *self.effect.binding.lock().unwrap() = Some((inbox, claim.clone(), self.transport.clone()));
        }
        self.predecessor.set(Some(claim.epoch()));
        self.last_claim.replace(Some(claim));
        Ok(worker)
    }
}

fn bounds() -> SchedulerBounds {
    SchedulerBounds {
        registered_scopes: NonZeroUsize::MIN,
        ready_scopes: NonZeroUsize::MIN,
        hint_bytes: NonZeroUsize::new(256).unwrap(),
        active_workers: NonZeroUsize::MIN,
    }
}

fn wait<T>(future: impl Future<Output = T>) -> T {
    let mut future = Box::pin(future);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match future
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
        {
            Poll::Ready(result) => return result,
            Poll::Pending => {
                assert!(Instant::now() < end, "original native journey completion bound");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

fn drive_until_dispatched(service: &mut Host, effect: &Effect) {
    let mut drive = Box::pin(service.drive_next());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            drive
                .as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref(),))
                .is_pending(),
            "original external operation remains pending",
        );
        if effect.accepted.load(Ordering::SeqCst) == 1 {
            return;
        }
        assert!(Instant::now() < end, "admitted actual effect wait bound");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_recreated_session_host_continues_one_original_result_after_worker_free_callback_loss() {
    block_on(async {
        let mut fixture = process::Fixture::new();
        let store = fixture.store();
        let effect = Effect::new();
        let original_model = Model::new(true);
        let establishing = host::observing_runtime(
            original_model.clone(),
            Arc::new(FixedClock::new()),
            11,
            trogonai_harness_tooling::Registry::new().with(effect.clone()).unwrap(),
        )
        .await
        .unwrap();
        let binding = WorkerBinding {
            session: establishing.id().clone(),
            journal: process::journal_id(),
        };
        drop(establishing);
        let source = Rc::new(Source {
            store: store.clone(),
            model: original_model.clone(),
            effect: effect.clone(),
            transport: fixture.transport(),
            predecessor: Cell::new(None),
            stale: None,
            expected: None,
            activations: Cell::new(0),
            last_claim: RefCell::new(None),
        });
        let mut service = Host::new(bounds());
        let client = service
            .register(binding.clone(), store.clone(), source.clone())
            .expect("native durable session registration");
        assert_eq!(source.activations.get(), 0);
        let accepted = client
            .enqueue(
                JournalInputId::new("actual-user-input").unwrap(),
                "record the original value",
                &[],
            )
            .await
            .expect("durably accepted original prompt");
        assert!(accepted.scheduling.is_ok());
        drive_until_dispatched(&mut service, &effect);
        let original_claim = source.last_claim.borrow().clone().unwrap();
        assert_eq!(service.stats().active_workers, 1);
        assert_eq!(effect.live.load(Ordering::SeqCst), 1);
        drop(client);
        assert_eq!(
            service.stats().active_workers,
            1,
            "client drop retains the worker permit"
        );
        assert_eq!(
            effect.live.load(Ordering::SeqCst),
            1,
            "cancelled drive poll retains tool future"
        );
        assert_eq!(original_model.requests.lock().unwrap().len(), 1);
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        let journal = Journal::open(store.clone(), process::journal_id()).await.unwrap();
        assert_eq!(
            journal
                .state()
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .cloned()
                .collect::<Vec<_>>(),
            vec![process::operation().call]
        );
        assert_eq!(
            journal.state().external_operations()[0].registration(),
            &process::operation()
        );
        drop(journal);
        assert_eq!(fixture.table()["effects"], json!(1));
        assert_eq!(fixture.table()["dispatches"], json!(1));
        wait(service.shutdown()).expect("durable engine stop drains host-owned work");
        assert_eq!(service.stats().active_workers, 0);
        assert_eq!(effect.live.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.settlement(&original_claim).await.unwrap(),
            Some(Settlement::EngineStopped)
        );
        *effect.binding.lock().unwrap() = None;
        drop(service);
        drop(source);
        drop(store);

        let mut callback = fixture.callback(true);
        let receipt = fixture.ack();
        callback.kill_and_reap();
        drop(callback);
        assert_eq!(effect.live.load(Ordering::SeqCst), 0);
        let fresh = fixture.store();
        let pending = ExternalInbox::new(fresh.clone(), process::journal_id(), process::producer())
            .pending()
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt, receipt);
        assert_eq!(pending[0].result, process::completion(process::RESULT));
        drop(pending);
        let next_model = Model::new(false);
        let source = Rc::new(Source {
            store: fresh.clone(),
            model: next_model.clone(),
            effect: effect.clone(),
            transport: fixture.transport(),
            predecessor: Cell::new(Some(original_claim.epoch())),
            stale: Some(original_claim.clone()),
            expected: Some(receipt.clone()),
            activations: Cell::new(0),
            last_claim: RefCell::new(None),
        });
        let mut next = Host::new(bounds());
        let attached = next
            .register(binding.clone(), fresh.clone(), source.clone())
            .expect("fresh host restores trusted canonical registration");
        let before_activation = attached.reconnect().await.expect("callback state replay");
        assert_eq!(before_activation.pending_external_results().count(), 1);
        assert_eq!(source.activations.get(), 0);
        assert!(next_model.requests.lock().unwrap().is_empty());
        assert_eq!(
            next.rescan().await.expect("durable callback readiness").queued_scopes,
            1
        );
        let SessionCompletion {
            binding: completed,
            settlement,
        } = wait(next.drive_next())
            .expect("fresh host completion")
            .expect("original continuation settled");
        assert_eq!(completed, binding);
        assert_eq!(settlement, Settlement::Completed);
        assert_eq!(source.activations.get(), 1);
        assert_eq!(next.stats().active_workers, 0);
        let current_claim = source.last_claim.borrow().clone().unwrap();
        assert!(current_claim.epoch() > original_claim.epoch());
        assert_eq!(fresh.check(&original_claim), Err(HandoffError::Fenced));
        {
            let requests = next_model.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let instruction = trogonai_harness_agent::network_recovery_instruction(
                trogonai_harness_agent::Strategy::RetryRequest,
                "",
            )
            .expect("canonical resumed request instruction");
            let envelope = trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeGuidance,
                sources: Vec::new(),
                text: instruction.content().unwrap().to_owned(),
            }
            .render();
            let results = requests[0]
                .messages
                .iter()
                .filter_map(|message| {
                    if let Message::ToolResult {
                        tool_call_id,
                        tool_name,
                        content,
                        status,
                        ..
                    } = message
                    {
                        Some((tool_call_id, tool_name, content, status))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(results.len(), 1, "one actual result projection");
            assert_eq!(results[0].0, &process::operation().call.id);
            assert_eq!(results[0].1, &process::operation().call.name);
            assert_eq!(results[0].2, process::RESULT, "the tool's output goes out unaltered");
            process::assert_note_follows_result(&requests[0].messages, &envelope);
            assert_eq!(results[0].3, &trogonai_harness_types::ToolStatus::Success);
            assert_eq!(
                requests[0]
                    .messages
                    .iter()
                    .flat_map(Message::tool_calls)
                    .cloned()
                    .collect::<Vec<_>>(),
                vec![process::operation().call]
            );
            assert!(!format!("{:?}", requests[0].messages).contains("may have executed"));
        }
        assert_eq!(original_model.requests.lock().unwrap().len(), 1);
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        assert_eq!(effect.live.load(Ordering::SeqCst), 0);
        let table = fixture.table();
        assert_eq!(table["effects"], json!(1));
        assert_eq!(table["dispatches"], json!(1));
        assert_eq!(table["lookups"], json!(0));
        assert_eq!(
            table["operations"][process::operation().id.as_str()]["registration"],
            serde_json::to_value(process::operation()).unwrap()
        );
        let journal = Journal::open(fresh.clone(), process::journal_id()).await.unwrap();
        assert!(journal.state().open_turn().is_none());
        assert_eq!(journal.state().history().len(), 1);
        assert!(journal.state().external_operations()[0].is_applied());
        assert_eq!(
            journal.state().external_operations()[0]
                .accepted_result()
                .unwrap()
                .result,
            process::completion(process::RESULT)
        );
        drop(journal);
        let reattached = next.attach(&binding.session).expect("same durable session address");
        let replay = reattached
            .events_after(None, ReplayLimit::default())
            .await
            .expect("committed original continuation replay");
        assert!(!replay.events.is_empty());
        assert_eq!(reattached.reconnect().await.unwrap().history().len(), 1);
        assert_eq!(next_model.requests.lock().unwrap().len(), 1, "attach never activates");
        assert_eq!(source.activations.get(), 1);
        drop(reattached);
        drop(attached);
        wait(next.shutdown()).expect("finished host shutdown");
        assert_eq!(next.stats().active_workers, 0);
        drop(next);
        drop(source);
        drop(fresh);
        fixture.stop_service();
    });
}
