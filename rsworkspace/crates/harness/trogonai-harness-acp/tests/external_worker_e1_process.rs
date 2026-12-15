#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Actual admitted model/tool work surviving independent callback process loss.

#![cfg(unix)]

#[path = "support/external_worker_e1_host.rs"]
mod host;
#[path = "support/external_worker_e1_process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::worker_handoff::{WorkerInbox, WorkerSession, WorkerTask};
use trogonai_harness_agent::external_work::DispatchState;
use trogonai_harness_agent::portable_journal::{Journal, JournalInputId};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerClaim, WorkerId,
};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, UnixMillis};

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
fn request(name: &str, predecessor: Option<trogonai_harness_host::journal::JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: process::journal_id(),
        worker: WorkerId::new(name).unwrap(),
        predecessor,
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::new(4).unwrap(),
    }
}
fn poll_until(task: &mut WorkerTask, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending(),
            "original task must remain genuinely pending"
        );
        if ready() {
            return;
        }
        assert!(Instant::now() < end, "admitted actual effect wait bound");
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn run_case(kill: bool) {
    block_on(async {
        let mut fixture = process::Fixture::new();
        let store = fixture.store();
        let effect = Effect::new();
        let original_model = Model::new(true);
        WorkerInbox::new(store.clone(), process::journal_id())
            .enqueue(
                JournalInputId::new("actual-user-input").unwrap(),
                "record the original value",
                &[],
            )
            .await
            .unwrap();
        let runtime = host::observing_runtime(
            original_model.clone(),
            Arc::new(FixedClock::new()),
            11,
            trogonai_harness_tooling::Registry::new().with(effect.clone()).unwrap(),
        )
        .await
        .unwrap();
        let worker = WorkerSession::claim(runtime, store.clone(), request("original", None))
            .await
            .unwrap();
        let original_claim = worker.claim_receipt().clone();
        *effect.binding.lock().unwrap() = Some((
            ExternalInbox::new(store.clone(), process::journal_id(), process::producer()),
            original_claim.clone(),
            fixture.transport(),
        ));
        let mut task = worker.run().await.unwrap();
        poll_until(&mut task, || effect.accepted.load(Ordering::SeqCst) == 1);
        assert_eq!(original_model.requests.lock().unwrap().len(), 1);
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        assert_eq!(effect.live.load(Ordering::SeqCst), 1);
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
        let registration = journal.state().external_operations()[0].registration();
        assert_eq!(registration, &process::operation());
        drop(journal);
        assert_eq!(fixture.table()["effects"], json!(1));
        assert_eq!(fixture.table()["dispatches"], json!(1));
        drop(task);
        drop(worker);
        assert_eq!(effect.live.load(Ordering::SeqCst), 0);
        *effect.binding.lock().unwrap() = None;
        drop(store);
        let mut callback = fixture.callback(kill);
        let receipt = fixture.ack();
        if kill {
            callback.kill_and_reap();
        } else {
            callback.wait_success();
        }
        drop(callback);
        let fresh = fixture.store();
        let inbox = ExternalInbox::new(fresh.clone(), process::journal_id(), process::producer());
        let pending = inbox.pending().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt, receipt);
        assert_eq!(pending[0].result, process::completion(process::RESULT));
        let successor_request = request("successor", Some(original_claim.epoch()));
        let successor_claim = fresh.claim(successor_request.clone()).await.unwrap();
        assert_eq!(fresh.check(&original_claim), Err(HandoffError::Fenced));
        assert!(inbox.apply_result(&original_claim, &receipt).await.is_err());
        inbox.apply_result(&successor_claim, &receipt).await.unwrap();
        inbox.apply_result(&successor_claim, &receipt).await.unwrap();
        assert!(inbox.pending().await.unwrap().is_empty());
        let next_model = Model::new(false);
        let runtime = host::observing_runtime(
            next_model.clone(),
            Arc::new(FixedClock::new()),
            22,
            trogonai_harness_tooling::Registry::new().with(effect.clone()).unwrap(),
        )
        .await
        .unwrap();
        let next = WorkerSession::claim(runtime, fresh.clone(), successor_request)
            .await
            .unwrap();
        let mut task = next.run().await.unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match task
                .as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
            {
                Poll::Ready(result) => {
                    assert_eq!(result.unwrap(), Settlement::Completed);
                    break;
                }
                Poll::Pending => {
                    assert!(Instant::now() < end, "restored actual worker completion bound");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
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
            assert_eq!(original_model.requests.lock().unwrap().len(), 1);
            assert!(!format!("{:?}", requests[0].messages).contains("may have executed"));
        }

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
        let journal = Journal::open(fresh, process::journal_id()).await.unwrap();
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
        println!(
            "E1 actual model/tool; callback_SIGKILL={kill}; effect=1 dispatch=1 lookup=0 exact_result_messages=1 owner_released=1"
        );
        drop(journal);
        drop(task);
        drop(next);
        fixture.stop_service();
    });
}
#[test]
fn actual_admitted_tool_resumes_once_after_callback_ack_then_sigkill() {
    run_case(true);
}
#[test]
fn actual_admitted_tool_without_process_loss_has_the_same_once_only_result() {
    run_case(false);
}
